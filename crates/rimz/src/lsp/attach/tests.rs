use super::*;
use serde_json::json;

#[test]
fn root_precedence() {
    let cwd = Path::new("/cwd");
    let first = json!({"params":{"rootUri":"file:///root%20uri","workspaceFolders":[{"uri":"file:///folder"}]}});
    assert_eq!(
        editor_root(Some(Path::new("/explicit")), &first, cwd).unwrap(),
        Path::new("/explicit")
    );
    assert_eq!(
        editor_root(None, &first, cwd).unwrap(),
        Path::new("/root uri")
    );
    assert_eq!(
        editor_root(
            None,
            &json!({"params":{"rootUri":null,"workspaceFolders":[{"uri":"file:///folder"}]}}),
            cwd
        )
        .unwrap(),
        Path::new("/folder")
    );
    assert_eq!(editor_root(None, &json!({"params":{}}), cwd).unwrap(), cwd);
    assert!(
        editor_root(
            None,
            &json!({"params":{"rootUri":"https://example.com"}}),
            cwd
        )
        .is_err()
    );
}

#[test]
fn relay_reports_the_stop_reason_the_broker_sent_last() {
    let reply = json!({"jsonrpc":"2.0","id":1,"result":null});
    let mut broker = Vec::new();
    protocol::write_frame(&mut broker, &reply).unwrap();
    let mut output = Vec::new();
    let closed = relay(&mut broker.clone().as_slice(), &mut output);
    assert!(matches!(closed, Outcome::BrokerClosed(reason) if reason == "closed"));
    assert_eq!(output, broker);

    protocol::write_frame(
        &mut broker,
        &json!({"jsonrpc":"2.0","method":protocol::STOPPED,"params":{"reason":"checkout removed"}}),
    )
    .unwrap();
    let mut output = Vec::new();
    let closed = relay(&mut broker.as_slice(), &mut output);
    assert!(
        matches!(&closed, Outcome::BrokerClosed(reason) if reason == "stopped: checkout removed")
    );
    let mut forwarded = output.as_slice();
    assert_eq!(protocol::read_frame(&mut forwarded).unwrap(), reply);
    assert!(forwarded.is_empty(), "the stop frame stays with attach");
}

#[test]
fn bridge_input_write_error_defers_to_output_pump_stop_reason() {
    use std::os::unix::net::UnixListener;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct GatedInput {
        bytes: std::io::Cursor<Vec<u8>>,
        ready: Option<mpsc::Receiver<()>>,
        delivered: Option<mpsc::Sender<()>>,
    }

    impl Read for GatedInput {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(ready) = self.ready.take() {
                let _ = ready.recv_timeout(Duration::from_secs(5));
            }
            let n = self.bytes.read(buf)?;
            if self.bytes.position() as usize >= self.bytes.get_ref().len()
                && let Some(delivered) = self.delivered.take()
            {
                let _ = delivered.send(());
            }
            Ok(n)
        }
    }

    let root = tempfile::tempdir().unwrap();
    let dir = registry::directory(root.path(), "rust").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = Cleanup(dir.clone());
    let listener = UnixListener::bind(dir.join("sock")).unwrap();

    let (read_closed_tx, read_closed_rx) = mpsc::channel();
    let (frame_fed_tx, frame_fed_rx) = mpsc::channel();
    let broker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        writeln!(
            stream,
            r#"{{"ok":true,"nonce":"test-nonce","client_id":1}}"#
        )
        .unwrap();
        let _init = protocol::read_frame(&mut reader).unwrap();
        stream.shutdown(Shutdown::Read).unwrap();
        read_closed_tx.send(()).unwrap();
        frame_fed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let _ = protocol::write_frame(
            &mut stream,
            &json!({
                "jsonrpc": "2.0",
                "method": protocol::STOPPED,
                "params": {"reason": "checkout removed"}
            }),
        );
    });

    let mut second_frame = Vec::new();
    protocol::write_frame(
        &mut second_frame,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/hover", "params": {}}),
    )
    .unwrap();
    let entry: registry::Entry = serde_json::from_value(json!({
        "root": root.path(),
        "server": "rust",
        "nonce": "test-nonce",
        "broker_pid": std::process::id(),
        "broker_start_token": "tok",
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
    let input = GatedInput {
        bytes: std::io::Cursor::new(second_frame),
        ready: Some(read_closed_rx),
        delivered: Some(frame_fed_tx),
    };
    let outcome = bridge(
        &entry,
        input,
        Vec::<u8>::new(),
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .unwrap();
    broker.join().unwrap();
    assert!(
        matches!(&outcome, Outcome::BrokerClosed(reason) if reason == "stopped: checkout removed"),
        "expected stopped reason from output pump, got {:?}",
        match outcome {
            Outcome::EditorClosed => "EditorClosed".to_owned(),
            Outcome::EditorFailed(e) => format!("EditorFailed({e})"),
            Outcome::BrokerClosed(r) => format!("BrokerClosed({r})"),
            Outcome::Refused(r) => format!("Refused({r})"),
        }
    );
}

#[test]
fn server_selection_requires_one_matching_configuration() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("Cargo.toml"), "").unwrap();
    let config: LspServerConfig = serde_json::from_value(
        json!({"command":["rust-analyzer"],"extensions":["rs"],"root-markers":["Cargo.toml"]}),
    )
    .unwrap();
    let mut servers = BTreeMap::from([("rust".into(), config.clone())]);
    let held = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "pyright"),
        crate::trust::ItemState::New,
        None,
        None,
    );
    assert_eq!(
        select_server(root.path(), &servers, Some(&held), None).unwrap(),
        "rust"
    );
    servers.insert("another".into(), config);
    assert!(
        select_server(root.path(), &servers, Some(&held), None)
            .unwrap_err()
            .to_string()
            .contains("--server")
    );
    assert_eq!(
        select_server(root.path(), &servers, Some(&held), Some("rust")).unwrap(),
        "rust"
    );
    assert!(select_server(root.path(), &servers, Some(&held), Some("missing")).is_err());
    std::fs::remove_file(root.path().join("Cargo.toml")).unwrap();
    assert!(
        select_server(root.path(), &servers, None, None)
            .unwrap_err()
            .to_string()
            .contains("--server")
    );
    assert!(matches!(
        select_server(root.path(), &servers, Some(&held), None),
        Err(LspErr::Held(refusal)) if refusal == held
    ));
}

#[test]
fn shim_refuses_foreign_files_and_replaces_its_own() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("rimz-lsp-rust");
    std::fs::write(&path, "#!/bin/sh\necho unrelated\n").unwrap();
    assert!(install_shim("rust", root.path()).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "#!/bin/sh\necho unrelated\n"
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(install_shim("rust", root.path()).unwrap(), path);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("#!/bin/sh\n"));
    assert!(text.contains("lsp attach --server"));
    assert_eq!(install_shim("rust", root.path()).unwrap(), path);
    assert!(install_shim("../escape", root.path()).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn target_admit_refuses_foreign_pid_ns() {
    let current_ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("foreign-attach");
    std::fs::create_dir_all(&project).unwrap();
    let resolved = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
    let paths =
        crate::disk::paths::StatePaths::for_workspace(resolved.workspace_id.clone()).unwrap();
    let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
    rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
    rec.host_pid_ns = Some(format!("{current_ns}9"));
    crate::workspace::record::write(&paths, &rec).unwrap();

    let mut target = Target {
        root: project.clone(),
        project: project.clone(),
        server: "rust".into(),
        servers: BTreeMap::new(),
        held_servers: BTreeMap::new(),
        policy: crate::config::LspConfig::default(),
        runtime: crate::RuntimePaths::for_project_root(&project).unwrap(),
        reconciled: false,
    };
    let mut queue = admission::WaitQueue::default();
    let err = target
        .admit(&mut queue)
        .err()
        .expect("foreign PID namespace must refuse lsp attach");
    assert!(
        matches!(&err, LspErr::Protocol(msg) if msg.contains("private PID namespace")),
        "expected private PID namespace refusal, got {err}"
    );
}

#[test]
fn target_admit_refuses_surviving_untrusted_broker() {
    use std::os::unix::net::UnixListener;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = registry::directory(&root, "rust").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = Cleanup(dir.clone());
    let sock_path = dir.join("sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let pid = std::process::id();
    let entry: registry::Entry = serde_json::from_value(json!({
        "root": root,
        "server": "rust",
        "nonce": "surviving-untrusted",
        "broker_pid": pid,
        "broker_start_token": crate::proc::process_start_token(pid).unwrap(),
        "server_pid": null,
        "server_start_token": null,
        "state": "ready",
        "started_at_ms": 0,
        "ready_at_ms": 0,
        "estimate_bytes": 1,
        "settings_hash": "untrusted-project-hash",
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": []
    }))
    .unwrap();
    registry::publish(&entry).unwrap();

    let broker = std::thread::spawn(move || {
        let mut retires = 0;
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            if req["op"] == "done" {
                break retires;
            }
            if req["op"] != "retire" {
                let reply = json!({"ok": req["op"] == "hello", "nonce": "surviving-untrusted"});
                let _ = writeln!(stream, "{reply}");
                continue;
            }
            assert_eq!(req["reason"], "untrusted");
            retires += 1;
            writeln!(
                stream,
                r#"{{"ok":true,"exiting":false,"nonce":"surviving-untrusted"}}"#
            )
            .unwrap();
        }
    });

    let machine_cfg: LspServerConfig = serde_json::from_value(json!({
        "command": ["stub"],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"]
    }))
    .unwrap();
    let refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
        crate::trust::ItemState::Changed,
        None,
        None,
    );
    let mut target = Target {
        root: root.clone(),
        project: root.clone(),
        server: "rust".into(),
        servers: BTreeMap::from([("rust".into(), machine_cfg)]),
        held_servers: BTreeMap::from([("rust".into(), refusal.clone())]),
        policy: crate::config::LspConfig::default(),
        runtime: crate::RuntimePaths::for_project_root(&root).unwrap(),
        reconciled: false,
    };
    let mut queue = admission::WaitQueue::default();
    let err = target
        .admit(&mut queue)
        .err()
        .expect("surviving untrusted broker must not be admitted");
    let mut stop = UnixStream::connect(&sock_path).unwrap();
    writeln!(stop, r#"{{"op":"done"}}"#).unwrap();
    assert_eq!(
        broker.join().unwrap(),
        1,
        "admit must send exactly one retire"
    );
    assert!(
        matches!(&err, LspErr::Held(got) if *got == refusal),
        "expected held refusal, got {err}"
    );
}

#[test]
fn target_admit_reconciles_once_and_refuses_untrusted_broker_appearing_during_wait() {
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::write(root.join("Cargo.toml"), "").unwrap();
    let dir = registry::directory(&root, "rust").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = Cleanup(dir.clone());
    let sock_path = dir.join("sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let make_entry = |nonce: &str, hash: &str| -> registry::Entry {
        serde_json::from_value(json!({
            "root": root,
            "server": "rust",
            "nonce": nonce,
            "broker_pid": pid,
            "broker_start_token": token,
            "server_pid": null,
            "server_start_token": null,
            "state": "ready",
            "started_at_ms": 0,
            "ready_at_ms": 0,
            "estimate_bytes": 1,
            "settings_hash": hash,
            "request_count": 0,
            "last_request_at_ms": null,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap()
    };
    registry::publish(&make_entry("stale-initial", "stale-hash")).unwrap();

    let retire_count = Arc::new(AtomicUsize::new(0));
    let broker_retires = retire_count.clone();
    let entry_path = dir.join("entry.json");
    let broker = std::thread::spawn(move || {
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            if req["op"] == "done" {
                break;
            }
            if req["op"] == "hello" {
                stream
                    .write_all(b"{\"ok\":true,\"nonce\":\"untrusted-mid-wait\"}\n")
                    .unwrap();
                let _ = stream.shutdown(Shutdown::Write);
                let _ = reader.read(&mut [0u8; 1]);
                continue;
            }
            assert_eq!(req["op"], "retire");
            let count = broker_retires.fetch_add(1, Ordering::SeqCst) + 1;
            let reply = if count == 1 {
                let _ = std::fs::remove_file(&entry_path);
                b"{\"ok\":true,\"exiting\":false,\"nonce\":\"stale-initial\"}\n".as_slice()
            } else {
                b"{\"ok\":true,\"exiting\":false,\"nonce\":\"untrusted-mid-wait\"}\n".as_slice()
            };
            stream.write_all(reply).unwrap();
            let _ = stream.shutdown(Shutdown::Write);
            let _ = reader.read(&mut [0u8; 1]);
        }
    });

    let server_cfg: LspServerConfig = serde_json::from_value(json!({
        "command": ["/bin/true"],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "policy": "required",
        "wait-timeout": "60s"
    }))
    .unwrap();
    let refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
        crate::trust::ItemState::Changed,
        None,
        None,
    );
    let mut target = Target {
        root: root.clone(),
        project: root.clone(),
        server: "rust".into(),
        servers: BTreeMap::from([("rust".into(), server_cfg)]),
        held_servers: BTreeMap::from([("rust".into(), refusal.clone())]),
        policy: crate::config::LspConfig {
            reserve_min: "1000000G".into(),
            ..Default::default()
        },
        runtime: crate::RuntimePaths::for_project_root(&root).unwrap(),
        reconciled: false,
    };
    let mut queue = admission::WaitQueue::default();

    let first = target.admit(&mut queue).unwrap();
    assert!(
        !first.wait_for_required.is_empty(),
        "first poll after retiring stale broker must enter required wait"
    );
    assert_eq!(retire_count.load(Ordering::SeqCst), 1);

    registry::publish(&make_entry("untrusted-mid-wait", "untrusted-mid-wait-hash")).unwrap();
    let second = target
        .admit(&mut queue)
        .err()
        .expect("untrusted broker appearing during wait must be refused");
    assert!(
        matches!(&second, LspErr::Held(got) if *got == refusal),
        "expected held refusal, got {second}"
    );

    let mut stop = UnixStream::connect(&sock_path).unwrap();
    writeln!(stop, r#"{{"op":"done"}}"#).unwrap();
    broker.join().unwrap();
    assert_eq!(
        retire_count.load(Ordering::SeqCst),
        1,
        "subsequent wait polls must not reconcile again"
    );
}

#[test]
fn bridge_non_exit_write_block_does_not_deadlock_stop_reason() {
    use std::os::unix::net::UnixListener;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct NotifyingInput {
        bytes: std::io::Cursor<Vec<u8>>,
        delivered: Option<mpsc::Sender<()>>,
    }

    impl Read for NotifyingInput {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.bytes.read(buf)?;
            if self.bytes.position() as usize >= self.bytes.get_ref().len()
                && let Some(delivered) = self.delivered.take()
            {
                let _ = delivered.send(());
            }
            Ok(n)
        }
    }

    let root = tempfile::tempdir().unwrap();
    let dir = registry::directory(root.path(), "rust").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = Cleanup(dir.clone());
    let listener = UnixListener::bind(dir.join("sock")).unwrap();

    let (frame_fed_tx, frame_fed_rx) = mpsc::channel();
    let (release_broker_tx, release_broker_rx) = mpsc::channel();
    let broker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        writeln!(
            stream,
            r#"{{"ok":true,"nonce":"test-nonce","client_id":1}}"#
        )
        .unwrap();
        let _init = protocol::read_frame(&mut reader).unwrap();
        frame_fed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let _ = protocol::write_frame(
            &mut stream,
            &json!({
                "jsonrpc": "2.0",
                "method": protocol::STOPPED,
                "params": {"reason": "checkout removed"}
            }),
        );
        let _ = stream.shutdown(Shutdown::Write);
        let _ = release_broker_rx.recv_timeout(Duration::from_secs(5));
    });

    let mut large_frame = Vec::new();
    protocol::write_frame(
        &mut large_frame,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {"text": "x".repeat(4 * 1024 * 1024)}
        }),
    )
    .unwrap();
    let entry: registry::Entry = serde_json::from_value(json!({
        "root": root.path(),
        "server": "rust",
        "nonce": "test-nonce",
        "broker_pid": std::process::id(),
        "broker_start_token": "tok",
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
    let input = NotifyingInput {
        bytes: std::io::Cursor::new(large_frame),
        delivered: Some(frame_fed_tx),
    };
    let (done_tx, done_rx) = mpsc::channel();
    let bridge_thread = std::thread::spawn(move || {
        let result = bridge(
            &entry,
            input,
            Vec::<u8>::new(),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        );
        let _ = done_tx.send(result);
    });
    let result = done_rx.recv_timeout(Duration::from_secs(2));
    let _ = release_broker_tx.send(());
    broker.join().unwrap();
    let outcome = result
        .expect("bridge must not deadlock when a non-exit write blocks while broker closes")
        .unwrap();
    bridge_thread.join().unwrap();
    assert!(
        matches!(&outcome, Outcome::BrokerClosed(reason) if reason == "stopped: checkout removed"),
        "expected stopped reason from output pump"
    );
}

#[test]
fn target_admit_refuses_untrusted_broker_returned_by_admit_launch() {
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::write(root.join("Cargo.toml"), "").unwrap();
    let dir = registry::directory(&root, "rust").unwrap();
    let _cleanup = Cleanup(dir);

    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let untrusted: registry::Entry = serde_json::from_value(json!({
        "root": root,
        "server": "rust",
        "nonce": "raced-untrusted",
        "broker_pid": pid,
        "broker_start_token": token,
        "server_pid": null,
        "server_start_token": null,
        "state": "ready",
        "started_at_ms": 0,
        "ready_at_ms": 0,
        "estimate_bytes": 1,
        "settings_hash": "drifted-project-hash",
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": []
    }))
    .unwrap();

    let server_cfg: LspServerConfig = serde_json::from_value(json!({
        "command": ["/bin/true"],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"]
    }))
    .unwrap();
    let refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
        crate::trust::ItemState::Changed,
        None,
        None,
    );
    let mut target = Target {
        root: root.clone(),
        project: root.clone(),
        server: "rust".into(),
        servers: BTreeMap::from([("rust".into(), server_cfg)]),
        held_servers: BTreeMap::from([("rust".into(), refusal.clone())]),
        policy: crate::config::LspConfig::default(),
        runtime: crate::RuntimePaths::for_project_root(&root).unwrap(),
        reconciled: false,
    };

    let mut queue = admission::WaitQueue::default();
    let err = target
        .admit_with(&mut queue, |request, queue| {
            registry::publish(&untrusted).unwrap();
            admission::admit_launch(request, queue)
        })
        .err()
        .expect("untrusted broker returned via admit_launch must be refused");
    assert!(
        matches!(&err, LspErr::Held(got) if *got == refusal),
        "expected held refusal, got {err}"
    );
}
