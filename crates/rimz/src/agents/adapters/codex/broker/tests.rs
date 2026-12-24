use super::*;

const ECHO_HOME_STUB: &str = "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{\"home\":\"%s\"}}\\n' \"$request_id\" \"$CODEX_HOME\";; esac\ndone\n";
const OK_STUB: &str = "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";; esac\ndone\n";

fn write_stub(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let program = dir.join("codex");
    std::fs::write(&program, body).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    program
}

fn named_login(dir: &Path, name: &str, with_auth: bool) -> crate::agents::ProviderLogin {
    let home = dir.join(name);
    std::fs::create_dir_all(&home).unwrap();
    if with_auth {
        std::fs::write(home.join("auth.json"), "{}").unwrap();
    }
    crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("codex"),
        name.parse().unwrap(),
        home,
    )
    .unwrap()
}

fn removed_login() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr> {
    crate::agents::session_login(
        &crate::ids::AgentKind::new_unchecked("codex"),
        Some(&"removed".parse().unwrap()),
        &Default::default(),
    )
}

#[track_caller]
fn send_recv(writer: &mut UnixStream, reader: &mut BufReader<UnixStream>, frame: &Value) -> Value {
    write_frame(writer, frame).unwrap();
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0, "broker closed");
    serde_json::from_str(&line).unwrap()
}

fn spawn_shared(program: &Path, login: &crate::agents::ProviderLogin) -> Mutex<ChildIo> {
    Mutex::new(spawn_and_handshake(program, login.key(), &login.env(&BTreeMap::new())).unwrap())
}

fn req(id: i64, method: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method})
}

fn with_client(
    shared: &Mutex<ChildIo>,
    stopping: &AtomicBool,
    resolve: &(
         dyn Fn() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr> + Sync
     ),
    timeout: Duration,
    run: impl FnOnce(&mut UnixStream, &mut BufReader<UnixStream>),
) {
    let (client, server) = UnixStream::pair().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| handle_client(server, shared, stopping, resolve, timeout));
        let mut writer = client.try_clone().unwrap();
        let mut reader = BufReader::new(client);
        run(&mut writer, &mut reader);
        drop(writer);
    });
}

#[test]
fn the_next_request_respawns_under_the_resolved_login() {
    let dir = tempfile::tempdir().unwrap();
    let program = write_stub(dir.path(), ECHO_HOME_STUB);
    let (work, next) = (
        named_login(dir.path(), "work", false),
        named_login(dir.path(), "spare", false),
    );
    let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
    let home_for = |resolve: &dyn Fn() -> _, method: &str| {
        serve_request(&shared, &stopping, resolve, method, Value::Null)
            .unwrap()
            .outcome
            .unwrap()["home"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (work_home, next_home) = (
        work.home().unwrap().canonicalize().unwrap(),
        next.home().unwrap().canonicalize().unwrap(),
    );
    let (work_home, next_home) = (work_home.to_str().unwrap(), next_home.to_str().unwrap());
    assert_eq!(home_for(&|| Ok(work.clone()), "initialize"), work_home);
    assert_eq!(home_for(&|| Ok(next.clone()), "initialize"), next_home);
    assert_eq!(
        home_for(&|| Ok(next.clone()), "account/rateLimits/read"),
        next_home
    );
    assert_eq!(
        home_for(&removed_login, "account/rateLimits/read"),
        next_home
    );
    lock(&shared).transport.stop_child();
    assert_eq!(home_for(&|| Ok(work.clone()), "initialize"), work_home);
    lock(&shared).transport.stop_child();
    assert_eq!(home_for(&removed_login, "initialize"), work_home);
    assert!(lock(&shared).transport.child_is_live().unwrap());
}

#[test]
fn every_response_names_the_child_that_served_it() {
    let dir = tempfile::tempdir().unwrap();
    let program = write_stub(dir.path(), OK_STUB);
    let (work, next) = (
        named_login(dir.path(), "work", true),
        named_login(dir.path(), "spare", true),
    );
    let identity = |login: &crate::agents::ProviderLogin| {
        let env = login.env(&BTreeMap::new());
        ServedBy::of(&env, oauth_usage::credentials_stamp(&env)).unwrap()
    };
    assert_ne!(identity(&work), identity(&next));
    let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
    let served_by = |resolve: &dyn Fn() -> _, method: &str| {
        serve_request(&shared, &stopping, resolve, method, Value::Null)
            .unwrap()
            .served_by
    };
    let (work_id, next_id) = (Some(identity(&work)), Some(identity(&next)));
    assert_eq!(served_by(&|| Ok(work.clone()), "initialize"), work_id);
    assert_eq!(
        served_by(&|| Ok(work.clone()), "account/rateLimits/read"),
        work_id
    );
    assert_eq!(served_by(&|| Ok(next.clone()), "initialize"), next_id);
    assert_eq!(
        served_by(&removed_login, "account/rateLimits/read"),
        next_id
    );
    assert_eq!(served_by(&removed_login, "initialize"), next_id);
    lock(&shared).transport.stop_child();
    assert_eq!(
        served_by(&|| Ok(work.clone()), "account/rateLimits/read"),
        work_id
    );
    lock(&shared).transport.stop_child();
    assert_eq!(
        served_by(&removed_login, "account/rateLimits/read"),
        work_id
    );
}

#[cfg(unix)]
#[test]
fn retargeted_symlink_home_respawns_and_reports_the_running_childs_home() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let program = write_stub(
        dir.path(),
        "#!/bin/sh\nhome=$(cd \"$CODEX_HOME\" && pwd -P)\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{\"home\":\"%s\"}}\\n' \"$request_id\" \"$home\";; esac\ndone\n",
    );
    let home_a = dir.path().join("a");
    let home_b = dir.path().join("b");
    std::fs::create_dir_all(&home_a).unwrap();
    std::fs::create_dir_all(&home_b).unwrap();
    let link = dir.path().join("current");
    symlink(&home_a, &link).unwrap();

    let login = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("codex"),
        "work".parse().unwrap(),
        link.clone(),
    )
    .unwrap();
    let id_for = |home: &Path| {
        let env = BTreeMap::from([("CODEX_HOME".to_owned(), home.to_str().unwrap().to_owned())]);
        ServedBy::of(&env, None)
    };
    let (canon_a, canon_b) = (
        home_a.canonicalize().unwrap(),
        home_b.canonicalize().unwrap(),
    );
    let (id_a, id_b) = (id_for(&home_a), id_for(&home_b));

    let (shared, stopping) = (spawn_shared(&program, &login), AtomicBool::new(false));
    let call = |resolve: &dyn Fn() -> _| {
        serve_request(&shared, &stopping, resolve, "model/list", Value::Null).unwrap()
    };

    let initial = call(&|| Ok(login.clone()));
    assert_eq!(initial.outcome.unwrap()["home"], canon_a.to_str().unwrap());
    assert_eq!(initial.served_by, id_a);

    std::fs::remove_file(&link).unwrap();
    symlink(&home_b, &link).unwrap();

    let while_unresolvable = call(&removed_login);
    assert_eq!(
        while_unresolvable.outcome.unwrap()["home"],
        canon_a.to_str().unwrap()
    );
    assert_eq!(while_unresolvable.served_by, id_a);

    let after_retarget = call(&|| Ok(login.clone()));
    assert_eq!(
        after_retarget.outcome.unwrap()["home"],
        canon_b.to_str().unwrap()
    );
    assert_eq!(after_retarget.served_by, id_b);
}

#[test]
fn the_frame_carries_the_serving_identity_beside_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let program = write_stub(
        dir.path(),
        "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in\n*'\"initialize\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";;\n*'\"model/list\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"error\":{\"code\":-32600,\"message\":\"draining\"}}\\n' \"$request_id\";;\n*'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";;\nesac\ndone\n",
    );
    let work = named_login(dir.path(), "work", false);
    let expected_id = json!({
        "codexHome": work.home().unwrap().canonicalize().unwrap(),
        "authStamp": null
    });
    let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
    let resolve = || Ok(work.clone());
    with_client(
        &shared,
        &stopping,
        &resolve,
        Duration::from_secs(2),
        |w, r| {
            let ok = send_recv(w, r, &req(7, "account/rateLimits/read"));
            assert_eq!(ok["id"], 7);
            assert_eq!(ok["result"], json!({}));
            assert_eq!(ok["rimzServedBy"], expected_id);

            let child_err = send_recv(w, r, &req(8, "model/list"));
            assert_eq!(child_err["error"]["code"], -32600);
            assert_eq!(child_err["error"]["message"], "draining");
            assert_eq!(child_err["rimzServedBy"], expected_id);

            {
                let mut io = lock(&shared);
                io.program = dir.path().join("missing-codex");
                io.transport.stop_child();
            }
            let transport_err = send_recv(w, r, &req(9, "account/rateLimits/read"));
            assert_eq!(transport_err["error"]["code"], -32000);
            assert!(transport_err.get("rimzServedBy").is_none());
        },
    );
}

#[test]
fn allowlist_rejects_unlisted_methods_and_drops_notifications() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("seen.log");
    let program = write_stub(
        dir.path(),
        &format!(
            "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\nprintf '%s\\n' \"$line\" >> '{}'\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{{\"id\":%s,\"result\":{{}}}}\\n' \"$request_id\";; esac\ndone\n",
            log.display()
        ),
    );
    let work = named_login(dir.path(), "work", false);
    let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
    let resolve = || Ok(work.clone());
    with_client(
        &shared,
        &stopping,
        &resolve,
        Duration::from_secs(2),
        |w, r| {
            for forbidden in ["thread/resume", "turn/start", "account/read", ""] {
                let reply = send_recv(w, r, &req(1, forbidden));
                assert_eq!(reply["error"]["code"], -32601, "{forbidden}: {reply}");
                assert!(reply.get("rimzServedBy").is_none(), "{forbidden}: {reply}");
            }
            for method in ["initialized", "turn/cancel"] {
                write_frame(w, &json!({"jsonrpc": "2.0", "method": method})).unwrap();
            }
            assert_eq!(send_recv(w, r, &req(2, "thread/list"))["result"], json!({}));
        },
    );
    let seen = std::fs::read_to_string(&log).unwrap();
    for forbidden in ["thread/resume", "turn/start", "account/read", "turn/cancel"] {
        assert!(!seen.contains(forbidden), "child saw {forbidden}:\n{seen}");
    }
}

#[test]
fn oversized_and_stalled_clients_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let program = write_stub(dir.path(), OK_STUB);
    let work = named_login(dir.path(), "work", false);
    let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
    let resolve = || Ok(work.clone());

    with_client(
        &shared,
        &stopping,
        &resolve,
        Duration::from_secs(2),
        |w, r| {
            let mut huge = vec![b'x'; MAX_FRAME_BYTES as usize + 1];
            huge.push(b'\n');
            let _ = w.write_all(&huge);
            let _ = write_frame(w, &req(1, "initialize"));
            let mut line = String::new();
            assert_eq!(r.read_line(&mut line).unwrap(), 0, "got {line:?}");
        },
    );

    let (client, server) = UnixStream::pair().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            handle_client(
                server,
                &shared,
                &stopping,
                &resolve,
                Duration::from_millis(60),
            );
            let _ = done_tx.send(());
        });
        let timed_out = done_rx.recv_timeout(Duration::from_millis(500)).is_ok();
        drop(client);
        assert!(
            timed_out,
            "stalled client did not disconnect within io_timeout"
        );
    });

    let (mut trickle_client, trickle_server) = UnixStream::pair().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let trickle_done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            handle_client(
                trickle_server,
                &shared,
                &stopping,
                &resolve,
                Duration::from_millis(80),
            );
            let _ = done_tx.send(());
        });
        scope.spawn(|| {
            while !trickle_done.load(Ordering::Relaxed) {
                if trickle_client.write_all(b" ").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        });
        let timed_out = done_rx.recv_timeout(Duration::from_millis(450)).is_ok();
        trickle_done.store(true, Ordering::Relaxed);
        assert!(
            timed_out,
            "trickling client held worker past per-frame wall-clock deadline"
        );
    });
}

#[test]
fn admission_cap_drops_overflow_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let program = write_stub(dir.path(), OK_STUB);
    let work = named_login(dir.path(), "work", false);
    let sock = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let child = spawn_and_handshake(&program, work.key(), &work.env(&BTreeMap::new())).unwrap();
    let stop = AtomicBool::new(false);
    let resolve = || Ok(work.clone());
    struct StopOnDrop<'a>(&'a AtomicBool);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            serve_listener(
                listener,
                child,
                &resolve,
                || stop.load(Ordering::SeqCst),
                Duration::from_secs(30),
            )
        });
        let _stop_guard = StopOnDrop(&stop);
        let mut active: Vec<_> = (0..BROKER_WORKERS)
            .map(|_| {
                let mut stream = UnixStream::connect(&sock).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                assert_eq!(
                    send_recv(&mut stream, &mut reader, &req(1, "initialize"))["id"],
                    1
                );
                (stream, reader)
            })
            .collect();
        let mut queued: Vec<_> = (0..BROKER_QUEUE_CAP)
            .map(|_| UnixStream::connect(&sock).unwrap())
            .collect();
        let mut overflow: Vec<_> = (0..4)
            .map(|_| UnixStream::connect(&sock).unwrap())
            .collect();
        for probe in &mut overflow {
            probe
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut byte = [0u8; 1];
            assert_eq!(
                std::io::Read::read(probe, &mut byte).unwrap(),
                0,
                "overflow client past BROKER_WORKERS + BROKER_QUEUE_CAP must be dropped"
            );
        }
        let mut tail = queued.pop().unwrap();
        queued.clear();
        overflow.clear();
        active.clear();
        let mut tail_reader = BufReader::new(tail.try_clone().unwrap());
        assert_eq!(
            send_recv(&mut tail, &mut tail_reader, &req(2, "initialize"))["result"],
            json!({})
        );
        drop((tail, tail_reader));
        let mut fresh = UnixStream::connect(&sock).unwrap();
        let mut reader = BufReader::new(fresh.try_clone().unwrap());
        assert_eq!(
            send_recv(&mut fresh, &mut reader, &req(3, "initialize"))["result"],
            json!({})
        );
        drop((fresh, reader));
        drop(_stop_guard);
        server.join().unwrap().unwrap();
    });
}

#[test]
fn request_timeout_stops_wedged_child_and_respawns_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("wedged-once");
    let program = write_stub(
        dir.path(),
        &format!(
            "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in\n*'\"initialize\"'*) request_id=$((request_id + 1)); printf '{{\"id\":%s,\"result\":{{\"pid\":%s}}}}\\n' \"$request_id\" \"$$\";;\n*'\"id\"'*) request_id=$((request_id + 1)); if [ ! -f '{}' ]; then : > '{}'; exec sleep 347; else printf '{{\"id\":%s,\"result\":{{\"pid\":%s}}}}\\n' \"$request_id\" \"$$\"; fi;;\nesac\ndone\n",
            marker.display(),
            marker.display()
        ),
    );
    let work = named_login(dir.path(), "work", false);
    let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
    lock(&shared).request_deadline = Duration::from_millis(150);
    let call = |method| {
        serve_request(
            &shared,
            &stopping,
            &|| Ok(work.clone()),
            method,
            Value::Null,
        )
    };
    let first_pid = call("initialize").unwrap().outcome.unwrap()["pid"]
        .as_u64()
        .unwrap();
    let err = call("account/rateLimits/read");
    assert!(matches!(err, Err(AppServerErr::Timeout)), "{err:?}");
    assert!(!lock(&shared).transport.child_is_live().unwrap());
    let recovered = call("account/rateLimits/read").expect("next request should respawn");
    assert_ne!(
        recovered.outcome.unwrap()["pid"].as_u64().unwrap(),
        first_pid
    );
}

#[test]
fn initialize_reports_a_failed_respawn_instead_of_cached_success() {
    let dir = tempfile::tempdir().unwrap();
    let program = write_stub(dir.path(), OK_STUB);
    let next =
        crate::agents::ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked("codex"));
    let (shared, stopping) = (spawn_shared(&program, &next), AtomicBool::new(false));
    lock(&shared).program = dir.path().join("missing-codex");
    assert!(
        lock(&shared)
            .respawn(next.key(), &next.env(&BTreeMap::new()))
            .is_err()
    );
    assert!(matches!(
        serve_request(
            &shared,
            &stopping,
            &|| Ok(next.clone()),
            "initialize",
            Value::Null
        ),
        Err(AppServerErr::Spawn(_))
    ));
}

#[test]
fn render_banner_clears_screen_then_shows_session_socket_and_status() {
    let with_session = render_banner(
        Some("query-engine"),
        Path::new("/run/user/1000/rimz/ws/codex-app-server.sock"),
    );
    assert!(
        with_session.starts_with("\x1b[2J\x1b[H"),
        "{with_session:?}"
    );
    assert!(with_session.contains("query-engine"), "{with_session:?}");
    assert!(
        with_session.contains("codex-app-server.sock"),
        "{with_session:?}"
    );
    assert!(with_session.contains("ready"), "{with_session:?}");

    let no_session = render_banner(None, Path::new("/run/x/codex-app-server.sock"));
    assert!(!no_session.contains("session:"), "{no_session:?}");
    assert!(
        no_session.contains("codex-app-server.sock"),
        "{no_session:?}"
    );
}
