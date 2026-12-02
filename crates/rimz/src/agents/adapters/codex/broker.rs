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
mod tests {
    use super::*;

    const ECHO_HOME_STUB: &str = "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{\"home\":\"%s\"}}\\n' \"$request_id\" \"$CODEX_HOME\";; esac\ndone\n";
    const OK_STUB: &str = "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";; esac\ndone\n";

    fn write_stub(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join("codex");
        std::fs::write(&program, body).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        program
    }

    fn named_login(dir: &Path, name: &str, with_auth: bool) -> crate::agents::ProviderLogin {
        let home = dir.join(name);
        std::fs::create_dir_all(&home).unwrap();
        if with_auth {
            std::fs::write(home.join("auth.json"), "{}").unwrap();
        }
        crate::agents::ProviderLogin::named(
            crate::ids::AgentKind::new_unchecked("codex"),
            name.parse().unwrap(),
            home,
        )
        .unwrap()
    }

    fn removed_login() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr> {
        crate::agents::session_login(
            &crate::ids::AgentKind::new_unchecked("codex"),
            Some(&"removed".parse().unwrap()),
            &Default::default(),
        )
    }

    #[track_caller]
    fn send_recv(
        writer: &mut UnixStream,
        reader: &mut BufReader<UnixStream>,
        frame: &Value,
    ) -> Value {
        write_frame(writer, frame).unwrap();
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0, "broker closed");
        serde_json::from_str(&line).unwrap()
    }

    fn spawn_shared(program: &Path, login: &crate::agents::ProviderLogin) -> Mutex<ChildIo> {
        Mutex::new(spawn_and_handshake(program, login.key(), &login.env(&BTreeMap::new())).unwrap())
    }

    fn req(id: i64, method: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method})
    }

    fn with_client(
        shared: &Mutex<ChildIo>,
        stopping: &AtomicBool,
        resolve: &(
             dyn Fn() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr> + Sync
         ),
        timeout: Duration,
        run: impl FnOnce(&mut UnixStream, &mut BufReader<UnixStream>),
    ) {
        let (client, server) = UnixStream::pair().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| handle_client(server, shared, stopping, resolve, timeout));
            let mut writer = client.try_clone().unwrap();
            let mut reader = BufReader::new(client);
            run(&mut writer, &mut reader);
            drop(writer);
        });
    }

    #[test]
    fn the_next_request_respawns_under_the_resolved_login() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_stub(dir.path(), ECHO_HOME_STUB);
        let (work, next) = (
            named_login(dir.path(), "work", false),
            named_login(dir.path(), "spare", false),
        );
        let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
        let home_for = |resolve: &dyn Fn() -> _, method: &str| {
            serve_request(&shared, &stopping, resolve, method, Value::Null)
                .unwrap()
                .outcome
                .unwrap()["home"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let (work_home, next_home) = (
            work.home().unwrap().to_str().unwrap(),
            next.home().unwrap().to_str().unwrap(),
        );
        assert_eq!(home_for(&|| Ok(work.clone()), "initialize"), work_home);
        assert_eq!(home_for(&|| Ok(next.clone()), "initialize"), next_home);
        assert_eq!(
            home_for(&|| Ok(next.clone()), "account/rateLimits/read"),
            next_home
        );
        assert_eq!(
            home_for(&removed_login, "account/rateLimits/read"),
            next_home
        );
        lock(&shared).transport.stop_child();
        assert_eq!(home_for(&|| Ok(work.clone()), "initialize"), work_home);
        lock(&shared).transport.stop_child();
        assert_eq!(home_for(&removed_login, "initialize"), work_home);
        assert!(lock(&shared).transport.child_is_live().unwrap());
    }

    #[test]
    fn every_response_names_the_child_that_served_it() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_stub(dir.path(), OK_STUB);
        let (work, next) = (
            named_login(dir.path(), "work", true),
            named_login(dir.path(), "spare", true),
        );
        let identity = |login: &crate::agents::ProviderLogin| {
            let env = login.env(&BTreeMap::new());
            ServedBy::of(&env, oauth_usage::credentials_stamp(&env)).unwrap()
        };
        assert_ne!(identity(&work), identity(&next));
        let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
        let served_by = |resolve: &dyn Fn() -> _, method: &str| {
            serve_request(&shared, &stopping, resolve, method, Value::Null)
                .unwrap()
                .served_by
        };
        let (work_id, next_id) = (Some(identity(&work)), Some(identity(&next)));
        assert_eq!(served_by(&|| Ok(work.clone()), "initialize"), work_id);
        assert_eq!(
            served_by(&|| Ok(work.clone()), "account/rateLimits/read"),
            work_id
        );
        assert_eq!(served_by(&|| Ok(next.clone()), "initialize"), next_id);
        assert_eq!(
            served_by(&removed_login, "account/rateLimits/read"),
            next_id
        );
        assert_eq!(served_by(&removed_login, "initialize"), next_id);
        lock(&shared).transport.stop_child();
        assert_eq!(
            served_by(&|| Ok(work.clone()), "account/rateLimits/read"),
            work_id
        );
        lock(&shared).transport.stop_child();
        assert_eq!(
            served_by(&removed_login, "account/rateLimits/read"),
            work_id
        );
    }

    #[test]
    fn the_frame_carries_the_serving_identity_beside_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_stub(
            dir.path(),
            "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in\n*'\"initialize\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";;\n*'\"model/list\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"error\":{\"code\":-32600,\"message\":\"draining\"}}\\n' \"$request_id\";;\n*'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";;\nesac\ndone\n",
        );
        let work = named_login(dir.path(), "work", false);
        let expected_id = json!({
            "codexHome": work.home().unwrap().canonicalize().unwrap(),
            "authStamp": null
        });
        let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
        let resolve = || Ok(work.clone());
        with_client(
            &shared,
            &stopping,
            &resolve,
            Duration::from_secs(2),
            |w, r| {
                let ok = send_recv(w, r, &req(7, "account/rateLimits/read"));
                assert_eq!(ok["id"], 7);
                assert_eq!(ok["result"], json!({}));
                assert_eq!(ok["rimzServedBy"], expected_id);

                let child_err = send_recv(w, r, &req(8, "model/list"));
                assert_eq!(child_err["error"]["code"], -32600);
                assert_eq!(child_err["error"]["message"], "draining");
                assert_eq!(child_err["rimzServedBy"], expected_id);

                {
                    let mut io = lock(&shared);
                    io.program = dir.path().join("missing-codex");
                    io.transport.stop_child();
                }
                let transport_err = send_recv(w, r, &req(9, "account/rateLimits/read"));
                assert_eq!(transport_err["error"]["code"], -32000);
                assert!(transport_err.get("rimzServedBy").is_none());
            },
        );
    }

    #[test]
    fn allowlist_rejects_unlisted_methods_and_drops_notifications() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("seen.log");
        let program = write_stub(
            dir.path(),
            &format!(
                "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\nprintf '%s\\n' \"$line\" >> '{}'\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{{\"id\":%s,\"result\":{{}}}}\\n' \"$request_id\";; esac\ndone\n",
                log.display()
            ),
        );
        let work = named_login(dir.path(), "work", false);
        let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
        let resolve = || Ok(work.clone());
        with_client(
            &shared,
            &stopping,
            &resolve,
            Duration::from_secs(2),
            |w, r| {
                for forbidden in ["thread/resume", "turn/start", "account/read", ""] {
                    let reply = send_recv(w, r, &req(1, forbidden));
                    assert_eq!(reply["error"]["code"], -32601, "{forbidden}: {reply}");
                    assert!(reply.get("rimzServedBy").is_none(), "{forbidden}: {reply}");
                }
                for method in ["initialized", "turn/cancel"] {
                    write_frame(w, &json!({"jsonrpc": "2.0", "method": method})).unwrap();
                }
                assert_eq!(send_recv(w, r, &req(2, "thread/list"))["result"], json!({}));
            },
        );
        let seen = std::fs::read_to_string(&log).unwrap();
        for forbidden in ["thread/resume", "turn/start", "account/read", "turn/cancel"] {
            assert!(!seen.contains(forbidden), "child saw {forbidden}:\n{seen}");
        }
    }

    #[test]
    fn oversized_and_stalled_clients_disconnect() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_stub(dir.path(), OK_STUB);
        let work = named_login(dir.path(), "work", false);
        let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
        let resolve = || Ok(work.clone());

        with_client(
            &shared,
            &stopping,
            &resolve,
            Duration::from_secs(2),
            |w, r| {
                let mut huge = vec![b'x'; MAX_FRAME_BYTES as usize + 1];
                huge.push(b'\n');
                let _ = w.write_all(&huge);
                let _ = write_frame(w, &req(1, "initialize"));
                let mut line = String::new();
                assert_eq!(r.read_line(&mut line).unwrap(), 0, "got {line:?}");
            },
        );

        let (client, server) = UnixStream::pair().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                handle_client(
                    server,
                    &shared,
                    &stopping,
                    &resolve,
                    Duration::from_millis(60),
                );
                let _ = done_tx.send(());
            });
            let timed_out = done_rx.recv_timeout(Duration::from_millis(500)).is_ok();
            drop(client);
            assert!(
                timed_out,
                "stalled client did not disconnect within io_timeout"
            );
        });

        let (mut trickle_client, trickle_server) = UnixStream::pair().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let trickle_done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                handle_client(
                    trickle_server,
                    &shared,
                    &stopping,
                    &resolve,
                    Duration::from_millis(80),
                );
                let _ = done_tx.send(());
            });
            scope.spawn(|| {
                while !trickle_done.load(Ordering::Relaxed) {
                    if trickle_client.write_all(b" ").is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
            });
            let timed_out = done_rx.recv_timeout(Duration::from_millis(450)).is_ok();
            trickle_done.store(true, Ordering::Relaxed);
            assert!(
                timed_out,
                "trickling client held worker past per-frame wall-clock deadline"
            );
        });
    }

    #[test]
    fn admission_cap_drops_overflow_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_stub(dir.path(), OK_STUB);
        let work = named_login(dir.path(), "work", false);
        let sock = dir.path().join("broker.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        let child = spawn_and_handshake(&program, work.key(), &work.env(&BTreeMap::new())).unwrap();
        let stop = AtomicBool::new(false);
        let resolve = || Ok(work.clone());
        struct StopOnDrop<'a>(&'a AtomicBool);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                serve_listener(
                    listener,
                    child,
                    &resolve,
                    || stop.load(Ordering::SeqCst),
                    Duration::from_secs(30),
                )
            });
            let _stop_guard = StopOnDrop(&stop);
            let mut active: Vec<_> = (0..BROKER_WORKERS)
                .map(|_| {
                    let mut stream = UnixStream::connect(&sock).unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    assert_eq!(
                        send_recv(&mut stream, &mut reader, &req(1, "initialize"))["id"],
                        1
                    );
                    (stream, reader)
                })
                .collect();
            let mut queued: Vec<_> = (0..BROKER_QUEUE_CAP)
                .map(|_| UnixStream::connect(&sock).unwrap())
                .collect();
            let mut overflow: Vec<_> = (0..4)
                .map(|_| UnixStream::connect(&sock).unwrap())
                .collect();
            for probe in &mut overflow {
                probe
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut byte = [0u8; 1];
                assert_eq!(
                    std::io::Read::read(probe, &mut byte).unwrap(),
                    0,
                    "overflow client past BROKER_WORKERS + BROKER_QUEUE_CAP must be dropped"
                );
            }
            // Drain the FIFO accept queue through its tail socket before
            // opening `fresh`, so `serve_listener` cannot see closed queued
            // sockets still filling all `BROKER_QUEUE_CAP` slots.
            let mut tail = queued.pop().unwrap();
            queued.clear();
            overflow.clear();
            active.clear();
            let mut tail_reader = BufReader::new(tail.try_clone().unwrap());
            assert_eq!(
                send_recv(&mut tail, &mut tail_reader, &req(2, "initialize"))["result"],
                json!({})
            );
            drop((tail, tail_reader));
            let mut fresh = UnixStream::connect(&sock).unwrap();
            let mut reader = BufReader::new(fresh.try_clone().unwrap());
            assert_eq!(
                send_recv(&mut fresh, &mut reader, &req(3, "initialize"))["result"],
                json!({})
            );
            drop((fresh, reader));
            drop(_stop_guard);
            server.join().unwrap().unwrap();
        });
    }

    #[test]
    fn request_timeout_stops_wedged_child_and_respawns_next_request() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("wedged-once");
        let program = write_stub(
            dir.path(),
            &format!(
                "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in\n*'\"initialize\"'*) request_id=$((request_id + 1)); printf '{{\"id\":%s,\"result\":{{\"pid\":%s}}}}\\n' \"$request_id\" \"$$\";;\n*'\"id\"'*) request_id=$((request_id + 1)); if [ ! -f '{}' ]; then : > '{}'; exec sleep 347; else printf '{{\"id\":%s,\"result\":{{\"pid\":%s}}}}\\n' \"$request_id\" \"$$\"; fi;;\nesac\ndone\n",
                marker.display(),
                marker.display()
            ),
        );
        let work = named_login(dir.path(), "work", false);
        let (shared, stopping) = (spawn_shared(&program, &work), AtomicBool::new(false));
        lock(&shared).request_deadline = Duration::from_millis(150);
        let call = |method| {
            serve_request(
                &shared,
                &stopping,
                &|| Ok(work.clone()),
                method,
                Value::Null,
            )
        };
        let first_pid = call("initialize").unwrap().outcome.unwrap()["pid"]
            .as_u64()
            .unwrap();
        let err = call("account/rateLimits/read");
        assert!(matches!(err, Err(AppServerErr::Timeout)), "{err:?}");
        assert!(!lock(&shared).transport.child_is_live().unwrap());
        let recovered = call("account/rateLimits/read").expect("next request should respawn");
        assert_ne!(
            recovered.outcome.unwrap()["pid"].as_u64().unwrap(),
            first_pid
        );
    }

    #[test]
    fn initialize_reports_a_failed_respawn_instead_of_cached_success() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_stub(dir.path(), OK_STUB);
        let next = crate::agents::ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked(
            "codex",
        ));
        let (shared, stopping) = (spawn_shared(&program, &next), AtomicBool::new(false));
        lock(&shared).program = dir.path().join("missing-codex");
        assert!(
            lock(&shared)
                .respawn(next.key(), &next.env(&BTreeMap::new()))
                .is_err()
        );
        assert!(matches!(
            serve_request(
                &shared,
                &stopping,
                &|| Ok(next.clone()),
                "initialize",
                Value::Null
            ),
            Err(AppServerErr::Spawn(_))
        ));
    }

    #[test]
    fn render_banner_clears_screen_then_shows_session_socket_and_status() {
        let with_session = render_banner(&BrokerInfo {
            session: Some("query-engine"),
            socket_path: Path::new("/run/user/1000/rimz/ws/codex-app-server.sock"),
        });
        assert!(
            with_session.starts_with("\x1b[2J\x1b[H"),
            "{with_session:?}"
        );
        assert!(with_session.contains("query-engine"), "{with_session:?}");
        assert!(
            with_session.contains("codex-app-server.sock"),
            "{with_session:?}"
        );
        assert!(with_session.contains("ready"), "{with_session:?}");

        let no_session = render_banner(&BrokerInfo {
            session: None,
            socket_path: Path::new("/run/x/codex-app-server.sock"),
        });
        assert!(!no_session.contains("session:"), "{no_session:?}");
        assert!(
            no_session.contains("codex-app-server.sock"),
            "{no_session:?}"
        );
    }
}
