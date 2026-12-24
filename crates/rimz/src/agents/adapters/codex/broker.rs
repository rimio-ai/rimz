use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::app_server::{
    AppServerErr, FramedTransport, JsonRpcTransport, MAX_FRAME_BYTES, ServedBy, codex_bin,
    initialize, write_frame,
};
use super::oauth_usage;
use crate::agents::capabilities::LaunchCapability;
use crate::sock::SocketGuard;

const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(6);

const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
const BROKER_WORKERS: usize = 4;
const BROKER_QUEUE_CAP: usize = 16;
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(5);
const CLIENT_READ_SLICE: Duration = Duration::from_millis(200);

const CLEAR_SCREEN: &str = "\x1b[2J\x1b[H";

fn render_banner(session: Option<&str>, socket_path: &Path) -> String {
    let session_line = session.map_or_else(String::new, |session| format!("session: {session}\n"));
    format!(
        "{CLEAR_SCREEN}rimz · codex app-server broker\n{session_line}socket : {}\nstatus : ready · serving Codex enrichment\n",
        socket_path.display(),
    )
}

struct ChildIo {
    program: PathBuf,
    login_key: crate::ids::LoginKey,
    login_env: BTreeMap<String, String>,
    served_by: Option<ServedBy>,
    transport: FramedTransport,
    init_result: Value,
    auth_stamp: Option<u64>,
    request_deadline: Duration,
}

impl ChildIo {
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
}

fn spawn_and_handshake(
    program: &Path,
    login_key: crate::ids::LoginKey,
    login_env: &BTreeMap<String, String>,
) -> Result<ChildIo, AppServerErr> {
    let mut child_env = login_env.clone();
    if let Some(home) = super::CodexAdapter
        .config_home(login_env)
        .and_then(|home| home.canonicalize().ok())
        .and_then(|home| home.to_str().map(str::to_owned))
    {
        child_env.insert("CODEX_HOME".to_owned(), home);
    }
    let mut transport = FramedTransport::spawn(program, HANDSHAKE_DEADLINE, &child_env)?;
    let auth_stamp = oauth_usage::credentials_stamp(&child_env);
    let served_by = ServedBy::of(&child_env, auth_stamp);
    let init_result = initialize(&mut transport, None)?;
    Ok(ChildIo {
        program: program.to_owned(),
        login_key,
        login_env: login_env.clone(),
        served_by,
        transport,
        init_result,
        auth_stamp,
        request_deadline: REQUEST_DEADLINE,
    })
}

#[derive(Debug)]
struct Served {
    outcome: Result<Value, (i64, String)>,
    served_by: Option<ServedBy>,
}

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
            || io.served_by != ServedBy::of(login_env, auth_stamp)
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
            served_by: io.served_by.clone(),
        }),
        Err(AppServerErr::JsonRpc { code, message }) => Ok(Served {
            outcome: Err((code, message)),
            served_by: io.served_by.clone(),
        }),
        Err(err) => Err(err),
    }
}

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

pub(in crate::agents) fn serve(
    session: Option<&str>,
    socket_path: &Path,
    resolve_login: impl Fn() -> Result<crate::agents::ProviderLogin, crate::agents::RoomLoginErr>
    + Send
    + Sync,
    should_stop: impl FnMut() -> bool,
) -> std::io::Result<()> {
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

    crate::sock::validate_socket_path(socket_path).map_err(std::io::Error::other)?;
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    let listener = UnixListener::bind(socket_path)?;
    listener.set_nonblocking(true)?;
    let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    let _guard = SocketGuard::new(socket_path.to_path_buf());
    tracing::info!(socket = %socket_path.display(), "codex app-server broker ready");

    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(render_banner(session, socket_path).as_bytes());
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
