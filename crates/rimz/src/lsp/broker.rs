mod adaptation;
mod clients;
mod lifecycle;
pub mod probe;
mod router;
mod socket;
mod transport;
mod watch;
mod watchdog;

use super::server::{self, Server};
use super::{LspErr, Result, admission::ServeRequest, history, memory, registry};
use crate::config::LspServerKind;
use lifecycle::{Lifecycle, Readiness};
use registry::{Entry, State, StopReason};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};
use transport::Transport;

fn unavailable(message: impl std::fmt::Display) -> LspErr {
    LspErr::Server {
        code: -32003,
        message: message.to_string(),
    }
}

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
    });
    if kind == LspServerKind::RustAnalyzer {
        capabilities["experimental"] = json!({
            "serverStatusNotification": true, "hoverActions": true, "codeActionGroup": true, "snippetTextEdit": true,
            "commands": {"commands": ["rust-analyzer.runSingle", "rust-analyzer.debugSingle", "rust-analyzer.showReferences", "rust-analyzer.gotoLocation", "rust-analyzer.triggerParameterHints", "rust-analyzer.rename"]}
        });
    }
    capabilities
}

struct Settings {
    kind: LspServerKind,
    options: Value,
    editor_check_on_save: Option<bool>,
    folders: Value,
}

impl Settings {
    fn new(root: &std::path::Path, config: &crate::config::LspServerConfig) -> Result<Self> {
        let uri = url::Url::from_directory_path(root)
            .map_err(|()| LspErr::Protocol("invalid checkout URI".into()))?;
        Ok(Self {
            kind: config.resolved_kind(),
            options: config.init_options.clone().unwrap_or(Value::Null),
            editor_check_on_save: config.editor_check_on_save.then_some(false),
            folders: json!([{
                "uri": uri.as_str(),
                "name": root.file_name().unwrap_or_default().to_string_lossy(),
            }]),
        })
    }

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
    in_lifetime: bool,
    retiring: bool,
    forced_retire: Option<StopReason>,
    refusal_epoch: u64,
    stop_epoch: u64,
    wake_cancel_epoch: u64,
    wake_cancel_reason: Option<StopReason>,
    last_stop_reason: Option<StopReason>,
    refusal: Option<super::admission::Shortfall>,
    lifetime_peak_kb: u64,
    ready_footprint_kb: Option<u64>,
    dormant_ms: Option<u64>,
    watch_due: Option<Instant>,
}

struct InFlight<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> InFlight<'a> {
    fn enter(counter: &'a std::sync::atomic::AtomicUsize) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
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
    fn new(
        entry: Entry,
        policy: HousekeepingPolicy,
        settings: Settings,
        router: mpsc::Sender<router::RouterEvent>,
    ) -> Self {
        Self {
            policy,
            settings: Arc::new(Mutex::new(settings)),
            router,
            model: Mutex::new(Model::new(entry)),
            changed: Condvar::new(),
            started: Instant::now(),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            editor_forwarding: std::sync::atomic::AtomicUsize::new(0),
            requests: socket::Requests::default(),
            #[cfg(feature = "testkit")]
            ticks: Mutex::new(None),
        }
    }

    fn model(&self) -> MutexGuard<'_, Model> {
        self.model.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(|e| e.into_inner())
    }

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

    fn stop_locked(&self, model: &mut Model, reason: StopReason) {
        model.stop_internal(reason);
        self.changed.notify_all();
    }

    fn stop(&self, reason: StopReason) {
        let mut model = self.model();
        self.stop_locked(&mut model, reason);
    }
}

impl Model {
    fn new(entry: Entry) -> Self {
        Self {
            not_ready_since_ms: entry.started_at_ms,
            entry,
            lifecycle: Lifecycle::default(),
            readiness: Readiness::default(),
            transport: None,
            request_phase: RequestPhase::Serving,
            start_requested: false,
            in_lifetime: false,
            retiring: false,
            forced_retire: None,
            refusal_epoch: 0,
            stop_epoch: 0,
            wake_cancel_epoch: 0,
            wake_cancel_reason: None,
            last_stop_reason: None,
            refusal: None,
            lifetime_peak_kb: 0,
            ready_footprint_kb: None,
            dormant_ms: None,
            watch_due: None,
        }
    }

    fn exit(&self) -> Option<Exit> {
        if let State::Stopped { reason, .. } = self.entry.state {
            Some(Exit::Stopped(reason))
        } else if let Some(reason) = self.forced_retire {
            Some(Exit::Retired(Some(reason)))
        } else if self.should_retire() {
            Some(Exit::Retired(None))
        } else {
            None
        }
    }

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

    fn force_retire(&mut self, reason: StopReason) -> bool {
        self.retiring = true;
        self.start_requested = false;
        if matches!(self.entry.state, State::Stopped { .. }) || self.forced_retire.is_some() {
            return false;
        }
        let now = crate::utils::time::unix_now_ms();
        self.forced_retire = Some(reason);
        self.last_stop_reason = Some(reason);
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

    fn stop(&mut self, reason: StopReason) -> bool {
        self.stop_with(reason, true)
    }

    fn stop_internal(&mut self, reason: StopReason) {
        let _ = self.stop_with(reason, false);
    }

    fn stop_with(&mut self, reason: StopReason, requested: bool) -> bool {
        if matches!(self.entry.state, State::Stopped { .. }) {
            self.start_requested = false;
            return false;
        }
        if reason.is_terminal() {
            self.start_requested = false;
            let now = crate::utils::time::unix_now_ms();
            self.stop_epoch += 1;
            self.last_stop_reason = Some(reason);
            self.entry.state = State::Stopped { reason, at_ms: now };
            self.entry.server_pid = None;
            self.entry.server_start_token = None;
            return false;
        }
        if matches!(self.entry.state, State::Dormant { .. }) {
            if !requested {
                return false;
            }
            let was_start_requested = std::mem::replace(&mut self.start_requested, false);
            if self.in_lifetime || self.transport.is_some() {
                if was_start_requested {
                    self.wake_cancel_epoch += 1;
                    self.wake_cancel_reason = Some(reason);
                }
                return false;
            }
            if was_start_requested {
                let now = crate::utils::time::unix_now_ms();
                self.stop_epoch += 1;
                self.last_stop_reason = Some(reason);
                self.entry.state = State::Dormant {
                    since_ms: now,
                    reason: Some(reason),
                };
                self.entry.server_pid = None;
                self.entry.server_start_token = None;
                return true;
            }
            if self.entry.state.is_alarm()
                && reason == StopReason::StoppedByHand
                && let State::Dormant {
                    reason: dormant, ..
                } = &mut self.entry.state
            {
                *dormant = Some(reason);
                self.last_stop_reason = Some(reason);
            }
            return false;
        }
        self.start_requested = false;
        let now = crate::utils::time::unix_now_ms();
        self.stop_epoch += 1;
        self.last_stop_reason = Some(reason);
        self.entry.state = State::Dormant {
            since_ms: now,
            reason: Some(reason),
        };
        self.entry.server_pid = None;
        self.entry.server_start_token = None;
        false
    }

    fn stop_reason_since(&self, ready_stop_epoch: u64) -> Option<StopReason> {
        if let Some(reason) = self.forced_retire {
            Some(reason)
        } else if let State::Stopped { reason, .. }
        | State::Dormant {
            reason: Some(reason),
            ..
        } = self.entry.state
        {
            Some(reason)
        } else if self.stop_epoch > ready_stop_epoch {
            Some(self.last_stop_reason.unwrap_or(StopReason::Crashed))
        } else {
            None
        }
    }
}

pub fn serve(mut request: ServeRequest) -> Result<()> {
    let mut shared: Option<Arc<Shared>> = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serve_inner(&mut request, &mut shared)
    }));
    let leases = shared
        .as_ref()
        .map_or(0, |shared| shared.model().entry.leases.len());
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
    super::record_event(&request.root, &request.server, "broker_exited", details);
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
    let settings = Settings::new(&root, &request.config)?;
    let mut entry = Entry {
        kind: Some(settings.kind),
        editor_check_on_save: settings.editor_check_on_save,
        root: root.clone(),
        project: Some(request.project.clone()),
        server: request.server.clone(),
        nonce: uuid::Uuid::now_v7().to_string(),
        broker_pid: pid,
        broker_start_token: crate::proc::process_start_token(pid)
            .ok_or_else(|| LspErr::Protocol("broker has no process start token".into()))?,
        broker_build_id: crate::build_id::current().map(str::to_owned),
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
            super::record_event(
                &root,
                &request.server,
                "revived",
                json!({
                    "broker_pid": previous.broker_pid,
                    "state": previous.state,
                    "last_crash": previous.last_crash,
                    "leases": previous.leases.len(),
                    "has_live_lease_holder": previous.has_live_lease_holder(),
                }),
            );
            entry.leases = previous.leases;
        }
    }
    let listener = UnixListener::bind(&path)?;
    let _socket = crate::sock::SocketGuard::new(path.clone());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let (router_tx, router_rx) = mpsc::channel();
    let shared = Arc::new(Shared::new(entry, policy, settings, router_tx));
    #[cfg(feature = "testkit")]
    {
        *shared.ticks.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::utils::env::var_os("RIMZ_TEST_LSP_BROKER_TICKS")
                .map(std::os::unix::net::UnixStream::connect)
                .transpose()?;
    }
    *exit_shared = Some(shared.clone());
    let routing = shared.clone();
    let router = std::thread::spawn(move || router::run(routing, router_rx));
    socket::listen(listener, shared.clone());
    registry::publish(&shared.model().entry)?;

    let mut eager = request.eager;
    let mut lifetime_epoch = 0;
    let mut last_housekeeping = Instant::now();
    let reason = loop {
        {
            let mut model = shared.model();
            if let Some(exit) = model.exit() {
                model.request_phase = RequestPhase::Closing;
                if matches!(exit, Exit::Stopped(_))
                    && let Err(error) = registry::publish(&model.entry)
                {
                    tracing::warn!(%error, "cannot publish the terminal stop");
                }
                shared.changed.notify_all();
                break exit;
            }
            if !eager && !model.start_requested {
                let remaining = (last_housekeeping + Duration::from_secs(5))
                    .saturating_duration_since(Instant::now());
                if !remaining.is_zero() {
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
        }
        if last_housekeeping.elapsed() >= Duration::from_secs(5) {
            housekeeping(&shared, request)?;
            last_housekeeping = Instant::now();
            continue;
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
        let mut model = shared.model();
        if let Err(error) = &result {
            tracing::warn!(%error, "language server stopped");
            shared.stop_locked(&mut model, StopReason::Crashed);
        }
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
            model.in_lifetime = false;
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
        model.in_lifetime = false;
        shared.changed.notify_all();
    };
    let close_reason = match reason {
        Exit::Stopped(reason) | Exit::Retired(Some(reason)) => reason,
        Exit::Retired(None) => StopReason::Released,
    };
    let _ = shared.router.send(router::RouterEvent::Close(close_reason));
    let _ = router.join();
    if let Exit::Retired(Some(_)) = reason {
        let mut model = shared.model();
        if !model.entry.attached.is_empty() {
            model.entry.attached.clear();
            if let Err(error) = registry::publish(&model.entry) {
                tracing::warn!(%error, "cannot publish cleared editors on forced retire");
            }
        }
    }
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
        let mut model = shared.model();
        if !model.start_requested
            || matches!(model.entry.state, State::Stopped { .. })
            || model.forced_retire.is_some()
            || model.request_phase == RequestPhase::Closing
        {
            model.start_requested = false;
            return Ok(false);
        }
        model.start_requested = false;
        model.refusal_epoch += 1;
        model.refusal = Some(shortfall.clone());
        let _ = shared.router.send(router::RouterEvent::Refused(shortfall));
        shared.changed.notify_all();
        return Ok(false);
    }
    let mut model = shared.model();
    if (!eager && !model.start_requested)
        || matches!(model.entry.state, State::Stopped { .. })
        || model.forced_retire.is_some()
        || model.request_phase == RequestPhase::Closing
    {
        model.start_requested = false;
        return Ok(false);
    }
    if eager && model.entry.state != State::Starting && model.stop_epoch > 0 {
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
    model.in_lifetime = true;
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

fn lifetime(shared: &Arc<Shared>, request: &ServeRequest, epoch: u64) -> Result<bool> {
    let mut model = shared.model();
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
    let mut model = shared.model();
    if result.is_err() {
        shared.stop_locked(&mut model, StopReason::Crashed);
    }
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

fn initialize_params(settings: &Settings) -> Value {
    json!({
        "processId": std::process::id(),
        "rootUri": settings.folders[0]["uri"],
        "workspaceFolders": settings.folders,
        "initializationOptions": settings.options(),
        "capabilities": client_capabilities(settings.kind)
    })
}

fn initialize_and_run(
    shared: &Arc<Shared>,
    request: &ServeRequest,
    epoch: u64,
    server: &mut Server,
) -> Result<()> {
    memory::raise_oom_score(server.child.id());
    let (params, initial_check_on_save) = {
        let settings = shared.settings();
        (initialize_params(&settings), settings.editor_check_on_save)
    };
    let sender = shared.router.clone();
    let wake = Arc::downgrade(shared);
    // Piped handles were requested on this child and have not yet been taken.
    let transport = Transport::start(
        server.child.stdout.take().expect("piped stdout"),
        server.child.stdin.take().expect("piped stdin"),
        shared.settings.clone(),
        move |frame| {
            let _ = sender.send(router::RouterEvent::Message(epoch, frame));
        },
        move || {
            if let Some(wake) = wake.upgrade() {
                let _sync_with_wait = wake.model();
                wake.changed.notify_all();
            }
        },
    );
    let (_, initialized) = transport.request("initialize", params)?;
    shared.model().transport = Some(transport.clone());
    let (watch_tx, events) = mpsc::channel();
    let watching = shared.clone();
    let mut watcher = crate::fs_watch::recommended_watcher(move |event| {
        let mut model = watching.model();
        if watch_tx.send(event).is_ok() && model.watch_due.is_none() {
            model.watch_due = Some(Instant::now() + Duration::from_millis(50));
            watching.changed.notify_all();
        }
    })
    .map_err(|error| LspErr::Protocol(error.to_string()))?;
    watch::register(&mut watcher, &request.root, &|path, error| {
        watch_error(request, path, error)
    });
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
                    shared.model().readiness.initialized(shared.elapsed());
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
            let mut model = shared.model();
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
            let batch = {
                let mut model = shared.model();
                if model.watch_due.is_some_and(|due| Instant::now() >= due) {
                    model.watch_due = None;
                    Some(events.try_iter().collect())
                } else {
                    None
                }
            };
            if let Some(batch) = batch
                && let Some(changes) = watch::changes(
                    watcher,
                    &request.root,
                    &request.config,
                    batch,
                    &|path, error| watch_error(request, path, error),
                )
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
        let model = shared.model();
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
    transport.shutdown(Duration::from_secs(1));
    Ok(())
}

fn housekeeping(shared: &Shared, request: &ServeRequest) -> Result<()> {
    let (recycled, exiting) = {
        let mut model = shared.model();
        if model.request_phase == RequestPhase::Closing || model.exit().is_some() {
            return Ok(());
        }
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
        let mut recycle_ceiling = None;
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
            && let Some(ceiling) = lifecycle::recycle_due(
                reading.rss_kb.saturating_add(reading.swap_kb),
                model.ready_footprint_kb,
                &shared.policy,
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
            recycle_ceiling = Some(ceiling);
            Some(StopReason::Recycled)
        } else {
            None
        };
        if let Some(reason) = reason {
            shared.stop_locked(model, reason);
        }
        let recycled = recycle_ceiling.map(|ceiling| {
            json!({
                "rss_kb": reading.rss_kb,
                "swap_kb": reading.swap_kb,
                "ready_footprint_kb": model.ready_footprint_kb,
                "ceiling_kb": ceiling,
            })
        });
        registry::publish(&model.entry)?;
        (recycled, model.exit().is_some())
    };
    if let Some(details) = recycled {
        super::record_event(&request.root, &request.server, "recycled", details);
    }
    if !exiting && let Err(error) = watchdog::check(&request.policy) {
        tracing::warn!(%error, "language-server pressure check failed");
    }
    Ok(())
}

fn watch_error(request: &ServeRequest, path: &std::path::Path, error: &str) {
    super::record_event(
        &request.root,
        &request.server,
        "watch_error",
        json!({"path": path, "error": error}),
    );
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
        super::record_event(&entry.root, &entry.server, "crashed", details);
    }
}

fn should_replace_previous_socket(previous: &Entry) -> bool {
    !previous.broker_is_alive() && !registry::is_live(previous)
}

#[cfg(test)]
fn test_shared(state: State, router: mpsc::Sender<router::RouterEvent>) -> Shared {
    let mut entry: Entry = serde_json::from_value(json!({"root": "/checkout", "server": "rust", "nonce": "n", "broker_pid": 1, "broker_start_token": "t", "server_pid": null, "server_start_token": null, "state": "ready", "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 0, "settings_hash": "s", "request_count": 0, "last_request_at_ms": null, "peak_rss_kb": 0, "leases": []})).unwrap();
    entry.state = state;
    Shared::new(
        entry,
        HousekeepingPolicy::default(),
        Settings {
            kind: LspServerKind::Generic,
            options: Value::Null,
            editor_check_on_save: None,
            folders: Value::Null,
        },
        router,
    )
}

#[cfg(test)]
mod tests;
