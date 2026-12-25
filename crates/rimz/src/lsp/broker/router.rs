//! The single editor-traffic writer; socket pumps never touch the server transport.

use super::{
    RequestPhase, Shared, Transport,
    clients::{Action, ClientId, Clients, Event},
};
use crate::lsp::{
    LspErr, Result,
    admission::Shortfall,
    protocol,
    registry::{self, Lease, State, StopReason},
};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

pub(super) enum RouterEvent {
    Attach {
        stream: UnixStream,
        pid: u32,
        start_token: String,
        reply: mpsc::Sender<Result<ClientId>>,
    },
    Client(Event),
    Message(u64, Value),
    Reply(u64, ClientId, Value, Result<Value>),
    Starting(u64),
    Started(
        Arc<Transport>,
        Value,
        mpsc::Sender<Result<()>>,
        Option<bool>,
    ),
    Ended(StopReason),
    Refused(Shortfall),
    Close(StopReason),
}

struct Connection {
    stream: UnixStream,
    outbound: mpsc::SyncSender<Value>,
    writer: std::thread::JoinHandle<()>,
    pid: u32,
}

pub(super) fn run(shared: Arc<Shared>, events: mpsc::Receiver<RouterEvent>) {
    let server = shared
        .model
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry
        .server
        .clone();
    let mut router = Router {
        clients: Clients::new(server),
        connections: BTreeMap::new(),
        transport: None,
        pending: Vec::new(),
        held: Vec::new(),
        epoch: 0,
        next_client: 0,
    };
    for event in events {
        if let RouterEvent::Close(reason) = event {
            let stopped = serde_json::json!({"jsonrpc": "2.0", "method": protocol::STOPPED, "params": {"reason": reason}});
            for connection in std::mem::take(&mut router.connections).into_values() {
                if connection
                    .stream
                    .set_write_timeout(Some(std::time::Duration::from_secs(1)))
                    .is_err()
                {
                    let _ = connection.stream.shutdown(Shutdown::Both);
                }
                // The timeout bounds this send: a stalled writer fails and drops its queue.
                let _ = connection.outbound.send(stopped.clone());
                drop(connection.outbound);
                let _ = connection.writer.join();
                let _ = connection.stream.shutdown(Shutdown::Both);
            }
            break;
        }
        if let Err(error) = router.event(&shared, event) {
            tracing::warn!(%error, "editor router failed");
            shared.stop(StopReason::Crashed);
        }
    }
}

struct Router {
    clients: Clients,
    connections: BTreeMap<ClientId, Connection>,
    transport: Option<Arc<Transport>>,
    pending: Vec<(ClientId, Value, u64)>,
    held: Vec<(ClientId, Value)>,
    epoch: u64,
    next_client: u64,
}

struct EditorForward<'a>(&'a AtomicUsize);

impl Drop for EditorForward<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Router {
    fn event(&mut self, shared: &Shared, event: RouterEvent) -> Result<()> {
        let event = match event {
            RouterEvent::Attach {
                stream,
                pid,
                start_token,
                reply,
            } => {
                let _ = reply.send(self.attach(shared, stream, pid, start_token));
                return Ok(());
            }
            RouterEvent::Client(Event::Detach(id)) => {
                self.detach(shared, id);
                Event::Detach(id)
            }
            RouterEvent::Client(Event::ClientFrame(id, frame)) => {
                return self.client_frame(shared, id, frame);
            }
            RouterEvent::Client(event) => event,
            RouterEvent::Message(epoch, frame) => {
                if epoch != self.epoch {
                    return Ok(());
                }
                if frame["method"] == "$/progress" {
                    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
                    model.readiness.progress(&frame["params"], shared.elapsed());
                    shared.changed.notify_all();
                }
                Event::ServerMessage(frame)
            }
            RouterEvent::Reply(epoch, id, original, frame) => {
                if epoch != self.epoch {
                    return Ok(());
                }
                let Ok(frame) = frame else {
                    return Ok(());
                };
                self.pending
                    .retain(|(client, request, _)| *client != id || *request != original);
                Event::ServerReply(id, original, frame)
            }
            RouterEvent::Started(transport, initialize_result, replayed, initial_check_on_save) => {
                let current = shared
                    .settings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .editor_check_on_save;
                if current != initial_check_on_save {
                    transport.notify(
                        "workspace/didChangeConfiguration",
                        serde_json::json!({"settings":null}),
                    )?;
                }
                self.transport = Some(transport.clone());
                let actions = self
                    .clients
                    .event(Event::LifetimeStarted { initialize_result });
                self.actions(shared, actions)?;
                // Defer the replay ack until the writer flushes `initialized` and replayed frames
                // to stdin without blocking the router thread.
                transport.enqueue_flush(replayed)?;
                return Ok(());
            }
            RouterEvent::Starting(epoch) => {
                self.epoch = epoch;
                return Ok(());
            }
            RouterEvent::Ended(reason) => {
                self.epoch += 1;
                self.transport = None;
                self.pending.clear();
                let actions = self.clients.event(Event::LifetimeEnded(reason));
                self.actions(shared, actions)?;
                for (id, frame) in std::mem::take(&mut self.held) {
                    self.client_frame(shared, id, frame)?;
                }
                return Ok(());
            }
            RouterEvent::Refused(shortfall) => Event::Refused(shortfall),
            RouterEvent::Close(_) => return Ok(()),
        };
        let actions = self.clients.event(event);
        self.actions(shared, actions)
    }

    fn client_frame(&mut self, shared: &Shared, id: ClientId, frame: Value) -> Result<()> {
        if !self.connections.contains_key(&id) {
            return Ok(());
        }
        let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        if model.forced_retire.is_some() {
            return Ok(());
        }
        if !matches!(model.entry.state, State::Stopped { .. })
            && self.transport.as_ref().is_some_and(|transport| {
                !model.entry.state.is_running()
                    || model
                        .transport
                        .as_ref()
                        .is_none_or(|current| !Arc::ptr_eq(current, transport))
            })
        {
            self.held.push((id, frame));
            return Ok(());
        }
        let actions = self.clients.event(Event::ClientFrame(id, frame));
        if actions.iter().any(|action| {
            matches!(action, Action::RequestStart)
                || matches!(action, Action::ToServer(_, frame) if frame.get("id").is_some())
        }) {
            model.entry.request_count = model.entry.request_count.saturating_add(1);
            model.entry.last_request_at_ms = Some(crate::utils::time::unix_now_ms());
        }
        let _forward = actions
            .iter()
            .any(|action| matches!(action, Action::ToServer(..)))
            .then(|| {
                shared.editor_forwarding.fetch_add(1, Ordering::SeqCst);
                EditorForward(&shared.editor_forwarding)
            });
        drop(model);
        self.actions(shared, actions)
    }

    fn attach(
        &mut self,
        shared: &Shared,
        stream: UnixStream,
        pid: u32,
        start_token: String,
    ) -> Result<ClientId> {
        let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        let refusal = if let Some(reason) = model.forced_retire {
            Some(reason.to_string())
        } else if model.request_phase == RequestPhase::Closing {
            Some("broker is shutting down".to_owned())
        } else if let State::Stopped { reason, .. } = model.entry.state {
            Some(reason.to_string())
        } else if crate::proc::process_liveness(pid, Some(&start_token))
            != crate::proc::ProcessLiveness::Live
        {
            Some("lease process is not live".into())
        } else if self.connections.len() >= 8 {
            Some("editor limit reached".into())
        } else {
            None
        };
        if let Some(message) = refusal {
            return Err(LspErr::Server {
                code: -32003,
                message,
            });
        }
        let mut writer = stream.try_clone()?;
        let id = ClientId(self.next_client + 1);
        let (outbound, frames) = mpsc::sync_channel(1024);
        let sender = shared.router.clone();
        let writer = std::thread::Builder::new().spawn(move || {
            for frame in frames {
                if protocol::write_frame(&mut writer, &frame).is_err() {
                    break;
                }
            }
            let _ = sender.send(RouterEvent::Client(Event::Detach(id)));
        })?;
        let since_ms = crate::utils::time::unix_now_ms();
        let model_ref = &mut *model;
        model_ref.lifecycle.register(
            &mut model_ref.entry.leases,
            Lease {
                launch_id: None,
                pid,
                start_token,
                since_ms,
            },
        );
        self.next_client += 1;
        self.connections.insert(
            id,
            Connection {
                stream,
                outbound,
                writer,
                pid,
            },
        );
        let actions = self.clients.event(Event::Attach {
            id,
            pid,
            name: None,
            since_ms,
        });
        model.entry.attached = self.clients.attached();
        drop(model);
        self.actions(shared, actions)?;
        Ok(id)
    }

    fn detach(&mut self, shared: &Shared, id: ClientId) {
        self.held.retain(|(client, _)| *client != id);
        if let Some(connection) = self.connections.remove(&id) {
            let _ = connection.stream.shutdown(Shutdown::Both);
            if !self
                .connections
                .values()
                .any(|other| other.pid == connection.pid)
            {
                let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
                let model = &mut *model;
                model
                    .lifecycle
                    .retain(&mut model.entry.leases, shared.elapsed(), |lease| {
                        lease.launch_id.is_some() || lease.pid != connection.pid
                    });
            }
        }
        self.pending.retain(|(client, _, request)| {
            if *client != id {
                return true;
            }
            if let Some(transport) = &self.transport {
                transport.cancel(*request);
            }
            false
        });
    }

    fn actions(&mut self, shared: &Shared, actions: Vec<Action>) -> Result<()> {
        let mut actions = VecDeque::from(actions);
        while let Some(action) = actions.pop_front() {
            match action {
                Action::ToServer(client, frame) => self.forward(shared, client, frame)?,
                Action::ToClient(id, frame) => {
                    if self
                        .connections
                        .get(&id)
                        .is_some_and(|c| c.outbound.try_send(frame).is_err())
                    {
                        self.detach(shared, id);
                        actions.extend(self.clients.event(Event::Detach(id)));
                    }
                }
                Action::Detach(id) => {
                    self.detach(shared, id);
                    actions.extend(self.clients.event(Event::Detach(id)));
                    actions.push_back(Action::Publish);
                }
                Action::Publish => {
                    let (check_on_save, changed) = {
                        let mut settings =
                            shared.settings.lock().unwrap_or_else(|e| e.into_inner());
                        let next = settings
                            .editor_check_on_save
                            .map(|_| !self.connections.is_empty());
                        let changed = next != settings.editor_check_on_save;
                        settings.editor_check_on_save = next;
                        (next, changed)
                    };
                    if changed && let Some(transport) = &self.transport {
                        transport.notify(
                            "workspace/didChangeConfiguration",
                            serde_json::json!({"settings":null}),
                        )?;
                    }
                    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
                    if model.request_phase == RequestPhase::Closing {
                        continue;
                    }
                    model.entry.attached = self.clients.attached();
                    model.entry.editor_check_on_save = check_on_save;
                    if model.should_retire() {
                        shared.changed.notify_all();
                    }
                    if let Err(error) = registry::publish(&model.entry) {
                        tracing::warn!(%error, "cannot publish attached editors");
                    }
                }
                Action::RequestStart => {
                    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(model.entry.state, State::Dormant { .. })
                        && model.forced_retire.is_none()
                        && model.request_phase == RequestPhase::Serving
                    {
                        model.start_requested = true;
                        shared.changed.notify_all();
                    }
                }
            }
        }
        Ok(())
    }

    fn forward(&mut self, shared: &Shared, client: ClientId, frame: Value) -> Result<()> {
        let Some(transport) = &self.transport else {
            return Ok(());
        };
        let Some(method) = frame["method"].as_str() else {
            return Ok(());
        };
        if let Some(original) = frame.get("id") {
            let original = original.clone();
            let reply_id = original.clone();
            let sender = shared.router.clone();
            let epoch = self.epoch;
            let id = transport.request_with(
                method,
                frame["params"].clone(),
                Box::new(move |reply| {
                    let _ = sender.send(RouterEvent::Reply(epoch, client, reply_id, reply));
                }),
            )?;
            self.pending.push((client, original, id));
        } else if method == "$/cancelRequest" {
            if let Some((_, _, id)) = self
                .pending
                .iter()
                .find(|(id, original, _)| *id == client && *original == frame["params"]["id"])
            {
                transport.notify(method, serde_json::json!({"id":id}))?;
            }
        } else {
            transport.notify(method, frame["params"].clone())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::broker::{Lifecycle, Model, Readiness};
    use std::io::{BufReader, Read};
    use std::sync::{Condvar, Mutex};

    fn shared(router: mpsc::Sender<RouterEvent>) -> Arc<Shared> {
        let entry = serde_json::from_value(serde_json::json!({"root": "/checkout", "server": "rust", "nonce": "n", "broker_pid": 1, "broker_start_token": "t", "server_pid": null, "server_start_token": null, "state": "ready", "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 0, "settings_hash": "s", "request_count": 0, "last_request_at_ms": null, "peak_rss_kb": 0, "leases": []})).unwrap();
        Arc::new(Shared {
            policy: Default::default(),
            settings: Arc::new(Mutex::new(crate::lsp::broker::Settings {
                kind: crate::config::LspServerKind::Generic,
                options: Value::Null,
                editor_check_on_save: None,
            })),
            router: router.clone(),
            model: Mutex::new(Model {
                entry,
                lifecycle: Lifecycle::default(),
                readiness: Readiness::default(),
                not_ready_since_ms: 0,
                transport: None,
                request_phase: RequestPhase::Serving,
                start_requested: false,
                retiring: false,
                forced_retire: None,
                refusal_epoch: 0,
                stop_epoch: 0,
                refusal: None,
                lifetime_peak_kb: 0,
                ready_footprint_kb: None,
                dormant_ms: None,
                watch_due: None,
            }),
            changed: Condvar::new(),
            started: std::time::Instant::now(),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            editor_forwarding: AtomicUsize::new(0),
            requests: Default::default(),
            #[cfg(feature = "testkit")]
            ticks: Mutex::new(None),
        })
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
                        Value::Null,
                        mpsc::channel().0,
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
                            writer: std::thread::spawn(|| {}),
                            pid: 1,
                        },
                    );
                    router.clients.event(Event::Attach {
                        id,
                        pid: 1,
                        name: None,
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
                    router.event(&shared, RouterEvent::Client(Event::ClientFrame(id, serde_json::json!({"method": "textDocument/didOpen", "params": {"textDocument": {"uri": "file:///u", "languageId": "rust", "version": 1, "text": "old"}}})))).unwrap();
                    if restarting {
                        let mut model = shared.model.lock().unwrap();
                        model.entry.state = State::Starting;
                        model.transport = None;
                    }
                    router.event(&shared, RouterEvent::Client(Event::ClientFrame(id, serde_json::json!({"id": 7, "method": "textDocument/hover", "params": {"textDocument": {"uri": "file:///u"}}})))).unwrap();
                    router.event(&shared, RouterEvent::Client(Event::ClientFrame(id, serde_json::json!({"method": "textDocument/didChange", "params": {"textDocument": {"uri": "file:///u", "version": 2}, "contentChanges": [{"text": "new"}]}})))).unwrap();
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
                        router
                            .event(&shared, RouterEvent::Client(Event::Detach(id)))
                            .unwrap();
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
        attached.recv().unwrap().unwrap();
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
            (attached.recv().unwrap().unwrap(), editor)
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

        router
            .event(&shared, RouterEvent::Client(Event::Detach(first)))
            .unwrap();
        let entry = published();
        assert_eq!(entry.attached.len(), 1);
        assert_eq!(entry.leases.len(), 1);
        assert_eq!(entry.editor_check_on_save, Some(true));

        router
            .event(&shared, RouterEvent::Client(Event::Detach(second)))
            .unwrap();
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
                RouterEvent::Client(Event::ClientFrame(
                    exiting,
                    serde_json::json!({"method": "exit"}),
                )),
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

        router
            .event(&shared, RouterEvent::Client(Event::Detach(exiting)))
            .unwrap();
        let entry = published();
        assert!(entry.attached.is_empty());
        assert!(entry.leases.is_empty());
        assert_eq!(entry.editor_check_on_save, Some(false));
    }
}
