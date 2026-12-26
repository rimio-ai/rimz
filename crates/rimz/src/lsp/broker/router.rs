use super::{
    RequestPhase, Shared, Transport,
    clients::{Action, ClientId, Clients, Event},
};
use crate::lsp::{
    Result,
    admission::Shortfall,
    protocol,
    registry::{self, Lease, State, StopReason},
};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, mpsc};

pub(super) enum RouterEvent {
    Attach {
        stream: UnixStream,
        pid: u32,
        start_token: String,
        reply: mpsc::Sender<Result<ClientId>>,
    },
    ClientFrame(ClientId, Value),
    Detach(ClientId),
    Message(u64, Value),
    Reply(u64, ClientId, Value, Value),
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
    done: mpsc::Receiver<()>,
    pid: u32,
}

pub(super) fn run(shared: Arc<Shared>, events: mpsc::Receiver<RouterEvent>) {
    let server = shared.model().entry.server.clone();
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
        let closing = matches!(event, RouterEvent::Close(_));
        if let Err(error) = router.event(&shared, event) {
            tracing::warn!(%error, "editor router failed");
            shared.stop(StopReason::Crashed);
        }
        if closing {
            break;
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
            RouterEvent::Detach(id) => {
                self.detach(shared, id);
                Event::Detach(id)
            }
            RouterEvent::ClientFrame(id, frame) => {
                return self.client_frame(shared, id, frame);
            }
            RouterEvent::Message(epoch, frame) => {
                if epoch != self.epoch {
                    return Ok(());
                }
                if frame["method"] == "$/progress" {
                    let mut model = shared.model();
                    model.readiness.progress(&frame["params"], shared.elapsed());
                    shared.changed.notify_all();
                }
                Event::ServerMessage(frame)
            }
            RouterEvent::Reply(epoch, id, original, frame) => {
                if epoch != self.epoch {
                    return Ok(());
                }
                self.pending
                    .retain(|(client, request, _)| *client != id || *request != original);
                Event::ServerReply(id, original, frame)
            }
            RouterEvent::Started(transport, initialize_result, replayed, initial_check_on_save) => {
                let current = shared.settings().editor_check_on_save;
                if current != initial_check_on_save {
                    notify_configuration_changed(&transport)?;
                }
                self.transport = Some(transport.clone());
                let actions = self
                    .clients
                    .event(Event::LifetimeStarted { initialize_result });
                self.actions(shared, actions)?;
                return transport.enqueue_flush(replayed);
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
            RouterEvent::Close(reason) => {
                let stopped = serde_json::json!({"jsonrpc": "2.0", "method": protocol::STOPPED, "params": {"reason": reason}});
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
                let mut pending = Vec::new();
                for connection in std::mem::take(&mut self.connections).into_values() {
                    if connection
                        .stream
                        .set_write_timeout(Some(std::time::Duration::from_secs(1)))
                        .is_err()
                    {
                        let _ = connection.stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    if connection.outbound.try_send(stopped.clone()).is_err() {
                        drop(connection.outbound);
                        let _ = connection.stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    drop(connection.outbound);
                    pending.push((connection.stream, connection.done));
                }
                for (stream, done) in pending {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if !remaining.is_zero() {
                        let _ = done.recv_timeout(remaining);
                    }
                    let _ = stream.shutdown(Shutdown::Both);
                }
                return Ok(());
            }
        };
        let actions = self.clients.event(event);
        self.actions(shared, actions)
    }

    fn client_frame(&mut self, shared: &Shared, id: ClientId, frame: Value) -> Result<()> {
        if !self.connections.contains_key(&id) {
            return Ok(());
        }
        let mut model = shared.model();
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
            .then(|| super::InFlight::enter(&shared.editor_forwarding));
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
        let mut model = shared.model();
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
            return Err(super::unavailable(message));
        }
        let mut writer = stream.try_clone()?;
        let id = ClientId(self.next_client + 1);
        let (outbound, frames) = mpsc::sync_channel(1024);
        let (done_tx, done) = mpsc::channel();
        let sender = shared.router.clone();
        std::thread::Builder::new().spawn(move || {
            for frame in frames {
                if protocol::write_frame(&mut writer, &frame).is_err() {
                    break;
                }
            }
            let _ = sender.send(RouterEvent::Detach(id));
            let _ = done_tx.send(());
        })?;
        let since_ms = crate::utils::time::unix_now_ms();
        let model_ref = &mut *model;
        let prev_lifecycle = model_ref.lifecycle;
        let had_leases = !model_ref.entry.leases.is_empty();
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
                done,
                pid,
            },
        );
        let actions = self.clients.event(Event::Attach { id, pid, since_ms });
        model.entry.attached = self.clients.attached();
        drop(model);
        if let Err(error) = self.actions(shared, actions) {
            self.rollback_attach(shared, id, prev_lifecycle, had_leases);
            return Err(error);
        }
        Ok(id)
    }

    fn rollback_attach(
        &mut self,
        shared: &Shared,
        id: ClientId,
        prev_lifecycle: super::lifecycle::Lifecycle,
        had_leases: bool,
    ) {
        if let Some(connection) = self.connections.remove(&id) {
            drop(connection.outbound);
            let _ = connection.done.recv();
            if !self
                .connections
                .values()
                .any(|other| other.pid == connection.pid)
            {
                let mut model = shared.model();
                let model = &mut *model;
                if had_leases {
                    model
                        .lifecycle
                        .retain(&mut model.entry.leases, shared.elapsed(), |lease| {
                            lease.launch_id.is_some() || lease.pid != connection.pid
                        });
                } else {
                    model
                        .entry
                        .leases
                        .retain(|lease| lease.launch_id.is_some() || lease.pid != connection.pid);
                    if model.entry.leases.is_empty() {
                        model.lifecycle = prev_lifecycle;
                    }
                }
            }
        }
        let _ = self.clients.event(Event::Detach(id));
        let check_on_save = {
            let mut settings = shared.settings();
            let next = settings
                .editor_check_on_save
                .map(|_| !self.connections.is_empty());
            settings.editor_check_on_save = next;
            next
        };
        let mut model = shared.model();
        model.entry.attached = self.clients.attached();
        model.entry.editor_check_on_save = check_on_save;
        if model.should_retire() {
            shared.changed.notify_all();
        }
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
                let mut model = shared.model();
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
                    actions.push_back(Action::Publish);
                }
                Action::Publish => {
                    let (check_on_save, changed) = {
                        let mut settings = shared.settings();
                        let next = settings
                            .editor_check_on_save
                            .map(|_| !self.connections.is_empty());
                        let changed = next != settings.editor_check_on_save;
                        settings.editor_check_on_save = next;
                        (next, changed)
                    };
                    if changed && let Some(transport) = &self.transport {
                        notify_configuration_changed(transport)?;
                    }
                    let mut model = shared.model();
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
                    let mut model = shared.model();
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
                    if let Ok(frame) = reply {
                        let _ = sender.send(RouterEvent::Reply(epoch, client, reply_id, frame));
                    }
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

fn notify_configuration_changed(transport: &Transport) -> Result<()> {
    transport.notify(
        "workspace/didChangeConfiguration",
        serde_json::json!({"settings": null}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Read};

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
                    router.event(&shared, RouterEvent::ClientFrame(id, serde_json::json!({"method": "textDocument/didOpen", "params": {"textDocument": {"uri": "file:///u", "languageId": "rust", "version": 1, "text": "old"}}}))).unwrap();
                    if restarting {
                        let mut model = shared.model.lock().unwrap();
                        model.entry.state = State::Starting;
                        model.transport = None;
                    }
                    router.event(&shared, RouterEvent::ClientFrame(id, serde_json::json!({"id": 7, "method": "textDocument/hover", "params": {"textDocument": {"uri": "file:///u"}}}))).unwrap();
                    router.event(&shared, RouterEvent::ClientFrame(id, serde_json::json!({"method": "textDocument/didChange", "params": {"textDocument": {"uri": "file:///u", "version": 2}, "contentChanges": [{"text": "new"}]}}))).unwrap();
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
        use std::io::{BufRead, Write};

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
            let id = router.attach(&shared, stream, pid, token.clone()).unwrap();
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
}
