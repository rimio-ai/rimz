#[cfg(unix)]
use super::super::tests::minimal_exec_request;
use super::*;
use rimz::agents::PermissionMode;

#[cfg(unix)]
#[test]
fn provider_command_round_trip_preserves_overlay_unsets_and_bytes() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().unwrap();
    let arg = OsString::from_vec(vec![b'x', 0xff]);
    let mut original = Command::new("/bin/provider");
    original.args([OsString::from("--prompt"), arg]);
    original
        .env("PARK_TEST_VALUE", "value")
        .env_remove("PARK_TEST_UNSET");
    original.current_dir(dir.path());
    let bytes = serde_json::to_vec(&SavedCommand::capture(&original)).unwrap();
    let saved: SavedCommand = serde_json::from_slice(&bytes).unwrap();
    let restored = saved.command();
    assert_eq!(restored.get_program(), original.get_program());
    assert_eq!(
        restored.get_args().collect::<Vec<_>>(),
        original.get_args().collect::<Vec<_>>()
    );
    assert_eq!(
        restored.get_envs().collect::<Vec<_>>(),
        original.get_envs().collect::<Vec<_>>()
    );
    assert_eq!(restored.get_current_dir(), original.get_current_dir());
}

#[cfg(unix)]
#[test]
fn thin_argv_retains_globals_and_original_exec_envelope() {
    let original: Vec<OsString> = [
        "rimz-original",
        "--root",
        "/a room",
        "--mux",
        "tmux",
        "agents",
        "exec",
        "claude",
        "--worktree-path",
        "/a checkout",
        "--request-file",
        "/a runtime/exec.digest.json",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let command = reexec_command(
        Path::new("/new/rimz"),
        &original,
        Path::new("/a unit/park.json"),
    );
    assert_eq!(command.get_program(), "/new/rimz");
    let args: Vec<_> = command.get_args().map(OsString::from).collect();
    let mut expected = original[1..].to_vec();
    expected.extend([
        OsString::from("--supervise"),
        OsString::from("/a unit/park.json"),
    ]);
    assert_eq!(args, expected);
}

#[cfg(unix)]
#[test]
fn saved_termios_round_trip_keeps_provider_starting_modes() {
    let pty = nix::pty::openpty(None, None).unwrap();
    let terminal = ProviderTerminal {
        saved: Some(nix::sys::termios::tcgetattr(&pty.slave).unwrap()),
    };
    let bytes = serde_json::to_vec(&SavedTermios::capture(&terminal).unwrap()).unwrap();
    let saved: SavedTermios = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved.terminal().unwrap().saved, terminal.saved);
}

#[cfg(unix)]
#[test]
fn unsupported_park_state_names_the_file_and_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("park-state.json");
    let request = minimal_exec_request(
        "claude",
        rimz::harness::launch::ExecAction::Resume {
            session_id: "session".into(),
            extra_args: Vec::new(),
        },
    );
    let mut state = ParkState {
        v: 1,
        request,
        identity: None,
        provider: SavedCommand::capture(&Command::new("/bin/provider")),
        provider_pid: 42,
        spawned_at: jiff::Timestamp::now(),
        relaunch_cap: 0,
        relaunch_wait_ms: 0,
        fresh_launch: false,
        termios: None,
        keep: false,
        awaiting_reopen: None,
        watchdog: None,
        entered_worktree: None,
        cwd: dir.path().to_owned(),
        isolation: rimz::config::Isolation::Host,
        drainer_lease_fd: None,
        bind_guard: None,
        host_relay: None,
        control_sock: None,
        workspace: super::super::tests::test_workspace(dir.path()),
    };
    rimz::disk::atomic::write_temp_then_rename_cache(&path, &state).unwrap();
    assert!(
        ParkState::read(&path).is_err(),
        "unsupported version must fail"
    );
    let error = ParkState::read(&path).err().unwrap().to_string();
    assert!(error.contains(&path.display().to_string()), "{error}");
    state.v = PARK_VERSION;
    rimz::disk::atomic::write_temp_then_rename_cache(&path, &state).unwrap();
    let restored = serde_json::to_value(ParkState::read(&path).unwrap()).unwrap();
    assert_eq!(restored["v"], 2);
    assert_eq!(
        restored["workspace"],
        serde_json::to_value(&state.workspace).unwrap()
    );
    assert!(restored.get("drainer_lease_fd").is_none());
    assert!(restored.get("bind_guard").is_none());
    let mut inherited = restored;
    inherited["drainer_lease_fd"] = 42.into();
    inherited["bind_guard"] = serde_json::json!({
        "fd": 43, "entries": ["/home/user/.gitconfig"], "helper": "/bin/rimz"
    });
    rimz::disk::atomic::write_temp_then_rename_cache(&path, &inherited).unwrap();
    let restored = serde_json::to_value(ParkState::read(&path).unwrap()).unwrap();
    assert_eq!(
        restored["drainer_lease_fd"], 42,
        "park state must retain the inherited lease fd"
    );
    assert_eq!(
        restored["bind_guard"], inherited["bind_guard"],
        "park state must retain the protected-bind guard without a version bump"
    );
    state.relaunch_cap = 256;
    rimz::disk::atomic::write_temp_then_rename_cache(&path, &state).unwrap();
    assert!(
        ParkState::read(&path).is_err(),
        "relaunch count must fit the retry contract"
    );
}

#[test]
fn terminal_self_cleanup_defers_to_waiter_and_survives_rearm() {
    let state = tempfile::tempdir().unwrap();
    let runtime_root = tempfile::tempdir_in("/tmp").unwrap();
    let workspace_id = rimz::WorkspaceId::from_project_root(state.path());
    let paths = rimz::StatePaths::under(workspace_id.clone(), state.path()).unwrap();
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), runtime_root.path()).unwrap();
    paths.ensure_dirs().unwrap();
    runtime.ensure_dirs().unwrap();
    let mut record = rimz::store::run::RunRecord::new(
        workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "check".to_owned(),
        state.path().to_owned(),
    );
    record.status = rimz::store::run::RunStatus::Completed;
    rimz::harness::run::create(&paths, &record).unwrap();
    let context = RunPaths {
        run_id: record.run_id.clone(),
        paths,
        runtime,
    };
    let now = Instant::now();
    let mut monitor = RunMonitor::new(true, StopPolicy::RunTerminal, None, now);
    let mut spawn = |_| panic!("terminal cleanup needs no helper");
    assert!(
        monitor.poll(&context, now, &mut spawn),
        "background run has no waiter"
    );
    let waiter = rimz::harness::run_wake::RunWaiter::bind(
        &context.runtime,
        rimz::harness::run_wake::ExpectedRunFrame {
            workspace_id,
            run_id: record.run_id.clone(),
        },
        rimz::harness::run::RunCancellation::new(),
    )
    .unwrap();
    assert!(
        !monitor.poll(&context, now, &mut spawn),
        "live waiter owns verification and evidence capture"
    );
    record.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(&context.paths, &record).unwrap();
    drop(waiter);
    assert!(
        !monitor.poll(&context, now, &mut spawn),
        "rearmed run remains active even without a waiter"
    );
    record.status = rimz::store::run::RunStatus::Completed;
    rimz::harness::run::create(&context.paths, &record).unwrap();
    assert!(
        monitor.poll(&context, now, &mut spawn),
        "terminal run is reclaimed once waiter leaves"
    );
}

/// `--keep` holds the pane and not the turn: a kept run's provider ends when the run is
/// canceled, except by a workflow step's detach or an interrupt hold's expiry, and except a
/// subagent's, whose stop ends it by closing its pane.
#[test]
fn a_kept_run_ends_its_provider_only_when_stopped() {
    use rimz::store::run::RunStatus;

    let mut record = rimz::store::run::RunRecord::new(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "check".to_owned(),
        "/repo".into(),
    );
    record.keep = true;
    for status in [RunStatus::Running, RunStatus::Completed, RunStatus::Failed] {
        record.status = status;
        assert!(!kept_run_stopped(&record), "{status:?}");
    }
    record.status = RunStatus::Canceled;
    assert!(kept_run_stopped(&record));
    let mut held = record.clone();
    held.interrupted_at = Some(jiff::Timestamp::UNIX_EPOCH);
    assert!(!kept_run_stopped(&held), "an expired interrupt hold");
    let mut subagent = record.clone();
    subagent.subagent = true;
    assert!(
        !kept_run_stopped(&subagent),
        "a subagent, whose stop closes its pane"
    );
}

struct RelaunchClock(std::cell::Cell<Instant>);

impl RelaunchClock {
    fn new() -> Self {
        Self(std::cell::Cell::new(Instant::now()))
    }

    fn now(&self) -> Instant {
        self.0.get()
    }

    fn advance(&self, duration: Duration) {
        self.0.set(self.now() + duration);
    }
}

#[test]
fn a_relaunch_is_asked_again_until_its_wait_ends() {
    use rimz::harness::run::StartupRelaunch::{Due, No, Spent};

    let clock = RelaunchClock::new();
    for answer in [Due, Spent, No] {
        let asked = std::cell::Cell::new(0);
        assert_eq!(
            startup_relaunch_at(
                clock.now(),
                CHILD_WAIT_POLL,
                || {
                    asked.set(asked.get() + 1);
                    answer
                },
                || None,
                || clock.now(),
                |duration| clock.advance(duration),
            ),
            answer
        );
        assert_eq!(asked.get(), 1, "a zero wait still asks once");
    }

    let asked = std::cell::Cell::new(0);
    let started = clock.now();
    let answer = startup_relaunch_at(
        started + Duration::from_secs(60),
        CHILD_WAIT_POLL,
        || {
            asked.set(asked.get() + 1);
            if asked.get() < 3 { Due } else { No }
        },
        || None,
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(answer, No, "the answer changed during the wait");
    assert_eq!(asked.get(), 3, "the wait ends at the first refusal");
    assert_eq!(clock.now(), started + CHILD_WAIT_POLL * 2);

    let asked = std::cell::Cell::new(0);
    let answer = startup_relaunch_at(
        clock.now() + CHILD_WAIT_POLL * 3,
        CHILD_WAIT_POLL,
        || {
            asked.set(asked.get() + 1);
            Due
        },
        || None,
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(answer, Due);
    assert_eq!(asked.get(), 4, "asked at each poll through the deadline");
}

#[test]
fn a_parent_end_is_confirmed_once_at_the_relaunch_deadline() {
    use rimz::harness::run::StartupRelaunch::{Due, No, Spent};

    for answer in [Due, Spent] {
        let clock = RelaunchClock::new();
        let started = clock.now();
        let asked = RefCell::new(Vec::new());
        let confirmed = std::cell::Cell::new(0);
        let verdict = startup_relaunch_at(
            started + CHILD_WAIT_POLL * 3,
            CHILD_WAIT_POLL,
            || {
                asked.borrow_mut().push(clock.now());
                answer
            },
            || {
                confirmed.set(confirmed.get() + 1);
                Some(true)
            },
            || clock.now(),
            |duration| clock.advance(duration),
        );
        assert_eq!(verdict, No, "a confirmed end cancels {answer:?}");
        assert_eq!(
            *asked.borrow(),
            [
                started,
                started + CHILD_WAIT_POLL,
                started + CHILD_WAIT_POLL * 2,
                started + CHILD_WAIT_POLL * 3,
            ]
        );
        assert_eq!(confirmed.get(), 1, "confirmed once, at the deadline only");
    }

    let clock = RelaunchClock::new();
    let confirmed = std::cell::Cell::new(0);
    let verdict = startup_relaunch_at(
        clock.now(),
        CHILD_WAIT_POLL,
        || Due,
        || {
            confirmed.set(confirmed.get() + 1);
            Some(false)
        },
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(verdict, Due, "an unconfirmed end leaves the answer");
    assert_eq!(confirmed.get(), 1);

    let stopped = std::cell::Cell::new(false);
    let verdict = startup_relaunch_at(
        clock.now(),
        CHILD_WAIT_POLL,
        || if stopped.get() { No } else { Due },
        || {
            stopped.set(true);
            Some(false)
        },
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(verdict, No, "a stop during the confirmation still cancels");

    let asked = std::cell::Cell::new(0);
    let verdict = startup_relaunch_at(
        clock.now(),
        CHILD_WAIT_POLL,
        || {
            asked.set(asked.get() + 1);
            Due
        },
        || None,
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(verdict, Due);
    assert_eq!(asked.get(), 1, "no confirmation ran, so no second ask");

    let confirmed = std::cell::Cell::new(false);
    let verdict = startup_relaunch_at(
        clock.now() + Duration::from_secs(60),
        CHILD_WAIT_POLL,
        || No,
        || {
            confirmed.set(true);
            Some(true)
        },
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(verdict, No);
    assert!(!confirmed.get(), "an early refusal asks no confirmation");
}

#[test]
fn a_first_relaunch_ask_that_passes_the_deadline_confirms_once() {
    use rimz::harness::run::StartupRelaunch::{Due, No};

    let clock = RelaunchClock::new();
    let asked = std::cell::Cell::new(0);
    let confirmed = std::cell::Cell::new(0);
    let verdict = startup_relaunch_at(
        clock.now() + CHILD_WAIT_POLL * 3,
        CHILD_WAIT_POLL,
        || {
            asked.set(asked.get() + 1);
            if asked.get() == 1 {
                clock.advance(Duration::from_millis(100));
            }
            Due
        },
        || {
            confirmed.set(confirmed.get() + 1);
            Some(true)
        },
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(verdict, No);
    assert_eq!(asked.get(), 1, "the first ask already passed the deadline");
    assert_eq!(confirmed.get(), 1);
}

#[test]
fn a_relaunch_refreshes_its_parent_after_the_deadline_before_the_last_ask() {
    use rimz::harness::run::StartupRelaunch::{Due, No, Spent};

    let answers = [Due, Spent].map(|initial| {
        let clock = RelaunchClock::new();
        let refreshed = std::cell::Cell::new(false);
        let deadline = clock.now() + CHILD_WAIT_POLL;
        startup_relaunch_at(
            deadline,
            CHILD_WAIT_POLL,
            || if refreshed.get() { No } else { initial },
            || {
                assert_eq!(clock.now(), deadline, "refresh must follow the deadline");
                refreshed.set(true);
                Some(false)
            },
            || clock.now(),
            |duration| clock.advance(duration),
        )
    });

    assert_eq!(
        answers,
        [No, No],
        "the last ask must see the fresh parent verdict"
    );
}

#[test]
fn folding_card_evidence_asks_have_a_quarter_second_floor() {
    use rimz::harness::run::StartupRelaunch::Due;
    let clock = RelaunchClock::new();
    let started = clock.now();
    let mut asks = Vec::new();
    startup_relaunch_at(
        started + Duration::from_millis(550),
        Duration::from_millis(250),
        || {
            asks.push(clock.now());
            Due
        },
        || None,
        || clock.now(),
        |duration| clock.advance(duration),
    );
    assert_eq!(
        asks,
        [
            started,
            started + Duration::from_millis(250),
            started + Duration::from_millis(500),
            started + Duration::from_millis(750),
        ],
        "card evidence asks must be exactly 250 ms apart"
    );
}

#[cfg(unix)]
#[test]
fn park_errors_before_supervision_fail_the_run_and_end_the_provider() {
    use super::super::tests::test_workspace;
    // The handoff fails its provider-child check before supervision. The error
    // branch then fails reading the absent request or, with the request
    // present, settling against a root that holds no room.
    for (invalid_workspace, failed_step) in [
        (false, "reading exec request"),
        (true, "opening supervised run store"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = test_workspace(dir.path());
        let paths = rimz::StatePaths::for_project_root(dir.path()).unwrap();
        let runtime = rimz::RuntimePaths::for_state(&paths).unwrap();
        paths.ensure_dirs().unwrap();
        runtime.ensure_dirs().unwrap();
        let record = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            PermissionMode::Auto,
            "work".into(),
            dir.path().into(),
        );
        rimz::harness::run::create(&paths, &record).unwrap();
        let mut request = minimal_exec_request(
            "codex",
            rimz::harness::launch::ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        request.run_id = Some(record.run_id.clone());
        let request_file = if invalid_workspace {
            let argv = rimz::harness::launch::exec_argv(Path::new("/bin/rimz"), &runtime, &request)
                .unwrap();
            std::path::PathBuf::from(argv.last().unwrap())
        } else {
            dir.path().join("missing-request.json")
        };
        let mut command = Command::new("/bin/sleep");
        command.arg("347");
        let mut child = command.spawn().unwrap();
        let mut stranger = Command::new("/bin/true").spawn().unwrap();
        stranger.wait().unwrap();
        let state = ParkState {
            v: PARK_VERSION,
            request,
            identity: None,
            provider: SavedCommand::capture(&command),
            provider_pid: stranger.id(),
            spawned_at: jiff::Timestamp::now(),
            relaunch_cap: 0,
            relaunch_wait_ms: 0,
            fresh_launch: false,
            termios: None,
            keep: false,
            awaiting_reopen: None,
            watchdog: None,
            entered_worktree: None,
            cwd: dir.path().into(),
            isolation: rimz::config::Isolation::Host,
            drainer_lease_fd: None,
            bind_guard: None,
            host_relay: None,
            control_sock: None,
            workspace: workspace.clone(),
        };
        let path = paths.park_state_file(Some("test"), None, std::process::id());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        rimz::disk::atomic::write_temp_then_rename_cache(&path, &state).unwrap();
        let args = ExecArgs {
            kind: "codex".into(),
            worktree_path: None,
            request_file: Some(request_file),
            request: None,
            supervise: Some(path),
            hibernate_hold: None,
            control_sock_fd: None,
            wake: false,
        };
        let globals = GlobalFlags {
            mux: None,
            zellij: false,
            tmux: false,
            color: crate::cli::ColorWhen::Auto,
            root: Some(if invalid_workspace {
                dir.path().join("missing")
            } else {
                dir.path().into()
            }),
        };
        let started = Instant::now();
        let error = run_exec(args, &globals).unwrap_err();
        let elapsed = started.elapsed();
        let stopped = rimz::proc::comm_and_ppid(child.id()).is_none();
        let failed = rimz::harness::run::load(&paths, &record.run_id).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert!(format!("{error:#}").contains(failed_step), "{error:#}");
        assert_eq!(
            failed.status,
            rimz::store::run::RunStatus::Failed,
            "early park error must fail a retained run (workspace error={invalid_workspace})"
        );
        assert!(
            failed
                .failure_tail
                .as_deref()
                .is_some_and(|tail| tail.contains("does not name this wrapper's provider child")),
            "{:?}",
            failed.failure_tail
        );
        assert!(
            stopped && elapsed < Duration::from_secs(30),
            "early park error must end the retained provider, not outwait it ({elapsed:?})"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_stopped_agent_whose_rest_cannot_be_entered_still_rests_with_its_order() {
    if std::env::var_os("RIMZ_TEST_REST_FAILURE").is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::a_stopped_agent_whose_rest_cannot_be_entered_still_rests_with_its_order"
                )
                .split_once("::")
                .unwrap()
                .1,
                "--nocapture",
            ])
            .env("TMUX_PANE", "%7")
            .env("RIMZ_TEST_REST_FAILURE", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    for breaks in [
        "printf broken > \"$RECORD\"",
        "rm -rf \"$PROMPTS\"; : > \"$PROMPTS\"",
    ] {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let workspace = super::super::tests::test_workspace(dir.path());
        let paths = rimz::StatePaths::for_project_root(dir.path()).unwrap();
        let runtime = rimz::RuntimePaths::for_state(&paths).unwrap();
        paths.ensure_dirs().unwrap();
        runtime.ensure_dirs().unwrap();
        let ready = dir.path().join("ready");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                &format!(
                    "trap '{breaks}; exit 0' TERM; : > \"$READY\"; while :; do sleep 0.05; done"
                ),
            ])
            .env("READY", &ready)
            .env("RECORD", &paths.hibernation)
            .env("PROMPTS", runtime.prompt_dir());
        let child = command.spawn().unwrap();
        while !ready.exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let pane = rimz::ids::PaneId::parse("tmux:%7").unwrap();
        let order = super::super::tests::restart_order(1, false);
        rimz::store::hibernate::record(
            &paths,
            rimz::store::hibernate::Entry {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "sess-1".into(),
                pane_id: pane.clone(),
                since: jiff::Timestamp::UNIX_EPOCH,
                reclaimed_bytes: 0,
                wake_error: None,
                wake_retry: None,
                restart: Some(order.clone()),
                stage: rimz::store::hibernate::Stage::Stopping,
                wrapper_pid: Some(std::process::id()),
                wrapper_start: None,
            },
        )
        .unwrap();
        let mut control = ControlSocket::bind(&runtime, &pane).unwrap();
        let (fd, path) = control.prepare_handoff().unwrap();
        std::mem::forget(control);
        std::os::unix::net::UnixDatagram::unbound()
            .unwrap()
            .send_to(b"h", &path)
            .unwrap();
        let state = ParkState {
            v: PARK_VERSION,
            request: minimal_exec_request(
                "claude",
                rimz::harness::launch::ExecAction::Resume {
                    session_id: "sess-1".into(),
                    extra_args: Vec::new(),
                },
            ),
            identity: None,
            provider: SavedCommand::capture(&command),
            provider_pid: child.id(),
            spawned_at: jiff::Timestamp::now(),
            relaunch_cap: 0,
            relaunch_wait_ms: 0,
            fresh_launch: false,
            termios: None,
            keep: false,
            awaiting_reopen: None,
            watchdog: None,
            entered_worktree: None,
            cwd: dir.path().into(),
            isolation: rimz::config::Isolation::Host,
            drainer_lease_fd: None,
            bind_guard: None,
            host_relay: None,
            control_sock: Some(ControlSockHandoff { fd, path }),
            workspace: workspace.clone(),
        };
        let hold = run_loop(state, ProviderChild::Spawned(child), &workspace, None)
            .unwrap()
            .hold
            .expect(breaks);
        assert_eq!(hold.agent_id.as_str(), "sess-1");
        assert_eq!(hold.restart, Some(order), "{breaks}");
        assert!(hold.attach_on_start, "{breaks}");
    }
}

#[cfg(unix)]
#[test]
fn failed_settle_store_reopen_still_fails_the_run_without_folding() {
    use std::os::unix::process::ExitStatusExt as _;
    let dir = tempfile::tempdir().unwrap();
    let workspace = super::super::tests::test_workspace(dir.path());
    let paths = rimz::StatePaths::for_project_root(dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let record = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "work".into(),
        dir.path().into(),
    );
    rimz::harness::run::create(&paths, &record).unwrap();
    let mut request = minimal_exec_request(
        "codex",
        rimz::harness::launch::ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    request.run_id = Some(record.run_id.clone());
    std::fs::remove_dir_all(&paths.cache_dir).unwrap();
    std::fs::write(&paths.cache_dir, b"not a directory").unwrap();
    let exit = ParkExit {
        request,
        identity: None,
        cwd: dir.path().into(),
        isolation: rimz::config::Isolation::Host,
        entered_worktree: None,
        keep: false,
        terminal: ProviderTerminal { saved: None },
        outcome: ExecOutcome {
            status: ExitStatus::from_raw(1 << 8),
            abrupt: true,
            parent_ended: false,
            parent_watchdog: None,
            hibernating: None,
        },
        terminal_grace: Duration::ZERO,
        startup_deaths: None,
        hold: None,
    };
    let globals = GlobalFlags {
        mux: None,
        zellij: false,
        tmux: false,
        root: None,
        color: crate::cli::ColorWhen::Auto,
    };
    let before = rimz::testkit::carryover_bytes_parsed();
    assert!(settle_park_exit(exit, &workspace, &globals).is_err());
    assert_eq!(
        rimz::harness::run::load(&paths, &record.run_id)
            .unwrap()
            .status,
        rimz::store::run::RunStatus::Failed,
        "a failed reopen must not strand a nonterminal run"
    );
    assert_eq!(rimz::testkit::carryover_bytes_parsed(), before);
}

mod monitor {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn reopen_hold_follows_the_follow_up_record() {
        use rimz::store::message::{DeliveryGate, MessageRecord, MessageStatus};
        for status in [
            Some(MessageStatus::Expired),
            Some(MessageStatus::Archived),
            Some(MessageStatus::Errored),
            Some(MessageStatus::TimedOut),
            Some(MessageStatus::Abandoned),
            Some(MessageStatus::Canceled),
            None,
            Some(MessageStatus::Queued),
            Some(MessageStatus::Claimed),
            Some(MessageStatus::Sent),
            Some(MessageStatus::Delivered),
        ] {
            let (_dir, context, mut run) = fixture(rimz::store::run::RunStatus::Completed);
            run.report_to = rimz::store::run::ReportTo::Nobody;
            rimz::harness::run::create(&context.paths, &run).unwrap();
            let store = rimz::Store::open(context.paths.clone(), context.runtime.clone()).unwrap();
            let child = rimz::testkit::agent_state("codex", "child", jiff::Timestamp::now());
            let mut message = MessageRecord::new(
                context.paths.workspace_id.clone(),
                &child,
                "follow up".into(),
                DeliveryGate::Done,
            );
            if let Some(status) = status {
                message.status = status;
                store.queue_message(&message, "room").unwrap();
            }
            let now = Instant::now();
            let mut monitor =
                RunMonitor::new(true, StopPolicy::SubagentIdle, Some(run.follow_ups), now)
                    .with_follow_up_message(Some(message.message_id));
            let releases = status
                .is_none_or(|status| status.is_terminal() && status != MessageStatus::Delivered);
            assert_eq!(
                monitor.poll(&context, now, |_| panic!("joined run needs no helper")),
                releases,
                "follow-up={status:?}"
            );
            assert_eq!(monitor.awaiting_reopen.is_none(), releases);
        }
    }

    #[test]
    fn reopen_hold_keeps_an_unreadable_follow_up_until_the_queue_changes() {
        let (_dir, context, mut run) = fixture(rimz::store::run::RunStatus::Completed);
        run.report_to = rimz::store::run::ReportTo::Nobody;
        rimz::harness::run::create(&context.paths, &run).unwrap();
        let store = rimz::Store::open(context.paths.clone(), context.runtime.clone()).unwrap();
        let child = rimz::testkit::agent_state("codex", "child", jiff::Timestamp::now());
        let message = rimz::store::message::MessageRecord::new(
            context.paths.workspace_id.clone(),
            &child,
            "follow up".into(),
            rimz::store::message::DeliveryGate::Done,
        );
        store.queue_message(&message, "room").unwrap();
        let now = Instant::now();
        let mut monitor =
            RunMonitor::new(true, StopPolicy::SubagentIdle, Some(run.follow_ups), now)
                .with_follow_up_message(Some(message.message_id.clone()));
        let no_helper = |_| panic!("joined run needs no helper");
        assert!(!monitor.poll(&context, now, no_helper));
        let queue_path = context.paths.message_queue_file();
        std::fs::remove_file(&queue_path).unwrap();
        std::fs::create_dir(&queue_path).unwrap();
        assert!(!monitor.poll(&context, now, no_helper));
        assert!(!monitor.poll(&context, now, no_helper));
        std::fs::remove_dir(&queue_path).unwrap();
        store.queue_message(&message, "room").unwrap();
        store
            .cancel_message(&message.message_id, "room", "failed follow up")
            .unwrap();
        assert!(
            monitor.poll(&context, now, no_helper),
            "a readable terminal record must release the hold after the queue changes"
        );
    }

    fn fixture(
        status: rimz::store::run::RunStatus,
    ) -> (tempfile::TempDir, RunPaths, rimz::store::run::RunRecord) {
        let dir = tempfile::tempdir().unwrap();
        let id = rimz::WorkspaceId::from_project_root(dir.path());
        let paths = rimz::StatePaths::under(id.clone(), dir.path()).unwrap();
        let runtime = rimz::RuntimePaths::under(id.clone(), dir.path()).unwrap();
        rimz::Store::open(paths.clone(), runtime.clone()).unwrap();
        let mut record = rimz::store::run::RunRecord::new(
            id,
            AgentKind::new_unchecked("codex"),
            rimz::agents::PermissionMode::Auto,
            "work".into(),
            dir.path().into(),
        );
        record.status = status;
        rimz::harness::run::create(&paths, &record).unwrap();
        let context = RunPaths {
            run_id: record.run_id.clone(),
            paths,
            runtime,
        };
        (dir, context, record)
    }

    #[test]
    fn strand_is_single_flight_stops_with_its_phase_and_backs_off_failures() {
        let (_dir, context, mut record) = fixture(rimz::store::run::RunStatus::Running);
        record.parked_at = Some(jiff::Timestamp::now());
        rimz::harness::run::create(&context.paths, &record).unwrap();
        let now = Instant::now();
        let mut monitor = RunMonitor::new(false, StopPolicy::RunTerminal, None, now);
        let mut calls = Vec::new();
        let statuses = Rc::new(RefCell::new(Vec::new()));
        let children = statuses.clone();
        let mut spawn = |duty| {
            calls.push(duty);
            let status = Rc::new(RefCell::new(None));
            children.borrow_mut().push(status.clone());
            Ok(DutyChild::Fake(status))
        };
        assert!(!monitor.poll(&context, now, &mut spawn));
        assert_eq!(
            statuses.borrow().len(),
            1,
            "the park launches a strand duty"
        );
        assert!(!monitor.poll(&context, now + PARK_STRAND_POLL, &mut spawn));
        assert_eq!(
            statuses.borrow().len(),
            1,
            "a live strand is never duplicated"
        );
        *statuses.borrow()[0].borrow_mut() = Some(1);
        let failed = now + PARK_STRAND_POLL;
        monitor.poll(&context, failed, &mut spawn);
        monitor.poll(
            &context,
            failed + PARK_STRAND_POLL - RUN_MONITOR_POLL,
            &mut spawn,
        );
        assert_eq!(
            statuses.borrow().len(),
            1,
            "record ticks do not accelerate retry"
        );
        monitor.poll(&context, failed + PARK_STRAND_POLL, &mut spawn);
        assert_eq!(statuses.borrow().len(), 2);
        record.parked_at = None;
        rimz::harness::run::create(&context.paths, &record).unwrap();
        monitor.poll(
            &context,
            failed + PARK_STRAND_POLL + RUN_MONITOR_POLL,
            &mut spawn,
        );
        assert!(
            monitor.strand.is_some(),
            "leaving the park lets its resident helper finish"
        );
        *statuses.borrow()[1].borrow_mut() = Some(0);
        monitor.poll(&context, failed + 2 * PARK_STRAND_POLL, &mut spawn);
        assert!(monitor.strand.is_none(), "the finished helper is reaped");
        assert_eq!(
            calls,
            vec![
                Duty::Strand {
                    run_id: context.run_id.clone()
                };
                2
            ]
        );
    }

    #[test]
    fn receipt_is_triggered_and_spaced_and_a_queue_change_invalidates_success() {
        let (_dir, context, _record) = fixture(rimz::store::run::RunStatus::Completed);
        let now = Instant::now();
        let mut monitor = RunMonitor::new(true, StopPolicy::SubagentIdle, None, now);
        let mut calls = Vec::new();
        let statuses = Rc::new(RefCell::new(Vec::new()));
        let children = statuses.clone();
        let mut spawn = |duty| {
            calls.push(duty);
            let status = Rc::new(RefCell::new(None));
            children.borrow_mut().push(status.clone());
            Ok(DutyChild::Fake(status))
        };
        std::fs::create_dir_all(&context.paths.messages_dir).unwrap();
        let change_queue = |queue: &str| {
            std::fs::write(context.paths.messages_dir.join("messages.jsonl"), queue).unwrap();
        };
        assert!(!monitor.poll(&context, now, &mut spawn));
        assert_eq!(
            statuses.borrow().len(),
            1,
            "completion launches a receipt duty"
        );
        *statuses.borrow()[0].borrow_mut() = Some(3);
        assert!(!monitor.poll(&context, now + RUN_MONITOR_POLL, &mut spawn));
        change_queue("a");
        assert!(!monitor.poll(&context, now + 2 * RUN_MONITOR_POLL, &mut spawn));
        assert_eq!(
            statuses.borrow().len(),
            1,
            "a trigger respects the one-second floor"
        );
        assert!(!monitor.poll(&context, now + PARENT_RECEIPT_POLL, &mut spawn));
        assert_eq!(statuses.borrow().len(), 2);
        *statuses.borrow()[1].borrow_mut() = Some(0);
        change_queue("ab");
        assert!(
            !monitor.poll(
                &context,
                now + PARENT_RECEIPT_POLL + RUN_MONITOR_POLL,
                &mut spawn
            ),
            "a newer queue change invalidates the receipt before cleanup"
        );
        assert!(!monitor.poll(&context, now + 2 * PARENT_RECEIPT_POLL, &mut spawn));
        *statuses.borrow()[2].borrow_mut() = Some(0);
        assert!(monitor.poll(
            &context,
            now + 2 * PARENT_RECEIPT_POLL + RUN_MONITOR_POLL,
            &mut spawn
        ));
        assert!(monitor.poll(&context, now + 3 * PARENT_RECEIPT_POLL, &mut spawn));
        assert_eq!(
            statuses.borrow().len(),
            3,
            "quiet receipts do not poll every second"
        );
        change_queue("abc");
        assert!(!monitor.poll(&context, now + 3 * PARENT_RECEIPT_POLL, &mut spawn));
        assert_eq!(
            statuses.borrow().len(),
            4,
            "a queue stamp change starts a fresh check"
        );
        *statuses.borrow()[3].borrow_mut() = Some(3);
        assert!(!monitor.poll(&context, now + 4 * PARENT_RECEIPT_POLL, &mut spawn));
        monitor.poll(&context, now + Duration::from_secs(62), &mut spawn);
        assert_eq!(statuses.borrow().len(), 4);
        monitor.poll(&context, now + Duration::from_secs(63), &mut spawn);
        assert_eq!(
            statuses.borrow().len(),
            5,
            "the fallback eventually rechecks an unchanged queue"
        );
        assert_eq!(
            calls,
            vec![
                Duty::Receipt {
                    run_id: context.run_id.clone(),
                    report: true,
                    bound_at: None,
                    skip_linger: false,
                },
                Duty::Receipt {
                    run_id: context.run_id.clone(),
                    report: false,
                    bound_at: None,
                    skip_linger: false,
                },
                Duty::Receipt {
                    run_id: context.run_id.clone(),
                    report: false,
                    bound_at: None,
                    skip_linger: false,
                },
                Duty::Receipt {
                    run_id: context.run_id.clone(),
                    report: false,
                    bound_at: None,
                    skip_linger: false,
                },
                Duty::Receipt {
                    run_id: context.run_id.clone(),
                    report: false,
                    bound_at: None,
                    skip_linger: false,
                },
            ]
        );
    }

    #[test]
    fn receipt_after_waiter_leaves_requires_a_fresh_answer() {
        let (_dir, context, record) = fixture(rimz::store::run::RunStatus::Completed);
        let waiter = rimz::harness::run_wake::RunWaiter::bind(
            &context.runtime,
            rimz::harness::run_wake::ExpectedRunFrame {
                workspace_id: record.workspace_id.clone(),
                run_id: record.run_id.clone(),
            },
            rimz::harness::run::RunCancellation::new(),
        )
        .unwrap();
        let now = Instant::now();
        let mut monitor = RunMonitor::new(true, StopPolicy::SubagentIdle, None, now);
        let statuses = Rc::new(RefCell::new(Vec::new()));
        let mut spawn = |_| {
            let status = Rc::new(RefCell::new(None));
            statuses.borrow_mut().push(status.clone());
            Ok(DutyChild::Fake(status))
        };
        assert!(!monitor.poll(&context, now, &mut spawn));
        *statuses.borrow()[0].borrow_mut() = Some(0);
        assert!(!monitor.poll(&context, now + RUN_MONITOR_POLL, &mut spawn));
        drop(waiter);
        assert!(
            !monitor.poll(&context, now + 2 * RUN_MONITOR_POLL, &mut spawn),
            "a pre-departure yes cannot close the pane"
        );
        assert!(!monitor.poll(&context, now + PARENT_RECEIPT_POLL, &mut spawn));
        assert_eq!(
            statuses.borrow().len(),
            2,
            "the departure requests a fresh answer"
        );
        *statuses.borrow()[1].borrow_mut() = Some(0);
        assert!(monitor.poll(
            &context,
            now + PARENT_RECEIPT_POLL + RUN_MONITOR_POLL,
            &mut spawn
        ));
    }

    #[test]
    fn a_parent_frame_starts_no_duty_for_a_rested_lingering_child() {
        use rimz::harness::parent_watch::{ParentWatchdog, ProbeConfirm, WatchdogSeed};
        let (_dir, context, _record) = fixture(rimz::store::run::RunStatus::Completed);
        let seed = WatchdogSeed {
            child_kind: AgentKind::new_unchecked("codex"),
            child_launch_id: "child".into(),
            parent_kind: AgentKind::new_unchecked("codex"),
            parent_refs: vec!["parent".into()],
            members: std::collections::BTreeMap::from([("parent".into(), false)]),
            parent_pane: None,
            child_pane: None,
            session_name: "room".into(),
            cursor: rimz::store::event_log::LogExtent {
                generation: 0,
                offset: 0,
            },
        };
        let live = seed.clone();
        let watch = ParentWatchdog::from_seed(seed, context.paths.clone(), move |_, _| {
            ProbeConfirm::Alive(Box::new(live.clone()))
        })
        .start();
        let now = Instant::now();
        let mut monitor = RunMonitor::new(true, StopPolicy::SubagentIdle, None, now);
        let calls = std::cell::Cell::new(0);
        let mut spawn = |_| {
            calls.set(calls.get() + 1);
            Ok(DutyChild::Fake(Rc::new(RefCell::new(Some(3)))))
        };
        assert!(!monitor.poll(&context, now, &mut spawn));
        assert!(!monitor.poll(&context, now + RUN_MONITOR_POLL, &mut spawn));
        rimz::store::event_log::append(
            &context.paths.events_log,
            &rimz::store::event::EventEnvelope::agent_lifecycle(
                context.paths.workspace_id.clone(),
                "room",
                "codex",
                "test",
                &rimz::agents::AgentLifecycleObservation::new(
                    Some("parent".into()),
                    rimz::agents::LifecycleSignal::TurnEnded {
                        errored: false,
                        parked_on_background: false,
                        turn_id: None,
                    },
                ),
            ),
        )
        .unwrap();
        watch.probe_now();
        assert!(!monitor.poll(&context, now + PARENT_RECEIPT_POLL, &mut spawn));
        assert_eq!(calls.get(), 1, "a parent frame is no receipt trigger");
        assert!(!watch.parent_ended());
    }

    #[test]
    fn promptless_reopen_never_holds_forever() {
        let (_dir, context, mut record) = fixture(rimz::store::run::RunStatus::Completed);
        record.report_to = rimz::store::run::ReportTo::Nobody;
        rimz::harness::run::create(&context.paths, &record).unwrap();
        let now = Instant::now();
        let mut monitor =
            RunMonitor::new(true, StopPolicy::SubagentIdle, Some(record.follow_ups), now);
        let mut spawn = |_| panic!("detached cleanup needs no helper");
        assert!(
            monitor.poll(&context, now, &mut spawn),
            "a wrapper without a follow-up message must release the reopen hold immediately (R5)"
        );
        assert_eq!(monitor.awaiting_reopen, None);
    }

    #[test]
    fn detached_terminal_cleanup_respects_reopen_and_waiter_without_helpers() {
        let (_dir, context, mut record) = fixture(rimz::store::run::RunStatus::Completed);
        record.report_to = rimz::store::run::ReportTo::Nobody;
        rimz::harness::run::create(&context.paths, &record).unwrap();
        let store = rimz::Store::open(context.paths.clone(), context.runtime.clone()).unwrap();
        let child = rimz::testkit::agent_state("codex", "child", jiff::Timestamp::now());
        let message = rimz::store::message::MessageRecord::new(
            context.paths.workspace_id.clone(),
            &child,
            "follow up".into(),
            rimz::store::message::DeliveryGate::Done,
        );
        store.queue_message(&message, "room").unwrap();
        let now = Instant::now();
        let mut monitor =
            RunMonitor::new(true, StopPolicy::SubagentIdle, Some(record.follow_ups), now)
                .with_follow_up_message(Some(message.message_id));
        let mut spawn = |_| panic!("detached cleanup needs no helper");
        assert!(!monitor.poll(&context, now, &mut spawn));
        record.follow_ups += 1;
        rimz::harness::run::create(&context.paths, &record).unwrap();
        assert!(monitor.poll(&context, now, &mut spawn));
        assert_eq!(monitor.awaiting_reopen, None);
    }

    #[test]
    fn untaken_follow_up_skips_linger_until_a_turn_opens() {
        use rimz::store::message::{DeliveryGate, MessageRecord, MessageStatus};
        use rimz::store::run::RunStatus;

        let (_dir, context, mut run) = fixture(RunStatus::Completed);
        let store = rimz::Store::open(context.paths.clone(), context.runtime.clone()).unwrap();
        let child = rimz::testkit::agent_state("codex", "child", jiff::Timestamp::now());
        let mut message = MessageRecord::new(
            context.paths.workspace_id.clone(),
            &child,
            "follow up".into(),
            DeliveryGate::Done,
        );
        message.status = MessageStatus::Queued;
        store.queue_message(&message, "room").unwrap();

        let now = Instant::now();
        let mut monitor =
            RunMonitor::new(true, StopPolicy::SubagentIdle, Some(run.follow_ups), now)
                .with_follow_up_message(Some(message.message_id.clone()));
        let calls = RefCell::new(Vec::new());
        let statuses = Rc::new(RefCell::new(Vec::new()));
        let children = statuses.clone();
        let mut spawn = |duty| {
            calls.borrow_mut().push(duty);
            let status = Rc::new(RefCell::new(None));
            children.borrow_mut().push(status.clone());
            Ok(DutyChild::Fake(status))
        };

        assert!(!monitor.poll(&context, now, &mut spawn));
        assert!(
            calls.borrow().is_empty(),
            "queued follow-up holds before receipt"
        );

        store
            .cancel_message(&message.message_id, "room", "expired")
            .unwrap();
        let after_expire = now + RUN_MONITOR_POLL;
        assert!(!monitor.poll(&context, after_expire, &mut spawn));
        assert_eq!(
            *calls.borrow(),
            vec![Duty::Receipt {
                run_id: context.run_id.clone(),
                report: true,
                bound_at: None,
                skip_linger: true,
            }],
            "untaken follow-up settlement must ask receipt to skip linger"
        );

        // Receipt holds (e.g. pane focused), then a turn opens and finishes.
        *statuses.borrow()[0].borrow_mut() = Some(3);
        let turn_open = after_expire + RUN_MONITOR_POLL;
        assert!(!monitor.poll(&context, turn_open, &mut spawn));
        run.status = RunStatus::Running;
        run.follow_ups += 1;
        run.updated_at = jiff::Timestamp::now();
        rimz::harness::run::create(&context.paths, &run).unwrap();
        assert!(!monitor.poll(&context, turn_open + RUN_MONITOR_POLL, &mut spawn));

        run.status = RunStatus::Completed;
        run.updated_at = run
            .updated_at
            .checked_add(jiff::SignedDuration::from_secs(1))
            .unwrap();
        rimz::harness::run::create(&context.paths, &run).unwrap();
        assert!(!monitor.poll(&context, after_expire + PARENT_RECEIPT_POLL, &mut spawn));
        assert_eq!(
            calls.borrow().last(),
            Some(&Duty::Receipt {
                run_id: context.run_id.clone(),
                report: true,
                bound_at: None,
                skip_linger: false,
            }),
            "a turn opened afterward must end the linger exemption"
        );

        // Same-poll reopen-and-finish while an untaken skip-linger receipt is in flight:
        // the in-flight skip-linger receipt must not close the pane, and the next receipt
        // must linger normally.
        let (_dir2, context2, mut run2) = fixture(RunStatus::Completed);
        let mut monitor2 =
            RunMonitor::new(true, StopPolicy::SubagentIdle, Some(run2.follow_ups), now)
                .with_follow_up_message(Some(rimz::ids::MessageId::new()));
        let calls2 = RefCell::new(Vec::new());
        let in_flight = Rc::new(RefCell::new(None));
        let in_flight_handle = in_flight.clone();
        let mut spawn2 = |duty| {
            calls2.borrow_mut().push(duty);
            Ok(DutyChild::Fake(in_flight_handle.clone()))
        };
        assert!(!monitor2.poll(&context2, now, &mut spawn2));
        assert_eq!(
            *calls2.borrow(),
            vec![Duty::Receipt {
                run_id: context2.run_id.clone(),
                report: true,
                bound_at: None,
                skip_linger: true,
            }]
        );
        // Turn opened and finished between polls while receipt returned 0.
        *in_flight.borrow_mut() = Some(0);
        run2.follow_ups += 1;
        rimz::harness::run::create(&context2.paths, &run2).unwrap();
        assert!(
            !monitor2.poll(&context2, now + RUN_MONITOR_POLL, &mut spawn2),
            "in-flight skip-linger receipt cannot close after a turn opened"
        );
        assert!(!monitor2.poll(&context2, now + PARENT_RECEIPT_POLL, &mut spawn2));
        assert_eq!(
            calls2.borrow().last(),
            Some(&Duty::Receipt {
                run_id: context2.run_id.clone(),
                report: false,
                bound_at: None,
                skip_linger: false,
            })
        );
    }

    #[test]
    fn taken_follow_up_and_promptless_reopen_keep_linger() {
        use rimz::store::message::{DeliveryGate, MessageRecord};
        use rimz::store::run::RunStatus;

        let now = Instant::now();

        // 1. Taken follow-up that opens a turn and later finishes keeps linger.
        let (_dir, context, mut run) = fixture(RunStatus::Completed);
        let store = rimz::Store::open(context.paths.clone(), context.runtime.clone()).unwrap();
        let child = rimz::testkit::agent_state("codex", "child", jiff::Timestamp::now());
        let message = MessageRecord::new(
            context.paths.workspace_id.clone(),
            &child,
            "follow up".into(),
            DeliveryGate::Done,
        );
        store.queue_message(&message, "room").unwrap();
        let mut monitor =
            RunMonitor::new(true, StopPolicy::SubagentIdle, Some(run.follow_ups), now)
                .with_follow_up_message(Some(message.message_id));
        let calls = RefCell::new(Vec::new());
        let mut spawn = |duty| {
            calls.borrow_mut().push(duty);
            Ok(DutyChild::Fake(Rc::new(RefCell::new(Some(3)))))
        };
        assert!(!monitor.poll(&context, now, &mut spawn));
        assert!(calls.borrow().is_empty());
        run.follow_ups += 1;
        run.status = RunStatus::Running;
        rimz::harness::run::create(&context.paths, &run).unwrap();
        assert!(!monitor.poll(&context, now + RUN_MONITOR_POLL, &mut spawn));
        assert!(calls.borrow().is_empty());
        run.status = RunStatus::Completed;
        run.updated_at = run
            .updated_at
            .checked_add(jiff::SignedDuration::from_secs(1))
            .unwrap();
        rimz::harness::run::create(&context.paths, &run).unwrap();
        assert!(!monitor.poll(&context, now + 2 * RUN_MONITOR_POLL, &mut spawn));
        assert_eq!(
            *calls.borrow(),
            vec![Duty::Receipt {
                run_id: context.run_id.clone(),
                report: true,
                bound_at: None,
                skip_linger: false,
            }],
            "taken follow-up must still linger"
        );

        // 2. Taken follow-up that opened and completed before the hold was polled keeps linger.
        let (_dir, context, mut run) = fixture(RunStatus::Completed);
        let initial_ordinal = run.follow_ups;
        run.follow_ups += 1;
        rimz::harness::run::create(&context.paths, &run).unwrap();
        let mut monitor =
            RunMonitor::new(true, StopPolicy::SubagentIdle, Some(initial_ordinal), now)
                .with_follow_up_message(Some(rimz::ids::MessageId::new()));
        let mut calls = Vec::new();
        let mut spawn = |duty| {
            calls.push(duty);
            Ok(DutyChild::Fake(Rc::new(RefCell::new(Some(3)))))
        };
        assert!(!monitor.poll(&context, now, &mut spawn));
        assert_eq!(
            calls,
            vec![Duty::Receipt {
                run_id: context.run_id.clone(),
                report: true,
                bound_at: None,
                skip_linger: false,
            }],
            "follow-up already taken before poll must still linger"
        );

        // 3. Promptless reopen (no follow-up message) and ordinary finished child keep linger.
        for awaiting in [None, Some(0)] {
            let (_dir, context, _run) = fixture(RunStatus::Completed);
            let mut monitor = RunMonitor::new(true, StopPolicy::SubagentIdle, awaiting, now);
            let mut calls = Vec::new();
            let mut spawn = |duty| {
                calls.push(duty);
                Ok(DutyChild::Fake(Rc::new(RefCell::new(Some(3)))))
            };
            assert!(!monitor.poll(&context, now, &mut spawn));
            assert_eq!(
                calls,
                vec![Duty::Receipt {
                    run_id: context.run_id.clone(),
                    report: true,
                    bound_at: None,
                    skip_linger: false,
                }],
                "awaiting={awaiting:?} without a follow-up must still linger"
            );
        }
    }
}

#[cfg(unix)]
mod hibernate_hold_tests {
    use super::*;
    use std::io::Write as _;
    use std::os::fd::AsFd as _;
    use std::os::unix::net::{UnixDatagram, UnixStream};

    fn hold_fixture() -> (
        tempfile::TempDir,
        rimz::StatePaths,
        rimz::RuntimePaths,
        rimz::ids::PaneId,
        AgentKind,
        AgentSessionId,
        UnixDatagram,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let id = rimz::WorkspaceId::from_project_root(dir.path());
        let paths = rimz::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
        let runtime = rimz::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
        let pane: rimz::ids::PaneId = "tmux:%5".parse().unwrap();
        let kind = AgentKind::new_unchecked("claude");
        let agent_id = AgentSessionId::from("sess-hold");
        let sock_path = runtime.wrapper_control_socket_path(&pane);
        std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
        let sock = UnixDatagram::bind(&sock_path).unwrap();
        sock.set_nonblocking(true).unwrap();
        rimz::store::hibernate::record(
            &paths,
            rimz::store::hibernate::Entry {
                kind: kind.clone(),
                agent_id: agent_id.clone(),
                pane_id: pane.clone(),
                since: jiff::Timestamp::UNIX_EPOCH,
                reclaimed_bytes: 0,
                wake_error: None,
                wake_retry: None,
                restart: None,
                stage: rimz::store::hibernate::Stage::Hibernating,
                wrapper_pid: Some(std::process::id()),
                wrapper_start: None,
            },
        )
        .unwrap();
        (dir, paths, runtime, pane, kind, agent_id, sock)
    }

    #[test]
    fn hold_loop_resumes_on_keypress_consumes_byte_and_restores_termios() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let pty = nix::pty::openpty(None, None).unwrap();
        let original = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();

        let mut master = std::fs::File::from(pty.master);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            master.write_all(b"k").unwrap();
            master.flush().unwrap();
            master
        });

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            Some(pty.slave.as_fd()),
            sig_rx.as_fd(),
            None,
            Duration::from_millis(200),
            &mut None,
            &mut |_, _| {},
        )
        .unwrap();
        let _master = writer.join().unwrap();
        assert_eq!(outcome, HoldExit::Resume);
        assert!(
            rimz::store::hibernate::read(&paths).is_empty(),
            "keypress wake must withdraw the hibernating entry"
        );
        let restored = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
        assert_eq!(
            restored, original,
            "hold loop must restore termios before resuming"
        );
        // The wake keypress must have been consumed so it never leaks into the resumed provider.
        let pending = rustix::io::ioctl_fionread(&pty.slave).unwrap_or(0);
        assert_eq!(pending, 0, "wake keypress must be consumed");
    }

    #[test]
    fn hold_loop_treats_ctrl_c_as_wake_key_without_closing_pane() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let pty = nix::pty::openpty(None, None).unwrap();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();

        let mut master = std::fs::File::from(pty.master);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            master.write_all(&[0x03]).unwrap();
            master.flush().unwrap();
            master
        });

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            Some(pty.slave.as_fd()),
            sig_rx.as_fd(),
            None,
            Duration::from_millis(200),
            &mut None,
            &mut |_, _| {},
        )
        .unwrap();
        let _master = writer.join().unwrap();
        assert_eq!(
            outcome,
            HoldExit::Resume,
            "Ctrl-C must wake rather than close the hibernating pane"
        );
    }

    #[test]
    fn hold_loop_resumes_on_entry_withdrawal_via_nudge_and_via_poll() {
        for send_nudge in [true, false] {
            let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
            let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
            sig_rx.set_nonblocking(true).unwrap();

            let paths_bg = paths.clone();
            let runtime_bg = runtime.clone();
            let pane_bg = pane.clone();
            let kind_bg = kind.clone();
            let id_bg = agent_id.clone();
            let trigger = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                rimz::store::hibernate::withdraw(&paths_bg, &kind_bg, &id_bg).unwrap();
                if send_nudge {
                    let sender = UnixDatagram::unbound().unwrap();
                    let _ = sender.send_to(b"w", runtime_bg.wrapper_control_socket_path(&pane_bg));
                }
            });

            let outcome = hold_loop_with(
                &paths,
                &runtime,
                &pane,
                &kind,
                &agent_id,
                &sock,
                None,
                sig_rx.as_fd(),
                None,
                Duration::from_millis(80),
                &mut None,
                &mut |_, _| {},
            )
            .unwrap();
            trigger.join().unwrap();
            assert_eq!(
                outcome,
                HoldExit::Resume,
                "withdrawal with send_nudge={send_nudge} must resume"
            );
        }
    }

    #[test]
    fn hold_loop_resumes_and_withdraws_its_entry_once_an_older_binary_strips_it() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();
        // The merge base's typed rewrite keeps only the swap fields and the empty scope.
        let stripped = serde_json::json!({
            "kind": kind,
            "agent_id": agent_id,
            "pane_id": pane,
            "scope": "",
            "provider_pid": 0,
            "frozen_at": jiff::Timestamp::UNIX_EPOCH,
            "reclaimed_bytes": 0,
            "anon_at_freeze": 0,
            "step": 0,
            "wake_error": null,
        });
        std::fs::write(
            &paths.hibernation,
            serde_json::to_vec(&serde_json::json!({ "version": 1, "entries": [stripped] }))
                .unwrap(),
        )
        .unwrap();

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            None,
            sig_rx.as_fd(),
            None,
            Duration::from_millis(40),
            &mut None,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome, HoldExit::Resume);
        assert!(
            rimz::store::hibernate::read(&paths).is_empty(),
            "the resume withdraws the stripped entry"
        );
    }

    #[test]
    fn hold_loop_closes_on_signal_and_ignores_withdrawal_marked_closing() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let (sig_rx, mut sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();

        let signal_sent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signal_sent_bg = std::sync::Arc::clone(&signal_sent);
        let paths_bg = paths.clone();
        let pane_bg = pane.clone();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            rimz::harness::hibernate::withdraw_pane_for_close(&paths_bg, &pane_bg).unwrap();
            std::thread::sleep(Duration::from_millis(120));
            signal_sent_bg.store(true, std::sync::atomic::Ordering::Release);
            let _ = sig_tx.write_all(b"x");
        });

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            None,
            sig_rx.as_fd(),
            None,
            Duration::from_millis(40),
            &mut None,
            &mut |_, _| {},
        )
        .unwrap();
        let closed_after_signal = signal_sent.load(std::sync::atomic::Ordering::Acquire);
        closer.join().unwrap();
        assert!(
            closed_after_signal,
            "hold loop must stay parked after withdraw_pane_for_close until cleanup signal arrives"
        );
        assert_eq!(
            outcome,
            HoldExit::Close,
            "withdraw_pane_for_close followed by pane close must not resume a provider"
        );
    }

    #[test]
    fn exec_card_handle_follows_card_rule_and_survives_relaunch_request() {
        let mut agent = rimz::agents::AgentState::stub(
            "codex",
            "sess-perf",
            rimz::agents::AgentStatus::Success,
        );
        agent.name = Some("perf".to_owned());
        agent.name_explicit = true;
        agent.profile = Some("workflow~coder".to_owned());
        let posture = rimz::harness::resume::ResumePosture::default();
        let action = rimz::harness::launch::ExecAction::Resume {
            session_id: "sess-perf".to_owned(),
            extra_args: Vec::new(),
        };
        let req =
            rimz::launcher::swap::relaunch_request(&agent, &posture, action.clone(), None, None);
        assert_eq!(
            super::super::exec_card_handle(&req.identity).as_deref(),
            Some("perf")
        );

        // Role wins over explicit name and profile.
        agent.role = Some("reviewer".to_owned());
        let req =
            rimz::launcher::swap::relaunch_request(&agent, &posture, action.clone(), None, None);
        assert_eq!(
            super::super::exec_card_handle(&req.identity).as_deref(),
            Some("reviewer")
        );

        // Minted non-explicit name falls through to display profile name, else None.
        agent.role = None;
        agent.name_explicit = false;
        let req =
            rimz::launcher::swap::relaunch_request(&agent, &posture, action.clone(), None, None);
        assert_eq!(
            super::super::exec_card_handle(&req.identity).as_deref(),
            Some("coder")
        );

        agent.profile = None;
        let req = rimz::launcher::swap::relaunch_request(&agent, &posture, action, None, None);
        assert_eq!(super::super::exec_card_handle(&req.identity), None);
    }

    #[test]
    fn hold_loop_redraws_on_sigwinch_pipe_and_keeps_signal_pipe_close() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let pty = nix::pty::openpty(None, None).unwrap();
        rustix::termios::tcsetwinsize(
            &pty.master,
            rustix::termios::Winsize {
                ws_row: 13,
                ws_col: 72,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .unwrap();
        let (sig_rx, mut sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();
        let (winch_rx, mut winch_tx) = UnixStream::pair().unwrap();
        winch_rx.set_nonblocking(true).unwrap();

        let (resized_tx, resized_rx) = std::sync::mpsc::channel();
        let master_fd = pty.master;
        let driver = std::thread::spawn(move || {
            rustix::termios::tcsetwinsize(
                &master_fd,
                rustix::termios::Winsize {
                    ws_row: 12,
                    ws_col: 36,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                },
            )
            .unwrap();
            winch_tx.write_all(b"w").unwrap();
            resized_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("hold loop should record resize before close");
            sig_tx.write_all(b"x").unwrap();
            master_fd
        });

        let mut observed_resizes = Vec::new();
        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            Some(pty.slave.as_fd()),
            sig_rx.as_fd(),
            Some(winch_rx.as_fd()),
            Duration::from_secs(1),
            &mut None,
            &mut |resized, _| {
                if resized {
                    let ws = rustix::termios::tcgetwinsize(&pty.slave).unwrap();
                    observed_resizes.push((ws.ws_col, ws.ws_row));
                    let _ = resized_tx.send(());
                }
            },
        )
        .unwrap();
        let _master = driver.join().unwrap();
        assert_eq!(
            outcome,
            HoldExit::Close,
            "signal pipe index 0 must still close even when a SIGWINCH pipe is attached"
        );
        assert_eq!(
            observed_resizes,
            vec![(36, 12)],
            "SIGWINCH pipe must trigger an immediate resize redraw with updated winsize"
        );
    }

    #[test]
    fn hold_loop_ignores_terminal_reports_and_wakes_on_key_next_to_report() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let pty = nix::pty::openpty(None, None).unwrap();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();

        let (tick_tx, tick_rx) = std::sync::mpsc::channel();
        let mut master = std::fs::File::from(pty.master);
        let driver = std::thread::spawn(move || {
            master.write_all(b"\x1b[?997;1n").unwrap();
            master.flush().unwrap();
            master.write_all(b"\x1b").unwrap();
            master.flush().unwrap();
            std::thread::sleep(Duration::from_millis(10));
            master.write_all(b"[?997;2n").unwrap();
            master.flush().unwrap();
            master
                .write_all(b"\x1b[O\x1b[?997;2n\x1b[?997;1n\x1b[?997;2n\x1b[?997;1n")
                .unwrap();
            master.flush().unwrap();
            tick_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("hold loop must stay asleep through reports and tick");
            tick_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("hold loop must stay asleep for a second tick after reports");
            master.write_all(b"\x1b[?997;1nQXYZ").unwrap();
            master.flush().unwrap();
            master
        });

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            Some(pty.slave.as_fd()),
            sig_rx.as_fd(),
            None,
            Duration::from_millis(40),
            &mut None,
            &mut |_, _| {
                let _ = tick_tx.send(());
            },
        )
        .unwrap();
        let _master = driver.join().unwrap();
        assert_eq!(outcome, HoldExit::Resume);
        let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 1, "one wake record per wake: {log}");
        let record: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
        assert_eq!(record["event"], "wake");
        assert_eq!(record["trigger"], "key");
        assert_eq!(record["input_bytes"], 4);
        assert!(
            !log.contains("QXYZ") && !log.contains("?997"),
            "wake log must never contain raw terminal input bytes: {log}"
        );
    }

    #[test]
    fn hold_loop_wakes_on_lone_esc_after_hold_deadline() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let pty = nix::pty::openpty(None, None).unwrap();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();

        let mut master = std::fs::File::from(pty.master);
        let driver = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            master.write_all(b"\x1b").unwrap();
            master.flush().unwrap();
            master
        });

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            Some(pty.slave.as_fd()),
            sig_rx.as_fd(),
            None,
            Duration::from_secs(5),
            &mut None,
            &mut |_, _| {},
        )
        .unwrap();
        let _master = driver.join().unwrap();
        assert_eq!(outcome, HoldExit::Resume);
        let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
        let record: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
        assert_eq!(record["trigger"], "key");
        assert_eq!(record["input_bytes"], 1);
    }

    #[test]
    fn hold_loop_ignores_unreadable_record_on_poll_and_wakes_on_nudge() {
        for bad_record in [
            b"not-json".as_slice(),
            br#"{"version":2,"entries":[]}"#,
            br#"{"version":1,"entries":[{"kind":"claude","agent_id":"a","pane_id":"tmux:%5","frozen_at":"1970-01-01T00:00:00Z","reclaimed_bytes":0,"stage":"future"}]}"#,
        ] {
            let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
            std::fs::write(&paths.hibernation, bad_record).unwrap();
            let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
            sig_rx.set_nonblocking(true).unwrap();

            let (tick_tx, tick_rx) = std::sync::mpsc::channel();
            let sock_path = runtime.wrapper_control_socket_path(&pane);
            let driver = std::thread::spawn(move || {
                for _ in 0..3 {
                    tick_rx
                        .recv_timeout(Duration::from_secs(3))
                        .expect("unreadable record must not wake on periodic poll");
                }
                let sender = UnixDatagram::unbound().unwrap();
                sender.send_to(b"w", &sock_path).unwrap();
            });

            let outcome = hold_loop_with(
                &paths,
                &runtime,
                &pane,
                &kind,
                &agent_id,
                &sock,
                None,
                sig_rx.as_fd(),
                None,
                Duration::from_millis(25),
                &mut None,
                &mut |_, _| {
                    let _ = tick_tx.send(());
                },
            )
            .unwrap();
            driver.join().unwrap();
            assert_eq!(outcome, HoldExit::Resume);
            let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
            assert_eq!(log.lines().count(), 1);
            let record: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
            assert_eq!(record["trigger"], "missing_record");
            assert!(record.get("input_bytes").is_none());
        }
    }

    #[test]
    fn hold_loop_records_missing_record_when_entry_disappears_without_pending_wake() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();
        rimz::store::hibernate::withdraw(&paths, &kind, &agent_id).unwrap();

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            None,
            sig_rx.as_fd(),
            None,
            Duration::from_millis(25),
            &mut None,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome, HoldExit::Resume);
        let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 1);
        let record: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
        assert_eq!(record["trigger"], "missing_record");
        assert!(record.get("input_bytes").is_none());
    }

    #[test]
    fn hold_loop_rests_and_writes_back_an_entry_the_record_refused() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();
        let entry = rimz::store::hibernate::read(&paths).remove(0);
        std::fs::write(&paths.hibernation, "broken").unwrap();
        rimz::harness::hibernate::record_wake_pending(
            &runtime,
            &pane,
            &kind,
            &agent_id,
            Some(std::process::id()),
            None,
            true,
            None,
        );

        let mut unrecorded = Some(entry.clone());
        let mut ticks = 0;
        let mut written_back = false;
        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            None,
            sig_rx.as_fd(),
            None,
            Duration::from_millis(10),
            &mut unrecorded,
            &mut |_, _| {
                ticks += 1;
                if ticks == 3 {
                    std::fs::remove_file(&paths.hibernation).unwrap();
                }
                if rimz::store::hibernate::read(&paths) == [entry.clone()] {
                    written_back = true;
                    assert_eq!(
                        rimz::harness::hibernate::requested_wake(&runtime, &pane),
                        (false, None),
                        "the failed wake's marker outlived the entry that ends it"
                    );
                    rimz::store::hibernate::withdraw(&paths, &kind, &agent_id).unwrap();
                }
            },
        )
        .unwrap();
        assert_eq!(outcome, HoldExit::Resume);
        assert!(
            written_back,
            "the hold woke instead of writing its entry back"
        );
        assert_eq!(unrecorded, None);
    }

    #[test]
    fn a_key_wakes_with_the_order_that_came_with_it() {
        for woken_outside in [false, true] {
            let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
            let pty = nix::pty::openpty(None, None).unwrap();
            let mut master = std::fs::File::from(pty.master);
            let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
            sig_rx.set_nonblocking(true).unwrap();
            let order = super::super::super::tests::restart_order(1, false);
            let mut entry = rimz::store::hibernate::read(&paths).remove(0);
            entry.restart = Some(order.clone());
            let mut ordered = false;

            let outcome = hold_loop_with(
                &paths,
                &runtime,
                &pane,
                &kind,
                &agent_id,
                &sock,
                Some(pty.slave.as_fd()),
                sig_rx.as_fd(),
                None,
                Duration::from_millis(100),
                &mut None,
                &mut |_, _| {
                    if std::mem::replace(&mut ordered, true) {
                        return;
                    }
                    if woken_outside {
                        rimz::harness::hibernate::record_wake_pending(
                            &runtime,
                            &pane,
                            &kind,
                            &agent_id,
                            Some(std::process::id()),
                            None,
                            false,
                            Some(order.clone()),
                        );
                        rimz::store::hibernate::withdraw(&paths, &kind, &agent_id).unwrap();
                    } else {
                        rimz::store::hibernate::record(&paths, entry.clone()).unwrap();
                    }
                    master.write_all(b"k").unwrap();
                },
            )
            .unwrap();
            assert_eq!(outcome, HoldExit::Resume);
            assert_eq!(
                rimz::harness::hibernate::requested_wake(&runtime, &pane),
                (false, Some(order)),
                "woken outside: {woken_outside}"
            );
            assert_eq!(rimz::store::hibernate::read(&paths), []);
        }
    }

    #[test]
    fn hold_loop_does_not_duplicate_wake_log_when_pending_wake_already_logged() {
        let (_dir, paths, runtime, pane, kind, agent_id, sock) = hold_fixture();
        let (sig_rx, _sig_tx) = UnixStream::pair().unwrap();
        sig_rx.set_nonblocking(true).unwrap();
        let pid = std::process::id();
        rimz::harness::hibernate::record_wake_pending(
            &runtime,
            &pane,
            &kind,
            &agent_id,
            Some(pid),
            rimz::proc::process_start_token(pid),
            false,
            None,
        );
        rimz::store::hibernate::withdraw(&paths, &kind, &agent_id).unwrap();

        let outcome = hold_loop_with(
            &paths,
            &runtime,
            &pane,
            &kind,
            &agent_id,
            &sock,
            None,
            sig_rx.as_fd(),
            None,
            Duration::from_millis(25),
            &mut None,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome, HoldExit::Resume);
        assert!(
            !paths.audit_path("hibernate.log.jsonl").exists(),
            "hold loop must not append a duplicate wake record when WakePending stands"
        );
    }
}

#[cfg(unix)]
#[test]
fn only_a_retried_automatic_wake_is_a_recovery() {
    let stamped = jiff::Timestamp::from_second(1_000).unwrap();
    let request = |automatic: bool, refusals: Option<u32>| {
        let mut request = minimal_exec_request(
            "claude",
            rimz::harness::launch::ExecAction::Resume {
                session_id: "sess-1".to_owned(),
                extra_args: Vec::new(),
            },
        );
        request.hibernate_wake = Some(rimz::harness::launch::HibernateWakeContext {
            since: stamped,
            reclaimed_bytes: 0,
            entered_worktree: None,
            close_pane_on_exit: false,
            wake_retry: refusals.map(|refusals| rimz::agents::state::WakeRetry {
                refusals,
                next_at: stamped,
            }),
            restart: None,
            session: None,
            automatic,
        });
        request
    };
    for (automatic, refusals) in [(false, None), (false, Some(2)), (true, None)] {
        assert!(
            WakeRecovery::of(&request(automatic, refusals)).is_none(),
            "automatic {automatic}, refusals {refusals:?}"
        );
    }
    let resumed = request(true, Some(2));
    let mut fresh = resumed.clone();
    fresh.action = rimz::harness::launch::ExecAction::Launch {
        prompt: None,
        extra_args: Vec::new(),
    };
    fresh.hibernate_wake.as_mut().unwrap().session = Some("sess-1".into());
    for request in [resumed, fresh] {
        let recovery = WakeRecovery::of(&request).expect("a retried automatic wake");
        assert_eq!(
            (
                recovery.refusals,
                recovery.label.as_str(),
                recovery.agent_id.as_str()
            ),
            (2, "@claude", "sess-1")
        );
    }
}
