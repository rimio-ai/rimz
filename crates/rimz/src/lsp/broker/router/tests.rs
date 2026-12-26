use super::*;
use std::io::{BufRead, BufReader, Read, Write};

fn shared(router: mpsc::Sender<RouterEvent>) -> Arc<Shared> {
    Arc::new(super::super::test_shared(State::Ready, router))
}

#[test]
fn stopped_lifetimes_hold_editor_frames_until_ended() {
    for reason in [StopReason::Recycled, StopReason::Idle] {
        for restarting in [false, true] {
            for detached in [false, true] {
                let shared = shared(mpsc::channel().0);
                let (mut server, wire) = UnixStream::pair().unwrap();
                server.set_nonblocking(true).unwrap();
                let transport = Transport::start(
                    wire.try_clone().unwrap(),
                    wire,
                    shared.settings.clone(),
                    |_| {},
                    || {},
                );
                shared.model.lock().unwrap().transport = Some(transport.clone());
                let mut router = Router {
                    clients: Clients::new("rust".into()),
                    connections: BTreeMap::new(),
                    transport: None,
                    pending: Vec::new(),
                    held: Vec::new(),
                    epoch: 0,
                    next_client: 0,
                };
                let id = ClientId(1);
                let (_editor, stream) = UnixStream::pair().unwrap();
                let (outbound, replies) = mpsc::sync_channel(1024);
                router.connections.insert(
                    id,
                    Connection {
                        stream,
                        outbound,
                        done: mpsc::channel().1,
                        pid: 1,
                    },
                );
                router.clients.event(Event::Attach {
                    id,
                    pid: 1,
                    since_ms: 0,
                });
                router.clients.event(Event::ClientFrame(
                    id,
                    serde_json::json!({"method": "initialized"}),
                ));
                router
                    .event(
                        &shared,
                        RouterEvent::Started(
                            transport.clone(),
                            serde_json::json!({"capabilities": {}}),
                            mpsc::channel().0,
                            None,
                        ),
                    )
                    .unwrap();
                shared.stop(reason);
                router
                    .event(
                        &shared,
                        RouterEvent::ClientFrame(
                            id,
                            serde_json::json!({"method": "textDocument/didOpen", "params": {"textDocument": {"uri": "file:///u", "languageId": "rust", "version": 1, "text": "old"}}}),
                        ),
                    )
                    .unwrap();
                if restarting {
                    let mut model = shared.model.lock().unwrap();
                    model.entry.state = State::Starting;
                    model.transport = None;
                }
                router
                    .event(
                        &shared,
                        RouterEvent::ClientFrame(
                            id,
                            serde_json::json!({"id": 7, "method": "textDocument/hover", "params": {"textDocument": {"uri": "file:///u"}}}),
                        ),
                    )
                    .unwrap();
                router
                    .event(
                        &shared,
                        RouterEvent::ClientFrame(
                            id,
                            serde_json::json!({"method": "textDocument/didChange", "params": {"textDocument": {"uri": "file:///u", "version": 2}, "contentChanges": [{"text": "new"}]}}),
                        ),
                    )
                    .unwrap();
                assert_eq!(
                    server.read(&mut [0]).unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock,
                    "stopped transport must receive no editor frames"
                );
                assert!(replies.try_recv().is_err(), "held requests must not fail");
                assert!(
                    router.clients.attached()[0].open.is_empty(),
                    "frames must wait until Clients is inactive"
                );
                if detached {
                    router.event(&shared, RouterEvent::Detach(id)).unwrap();
                }
                router.event(&shared, RouterEvent::Ended(reason)).unwrap();
                assert_eq!(
                    shared.model.lock().unwrap().start_requested,
                    !restarting && !detached
                );
                assert_eq!(router.clients.attached().len(), usize::from(!detached));
                for frame in replies.try_iter() {
                    assert!(frame.get("error").is_none(), "{frame}");
                    assert_ne!(frame["method"], "window/showMessage", "{frame}");
                }
                shared.model.lock().unwrap().transport = Some(transport.clone());
                router
                    .event(
                        &shared,
                        RouterEvent::Started(
                            transport,
                            serde_json::json!({"capabilities": {}}),
                            mpsc::channel().0,
                            None,
                        ),
                    )
                    .unwrap();
                if detached {
                    assert_eq!(
                        server.read(&mut [0]).unwrap_err().kind(),
                        std::io::ErrorKind::WouldBlock
                    );
                } else {
                    server.set_nonblocking(false).unwrap();
                    server
                        .set_read_timeout(Some(std::time::Duration::from_secs(1)))
                        .unwrap();
                    let mut server = BufReader::new(server);
                    let open = protocol::read_frame(&mut server).unwrap();
                    let request = protocol::read_frame(&mut server).unwrap();
                    assert_eq!(open["method"], "textDocument/didOpen");
                    assert_eq!(open["params"]["textDocument"]["text"], "new");
                    assert_eq!(request["method"], "textDocument/hover");
                }
            }
        }
    }
}

#[test]
fn close_sends_every_editor_the_stop_reason_before_closing() {
    let (router, events) = mpsc::channel();
    let shared = shared(router.clone());
    let running = std::thread::spawn({
        let shared = shared.clone();
        move || run(shared, events)
    });
    let (editor, stream) = UnixStream::pair().unwrap();
    let pid = std::process::id();
    let (reply, attached) = mpsc::channel();
    router
        .send(RouterEvent::Attach {
            stream,
            pid,
            start_token: crate::proc::process_start_token(pid).unwrap(),
            reply,
        })
        .unwrap();
    let (_id, ready) = attached.recv().unwrap().unwrap();
    let _ = ready.send(());
    router
        .send(RouterEvent::Close(StopReason::CheckoutRemoved))
        .unwrap();
    running.join().unwrap();
    let mut editor = BufReader::new(editor);
    let mut last = None;
    while let Ok(frame) = protocol::read_frame(&mut editor) {
        last = Some(frame);
    }
    assert_eq!(
        last,
        Some(
            serde_json::json!({"jsonrpc": "2.0", "method": protocol::STOPPED, "params": {"reason": "checkout removed"}})
        )
    );
}

#[test]
fn second_editor_detach_and_exit_publish_empty_attached_state() {
    let root = tempfile::tempdir().unwrap();
    let (router_tx, _router_rx) = mpsc::channel();
    let shared = shared(router_tx);
    shared.model.lock().unwrap().entry.root = root.path().to_path_buf();
    shared.settings.lock().unwrap().editor_check_on_save = Some(false);
    let directory = registry::directory(root.path(), "rust").unwrap();
    struct RegistryCleanup(std::path::PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RegistryCleanup(directory.clone());

    let mut router = Router {
        clients: Clients::new("rust".into()),
        connections: BTreeMap::new(),
        transport: None,
        pending: Vec::new(),
        held: Vec::new(),
        epoch: 0,
        next_client: 0,
    };
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let attach = |router: &mut Router| {
        let (editor, stream) = UnixStream::pair().unwrap();
        let (reply, attached) = mpsc::channel();
        router
            .event(
                &shared,
                RouterEvent::Attach {
                    stream,
                    pid,
                    start_token: token.clone(),
                    reply,
                },
            )
            .unwrap();
        let (id, ready) = attached.recv().unwrap().unwrap();
        let _ = ready.send(());
        (id, editor)
    };
    let published = || -> registry::Entry {
        serde_json::from_slice(&std::fs::read(directory.join("entry.json")).unwrap()).unwrap()
    };

    let (first, _first_editor) = attach(&mut router);
    let (second, _second_editor) = attach(&mut router);
    let entry = published();
    assert_eq!(entry.attached.len(), 2);
    assert_eq!(entry.leases.len(), 1);
    assert_eq!(entry.editor_check_on_save, Some(true));

    router.event(&shared, RouterEvent::Detach(first)).unwrap();
    let entry = published();
    assert_eq!(entry.attached.len(), 1);
    assert_eq!(entry.leases.len(), 1);
    assert_eq!(entry.editor_check_on_save, Some(true));

    router.event(&shared, RouterEvent::Detach(second)).unwrap();
    let entry = published();
    assert!(entry.attached.is_empty());
    assert!(entry.leases.is_empty());
    assert_eq!(entry.editor_check_on_save, Some(false));
    assert_eq!(
        shared.settings.lock().unwrap().editor_check_on_save,
        Some(false)
    );

    let (exiting, _exiting_editor) = attach(&mut router);
    let entry = published();
    assert_eq!(entry.attached.len(), 1);
    assert_eq!(entry.leases.len(), 1);
    assert_eq!(entry.editor_check_on_save, Some(true));

    router
        .event(
            &shared,
            RouterEvent::ClientFrame(exiting, serde_json::json!({"method": "exit"})),
        )
        .unwrap();
    let entry = published();
    assert!(entry.attached.is_empty());
    assert!(entry.leases.is_empty());
    assert_eq!(entry.editor_check_on_save, Some(false));
    assert_eq!(
        shared.settings.lock().unwrap().editor_check_on_save,
        Some(false)
    );

    router.event(&shared, RouterEvent::Detach(exiting)).unwrap();
    let entry = published();
    assert!(entry.attached.is_empty());
    assert!(entry.leases.is_empty());
    assert_eq!(entry.editor_check_on_save, Some(false));
}

#[test]
fn failed_attach_configuration_notify_rolls_back_client_and_keeps_stream_writable() {
    let root = tempfile::tempdir().unwrap();
    let (router_tx, _router_rx) = mpsc::channel();
    let shared = shared(router_tx);
    {
        let mut model = shared.model();
        model.entry.root = root.path().to_path_buf();
        model.entry.editor_check_on_save = Some(false);
    }
    shared.settings().editor_check_on_save = Some(false);
    let directory = registry::directory(root.path(), "rust").unwrap();
    struct RegistryCleanup(std::path::PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let entry_path = directory.join("entry.json");
    let _cleanup = RegistryCleanup(directory);

    let closed_transport = Transport::start(
        std::io::empty(),
        Vec::<u8>::new(),
        shared.settings.clone(),
        |_| {},
        || {},
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !closed_transport.is_closed() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let mut router = Router {
        clients: Clients::new("rust".into()),
        connections: BTreeMap::new(),
        transport: Some(closed_transport),
        pending: Vec::new(),
        held: Vec::new(),
        epoch: 0,
        next_client: 0,
    };
    let mut stale_entry = shared.model().entry.clone();
    stale_entry.attached = vec![registry::AttachedEditor {
        pid: 99_999,
        name: Some("stale".into()),
        since_ms: 1,
        open: Vec::new(),
    }];
    stale_entry.editor_check_on_save = Some(true);
    registry::publish(&stale_entry).unwrap();

    let (mut editor, stream) = UnixStream::pair().unwrap();
    let mut reply_stream = stream.try_clone().unwrap();
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let err = router
        .attach(&shared, stream, pid, token)
        .expect_err("attach must fail when check-on-save notify fails");
    assert!(!err.to_string().is_empty());
    assert!(
        router.connections.is_empty(),
        "failed attach must not leak connection"
    );
    assert!(
        router.clients.attached().is_empty(),
        "failed attach must not leak client state"
    );
    {
        let model = shared.model();
        assert!(
            model.entry.leases.is_empty(),
            "failed attach must not leak process lease"
        );
        assert!(
            model.entry.attached.is_empty(),
            "failed attach must not leave attached entry"
        );
        assert_eq!(model.entry.editor_check_on_save, Some(false));
    }
    assert_eq!(shared.settings().editor_check_on_save, Some(false));
    let published: registry::Entry =
        serde_json::from_slice(&std::fs::read(entry_path).unwrap()).unwrap();
    assert!(
        published.attached.is_empty(),
        "rollback must republish cleared attached editors: {:?}",
        published.attached
    );
    assert_eq!(published.editor_check_on_save, Some(false));

    reply_stream.write_all(b"{\"error\":true}\n").unwrap();
    let mut line = String::new();
    BufReader::new(&mut editor).read_line(&mut line).unwrap();
    assert_eq!(line, "{\"error\":true}\n");
}

#[test]
fn close_bounds_wait_when_editors_stop_reading() {
    let root = tempfile::tempdir().unwrap();
    let (router_tx, _router_rx) = mpsc::channel();
    let shared = shared(router_tx);
    shared.model().entry.root = root.path().to_path_buf();
    let directory = registry::directory(root.path(), "rust").unwrap();
    struct RegistryCleanup(std::path::PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RegistryCleanup(directory);

    let mut router = Router {
        clients: Clients::new("rust".into()),
        connections: BTreeMap::new(),
        transport: None,
        pending: Vec::new(),
        held: Vec::new(),
        epoch: 0,
        next_client: 0,
    };
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let mut ids = Vec::new();
    let mut editors = Vec::new();
    for _ in 0..4 {
        let (editor, stream) = UnixStream::pair().unwrap();
        let (id, ready) = router.attach(&shared, stream, pid, token.clone()).unwrap();
        let _ = ready.send(());
        ids.push(id);
        editors.push(editor);
    }

    let big_frame = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "window/logMessage",
        "params": {"type": 3, "message": "x".repeat(65_536)}
    });
    let full_outbound = router.connections[&ids[0]].outbound.clone();
    loop {
        match full_outbound.try_send(big_frame.clone()) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                std::thread::sleep(std::time::Duration::from_millis(20));
                if matches!(
                    full_outbound.try_send(big_frame.clone()),
                    Err(mpsc::TrySendError::Full(_))
                ) {
                    break;
                }
            }
            Err(mpsc::TrySendError::Disconnected(_)) => panic!("writer disconnected"),
        }
    }
    drop(full_outbound);
    for id in &ids[1..] {
        let outbound = &router.connections[id].outbound;
        for _ in 0..64 {
            outbound.try_send(big_frame.clone()).unwrap();
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(50));

    let (done_tx, done_rx) = mpsc::channel();
    let close_shared = shared.clone();
    let closing = std::thread::spawn(move || {
        let result = router.event(&close_shared, RouterEvent::Close(StopReason::Released));
        let _ = done_tx.send(result);
    });
    let closed = done_rx.recv_timeout(std::time::Duration::from_millis(2500));
    drop(editors);
    let _ = closing.join();
    assert!(
        matches!(closed, Ok(Ok(()))),
        "RouterEvent::Close must finish within shared deadline when editors stop reading: {closed:?}"
    );
}

#[test]
fn close_during_attach_handshake_does_not_precede_attach_reply() {
    let root = tempfile::tempdir().unwrap();
    let directory = registry::directory(root.path(), "rust").unwrap();
    struct RegistryCleanup(std::path::PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RegistryCleanup(directory);

    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();

    let (router, events) = mpsc::channel();
    let sh = shared(router.clone());
    sh.model().entry.root = root.path().to_path_buf();
    let running = std::thread::spawn({
        let sh = sh.clone();
        move || run(sh, events)
    });
    let (editor, stream) = UnixStream::pair().unwrap();
    let mut reply_stream = stream.try_clone().unwrap();
    let (reply, attached) = mpsc::channel();
    router
        .send(RouterEvent::Attach {
            stream,
            pid,
            start_token: token.clone(),
            reply,
        })
        .unwrap();
    let (_id, ready) = attached.recv().unwrap().unwrap();
    router
        .send(RouterEvent::Close(StopReason::CheckoutRemoved))
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    reply_stream
        .write_all(b"{\"ok\":true,\"nonce\":\"n\"}\n")
        .unwrap();
    let _ = ready.send(());
    running.join().unwrap();

    let mut reader = BufReader::new(editor);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).unwrap();
    assert_eq!(
        first_line, "{\"ok\":true,\"nonce\":\"n\"}\n",
        "rimz/stopped must not write ahead of attach reply line"
    );
    let stopped = protocol::read_frame(&mut reader).unwrap();
    assert_eq!(stopped["method"], protocol::STOPPED);

    let (router, events) = mpsc::channel();
    let sh = shared(router.clone());
    sh.model().entry.root = root.path().to_path_buf();
    let running = std::thread::spawn({
        let sh = sh.clone();
        move || run(sh, events)
    });
    let (mut editor, stream) = UnixStream::pair().unwrap();
    let (reply, attached) = mpsc::channel();
    router
        .send(RouterEvent::Attach {
            stream,
            pid,
            start_token: token,
            reply,
        })
        .unwrap();
    let (_id, ready) = attached.recv().unwrap().unwrap();
    router
        .send(RouterEvent::Close(StopReason::CheckoutRemoved))
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    drop(ready);
    running.join().unwrap();

    let mut leftover = Vec::new();
    editor.read_to_end(&mut leftover).unwrap();
    assert!(
        leftover.is_empty(),
        "dropping handshake readiness must not emit rimz/stopped: {:?}",
        String::from_utf8_lossy(&leftover)
    );
}
