//! Multiplexed JSON-RPC requests over the server's single stdio connection.

use super::super::{LspErr, Result, protocol};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::{Duration, Instant};

// Sized above the router's 1024-frame client cap to absorb an 8-editor restart replay
// (up to 8 * 256 queued requests plus open-buffer `didOpen` notifications), saved-file
// watch batches, concurrent agent queries, and server-request replies without stalling.
const WRITER_QUEUE_CAPACITY: usize = 4096;

type Reply = Box<dyn FnOnce(Result<Value>) + Send>;

enum WriteItem {
    Frame(Value),
    Flush(mpsc::Sender<Result<()>>),
}

enum CloseMode {
    Drop,
    Closed,
    WriteError,
}

struct TransportInner {
    outbound: Mutex<Option<mpsc::SyncSender<WriteItem>>>,
    pending: Mutex<BTreeMap<u64, Reply>>,
    next: AtomicU64,
    closed: AtomicBool,
    write_error: Mutex<Option<String>>,
    on_close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

pub(super) struct Transport {
    inner: Arc<TransportInner>,
}

impl Drop for Transport {
    fn drop(&mut self) {
        // Drop outbound and drain pending without invoking `on_close`, because
        // `serve_inner` clears `model.transport` while holding the model lock.
        self.inner.close("server transport closed", CloseMode::Drop);
    }
}

impl Transport {
    pub(super) fn has_outstanding(&self) -> bool {
        !self
            .inner
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub(super) fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub(super) fn write_error(&self) -> Option<String> {
        self.inner
            .write_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(super) fn start(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        settings: Arc<Mutex<super::Settings>>,
        on_message: impl Fn(Value) + Send + 'static,
        on_close: impl FnOnce() + Send + 'static,
    ) -> Arc<Self> {
        let inner = TransportInner::new(writer, Some(Box::new(on_close)));
        let reader_inner = inner.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let result = reader_inner.read(&mut reader, &settings, &on_message);
            let message = result
                .err()
                .map_or_else(|| "server closed".into(), |e| e.to_string());
            reader_inner.close(&message, CloseMode::Closed);
        });
        Arc::new(Self { inner })
    }

    pub(super) fn shutdown(&self, cap: Duration) {
        let deadline = Instant::now() + cap;
        if let Ok((id, response)) = self.request("shutdown", Value::Null) {
            let _ = response.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            self.cancel(id);
            if self.notify("exit", Value::Null).is_ok() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !remaining.is_zero() {
                    let _ = self.flush(remaining);
                }
            }
        }
    }

    pub(super) fn enqueue_flush(&self, done: mpsc::Sender<Result<()>>) -> Result<()> {
        self.inner.enqueue(WriteItem::Flush(done))
    }

    fn flush(&self, timeout: Duration) -> Result<()> {
        let (done, receiver) = mpsc::channel();
        self.enqueue_flush(done)?;
        match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(LspErr::Protocol("server stdin flush timed out".into()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(LspErr::Protocol("server transport closed".into()))
            }
        }
    }

    pub(super) fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.inner
            .send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    pub(super) fn request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(u64, mpsc::Receiver<Result<Value>>)> {
        let (sender, receiver) = mpsc::channel();
        let id = self.request_with(
            method,
            params,
            Box::new(move |frame| {
                let result = frame.and_then(|message| {
                    if let Some(error) = message.get("error") {
                        Err(LspErr::Server {
                            code: error["code"].as_i64().unwrap_or(-32603),
                            message: error["message"]
                                .as_str()
                                .unwrap_or("invalid server error")
                                .to_owned(),
                        })
                    } else {
                        Ok(message["result"].clone())
                    }
                });
                let _ = sender.send(result);
            }),
        )?;
        Ok((id, receiver))
    }

    pub(super) fn request_with(&self, method: &str, params: Value, callback: Reply) -> Result<u64> {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            if self.inner.closed.load(Ordering::Acquire) {
                return Err(LspErr::Protocol("server transport closed".into()));
            }
            pending.insert(id, callback);
        }
        if let Err(error) = self
            .inner
            .send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        {
            self.cancel(id);
            return Err(error);
        }
        Ok(id)
    }

    pub(super) fn cancel(&self, id: u64) {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }

    /// Sends a best-effort upstream `$/cancelRequest` notification, then drops the local callback.
    pub(super) fn cancel_request(&self, id: u64) {
        let _ = self.notify("$/cancelRequest", json!({"id": id}));
        self.cancel(id);
    }

    #[cfg(test)]
    fn for_writer(writer: impl Write + Send + 'static) -> Self {
        Self {
            inner: TransportInner::new(writer, None),
        }
    }

    #[cfg(test)]
    fn read(
        &self,
        reader: &mut impl std::io::BufRead,
        settings: &Mutex<super::Settings>,
        on_message: &impl Fn(Value),
    ) -> Result<()> {
        self.inner.read(reader, settings, on_message)
    }
}

impl TransportInner {
    fn new(
        writer: impl Write + Send + 'static,
        on_close: Option<Box<dyn FnOnce() + Send>>,
    ) -> Arc<Self> {
        let (outbound, items) = mpsc::sync_channel(WRITER_QUEUE_CAPACITY);
        let inner = Arc::new(Self {
            outbound: Mutex::new(Some(outbound)),
            pending: Mutex::new(BTreeMap::new()),
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            write_error: Mutex::new(None),
            on_close: Mutex::new(on_close),
        });
        let writer_inner = Arc::downgrade(&inner);
        let writer: Box<dyn Write + Send> = Box::new(writer);
        std::thread::spawn(move || write_loop(writer, items, writer_inner));
        inner
    }

    fn close(&self, reason: &str, mode: CloseMode) {
        if matches!(mode, CloseMode::WriteError) {
            let mut slot = self.write_error.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(reason.to_owned());
            }
        }
        let on_close = self
            .on_close
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        {
            let mut outbound = self.outbound.lock().unwrap_or_else(|e| e.into_inner());
            self.closed.store(true, Ordering::Release);
            outbound.take();
        }
        let pending = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        for reply in pending.into_values() {
            reply(Err(LspErr::Protocol(reason.to_owned())));
        }
        if !matches!(mode, CloseMode::Drop)
            && let Some(on_close) = on_close
        {
            on_close();
        }
    }

    fn enqueue(&self, item: WriteItem) -> Result<()> {
        let (reason, mode) = {
            let outbound = self.outbound.lock().unwrap_or_else(|e| e.into_inner());
            if self.closed.load(Ordering::Acquire) {
                return Err(LspErr::Protocol("server transport closed".into()));
            }
            let Some(tx) = outbound.as_ref() else {
                return Err(LspErr::Protocol("server transport closed".into()));
            };
            match tx.try_send(item) {
                Ok(()) => return Ok(()),
                Err(mpsc::TrySendError::Full(_)) => {
                    ("server stdin queue full", CloseMode::WriteError)
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    ("server transport closed", CloseMode::Closed)
                }
            }
        };
        self.close(reason, mode);
        Err(LspErr::Protocol(reason.into()))
    }

    fn send(&self, message: Value) -> Result<()> {
        self.enqueue(WriteItem::Frame(message))
    }

    fn read(
        &self,
        reader: &mut impl std::io::BufRead,
        settings: &Mutex<super::Settings>,
        on_message: &impl Fn(Value),
    ) -> Result<()> {
        loop {
            let message = protocol::read_frame(reader)?;
            if let Some(method) = message.get("method").and_then(Value::as_str) {
                if let Some(id) = message.get("id") {
                    let response = {
                        let settings = settings.lock().unwrap_or_else(|e| e.into_inner());
                        server_response(&settings, method, &message["params"])
                    };
                    let mut reply = json!({"jsonrpc": "2.0", "id": id});
                    match response {
                        Ok(result) => reply["result"] = result,
                        Err(()) => {
                            reply["error"] =
                                json!({"code": -32601, "message": "method not supported"})
                        }
                    }
                    self.send(reply)?;
                    if matches!(
                        method,
                        "window/workDoneProgress/create"
                            | "workspace/semanticTokens/refresh"
                            | "workspace/codeLens/refresh"
                            | "workspace/inlayHint/refresh"
                            | "workspace/diagnostic/refresh"
                    ) {
                        on_message(message);
                    }
                } else {
                    on_message(message);
                }
                continue;
            }
            if let Some(id) = message.get("id").and_then(Value::as_u64) {
                let reply = self
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                if let Some(reply) = reply {
                    reply(Ok(message));
                }
            }
        }
    }
}

fn write_loop(
    mut writer: Box<dyn Write + Send>,
    items: mpsc::Receiver<WriteItem>,
    inner: Weak<TransportInner>,
) {
    for item in items {
        if inner
            .upgrade()
            .is_none_or(|inner| inner.closed.load(Ordering::Acquire))
        {
            break;
        }
        match item {
            WriteItem::Frame(frame) => {
                if let Err(error) = protocol::write_frame(&mut writer, &frame) {
                    if let Some(inner) = inner.upgrade() {
                        inner.close(&error.to_string(), CloseMode::WriteError);
                    }
                    break;
                }
            }
            WriteItem::Flush(done) => match writer.flush() {
                Ok(()) => {
                    let _ = done.send(Ok(()));
                }
                Err(error) => {
                    let message = error.to_string();
                    let _ = done.send(Err(error.into()));
                    if let Some(inner) = inner.upgrade() {
                        inner.close(&message, CloseMode::WriteError);
                    }
                    break;
                }
            },
        }
    }
}

fn server_response(
    settings: &super::Settings,
    method: &str,
    params: &Value,
) -> std::result::Result<Value, ()> {
    Ok(match method {
        "workspace/configuration" => {
            let items = params["items"].as_array().ok_or(())?;
            let options = settings.options();
            Value::Array(
                items
                    .iter()
                    .map(|item| {
                        let Some(section) = item["section"].as_str() else {
                            return options.clone();
                        };
                        let rust_analyzer =
                            settings.kind == crate::config::LspServerKind::RustAnalyzer;
                        // rust-analyzer's initialization options are already scoped to its own
                        // section.
                        let section = match section.strip_prefix("rust-analyzer.") {
                            Some(stripped) if rust_analyzer => stripped,
                            _ => section,
                        };
                        if rust_analyzer && section == "rust-analyzer" {
                            return options.clone();
                        }
                        section
                            .split('.')
                            .fold(&options, |value, key| &value[key])
                            .clone()
                    })
                    .collect(),
            )
        }
        "workspace/workspaceFolders" => settings.folders.clone(),
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create"
        | "workspace/semanticTokens/refresh"
        | "workspace/codeLens/refresh"
        | "workspace/inlayHint/refresh"
        | "workspace/diagnostic/refresh" => Value::Null,
        _ => return Err(()),
    })
}

#[cfg(test)]
mod tests;
