use super::*;
use std::os::unix::net::UnixStream;
use std::time::Instant;

struct ChannelReader(mpsc::Receiver<u8>);

impl Read for ChannelReader {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let Some(first) = bytes.first_mut() else {
            return Ok(0);
        };
        match self.0.recv() {
            Ok(byte) => {
                *first = byte;
                Ok(1)
            }
            Err(_) => Ok(0),
        }
    }
}

fn send_frame(server: &mpsc::Sender<u8>, frame: &Value) {
    let mut bytes = Vec::new();
    protocol::write_frame(&mut bytes, frame).unwrap();
    for byte in bytes {
        server.send(byte).unwrap();
    }
}

struct ReleaseOnDrop(Option<mpsc::Sender<()>>);

impl ReleaseOnDrop {
    fn release(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.release();
    }
}

struct BlockingWriter {
    entered: Option<mpsc::Sender<()>>,
    release: mpsc::Receiver<()>,
    output: Arc<Mutex<Vec<u8>>>,
    dropped: Option<mpsc::Sender<()>>,
}

impl Write for BlockingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(entered) = self.entered.take() {
            let _ = entered.send(());
            let _ = self.release.recv_timeout(Duration::from_secs(5));
        }
        self.output.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for BlockingWriter {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(());
        }
    }
}

struct FailingWriter {
    fail_after_frames: usize,
    completed_frames: usize,
    dirty: bool,
}

impl Write for FailingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.completed_frames >= self.fail_after_frames {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "broken stdin",
            ));
        }
        self.dirty = true;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.dirty {
            self.dirty = false;
            self.completed_frames += 1;
        }
        Ok(())
    }
}

struct DropTrackedWriter {
    bytes: Vec<u8>,
    dropped: Option<mpsc::Sender<()>>,
}

impl Write for DropTrackedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for DropTrackedWriter {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(());
        }
    }
}

fn settings() -> Arc<Mutex<super::super::Settings>> {
    Arc::new(Mutex::new(super::super::Settings {
        kind: crate::config::LspServerKind::RustAnalyzer,
        options: Value::Null,
        editor_check_on_save: None,
        folders: Value::Null,
    }))
}

fn server_response(
    method: &str,
    params: &Value,
    options: &Value,
    folders: &Value,
) -> std::result::Result<Value, ()> {
    super::server_response(
        &super::super::Settings {
            kind: crate::config::LspServerKind::RustAnalyzer,
            options: options.clone(),
            editor_check_on_save: None,
            folders: folders.clone(),
        },
        method,
        params,
    )
}

#[test]
fn editor_check_on_save_overrides_only_while_attached() {
    for original in [
        Value::Null,
        json!({"checkOnSave":false,"cargo":{"targetDir":true}}),
        json!({"checkOnSave":true}),
    ] {
        let mut settings = super::super::Settings {
            kind: crate::config::LspServerKind::RustAnalyzer,
            options: original.clone(),
            editor_check_on_save: None,
            folders: Value::Null,
        };
        assert_eq!(settings.options(), original);
        settings.editor_check_on_save = Some(true);
        let mut expected = if original.is_null() {
            json!({})
        } else {
            original.clone()
        };
        expected["checkOnSave"] = json!(true);
        assert_eq!(settings.options(), expected);
        assert_eq!(
            super::server_response(
                &settings,
                "workspace/configuration",
                &json!({"items":[{}, {"section":"rust-analyzer"}, {"section":"rust-analyzer.checkOnSave"}, {"section":"checkOnSave"}, {"section":"cargo"}, {"section":"absent"}]}),
            ),
            Ok(json!([
                expected,
                expected,
                true,
                true,
                original["cargo"],
                null
            ]))
        );
        settings.editor_check_on_save = Some(false);
        assert_eq!(settings.options(), original);
    }
}

#[test]
fn python_and_generic_configuration_walk_sections_without_rust_prefixes() {
    assert_eq!(
        super::server_response(
            &super::super::Settings {
                kind: crate::config::LspServerKind::Ty,
                options: json!({"diagnosticMode":"openFilesOnly"}),
                editor_check_on_save: None,
                folders: Value::Null,
            },
            "workspace/configuration",
            &json!({"items":[{"section":"ty"}]}),
        ),
        Ok(json!([null]))
    );
    let options = json!({"python":{"analysis":{"typeCheckingMode":"strict"}},"pyright":{"disableOrganizeImports":true}});
    for kind in [
        crate::config::LspServerKind::Pyright,
        crate::config::LspServerKind::Ty,
        crate::config::LspServerKind::Basedpyright,
        crate::config::LspServerKind::Ruff,
        crate::config::LspServerKind::Generic,
    ] {
        assert_eq!(
            super::server_response(
                &super::super::Settings {
                    kind,
                    options: options.clone(),
                    editor_check_on_save: None,
                    folders: Value::Null,
                },
                "workspace/configuration",
                &json!({"items":[{"section":"python"},{"section":"pyright"},{"section":"python.analysis"},{"section":"absent"},{"section":"rust-analyzer.python"},{}]}),
            ),
            Ok(json!([
                options["python"],
                options["pyright"],
                options["python"]["analysis"],
                null,
                null,
                options
            ]))
        );
    }
}

#[test]
fn raw_replies_preserve_errors_and_report_closure() {
    let (server, reader) = mpsc::channel();
    let transport = Transport::start(
        ChannelReader(reader),
        Vec::<u8>::new(),
        settings(),
        |_| {},
        || {},
    );
    let (sender, replies) = mpsc::channel();
    let first = sender.clone();
    let id = transport
        .request_with(
            "first",
            Value::Null,
            Box::new(move |r| {
                first.send(r).unwrap();
            }),
        )
        .unwrap();
    let other = transport
        .request_with(
            "second",
            Value::Null,
            Box::new(move |r| {
                sender.send(r).unwrap();
            }),
        )
        .unwrap();
    assert_ne!(id, other);
    let frame = json!({"id": id, "error": {"code": -32602, "message": "bad position", "data": {"detail": 42}}});
    send_frame(&server, &frame);
    assert_eq!(replies.recv().unwrap().unwrap(), frame);
    drop(server);
    assert!(matches!(replies.recv().unwrap(), Err(LspErr::Protocol(_))));
}

#[test]
fn server_requests_receive_configuration_folders_and_acknowledgements() {
    let options = json!({"checkOnSave": false});
    let folders = json!([{"uri": "file:///checkout", "name": "checkout"}]);
    assert_eq!(
        server_response(
            "workspace/configuration",
            &json!({"items": [{"section": "rust-analyzer"}, {"section": "rust-analyzer.checkOnSave"}, {"section": "absent"}]}),
            &options,
            &folders
        ),
        Ok(json!([options, false, null]))
    );
    assert_eq!(
        server_response(
            "workspace/workspaceFolders",
            &Value::Null,
            &options,
            &folders
        ),
        Ok(folders.clone())
    );
    for method in [
        "client/registerCapability",
        "client/unregisterCapability",
        "window/workDoneProgress/create",
        "workspace/semanticTokens/refresh",
        "workspace/codeLens/refresh",
        "workspace/inlayHint/refresh",
        "workspace/diagnostic/refresh",
    ] {
        assert_eq!(
            server_response(method, &Value::Null, &options, &folders),
            Ok(Value::Null)
        );
    }
    assert!(server_response("workspace/applyEdit", &Value::Null, &options, &folders).is_err());
}

#[test]
fn server_sink_receives_notifications_and_acknowledged_refreshes() {
    let transport = Transport::for_writer(Vec::<u8>::new());
    let frames = [
        json!({"method": "$/progress", "params": {"token": 1}}),
        json!({"method": "textDocument/publishDiagnostics", "params": {"uri": "file:///u", "diagnostics": []}}),
        json!({"id": 1, "method": "workspace/diagnostic/refresh"}),
        json!({"id": 2, "method": "window/workDoneProgress/create"}),
    ];
    let mut bytes = Vec::new();
    for frame in &frames {
        protocol::write_frame(&mut bytes, frame).unwrap();
    }
    protocol::write_frame(
        &mut bytes,
        &json!({"id": 3, "method": "workspace/workspaceFolders"}),
    )
    .unwrap();
    protocol::write_frame(&mut bytes, &json!({"id": 4, "method": "unknown"})).unwrap();
    let (sender, sink) = mpsc::channel();
    assert!(
        transport
            .read(&mut bytes.as_slice(), &settings(), &|frame| {
                let _ = sender.send(frame);
            })
            .is_err()
    );
    assert_eq!(sink.try_iter().collect::<Vec<_>>(), frames);
}

#[test]
fn responses_match_ids_not_arrival_order() {
    let transport = Transport::for_writer(Vec::<u8>::new());
    let (_, first) = transport.request("first", Value::Null).unwrap();
    let (_, second) = transport.request("second", Value::Null).unwrap();
    let (_, failed) = transport.request("failed", Value::Null).unwrap();
    let mut bytes = Vec::new();
    for (id, result) in [(2, "second"), (1, "first")] {
        protocol::write_frame(&mut bytes, &json!({"id": id, "result": result})).unwrap();
    }
    protocol::write_frame(
        &mut bytes,
        &json!({"id": 3, "error": {"code": -32602, "message": "bad position"}}),
    )
    .unwrap();
    assert!(
        transport
            .read(&mut bytes.as_slice(), &settings(), &|_| {})
            .is_err()
    );
    assert_eq!(first.recv().unwrap().unwrap(), "first");
    assert_eq!(second.recv().unwrap().unwrap(), "second");
    assert!(matches!(
        failed.recv().unwrap(),
        Err(LspErr::Server { code: -32602, .. })
    ));
    transport.inner.closed.store(true, Ordering::Release);
    assert!(transport.request("after close", Value::Null).is_err());
}

#[test]
fn stalled_writer_keeps_senders_unblocked_then_fails_closed() {
    let (server, reader) = mpsc::channel();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut release = ReleaseOnDrop(Some(release_tx));
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let (closed_tx, closed_rx) = mpsc::channel();
    let written = Arc::new(Mutex::new(Vec::new()));
    let transport = Transport::start(
        ChannelReader(reader),
        BlockingWriter {
            entered: Some(entered_tx),
            release: release_rx,
            output: written.clone(),
            dropped: Some(dropped_tx),
        },
        settings(),
        |_| {},
        move || {
            let _ = closed_tx.send(());
        },
    );

    // Send the first frame on a helper thread so a synchronous writer fails by assertion rather
    // than hanging the test.
    let (sent_tx, sent_rx) = mpsc::channel();
    let first_transport = transport.clone();
    std::thread::spawn(move || {
        let _ = sent_tx.send(first_transport.notify("first", Value::Null));
    });
    let first_result = sent_rx
        .recv_timeout(Duration::from_millis(200))
        .expect("notify must not block on a stalled writer");
    assert!(
        first_result.is_ok(),
        "first notify failed: {first_result:?}"
    );
    entered_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("writer thread should enter write on the first frame");

    // Slot 1: pending request that must fail once the queue saturates.
    let (_, pending_rx) = transport.request("pending", Value::Null).unwrap();
    // Slot 2: request whose reply arrives after a server-initiated request, proving the reader
    // thread's reply to the server request (slot 3) never blocks on the stalled writer.
    let (probe_id, probe_rx) = transport.request("probe", Value::Null).unwrap();
    send_frame(
        &server,
        &json!({"jsonrpc": "2.0", "id": 99, "method": "workspace/workspaceFolders"}),
    );
    send_frame(
        &server,
        &json!({"jsonrpc": "2.0", "id": probe_id, "result": "reader-unblocked"}),
    );
    let probe_reply = probe_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("reader thread must not block on stalled stdin when replying to server requests");
    assert_eq!(probe_reply.unwrap(), "reader-unblocked");

    // Fill the remaining queue slots; every send must succeed without blocking.
    for index in 3..WRITER_QUEUE_CAPACITY {
        let result = transport.notify("fill", json!(index));
        assert!(
            result.is_ok(),
            "queue slot {index} failed before capacity {WRITER_QUEUE_CAPACITY}: {result:?}"
        );
    }

    // One more frame saturates the queue and closes the transport.
    let overflow = transport.notify("overflow", Value::Null);
    assert!(
        matches!(overflow, Err(LspErr::Protocol(_))),
        "overflow must fail with a protocol error, got {overflow:?}"
    );
    assert!(
        transport.is_closed(),
        "queue saturation must close the transport"
    );
    closed_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("on_close must fire on queue saturation without waiting for reader EOF");
    let pending_err = pending_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("pending request must fail on transport closure");
    assert!(
        matches!(pending_err, Err(LspErr::Protocol(_))),
        "expected protocol error for pending request, got {pending_err:?}"
    );

    // Every later send fails fast once closed.
    assert!(
        transport.notify("after-close", Value::Null).is_err(),
        "notify after close must fail fast"
    );
    assert!(
        transport.request("after-close", Value::Null).is_err(),
        "request after close must fail fast"
    );
    assert!(
        transport.flush(Duration::from_secs(1)).is_err(),
        "flush after close must fail fast"
    );

    // Unblock the writer; it must drop without writing the queued frames after closure.
    release.release();
    dropped_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("writer object must be released after closure unblocks");
    let mut frames = Vec::new();
    let bytes = written.lock().unwrap().clone();
    let mut slice = bytes.as_slice();
    while let Ok(frame) = protocol::read_frame(&mut slice) {
        frames.push(frame);
    }
    assert_eq!(
        frames.len(),
        1,
        "queued frames after saturation must not be written: got {} frames",
        frames.len()
    );
    assert_eq!(frames[0]["method"], "first");
    drop(server);
}

#[test]
fn write_error_closes_transport_and_wakes_on_close() {
    let (server, reader) = mpsc::channel();
    let (closed_tx, closed_rx) = mpsc::channel();
    let transport = Transport::start(
        ChannelReader(reader),
        FailingWriter {
            fail_after_frames: 1,
            completed_frames: 0,
            dirty: false,
        },
        settings(),
        |_| {},
        move || {
            let _ = closed_tx.send(());
        },
    );

    let (_, pending_rx) = transport.request("first", Value::Null).unwrap();
    // Wait until the first request has been written and flushed successfully.
    transport.flush(Duration::from_secs(1)).unwrap();

    // The second write fails with BrokenPipe on the writer thread.
    let _ = transport.notify("second", Value::Null);
    closed_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("on_close must fire on writer error without waiting for reader EOF");
    assert!(
        transport.is_closed(),
        "write error must mark the transport closed"
    );
    assert_eq!(
        transport.write_error().as_deref(),
        Some("broken stdin"),
        "transport must record the first writer error"
    );
    let pending_err = pending_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("pending request must fail when writer errors");
    assert!(
        matches!(pending_err, Err(LspErr::Protocol(_))),
        "expected protocol error for pending request, got {pending_err:?}"
    );
    assert!(
        transport.notify("after-error", Value::Null).is_err(),
        "notify must fail fast after write error"
    );
    assert!(
        transport.request("after-error", Value::Null).is_err(),
        "request must fail fast after write error"
    );
    drop(server);
}

#[test]
fn frames_arrive_in_fifo_order_and_flush_is_bounded() {
    // Part A: FIFO order across notify, request, and request_with, visible immediately after flush.
    let (mut server, client) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let transport = Transport::start(
        client.try_clone().unwrap(),
        client,
        settings(),
        |_| {},
        || {},
    );
    for seq in 0..9_u64 {
        match seq % 3 {
            0 => transport.notify("n", json!(seq)).unwrap(),
            1 => {
                let _ = transport.request("r", json!(seq)).unwrap();
            }
            _ => {
                let _ = transport
                    .request_with("rw", json!(seq), Box::new(|_| {}))
                    .unwrap();
            }
        }
    }
    transport.flush(Duration::from_secs(1)).unwrap();
    let mut reader = BufReader::new(&mut server);
    let mut received = Vec::new();
    for _ in 0..9 {
        let frame = protocol::read_frame(&mut reader).unwrap();
        received.push((
            frame["method"].as_str().unwrap().to_owned(),
            frame["params"].as_u64().unwrap(),
        ));
    }
    assert_eq!(
        received,
        vec![
            ("n".into(), 0),
            ("r".into(), 1),
            ("rw".into(), 2),
            ("n".into(), 3),
            ("r".into(), 4),
            ("rw".into(), 5),
            ("n".into(), 6),
            ("r".into(), 7),
            ("rw".into(), 8),
        ]
    );
    drop(transport);
    drop(server);

    // Part B: flush waits up to its bound when the writer is blocked, without closing transport.
    let (server, reader) = mpsc::channel();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut release = ReleaseOnDrop(Some(release_tx));
    let written = Arc::new(Mutex::new(Vec::new()));
    let transport = Transport::start(
        ChannelReader(reader),
        BlockingWriter {
            entered: Some(entered_tx),
            release: release_rx,
            output: written.clone(),
            dropped: None,
        },
        settings(),
        |_| {},
        || {},
    );
    let (sent_tx, sent_rx) = mpsc::channel();
    let first_transport = transport.clone();
    std::thread::spawn(move || {
        let _ = sent_tx.send(first_transport.notify("first", Value::Null));
    });
    sent_rx
        .recv_timeout(Duration::from_millis(200))
        .expect("notify must not block on a stalled writer")
        .unwrap();
    entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    transport.notify("second", Value::Null).unwrap();

    let started = Instant::now();
    let timed_out = transport.flush(Duration::from_millis(30));
    let elapsed = started.elapsed();
    assert!(
        timed_out.is_err(),
        "flush must fail when writer does not drain within bound, got {timed_out:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(20) && elapsed < Duration::from_secs(1),
        "flush must wait approximately its bound, waited {elapsed:?}"
    );
    assert!(
        !transport.is_closed(),
        "a flush timeout alone must not close the transport"
    );

    release.release();
    transport
        .flush(Duration::from_secs(1))
        .expect("flush must succeed once writer drains");
    let bytes = written.lock().unwrap().clone();
    let mut slice = bytes.as_slice();
    let first = protocol::read_frame(&mut slice).unwrap();
    let second = protocol::read_frame(&mut slice).unwrap();
    assert_eq!(first["method"], "first");
    assert_eq!(second["method"], "second");
    drop(transport);
    drop(server);
}

#[test]
fn writer_is_released_after_drop_and_after_child_death() {
    // Case A: dropping Transport releases the writer object even while the reader stays open.
    let (server, reader) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let transport = Transport::start(
        ChannelReader(reader),
        DropTrackedWriter {
            bytes: Vec::new(),
            dropped: Some(dropped_tx),
        },
        settings(),
        |_| {},
        || {},
    );
    transport.notify("ping", Value::Null).unwrap();
    transport.flush(Duration::from_secs(1)).unwrap();
    drop(transport);
    assert!(
        dropped_rx.recv_timeout(Duration::from_secs(1)).is_ok(),
        "writer object must be released when Transport drops even without reader EOF"
    );
    drop(server);

    // Case B: child death (reader EOF) releases the writer object while Transport is still held.
    let (server, reader) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let transport = Transport::start(
        ChannelReader(reader),
        DropTrackedWriter {
            bytes: Vec::new(),
            dropped: Some(dropped_tx),
        },
        settings(),
        |_| {},
        || {},
    );
    transport.notify("ping", Value::Null).unwrap();
    transport.flush(Duration::from_secs(1)).unwrap();
    drop(server);
    assert!(
        dropped_rx.recv_timeout(Duration::from_secs(1)).is_ok(),
        "writer object must be released after child death even while Transport is still held"
    );
    assert!(transport.is_closed());
    assert!(
        transport.notify("after-eof", Value::Null).is_err(),
        "notify must fail fast after child death"
    );
}
