use super::*;
use std::io::{BufRead, BufReader};

#[test]
fn server_drop_kills_its_descendants() {
    let config = serde_json::from_value(json!({"command": ["sh", "-c", "sleep 60 & echo $!; wait"], "extensions": ["rs"], "root-markers": ["Cargo.toml"]})).unwrap();
    let mut server = server::spawn(std::path::Path::new("/"), &config).unwrap();
    let pid = server.child.id();
    let mut line = String::new();
    BufReader::new(server.child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let child: u32 = line.trim().parse().unwrap();
    let token = crate::proc::process_start_token(child).unwrap();
    drop(server);
    for _ in 0..100 {
        if crate::proc::process_liveness(child, Some(&token)) != crate::proc::ProcessLiveness::Live
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        crate::proc::process_liveness(pid, None),
        crate::proc::ProcessLiveness::Dead
    );
    assert_eq!(
        crate::proc::process_liveness(child, Some(&token)),
        crate::proc::ProcessLiveness::Dead
    );
}

fn dormant_model(reason: Option<StopReason>) -> Model {
    test_shared(
        State::Dormant {
            since_ms: 42,
            reason,
        },
        mpsc::channel().0,
    )
    .model
    .into_inner()
    .unwrap()
}

#[test]
fn restart_resets_the_not_ready_stretch_to_the_new_lifetime() {
    let root = tempfile::tempdir().unwrap();
    let request = ServeRequest {
        root: root.path().into(),
        project: root.path().into(),
        server: "rust".into(),
        config: serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
        policy: Default::default(),
        eager: true,
        settings_hash: "s".into(),
    };
    let shared = test_shared(
        State::Dormant {
            since_ms: 42,
            reason: Some(StopReason::Idle),
        },
        mpsc::channel().0,
    );
    {
        let mut model = shared.model();
        model.entry.root = request.root.clone();
        model.entry.started_at_ms = 1;
        model.not_ready_since_ms = 2;
    }

    assert!(prepare_start(&shared, &request, true).unwrap());
    let model = shared.model();
    assert_eq!(model.entry.state, State::Starting);
    assert!(model.entry.started_at_ms > 2);
    assert_eq!(model.not_ready_since_ms, model.entry.started_at_ms);
    std::fs::remove_dir_all(registry::directory(&request.root, &request.server).unwrap()).unwrap();
}

#[test]
fn forced_retire_transitions_dormant_and_blocks_prepare_start() {
    let root = tempfile::tempdir().unwrap();
    let request = ServeRequest {
        root: root.path().into(),
        project: root.path().into(),
        server: "rust".into(),
        config: serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
        policy: Default::default(),
        eager: true,
        settings_hash: "s".into(),
    };
    let shared = test_shared(
        State::Dormant {
            since_ms: 42,
            reason: Some(StopReason::Idle),
        },
        mpsc::channel().0,
    );
    {
        let mut model = shared.model();
        model.entry.root = request.root.clone();
        model.start_requested = true;
        assert!(model.force_retire(StopReason::Untrusted));
        assert!(!model.start_requested);
        assert_eq!(model.forced_retire, Some(StopReason::Untrusted));
        assert!(model.request_phase == RequestPhase::Closing);
        assert_eq!(model.stop_epoch, 1);
        assert!(matches!(
            model.entry.state,
            State::Dormant {
                reason: Some(StopReason::Untrusted),
                ..
            }
        ));
        assert!(!model.force_retire(StopReason::Untrusted));
    }
    assert!(!prepare_start(&shared, &request, true).unwrap());
    assert!(matches!(
        shared.model().entry.state,
        State::Dormant {
            reason: Some(StopReason::Untrusted),
            ..
        }
    ));

    let mut stopped = dormant_model(None);
    stopped.entry.state = State::Stopped {
        reason: StopReason::CheckoutRemoved,
        at_ms: 1,
    };
    assert!(!stopped.force_retire(StopReason::Untrusted));
    assert!(stopped.forced_retire.is_none());
}

#[test]
fn eager_prepare_start_honors_hand_stop_after_publish() {
    let root = tempfile::tempdir().unwrap();
    let request = ServeRequest {
        root: root.path().into(),
        project: root.path().into(),
        server: "rust".into(),
        config: serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
        policy: Default::default(),
        eager: true,
        settings_hash: "s".into(),
    };
    let shared = test_shared(State::Starting, mpsc::channel().0);
    shared.model().entry.root = request.root.clone();
    shared.stop(StopReason::StoppedByHand);
    shared.model().start_requested = true;

    let admitted = prepare_start(&shared, &request, true).unwrap();
    let _ = std::fs::remove_dir_all(registry::directory(&request.root, &request.server).unwrap());
    assert!(!admitted);
    let model = shared.model();
    assert!(matches!(
        model.entry.state,
        State::Dormant {
            reason: Some(StopReason::StoppedByHand),
            ..
        }
    ));
    assert!(model.start_requested);
}

#[test]
fn retirement_waits_for_dormancy_without_start_or_editor() {
    let dormant = dormant_model(None).entry.state;
    let cases = [
        (true, dormant.clone(), false, false),
        (false, dormant.clone(), false, false),
        (true, State::Starting, false, false),
        (true, State::Indexing, false, false),
        (true, State::Ready, false, false),
        (true, dormant.clone(), true, false),
        (true, dormant.clone(), false, true),
        (true, dormant, true, true),
    ];
    assert_eq!(
        cases.map(|(retiring, state, start_requested, attached)| {
            let mut model = dormant_model(None);
            model.retiring = retiring;
            model.entry.state = state;
            model.start_requested = start_requested;
            if attached {
                model.entry.attached.push(registry::AttachedEditor {
                    pid: 1,
                    name: None,
                    since_ms: 0,
                    open: Vec::new(),
                });
            }
            model.should_retire()
        }),
        [true, false, false, false, false, false, false, false]
    );
}

#[test]
fn hand_stop_acknowledges_a_dormant_crash_or_memory_pressure() {
    for (dormant, stop, expected) in [
        (
            Some(StopReason::Crashed),
            StopReason::StoppedByHand,
            Some(StopReason::StoppedByHand),
        ),
        (
            Some(StopReason::MemoryPressure),
            StopReason::StoppedByHand,
            Some(StopReason::StoppedByHand),
        ),
        (
            Some(StopReason::Crashed),
            StopReason::Idle,
            Some(StopReason::Crashed),
        ),
        (
            Some(StopReason::Idle),
            StopReason::StoppedByHand,
            Some(StopReason::Idle),
        ),
        (
            Some(StopReason::Evicted),
            StopReason::StoppedByHand,
            Some(StopReason::Evicted),
        ),
        (None, StopReason::StoppedByHand, None),
    ] {
        let mut model = dormant_model(dormant);
        model.stop(stop);
        assert_eq!(
            model.entry.state,
            State::Dormant {
                since_ms: 42,
                reason: expected
            },
            "{stop} on dormant {dormant:?}"
        );
        assert_eq!(model.stop_epoch, 0, "a dormant entry has nothing to stop");
    }
    let mut tearing_down = dormant_model(Some(StopReason::Crashed));
    tearing_down.transport = Some(Transport::start(
        std::io::empty(),
        Vec::<u8>::new(),
        Arc::new(Mutex::new(Settings {
            kind: LspServerKind::RustAnalyzer,
            options: Value::Null,
            editor_check_on_save: None,
            folders: Value::Null,
        })),
        |_| {},
        || {},
    ));
    tearing_down.stop(StopReason::StoppedByHand);
    assert_eq!(
        tearing_down.entry.state,
        State::Dormant {
            since_ms: 42,
            reason: Some(StopReason::Crashed)
        },
        "serve has yet to record the crash while the lifetime tears down"
    );
}

#[test]
fn lifetime_prefers_transport_write_error_over_run_error() {
    let root = tempfile::tempdir().unwrap();
    let init_reply = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
    let server_req = r#"{"jsonrpc":"2.0","id":99,"method":"window/workDoneProgress/create","params":{"token":"t"}}"#;
    let script = format!(
        "IFS=: read -r _ len; len=$(printf '%s' \"$len\" | tr -dc '0-9'); \
         read -r _; dd bs=1 count=\"$len\" >/dev/null 2>&1; \
         exec <&-; \
         printf 'Content-Length: {}\\r\\n\\r\\n%sContent-Length: {}\\r\\n\\r\\n%s' '{}' '{}'; \
         sleep 30",
        init_reply.len(),
        server_req.len(),
        init_reply,
        server_req
    );
    let request = ServeRequest {
        root: root.path().into(),
        project: root.path().into(),
        server: "rust".into(),
        config: serde_json::from_value(json!({
            "command": ["sh", "-c", script],
            "extensions": ["rs"],
            "root-markers": []
        }))
        .unwrap(),
        policy: Default::default(),
        eager: true,
        settings_hash: "s".into(),
    };
    struct RegistryCleanup(std::path::PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RegistryCleanup(registry::directory(&request.root, &request.server).unwrap());

    let pid = std::process::id();
    let (router_tx, _router_rx) = mpsc::channel();
    let shared = Arc::new(test_shared(State::Starting, router_tx));
    {
        let mut model = shared.model();
        model.entry.root = request.root.clone();
        model.entry.broker_pid = pid;
        model.entry.broker_start_token = crate::proc::process_start_token(pid).unwrap();
    }

    let result = lifetime(&shared, &request, 1);
    assert!(
        result.is_err(),
        "run must return an error when initialized fails on a closed transport: {result:?}"
    );
    let (write_error, crash) = {
        let model = shared.model();
        let write_error = model
            .transport
            .as_ref()
            .and_then(|transport| transport.write_error());
        (write_error, model.entry.last_crash.clone())
    };

    let write_error = write_error.expect("transport must record the broken-pipe write error");
    let crash = crash.expect("lifetime must record last_crash");
    assert_eq!(
        crash.error.as_deref(),
        Some(write_error.as_str()),
        "last_crash.error must prefer the transport write error over run's generic error"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn broker_replaces_dead_foreign_socket_and_preserves_live_foreign_socket() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let foreign_token = format!("ns:{current_ns}9:42");

    let root = tempfile::tempdir().unwrap();
    let mut dead = Entry {
        nonce: "dead".into(),
        root: root.path().join("dead-repo"),
        project: None,
        server: "rust".into(),
        kind: None,
        editor_check_on_save: None,
        broker_pid: 999_999,
        broker_start_token: foreign_token.clone(),
        broker_build_id: None,
        server_pid: None,
        server_start_token: None,
        state: State::Ready,
        started_at_ms: 1,
        ready_at_ms: Some(2),
        estimate_bytes: 1,
        settings_hash: "h".into(),
        request_count: 0,
        last_request_at_ms: None,
        peak_rss_kb: 0,
        restarts: 0,
        last_crash: None,
        leases: Vec::new(),
        attached: Vec::new(),
    };
    crate::proc::with_host_pid_ns_authority(false, || {
        assert!(
            should_replace_previous_socket(&dead),
            "dead foreign broker socket must be unlinked so a host broker can bind"
        );

        dead.root = root.path().join("live-repo");
        let dir = registry::directory(&dead.root, &dead.server).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let listener = UnixListener::bind(dir.join("sock")).expect("bind fake broker");
        let thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let _ = writeln!(stream, r#"{{"ok":true,"nonce":"dead"}}"#);
            }
        });
        assert!(
            !should_replace_previous_socket(&dead),
            "live foreign broker answering hello must keep its socket intact"
        );
        let _ = thread.join();
    });
}

#[test]
fn housekeeping_skips_publish_and_watchdog_when_broker_is_exiting() {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicBool, Ordering};

    let sandbox = tempfile::tempdir().unwrap();
    let bin_dir = sandbox.path().join("bin");
    let home = sandbox.path().join("home");
    let runtime = sandbox.path().join("runtime");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&runtime).unwrap();
    std::os::unix::fs::symlink(std::env::current_exe().unwrap(), bin_dir.join("rimz")).unwrap();

    let mut env = BTreeMap::new();
    env.insert("HOME".into(), home.display().to_string());
    env.insert("RIMZ_HOME".into(), home.join(".rimz").display().to_string());
    env.insert("XDG_RUNTIME_DIR".into(), runtime.display().to_string());
    let path = match std::env::var("PATH") {
        Ok(existing) if !existing.is_empty() => format!("{}:{existing}", bin_dir.display()),
        _ => bin_dir.display().to_string(),
    };
    env.insert("PATH".into(), path);

    crate::utils::env::with_frame(env, sandbox.path().to_path_buf(), || {
        assert!(crate::lsp::installed::may_stop());
        let pid = std::process::id();
        let token = crate::proc::process_start_token(pid).unwrap();

        let victim_root = sandbox.path().join("victim");
        std::fs::create_dir_all(&victim_root).unwrap();
        let victim_root = victim_root.canonicalize().unwrap();
        let victim_dir = registry::directory(&victim_root, "rust").unwrap();
        std::fs::create_dir_all(&victim_dir).unwrap();
        let victim_listener = UnixListener::bind(victim_dir.join("sock")).unwrap();
        victim_listener.set_nonblocking(true).unwrap();
        let victim_entry: Entry = serde_json::from_value(json!({
            "root": victim_root,
            "server": "rust",
            "nonce": "victim",
            "broker_pid": pid,
            "broker_start_token": token,
            "server_pid": null,
            "server_start_token": null,
            "state": "ready",
            "started_at_ms": 0,
            "ready_at_ms": 0,
            "estimate_bytes": 1,
            "settings_hash": "s",
            "request_count": 0,
            "last_request_at_ms": null,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap();
        registry::publish(&victim_entry).unwrap();

        let watchdog_hit = Arc::new(AtomicBool::new(false));
        let stop_victim_thread = Arc::new(AtomicBool::new(false));
        let hit_flag = watchdog_hit.clone();
        let stop_flag = stop_victim_thread.clone();
        let victim_thread = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match victim_listener.accept() {
                    Ok((mut stream, _)) => {
                        hit_flag.store(true, Ordering::SeqCst);
                        let _ = stream.set_nonblocking(false);
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        let _ = reader.read_line(&mut line);
                        let _ = writeln!(stream, r#"{{"ok":false,"nonce":"victim"}}"#);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        for label in ["stopped", "forced_retire", "should_retire"] {
            let root = sandbox.path().join(label);
            std::fs::create_dir_all(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let request = ServeRequest {
                root: root.clone(),
                project: root.clone(),
                server: "rust".into(),
                config: serde_json::from_value(json!({
                    "command": ["stub"], "extensions": ["rs"], "root-markers": []
                }))
                .unwrap(),
                policy: crate::config::LspConfig {
                    reserve_percent: 100,
                    reserve_min: "1000000000GB".into(),
                    ..Default::default()
                },
                eager: false,
                settings_hash: "s".into(),
            };
            let shared = test_shared(
                State::Dormant {
                    since_ms: 1,
                    reason: None,
                },
                mpsc::channel().0,
            );
            {
                let mut model = shared.model();
                model.entry.root = root.clone();
                match label {
                    "stopped" => {
                        model.entry.state = State::Stopped {
                            reason: StopReason::CheckoutRemoved,
                            at_ms: 2,
                        };
                    }
                    "forced_retire" => {
                        assert!(model.force_retire(StopReason::Untrusted));
                    }
                    "should_retire" => {
                        model.retiring = true;
                    }
                    _ => unreachable!(),
                }
            }
            housekeeping(&shared, &request).unwrap();
            let entry_path = registry::directory(&root, "rust")
                .unwrap()
                .join("entry.json");
            assert!(
                !entry_path.exists(),
                "{label}: exiting broker housekeeping must not publish entry.json"
            );
            assert!(
                !watchdog_hit.load(Ordering::SeqCst),
                "{label}: exiting broker housekeeping must not run watchdog"
            );
        }

        stop_victim_thread.store(true, Ordering::SeqCst);
        victim_thread.join().unwrap();
    });
}

#[test]
fn stop_cancels_pending_dormant_start_and_notifies_router() {
    for dormant_reason in [None, Some(StopReason::Crashed)] {
        let mut model = dormant_model(dormant_reason);
        model.start_requested = true;

        let notify_router = model.stop(StopReason::StoppedByHand);

        assert!(
            !model.start_requested,
            "dormant {dormant_reason:?}: stop must clear pending start_requested"
        );
        assert_eq!(
            model.stop_epoch, 1,
            "dormant {dormant_reason:?}: stop cancelling a wake must advance stop_epoch"
        );
        assert!(
            matches!(
                model.entry.state,
                State::Dormant {
                    reason: Some(StopReason::StoppedByHand),
                    ..
                }
            ),
            "dormant {dormant_reason:?}: unexpected state {:?}",
            model.entry.state
        );
        assert!(
            notify_router,
            "dormant {dormant_reason:?}: cancelling pending wake must request router Ended"
        );
    }

    let mut model = dormant_model(None);
    model.start_requested = true;
    let notify_router = model.stop(StopReason::CheckoutRemoved);
    assert!(!model.start_requested);
    assert_eq!(model.stop_epoch, 1);
    assert!(matches!(
        model.entry.state,
        State::Stopped {
            reason: StopReason::CheckoutRemoved,
            ..
        }
    ));
    assert!(
        !notify_router,
        "terminal stop must leave Close notification to serve_inner rather than sending Ended"
    );
}

#[test]
fn hand_stop_during_early_crash_before_transport_keeps_crashed_state() {
    let root = tempfile::tempdir().unwrap();
    let request = ServeRequest {
        root: root.path().into(),
        project: root.path().into(),
        server: "rust".into(),
        config: serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
        policy: Default::default(),
        eager: true,
        settings_hash: "s".into(),
    };
    let shared = test_shared(
        State::Dormant {
            since_ms: 42,
            reason: None,
        },
        mpsc::channel().0,
    );
    shared.model().entry.root = request.root.clone();
    let directory = registry::directory(&request.root, &request.server).unwrap();
    struct RegistryCleanup(std::path::PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RegistryCleanup(directory);

    assert!(prepare_start(&shared, &request, true).unwrap());
    assert!(shared.model().transport.is_none());
    shared.stop(StopReason::Crashed);
    shared.model().stop(StopReason::StoppedByHand);
    assert!(
        matches!(
            shared.model().entry.state,
            State::Dormant {
                reason: Some(StopReason::Crashed),
                ..
            }
        ),
        "hand stop before lifetime teardown finishes must not relabel pre-transport crash, got {:?}",
        shared.model().entry.state
    );

    shared.model().start_requested = true;
    let epoch_before = shared.model().stop_epoch;
    let notify_router = shared.model().stop(StopReason::StoppedByHand);
    assert!(!notify_router);
    assert!(!shared.model().start_requested);
    assert_eq!(shared.model().stop_epoch, epoch_before);
    assert!(
        matches!(
            shared.model().entry.state,
            State::Dormant {
                reason: Some(StopReason::Crashed),
                ..
            }
        ),
        "hand stop with pending wake before lifetime teardown finishes must keep crashed state, got {:?}",
        shared.model().entry.state
    );

    shared.model().transport = Some(Transport::start(
        std::io::empty(),
        Vec::<u8>::new(),
        shared.settings.clone(),
        |_| {},
        || {},
    ));
    shared.model().start_requested = true;
    let notify_router = shared.model().stop(StopReason::StoppedByHand);
    assert!(!notify_router);
    assert!(!shared.model().start_requested);
    assert!(
        matches!(
            shared.model().entry.state,
            State::Dormant {
                reason: Some(StopReason::Crashed),
                ..
            }
        ),
        "hand stop with pending wake while transport is tearing down must keep crashed state, got {:?}",
        shared.model().entry.state
    );

    shared.model().transport = None;
    shared.model().in_lifetime = false;
    shared.model().stop(StopReason::StoppedByHand);
    assert!(
        matches!(
            shared.model().entry.state,
            State::Dormant {
                reason: Some(StopReason::StoppedByHand),
                ..
            }
        ),
        "hand stop after lifetime teardown finishes must acknowledge dormant crash, got {:?}",
        shared.model().entry.state
    );
}

#[test]
fn prepare_start_aborts_when_stop_cancels_wake_during_admission() {
    for (label, reserve_min) in [("admitted", "0"), ("refused", "1000000G")] {
        let root = tempfile::tempdir().unwrap();
        let request = ServeRequest {
            root: root.path().into(),
            project: root.path().into(),
            server: "rust".into(),
            config: serde_json::from_value(json!({
                "command": ["stub"],
                "extensions": ["rs"],
                "root-markers": [],
                "memory-estimate": "1M"
            }))
            .unwrap(),
            policy: crate::config::LspConfig {
                reserve_percent: 0,
                reserve_min: reserve_min.into(),
                ..Default::default()
            },
            eager: false,
            settings_hash: "s".into(),
        };
        let (router_tx, router_rx) = mpsc::channel();
        let shared = Arc::new(test_shared(
            State::Dormant {
                since_ms: 42,
                reason: Some(StopReason::Idle),
            },
            router_tx,
        ));
        shared.model().entry.root = request.root.clone();
        shared.model().start_requested = true;

        let directory = registry::directory(&request.root, &request.server).unwrap();
        struct RegistryCleanup(std::path::PathBuf);
        impl Drop for RegistryCleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = RegistryCleanup(directory);

        let lock = registry::lock().unwrap();
        let worker_shared = shared.clone();
        let worker_request = request.clone();
        let handle =
            std::thread::spawn(move || prepare_start(&worker_shared, &worker_request, false));
        assert!(shared.model().stop(StopReason::StoppedByHand));
        drop(lock);

        let admitted = handle.join().unwrap().unwrap();
        let model = shared.model();
        assert!(!admitted, "{label}: stop during admission must abort start");
        assert!(
            matches!(
                model.entry.state,
                State::Dormant {
                    reason: Some(StopReason::StoppedByHand),
                    ..
                }
            ),
            "{label}: state must stay dormant stopped by hand, got {:?}",
            model.entry.state
        );
        assert_eq!(model.entry.restarts, 0, "{label}: restarts must stay 0");
        assert!(!model.in_lifetime, "{label}: must not enter lifetime");
        assert_eq!(
            model.refusal_epoch, 0,
            "{label}: cancelled wake must not record memory refusal"
        );
        assert!(
            router_rx.try_recv().is_err(),
            "{label}: cancelled wake must not send Refused after stop"
        );
    }
}

#[test]
fn internal_crash_on_dormant_entry_preserves_reason_and_pending_wake() {
    let (router_tx, router_rx) = mpsc::channel();
    let shared = test_shared(State::Ready, router_tx);
    let transport = Transport::start(
        std::io::empty(),
        Vec::<u8>::new(),
        shared.settings.clone(),
        |_| {},
        || {},
    );
    {
        let mut model = shared.model();
        model.in_lifetime = true;
        model.transport = Some(transport);
        model.stop(StopReason::StoppedByHand);
        assert_eq!(model.stop_epoch, 1);
        model.start_requested = true;
    }

    shared.stop(StopReason::Crashed);

    {
        let model = shared.model();
        assert!(
            model.start_requested,
            "late Crashed report during clean stop teardown must preserve pending wake"
        );
        assert!(
            matches!(
                model.entry.state,
                State::Dormant {
                    reason: Some(StopReason::StoppedByHand),
                    ..
                }
            ),
            "late Crashed report must not overwrite clean stop reason, got {:?}",
            model.entry.state
        );
        assert_eq!(model.stop_epoch, 1);
        assert_eq!(model.last_stop_reason, Some(StopReason::StoppedByHand));
        assert!(router_rx.try_recv().is_err());
    }

    let (router_tx, router_rx) = mpsc::channel();
    let failed_start = test_shared(State::Starting, router_tx);
    {
        let mut model = failed_start.model();
        model.in_lifetime = true;
        failed_start.stop_locked(&mut model, StopReason::Crashed);
        assert_eq!(model.stop_epoch, 1);
        model.start_requested = true;
    }

    failed_start.stop(StopReason::Crashed);

    let model = failed_start.model();
    assert!(
        model.start_requested,
        "second internal Crashed report after failed start must not cancel new query wake"
    );
    assert_eq!(model.stop_epoch, 1);
    assert!(router_rx.try_recv().is_err());
}
