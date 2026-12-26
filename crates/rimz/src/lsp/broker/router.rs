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
        reply: mpsc::Sender<Result<(ClientId, mpsc::Sender<()>)>>,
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
    ) -> Result<(ClientId, mpsc::Sender<()>)> {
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
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let sender = shared.router.clone();
        std::thread::Builder::new().spawn(move || {
            if ready_rx.recv().is_ok() {
                for frame in frames {
                    if protocol::write_frame(&mut writer, &frame).is_err() {
                        break;
                    }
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
            drop(ready_tx);
            self.rollback_attach(shared, id, prev_lifecycle, had_leases);
            return Err(error);
        }
        Ok((id, ready_tx))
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
        if model.request_phase == RequestPhase::Serving
            && let Err(error) = registry::publish(&model.entry)
        {
            tracing::warn!(%error, "cannot publish attached editors after rollback");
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
mod tests;
