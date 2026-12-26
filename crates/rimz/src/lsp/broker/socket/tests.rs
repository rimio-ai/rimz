use super::*;

#[test]
fn drain_waits_for_owed_replies_and_gives_up_at_its_bound() {
    let requests = Requests::default();
    let (_client, server) = UnixStream::pair().unwrap();
    let (first, second) = (Arc::new(server.try_clone().unwrap()), Arc::new(server));
    let abandoned = requests.enroll(&first).unwrap();
    let owed = requests.enroll(&second).unwrap();
    assert_eq!(requests.drain(Duration::from_millis(20)), 2);
    drop(abandoned);
    let released = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let draining = scope.spawn(|| {
            let abandoned = requests.drain(Duration::from_secs(30));
            (
                abandoned,
                released.load(std::sync::atomic::Ordering::SeqCst),
            )
        });
        std::thread::sleep(Duration::from_millis(20));
        released.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(owed);
        assert_eq!(draining.join().unwrap(), (0, true));
    });
    assert!(
        requests.enroll(&first).is_none(),
        "a drained broker reads no further request"
    );
}

fn shared(state: State) -> Shared {
    super::super::test_shared(state, std::sync::mpsc::channel().0)
}

#[test]
fn unanswered_query_keeps_the_ready_transport() {
    let shared = shared(State::Ready);
    let (_server, reader) = UnixStream::pair().unwrap();
    let transport = super::super::Transport::start(
        reader,
        Vec::<u8>::new(),
        shared.settings.clone(),
        |_| {},
        || {},
    );
    shared.model.lock().unwrap().transport = Some(transport.clone());
    let response = query_with_answer_timeout(
        &shared,
        "workspace/symbol",
        json!({"query":"symbol"}),
        0,
        Duration::from_millis(20),
    );
    let model = shared.model.lock().unwrap();
    assert_eq!(
        (
            response.map_err(|error| error.to_string()),
            model.entry.state.clone(),
            model
                .transport
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &transport)),
            transport.is_closed(),
            transport.has_outstanding(),
        ),
        (
            Ok(json!({"unanswered":{"after_ms":20}})),
            State::Ready,
            true,
            false,
            false
        )
    );
}

#[test]
fn unanswered_query_sends_cancel_request_with_matching_id_after_request() {
    let shared = shared(State::Ready);
    let (mut server, client) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let transport = super::super::Transport::start(
        client.try_clone().unwrap(),
        client,
        shared.settings.clone(),
        |_| {},
        || {},
    );
    shared.model.lock().unwrap().transport = Some(transport.clone());
    let response = query_with_answer_timeout(
        &shared,
        "workspace/symbol",
        json!({"query": "symbol"}),
        0,
        Duration::from_millis(20),
    );
    assert_eq!(
        response.map_err(|error| error.to_string()),
        Ok(json!({"unanswered": {"after_ms": 20}}))
    );
    assert!(!transport.is_closed());
    assert!(!transport.has_outstanding());

    let mut reader = BufReader::new(&mut server);
    let request =
        crate::lsp::protocol::read_frame(&mut reader).expect("request frame must reach server");
    assert_eq!(request["method"], "workspace/symbol");
    let request_id = request["id"]
        .as_u64()
        .expect("request must carry a numeric id");
    let cancel = crate::lsp::protocol::read_frame(&mut reader)
        .expect("answer timeout must send $/cancelRequest after the request frame");
    assert_eq!(cancel["method"], "$/cancelRequest", "{cancel}");
    assert!(
        cancel.get("id").is_none(),
        "cancel must be a notification: {cancel}"
    );
    assert_eq!(cancel["params"], json!({"id": request_id}), "{cancel}");

    let (local_id, _rx) = transport
        .request("workspace/symbol", json!({"query": "local"}))
        .unwrap();
    transport.cancel(local_id);
    transport.notify("after/local-cancel", Value::Null).unwrap();
    let (done, flushed) = std::sync::mpsc::channel();
    transport.enqueue_flush(done).unwrap();
    flushed
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .unwrap();
    let second = crate::lsp::protocol::read_frame(&mut reader).unwrap();
    assert_eq!(second["id"], local_id);
    let sentinel = crate::lsp::protocol::read_frame(&mut reader).unwrap();
    assert_eq!(
        sentinel["method"], "after/local-cancel",
        "local cancel must not emit $/cancelRequest: {sentinel}"
    );
}

#[test]
fn stop_during_an_unanswered_query_takes_precedence() {
    let shared = shared(State::Ready);
    let (mut server, client) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let transport = super::super::Transport::start(
        client.try_clone().unwrap(),
        client,
        shared.settings.clone(),
        |_| {},
        || {},
    );
    shared.model.lock().unwrap().transport = Some(transport);
    let (sent, response) = std::thread::scope(|scope| {
        let querying = scope.spawn(|| {
            query_with_answer_timeout(
                &shared,
                "workspace/symbol",
                json!({"query":"symbol"}),
                0,
                Duration::from_secs(1),
            )
        });
        let sent = crate::lsp::protocol::read_frame(&mut BufReader::new(&mut server)).is_ok();
        if sent {
            shared.stop(StopReason::MemoryPressure);
        }
        (sent, querying.join().unwrap())
    });
    assert!(sent);
    assert!(
        matches!(
            response,
            Err(LspErr::Server {
                code: -32003,
                ref message,
            }) if message == "memory pressure"
        ),
        "{response:?}"
    );
}

#[test]
fn indexing_elapsed_tracks_the_current_not_ready_stretch() {
    let shared = shared(State::Indexing);
    let before = crate::utils::time::unix_now_ms();
    let cold = query(&shared, "workspace/symbol", json!({"query":"symbol"}), 0).unwrap();
    let first_ready_ms = before - 700_000;
    let dropped_ms = before - 20_000;
    let ready;
    {
        let mut model = shared.model.lock().unwrap();
        model.readiness.initialized(0);
        model.update_readiness(10_000, first_ready_ms);
        ready = model.entry.state.clone();
        model
            .readiness
            .progress(&json!({"token":"reload", "value":{"kind":"begin"}}), 20_000);
        model.update_readiness(20_000, dropped_ms);
    }
    let reindex = query(&shared, "workspace/symbol", json!({"query":"symbol"}), 0).unwrap();
    shared
        .model
        .lock()
        .unwrap()
        .update_readiness(20_001, before - 10_000);
    let again = query(&shared, "workspace/symbol", json!({"query":"symbol"}), 0).unwrap();
    let after = crate::utils::time::unix_now_ms();
    let model = shared.model.lock().unwrap();
    assert_eq!(
        [
            (before..=after).contains(&cold["indexing"]["elapsed_ms"].as_u64().unwrap()),
            ready == State::Ready,
            model.entry.state == State::Indexing,
            (20_000..=after - dropped_ms)
                .contains(&reindex["indexing"]["elapsed_ms"].as_u64().unwrap()),
            (20_000..=after - dropped_ms)
                .contains(&again["indexing"]["elapsed_ms"].as_u64().unwrap()),
            model.entry.ready_at_ms == Some(first_ready_ms),
        ],
        [true; 6],
        "cold={cold}, ready={ready:?}, reindex={reindex}, again={again}"
    );
}

#[test]
fn stopped_query_keeps_its_reason_while_closing() {
    let shared = shared(State::Stopped {
        reason: StopReason::CheckoutRemoved,
        at_ms: 0,
    });
    shared.model.lock().unwrap().request_phase = RequestPhase::Closing;
    assert!(matches!(
        query(&shared, "workspace/symbol", json!({"query": "symbol"}), 0),
        Err(LspErr::Server {
            code: -32003,
            ref message,
        }) if message == "checkout removed"
    ));
}

#[test]
fn retire_while_closing_acknowledges_exit_idempotently() {
    for state in [
        State::Dormant {
            since_ms: 0,
            reason: None,
        },
        State::Stopped {
            reason: StopReason::CheckoutRemoved,
            at_ms: 0,
        },
    ] {
        let shared = shared(state);
        shared.model.lock().unwrap().request_phase = RequestPhase::Closing;
        for _ in 0..2 {
            assert_eq!(
                respond(Operation::Retire { reason: None }, &shared)
                    .map_err(|error| error.to_string()),
                Ok(json!({"ok": true, "exiting": true, "already_closing": true}))
            );
        }
        assert_eq!(
            respond(
                Operation::Retire {
                    reason: Some(StopReason::Untrusted),
                },
                &shared
            )
            .map_err(|error| error.to_string()),
            Ok(json!({"ok": true, "exiting": true, "already_closing": true}))
        );
    }

    let marked_dormant = shared(State::Dormant {
        since_ms: 0,
        reason: None,
    });
    marked_dormant.model.lock().unwrap().retiring = true;
    assert_eq!(
        respond(Operation::Retire { reason: None }, &marked_dormant)
            .map_err(|error| error.to_string()),
        Ok(json!({"ok": true, "exiting": true, "already_closing": true}))
    );
}

#[test]
fn query_at_consumer_never_returns_empty_results_while_indexing() {
    let shared = shared(State::Indexing);
    let response = query(&shared, "workspace/symbol", json!({"query": "symbol"}), 1).unwrap();
    assert!(response.get("indexing").is_some());
    assert!(response.get("result").is_none());
    shared.stop(StopReason::CheckoutRemoved);
    assert!(matches!(
        query(
            &shared,
            "workspace/symbol",
            json!({"query": "symbol"}),
            30_000
        ),
        Err(LspErr::Server {
            code: -32003,
            ref message,
        }) if message == "checkout removed"
    ));
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| handle(server, &shared).unwrap());
        writeln!(
            client,
            "{}",
            json!({"op":"attach","pid":std::process::id(),"start_token":"unused after shutdown"})
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(&client).read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], -32003, "{response}");
        assert_eq!(response["error"]["message"], "broker is shutting down");
        assert_eq!(response["nonce"], "n");
    });
    shared.model.lock().unwrap().entry.state = State::Dormant {
        since_ms: 0,
        reason: None,
    };
    let response = query(&shared, "workspace/symbol", json!({"query": "symbol"}), 0).unwrap();
    assert!(response.get("indexing").is_some());
    assert!(
        shared.model.lock().unwrap().start_requested,
        "dormant query must ask main thread to start"
    );
    {
        let mut model = shared.model.lock().unwrap();
        model.request_phase = RequestPhase::Closing;
        model.start_requested = false;
    }
    assert!(
        query(&shared, "workspace/symbol", json!({"query": "symbol"}), 0).is_err(),
        "a query cannot restart a broker after its retirement decision"
    );
    assert!(!shared.model.lock().unwrap().start_requested);
    shared.model.lock().unwrap().request_phase = RequestPhase::Serving;
    let shared = Arc::new(shared);
    let waiting = shared.clone();
    let query_thread = std::thread::spawn(move || {
        query(
            &waiting,
            "workspace/symbol",
            json!({"query": "symbol"}),
            1000,
        )
        .unwrap()
    });
    let deadline = Instant::now() + Duration::from_secs(1);
    while shared.in_flight.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    {
        let mut model = shared.model.lock().unwrap();
        model.refusal_epoch += 1;
        model.refusal = Some(crate::lsp::admission::Shortfall {
            root: "/checkout".into(),
            server: "rust".into(),
            estimate_bytes: 100,
            headroom: crate::lsp::admission::Headroom {
                available_bytes: 0,
                swap_free_bytes: 0,
                reserve_bytes: 0,
            },
            holders: vec![],
        });
        shared.changed.notify_all();
    }
    assert_eq!(
        query_thread.join().unwrap()["refused"]["estimate_bytes"],
        100
    );
    assert_eq!(
        shared.in_flight.load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    {
        let mut model = shared.model.lock().unwrap();
        model.start_requested = false;
        model.entry.state = State::Dormant {
            since_ms: 0,
            reason: Some(StopReason::Idle),
        };
    }
    let waiting = shared.clone();
    let query_thread = std::thread::spawn(move || {
        query(
            &waiting,
            "workspace/symbol",
            json!({"query": "symbol"}),
            5_000,
        )
    });
    let deadline = Instant::now() + Duration::from_secs(1);
    while !shared.model.lock().unwrap().start_requested {
        assert!(
            Instant::now() < deadline,
            "dormant entry with a reason must still wake"
        );
        std::thread::yield_now();
    }
    let asked = Instant::now();
    {
        let mut model = shared.model.lock().unwrap();
        model.entry.state = State::Starting;
        model.stop(StopReason::Crashed);
        shared.changed.notify_all();
    }
    let response = query_thread.join().unwrap();
    assert!(
        matches!(
            response,
            Err(LspErr::Server {
                code: -32003,
                ref message,
            }) if message == "crashed"
        ),
        "{response:?}"
    );
    assert!(asked.elapsed() < Duration::from_secs(2));

    let (client, server) = UnixStream::pair().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| handle(server, &shared).unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        while shared.requests.open.lock().unwrap().streams.is_empty() {
            assert!(
                Instant::now() < deadline,
                "a connection enrolls before it reads"
            );
            std::thread::yield_now();
        }
        let draining = Instant::now();
        assert_eq!(shared.requests.drain(Duration::from_secs(30)), 0);
        assert!(
            draining.elapsed() < Duration::from_secs(4),
            "the drain waited out an idle connection's read timeout"
        );
        let mut line = String::new();
        BufReader::new(&client).read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            response["error"]["message"],
            "language-server protocol: incomplete request"
        );
    });
}

#[test]
fn forced_retire_exits_serving_broker_with_untrusted_reason() {
    let shared = shared(State::Ready);
    let op: Operation = serde_json::from_str(r#"{"op":"retire","reason":"untrusted"}"#)
        .expect("forced retire wire op must accept untrusted reason");
    let reply = respond(op, &shared).expect("forced retire must succeed");
    assert_eq!(reply, json!({"ok": true, "exiting": true}));
    assert!(matches!(
        query(&shared, "workspace/symbol", json!({"query": "symbol"}), 0),
        Err(LspErr::Server {
            code: -32003,
            ref message,
        }) if message == "untrusted"
    ));
    let terminal: Operation =
        serde_json::from_str(r#"{"op":"retire","reason":"checkout removed"}"#).unwrap();
    assert!(
        respond(terminal, &shared).is_err(),
        "forced retire must reject terminal reasons"
    );
}

#[test]
fn invalid_query_method_does_not_stamp_last_request_or_publish() {
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let root = tempfile::tempdir().unwrap();
    let shared = shared(State::Ready);
    shared.model().entry.root = root.path().to_path_buf();
    let dir = registry::directory(root.path(), "rust").unwrap();
    let _cleanup = Cleanup(dir.clone());

    let err = respond(
        Operation::Query {
            method: "textDocument/didOpen".into(),
            params: json!({}),
            wait_ms: 0,
        },
        &shared,
    );
    assert!(err.is_err());
    assert_eq!(shared.model().entry.last_request_at_ms, None);
    assert!(!dir.join("entry.json").exists());
}

#[test]
fn query_reports_real_stop_reason_when_request_send_or_recv_fails_after_stop() {
    struct BlockingWriter {
        entered: Option<std::sync::mpsc::Sender<()>>,
        release: Option<std::sync::mpsc::Receiver<()>>,
    }

    impl Write for BlockingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
            }
            if let Some(release) = self.release.take() {
                let _ = release.recv();
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let send_shared = Arc::new(shared(State::Ready));
    let (_peer, reader) = UnixStream::pair().unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let on_close_shared = send_shared.clone();
    let transport = super::super::Transport::start(
        reader,
        BlockingWriter {
            entered: Some(entered_tx),
            release: Some(release_rx),
        },
        send_shared.settings.clone(),
        |_| {},
        move || {
            on_close_shared.stop(StopReason::MemoryPressure);
        },
    );
    transport.notify("block", Value::Null).unwrap();
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    for _ in 0..4096 {
        transport.notify("fill", Value::Null).unwrap();
    }
    send_shared.model().transport = Some(transport);
    let send_response = query_with_answer_timeout(
        &send_shared,
        "workspace/symbol",
        json!({"query": "symbol"}),
        0,
        Duration::from_secs(1),
    );
    drop(release_tx);
    assert!(
        matches!(
            send_response,
            Err(LspErr::Server {
                code: -32003,
                ref message,
            }) if message == "memory pressure"
        ),
        "transport.request failure must surface model stop reason, got {send_response:?}"
    );

    let recv_shared = shared(State::Ready);
    let (mut server, client) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let transport = super::super::Transport::start(
        client.try_clone().unwrap(),
        client,
        recv_shared.settings.clone(),
        |_| {},
        || {},
    );
    recv_shared.model().transport = Some(transport);
    let recv_response = std::thread::scope(|scope| {
        let querying = scope.spawn(|| {
            query_with_answer_timeout(
                &recv_shared,
                "workspace/symbol",
                json!({"query": "symbol"}),
                0,
                Duration::from_secs(5),
            )
        });
        let _frame = crate::lsp::protocol::read_frame(&mut BufReader::new(&mut server)).unwrap();
        {
            let mut model = recv_shared.model();
            model.stop(StopReason::MemoryPressure);
            model.entry.state = State::Starting;
            model.transport = None;
            recv_shared.changed.notify_all();
        }
        drop(server);
        querying.join().unwrap()
    });
    assert!(
        matches!(
            recv_response,
            Err(LspErr::Server {
                code: -32003,
                ref message,
            }) if message == "memory pressure"
        ),
        "transport close after restart must keep prior stop reason, got {recv_response:?}"
    );
}

#[test]
fn hand_stop_during_crash_teardown_cancels_waiting_query_without_erasing_crash() {
    let root = tempfile::tempdir().unwrap();
    let (router_tx, router_rx) = std::sync::mpsc::channel();
    let shared = super::super::test_shared(
        State::Dormant {
            since_ms: 42,
            reason: Some(StopReason::Crashed),
        },
        router_tx,
    );
    shared.model().entry.root = root.path().to_path_buf();
    shared.model().in_lifetime = true;
    let directory = registry::directory(root.path(), "rust").unwrap();
    struct RegistryCleanup(std::path::PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RegistryCleanup(directory);

    let response = std::thread::scope(|scope| {
        let querying = scope.spawn(|| {
            query_with_answer_timeout(
                &shared,
                "workspace/symbol",
                json!({"query": "symbol"}),
                5_000,
                Duration::from_secs(5),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !shared.model().start_requested {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let stopped = respond(
            Operation::Stop {
                reason: StopReason::StoppedByHand,
            },
            &shared,
        )
        .unwrap();
        assert_eq!(stopped, json!({"ok": true}));
        querying.join().unwrap()
    });

    assert!(
        matches!(
            response,
            Err(LspErr::Server {
                code: -32003,
                ref message,
            }) if message == "stopped by hand"
        ),
        "waiting query must fail immediately with stopped by hand, got {response:?}"
    );
    {
        let model = shared.model();
        assert!(!model.start_requested);
        assert!(
            matches!(
                model.entry.state,
                State::Dormant {
                    since_ms: 42,
                    reason: Some(StopReason::Crashed),
                }
            ),
            "hand stop during crash teardown must preserve crashed state, got {:?}",
            model.entry.state
        );
    }
    assert!(
        router_rx.try_recv().is_err(),
        "teardown stop must leave RouterEvent::Ended to serve_inner"
    );

    shared.model().in_lifetime = false;
    shared.model().start_requested = true;
    respond(
        Operation::Stop {
            reason: StopReason::StoppedByHand,
        },
        &shared,
    )
    .unwrap();
    assert!(
        matches!(
            router_rx.try_recv(),
            Ok(RouterEvent::Ended(StopReason::StoppedByHand))
        ),
        "idle dormant stop cancelling a pending wake must notify router Ended"
    );
}

#[test]
fn closing_broker_query_reply_marks_broker_synthesized_error() {
    let shared = shared(State::Dormant {
        since_ms: 0,
        reason: None,
    });
    shared.model.lock().unwrap().request_phase = RequestPhase::Closing;
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| handle(server, &shared).unwrap());
        writeln!(client, r#"{{"op":"query","method":"textDocument/definition","params":{{"textDocument":{{"uri":"file:///a.rs"}},"position":{{"line":0,"character":0}}}},"wait_ms":0}}"#).unwrap();
        let mut line = String::new();
        BufReader::new(&client).read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], -32603, "{response}");
        assert_eq!(response["error"]["broker"], true, "{response}");
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains("broker is shutting down")
        );
    });
}
