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

const SERVED_BY_MEMBER: &str = "rimzServedBy";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::agents::adapters::codex) struct ServedBy {
    codex_home: PathBuf,
    auth_stamp: Option<u64>,
}

impl ServedBy {
    pub(in crate::agents::adapters::codex) fn of(
        login_env: &BTreeMap<String, String>,
        auth_stamp: Option<u64>,
    ) -> Option<Self> {
        Some(Self {
            codex_home: CodexAdapter.config_home(login_env)?.canonicalize().ok()?,
            auth_stamp,
        })
    }

    pub(in crate::agents::adapters::codex) fn expected(
        login_env: &BTreeMap<String, String>,
    ) -> Option<Self> {
        Self::of(login_env, oauth_usage::credentials_stamp(login_env))
    }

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

pub(in crate::agents) fn installed_codex_bin() -> Option<PathBuf> {
    installed_codex_bin_from(crate::utils::env::var_os(CODEX_BIN_ENV))
}

fn installed_codex_bin_from(configured: Option<OsString>) -> Option<PathBuf> {
    let named = configured
        .filter(|raw| !raw.is_empty())
        .unwrap_or_else(|| "codex".into());
    crate::utils::env::which(named).ok()
}

fn spawn_frame_reader<R: BufRead + Send + 'static>(reader: R) -> Receiver<Value> {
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

fn encode_frame_line(frame: &Value) -> Result<Vec<u8>, AppServerErr> {
    let mut bytes =
        serde_json::to_vec(frame).map_err(|err| AppServerErr::Protocol(err.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(in crate::agents::adapters::codex) fn write_frame(
    writer: &mut dyn Write,
    frame: &Value,
) -> Result<(), AppServerErr> {
    let bytes = encode_frame_line(frame)?;
    writer.write_all(&bytes).map_err(AppServerErr::Io)?;
    writer.flush().map_err(AppServerErr::Io)
}

fn remaining_budget(deadline: Instant) -> Result<Duration, AppServerErr> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(AppServerErr::Timeout)
}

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

impl FramedWriter {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd;

        match self {
            Self::Pipe(stdin) => stdin.as_fd(),
            Self::Socket(stream) => stream.as_fd(),
        }
    }

    fn try_write_nonblocking(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Pipe(stdin) => stdin.write(buf),
            Self::Socket(stream) => {
                use std::os::fd::AsRawFd;

                nix::sys::socket::send(
                    stream.as_raw_fd(),
                    buf,
                    nix::sys::socket::MsgFlags::MSG_DONTWAIT,
                )
                .map_err(std::io::Error::from)
            }
        }
    }

    fn write_frame_before(&mut self, frame: &Value, deadline: Instant) -> Result<(), AppServerErr> {
        use nix::errno::Errno;
        use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

        let bytes = encode_frame_line(frame)?;
        let mut remaining = bytes.as_slice();
        while !remaining.is_empty() {
            let budget = remaining_budget(deadline)?;
            match self.try_write_nonblocking(remaining) {
                Ok(0) => return Err(AppServerErr::Closed),
                Ok(written) => remaining = &remaining[written..],
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    let timeout = PollTimeout::try_from(budget.max(Duration::from_millis(1)))
                        .unwrap_or(PollTimeout::MAX);
                    let mut fds = [PollFd::new(self.as_fd(), PollFlags::POLLOUT)];
                    match poll(&mut fds, timeout) {
                        Ok(_) | Err(Errno::EINTR) => {}
                        Err(err) => return Err(AppServerErr::Io(err.into())),
                    }
                }
                Err(err) => return Err(AppServerErr::Io(err)),
            }
        }
        Ok(())
    }
}

pub(in crate::agents::adapters::codex) struct FramedTransport {
    writer: FramedWriter,
    rx: Receiver<Value>,
    next_id: i64,
    deadline: Instant,
    expected: Option<ServedBy>,
    child: Option<Child>,
}

fn app_server_command(bin: &Path, login_env: &BTreeMap<String, String>) -> Command {
    let mut command = crate::child_process::command(bin);
    command.arg("app-server");
    crate::agents::adapters::codex::forward_login_env(&mut command, login_env);
    command
}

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
    pub(in crate::agents::adapters::codex) fn spawn(
        bin: &Path,
        total: Duration,
        login_env: &BTreeMap<String, String>,
    ) -> Result<Self, AppServerErr> {
        let deadline = Instant::now() + total;
        crate::proc::testkit::count_spawn();
        let mut child = app_server_command(bin, login_env)
            .env(crate::agents::adapters::codex::ENV_INTERNAL_APP_SERVER, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(AppServerErr::Spawn)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppServerErr::Protocol("app-server stdin unavailable".to_owned()))?;
        let flags = nix::fcntl::fcntl(&stdin, nix::fcntl::FcntlArg::F_GETFL)
            .map_err(|err| AppServerErr::Io(err.into()))?;
        nix::fcntl::fcntl(
            &stdin,
            nix::fcntl::FcntlArg::F_SETFL(
                nix::fcntl::OFlag::from_bits_retain(flags) | nix::fcntl::OFlag::O_NONBLOCK,
            ),
        )
        .map_err(|err| AppServerErr::Io(err.into()))?;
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
        self.writer.write_frame_before(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            self.deadline,
        )?;
        recv_response(&self.rx, self.deadline, id, self.expected.as_ref())
    }

    fn notify_frame(&mut self, frame: &Value) -> Result<(), AppServerErr> {
        self.writer.write_frame_before(frame, self.deadline)
    }
}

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
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.stop_child();
    }
}

#[cfg(test)]
mod tests;
