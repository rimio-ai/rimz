//! JSON-RPC transport for the Codex app-server.
//!
//! This module owns binary/home resolution, process/socket framing, WebSocket
//! daemon transport, request round trips, notifications, and the shared frame
//! helpers used by the broker and read-only app-server client.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::error::ProtocolError;
use tungstenite::handshake::{HandshakeError, client::ClientHandshake};
use tungstenite::{Message, WebSocket};

use crate::agents::adapters::codex::{CodexAdapter, oauth_usage};
use crate::agents::capabilities::LaunchCapability;

/// Names the `codex` binary for every codex process RimZ starts on its own
/// behalf: the app-server (broker and cold spawn) and `login status`. Set and
/// non-empty, codex counts as installed only when the value names an executable
/// file, so tests point it at a stub or at a missing path. Unset or empty, the
/// binary is the first `codex` on `PATH`. Agent launch does not read it.
const CODEX_BIN_ENV: &str = "RIMZ_CODEX_BIN";
pub(in crate::agents::adapters::codex) const MAX_FRAME_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(in crate::agents::adapters::codex) enum AppServerErr {
    #[error("spawning codex app-server: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("codex app-server io: {0}")]
    Io(#[source] std::io::Error),
    #[error("codex app-server timed out")]
    Timeout,
    #[error("codex app-server protocol error: {0}")]
    Protocol(String),
    #[error("codex app-server returned error {code}: {message}")]
    JsonRpc { code: i64, message: String },
    #[error("codex app-server stream closed before responding")]
    Closed,
    #[error("codex app-server broker did not confirm it serves the login")]
    Unconfirmed,
    #[error("{attempt}: {source}")]
    Attempt {
        attempt: &'static str,
        #[source]
        source: Box<AppServerErr>,
    },
}

/// Top-level member a broker adds on every child-produced response frame
/// (result or error), naming the child that produced it.
const SERVED_BY_MEMBER: &str = "rimzServedBy";

/// The identity of a Codex app-server child: the canonical provider home it
/// reads and the mtime of that home's `auth.json`. The home selects the account;
/// the stamp catches credentials rewritten under the same home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::agents::adapters::codex) struct ServedBy {
    codex_home: PathBuf,
    auth_stamp: Option<u64>,
}

impl ServedBy {
    /// `None` when the login has no home or the home cannot be canonicalized.
    pub(in crate::agents::adapters::codex) fn of(
        login_env: &BTreeMap<String, String>,
        auth_stamp: Option<u64>,
    ) -> Option<Self> {
        Some(Self {
            codex_home: CodexAdapter.config_home(login_env)?.canonicalize().ok()?,
            auth_stamp,
        })
    }

    /// The identity a client expects of a child serving `login_env`.
    pub(in crate::agents::adapters::codex) fn expected(
        login_env: &BTreeMap<String, String>,
    ) -> Option<Self> {
        Self::of(login_env, oauth_usage::credentials_stamp(login_env))
    }

    /// The member's identity on a response frame. A missing or malformed member
    /// is `None`; `authStamp` must be present, and `null` equals only `null`.
    fn from_frame(frame: &Value) -> Option<Self> {
        let member = frame.get(SERVED_BY_MEMBER)?;
        let auth_stamp = match member.get("authStamp")? {
            Value::Null => None,
            stamp => Some(stamp.as_u64()?),
        };
        Some(Self {
            codex_home: PathBuf::from(member.get("codexHome")?.as_str()?),
            auth_stamp,
        })
    }

    pub(in crate::agents::adapters::codex) fn insert_into(&self, frame: &mut Value) {
        frame[SERVED_BY_MEMBER] =
            json!({"codexHome": self.codex_home.to_str(), "authStamp": self.auth_stamp});
    }
}

/// One JSON-RPC round-trip surface. The production impl spawns `codex
/// app-server`; tests feed canned responses so the mapping is exercised without
/// a process.
pub(in crate::agents::adapters::codex) trait JsonRpcTransport {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, AppServerErr>;
    fn notify_frame(&mut self, frame: &Value) -> Result<(), AppServerErr>;
}

pub(in crate::agents::adapters::codex) fn initialize(
    transport: &mut impl JsonRpcTransport,
    ack_params: Option<Value>,
) -> Result<Value, AppServerErr> {
    let result = transport.request(
        "initialize",
        json!({"clientInfo": {"name": "rimz", "version": env!("CARGO_PKG_VERSION")}}),
    )?;
    let mut acknowledgement = json!({"jsonrpc": "2.0", "method": "initialized"});
    if let Some(params) = ack_params {
        acknowledgement["params"] = params;
    }
    transport.notify_frame(&acknowledgement)?;
    Ok(result)
}

/// Resolve the `codex` binary: explicit override, then `PATH`, then the bare
/// name (which `Command` resolves against `PATH` at spawn). Shared with the
/// broker ([`crate::agents::adapters::codex::broker`]) and the `login status`
/// probe so all three resolve the same binary.
pub(in crate::agents::adapters::codex) fn codex_bin() -> PathBuf {
    #[cfg(test)]
    if crate::proc::replay::is_active() {
        return PathBuf::from("codex");
    }
    codex_bin_from(crate::utils::env::var_os(CODEX_BIN_ENV))
}

fn codex_bin_from(configured: Option<OsString>) -> PathBuf {
    match configured.filter(|raw| !raw.is_empty()) {
        Some(raw) => PathBuf::from(raw),
        None => crate::utils::env::which("codex").unwrap_or_else(|_| PathBuf::from("codex")),
    }
}

/// The binary `codex_bin` resolves, when it names an executable file. `None`
/// is "codex is not installed": the room opens no broker pane.
pub(in crate::agents) fn installed_codex_bin() -> Option<PathBuf> {
    installed_codex_bin_from(crate::utils::env::var_os(CODEX_BIN_ENV))
}

fn installed_codex_bin_from(configured: Option<OsString>) -> Option<PathBuf> {
    let named = configured
        .filter(|raw| !raw.is_empty())
        .unwrap_or_else(|| "codex".into());
    crate::utils::env::which(named).ok()
}

/// Drain bounded newline frames, forwarding only responses so notifications
/// cannot accumulate between requests.
fn spawn_frame_reader<R: BufRead + Send + 'static>(reader: R) -> Receiver<Value> {
    // Sequential requests normally leave at most one response pending; bound
    // late responses from timed-out requests as well.
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    std::thread::spawn(move || {
        let mut reader = reader;
        let mut line = String::new();
        loop {
            line.clear();
            let mut limited = std::io::Read::take(&mut reader, MAX_FRAME_BYTES + 1);
            let Ok(read) = limited.read_line(&mut line) else {
                break;
            };
            if read as u64 > MAX_FRAME_BYTES || !line.ends_with('\n') {
                break;
            }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("id").is_none() || value.get("method").is_some() {
                continue;
            }
            if tx.send(value).is_err() {
                break;
            }
        }
    });
    rx
}

/// Write one newline-framed JSON-RPC frame and flush.
pub(in crate::agents::adapters::codex) fn write_frame(
    writer: &mut dyn Write,
    frame: &Value,
) -> Result<(), AppServerErr> {
    let mut bytes =
        serde_json::to_vec(frame).map_err(|err| AppServerErr::Protocol(err.to_string()))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).map_err(AppServerErr::Io)?;
    writer.flush().map_err(AppServerErr::Io)
}

fn remaining_budget(deadline: Instant) -> Result<Duration, AppServerErr> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(AppServerErr::Timeout)
}

/// Wait for the response frame matching `id`, skipping late responses until
/// `deadline`. With an `expected` identity, every response frame — success or
/// error — must name it, else the read fails as [`AppServerErr::Unconfirmed`].
fn recv_response(
    rx: &Receiver<Value>,
    deadline: Instant,
    id: i64,
    expected: Option<&ServedBy>,
) -> Result<Value, AppServerErr> {
    loop {
        let value = rx
            .recv_timeout(remaining_budget(deadline)?)
            .map_err(|err| match err {
                RecvTimeoutError::Timeout => AppServerErr::Timeout,
                RecvTimeoutError::Disconnected => AppServerErr::Closed,
            })?;
        let Some(response) = response_for(&value, id) else {
            continue;
        };
        let confirmed =
            expected.is_none_or(|expected| ServedBy::from_frame(&value).as_ref() == Some(expected));
        return if confirmed {
            response
        } else {
            Err(AppServerErr::Unconfirmed)
        };
    }
}

fn response_for(value: &Value, id: i64) -> Option<Result<Value, AppServerErr>> {
    if value.get("id").and_then(Value::as_i64) != Some(id) {
        return None;
    }
    if let Some(err) = value.get("error") {
        return Some(Err(AppServerErr::JsonRpc {
            code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        }));
    }
    Some(Ok(value.get("result").cloned().unwrap_or(Value::Null)))
}

fn encode_frame(frame: &Value) -> Result<String, AppServerErr> {
    serde_json::to_string(frame).map_err(|err| AppServerErr::Protocol(err.to_string()))
}

fn map_ws_err(err: tungstenite::Error) -> AppServerErr {
    match err {
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            AppServerErr::Closed
        }
        tungstenite::Error::Io(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            AppServerErr::Timeout
        }
        tungstenite::Error::Io(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::InvalidInput
                    | std::io::ErrorKind::UnexpectedEof
            ) =>
        {
            AppServerErr::Closed
        }
        tungstenite::Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
            AppServerErr::Closed
        }
        tungstenite::Error::Io(err) => AppServerErr::Io(err),
        err => AppServerErr::Protocol(err.to_string()),
    }
}

fn map_ws_handshake_err(err: HandshakeError<ClientHandshake<UnixStream>>) -> AppServerErr {
    match err {
        HandshakeError::Failure(err) => map_ws_err(err),
        HandshakeError::Interrupted(_) => AppServerErr::Timeout,
    }
}

enum FramedWriter {
    Pipe(std::process::ChildStdin),
    Socket(UnixStream),
}

impl Write for FramedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Pipe(stdin) => stdin.write(buf),
            Self::Socket(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Pipe(stdin) => stdin.flush(),
            Self::Socket(stream) => stream.flush(),
        }
    }
}

/// Newline-framed JSON-RPC over one byte stream, with a reader thread draining
/// frames so each request can wait with its remaining deadline. Backs two
/// sources: a spawned `codex` child (cold-spawn) and a [`UnixStream`] to the
/// per-session broker ([`crate::agents::adapters::codex::broker`]). Only the
/// child case owns a process to reap.
pub(in crate::agents::adapters::codex) struct FramedTransport {
    writer: FramedWriter,
    rx: Receiver<Value>,
    next_id: i64,
    deadline: Instant,
    /// The identity every response frame (result or error) must name; set for a
    /// broker connection only.
    expected: Option<ServedBy>,
    /// `Some` when we spawned a `codex` child — killed and reaped on drop. `None`
    /// for a unix-socket connection (`Drop` calls `shutdown(Both)` so the broker
    /// worker and cloned reader thread see immediate EOF).
    child: Option<Child>,
}

fn app_server_command(bin: &Path, login_env: &BTreeMap<String, String>) -> Command {
    let mut command = crate::child_process::command(bin);
    command.arg("app-server");
    crate::agents::adapters::codex::forward_login_env(&mut command, login_env);
    command
}

/// Open the socket within `total`. A full listen backlog blocks a plain
/// `UnixStream::connect` past any budget, and Linux bounds that wait by the send
/// timeout set before connecting.
#[cfg(target_os = "linux")]
fn connect_stream(path: &Path, total: Duration) -> Result<UnixStream, AppServerErr> {
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket};
    use std::os::fd::AsRawFd;

    if total.is_zero() {
        return Err(AppServerErr::Timeout);
    }
    let socket = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_CLOEXEC,
        None,
    )
    .map_err(|error| AppServerErr::Io(error.into()))?;
    let stream = UnixStream::from(socket);
    stream
        .set_write_timeout(Some(total))
        .map_err(AppServerErr::Io)?;
    let address = UnixAddr::new(path).map_err(|error| AppServerErr::Io(error.into()))?;
    connect(stream.as_raw_fd(), &address).map_err(|error| match error {
        nix::errno::Errno::EAGAIN | nix::errno::Errno::EINPROGRESS => AppServerErr::Timeout,
        other => AppServerErr::Io(other.into()),
    })?;
    Ok(stream)
}

#[cfg(not(target_os = "linux"))]
fn connect_stream(path: &Path, total: Duration) -> Result<UnixStream, AppServerErr> {
    if total.is_zero() {
        return Err(AppServerErr::Timeout);
    }
    UnixStream::connect(path).map_err(AppServerErr::Io)
}

impl FramedTransport {
    /// Spawn `bin app-server`, giving the handshake +
    /// reads `total` wall-clock.
    pub(in crate::agents::adapters::codex) fn spawn(
        bin: &Path,
        total: Duration,
        login_env: &BTreeMap<String, String>,
    ) -> Result<Self, AppServerErr> {
        let deadline = Instant::now() + total;
        crate::proc::testkit::count_spawn();
        let mut child = app_server_command(bin, login_env)
            // Mark this as a RimZ-internal enrichment server so the lifecycle
            // hooks it fires on startup no-op instead of spawning another
            // `refresh-context` (which would cold-spawn another app-server …).
            .env(crate::agents::adapters::codex::ENV_INTERNAL_APP_SERVER, "1")
            // stdin/stdout are the JSON-RPC channel; stderr is diagnostics we
            // never want — null it (the fresh-stdio invariant for helpers).
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(AppServerErr::Spawn)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppServerErr::Protocol("app-server stdin unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppServerErr::Protocol("app-server stdout unavailable".to_owned()))?;
        let rx = spawn_frame_reader(BufReader::new(stdout));
        Ok(Self {
            writer: FramedWriter::Pipe(stdin),
            rx,
            next_id: 1,
            deadline,
            expected: None,
            child: Some(child),
        })
    }

    pub(in crate::agents::adapters::codex) fn set_deadline(&mut self, total: Duration) {
        self.deadline = Instant::now() + total;
    }

    pub(in crate::agents::adapters::codex) fn stop_child(&mut self) {
        // Kill+reap a spawned child so no wedged server lingers. A unix-socket
        // connection has no child; `Drop` shuts the socket down in both directions.
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub(in crate::agents::adapters::codex) fn child_is_live(
        &mut self,
    ) -> Result<bool, AppServerErr> {
        match self.child.as_mut() {
            Some(child) => Ok(child.try_wait().map_err(AppServerErr::Io)?.is_none()),
            None => Ok(false),
        }
    }

    /// Connect to the per-session broker socket at `path`, giving the handshake +
    /// reads `total` wall-clock. The broker is warm, so this is the fast path.
    /// Every response frame must name `expected`, else the request fails as
    /// [`AppServerErr::Unconfirmed`].
    pub(super) fn connect(
        path: &Path,
        total: Duration,
        expected: ServedBy,
    ) -> Result<Self, AppServerErr> {
        let deadline = Instant::now() + total;
        let stream = connect_stream(path, total)?;
        let reader = stream.try_clone().map_err(AppServerErr::Io)?;
        let rx = spawn_frame_reader(BufReader::new(reader));
        Ok(Self {
            writer: FramedWriter::Socket(stream),
            rx,
            next_id: 1,
            deadline,
            expected: Some(expected),
            child: None,
        })
    }
}

impl JsonRpcTransport for FramedTransport {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, AppServerErr> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(
            &mut self.writer,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )?;
        recv_response(&self.rx, self.deadline, id, self.expected.as_ref())
    }

    fn notify_frame(&mut self, frame: &Value) -> Result<(), AppServerErr> {
        write_frame(&mut self.writer, frame)
    }
}

/// WebSocket-framed JSON-RPC over the per-user Codex daemon's unix-domain
/// control socket.
pub(in crate::agents::adapters::codex) struct WsTransport {
    ws: WebSocket<UnixStream>,
    next_id: i64,
    deadline: Instant,
}

impl WsTransport {
    pub(super) fn connect(path: &Path, total: Duration) -> Result<Self, AppServerErr> {
        let started = Instant::now();
        let stream = connect_stream(path, total)?;
        Self::from_stream(stream, total.saturating_sub(started.elapsed()))
    }

    fn from_stream(stream: UnixStream, total: Duration) -> Result<Self, AppServerErr> {
        if total.is_zero() {
            return Err(AppServerErr::Timeout);
        }
        let deadline = Instant::now() + total;
        stream
            .set_read_timeout(Some(total))
            .map_err(AppServerErr::Io)?;
        stream
            .set_write_timeout(Some(total))
            .map_err(AppServerErr::Io)?;
        let (ws, _response) =
            tungstenite::client("ws://localhost/", stream).map_err(map_ws_handshake_err)?;
        Ok(Self {
            ws,
            next_id: 1,
            deadline,
        })
    }

    fn send_value(&mut self, value: &Value) -> Result<(), AppServerErr> {
        self.ws
            .get_ref()
            .set_write_timeout(Some(remaining_budget(self.deadline)?))
            .map_err(AppServerErr::Io)?;
        self.ws
            .send(Message::Text(encode_frame(value)?.into()))
            .map_err(map_ws_err)
    }
}

impl JsonRpcTransport for WsTransport {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, AppServerErr> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_value(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            self.ws
                .get_ref()
                .set_read_timeout(Some(remaining_budget(self.deadline)?))
                .map_err(AppServerErr::Io)?;
            match self.ws.read().map_err(map_ws_err)? {
                Message::Text(text) => {
                    let Ok(value) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if let Some(response) = response_for(&value, id) {
                        return response;
                    }
                }
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(_) => return Err(AppServerErr::Closed),
            }
        }
    }

    fn notify_frame(&mut self, frame: &Value) -> Result<(), AppServerErr> {
        self.send_value(frame)
    }
}

impl Drop for FramedTransport {
    fn drop(&mut self) {
        if let FramedWriter::Socket(stream) = &self.writer {
            // Wake both the broker worker and the detached frame-reader thread
            // with immediate EOF so a finished client never holds a worker slot.
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.stop_child();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn frame_reader_keeps_only_responses() {
        let mut input = "{\"method\":\"notice\"}\n".repeat(1000);
        input.push_str("{\"id\":9,\"method\":\"server-request\"}\nnot JSON\n");
        input.push_str("{\"id\":1,\"result\":\"ok\"}\n");
        let frames: Vec<_> = spawn_frame_reader(std::io::Cursor::new(input))
            .into_iter()
            .collect();
        assert_eq!(frames.len(), 1);
        assert_eq!(
            serde_json::to_value(frames).unwrap(),
            json!([{ "id": 1, "result": "ok" }])
        );
    }

    #[test]
    fn frame_reader_closes_on_an_oversized_line() {
        let mut input = "x".repeat(MAX_FRAME_BYTES as usize + 1);
        input.push_str("\n{\"id\":1,\"result\":\"ok\"}\n");
        let rx = spawn_frame_reader(std::io::Cursor::new(input));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn frame_reader_closes_on_an_unterminated_line() {
        let rx = spawn_frame_reader(std::io::Cursor::new("{\"id\":1,\"result\":\"ok\"}"));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected)
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_socket_backlog_is_bounded_by_the_open_budget() {
        use nix::sys::socket::{
            AddressFamily, Backlog, SockFlag, SockType, UnixAddr, bind, listen, socket,
        };
        use std::os::fd::AsRawFd;

        for websocket in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("full.sock");
            let socket = socket(
                AddressFamily::Unix,
                SockType::Stream,
                SockFlag::SOCK_CLOEXEC,
                None,
            )
            .unwrap();
            bind(socket.as_raw_fd(), &UnixAddr::new(&path).unwrap()).unwrap();
            listen(&socket, Backlog::new(0).unwrap()).unwrap();
            let listener = std::os::unix::net::UnixListener::from(socket);
            let _queued = UnixStream::connect(&path).unwrap();
            let release = thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                let _ = listener.accept();
            });
            let started = Instant::now();
            let result = if websocket {
                WsTransport::connect(&path, Duration::from_millis(30)).map(|_| ())
            } else {
                FramedTransport::connect(
                    &path,
                    Duration::from_millis(30),
                    ServedBy::of(
                        &BTreeMap::from([("CODEX_HOME".to_owned(), "/".to_owned())]),
                        None,
                    )
                    .unwrap(),
                )
                .map(|_| ())
            };
            let elapsed = started.elapsed();
            release.join().unwrap();
            assert!(matches!(result, Err(AppServerErr::Timeout)), "{result:?}");
            assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
        }
    }

    #[test]
    fn the_override_decides_both_the_binary_and_whether_codex_is_installed() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-codex");
        assert_eq!(codex_bin_from(Some(missing.clone().into())), missing);
        assert_eq!(installed_codex_bin_from(Some(missing.into())), None);

        let present = dir.path().join("codex-stub");
        std::fs::write(&present, "#!/bin/sh\n").unwrap();
        assert_eq!(installed_codex_bin_from(Some(present.clone().into())), None);
        std::fs::set_permissions(&present, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(codex_bin_from(Some(present.clone().into())), present);
        assert_eq!(
            installed_codex_bin_from(Some(present.clone().into())),
            Some(present)
        );
    }

    #[test]
    fn cold_app_server_spawn_attempt_is_counted() {
        let dir = tempfile::tempdir().unwrap();
        let before = crate::proc::testkit::spawn_count();
        let result = FramedTransport::spawn(
            &dir.path().join("missing-codex"),
            Duration::from_secs(1),
            &BTreeMap::new(),
        );
        assert!(matches!(result, Err(AppServerErr::Spawn(_))));
        assert_eq!(crate::proc::testkit::spawn_count() - before, 1);
    }

    #[test]
    fn the_app_server_runs_under_the_account_and_its_database_home() {
        let login_env = BTreeMap::from([
            ("CODEX_HOME".to_owned(), "/srv/work".to_owned()),
            ("CODEX_SQLITE_HOME".to_owned(), "/home/u/.codex".to_owned()),
            ("HOME".to_owned(), "/home/u".to_owned()),
        ]);
        let command = app_server_command(Path::new("codex"), &login_env);
        let envs: Vec<_> = command
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.and_then(|v| v.to_str())))
            .collect();
        assert_eq!(
            envs,
            [
                ("CODEX_HOME", Some("/srv/work")),
                ("CODEX_SQLITE_HOME", Some("/home/u/.codex")),
                ("HOME", Some("/home/u")),
            ]
        );
        let cleared = app_server_command(
            Path::new("codex"),
            &BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]),
        );
        let cleared_envs: Vec<_> = cleared
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.and_then(|v| v.to_str())))
            .collect();
        assert_eq!(
            cleared_envs,
            [
                ("CODEX_HOME", None),
                ("CODEX_SQLITE_HOME", None),
                ("HOME", Some("/home/u")),
            ]
        );
    }

    #[test]
    fn ws_transport_round_trips_and_skips_non_matching_frames() {
        let (client, server) = UnixStream::pair().unwrap();
        let handle = thread::spawn(move || {
            let mut server = tungstenite::accept(server).unwrap();
            let request = server.read().unwrap();
            let request: Value = serde_json::from_str(request.to_text().unwrap()).unwrap();
            assert_eq!(request["method"], "ping");
            let id = request["id"].as_i64().unwrap();
            server
                .send(Message::Text(
                    json!({"jsonrpc": "2.0", "method": "notice", "params": {}})
                        .to_string()
                        .into(),
                ))
                .unwrap();
            server
                .send(Message::Text(
                    json!({"jsonrpc": "2.0", "id": id + 1, "result": "wrong"})
                        .to_string()
                        .into(),
                ))
                .unwrap();
            server
                .send(Message::Text(
                    json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}})
                        .to_string()
                        .into(),
                ))
                .unwrap();
            let notification = server.read().unwrap();
            let notification: Value =
                serde_json::from_str(notification.to_text().unwrap()).unwrap();
            assert_eq!(notification["method"], "initialized");
            assert!(notification.get("id").is_none());
        });

        let mut transport = WsTransport::from_stream(client, Duration::from_secs(1)).unwrap();
        assert_eq!(
            transport.request("ping", json!({})).unwrap(),
            json!({"ok": true})
        );
        transport
            .notify_frame(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}))
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn ws_transport_handshake_timeout_maps_to_timeout() {
        use std::io::Read;

        let (client, mut server) = UnixStream::pair().unwrap();
        // The stalled server holds its end open until the client returns, so a
        // timeout that fires late on a loaded machine still sees a silent peer
        // rather than a hang-up.
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let mut buf = [0u8; 512];
            let _ = server.read(&mut buf);
            let _ = done_rx.recv();
        });

        let result = WsTransport::from_stream(client, Duration::from_millis(20));
        let _ = done_tx.send(());
        let err = match result {
            Ok(_) => panic!("stalled handshake unexpectedly succeeded"),
            Err(err) => err,
        };
        assert!(matches!(err, AppServerErr::Timeout));
        handle.join().unwrap();
    }

    #[test]
    fn ws_transport_timeout_maps_to_timeout() {
        let (client, server) = UnixStream::pair().unwrap();
        let handle = thread::spawn(move || {
            let mut server = tungstenite::accept(server).unwrap();
            let _ = server.read().unwrap();
            thread::sleep(Duration::from_millis(80));
        });
        let mut transport = WsTransport::from_stream(client, Duration::from_secs(1)).unwrap();
        let response_timeout = Duration::from_millis(20);
        transport
            .ws
            .get_mut()
            .set_read_timeout(Some(response_timeout))
            .unwrap();
        transport.deadline = Instant::now() + response_timeout;

        let err = transport.request("slow", Value::Null).unwrap_err();
        assert!(matches!(err, AppServerErr::Timeout));
        handle.join().unwrap();
    }

    #[test]
    fn ws_transport_close_maps_to_closed() {
        let (client, server) = UnixStream::pair().unwrap();
        let handle = thread::spawn(move || {
            let mut server = tungstenite::accept(server).unwrap();
            let _ = server.read().unwrap();
            server.close(None).unwrap();
        });
        let mut transport = WsTransport::from_stream(client, Duration::from_secs(1)).unwrap();

        let err = transport.request("closing", Value::Null).unwrap_err();
        assert!(
            matches!(err, AppServerErr::Closed),
            "expected closed transport, got {err:?}"
        );
        handle.join().unwrap();
    }

    fn fake_broker(
        path: &Path,
        body: (&'static str, Value),
        member: Option<Value>,
    ) -> thread::JoinHandle<()> {
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let mut frame = json!({"jsonrpc": "2.0", "id": request["id"]});
            frame[body.0] = body.1;
            if let Some(member) = member {
                frame[SERVED_BY_MEMBER] = member;
            }
            write_frame(&mut writer, &frame).unwrap();
        })
    }

    fn served_by_at(home: &Path, stamp: Option<u64>) -> ServedBy {
        ServedBy::of(
            &BTreeMap::from([("CODEX_HOME".to_owned(), home.to_str().unwrap().to_owned())]),
            stamp,
        )
        .unwrap()
    }

    fn request_through_with(
        expected: &ServedBy,
        body: (&'static str, Value),
        reported: Option<Value>,
    ) -> Result<Value, AppServerErr> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broker.sock");
        let broker = fake_broker(&path, body, reported);
        let mut transport =
            FramedTransport::connect(&path, Duration::from_secs(2), expected.clone()).unwrap();
        let result = transport.request("account/rateLimits/read", Value::Null);
        drop(transport);
        broker.join().unwrap();
        result
    }

    fn request_through(
        expected: &ServedBy,
        reported: Option<Value>,
    ) -> Result<Value, AppServerErr> {
        request_through_with(expected, ("result", json!({})), reported)
    }

    #[test]
    fn a_broker_response_is_accepted_only_when_it_names_the_expected_child() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, other) = (dir.path().join("mine"), dir.path().join("other"));
        std::fs::create_dir(&mine).unwrap();
        std::fs::create_dir(&other).unwrap();
        let home = mine.canonicalize().unwrap();
        let named =
            |home: &Path, stamp: Value| Some(json!({"codexHome": home, "authStamp": stamp}));
        let (expected, unstamped) = (served_by_at(&mine, Some(7)), served_by_at(&mine, None));

        assert_eq!(
            request_through(&expected, named(&home, json!(7))).unwrap(),
            json!({})
        );
        assert_eq!(
            request_through(&unstamped, named(&home, Value::Null)).unwrap(),
            json!({})
        );
        for (expected, reported) in [
            (&expected, None),
            (&expected, named(&other.canonicalize().unwrap(), json!(7))),
            (&expected, named(&home, json!(8))),
            (&expected, named(&home, Value::Null)),
            (&unstamped, named(&home, json!(7))),
            (&expected, Some(json!({"codexHome": home}))),
            (
                &expected,
                Some(json!({"codexHome": home, "authStamp": "7"})),
            ),
            (&expected, Some(json!({"authStamp": 7}))),
            (&expected, Some(json!("mine"))),
        ] {
            let result = request_through(expected, reported.clone());
            assert!(
                matches!(result, Err(AppServerErr::Unconfirmed)),
                "{reported:?}: {result:?}"
            );
        }
    }

    #[test]
    fn a_broker_error_frame_still_requires_the_expected_identity() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, other) = (dir.path().join("mine"), dir.path().join("other"));
        std::fs::create_dir(&mine).unwrap();
        std::fs::create_dir(&other).unwrap();
        let expected = served_by_at(&mine, Some(7));
        let send_error = |member| {
            request_through_with(
                &expected,
                ("error", json!({"code": -32600, "message": "child error"})),
                member,
            )
        };
        for bad in [
            None,
            Some(json!({"codexHome": other.canonicalize().unwrap(), "authStamp": 7})),
            Some(json!({"codexHome": mine.canonicalize().unwrap(), "authStamp": 8})),
        ] {
            let result = send_error(bad.clone());
            assert!(
                matches!(result, Err(AppServerErr::Unconfirmed)),
                "{bad:?}: {result:?}"
            );
        }
        let ok = send_error(Some(
            json!({"codexHome": mine.canonicalize().unwrap(), "authStamp": 7}),
        ));
        assert!(
            matches!(ok, Err(AppServerErr::JsonRpc { code: -32600, ref message }) if message == "child error"),
            "{ok:?}"
        );
    }

    #[test]
    fn back_to_back_broker_reads_exceeding_worker_pool_release_immediately() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::agents::adapters::codex::broker::{TEST_BROKER_WORKERS, serve_for_test};

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("codex");
        std::fs::write(
            &program,
            "#!/bin/sh\nrequest_id=0\nwhile read -r line; do\ncase \"$line\" in *'\"id\"'*) request_id=$((request_id + 1)); printf '{\"id\":%s,\"result\":{}}\\n' \"$request_id\";; esac\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let home = dir.path().join("work");
        std::fs::create_dir(&home).unwrap();
        let login = crate::agents::ProviderLogin::named(
            crate::ids::AgentKind::new_unchecked("codex"),
            "work".parse().unwrap(),
            home.clone(),
        )
        .unwrap();
        let expected = served_by_at(&home, None);
        let sock = dir.path().join("broker.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = AtomicBool::new(false);
        struct StopOnDrop<'a>(&'a AtomicBool);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                serve_for_test(listener, &program, &login, || stop.load(Ordering::SeqCst))
            });
            let _stop_guard = StopOnDrop(&stop);
            let started = Instant::now();
            for i in 0..TEST_BROKER_WORKERS + 2 {
                let mut transport =
                    FramedTransport::connect(&sock, Duration::from_secs(2), expected.clone())
                        .unwrap_or_else(|err| panic!("connect #{i}: {err}"));
                initialize(&mut transport, Some(json!({})))
                    .unwrap_or_else(|err| panic!("initialize #{i}: {err}"));
            }
            let elapsed = started.elapsed();
            drop(_stop_guard);
            server.join().unwrap().unwrap();
            assert!(
                elapsed < Duration::from_secs(2),
                "back-to-back broker reads held workers past drop: {elapsed:?}"
            );
        });
    }
}
