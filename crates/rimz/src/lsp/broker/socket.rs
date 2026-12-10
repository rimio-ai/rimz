//! Bounded local requests; no query reaches stdio before readiness.

use super::{RequestPhase, Shared, clients::Event, registry, router::RouterEvent};
use crate::lsp::{
    LspErr, Result,
    protocol::{CallHierarchyItem, Position},
    registry::{LaunchId, Lease, State, StopReason},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const QUERY_ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TextDocument {
    uri: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DocumentPosition {
    text_document: TextDocument,
    position: Position,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct References {
    #[serde(flatten)]
    position: DocumentPosition,
    context: ReferenceContext,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReferenceContext {
    include_declaration: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "method", content = "params")]
enum QueryRequest {
    #[serde(rename = "textDocument/definition")]
    Definition(DocumentPosition),
    #[serde(rename = "textDocument/references")]
    References(References),
    #[serde(rename = "textDocument/hover")]
    Hover(DocumentPosition),
    #[serde(rename = "textDocument/implementation")]
    Implementation(DocumentPosition),
    #[serde(rename = "textDocument/documentSymbol")]
    DocumentSymbols {
        #[serde(rename = "textDocument")]
        text_document: TextDocument,
    },
    #[serde(rename = "workspace/symbol")]
    WorkspaceSymbols { query: String },
    #[serde(rename = "textDocument/prepareCallHierarchy")]
    PrepareCallHierarchy(DocumentPosition),
    #[serde(rename = "callHierarchy/incomingCalls")]
    IncomingCalls { item: CallHierarchyItem },
    #[serde(rename = "callHierarchy/outgoingCalls")]
    OutgoingCalls { item: CallHierarchyItem },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Operation {
    Attach {
        pid: u32,
        start_token: String,
    },
    Hello,
    Status,
    Retire {
        #[serde(default)]
        reason: Option<StopReason>,
    },
    Lease {
        launch_id: Option<LaunchId>,
        pid: u32,
        start_token: String,
    },
    Release {
        launch_id: Option<LaunchId>,
        pid: u32,
    },
    Stop {
        reason: StopReason,
    },
    Query {
        method: String,
        params: Value,
        wait_ms: u64,
    },
}

/// Accepted connections that still owe a reply, so terminal shutdown can wait for them.
#[derive(Default)]
pub(super) struct Requests {
    open: Mutex<Open>,
    answered: Condvar,
}

#[derive(Default)]
struct Open {
    closing: bool,
    streams: Vec<Arc<UnixStream>>,
}

struct Owed<'a> {
    requests: &'a Requests,
    stream: Arc<UnixStream>,
}

impl Requests {
    /// Refuses a connection once the drain has begun: nothing is read that cannot be answered.
    fn enroll(&self, stream: &Arc<UnixStream>) -> Option<Owed<'_>> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if open.closing {
            return None;
        }
        open.streams.push(stream.clone());
        Some(Owed {
            requests: self,
            stream: stream.clone(),
        })
    }

    /// Ends reads still waiting for a request line, waits up to `bound` for
    /// every owed reply, and returns how many it abandoned.
    pub(super) fn drain(&self, bound: Duration) -> usize {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.closing = true;
        for stream in &open.streams {
            let _ = stream.shutdown(std::net::Shutdown::Read);
        }
        self.answered
            .wait_timeout_while(open, bound, |open| !open.streams.is_empty())
            .unwrap_or_else(|e| e.into_inner())
            .0
            .streams
            .len()
    }
}

impl Drop for Owed<'_> {
    fn drop(&mut self) {
        let mut open = self.requests.open.lock().unwrap_or_else(|e| e.into_inner());
        open.streams
            .retain(|stream| !Arc::ptr_eq(stream, &self.stream));
        self.requests.answered.notify_all();
    }
}

pub(super) fn listen(listener: UnixListener, shared: Arc<Shared>) {
    std::thread::spawn(move || {
        loop {
            let accepted = listener.accept();
            #[cfg(feature = "testkit")]
            shared.tick(b'A');
            match accepted {
                Ok((stream, _)) => {
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        if let Err(error) = handle(stream, &shared) {
                            tracing::debug!(%error, "LSP socket request failed");
                        }
                    });
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    continue;
                }
                Err(error) if matches!(error.raw_os_error(), Some(code) if code == nix::libc::EMFILE || code == nix::libc::ENFILE) =>
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(_) => break,
            }
        }
    });
}

fn handle(stream: UnixStream, shared: &Shared) -> Result<()> {
    let stream = Arc::new(stream);
    let Some(owed) = shared.requests.enroll(&stream) else {
        return Ok(());
    };
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut line = String::new();
    let mut reader = BufReader::new(&*stream);
    reader.by_ref().take(1024 * 1024).read_line(&mut line)?;
    let mut attached = None;
    let response = if !line.ends_with('\n') {
        Err(LspErr::Protocol("incomplete request".into()))
    } else {
        serde_json::from_str::<Operation>(&line)
            .map_err(LspErr::from)
            .and_then(|operation| {
                if let Operation::Attach { pid, start_token } = operation {
                    let (reply, response) = std::sync::mpsc::channel();
                    shared
                        .router
                        .send(RouterEvent::Attach {
                            stream: stream.try_clone()?,
                            pid,
                            start_token,
                            reply,
                        })
                        .map_err(|_| LspErr::Server {
                            code: -32003,
                            message: "broker is shutting down".into(),
                        })?;
                    let id = response.recv().map_err(|_| LspErr::Server {
                        code: -32003,
                        message: "broker is shutting down".into(),
                    })??;
                    attached = Some(id);
                    Ok(json!({"ok":true,"client_id":id.0}))
                } else {
                    respond(operation, shared)
                }
            })
    };
    let mut response = response.unwrap_or_else(|error| match error {
        LspErr::Server { code, message } => json!({"error": {"code": code, "message": message}}),
        error => json!({"error": {"code": -32603, "message": error.to_string()}}),
    });
    response["nonce"] = json!(
        shared
            .model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry
            .nonce
    );
    let result = (|| {
        let mut reply = serde_json::to_vec(&response)?;
        reply.push(b'\n');
        let written = (&*stream).write_all(&reply);
        // An attached editor's end belongs to the router's `Close` from here on.
        drop(owed);
        written?;
        if let Some(id) = attached {
            stream.set_read_timeout(None)?;
            stream.set_write_timeout(None)?;
            while let Ok(frame) = crate::lsp::protocol::read_frame(&mut reader) {
                if shared
                    .router
                    .send(RouterEvent::Client(Event::ClientFrame(id, frame)))
                    .is_err()
                {
                    break;
                }
            }
        }
        Ok(())
    })();
    if let Some(id) = attached {
        let _ = shared.router.send(RouterEvent::Client(Event::Detach(id)));
    }
    result
}

fn respond(operation: Operation, shared: &Shared) -> Result<Value> {
    if let Operation::Query {
        method,
        params,
        wait_ms,
    } = operation
    {
        {
            let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
            if model.request_phase == RequestPhase::Serving {
                model.entry.last_request_at_ms = Some(crate::utils::time::unix_now_ms());
                registry::publish(&model.entry)?;
            }
        }
        return query(shared, &method, params, wait_ms);
    }
    if let Operation::Stop { reason } = operation {
        // Publish under the stop's lock, before notifying: no waiter sees the stop ahead of the
        // registry.
        let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        model.stop(reason);
        let published = if model.request_phase == RequestPhase::Serving {
            registry::publish(&model.entry)
        } else {
            Ok(())
        };
        shared.changed.notify_all();
        published?;
        return Ok(json!({"ok": true}));
    }
    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
    if model.request_phase == RequestPhase::Closing
        && !matches!(
            operation,
            Operation::Hello | Operation::Status | Operation::Retire { .. }
        )
    {
        return Err(LspErr::Protocol("broker is shutting down".into()));
    }
    let model = &mut *model;
    match operation {
        Operation::Hello => {
            return Ok(json!({"state": model.entry.state, "elapsed_ms": shared.elapsed()}));
        }
        Operation::Status => return Ok(serde_json::to_value(&model.entry)?),
        Operation::Retire {
            reason: Some(reason),
        } => {
            if reason.is_terminal() {
                return Err(LspErr::Protocol(
                    "forced retire requires a non-terminal stop reason".into(),
                ));
            }
            let changed = model.force_retire(reason);
            let published = if changed {
                registry::publish(&model.entry)
            } else {
                Ok(())
            };
            shared.changed.notify_all();
            published?;
            return Ok(json!({"ok": true, "exiting": true}));
        }
        Operation::Retire { reason: None } => {
            model.retiring = true;
            let exiting = model.request_phase == RequestPhase::Closing || model.should_retire();
            if exiting {
                model.request_phase = RequestPhase::Closing;
            }
            shared.changed.notify_all();
            return Ok(json!({"ok": true, "exiting": exiting}));
        }
        Operation::Lease {
            launch_id,
            pid,
            start_token,
        } => {
            if crate::proc::process_liveness(pid, Some(&start_token))
                != crate::proc::ProcessLiveness::Live
            {
                return Err(LspErr::Protocol("lease process is not live".into()));
            }
            model.lifecycle.register(
                &mut model.entry.leases,
                Lease {
                    launch_id,
                    pid,
                    start_token,
                    since_ms: crate::utils::time::unix_now_ms(),
                },
            );
        }
        Operation::Release { launch_id, pid } => {
            model
                .lifecycle
                .retain(&mut model.entry.leases, shared.elapsed(), |lease| {
                    lease.launch_id != launch_id || lease.pid != pid
                })
        }
        Operation::Attach { .. } | Operation::Stop { .. } | Operation::Query { .. } => {
            unreachable!("handled before acquiring model")
        }
    }
    registry::publish(&model.entry)?;
    Ok(json!({"ok": true}))
}

fn query(shared: &Shared, method: &str, params: Value, wait_ms: u64) -> Result<Value> {
    query_with_answer_timeout(shared, method, params, wait_ms, QUERY_ANSWER_TIMEOUT)
}

fn query_with_answer_timeout(
    shared: &Shared,
    method: &str,
    params: Value,
    wait_ms: u64,
    answer_timeout: Duration,
) -> Result<Value> {
    let _: QueryRequest = serde_json::from_value(json!({"method": method, "params": params}))?;
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(110_000));
    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(reason) = model.forced_retire {
        return Ok(json!({"error": {"code": -32003, "message": reason}}));
    }
    if model.request_phase == RequestPhase::Closing
        && !matches!(model.entry.state, State::Stopped { .. })
    {
        return Err(LspErr::Protocol("broker is shutting down".into()));
    }
    let refusal_epoch = model.refusal_epoch;
    let stop_epoch = model.stop_epoch;
    shared
        .in_flight
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let _in_flight = QueryFlight(&shared.in_flight);
    if matches!(model.entry.state, State::Dormant { .. }) {
        model.start_requested = true;
        shared.changed.notify_all();
    }
    loop {
        match &model.entry.state {
            State::Stopped { reason, .. } => {
                return Ok(json!({"error": {"code": -32003, "message": reason}}));
            }
            State::Dormant {
                reason: Some(reason),
                ..
            } if model.stop_epoch > stop_epoch => {
                return Ok(json!({"error": {"code": -32003, "message": reason}}));
            }
            State::Ready => break,
            _ => {}
        }
        if model.refusal_epoch > refusal_epoch {
            return Ok(json!({"refused": model.refusal}));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let elapsed_ms =
                crate::utils::time::unix_now_ms().saturating_sub(model.not_ready_since_ms);
            return Ok(json!({"indexing": {"elapsed_ms": elapsed_ms}}));
        }
        model = shared
            .changed
            .wait_timeout(model, remaining)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    let transport = model
        .transport
        .clone()
        .ok_or_else(|| LspErr::Protocol("ready server has no transport".into()))?;
    drop(model);
    let (id, receiver) = match transport.request(method, params) {
        Ok(request) => request,
        Err(error) => {
            tracing::debug!(%error, "language-server transport closed");
            transport_failed(shared, &transport);
            return Ok(json!({"error": {"code": -32003, "message": StopReason::Crashed}}));
        }
    };
    let response = receiver.recv_timeout(answer_timeout);
    if matches!(response, Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
        transport.cancel_request(id);
    } else {
        transport.cancel(id);
    }
    if matches!(&response, Ok(Err(error)) if !matches!(error, LspErr::Server { .. })) {
        transport_failed(shared, &transport);
    }
    let model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
    if let State::Stopped { reason, .. }
    | State::Dormant {
        reason: Some(reason),
        ..
    } = &model.entry.state
    {
        return Ok(json!({"error": {"code": -32003, "message": reason}}));
    }
    match response {
        Ok(result) => Ok(json!({"result": result?})),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Ok(json!({"unanswered": {"after_ms": answer_timeout.as_millis() as u64}}))
        }
        Err(error) => Err(LspErr::Protocol(format!("query did not answer: {error}"))),
    }
}

struct QueryFlight<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for QueryFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn transport_failed(shared: &Shared, transport: &Arc<super::Transport>) {
    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
    if model
        .transport
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, transport))
    {
        model.stop(StopReason::Crashed);
        shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::broker::{Lifecycle, Model, Readiness};
    use crate::lsp::registry::Entry;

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
        let mut entry: Entry = serde_json::from_value(json!({"root": "/checkout", "server": "rust", "nonce": "n", "broker_pid": 1, "broker_start_token": "t", "server_pid": null, "server_start_token": null, "state": "indexing", "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 0, "settings_hash": "s", "request_count": 0, "last_request_at_ms": null, "peak_rss_kb": 0, "leases": []})).unwrap();
        entry.state = state;
        Shared {
            policy: Default::default(),
            settings: Arc::new(Mutex::new(super::super::Settings {
                kind: crate::config::LspServerKind::Generic,
                options: Value::Null,
                editor_check_on_save: None,
            })),
            router: std::sync::mpsc::channel().0,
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
            started: Instant::now(),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            editor_forwarding: std::sync::atomic::AtomicUsize::new(0),
            requests: Requests::default(),
            #[cfg(feature = "testkit")]
            ticks: Mutex::new(None),
        }
    }

    #[test]
    fn unanswered_query_keeps_the_ready_transport() {
        let shared = shared(State::Ready);
        let (_server, reader) = UnixStream::pair().unwrap();
        let transport = super::super::Transport::start(
            reader,
            Vec::<u8>::new(),
            shared.settings.clone(),
            Value::Null,
            std::sync::mpsc::channel().0,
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
            Value::Null,
            std::sync::mpsc::channel().0,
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

        // Verify Transport::cancel remains local-only and emits no $/cancelRequest.
        let (local_id, _rx) = transport
            .request("workspace/symbol", json!({"query": "local"}))
            .unwrap();
        transport.cancel(local_id);
        transport.notify("after/local-cancel", Value::Null).unwrap();
        transport.flush(Duration::from_secs(1)).unwrap();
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
            Value::Null,
            std::sync::mpsc::channel().0,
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
            (
                sent,
                querying.join().unwrap().map_err(|error| error.to_string()),
            )
        });
        assert_eq!(
            (sent, response),
            (
                true,
                Ok(json!({"error":{"code":-32003,"message":"memory pressure"}}))
            )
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
        assert_eq!(
            query(&shared, "workspace/symbol", json!({"query": "symbol"}), 0)
                .map_err(|error| error.to_string()),
            Ok(json!({"error": {"code": -32003, "message": "checkout removed"}}))
        );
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
                    Ok(json!({"ok": true, "exiting": true}))
                );
            }
        }
    }

    #[test]
    fn query_at_consumer_never_returns_empty_results_while_indexing() {
        let shared = shared(State::Indexing);
        let response = query(&shared, "workspace/symbol", json!({"query": "symbol"}), 1).unwrap();
        assert!(response.get("indexing").is_some());
        assert!(response.get("result").is_none());
        shared.stop(StopReason::CheckoutRemoved);
        assert_eq!(
            query(
                &shared,
                "workspace/symbol",
                json!({"query": "symbol"}),
                30_000
            )
            .unwrap()["error"]["code"],
            -32003
        );
        // An accepted socket can outlive the router during terminal shutdown.
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| handle(server, &shared).unwrap());
            writeln!(client, "{}", json!({"op":"attach","pid":std::process::id(),"start_token":"unused after shutdown"})).unwrap();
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
                available_bytes: 0,
                swap_free_bytes: 0,
                reserve_bytes: 0,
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
            .unwrap()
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
        assert_eq!(response["error"]["code"], -32003, "{response}");
        assert_eq!(response["error"]["message"], "crashed");
        assert!(asked.elapsed() < Duration::from_secs(2));

        // A connection that has sent nothing is owed nothing: the drain ends its read.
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
        assert_eq!(
            query(&shared, "workspace/symbol", json!({"query": "symbol"}), 0)
                .map_err(|error| error.to_string()),
            Ok(json!({"error": {"code": -32003, "message": "untrusted"}}))
        );
        let terminal: Operation =
            serde_json::from_str(r#"{"op":"retire","reason":"checkout removed"}"#).unwrap();
        assert!(
            respond(terminal, &shared).is_err(),
            "forced retire must reject terminal reasons"
        );
    }
}
