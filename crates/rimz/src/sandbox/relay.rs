use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::SandboxPlan;
use super::view::{CallerView, HOST_RELAY_ENV, VerifyOutcomeWire, VerifyRequestWire};
use crate::config::Isolation;
use crate::mcp::{Answer, Failure};

pub const WRAPPER_EDGE_VERSION: u32 = 1;

pub const CLIENT_PROTOCOL_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrapperContext {
    pub v: u32,
    pub caller_view: CallerView,
    pub wrapper_temp_env: BTreeMap<String, Option<String>>,
    pub wrapper_identity_env: BTreeMap<String, String>,
    pub agent_handle: Option<String>,
}

impl WrapperContext {
    pub fn for_plan(
        plan: &SandboxPlan,
        wrapper_identity_env: BTreeMap<String, String>,
        agent_handle: Option<String>,
    ) -> Self {
        Self {
            v: WRAPPER_EDGE_VERSION,
            caller_view: CallerView {
                temp_unit_dir: Some(plan.tmp_dir.clone()),
                host_bound_paths: plan.plan.host_bound_paths(),
            },
            wrapper_temp_env: capture_wrapper_temp_env(),
            wrapper_identity_env,
            agent_handle,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientHello {
    pub v: u32,
    pub request: ClientRequest,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientRequest {
    Cli {
        argv: Vec<OsString>,
        cwd: PathBuf,
        env: Vec<(OsString, OsString)>,
        #[serde(default)]
        ignore_hangup: bool,
    },
    Mcp {
        tool: String,
        arguments: serde_json::Value,
        start_dir: PathBuf,
        pinned_room: Option<PathBuf>,
        cwd: PathBuf,
        env: Vec<(OsString, OsString)>,
        #[serde(default)]
        ignore_hangup: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerHello {
    pub v: u32,
    pub status: HelloStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HelloStatus {
    Ok,
    VersionMismatch { handle: Option<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientFrame {
    Stdin {
        data: Vec<u8>,
    },
    StdinEof,
    Interrupt,
    VerifyReply {
        outcome: Result<VerifyOutcomeWire, String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerFrame {
    Stdout { data: Vec<u8> },
    Stderr { data: Vec<u8> },
    VerifyRequest(VerifyRequestWire),
    Exit { code: i32 },
    McpAnswer { answer: McpAnswerWire },
    Error { message: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForwardedInit {
    pub caller_view: CallerView,
    #[serde(default)]
    pub view_cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpOneShotRequest {
    pub tool: String,
    pub arguments: serde_json::Value,
    pub start_dir: PathBuf,
    pub pinned_room: Option<PathBuf>,
    #[serde(default)]
    pub caller_view: Option<CallerView>,
    #[serde(default)]
    pub view_cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpAnswerWire {
    Data {
        data: serde_json::Map<String, serde_json::Value>,
    },
    Text {
        text: String,
    },
    Failure {
        error: String,
        hint: Option<String>,
        extra: serde_json::Map<String, serde_json::Value>,
    },
}

impl McpAnswerWire {
    pub fn from_answer(answer: Answer) -> Self {
        match answer {
            Answer::Data(data) => Self::Data { data },
            Answer::Text(text) => Self::Text { text },
            Answer::Failure(failure) => Self::Failure {
                error: failure.error,
                hint: failure.hint,
                extra: failure.extra,
            },
        }
    }

    pub fn into_answer(self) -> Answer {
        match self {
            Self::Data { data } => Answer::Data(data),
            Self::Text { text } => Answer::Text(text),
            Self::Failure { error, hint, extra } => Answer::Failure(Failure { error, hint, extra }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayRefusal {
    MissingRelay { handle: Option<String> },
    VersionMismatch { handle: Option<String> },
    DeadRelay,
    Io(String),
}

impl RelayRefusal {
    fn fact(&self) -> String {
        match self {
            Self::MissingRelay { handle } => {
                let who = handle
                    .as_deref()
                    .map_or_else(String::new, |h| format!(" (@{h})"));
                format!("this agent{who} was started before RimZ ran pane launches on the host")
            }
            Self::VersionMismatch { handle } => {
                let who = handle
                    .as_deref()
                    .map_or_else(String::new, |h| format!(" (@{h})"));
                format!("RimZ on the host changed since this agent{who} started")
            }
            Self::DeadRelay => "the agent that owned this pane has ended".to_owned(),
            Self::Io(detail) => {
                format!("communicating with the host launch relay failed: {detail}")
            }
        }
    }

    fn hint(&self) -> String {
        match self {
            Self::MissingRelay { handle } | Self::VersionMismatch { handle } => {
                let target = handle
                    .as_deref()
                    .map_or_else(String::new, |h| format!(" @{h}"));
                format!(
                    "run `rimz agents restart{target}` from a room terminal, or run this command there"
                )
            }
            Self::DeadRelay | Self::Io(_) => "run this command from a room terminal".to_owned(),
        }
    }

    fn into_failure(self) -> Failure {
        let hint = self.hint();
        Failure::new(self.fact()).with_hint(hint)
    }
}

impl std::fmt::Display for RelayRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}; {}", self.fact(), self.hint())
    }
}

impl std::error::Error for RelayRefusal {}

impl From<io::Error> for RelayRefusal {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

fn ambient_agent_handle() -> Option<String> {
    crate::utils::env::var(crate::harness::launch::ENV_AGENT_NAME)
        .ok()
        .map(|s| s.trim().trim_start_matches('@').to_owned())
        .filter(|s| !s.is_empty())
}

pub fn build_host_env(
    client_env: &[(OsString, OsString)],
    context: &WrapperContext,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = client_env
        .iter()
        .filter(|(key, _)| {
            !matches!(
                key.to_str(),
                Some(
                    Isolation::SCOPED_HOST_PATHS_ENV
                        | HOST_RELAY_ENV
                        | Isolation::HOST_MNT_NS_ENV
                        | crate::child_process::LAUNCH_ANSWERS_ENV
                )
            )
        })
        .cloned()
        .collect();

    context.caller_view.map_os_env(&mut env);

    env.retain(|(key, _)| {
        key.to_str()
            .is_none_or(|k| !context.wrapper_temp_env.contains_key(k))
    });
    for (key, value) in &context.wrapper_temp_env {
        if let Some(value) = value {
            env.push((OsString::from(key), OsString::from(value)));
        }
    }

    let last_env = |name: &str| {
        env.iter()
            .rev()
            .find(|(key, _)| key.to_str() == Some(name))
            .and_then(|(_, value)| value.to_str())
    };
    let has_agent_identity =
        last_env(crate::harness::launch::ENV_AGENT_KIND).is_some_and(|value| !value.is_empty());
    let has_loop_fire =
        last_env("RIMZ_LOOP_FIRE").is_some_and(|value| crate::ids::FireId::parse(value).is_ok());
    if !has_agent_identity && !has_loop_fire {
        for (key, value) in &context.wrapper_identity_env {
            env.retain(|(existing, _)| existing.to_str() != Some(key.as_str()));
            env.push((OsString::from(key), OsString::from(value)));
        }
    }

    env
}

fn capture_wrapper_temp_env() -> BTreeMap<String, Option<String>> {
    let mut keys: Vec<&'static str> = vec![
        "TMPDIR",
        crate::child_process::USER_TMPDIR_ENV,
        crate::child_process::TEMP_ROOT_KEYS_ENV,
    ];
    for def in crate::agents::all_definitions() {
        keys.extend(def.temp_dir_env_keys());
    }
    let mut map = BTreeMap::new();
    for key in keys {
        map.entry(key.to_owned())
            .or_insert_with(|| crate::utils::env::var(key).ok());
    }
    map
}

pub fn mint_relay_id() -> String {
    use sha2::{Digest as _, Sha256};

    let event_id = crate::ids::EventId::new();
    let digest = Sha256::digest(event_id.as_str().as_bytes());
    hex::encode(&digest[..6])
}

pub struct HostRelayListener {
    listener: Option<std::os::unix::net::UnixListener>,
    path: PathBuf,
    handed_off: bool,
    stop_tx: Option<std::os::unix::net::UnixStream>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl HostRelayListener {
    pub fn bind(path: PathBuf) -> io::Result<Self> {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::net::UnixListener;

        crate::sock::validate_socket_path(&path).map_err(io::Error::other)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener: Some(listener),
            path,
            handed_off: false,
            stop_tx: None,
            worker: None,
        })
    }

    pub fn prepare_handoff(&mut self) -> io::Result<(i32, PathBuf)> {
        use std::os::fd::AsRawFd as _;

        self.stop_worker();
        let listener = self
            .listener
            .as_ref()
            .ok_or_else(|| io::Error::other("host relay listener missing"))?;
        nix::fcntl::fcntl(
            listener,
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::empty()),
        )
        .map_err(io::Error::from)?;
        self.handed_off = true;
        Ok((listener.as_raw_fd(), self.path.clone()))
    }

    pub fn cancel_handoff(&mut self) {
        self.handed_off = false;
    }

    pub fn handover(inherited_fd: i32, path: PathBuf) -> io::Result<Self> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, nix::unistd::close(inherited_fd));
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "host relay fd adoption is unavailable on this platform",
            ))
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::net::UnixListener;

            let owned =
                crate::child_process::adopt_inherited_fd(inherited_fd).inspect_err(|_| {
                    let _ = nix::unistd::close(inherited_fd);
                })?;
            let listener = UnixListener::from(owned);
            listener.set_nonblocking(true)?;
            Ok(Self {
                listener: Some(listener),
                path,
                handed_off: false,
                stop_tx: None,
                worker: None,
            })
        }
    }

    pub fn start(&mut self, helper: PathBuf, context_json: String) -> io::Result<()> {
        use std::os::unix::net::UnixStream;

        if self.worker.is_some() {
            return Ok(());
        }
        let listener = self
            .listener
            .as_ref()
            .ok_or_else(|| io::Error::other("host relay listener missing"))?
            .try_clone()?;
        let (stop_tx, stop_rx) = UnixStream::pair()?;
        stop_tx.set_nonblocking(true)?;
        stop_rx.set_nonblocking(true)?;
        let worker = std::thread::Builder::new()
            .name("host-relay".into())
            .stack_size(256 * 1024)
            .spawn(move || serve_accept_loop(listener, stop_rx, helper, context_json))?;
        self.stop_tx = Some(stop_tx);
        self.worker = Some(worker);
        Ok(())
    }

    fn stop_worker(&mut self) {
        if let Some(mut tx) = self.stop_tx.take() {
            let _ = tx.write_all(&[1]);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for HostRelayListener {
    fn drop(&mut self) {
        self.stop_worker();
        drop(self.listener.take());
        if !self.handed_off {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn serve_accept_loop(
    listener: std::os::unix::net::UnixListener,
    stop_rx: std::os::unix::net::UnixStream,
    helper: PathBuf,
    context_json: String,
) {
    use std::os::fd::{AsFd as _, OwnedFd};
    use std::os::unix::process::CommandExt as _;
    use std::process::{Child, Stdio};

    use nix::errno::Errno;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    let mut children: Vec<Child> = Vec::new();
    let version = WRAPPER_EDGE_VERSION.to_string();
    loop {
        children.retain_mut(|child| child.try_wait().ok().flatten().is_none());
        let timeout = if children.is_empty() {
            PollTimeout::NONE
        } else {
            PollTimeout::from(500u16)
        };
        let mut fds = [
            PollFd::new(listener.as_fd(), PollFlags::POLLIN),
            PollFd::new(stop_rx.as_fd(), PollFlags::POLLIN),
        ];
        match poll(&mut fds, timeout) {
            Err(Errno::EINTR) => continue,
            Err(_) => break,
            Ok(_) => {}
        }
        if fds[1]
            .revents()
            .is_some_and(|flags| flags.intersects(PollFlags::POLLIN | PollFlags::POLLHUP))
        {
            break;
        }
        if !fds[0]
            .revents()
            .is_some_and(|flags| flags.contains(PollFlags::POLLIN))
        {
            continue;
        }
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut cmd = crate::child_process::command(&helper);
                    cmd.args([
                        "agents",
                        "host-relay",
                        "--version",
                        &version,
                        "--context",
                        &context_json,
                    ])
                    .stdin(Stdio::from(OwnedFd::from(stream)))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0);
                    if let Ok(child) = cmd.spawn() {
                        children.push(child);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
    children.retain_mut(|child| child.try_wait().ok().flatten().is_none());
}

fn connect_relay() -> Result<std::os::unix::net::UnixStream, RelayRefusal> {
    let handle = ambient_agent_handle();
    let Some(relay_path) = crate::utils::env::var_os(HOST_RELAY_ENV).filter(|v| !v.is_empty())
    else {
        return Err(RelayRefusal::MissingRelay { handle });
    };
    let path = PathBuf::from(relay_path);
    match std::os::unix::net::UnixStream::connect(&path) {
        Ok(stream) => Ok(stream),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::BrokenPipe
            ) =>
        {
            Err(RelayRefusal::DeadRelay)
        }
        Err(err) => Err(RelayRefusal::Io(format!("{}: {err}", path.display()))),
    }
}

fn write_json_line(stream: &mut impl io::Write, value: &impl Serialize) -> io::Result<()> {
    let line = serde_json::to_string(value).map_err(io::Error::other)?;
    writeln!(stream, "{line}")?;
    stream.flush()
}

fn send_client_frame(
    writer: &Mutex<std::os::unix::net::UnixStream>,
    frame: &ClientFrame,
) -> io::Result<()> {
    let mut guard = writer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    write_json_line(&mut *guard, frame)
}

fn open_relay(
    request: ClientRequest,
    cancelled: &dyn Fn() -> bool,
    read_timeout: Option<Duration>,
) -> Result<
    (
        BufReader<std::os::unix::net::UnixStream>,
        std::os::unix::net::UnixStream,
    ),
    RelayRefusal,
> {
    let mut stream = connect_relay()?;
    let hello = ClientHello {
        v: CLIENT_PROTOCOL_VERSION,
        request,
    };
    write_client_hello(&mut stream, &hello)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    read_server_hello_with_timeout(&mut reader, &mut stream, cancelled, SERVER_HELLO_TIMEOUT)?;
    reader.get_ref().set_read_timeout(read_timeout)?;
    Ok((reader, stream))
}

const SERVER_HELLO_TIMEOUT: Duration = Duration::from_secs(10);

const RELAY_POLL_SLICE: Duration = Duration::from_millis(200);

pub fn forward_mcp(
    tool: &str,
    arguments: serde_json::Value,
    start_dir: &Path,
    pinned_room: Option<&Path>,
    ignore_hangup: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Answer, Failure> {
    let cwd = crate::utils::env::current_dir().unwrap_or_else(|_| start_dir.to_path_buf());
    let env: Vec<(OsString, OsString)> = crate::utils::env::vars_os().collect();
    let request = ClientRequest::Mcp {
        tool: tool.to_owned(),
        arguments,
        start_dir: start_dir.to_path_buf(),
        pinned_room: pinned_room.map(Path::to_path_buf),
        cwd,
        env,
        ignore_hangup,
    };
    let (mut reader, mut stream) = open_relay(request, cancelled, Some(RELAY_POLL_SLICE))
        .map_err(RelayRefusal::into_failure)?;

    loop {
        let Some(frame) = read_frame_with_cancel(&mut reader, &mut stream, cancelled)
            .map_err(RelayRefusal::into_failure)?
        else {
            return Err(Failure::new("the host command ended without an answer")
                .with_hint("run this command from a room terminal"));
        };
        match frame {
            ServerFrame::McpAnswer { answer } => return Ok(answer.into_answer()),
            ServerFrame::Error { message } => return Err(Failure::new(message)),
            ServerFrame::Exit { .. } => {
                return Err(Failure::new(
                    "host relay exited without returning an MCP tool answer",
                ));
            }
            ServerFrame::Stdout { .. }
            | ServerFrame::Stderr { .. }
            | ServerFrame::VerifyRequest(_) => {}
        }
    }
}

fn write_client_hello(
    stream: &mut std::os::unix::net::UnixStream,
    hello: &ClientHello,
) -> Result<(), RelayRefusal> {
    write_json_line(stream, hello).map_err(|err| match err.kind() {
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset => {
            RelayRefusal::VersionMismatch {
                handle: ambient_agent_handle(),
            }
        }
        _ => err.into(),
    })
}

fn read_server_hello_with_timeout(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    writer: &mut std::os::unix::net::UnixStream,
    cancelled: &dyn Fn() -> bool,
    timeout: Duration,
) -> Result<(), RelayRefusal> {
    let slice = timeout.min(RELAY_POLL_SLICE).max(Duration::from_millis(1));
    reader.get_ref().set_read_timeout(Some(slice))?;
    let deadline = std::time::Instant::now() + timeout;
    let Some(line) = read_line_with_cancel(reader, writer, cancelled, Some(deadline))? else {
        return Err(RelayRefusal::VersionMismatch {
            handle: ambient_agent_handle(),
        });
    };
    parse_server_hello(&line)
}

fn parse_server_hello(line: &str) -> Result<(), RelayRefusal> {
    let raw: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|_| RelayRefusal::VersionMismatch {
            handle: ambient_agent_handle(),
        })?;
    let raw_handle = raw
        .get("status")
        .and_then(|status| status.get("handle"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let version = raw
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    if version != Some(CLIENT_PROTOCOL_VERSION) {
        return Err(RelayRefusal::VersionMismatch {
            handle: raw_handle.or_else(ambient_agent_handle),
        });
    }
    let server_hello: ServerHello =
        serde_json::from_value(raw).map_err(|_| RelayRefusal::VersionMismatch {
            handle: raw_handle.or_else(ambient_agent_handle),
        })?;
    if let HelloStatus::VersionMismatch { handle } = server_hello.status {
        return Err(RelayRefusal::VersionMismatch {
            handle: handle.or_else(ambient_agent_handle),
        });
    }
    Ok(())
}

fn read_line_with_cancel(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    writer: &mut std::os::unix::net::UnixStream,
    cancelled: &dyn Fn() -> bool,
    deadline: Option<std::time::Instant>,
) -> Result<Option<String>, RelayRefusal> {
    let mut buf = Vec::new();
    let mut interrupted = false;
    loop {
        match reset_as_eof(reader.read_until(b'\n', &mut buf)) {
            Ok(0) if buf.is_empty() => return Ok(None),
            Ok(n) if n == 0 || buf.last() == Some(&b'\n') => {
                return String::from_utf8(buf)
                    .map(Some)
                    .map_err(|err| RelayRefusal::Io(err.to_string()));
            }
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                if deadline.is_some_and(|limit| std::time::Instant::now() >= limit) {
                    return Err(RelayRefusal::DeadRelay);
                }
                if !interrupted && cancelled() {
                    interrupted = true;
                    let _ = write_json_line(writer, &ClientFrame::Interrupt);
                }
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn reset_as_eof(read: io::Result<usize>) -> io::Result<usize> {
    match read {
        Err(err) if err.kind() == io::ErrorKind::ConnectionReset => Ok(0),
        read => read,
    }
}

fn read_frame_with_cancel(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    writer: &mut std::os::unix::net::UnixStream,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<ServerFrame>, RelayRefusal> {
    let Some(line) = read_line_with_cancel(reader, writer, cancelled, None)? else {
        return Ok(None);
    };
    serde_json::from_str(line.trim())
        .map(Some)
        .map_err(|err| RelayRefusal::Io(format!("invalid relay frame: {err}")))
}

pub fn forward_cli(
    argv: Vec<OsString>,
    ignore_hangup: bool,
    wants_stdin: bool,
) -> Result<i32, RelayRefusal> {
    use std::sync::atomic::{AtomicBool, Ordering};

    let cwd = crate::utils::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let env: Vec<(OsString, OsString)> = crate::utils::env::vars_os().collect();
    let request = ClientRequest::Cli {
        argv,
        cwd,
        env,
        ignore_hangup,
    };
    let (mut reader, stream) = open_relay(request, &|| false, None)?;

    let writer = Arc::new(Mutex::new(stream));

    let sigint_flag = Arc::new(AtomicBool::new(false));
    let sigint_id =
        signal_hook::flag::register(signal_hook::consts::signal::SIGINT, sigint_flag.clone()).ok();
    let sigint_done = Arc::new(AtomicBool::new(false));
    let sigint_thread = {
        let writer = writer.clone();
        let flag = sigint_flag.clone();
        let done = sigint_done.clone();
        std::thread::Builder::new()
            .name("relay-sigint".into())
            .spawn(move || {
                while !done.load(Ordering::Acquire) {
                    if flag.swap(false, Ordering::AcqRel) {
                        let _ = send_client_frame(&writer, &ClientFrame::Interrupt);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
            .ok()
    };

    let (stdin_stop_tx, stdin_stop_rx) = std::os::unix::net::UnixStream::pair()?;
    let stdin_thread = if wants_stdin {
        let writer = writer.clone();
        std::thread::Builder::new()
            .name("relay-stdin".into())
            .spawn(move || pump_stdin_to_relay(stdin_stop_rx, writer))
            .ok()
    } else {
        drop(stdin_stop_rx);
        let _ = send_client_frame(&writer, &ClientFrame::StdinEof);
        None
    };

    let mut line = String::new();
    let exit_code = loop {
        match reset_as_eof(reader.read_line(&mut line)) {
            Ok(0) => {
                let _ = writeln!(
                    io::stderr().lock(),
                    "rimz: the host command ended without an answer"
                );
                break 1;
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                let _ = writeln!(io::stderr().lock(), "rimz: host relay read failed: {err}");
                break 1;
            }
        }
        let frame: ServerFrame = match serde_json::from_str(line.trim()) {
            Ok(frame) => {
                line.clear();
                frame
            }
            Err(err) => {
                let _ = writeln!(
                    io::stderr().lock(),
                    "rimz: invalid frame from host relay: {err}"
                );
                break 1;
            }
        };
        match frame {
            ServerFrame::Stdout { data } => {
                let mut out = io::stdout().lock();
                let _ = out.write_all(&data);
                let _ = out.flush();
            }
            ServerFrame::Stderr { data } => {
                let mut err = io::stderr().lock();
                let _ = err.write_all(&data);
                let _ = err.flush();
            }
            ServerFrame::VerifyRequest(req) => {
                let outcome = crate::harness::check_run::run_check(
                    &req.cwd,
                    &req.cmd,
                    Duration::from_millis(req.timeout_ms),
                    crate::harness::check_run::CheckEcho::Capture,
                    &BTreeMap::new(),
                )
                .map(|outcome| VerifyOutcomeWire { outcome })
                .map_err(|err| format!("{err:#}"));
                let _ = send_client_frame(&writer, &ClientFrame::VerifyReply { outcome });
            }
            ServerFrame::Exit { code } => break code,
            ServerFrame::Error { message } => {
                let _ = writeln!(io::stderr().lock(), "error: {message}");
                break 1;
            }
            ServerFrame::McpAnswer { .. } => {}
        }
    };

    sigint_done.store(true, Ordering::Release);
    let _ = (&stdin_stop_tx).write_all(&[1]);
    drop(stdin_stop_tx);
    if let Some(id) = sigint_id {
        signal_hook::low_level::unregister(id);
    }
    if let Some(handle) = sigint_thread {
        let _ = handle.join();
    }
    if let Some(handle) = stdin_thread {
        let _ = handle.join();
    }
    Ok(exit_code)
}

fn pump_stdin_to_relay(
    stop_rx: std::os::unix::net::UnixStream,
    writer: Arc<Mutex<std::os::unix::net::UnixStream>>,
) {
    use std::os::fd::AsFd as _;

    use nix::errno::Errno;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    let stdin = io::stdin();
    let mut buf = [0u8; 8192];
    loop {
        let mut fds = [
            PollFd::new(stdin.as_fd(), PollFlags::POLLIN),
            PollFd::new(stop_rx.as_fd(), PollFlags::POLLIN),
        ];
        match poll(&mut fds, PollTimeout::NONE) {
            Err(Errno::EINTR) => continue,
            Err(_) => break,
            Ok(_) => {}
        }
        if fds[1].revents().is_some_and(|flags| {
            flags.intersects(
                PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR | PollFlags::POLLNVAL,
            )
        }) {
            break;
        }
        let Some(stdin_events) = fds[0].revents() else {
            continue;
        };
        if stdin_events.intersects(PollFlags::POLLNVAL)
            || (stdin_events.intersects(PollFlags::POLLERR)
                && !stdin_events.contains(PollFlags::POLLIN))
        {
            let _ = send_client_frame(&writer, &ClientFrame::StdinEof);
            break;
        }
        if !stdin_events.intersects(PollFlags::POLLIN | PollFlags::POLLHUP) {
            continue;
        }
        match stdin.lock().read(&mut buf) {
            Ok(0) => {
                let _ = send_client_frame(&writer, &ClientFrame::StdinEof);
                break;
            }
            Ok(n) => {
                if send_client_frame(
                    &writer,
                    &ClientFrame::Stdin {
                        data: buf[..n].to_vec(),
                    },
                )
                .is_err()
                {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                let _ = send_client_frame(&writer, &ClientFrame::StdinEof);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests;
