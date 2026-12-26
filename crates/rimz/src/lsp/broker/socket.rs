use super::{RequestPhase, Shared, registry, router::RouterEvent};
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
                        .map_err(|_| super::unavailable("broker is shutting down"))?;
                    let (id, ready) = response
                        .recv()
                        .map_err(|_| super::unavailable("broker is shutting down"))??;
                    attached = Some((id, Some(ready)));
                    Ok(json!({"ok":true,"client_id":id.0}))
                } else {
                    respond(operation, shared)
                }
            })
    };
    let mut response = response.unwrap_or_else(|error| match error {
        LspErr::Server { code, message } => json!({"error": {"code": code, "message": message}}),
        error => json!({"error": {"code": -32603, "message": error.to_string(), "broker": true}}),
    });
    response["nonce"] = json!(shared.model().entry.nonce);
    let result = (|| {
        let mut reply = serde_json::to_vec(&response)?;
        reply.push(b'\n');
        let written = (&*stream).write_all(&reply);
        drop(owed);
        written?;
        if let Some((id, ready)) = &mut attached {
            let id = *id;
            stream.set_read_timeout(None)?;
            stream.set_write_timeout(None)?;
            if let Some(ready) = ready.take() {
                let _ = ready.send(());
            }
            while let Ok(frame) = crate::lsp::protocol::read_frame(&mut reader) {
                if shared
                    .router
                    .send(RouterEvent::ClientFrame(id, frame))
                    .is_err()
                {
                    break;
                }
            }
        }
        Ok(())
    })();
    if let Some((id, ready)) = attached {
        drop(ready);
        let _ = shared.router.send(RouterEvent::Detach(id));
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
        validate_query(&method, &params)?;
        {
            let mut model = shared.model();
            if model.request_phase == RequestPhase::Serving {
                model.entry.last_request_at_ms = Some(crate::utils::time::unix_now_ms());
                registry::publish(&model.entry)?;
            }
        }
        return query(shared, &method, params, wait_ms);
    }
    if let Operation::Stop { reason } = operation {
        let mut model = shared.model();
        let cancelled_start = model.stop(reason);
        let published = if model.request_phase == RequestPhase::Serving {
            registry::publish(&model.entry)
        } else {
            Ok(())
        };
        if cancelled_start {
            let _ = shared.router.send(RouterEvent::Ended(reason));
        }
        shared.changed.notify_all();
        published?;
        return Ok(json!({"ok": true}));
    }
    let mut model = shared.model();
    if model.request_phase == RequestPhase::Closing
        && matches!(
            operation,
            Operation::Lease { .. } | Operation::Release { .. }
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
            let already_closing =
                model.request_phase == RequestPhase::Closing || model.exit().is_some();
            let changed = model.force_retire(reason);
            let published = if changed {
                registry::publish(&model.entry)
            } else {
                Ok(())
            };
            shared.changed.notify_all();
            published?;
            return Ok(if already_closing || !changed {
                json!({"ok": true, "exiting": true, "already_closing": true})
            } else {
                json!({"ok": true, "exiting": true})
            });
        }
        Operation::Retire { reason: None } => {
            let already_closing =
                model.request_phase == RequestPhase::Closing || model.exit().is_some();
            model.retiring = true;
            let exiting = already_closing || model.should_retire();
            if exiting {
                model.request_phase = RequestPhase::Closing;
            }
            shared.changed.notify_all();
            return Ok(if already_closing {
                json!({"ok": true, "exiting": true, "already_closing": true})
            } else {
                json!({"ok": true, "exiting": exiting})
            });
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

fn validate_query(method: &str, params: &Value) -> Result<()> {
    let _: QueryRequest = serde_json::from_value(json!({"method": method, "params": params}))?;
    Ok(())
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
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(110_000));
    let mut model = shared.model();
    if let Some(reason) = model.forced_retire {
        return Err(super::unavailable(reason));
    }
    if model.request_phase == RequestPhase::Closing
        && !matches!(model.entry.state, State::Stopped { .. })
    {
        return Err(LspErr::Protocol("broker is shutting down".into()));
    }
    let refusal_epoch = model.refusal_epoch;
    let stop_epoch = model.stop_epoch;
    let wake_cancel_epoch = model.wake_cancel_epoch;
    let _in_flight = super::InFlight::enter(&shared.in_flight);
    if matches!(model.entry.state, State::Dormant { .. }) {
        model.start_requested = true;
        shared.changed.notify_all();
    }
    loop {
        match &model.entry.state {
            State::Stopped { reason, .. } => {
                return Err(super::unavailable(reason));
            }
            State::Dormant {
                reason: Some(reason),
                ..
            } if model.stop_epoch > stop_epoch => {
                return Err(super::unavailable(reason));
            }
            State::Ready => break,
            _ => {}
        }
        if model.wake_cancel_epoch > wake_cancel_epoch
            && let Some(reason) = model.wake_cancel_reason
        {
            return Err(super::unavailable(reason));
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
    let ready_stop_epoch = model.stop_epoch;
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
            let reason = shared
                .model()
                .stop_reason_since(ready_stop_epoch)
                .unwrap_or(StopReason::Crashed);
            return Err(super::unavailable(reason));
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
    let model = shared.model();
    if let Some(reason) = model.stop_reason_since(ready_stop_epoch) {
        return Err(super::unavailable(reason));
    }
    match response {
        Ok(result) => Ok(json!({"result": result?})),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Ok(json!({"unanswered": {"after_ms": answer_timeout.as_millis() as u64}}))
        }
        Err(error) => Err(LspErr::Protocol(format!("query did not answer: {error}"))),
    }
}

fn transport_failed(shared: &Shared, transport: &Arc<super::Transport>) {
    let mut model = shared.model();
    if model
        .transport
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, transport))
    {
        shared.stop_locked(&mut model, StopReason::Crashed);
    }
}

#[cfg(test)]
mod tests;
