//! One checkout's language server, shared through a nonce-checked local socket.

mod adaptation;
mod clients;
mod lifecycle;
pub mod probe;
mod router;
mod socket;
mod transport;
mod watch;
pub(super) mod watchdog;

use super::server::{self, Server};
use super::{LspErr, Result, admission::ServeRequest, history, memory, registry};
use crate::config::LspServerKind;
use lifecycle::{Lifecycle, Readiness};
use registry::{Entry, State, StopReason};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};
use transport::Transport;

fn client_capabilities(kind: LspServerKind) -> Value {
    let text_document = json!({
        "synchronization": {"didSave": true, "willSave": true, "willSaveWaitUntil": true},
        "publishDiagnostics": {"relatedInformation": true, "versionSupport": true, "tagSupport": {"valueSet": [1, 2]}, "codeDescriptionSupport": true, "dataSupport": true},
        "completion": {"completionItem": {"snippetSupport": true, "documentationFormat": ["markdown", "plaintext"], "resolveSupport": {"properties": ["documentation", "detail", "additionalTextEdits"]}}},
        "hover": {"contentFormat": ["markdown", "plaintext"]},
        "signatureHelp": {"signatureInformation": {"documentationFormat": ["markdown", "plaintext"], "parameterInformation": {"labelOffsetSupport": true}}},
        "references": {}, "documentHighlight": {},
        "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
        "codeAction": {"codeActionLiteralSupport": {"codeActionKind": {"valueSet": ["", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite", "source", "source.organizeImports"]}}, "resolveSupport": {"properties": ["edit"]}, "dataSupport": true},
        "codeLens": {}, "formatting": {}, "rangeFormatting": {}, "onTypeFormatting": {},
        "rename": {"prepareSupport": true}, "foldingRange": {}, "selectionRange": {},
        "semanticTokens": {
            "requests": {"range": true, "full": {"delta": true}}, "formats": ["relative"],
            "tokenTypes": ["namespace", "type", "class", "enum", "interface", "struct", "typeParameter", "parameter", "variable", "property", "enumMember", "event", "function", "method", "macro", "keyword", "modifier", "comment", "string", "number", "regexp", "operator", "decorator"],
            "tokenModifiers": ["declaration", "definition", "readonly", "static", "deprecated", "abstract", "async", "modification", "documentation", "defaultLibrary"]
        },
        "inlayHint": {"resolveSupport": {"properties": ["tooltip", "textEdits", "label.tooltip", "label.location", "label.command"]}},
        "callHierarchy": {}, "typeHierarchy": {}, "definition": {"linkSupport": true}, "typeDefinition": {"linkSupport": true}, "implementation": {"linkSupport": true}, "declaration": {"linkSupport": true}
    });
    let mut capabilities = json!({
        "textDocument": text_document,
        "workspace": {
            "configuration": true, "workspaceFolders": true,
            "didChangeWatchedFiles": {"dynamicRegistration": true},
            "semanticTokens": {"refreshSupport": true}, "codeLens": {"refreshSupport": true}, "inlayHint": {"refreshSupport": true},
            "workspaceEdit": {"documentChanges": true, "resourceOperations": ["create", "rename", "delete"]}, "symbol": {}
        },
        "window": {"workDoneProgress": true, "showMessage": {}},
        "experimental": {
            "serverStatusNotification": true, "hoverActions": true, "codeActionGroup": true, "snippetTextEdit": true,
            "commands": {"commands": ["rust-analyzer.runSingle", "rust-analyzer.debugSingle", "rust-analyzer.showReferences", "rust-analyzer.gotoLocation", "rust-analyzer.triggerParameterHints", "rust-analyzer.rename"]}
        }
    });
    if kind != LspServerKind::RustAnalyzer {
        // The capability object above is always an object.
        capabilities
            .as_object_mut()
            .expect("capability object")
            .remove("experimental");
    }
    capabilities
}

struct Settings {
    kind: LspServerKind,
    options: Value,
    editor_check_on_save: Option<bool>,
}

impl Settings {
    fn options(&self) -> Value {
        let mut options = self.options.clone();
        if self.editor_check_on_save == Some(true) {
            options["checkOnSave"] = json!(true);
        }
        options
    }
}

#[derive(Default)]
struct HousekeepingPolicy {
    idle_timeout_ms: u64,
    recycle_factor: u64,
    recycle_min_kb: u64,
}

struct Shared {
    policy: HousekeepingPolicy,
    settings: Arc<Mutex<Settings>>,
    router: mpsc::Sender<router::RouterEvent>,
    model: Mutex<Model>,
    changed: Condvar,
    started: Instant,
    in_flight: std::sync::atomic::AtomicUsize,
    editor_forwarding: std::sync::atomic::AtomicUsize,
    requests: socket::Requests,
    #[cfg(feature = "testkit")]
    ticks: Mutex<Option<std::os::unix::net::UnixStream>>,
}

struct Model {
    entry: Entry,
    lifecycle: Lifecycle,
    readiness: Readiness,
    not_ready_since_ms: u64,
    transport: Option<Arc<Transport>>,
    request_phase: RequestPhase,
    start_requested: bool,
    retiring: bool,
    forced_retire: Option<StopReason>,
    refusal_epoch: u64,
    stop_epoch: u64,
    refusal: Option<super::admission::Shortfall>,
    lifetime_peak_kb: u64,
    ready_footprint_kb: Option<u64>,
    dormant_ms: Option<u64>,
    watch_due: Option<Instant>,
}

#[derive(PartialEq, Eq)]
enum RequestPhase {
    Serving,
    Closing,
}

enum Exit {
    Stopped(StopReason),
    Retired(Option<StopReason>),
}

impl Shared {
    #[cfg(feature = "testkit")]
    fn tick(&self, event: u8) {
        use std::io::Write;
        if let Some(ticks) = self
            .ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            let _ = ticks.write_all(&[event]);
        }
    }

    fn elapsed(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn stop(&self, reason: StopReason) {
        let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        model.stop(reason);
        self.changed.notify_all();
    }
}

impl Model {
    fn update_readiness(&mut self, elapsed: u64, now_ms: u64) -> bool {
        let state = self.readiness.state(elapsed);
        if state == self.entry.state {
            return false;
        }
        if self.entry.state == State::Ready {
            self.not_ready_since_ms = now_ms;
        }
        if state == State::Ready {
            self.entry.ready_at_ms.get_or_insert(now_ms);
        }
        self.entry.state = state;
        true
    }

    fn should_retire(&self) -> bool {
        self.retiring
            && matches!(self.entry.state, State::Dormant { .. })
            && !self.start_requested
            && self.entry.attached.is_empty()
    }

    /// Force the broker to stop its server, drop attached editors with `reason`, and exit
    /// without deleting its row or leases. Returns whether the entry state changed.
    fn force_retire(&mut self, reason: StopReason) -> bool {
        self.retiring = true;
        self.start_requested = false;
        if matches!(self.entry.state, State::Stopped { .. }) || self.forced_retire.is_some() {
            return false;
        }
        let now = crate::utils::time::unix_now_ms();
        self.forced_retire = Some(reason);
        self.request_phase = RequestPhase::Closing;
        self.stop_epoch += 1;
        self.entry.state = State::Dormant {
            since_ms: now,
            reason: Some(reason),
        };
        self.entry.server_pid = None;
        self.entry.server_start_token = None;
        true
    }

    fn stop(&mut self, reason: StopReason) {
        // A hand stop acknowledges an alarm once serve has recorded the
        // lifetime's end (it clears the transport under the lock it reads the
        // reason with): only the reason changes, and nothing waiting on a stop
        // is woken. During teardown it is a no-op, as for any dormant entry.
        if self.entry.state.is_alarm()
            && reason == StopReason::StoppedByHand
            && self.transport.is_none()
            && let State::Dormant {
                reason: dormant, ..
            } = &mut self.entry.state
        {
            *dormant = Some(reason);
            return;
        }
        if matches!(self.entry.state, State::Stopped { .. })
            || (!reason.is_terminal() && matches!(self.entry.state, State::Dormant { .. }))
        {
            return;
        }
        let now = crate::utils::time::unix_now_ms();
        self.stop_epoch += 1;
        self.entry.state = if reason.is_terminal() {
            State::Stopped { reason, at_ms: now }
        } else {
            State::Dormant {
                since_ms: now,
                reason: Some(reason),
            }
        };
        self.entry.server_pid = None;
        self.entry.server_start_token = None;
    }
}

/// Run the detached broker. Initial publication deliberately does not take admission.lock.
pub fn serve(mut request: ServeRequest) -> Result<()> {
    let mut shared: Option<Arc<Shared>> = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serve_inner(&mut request, &mut shared)
    }));
    let leases = shared.as_ref().map_or(0, |shared| {
        shared
            .model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry
            .leases
            .len()
    });
    let mut details = json!({"broker_pid": std::process::id(), "leases": leases});
    match &result {
        Ok(Ok(Exit::Stopped(reason))) => details["reason"] = json!(reason),
        Ok(Ok(Exit::Retired(Some(reason)))) => details["reason"] = json!(reason),
        Ok(Ok(Exit::Retired(None))) => details["reason"] = json!("retired"),
        Ok(Err(error)) => details["error"] = json!(error.to_string()),
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("broker panicked");
            details["error"] = json!(message);
        }
    }
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: request.root,
        server: request.server,
        event: "broker_exited".into(),
        details,
    });
    match result {
        Ok(result) => result.map(|_| ()),
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn serve_inner(request: &mut ServeRequest, exit_shared: &mut Option<Arc<Shared>>) -> Result<Exit> {
    let root = std::fs::canonicalize(&request.root)?;
    request.root = root.clone();
    if request.config.command.is_empty() {
        return Err(LspErr::Configuration("empty server command".into()));
    }
    let policy = HousekeepingPolicy {
        idle_timeout_ms: super::admission::idle_timeout(&request.policy)?.as_millis() as u64,
        recycle_factor: request.policy.recycle_factor,
        recycle_min_kb: super::admission::recycle_min_bytes(&request.policy)? / 1024,
    };
    nix::unistd::setsid().map_err(std::io::Error::from)?;
    let pid = std::process::id();
    let kind = request.config.resolved_kind();
    let mut entry = Entry {
        kind: Some(kind),
        editor_check_on_save: request.config.editor_check_on_save.then_some(false),
        root: root.clone(),
        project: Some(request.project.clone()),
        server: request.server.clone(),
        nonce: uuid::Uuid::now_v7().to_string(),
        broker_pid: pid,
        broker_start_token: crate::proc::process_start_token(pid)
            .ok_or_else(|| LspErr::Protocol("broker has no process start token".into()))?,
        server_pid: None,
        server_start_token: None,
        state: if request.eager {
            State::Starting
        } else {
            State::Dormant {
                since_ms: crate::utils::time::unix_now_ms(),
                reason: None,
            }
        },
        started_at_ms: crate::utils::time::unix_now_ms(),
        ready_at_ms: None,
        estimate_bytes: estimate(request)?,
        settings_hash: request.settings_hash.clone(),
        request_count: 0,
        last_request_at_ms: None,
        peak_rss_kb: 0,
        restarts: 0,
        last_crash: None,
        leases: Vec::new(),
        attached: Vec::new(),
    };
    let directory = registry::directory(&root, &request.server)?;
    crate::disk::paths::ensure_private_runtime_dir(&directory)?;
    let path = directory.join("sock");
    let previous = match std::fs::read(directory.join("entry.json")) {
        Ok(bytes) => Some(serde_json::from_slice::<Entry>(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(previous) = previous {
        if previous.root != root || previous.server != request.server {
            return Err(LspErr::Protocol("registry key does not match entry".into()));
        }
        if should_replace_previous_socket(&previous) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            crate::diag::lsp::append(&crate::diag::lsp::Record {
                at: jiff::Timestamp::now(),
                root: root.clone(),
                server: request.server.clone(),
                event: "revived".into(),
                details: json!({
                    "broker_pid": previous.broker_pid,
                    "state": previous.state,
                    "last_crash": previous.last_crash,
                    "leases": previous.leases.len(),
                    "has_live_lease_holder": previous.has_live_lease_holder(),
                }),
            });
            entry.leases = previous.leases;
        }
    }
    let listener = UnixListener::bind(&path)?;
    let _socket = crate::sock::SocketGuard::new(path.clone());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let (router_tx, router_rx) = mpsc::channel();
    let shared = Arc::new(Shared {
        policy,
        settings: Arc::new(Mutex::new(Settings {
            kind,
            options: request.config.init_options.clone().unwrap_or(Value::Null),
            editor_check_on_save: request.config.editor_check_on_save.then_some(false),
        })),
        router: router_tx,
        model: Mutex::new(Model {
            not_ready_since_ms: entry.started_at_ms,
            entry,
            lifecycle: Lifecycle::default(),
            readiness: Readiness::default(),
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
        requests: socket::Requests::default(),
        #[cfg(feature = "testkit")]
        ticks: Mutex::new(
            crate::utils::env::var_os("RIMZ_TEST_LSP_BROKER_TICKS")
                .map(std::os::unix::net::UnixStream::connect)
                .transpose()?,
        ),
    });
    *exit_shared = Some(shared.clone());
    let routing = shared.clone();
    let router = std::thread::spawn(move || router::run(routing, router_rx));
    socket::listen(listener, shared.clone());
    registry::publish(&shared.model.lock().unwrap_or_else(|e| e.into_inner()).entry)?;

    let mut eager = request.eager;
    let mut lifetime_epoch = 0;
    let mut last_housekeeping = Instant::now();
    let reason = loop {
        if last_housekeeping.elapsed() >= Duration::from_secs(5) {
            housekeeping(&shared, request)?;
            last_housekeeping = Instant::now();
        }
        {
            let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
            if let State::Stopped { reason, .. } = model.entry.state {
                // A stop that landed between lifetimes has not been published yet.
                model.request_phase = RequestPhase::Closing;
                if let Err(error) = registry::publish(&model.entry) {
                    tracing::warn!(%error, "cannot publish the terminal stop");
                }
                shared.changed.notify_all();
                break Exit::Stopped(reason);
            }
            if let Some(reason) = model.forced_retire {
                model.request_phase = RequestPhase::Closing;
                shared.changed.notify_all();
                break Exit::Retired(Some(reason));
            }
            if model.should_retire() {
                model.request_phase = RequestPhase::Closing;
                shared.changed.notify_all();
                break Exit::Retired(None);
            }
            if !eager && !model.start_requested {
                let remaining = (last_housekeeping + Duration::from_secs(5))
                    .saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    continue;
                }
                drop(
                    shared
                        .changed
                        .wait_timeout(model, remaining)
                        .unwrap_or_else(|e| e.into_inner()),
                );
                #[cfg(feature = "testkit")]
                shared.tick(b'W');
                continue;
            }
        }
        let admitted = prepare_start(&shared, request, eager)?;
        eager = false;
        if !admitted {
            continue;
        }
        lifetime_epoch += 1;
        let _ = shared
            .router
            .send(router::RouterEvent::Starting(lifetime_epoch));
        let result = lifetime(&shared, request, lifetime_epoch);
        if let Err(error) = &result {
            tracing::warn!(%error, "language server stopped");
            shared.stop(StopReason::Crashed);
        }
        let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        model.transport = None;
        model.entry.server_pid = None;
        model.entry.server_start_token = None;
        let reason = match model.entry.state {
            State::Stopped { reason, .. }
            | State::Dormant {
                reason: Some(reason),
                ..
            } => reason,
            _ => StopReason::Crashed,
        };
        let _ = shared.router.send(router::RouterEvent::Ended(reason));
        if matches!(result, Ok(false)) {
            continue;
        }
        if reason == StopReason::Crashed && model.entry.last_crash.is_none() {
            model.entry.last_crash = Some(registry::CrashCause {
                at_ms: crate::utils::time::unix_now_ms(),
                exit_code: None,
                signal: None,
                stderr_tail: String::new(),
                error: result.as_ref().err().map(ToString::to_string),
            });
        }
        record_stop(&model.entry, model.lifetime_peak_kb, model.dormant_ms);
        registry::publish(&model.entry)?;
        shared.changed.notify_all();
    };
    // Graceful retirement has no attached editors; forced retirement carries its stop reason.
    let close_reason = match reason {
        Exit::Stopped(reason) | Exit::Retired(Some(reason)) => reason,
        Exit::Retired(None) => StopReason::Released,
    };
    let _ = shared.router.send(router::RouterEvent::Close(close_reason));
    let _ = router.join();
    if let Exit::Retired(Some(_)) = reason {
        let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        if !model.entry.attached.is_empty() {
            model.entry.attached.clear();
            if let Err(error) = registry::publish(&model.entry) {
                tracing::warn!(%error, "cannot publish cleared editors on forced retire");
            }
        }
    }
    // Before the registry lock: the main thread holds no lock while it waits on a socket.
    let abandoned = shared.requests.drain(Duration::from_secs(5));
    if abandoned > 0 {
        tracing::warn!(abandoned, "broker exits with requests unanswered");
    }
    match reason {
        Exit::Stopped(_) => {
            let _lock = registry::lock()?;
            drop(_socket);
            std::fs::remove_dir_all(directory)?;
        }
        Exit::Retired(_) => drop(_socket),
    }
    Ok(reason)
}

fn estimate(request: &ServeRequest) -> Result<u64> {
    Ok(history::estimate(
        &request.project,
        &request.server,
        &request.settings_hash,
        crate::utils::size::parse_byte_size(&request.config.memory_estimate)
            .map_err(LspErr::Configuration)?,
    ))
}

fn prepare_start(shared: &Shared, request: &ServeRequest, eager: bool) -> Result<bool> {
    let _lock = if eager { None } else { Some(registry::lock()?) };
    let estimate = estimate(request)?;
    if !eager && let Some(shortfall) = super::admission::admit_query(request, estimate)? {
        let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        model.start_requested = false;
        if model.forced_retire.is_some() || model.request_phase == RequestPhase::Closing {
            return Ok(false);
        }
        model.refusal_epoch += 1;
        model.refusal = Some(shortfall.clone());
        let _ = shared.router.send(router::RouterEvent::Refused(shortfall));
        shared.changed.notify_all();
        return Ok(false);
    }
    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(model.entry.state, State::Stopped { .. })
        || model.forced_retire.is_some()
        || model.request_phase == RequestPhase::Closing
    {
        model.start_requested = false;
        return Ok(false);
    }
    let now = crate::utils::time::unix_now_ms();
    model.dormant_ms = match model.entry.state {
        State::Dormant {
            since_ms,
            reason: Some(_),
        } => {
            model.entry.restarts += 1;
            Some(now.saturating_sub(since_ms))
        }
        _ => None,
    };
    model.start_requested = false;
    model.entry.state = State::Starting;
    model.entry.last_crash = None;
    model.entry.started_at_ms = now;
    model.not_ready_since_ms = now;
    model.entry.ready_at_ms = None;
    model.entry.estimate_bytes = estimate;
    model.lifetime_peak_kb = 0;
    model.ready_footprint_kb = None;
    model.readiness = Readiness::default();
    model.watch_due = None;
    registry::publish(&model.entry)?;
    shared.changed.notify_all();
    Ok(true)
}

/// `Ok(false)`: a stop landed before the spawn, so no lifetime ran.
fn lifetime(shared: &Arc<Shared>, request: &ServeRequest, epoch: u64) -> Result<bool> {
    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
    if model.entry.state != State::Starting {
        return Ok(false);
    }
    let mut server = server::spawn(&request.root, &request.config)?;
    model.entry.server_pid = Some(server.child.id());
    model.entry.server_start_token = crate::proc::process_start_token(server.child.id());
    model.lifetime_peak_kb = memory::tree(server.child.id()).peak_kb;
    let published = registry::publish(&model.entry);
    drop(model);
    let result = published.and_then(|()| initialize_and_run(shared, request, epoch, &mut server));
    if result.is_err() {
        shared.stop(StopReason::Crashed);
    }
    let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
    model.lifetime_peak_kb = model
        .lifetime_peak_kb
        .max(memory::tree(server.child.id()).peak_kb);
    model.entry.peak_rss_kb = model.entry.peak_rss_kb.max(model.lifetime_peak_kb);
    let crash_error = model
        .transport
        .as_ref()
        .and_then(|transport| transport.write_error())
        .or_else(|| result.as_ref().err().map(ToString::to_string));
    if matches!(
        model.entry.state,
        State::Dormant {
            reason: Some(StopReason::Crashed),
            ..
        }
    ) {
        model.entry.last_crash = Some(server.crash(crash_error));
    }
    result.map(|()| true)
}

fn initialize_params(
    root: &std::path::Path,
    config: &crate::config::LspServerConfig,
) -> Result<Value> {
    let uri = url::Url::from_directory_path(root)
        .map_err(|()| LspErr::Protocol("invalid checkout URI".into()))?;
    Ok(json!({
        "processId": std::process::id(), "rootUri": uri.as_str(),
        "workspaceFolders": [{"uri": uri.as_str(), "name": root.file_name().unwrap_or_default().to_string_lossy()}],
        "initializationOptions": config.init_options.clone().unwrap_or(Value::Null),
        "capabilities": client_capabilities(config.resolved_kind())
    }))
}

fn initialize_and_run(
    shared: &Arc<Shared>,
    request: &ServeRequest,
    epoch: u64,
    server: &mut Server,
) -> Result<()> {
    memory::raise_oom_score(server.child.id())?;
    let mut params = initialize_params(&request.root, &request.config)?;
    let (messages_tx, messages) = mpsc::channel();
    let sender = shared.router.clone();
    std::thread::spawn(move || {
        for frame in messages {
            if sender
                .send(router::RouterEvent::Message(epoch, frame))
                .is_err()
            {
                break;
            }
        }
    });
    // Piped handles were requested on this child and have not yet been taken.
    let wake = Arc::downgrade(shared);
    let transport = Transport::start_with_on_close(
        server.child.stdout.take().expect("piped stdout"),
        server.child.stdin.take().expect("piped stdin"),
        shared.settings.clone(),
        params["workspaceFolders"].clone(),
        messages_tx,
        move || {
            if let Some(wake) = wake.upgrade() {
                // Pair transport closure with the supervisor's pre-wait model lock.
                let _model = wake.model.lock().unwrap_or_else(|e| e.into_inner());
                wake.changed.notify_all();
            }
        },
    );
    // Initialize from the broker's settings, the same state the transport answers configuration
    // from.
    let settings = shared.settings.lock().unwrap_or_else(|e| e.into_inner());
    params["initializationOptions"] = settings.options();
    params["capabilities"] = client_capabilities(settings.kind);
    let initial_check_on_save = settings.editor_check_on_save;
    drop(settings);
    let (_, initialized) = transport.request("initialize", params)?;
    shared
        .model
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .transport = Some(transport.clone());
    let (watch_tx, events) = mpsc::channel();
    let watching = shared.clone();
    let mut watcher = crate::fs_watch::recommended_watcher(move |event| {
        let mut model = watching.model.lock().unwrap_or_else(|e| e.into_inner());
        if watch_tx.send(event).is_ok() && model.watch_due.is_none() {
            model.watch_due = Some(Instant::now() + Duration::from_millis(50));
            watching.changed.notify_all();
        }
    })
    .map_err(|error| LspErr::Protocol(error.to_string()))?;
    watch::register(&mut watcher, &request.root, &|path, error| {
        watch_error(request, path, error)
    })?;
    run(
        shared,
        request,
        server,
        &transport,
        (initialized, initial_check_on_save),
        (&mut watcher, events),
    )
}

fn run(
    shared: &Shared,
    request: &ServeRequest,
    server: &mut Server,
    transport: &Arc<Transport>,
    initialized: (mpsc::Receiver<Result<Value>>, Option<bool>),
    watch: (
        &mut impl notify::Watcher,
        mpsc::Receiver<notify::Result<notify::Event>>,
    ),
) -> Result<()> {
    let (watcher, events) = watch;
    let (initialized, initial_check_on_save) = initialized;
    let mut initialized = Some(initialized);
    let mut replaying = None;
    let mut last_housekeeping = Instant::now();
    loop {
        if let Some(receiver) = &initialized {
            match receiver.try_recv() {
                Ok(result) => {
                    let initialize_result = result?;
                    transport.notify("initialized", json!({}))?;
                    let (replayed, replay) = mpsc::channel();
                    let _ = shared.router.send(router::RouterEvent::Started(
                        transport.clone(),
                        initialize_result,
                        replayed,
                        initial_check_on_save,
                    ));
                    replaying = Some(replay);
                    initialized = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(LspErr::Protocol("initialize disconnected".into()));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(receiver) = &replaying {
            match receiver.try_recv() {
                Ok(Ok(())) => {
                    shared
                        .model
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .readiness
                        .initialized(shared.elapsed());
                    replaying = None;
                }
                Ok(Err(error)) => return Err(error),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(LspErr::Protocol("editor replay failed".into()));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        {
            let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                model.entry.state,
                State::Stopped { .. } | State::Dormant { .. }
            ) {
                break;
            }
            if model.update_readiness(shared.elapsed(), crate::utils::time::unix_now_ms()) {
                if model.entry.state == State::Ready && model.ready_footprint_kb.is_none() {
                    let reading = memory::tree(server.child.id());
                    let footprint = reading.rss_kb.saturating_add(reading.swap_kb);
                    model.ready_footprint_kb = (footprint != 0).then_some(footprint);
                }
                registry::publish(&model.entry)?;
                shared.changed.notify_all();
            }
        }
        if initialized.is_none() {
            let batch: Vec<_> = {
                let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
                if model.watch_due.is_some_and(|due| Instant::now() >= due) {
                    model.watch_due = None;
                    events.try_iter().collect()
                } else {
                    Vec::new()
                }
            };
            let report = |path: &std::path::Path, error: &str| watch_error(request, path, error);
            let batch = batch
                .into_iter()
                .filter_map(|event| match event {
                    Ok(event) => Some(event),
                    Err(error) => {
                        report(&request.root, &error.to_string());
                        None
                    }
                })
                .collect();
            let batch = watch::register_created(watcher, &request.root, batch, &report)?;
            let changes = watch::changes(
                shared
                    .settings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .kind,
                &request.root,
                &request.config.extensions,
                &request.config.root_markers,
                batch,
            );
            if changes["changes"]
                .as_array()
                .is_some_and(|changes| !changes.is_empty())
            {
                transport.notify("workspace/didChangeWatchedFiles", changes)?;
            }
        }
        if server.child.try_wait()?.is_some() || transport.is_closed() {
            shared.stop(StopReason::Crashed);
            break;
        }
        if last_housekeeping.elapsed() >= Duration::from_secs(5) {
            housekeeping(shared, request)?;
            last_housekeeping = Instant::now();
        }
        let model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let elapsed = shared.elapsed();
        if matches!(
            model.entry.state,
            State::Stopped { .. } | State::Dormant { .. }
        ) || transport.is_closed()
            || model.readiness.state(elapsed) != model.entry.state
        {
            continue;
        }
        let mut remaining =
            (last_housekeeping + Duration::from_secs(5)).saturating_duration_since(now);
        if let Some(due) = model.readiness.deadline(elapsed) {
            remaining = remaining.min(Duration::from_millis(due - elapsed));
        }
        if initialized.is_none()
            && let Some(due) = model.watch_due
        {
            remaining = remaining.min(due.saturating_duration_since(now));
        }
        if initialized.is_some() || replaying.is_some() {
            remaining = remaining.min(Duration::from_millis(50));
        }
        if remaining.is_zero() {
            continue;
        }
        drop(
            shared
                .changed
                .wait_timeout(model, remaining)
                .unwrap_or_else(|e| e.into_inner()),
        );
        #[cfg(feature = "testkit")]
        shared.tick(b'W');
    }
    // Bound graceful shutdown without joining the writer thread before `Server::drop` kills
    // a server that stopped draining stdin.
    let deadline = Instant::now() + Duration::from_secs(1);
    if let Ok((id, response)) = transport.request("shutdown", Value::Null) {
        let _ = response.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        transport.cancel(id);
        if transport.notify("exit", Value::Null).is_ok() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                let _ = transport.flush(remaining);
            }
        }
    }
    Ok(())
}

fn housekeeping(shared: &Shared, request: &ServeRequest) -> Result<()> {
    let recycled = {
        let mut model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
        let model = &mut *model;
        model
            .lifecycle
            .retain(&mut model.entry.leases, shared.elapsed(), |lease| {
                crate::proc::process_liveness(lease.pid, Some(&lease.start_token))
                    == crate::proc::ProcessLiveness::Live
            });
        let reading = model
            .entry
            .server_pid
            .map_or_else(memory::Reading::default, memory::tree);
        model.lifetime_peak_kb = model.lifetime_peak_kb.max(reading.peak_kb);
        model.entry.peak_rss_kb = model.entry.peak_rss_kb.max(model.lifetime_peak_kb);
        let reason = if model.forced_retire.is_some() {
            None
        } else if !request.root.exists() {
            Some(StopReason::CheckoutRemoved)
        } else if let Some(reason) = model
            .lifecycle
            .expired(&model.entry.leases, shared.elapsed())
        {
            Some(reason)
        } else if model.entry.state == State::Ready
            && lifecycle::idle_expired(
                crate::utils::time::unix_now_ms(),
                model.entry.ready_at_ms,
                model.entry.last_request_at_ms,
                shared.in_flight.load(std::sync::atomic::Ordering::SeqCst),
                shared.policy.idle_timeout_ms,
            )
        {
            Some(StopReason::Idle)
        } else if model.entry.state == State::Ready
            && lifecycle::recycle_due(
                reading.rss_kb.saturating_add(reading.swap_kb),
                model.ready_footprint_kb,
                shared.policy.recycle_factor,
                shared.policy.recycle_min_kb,
                shared.in_flight.load(std::sync::atomic::Ordering::SeqCst),
                shared
                    .editor_forwarding
                    .load(std::sync::atomic::Ordering::SeqCst),
                model
                    .transport
                    .as_ref()
                    .is_some_and(|transport| transport.has_outstanding()),
            )
        {
            Some(StopReason::Recycled)
        } else {
            None
        };
        if let Some(reason) = reason {
            model.stop(reason);
            shared.changed.notify_all();
        }
        let recycled = (reason == Some(StopReason::Recycled)).then(|| {
            json!({
                "rss_kb": reading.rss_kb,
                "swap_kb": reading.swap_kb,
                "ready_footprint_kb": model.ready_footprint_kb,
                "ceiling_kb": model.ready_footprint_kb.map(|ready| lifecycle::recycle_ceiling(
                    ready,
                    shared.policy.recycle_factor,
                    shared.policy.recycle_min_kb,
                )),
            })
        });
        registry::publish(&model.entry)?;
        recycled
    };
    if let Some(details) = recycled {
        crate::diag::lsp::append(&crate::diag::lsp::Record {
            at: jiff::Timestamp::now(),
            root: request.root.clone(),
            server: request.server.clone(),
            event: "recycled".into(),
            details,
        });
    }
    if let Err(error) = watchdog::check(&request.policy) {
        tracing::warn!(%error, "language-server pressure check failed");
    }
    Ok(())
}

fn watch_error(request: &ServeRequest, path: &std::path::Path, error: &str) {
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: request.root.clone(),
        server: request.server.clone(),
        event: "watch_error".into(),
        details: json!({"path": path, "error": error}),
    });
}

fn record_stop(entry: &Entry, peak_rss_kb: u64, dormant_ms: Option<u64>) {
    let (reason, at_ms) = match entry.state {
        State::Stopped { reason, at_ms } => (reason, at_ms),
        State::Dormant {
            reason: Some(reason),
            since_ms,
        } => (reason, since_ms),
        _ => return,
    };
    history::append(&history::Record {
        at_ms,
        root: entry.root.clone(),
        project: entry.project.clone(),
        server: entry.server.clone(),
        settings_hash: entry.settings_hash.clone(),
        peak_rss_kb,
        ready_ms: entry
            .ready_at_ms
            .map(|ready| ready.saturating_sub(entry.started_at_ms)),
        dormant_ms,
        reason,
    });
    if reason == StopReason::Crashed {
        let mut details = json!(entry.last_crash);
        details["reason"] = json!(reason);
        details["peak_rss_kb"] = json!(peak_rss_kb);
        crate::diag::lsp::append(&crate::diag::lsp::Record {
            at: jiff::Timestamp::now(),
            root: entry.root.clone(),
            server: entry.server.clone(),
            event: "crashed".into(),
            details,
        });
    }
}

fn should_replace_previous_socket(previous: &Entry) -> bool {
    !previous.broker_is_alive() && !registry::is_live(previous)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn server_drop_kills_its_descendants() {
        let config = serde_json::from_value(json!({"command": ["sh", "-c", "sleep 60 & echo $!; wait"], "extensions": ["rs"], "root-markers": ["Cargo.toml"]})).unwrap();
        let mut server = server::spawn(std::path::Path::new("/"), &config).unwrap();
        let pid = server.child.id();
        let mut line = String::new();
        BufReader::new(server.child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let child: u32 = line.trim().parse().unwrap();
        let token = crate::proc::process_start_token(child).unwrap();
        drop(server);
        for _ in 0..100 {
            if crate::proc::process_liveness(child, Some(&token))
                != crate::proc::ProcessLiveness::Live
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            crate::proc::process_liveness(pid, None),
            crate::proc::ProcessLiveness::Dead
        );
        assert_eq!(
            crate::proc::process_liveness(child, Some(&token)),
            crate::proc::ProcessLiveness::Dead
        );
    }

    fn dormant_model(reason: Option<StopReason>) -> Model {
        let entry: Entry = serde_json::from_value(serde_json::json!({"root": "/checkout", "server": "rust", "nonce": "n", "broker_pid": 1, "broker_start_token": "t", "server_pid": null, "server_start_token": null, "state": {"dormant": {"since_ms": 42, "reason": reason}}, "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 0, "settings_hash": "s", "request_count": 0, "last_request_at_ms": null, "peak_rss_kb": 0, "leases": []})).unwrap();
        Model {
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
        }
    }

    #[test]
    fn restart_resets_the_not_ready_stretch_to_the_new_lifetime() {
        let root = tempfile::tempdir().unwrap();
        let request = ServeRequest {
            root: root.path().into(),
            project: root.path().into(),
            server: "rust".into(),
            config: serde_json::from_value(json!({
                "command": ["stub"], "extensions": ["rs"], "root-markers": []
            }))
            .unwrap(),
            policy: Default::default(),
            eager: true,
            settings_hash: "s".into(),
        };
        let mut model = dormant_model(Some(StopReason::Idle));
        model.entry.root = request.root.clone();
        model.entry.started_at_ms = 1;
        model.not_ready_since_ms = 2;
        let shared = Shared {
            policy: Default::default(),
            settings: Arc::new(Mutex::new(Settings {
                kind: LspServerKind::Generic,
                options: Value::Null,
                editor_check_on_save: None,
            })),
            router: mpsc::channel().0,
            model: Mutex::new(model),
            changed: Condvar::new(),
            started: Instant::now(),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            editor_forwarding: std::sync::atomic::AtomicUsize::new(0),
            requests: socket::Requests::default(),
            #[cfg(feature = "testkit")]
            ticks: Mutex::new(None),
        };

        assert!(prepare_start(&shared, &request, true).unwrap());
        let model = shared.model.lock().unwrap();
        assert_eq!(model.entry.state, State::Starting);
        assert!(model.entry.started_at_ms > 2);
        assert_eq!(model.not_ready_since_ms, model.entry.started_at_ms);
        std::fs::remove_dir_all(registry::directory(&request.root, &request.server).unwrap())
            .unwrap();
    }

    #[test]
    fn forced_retire_transitions_dormant_and_blocks_prepare_start() {
        let root = tempfile::tempdir().unwrap();
        let request = ServeRequest {
            root: root.path().into(),
            project: root.path().into(),
            server: "rust".into(),
            config: serde_json::from_value(json!({
                "command": ["stub"], "extensions": ["rs"], "root-markers": []
            }))
            .unwrap(),
            policy: Default::default(),
            eager: true,
            settings_hash: "s".into(),
        };
        let mut model = dormant_model(Some(StopReason::Idle));
        model.entry.root = request.root.clone();
        model.start_requested = true;
        assert!(model.force_retire(StopReason::Untrusted));
        assert!(!model.start_requested);
        assert_eq!(model.forced_retire, Some(StopReason::Untrusted));
        assert!(model.request_phase == RequestPhase::Closing);
        assert_eq!(model.stop_epoch, 1);
        assert!(matches!(
            model.entry.state,
            State::Dormant {
                reason: Some(StopReason::Untrusted),
                ..
            }
        ));
        assert!(!model.force_retire(StopReason::Untrusted));

        let shared = Shared {
            policy: Default::default(),
            settings: Arc::new(Mutex::new(Settings {
                kind: LspServerKind::Generic,
                options: Value::Null,
                editor_check_on_save: None,
            })),
            router: mpsc::channel().0,
            model: Mutex::new(model),
            changed: Condvar::new(),
            started: Instant::now(),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            editor_forwarding: std::sync::atomic::AtomicUsize::new(0),
            requests: socket::Requests::default(),
            #[cfg(feature = "testkit")]
            ticks: Mutex::new(None),
        };
        assert!(!prepare_start(&shared, &request, true).unwrap());
        assert!(matches!(
            shared.model.lock().unwrap().entry.state,
            State::Dormant {
                reason: Some(StopReason::Untrusted),
                ..
            }
        ));

        let mut stopped = dormant_model(None);
        stopped.entry.state = State::Stopped {
            reason: StopReason::CheckoutRemoved,
            at_ms: 1,
        };
        assert!(!stopped.force_retire(StopReason::Untrusted));
        assert!(stopped.forced_retire.is_none());
    }

    #[test]
    fn retirement_waits_for_dormancy_without_start_or_editor() {
        let dormant = dormant_model(None).entry.state;
        let cases = [
            (true, dormant.clone(), false, false),
            (false, dormant.clone(), false, false),
            (true, State::Starting, false, false),
            (true, State::Indexing, false, false),
            (true, State::Ready, false, false),
            (true, dormant.clone(), true, false),
            (true, dormant.clone(), false, true),
            (true, dormant, true, true),
        ];
        assert_eq!(
            cases.map(|(retiring, state, start_requested, attached)| {
                let mut model = dormant_model(None);
                model.retiring = retiring;
                model.entry.state = state;
                model.start_requested = start_requested;
                if attached {
                    model.entry.attached.push(registry::AttachedEditor {
                        pid: 1,
                        name: None,
                        since_ms: 0,
                        open: Vec::new(),
                    });
                }
                model.should_retire()
            }),
            [true, false, false, false, false, false, false, false]
        );
    }

    #[test]
    fn hand_stop_acknowledges_a_dormant_crash_or_memory_pressure() {
        for (dormant, stop, expected) in [
            (
                Some(StopReason::Crashed),
                StopReason::StoppedByHand,
                Some(StopReason::StoppedByHand),
            ),
            (
                Some(StopReason::MemoryPressure),
                StopReason::StoppedByHand,
                Some(StopReason::StoppedByHand),
            ),
            (
                Some(StopReason::Crashed),
                StopReason::Idle,
                Some(StopReason::Crashed),
            ),
            (
                Some(StopReason::Idle),
                StopReason::StoppedByHand,
                Some(StopReason::Idle),
            ),
            (
                Some(StopReason::Evicted),
                StopReason::StoppedByHand,
                Some(StopReason::Evicted),
            ),
            (None, StopReason::StoppedByHand, None),
        ] {
            let mut model = dormant_model(dormant);
            model.stop(stop);
            assert_eq!(
                model.entry.state,
                State::Dormant {
                    since_ms: 42,
                    reason: expected
                },
                "{stop} on dormant {dormant:?}"
            );
            assert_eq!(model.stop_epoch, 0, "a dormant entry has nothing to stop");
        }
        let mut tearing_down = dormant_model(Some(StopReason::Crashed));
        tearing_down.transport = Some(Transport::start(
            std::io::empty(),
            Vec::<u8>::new(),
            Arc::new(Mutex::new(Settings {
                kind: LspServerKind::RustAnalyzer,
                options: Value::Null,
                editor_check_on_save: None,
            })),
            Value::Null,
            mpsc::channel().0,
        ));
        tearing_down.stop(StopReason::StoppedByHand);
        assert_eq!(
            tearing_down.entry.state,
            State::Dormant {
                since_ms: 42,
                reason: Some(StopReason::Crashed)
            },
            "serve has yet to record the crash while the lifetime tears down"
        );
    }

    #[test]
    fn lifetime_prefers_transport_write_error_over_run_error() {
        let root = tempfile::tempdir().unwrap();
        let init_reply = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
        let server_req = r#"{"jsonrpc":"2.0","id":99,"method":"window/workDoneProgress/create","params":{"token":"t"}}"#;
        // Read `initialize`, close stdin, then send the `initialize` reply and a server request in
        // one write. The reader delivers the `initialize` reply and enqueues the response to the
        // server request; the writer hits EPIPE and records `write_error`, so `run` then fails in
        // `transport.notify("initialized", ...)` with the generic "server transport closed" error.
        let script = format!(
            "IFS=: read -r _ len; len=$(printf '%s' \"$len\" | tr -dc '0-9'); \
             read -r _; dd bs=1 count=\"$len\" >/dev/null 2>&1; \
             exec <&-; \
             printf 'Content-Length: {}\\r\\n\\r\\n%sContent-Length: {}\\r\\n\\r\\n%s' '{}' '{}'; \
             sleep 30",
            init_reply.len(),
            server_req.len(),
            init_reply,
            server_req
        );
        let request = ServeRequest {
            root: root.path().into(),
            project: root.path().into(),
            server: "rust".into(),
            config: serde_json::from_value(json!({
                "command": ["sh", "-c", script],
                "extensions": ["rs"],
                "root-markers": []
            }))
            .unwrap(),
            policy: Default::default(),
            eager: true,
            settings_hash: "s".into(),
        };
        struct RegistryCleanup(std::path::PathBuf);
        impl Drop for RegistryCleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup =
            RegistryCleanup(registry::directory(&request.root, &request.server).unwrap());

        let pid = std::process::id();
        let mut model = dormant_model(None);
        model.entry.root = request.root.clone();
        model.entry.broker_pid = pid;
        model.entry.broker_start_token = crate::proc::process_start_token(pid).unwrap();
        model.entry.state = State::Starting;
        let (router_tx, _router_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            policy: Default::default(),
            settings: Arc::new(Mutex::new(Settings {
                kind: LspServerKind::Generic,
                options: Value::Null,
                editor_check_on_save: None,
            })),
            router: router_tx,
            model: Mutex::new(model),
            changed: Condvar::new(),
            started: Instant::now(),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            editor_forwarding: std::sync::atomic::AtomicUsize::new(0),
            requests: socket::Requests::default(),
            #[cfg(feature = "testkit")]
            ticks: Mutex::new(None),
        });

        let result = lifetime(&shared, &request, 1);
        assert!(
            result.is_err(),
            "run must return an error when initialized fails on a closed transport: {result:?}"
        );
        let (write_error, crash) = {
            let model = shared.model.lock().unwrap_or_else(|e| e.into_inner());
            let write_error = model
                .transport
                .as_ref()
                .and_then(|transport| transport.write_error());
            (write_error, model.entry.last_crash.clone())
        };

        let write_error = write_error.expect("transport must record the broken-pipe write error");
        let crash = crash.expect("lifetime must record last_crash");
        assert_eq!(
            crash.error.as_deref(),
            Some(write_error.as_str()),
            "last_crash.error must prefer the transport write error over run's generic error"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn broker_replaces_dead_foreign_socket_and_preserves_live_foreign_socket() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let current_ns = crate::proc::pid_namespace_id().unwrap();
        let foreign_token = format!("ns:{current_ns}9:42");

        let root = tempfile::tempdir().unwrap();
        let mut dead = Entry {
            nonce: "dead".into(),
            root: root.path().join("dead-repo"),
            project: None,
            server: "rust".into(),
            kind: None,
            editor_check_on_save: None,
            broker_pid: 999_999,
            broker_start_token: foreign_token.clone(),
            server_pid: None,
            server_start_token: None,
            state: State::Ready,
            started_at_ms: 1,
            ready_at_ms: Some(2),
            estimate_bytes: 1,
            settings_hash: "h".into(),
            request_count: 0,
            last_request_at_ms: None,
            peak_rss_kb: 0,
            restarts: 0,
            last_crash: None,
            leases: Vec::new(),
            attached: Vec::new(),
        };
        crate::proc::with_host_pid_ns_authority(false, || {
            assert!(
                should_replace_previous_socket(&dead),
                "dead foreign broker socket must be unlinked so a host broker can bind"
            );

            // Live foreign broker answering `hello` must NOT have its socket unlinked.
            dead.root = root.path().join("live-repo");
            let dir = registry::directory(&dead.root, &dead.server).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            let listener = UnixListener::bind(dir.join("sock")).expect("bind fake broker");
            let thread = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                    let _ = writeln!(stream, r#"{{"ok":true,"nonce":"dead"}}"#);
                }
            });
            assert!(
                !should_replace_previous_socket(&dead),
                "live foreign broker answering hello must keep its socket intact"
            );
            let _ = thread.join();
        });
    }
}
