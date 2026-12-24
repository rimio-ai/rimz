use std::thread;

use super::*;

#[test]
fn frame_reader_keeps_only_responses() {
    let mut input = "{\"method\":\"notice\"}\n".repeat(1000);
    input.push_str("{\"id\":9,\"method\":\"server-request\"}\nnot JSON\n");
    input.push_str("{\"id\":1,\"result\":\"ok\"}\n");
    let frames: Vec<_> = spawn_frame_reader(std::io::Cursor::new(input))
        .into_iter()
        .collect();
    assert_eq!(frames.len(), 1);
    assert_eq!(
        serde_json::to_value(frames).unwrap(),
        json!([{ "id": 1, "result": "ok" }])
    );
}

#[test]
fn frame_reader_closes_on_an_oversized_line() {
    let mut input = "x".repeat(MAX_FRAME_BYTES as usize + 1);
    input.push_str("\n{\"id\":1,\"result\":\"ok\"}\n");
    let rx = spawn_frame_reader(std::io::Cursor::new(input));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(5)),
        Err(RecvTimeoutError::Disconnected)
    ));
}

#[test]
fn frame_reader_closes_on_an_unterminated_line() {
    let rx = spawn_frame_reader(std::io::Cursor::new("{\"id\":1,\"result\":\"ok\"}"));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(5)),
        Err(RecvTimeoutError::Disconnected)
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_socket_backlog_is_bounded_by_the_open_budget() {
    use nix::sys::socket::{
        AddressFamily, Backlog, SockFlag, SockType, UnixAddr, bind, listen, socket,
    };
    use std::os::fd::AsRawFd;

    for websocket in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("full.sock");
        let socket = socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::SOCK_CLOEXEC,
            None,
        )
        .unwrap();
        bind(socket.as_raw_fd(), &UnixAddr::new(&path).unwrap()).unwrap();
        listen(&socket, Backlog::new(0).unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::from(socket);
        let _queued = UnixStream::connect(&path).unwrap();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            let _ = listener.accept();
        });
        let started = Instant::now();
        let result = if websocket {
            WsTransport::connect(&path, Duration::from_millis(30)).map(|_| ())
        } else {
            FramedTransport::connect(
                &path,
                Duration::from_millis(30),
                ServedBy::of(
                    &BTreeMap::from([("CODEX_HOME".to_owned(), "/".to_owned())]),
                    None,
                )
                .unwrap(),
            )
            .map(|_| ())
        };
        let elapsed = started.elapsed();
        release.join().unwrap();
        assert!(matches!(result, Err(AppServerErr::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
    }
}

#[test]
fn the_override_decides_both_the_binary_and_whether_codex_is_installed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-codex");
    assert_eq!(codex_bin_from(Some(missing.clone().into())), missing);
    assert_eq!(installed_codex_bin_from(Some(missing.into())), None);

    let present = dir.path().join("codex-stub");
    std::fs::write(&present, "#!/bin/sh\n").unwrap();
    assert_eq!(installed_codex_bin_from(Some(present.clone().into())), None);
    std::fs::set_permissions(&present, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(codex_bin_from(Some(present.clone().into())), present);
    assert_eq!(
        installed_codex_bin_from(Some(present.clone().into())),
        Some(present)
    );
}

#[test]
fn cold_app_server_spawn_attempt_is_counted() {
    let dir = tempfile::tempdir().unwrap();
    let before = crate::proc::testkit::spawn_count();
    let result = FramedTransport::spawn(
        &dir.path().join("missing-codex"),
        Duration::from_secs(1),
        &BTreeMap::new(),
    );
    assert!(matches!(result, Err(AppServerErr::Spawn(_))));
    assert_eq!(crate::proc::testkit::spawn_count() - before, 1);
}

#[test]
fn the_app_server_runs_under_the_account_and_its_database_home() {
    let login_env = BTreeMap::from([
        ("CODEX_HOME".to_owned(), "/srv/work".to_owned()),
        ("CODEX_SQLITE_HOME".to_owned(), "/home/u/.codex".to_owned()),
        ("HOME".to_owned(), "/home/u".to_owned()),
    ]);
    let command = app_server_command(Path::new("codex"), &login_env);
    let envs: Vec<_> = command
        .get_envs()
        .map(|(key, value)| (key.to_str().unwrap(), value.and_then(|v| v.to_str())))
        .collect();
    assert_eq!(
        envs,
        [
            ("CODEX_HOME", Some("/srv/work")),
            ("CODEX_SQLITE_HOME", Some("/home/u/.codex")),
            ("HOME", Some("/home/u")),
        ]
    );
    let cleared = app_server_command(
        Path::new("codex"),
        &BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]),
    );
    let cleared_envs: Vec<_> = cleared
        .get_envs()
        .map(|(key, value)| (key.to_str().unwrap(), value.and_then(|v| v.to_str())))
        .collect();
    assert_eq!(
        cleared_envs,
        [
            ("CODEX_HOME", None),
            ("CODEX_SQLITE_HOME", None),
            ("HOME", Some("/home/u")),
        ]
    );
}

#[test]
fn ws_transport_round_trips_and_skips_non_matching_frames() {
    let (client, server) = UnixStream::pair().unwrap();
    let handle = thread::spawn(move || {
        let mut server = tungstenite::accept(server).unwrap();
        let request = server.read().unwrap();
        let request: Value = serde_json::from_str(request.to_text().unwrap()).unwrap();
        assert_eq!(request["method"], "ping");
        let id = request["id"].as_i64().unwrap();
        server
            .send(Message::Text(
                json!({"jsonrpc": "2.0", "method": "notice", "params": {}})
                    .to_string()
                    .into(),
            ))
            .unwrap();
        server
            .send(Message::Text(
                json!({"jsonrpc": "2.0", "id": id + 1, "result": "wrong"})
                    .to_string()
                    .into(),
            ))
            .unwrap();
        server
            .send(Message::Text(
                json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}})
                    .to_string()
                    .into(),
            ))
            .unwrap();
        let notification = server.read().unwrap();
        let notification: Value = serde_json::from_str(notification.to_text().unwrap()).unwrap();
        assert_eq!(notification["method"], "initialized");
        assert!(notification.get("id").is_none());
    });

    let mut transport = WsTransport::from_stream(client, Duration::from_secs(1)).unwrap();
    assert_eq!(
        transport.request("ping", json!({})).unwrap(),
        json!({"ok": true})
    );
    transport
        .notify_frame(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}))
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn ws_transport_handshake_timeout_maps_to_timeout() {
    use std::io::Read;

    let (client, mut server) = UnixStream::pair().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 512];
        let _ = server.read(&mut buf);
        let _ = done_rx.recv();
    });

    let result = WsTransport::from_stream(client, Duration::from_millis(20));
    let _ = done_tx.send(());
    let err = match result {
        Ok(_) => panic!("stalled handshake unexpectedly succeeded"),
        Err(err) => err,
    };
    assert!(matches!(err, AppServerErr::Timeout));
    handle.join().unwrap();
}

#[test]
fn ws_transport_timeout_maps_to_timeout() {
    let (client, server) = UnixStream::pair().unwrap();
    let handle = thread::spawn(move || {
        let mut server = tungstenite::accept(server).unwrap();
        let _ = server.read().unwrap();
        thread::sleep(Duration::from_millis(80));
    });
    let mut transport = WsTransport::from_stream(client, Duration::from_secs(1)).unwrap();
    let response_timeout = Duration::from_millis(20);
    transport
        .ws
        .get_mut()
        .set_read_timeout(Some(response_timeout))
        .unwrap();
    transport.deadline = Instant::now() + response_timeout;

    let err = transport.request("slow", Value::Null).unwrap_err();
    assert!(matches!(err, AppServerErr::Timeout));
    handle.join().unwrap();
}

#[test]
fn ws_transport_close_maps_to_closed() {
    let (client, server) = UnixStream::pair().unwrap();
    let handle = thread::spawn(move || {
        let mut server = tungstenite::accept(server).unwrap();
        let _ = server.read().unwrap();
        server.close(None).unwrap();
    });
    let mut transport = WsTransport::from_stream(client, Duration::from_secs(1)).unwrap();

    let err = transport.request("closing", Value::Null).unwrap_err();
    assert!(
        matches!(err, AppServerErr::Closed),
        "expected closed transport, got {err:?}"
    );
    handle.join().unwrap();
}

fn fake_broker(
    path: &Path,
    body: (&'static str, Value),
    member: Option<Value>,
) -> thread::JoinHandle<()> {
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let mut frame = json!({"jsonrpc": "2.0", "id": request["id"]});
        frame[body.0] = body.1;
        if let Some(member) = member {
            frame[SERVED_BY_MEMBER] = member;
        }
        write_frame(&mut writer, &frame).unwrap();
    })
}

fn served_by_at(home: &Path, stamp: Option<u64>) -> ServedBy {
    ServedBy::of(
        &BTreeMap::from([("CODEX_HOME".to_owned(), home.to_str().unwrap().to_owned())]),
        stamp,
    )
    .unwrap()
}

fn request_through_with(
    expected: &ServedBy,
    body: (&'static str, Value),
    reported: Option<Value>,
) -> Result<Value, AppServerErr> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broker.sock");
    let broker = fake_broker(&path, body, reported);
    let mut transport =
        FramedTransport::connect(&path, Duration::from_secs(2), expected.clone()).unwrap();
    let result = transport.request("account/rateLimits/read", Value::Null);
    drop(transport);
    broker.join().unwrap();
    result
}

fn request_through(expected: &ServedBy, reported: Option<Value>) -> Result<Value, AppServerErr> {
    request_through_with(expected, ("result", json!({})), reported)
}

#[test]
fn a_broker_response_is_accepted_only_when_it_names_the_expected_child() {
    let dir = tempfile::tempdir().unwrap();
    let (mine, other) = (dir.path().join("mine"), dir.path().join("other"));
    std::fs::create_dir(&mine).unwrap();
    std::fs::create_dir(&other).unwrap();
    let home = mine.canonicalize().unwrap();
    let named = |home: &Path, stamp: Value| Some(json!({"codexHome": home, "authStamp": stamp}));
    let (expected, unstamped) = (served_by_at(&mine, Some(7)), served_by_at(&mine, None));

    assert_eq!(
        request_through(&expected, named(&home, json!(7))).unwrap(),
        json!({})
    );
    assert_eq!(
        request_through(&unstamped, named(&home, Value::Null)).unwrap(),
        json!({})
    );
    for (expected, reported) in [
        (&expected, None),
        (&expected, named(&other.canonicalize().unwrap(), json!(7))),
        (&expected, named(&home, json!(8))),
        (&expected, named(&home, Value::Null)),
        (&unstamped, named(&home, json!(7))),
        (&expected, Some(json!({"codexHome": home}))),
        (
            &expected,
            Some(json!({"codexHome": home, "authStamp": "7"})),
        ),
        (&expected, Some(json!({"authStamp": 7}))),
        (&expected, Some(json!("mine"))),
    ] {
        let result = request_through(expected, reported.clone());
        assert!(
            matches!(result, Err(AppServerErr::Unconfirmed)),
            "{reported:?}: {result:?}"
        );
    }
}

#[test]
fn a_broker_error_frame_still_requires_the_expected_identity() {
    let dir = tempfile::tempdir().unwrap();
    let (mine, other) = (dir.path().join("mine"), dir.path().join("other"));
    std::fs::create_dir(&mine).unwrap();
    std::fs::create_dir(&other).unwrap();
    let expected = served_by_at(&mine, Some(7));
    let send_error = |member| {
        request_through_with(
            &expected,
            ("error", json!({"code": -32600, "message": "child error"})),
            member,
        )
    };
    for bad in [
        None,
        Some(json!({"codexHome": other.canonicalize().unwrap(), "authStamp": 7})),
        Some(json!({"codexHome": mine.canonicalize().unwrap(), "authStamp": 8})),
    ] {
        let result = send_error(bad.clone());
        assert!(
            matches!(result, Err(AppServerErr::Unconfirmed)),
            "{bad:?}: {result:?}"
        );
    }
    let ok = send_error(Some(
        json!({"codexHome": mine.canonicalize().unwrap(), "authStamp": 7}),
    ));
    assert!(
        matches!(ok, Err(AppServerErr::JsonRpc { code: -32600, ref message }) if message == "child error"),
        "{ok:?}"
    );
}

#[test]
fn back_to_back_broker_reads_exceeding_worker_pool_release_immediately() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::agents::adapters::codex::broker::{TEST_BROKER_WORKERS, serve_for_test};

    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("codex");
    std::fs::write(
        &program,
        "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";; esac\ndone\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = dir.path().join("work");
    std::fs::create_dir(&home).unwrap();
    let login = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("codex"),
        "work".parse().unwrap(),
        home.clone(),
    )
    .unwrap();
    let expected = served_by_at(&home, None);
    let sock = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = AtomicBool::new(false);
    struct StopOnDrop<'a>(&'a AtomicBool);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    thread::scope(|scope| {
        let server = scope
            .spawn(|| serve_for_test(listener, &program, &login, || stop.load(Ordering::SeqCst)));
        let _stop_guard = StopOnDrop(&stop);
        let started = Instant::now();
        for i in 0..TEST_BROKER_WORKERS + 2 {
            let mut transport =
                FramedTransport::connect(&sock, Duration::from_secs(2), expected.clone())
                    .unwrap_or_else(|err| panic!("connect #{i}: {err}"));
            initialize(&mut transport, Some(json!({})))
                .unwrap_or_else(|err| panic!("initialize #{i}: {err}"));
        }
        let elapsed = started.elapsed();
        drop(_stop_guard);
        server.join().unwrap().unwrap();
        assert!(
            elapsed < Duration::from_secs(2),
            "back-to-back broker reads held workers past drop: {elapsed:?}"
        );
    });
}

#[test]
fn framed_pipe_writes_time_out_at_the_transport_deadline() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("codex-stall");
    std::fs::write(&program, "#!/bin/sh\nexec sleep 2\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let payload = json!({"blob": "x".repeat(1024 * 1024)});

    for notify in [false, true] {
        let mut transport =
            FramedTransport::spawn(&program, Duration::from_millis(120), &BTreeMap::new()).unwrap();
        let body = payload.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let started = Instant::now();
        let handle = thread::spawn(move || {
            let outcome = if notify {
                transport
                    .notify_frame(&json!({"jsonrpc": "2.0", "method": "stall", "params": body}))
                    .map(|()| Value::Null)
            } else {
                transport.request("stall", body)
            };
            let _ = tx.send(outcome);
        });
        let outcome = rx
            .recv_timeout(Duration::from_millis(800))
            .unwrap_or_else(|_| panic!("pipe write hung past deadline (notify={notify})"));
        let elapsed = started.elapsed();
        handle.join().unwrap();
        assert!(
            matches!(outcome, Err(AppServerErr::Timeout)),
            "notify={notify}: {outcome:?}"
        );
        assert!(
            elapsed < Duration::from_millis(700),
            "notify={notify}: {elapsed:?}"
        );
    }
}

#[test]
fn framed_socket_writes_time_out_on_stalled_and_slow_draining_peers() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let expected = served_by_at(dir.path(), None);
    let payload = json!({"blob": "x".repeat(2 * 1024 * 1024)});

    for (label, slow_drain) in [("stalled", false), ("slow_drain", true)] {
        let sock = dir.path().join(format!("{label}.sock"));
        let listener = UnixListener::bind(&sock).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let peer_stop = Arc::clone(&stop);
        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            if slow_drain {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let mut buf = [0u8; 4096];
                while !peer_stop.load(Ordering::Relaxed) {
                    let _ = stream.read(&mut buf);
                    thread::sleep(Duration::from_millis(30));
                }
            } else {
                while !peer_stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(20));
                }
            }
        });
        let mut transport =
            FramedTransport::connect(&sock, Duration::from_millis(150), expected.clone()).unwrap();
        let body = payload.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let started = Instant::now();
        let writer = thread::spawn(move || {
            let _ = tx.send(transport.request("stall", body));
        });
        let outcome = rx.recv_timeout(Duration::from_millis(800));
        stop.store(true, Ordering::Relaxed);
        let outcome =
            outcome.unwrap_or_else(|_| panic!("{label}: socket write hung past deadline"));
        let elapsed = started.elapsed();
        writer.join().unwrap();
        peer.join().unwrap();
        assert!(
            matches!(outcome, Err(AppServerErr::Timeout)),
            "{label}: {outcome:?}"
        );
        assert!(elapsed < Duration::from_millis(700), "{label}: {elapsed:?}");
    }
}
