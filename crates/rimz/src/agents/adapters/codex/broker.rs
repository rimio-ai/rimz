//! Per-session Codex app-server broker — a warm, held `codex app-server`.
//!
//! Codex enrichment ([`super::app_server`]) otherwise cold-spawns a fresh
//! `codex app-server` per datapoint and pays the full JSON-RPC handshake each
//! time. This broker holds one long-lived child, handshakes it once, and serves
//! it over a per-session unix socket so each refresh skips the handshake. It runs
//! as a visible pane in the `rimzd` daemon tab (`rimz codex app-server serve`).
//!
//! Scope: **local read-only enrichment**, not the account-linking remote-control
//! feature ([`crate::remote_control`]). It links no account and only forwards the
//! read-only methods the client speaks, so it runs whenever `codex` is on PATH —
//! no opt-in — and degrades to nothing when it isn't.
//!
//! Lifecycle and ownership (the risk [`docs/internals/performance.md`] flags):
//! - **Startup**: spawn + handshake. If `codex` is absent or won't handshake,
//!   exit cleanly (return `Ok`) — the pane closes and enrichment cold-spawns.
//! - **Serving**: a fixed `BROKER_WORKERS` scoped worker pool drains a bounded
//!   `BROKER_QUEUE_CAP` channel, dropping overflow connections cleanly, and
//!   enforces per-frame wall-clock deadlines (`CLIENT_IO_TIMEOUT`) and
//!   `MAX_FRAME_BYTES` line limits. Only allowlisted read-only methods are
//!   forwarded (unlisted methods return `-32601` without `rimzServedBy`; all
//!   notifications are dropped). One mutex serializes child access, so each
//!   client request is an atomic round-trip — no id demux across in-flight
//!   requests is needed (enrichment is single-flight per the refresh throttle).
//!   Every request, `initialize` included, first re-resolves the login and
//!   respawns the child when its home or credentials moved; a resolver error
//!   keeps the child. A client `initialize` is then answered from the cached
//!   result while the child is live, and respawns it first otherwise.
//! - **Identity**: every child-produced response frame (result or JSON-RPC
//!   error) carries a top-level `rimzServedBy` member naming the canonical Codex
//!   home and auth stamp of the child that produced it, read under the same lock
//!   hold as the round-trip. Broker-originated refusals and transport errors omit
//!   it so clients fall through. The broker reports and the client decides: a
//!   client accepts a response only when that identity is the one it expects,
//!   and an older broker, which never adds the member, is therefore not accepted.
//! - **Child death**: a round-trip that hits EOF/IO respawns the child once and
//!   retries; a wedged child times out and is stopped immediately so the next
//!   request respawns cleanly while the timed-out client falls back. The child
//!   reads JSON-RPC on stdin, so when this process dies its stdin pipe closes
//!   and the child exits — no orphan.
//! - **Build handoff**: the caller's stop callback sets `stopping` before
//!   dropping the listener and worker channel so active and queued clients exit
//!   promptly; an in-flight request finishes before the broker kills and reaps
//!   its app-server and removes its socket.
//! - **Socket**: bound on a per-session path derived from the workspace id
//!   ([`crate::disk::paths::RuntimePaths::codex_app_server_socket_path`]); a
//!   stale file is unlinked first, and a [`SocketGuard`] removes it on a graceful
//!   exit. A leftover socket is harmless — the next broker unlinks it on bind.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::app_server::{
    AppServerErr, FramedTransport, JsonRpcTransport, MAX_FRAME_BYTES, ServedBy, codex_bin,
    initialize, installed_codex_bin, write_frame,
};
use super::oauth_usage;
use crate::sock::SocketGuard;

/// Wall-clock for the startup (and respawn) handshake — generous like the client
/// cold-spawn budget, since it spawns a process and waits for `initialize`.
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(6);

/// Per-request budget for one forwarded round-trip. A read-only method answers
/// in well under this; exceeding it means a wedged child — the child is stopped
/// so the next request respawns and the timed-out client falls back rather than
/// the broker hanging under its lock.
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
const BROKER_WORKERS: usize = 4;
const BROKER_QUEUE_CAP: usize = 16;
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(5);
const CLIENT_READ_SLICE: Duration = Duration::from_millis(200);

/// ANSI clear-screen + cursor-home. Dependency-free escapes, the same idiom the
/// `mux::zellij` layout code uses.
const CLEAR_SCREEN: &str = "\x1b[2J\x1b[H";

/// Display context for the broker pane's status banner. Presentation only — never
/// consulted on the serving path, so a render that fails or lies cannot affect
/// enrichment.
pub(in crate::agents) struct BrokerInfo<'a> {
    /// Session name shown in the banner; the session line is omitted when `None`.
    pub(in crate::agents) session: Option<&'a str>,
    /// The per-session broker socket the pane binds and serves on.
    pub(in crate::agents) socket_path: &'a Path,
}

/// The broker pane's status banner: a screen-clear followed by the daemon's
/// identity and ready state. Pure so it is unit-testable without a socket or a
/// terminal; the success path writes it once so the pane reads as a live daemon
/// rather than a black screen.
fn render_banner(info: &BrokerInfo<'_>) -> String {
    let session_line = info
        .session
        .map_or_else(String::new, |session| format!("session: {session}\n"));
    format!(
        "{CLEAR_SCREEN}rimz · codex app-server broker\n{session_line}socket : {}\nstatus : ready · serving Codex enrichment\n",
        info.socket_path.display(),
    )
}

/// The held `codex app-server` transport and the cached `initialize` result so
/// client handshakes need no round-trip. The auth stamp tracks the credential
/// file the child read at spawn so an account switch respawns it before serving.
struct ChildIo {
    program: PathBuf,
    login_key: crate::ids::LoginKey,
    login_env: BTreeMap<String, String>,
    transport: FramedTransport,
    init_result: Value,
    auth_stamp: Option<u64>,
    request_deadline: Duration,
}

impl ChildIo {
    /// Kill the dead child and replace this with a freshly handshaked one.
    fn respawn(
        &mut self,
        key: crate::ids::LoginKey,
        login_env: &BTreeMap<String, String>,
    ) -> Result<(), AppServerErr> {
        self.transport.stop_child();
        let mut next = spawn_and_handshake(&self.program, key, login_env)?;
        next.request_deadline = self.request_deadline;
        *self = next;
        Ok(())
    }

    /// The identity this child's responses carry; `None` when its home cannot be
    /// canonicalized, which a client reads as unconfirmed.
    fn served_by(&self) -> Option<ServedBy> {
        ServedBy::of(&self.login_env, self.auth_stamp)
    }
}

/// Spawn `codex app-server`, complete the `initialize`/`initialized` handshake,
/// and cache the result. The child's stdin/stdout are the JSON-RPC channel;
/// stderr is nulled (the fresh-stdio invariant — the pane shows this broker's own
/// `tracing`, not the child's diagnostics).
fn spawn_and_handshake(
    program: &Path,
    login_key: crate::ids::LoginKey,
    login_env: &BTreeMap<String, String>,
) -> Result<ChildIo, AppServerErr> {
    let mut transport = FramedTransport::spawn(program, HANDSHAKE_DEADLINE, login_env)?;
    let auth_stamp = oauth_usage::credentials_stamp(login_env);
    transport.set_deadline(HANDSHAKE_DEADLINE);
    let init_result = initialize(&mut transport, None)?;
    Ok(ChildIo {
        program: program.to_owned(),
        login_key,
        login_env: login_env.clone(),
        transport,
        init_result,
        auth_stamp,
        request_deadline: REQUEST_DEADLINE,
    })
}

/// The outcome one client request produced and the child that produced it.
#[derive(Debug)]
struct Served {
    outcome: Result<Value, (i64, String)>,
    served_by: Option<ServedBy>,
}

/// Lock the shared child, recovering from a poisoned mutex (a panicked worker
/// thread must not wedge the whole broker — the child state is still valid).
fn lock(shared: &Mutex<ChildIo>) -> std::sync::MutexGuard<'_, ChildIo> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_allowed_method(method: &str) -> bool {
    matches!(
        method,
        "initialize" | "account/rateLimits/read" | "model/list" | "thread/read" | "thread/list"
    )
}

fn rpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

/// Serve one allowlisted client request against the warm child. Every request
/// re-resolves the login first and respawns the child when its home or
/// credentials moved; a resolver error keeps the current child, which the
/// reported identity then names truthfully. `initialize` is answered from the
/// cache while the child is live (the amortization — clients skip the
/// handshake); with the child gone it respawns first, so a dead broker reports
/// the spawn error instead of a stale handshake. Anything else is a locked
/// round-trip; an EOF/IO failure respawns the child once and retries, a timeout
/// stops the wedged child so the next request respawns, and child JSON-RPC
/// errors preserve their code/message with the serving identity.
fn serve_request(
    shared: &Mutex<ChildIo>,
    stopping: &AtomicBool,
    resolve_login: &dyn Fn() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr>,
    method: &str,
    params: Value,
) -> Result<Served, AppServerErr> {
    let mut io = lock(shared);
    if stopping.load(Ordering::SeqCst) {
        return Err(AppServerErr::Closed);
    }
    let resolved = match resolve_login() {
        Ok(login) => Some((login.key(), login.env(&crate::agents::ambient_env()))),
        Err(error) => {
            tracing::warn!(%error, "keeping current codex app-server login");
            None
        }
    };
    let moved = resolved.as_ref().is_some_and(|(key, login_env)| {
        let auth_stamp = oauth_usage::credentials_stamp(login_env);
        io.login_key != *key
            || io.auth_stamp != auth_stamp
            || io.served_by() != ServedBy::of(login_env, auth_stamp)
    });
    let dead = !io.transport.child_is_live()?;
    if moved || dead {
        if moved {
            tracing::info!("codex login or auth changed; respawning app-server child");
        }
        let (key, login_env) =
            resolved.unwrap_or_else(|| (io.login_key.clone(), io.login_env.clone()));
        io.respawn(key, &login_env)?;
    }
    let result = if method == "initialize" {
        Ok(io.init_result.clone())
    } else {
        let deadline = io.request_deadline;
        io.transport.set_deadline(deadline);
        let outcome = match io.transport.request(method, params.clone()) {
            Err(AppServerErr::Closed | AppServerErr::Io(_)) => {
                tracing::warn!("codex app-server child gone; respawning");
                let (key, login_env) = (io.login_key.clone(), io.login_env.clone());
                io.respawn(key, &login_env)?;
                io.transport.set_deadline(deadline);
                io.transport.request(method, params)
            }
            other => other,
        };
        if matches!(outcome, Err(AppServerErr::Timeout)) {
            io.transport.stop_child();
        }
        outcome
    };
    match result {
        Ok(value) => Ok(Served {
            outcome: Ok(value),
            served_by: io.served_by(),
        }),
        Err(AppServerErr::JsonRpc { code, message }) => Ok(Served {
            outcome: Err((code, message)),
            served_by: io.served_by(),
        }),
        Err(err) => Err(err),
    }
}

/// Read one newline-terminated frame within a per-frame wall-clock deadline and
/// `MAX_FRAME_BYTES`, checking `stopping` and the deadline on every chunk so
/// slow-trickle clients cannot extend the timeout past `io_timeout`.
fn read_client_line(
    reader: &mut BufReader<UnixStream>,
    stopping: &AtomicBool,
    io_timeout: Duration,
    buf: &mut Vec<u8>,
) -> bool {
    buf.clear();
    let deadline = Instant::now() + io_timeout;
    loop {
        if stopping.load(Ordering::SeqCst) {
            return false;
        }
        match reader.fill_buf() {
            Ok([]) => return false,
            Ok(available) => {
                let newline = available.iter().position(|&b| b == b'\n');
                let take = newline.map_or(available.len(), |idx| idx + 1);
                if buf.len().saturating_add(take) > MAX_FRAME_BYTES as usize {
                    return false;
                }
                buf.extend_from_slice(&available[..take]);
                reader.consume(take);
                if newline.is_some() {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                if Instant::now() >= deadline {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

/// Handle one client connection: a newline-framed JSON-RPC stream bounded by
/// `io_timeout` per frame and `MAX_FRAME_BYTES` per line. Allowlisted requests
/// (carrying an `id`) get a forwarded response; unlisted methods receive
/// `-32601` without `rimzServedBy`; notifications (`initialized` or anything
/// else without an `id`) are dropped without touching the child. Returns when
/// the client disconnects, times out, or exceeds the frame cap.
fn handle_client(
    stream: UnixStream,
    shared: &Mutex<ChildIo>,
    stopping: &AtomicBool,
    resolve_login: &dyn Fn() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr>,
    io_timeout: Duration,
) {
    if stopping.load(Ordering::SeqCst) {
        return;
    }
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    if read_half
        .set_read_timeout(Some(io_timeout.min(CLIENT_READ_SLICE)))
        .is_err()
        || stream.set_write_timeout(Some(io_timeout)).is_err()
    {
        return;
    }
    let mut writer = stream;
    let mut reader = BufReader::new(read_half);
    let mut buf = Vec::new();
    while read_client_line(&mut reader, stopping, io_timeout, &mut buf) {
        let Ok(request) = serde_json::from_slice::<Value>(&buf) else {
            continue;
        };
        // Swallow `initialized` and drop all other notifications without touching the child.
        let Some(id) = request.get("id").cloned() else {
            continue;
        };
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let frame = if !is_allowed_method(method) {
            rpc_err(id, -32601, format!("method not allowed: {method}"))
        } else {
            match serve_request(shared, stopping, resolve_login, method, params) {
                Ok(served) => {
                    let mut frame = match served.outcome {
                        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                        Err((code, message)) => rpc_err(id, code, message),
                    };
                    if let Some(served_by) = served.served_by {
                        served_by.insert_into(&mut frame);
                    }
                    frame
                }
                Err(err) => rpc_err(id, -32000, err.to_string()),
            }
        };
        if write_frame(&mut writer, &frame).is_err() {
            return;
        }
    }
}

/// The binary [`serve`] hosts, when codex is installed.
pub(in crate::agents) fn installed_bin() -> Option<PathBuf> {
    installed_codex_bin()
}

/// Run the broker: bring up the warm child, bind the per-session socket, and
/// serve clients until the pane closes or `should_stop` fires. Returns `Ok(())` when
/// `codex` is unavailable so the pane closes and enrichment cold-spawns instead.
pub(in crate::agents) fn serve(
    info: BrokerInfo<'_>,
    resolve_login: impl Fn() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr>
    + Send
    + Sync,
    should_stop: impl FnMut() -> bool,
) -> std::io::Result<()> {
    let socket_path = info.socket_path;
    let login = resolve_login().map_err(std::io::Error::other)?;
    let child = match spawn_and_handshake(
        &codex_bin(),
        login.key(),
        &login.env(&crate::agents::ambient_env()),
    ) {
        Ok(io) => io,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "codex app-server unavailable; enrichment will cold-spawn per datapoint",
            );
            return Ok(());
        }
    };

    // Unlink any stale socket (a previous broker that didn't clean up), then bind
    // and lock it down to the owner.
    crate::sock::validate_socket_path(socket_path).map_err(std::io::Error::other)?;
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    let listener = UnixListener::bind(socket_path)?;
    listener.set_nonblocking(true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    }
    let _guard = SocketGuard::new(socket_path.to_path_buf());
    tracing::info!(socket = %socket_path.display(), "codex app-server broker ready");

    // Paint the pane so it reads as a live daemon, not a black screen. Best-effort
    // presentation: a write failure must never interrupt serving.
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(render_banner(&info).as_bytes());
    let _ = stdout.flush();
    drop(stdout);

    serve_listener(
        listener,
        child,
        &resolve_login,
        should_stop,
        CLIENT_IO_TIMEOUT,
    )
}

fn serve_listener(
    listener: UnixListener,
    child: ChildIo,
    resolve_login: &(
         dyn Fn() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr> + Send + Sync
     ),
    mut should_stop: impl FnMut() -> bool,
    io_timeout: Duration,
) -> std::io::Result<()> {
    let stopping = AtomicBool::new(false);
    let shared = Mutex::new(child);
    let (tx, rx) = std::sync::mpsc::sync_channel::<UnixStream>(BROKER_QUEUE_CAP);
    let rx = Mutex::new(rx);
    std::thread::scope(|scope| -> std::io::Result<()> {
        for _ in 0..BROKER_WORKERS {
            std::thread::Builder::new()
                .name("codex-broker".into())
                .spawn_scoped(scope, || {
                    loop {
                        let next = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok(stream) = next else { break };
                        handle_client(stream, &shared, &stopping, resolve_login, io_timeout);
                    }
                })?;
        }
        while !should_stop() {
            match listener.accept() {
                Ok((stream, _)) => {
                    // BSD-derived systems hand the accepted socket the listener's
                    // non-blocking flag, and `handle_client` reads blocking.
                    if let Err(error) = stream.set_nonblocking(false) {
                        tracing::warn!(%error, "broker client socket setup failed");
                        continue;
                    }
                    if tx.try_send(stream).is_err() {
                        tracing::warn!("codex broker queue full; dropping client");
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    use nix::poll::{PollFd, PollFlags, poll};

                    let mut ready = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
                    match poll(&mut ready, 100_u16) {
                        Ok(_) | Err(nix::errno::Errno::EINTR) => {}
                        Err(error) => tracing::warn!(%error, "broker listener poll failed"),
                    }
                }
                Err(err) => tracing::warn!(error = %err, "broker accept failed"),
            }
        }
        stopping.store(true, Ordering::SeqCst);
        drop(listener);
        drop(tx);
        lock(&shared).transport.stop_child();
        Ok(())
    })
}

#[cfg(test)]
pub(super) fn serve_for_test(
    listener: UnixListener,
    program: &Path,
    login: &crate::agents::ProviderLogin,
    should_stop: impl FnMut() -> bool,
) -> std::io::Result<()> {
    let child = spawn_and_handshake(program, login.key(), &login.env(&BTreeMap::new()))
        .map_err(std::io::Error::other)?;
    let resolve = || Ok(login.clone());
    serve_listener(listener, child, &resolve, should_stop, CLIENT_IO_TIMEOUT)
}

#[cfg(test)]
pub(super) const TEST_BROKER_WORKERS: usize = BROKER_WORKERS;

#[cfg(test)]
mod tests;
