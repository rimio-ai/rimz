//! Per-launch host relay socket, versioned wire protocol, and view-to-host clients.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::view::{CallerView, HOST_RELAY_ENV, VerifyOutcomeWire, VerifyRequestWire};
use crate::config::Isolation;
use crate::mcp::{Answer, Failure};

/// Version of the wrapper-to-host-child edge (`agents host-relay --version` and `WrapperContext`).
pub const WRAPPER_EDGE_VERSION: u32 = 1;

/// Version of the client-to-host-child socket conversation.
pub const CLIENT_PROTOCOL_VERSION: u32 = 1;

/// Host-side facts handed by the requesting agent's exec wrapper to each `agents host-relay`
/// child it spawns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrapperContext {
    pub v: u32,
    pub caller_view: CallerView,
    /// Wrapper's host values for `TMPDIR`, `RIMZ_USER_TMPDIR`, `RIMZ_TEMP_ROOT_KEYS`, and
    /// provider temp-dir keys (`None` means unset on the host wrapper).
    pub wrapper_temp_env: BTreeMap<String, Option<String>>,
    /// Identity keys stamped by `exec_identity_env` for this launch, used when the client env
    /// omits a live `RIMZ_AGENT_KIND` and carries no valid loop-fire stamp.
    pub wrapper_identity_env: BTreeMap<String, String>,
    /// The launching agent's handle (for Contract 8 version-mismatch refusals).
    pub agent_handle: Option<String>,
}

/// First frame sent by a client over `RIMZ_HOST_RELAY`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientHello {
    pub v: u32,
    pub request: ClientRequest,
}

/// Forwarded request payload inside [`ClientHello`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientRequest {
    Cli {
        argv: Vec<OsString>,
        cwd: PathBuf,
        env: Vec<(OsString, OsString)>,
        /// True for forwarded `agents restart`, `agents molt`, and `teams restart` (whose caller
        /// pane may close mid-swap, regardless of target); the host enforces this from its own
        /// argv parse.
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
        /// True for forwarded `self_molt` (whose caller pane may close mid-swap); the host
        /// enforces this from the tool name.
        #[serde(default)]
        ignore_hangup: bool,
    },
}

/// First frame sent by `agents host-relay` back to the client.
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

/// Streaming frames sent from client to host child after `ServerHello::Ok`.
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

/// Streaming frames sent from host child to client after `ServerHello::Ok`.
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

/// Initial line written over the private `host-relay` -> execution-child pipe.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForwardedInit {
    pub caller_view: CallerView,
    /// Caller's unmapped working directory in its mount view, used to resolve relative paths
    /// before mapping them onto the host.
    #[serde(default)]
    pub view_cwd: Option<PathBuf>,
}

/// Stdin payload for hidden `rimz mcp run-one`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpOneShotRequest {
    pub tool: String,
    pub arguments: serde_json::Value,
    pub start_dir: PathBuf,
    pub pinned_room: Option<PathBuf>,
    #[serde(default)]
    pub caller_view: Option<CallerView>,
    /// Caller's unmapped start directory in its mount view, used to resolve relative `cwd`
    /// parameters before mapping them onto the host.
    #[serde(default)]
    pub view_cwd: Option<PathBuf>,
}

/// Wire form of [`Answer`] preserving `Data`, `Text`, and `Failure` (`error`/`hint`/`extra`)
/// verbatim across the host relay.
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

/// Contract 8 refusals when a process in a mount view cannot reach a compatible host relay.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RelayRefusal {
    #[error("{}; {}", predates_relay_fact(handle.as_deref()), restart_hint(handle.as_deref()))]
    MissingRelay { handle: Option<String> },
    /// The host no longer serves this agent with a build it can talk to. The relay helper
    /// answered with a hello this binary cannot read, of another version, or the host's own
    /// `version_mismatch`; or it closed before any hello. The wrapper spawns each helper from the
    /// path it started from, so the spawn fails once that file is gone and the connection closes
    /// unread. `crate::reload` keeps a staged build on disk while a live process runs from it, so
    /// that takes a file removed by hand or by an uninstall. A helper that crashed before its
    /// hello reads the same way.
    #[error("{}; {}", host_changed_fact(handle.as_deref()), restart_hint(handle.as_deref()))]
    VersionMismatch { handle: Option<String> },
    #[error("the agent that owned this pane has ended; run this command from a room terminal")]
    DeadRelay,
    #[error(
        "communicating with the host launch relay failed: {0}; run this command from a room terminal"
    )]
    Io(String),
}

impl RelayRefusal {
    fn fact(&self) -> String {
        match self {
            Self::MissingRelay { handle } => predates_relay_fact(handle.as_deref()),
            Self::VersionMismatch { handle } => host_changed_fact(handle.as_deref()),
            Self::DeadRelay => "the agent that owned this pane has ended".to_owned(),
            Self::Io(detail) => {
                format!("communicating with the host launch relay failed: {detail}")
            }
        }
    }

    pub fn hint(&self) -> String {
        match self {
            Self::MissingRelay { handle } | Self::VersionMismatch { handle } => {
                restart_hint(handle.as_deref())
            }
            Self::DeadRelay | Self::Io(_) => "run this command from a room terminal".to_owned(),
        }
    }

    pub fn into_failure(self) -> Failure {
        let hint = self.hint();
        Failure::new(self.fact()).with_hint(hint)
    }
}

fn predates_relay_fact(handle: Option<&str>) -> String {
    match handle {
        Some(handle) => {
            format!("this agent (@{handle}) was started before RimZ ran pane launches on the host")
        }
        None => "this agent was started before RimZ ran pane launches on the host".to_owned(),
    }
}

fn host_changed_fact(handle: Option<&str>) -> String {
    match handle {
        Some(handle) => format!("RimZ on the host changed since this agent (@{handle}) started"),
        None => "RimZ on the host changed since this agent started".to_owned(),
    }
}

fn restart_hint(handle: Option<&str>) -> String {
    match handle {
        Some(handle) => {
            format!(
                "run `rimz agents restart @{handle}` from a room terminal, or run this command there"
            )
        }
        None => {
            "run `rimz agents restart` from a room terminal, or run this command there".to_owned()
        }
    }
}

/// Contract 8 backstop refusal when launch compilation or sandbox preflight is reached inside
/// a mount view without having been forwarded.
pub fn backstop_refusal(command: &str) -> String {
    format!(
        "`{command}` reached launch preflight inside a scoped view; this is a RimZ bug \
         (the command was not forwarded to the host); run it from a room terminal"
    )
}

/// The calling agent's handle read from its environment (`RIMZ_AGENT_NAME`), if non-empty.
pub fn ambient_agent_handle() -> Option<String> {
    crate::utils::env::var(crate::harness::launch::ENV_AGENT_NAME)
        .ok()
        .map(|s| s.trim().trim_start_matches('@').to_owned())
        .filter(|s| !s.is_empty())
}

/// Build the host child's environment from the client's raw environment and wrapper facts
/// per Contract 4:
/// 1. Strip `RIMZ_SANDBOX_HOST_PATHS`, `RIMZ_HOST_RELAY`, `RIMZ_HOST_MNT_NS`, and
///    `RIMZ_LAUNCH_ANSWERS`.
/// 2. Translate every remaining absolute-path value through `context.caller_view`.
/// 3. Restore the wrapper's own host temp keys (`TMPDIR`, provider temp keys, `RIMZ_USER_TMPDIR`,
///    `RIMZ_TEMP_ROOT_KEYS`).
/// 4. Fill `RIMZ_AGENT_*` from `context.wrapper_identity_env` when the client env carries neither a
///    non-empty `RIMZ_AGENT_KIND` (matching `CallerIdentity::from_env`) nor a valid loop-fire
///    stamp.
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

    // Replace temp keys with the wrapper's host values (setting or removing each).
    env.retain(|(key, _)| {
        key.to_str()
            .is_none_or(|k| !context.wrapper_temp_env.contains_key(k))
    });
    for (key, value) in &context.wrapper_temp_env {
        if let Some(value) = value {
            env.push((OsString::from(key), OsString::from(value)));
        }
    }

    let has_agent_identity = env
        .iter()
        .rev()
        .find(|(key, _)| key.to_str() == Some(crate::harness::launch::ENV_AGENT_KIND))
        .and_then(|(_, value)| value.to_str())
        .is_some_and(|value| !value.is_empty());
    let has_loop_fire = env
        .iter()
        .rev()
        .find(|(key, _)| key.to_str() == Some("RIMZ_LOOP_FIRE"))
        .and_then(|(_, value)| value.to_str())
        .is_some_and(|value| crate::ids::FireId::parse(value).is_ok());
    if !has_agent_identity && !has_loop_fire {
        for (key, value) in &context.wrapper_identity_env {
            env.retain(|(existing, _)| existing.to_str() != Some(key.as_str()));
            env.push((OsString::from(key), OsString::from(value)));
        }
    }

    env
}

/// Capture the wrapper's host temp-dir env keys for [`WrapperContext::wrapper_temp_env`].
pub fn capture_wrapper_temp_env() -> BTreeMap<String, Option<String>> {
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

/// Generate a 12-hex-char id for a per-launch relay socket filename (`relay.<12>.sock`, 23 bytes).
pub fn mint_relay_id() -> String {
    use sha2::{Digest as _, Sha256};

    let event_id = crate::ids::EventId::new();
    let digest = Sha256::digest(event_id.as_str().as_bytes());
    let mut out = String::with_capacity(12);
    for byte in &digest[..6] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Per-launch Unix listener owned by a scoped agent's host exec wrapper.
///
/// Bound before starting the view, handed across park re-exec via `prepare_handoff` /
/// `handover`, served on a thin background thread while parked, and unlinked on exit.
#[cfg(unix)]
pub struct HostRelayListener {
    listener: Option<std::os::unix::net::UnixListener>,
    path: PathBuf,
    handed_off: bool,
    stop_tx: Option<std::os::unix::net::UnixStream>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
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

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop any accept thread, clear `FD_CLOEXEC`, and defuse drop unlink so the parked
    /// image inherits the open listening socket.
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

    /// Re-arm unlink if a park `exec()` failed after `prepare_handoff`.
    pub fn cancel_handoff(&mut self) {
        self.handed_off = false;
    }

    /// Adopt the inherited listening fd in the parked wrapper image.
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

    /// Start the thin accept thread that spawns one `agents host-relay` process per connection.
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

#[cfg(unix)]
impl Drop for HostRelayListener {
    fn drop(&mut self) {
        self.stop_worker();
        drop(self.listener.take());
        if !self.handed_off {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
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
    // Reap any already-exited host children; still-running ones deliberately outlive the wrapper.
    children.retain_mut(|child| child.try_wait().ok().flatten().is_none());
}

#[cfg(unix)]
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

#[cfg(unix)]
fn write_json_line(stream: &mut impl io::Write, value: &impl Serialize) -> io::Result<()> {
    let line = serde_json::to_string(value).map_err(io::Error::other)?;
    writeln!(stream, "{line}")?;
    stream.flush()
}

/// Maximum time a client waits for the initial `ServerHello` frame before treating the relay as
/// wedged or dead.
#[cfg(unix)]
const SERVER_HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// Read-timeout slice used while polling cancellation during framed relay reads.
#[cfg(unix)]
const RELAY_POLL_SLICE: Duration = Duration::from_millis(200);

/// Forward one MCP tool call over `RIMZ_HOST_RELAY` to the requesting agent's host wrapper.
///
/// Pure socket I/O on the mount-view path (starts no process in `mcp_tools`; the host wrapper
/// owns the host child).
pub fn forward_mcp(
    tool: &str,
    arguments: serde_json::Value,
    start_dir: &Path,
    pinned_room: Option<&Path>,
    ignore_hangup: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Answer, Failure> {
    #[cfg(not(unix))]
    {
        let _ = (
            tool,
            arguments,
            start_dir,
            pinned_room,
            ignore_hangup,
            cancelled,
        );
        Err(RelayRefusal::DeadRelay.into_failure())
    }
    #[cfg(unix)]
    {
        let mut stream = connect_relay().map_err(RelayRefusal::into_failure)?;
        let cwd = crate::utils::env::current_dir().unwrap_or_else(|_| start_dir.to_path_buf());
        let env: Vec<(OsString, OsString)> = crate::utils::env::vars_os().collect();
        let hello = ClientHello {
            v: CLIENT_PROTOCOL_VERSION,
            request: ClientRequest::Mcp {
                tool: tool.to_owned(),
                arguments,
                start_dir: start_dir.to_path_buf(),
                pinned_room: pinned_room.map(Path::to_path_buf),
                cwd,
                env,
                ignore_hangup,
            },
        };
        write_client_hello(&mut stream, &hello).map_err(RelayRefusal::into_failure)?;

        let mut reader = BufReader::new(
            stream
                .try_clone()
                .map_err(|err| RelayRefusal::Io(err.to_string()).into_failure())?,
        );
        read_server_hello_with_timeout(&mut reader, &mut stream, cancelled, SERVER_HELLO_TIMEOUT)
            .map_err(RelayRefusal::into_failure)?;
        reader
            .get_ref()
            .set_read_timeout(Some(RELAY_POLL_SLICE))
            .map_err(|err| RelayRefusal::Io(err.to_string()).into_failure())?;

        loop {
            let Some(frame): Option<ServerFrame> =
                read_frame_with_cancel(&mut reader, &mut stream, cancelled)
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
}

/// A relay that closed before reading the hello is a helper that failed to start, the same event
/// as an EOF before the server hello when the client's write wins the race.
#[cfg(unix)]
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
        _ => RelayRefusal::Io(err.to_string()),
    })
}

#[cfg(unix)]
fn read_server_hello_with_timeout(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    writer: &mut std::os::unix::net::UnixStream,
    cancelled: &dyn Fn() -> bool,
    timeout: Duration,
) -> Result<(), RelayRefusal> {
    let slice = timeout.min(RELAY_POLL_SLICE).max(Duration::from_millis(1));
    reader
        .get_ref()
        .set_read_timeout(Some(slice))
        .map_err(|err| RelayRefusal::Io(err.to_string()))?;
    let deadline = std::time::Instant::now() + timeout;
    let Some(line) = read_line_with_cancel(reader, writer, cancelled, Some(deadline))? else {
        return Err(RelayRefusal::VersionMismatch {
            handle: ambient_agent_handle(),
        });
    };
    parse_server_hello(&line)
}

#[cfg(unix)]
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

#[cfg(unix)]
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
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                let line =
                    String::from_utf8(buf).map_err(|err| RelayRefusal::Io(err.to_string()))?;
                return Ok(Some(line));
            }
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    let line =
                        String::from_utf8(buf).map_err(|err| RelayRefusal::Io(err.to_string()))?;
                    return Ok(Some(line));
                }
            }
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
            Err(err) => return Err(RelayRefusal::Io(err.to_string())),
        }
    }
}

/// A host relay that exits with client bytes still unread resets the connection instead of
/// closing it, so a reset reads as the end of the stream.
#[cfg(unix)]
fn reset_as_eof(read: io::Result<usize>) -> io::Result<usize> {
    match read {
        Err(err) if err.kind() == io::ErrorKind::ConnectionReset => Ok(0),
        read => read,
    }
}

#[cfg(unix)]
fn read_frame_with_cancel<T: serde::de::DeserializeOwned>(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    writer: &mut std::os::unix::net::UnixStream,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<T>, RelayRefusal> {
    let Some(line) = read_line_with_cancel(reader, writer, cancelled, None)? else {
        return Ok(None);
    };
    serde_json::from_str(line.trim())
        .map(Some)
        .map_err(|err| RelayRefusal::Io(format!("invalid relay frame: {err}")))
}

/// Forward a CLI invocation over `RIMZ_HOST_RELAY`, relaying stdin/stdout/stderr, SIGINT,
/// and `--verify <CMD>` callbacks, and returning the host child's exit code.
pub fn forward_cli(
    argv: Vec<OsString>,
    ignore_hangup: bool,
    wants_stdin: bool,
) -> Result<i32, RelayRefusal> {
    #[cfg(not(unix))]
    {
        let _ = (argv, ignore_hangup, wants_stdin);
        Err(RelayRefusal::DeadRelay)
    }
    #[cfg(unix)]
    {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut stream = connect_relay()?;
        let cwd = crate::utils::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let env: Vec<(OsString, OsString)> = crate::utils::env::vars_os().collect();
        let hello = ClientHello {
            v: CLIENT_PROTOCOL_VERSION,
            request: ClientRequest::Cli {
                argv,
                cwd,
                env,
                ignore_hangup,
            },
        };
        write_client_hello(&mut stream, &hello)?;

        let read_stream = stream
            .try_clone()
            .map_err(|err| RelayRefusal::Io(err.to_string()))?;
        let mut reader = BufReader::new(read_stream);
        read_server_hello_with_timeout(&mut reader, &mut stream, &|| false, SERVER_HELLO_TIMEOUT)?;
        reader
            .get_ref()
            .set_read_timeout(None)
            .map_err(|err| RelayRefusal::Io(err.to_string()))?;

        let writer = Arc::new(Mutex::new(stream));

        // Relay SIGINT from client to host child.
        let sigint_flag = Arc::new(AtomicBool::new(false));
        let sigint_id =
            signal_hook::flag::register(signal_hook::consts::signal::SIGINT, sigint_flag.clone())
                .ok();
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
                            let mut guard = writer
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let _ = write_json_line(&mut *guard, &ClientFrame::Interrupt);
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                })
                .ok()
        };

        // Relay stdin only when the forwarded command reads it; otherwise send StdinEof
        // immediately so non-stdin commands never touch a TTY or drain a parent shell's pipe.
        let (stdin_stop_tx, stdin_stop_rx) = std::os::unix::net::UnixStream::pair()
            .map_err(|err| RelayRefusal::Io(err.to_string()))?;
        let stdin_thread = if wants_stdin {
            let writer = writer.clone();
            std::thread::Builder::new()
                .name("relay-stdin".into())
                .spawn(move || pump_stdin_to_relay(stdin_stop_rx, writer))
                .ok()
        } else {
            drop(stdin_stop_rx);
            let mut guard = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = write_json_line(&mut *guard, &ClientFrame::StdinEof);
            None
        };

        let mut line = String::new();
        let exit_code;
        loop {
            match reset_as_eof(reader.read_line(&mut line)) {
                Ok(0) => {
                    exit_code = 1;
                    let _ = writeln!(
                        io::stderr().lock(),
                        "rimz: the host command ended without an answer"
                    );
                    break;
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    exit_code = 1;
                    let _ = writeln!(io::stderr().lock(), "rimz: host relay read failed: {err}");
                    break;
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
                    exit_code = 1;
                    break;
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
                    .map(|outcome| VerifyOutcomeWire::from_outcome(&outcome))
                    .map_err(|err| format!("{err:#}"));
                    let mut guard = writer
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = write_json_line(&mut *guard, &ClientFrame::VerifyReply { outcome });
                }
                ServerFrame::Exit { code } => {
                    exit_code = code;
                    break;
                }
                ServerFrame::Error { message } => {
                    let _ = writeln!(io::stderr().lock(), "error: {message}");
                    exit_code = 1;
                    break;
                }
                ServerFrame::McpAnswer { .. } => {}
            }
        }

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
}

#[cfg(unix)]
fn pump_stdin_to_relay(
    stop_rx: std::os::unix::net::UnixStream,
    writer: Arc<Mutex<std::os::unix::net::UnixStream>>,
) {
    use std::os::fd::AsFd as _;

    use nix::errno::Errno;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    let stdin = io::stdin();
    let mut buf = [0u8; 8192];
    let send_eof = |writer: &Arc<Mutex<std::os::unix::net::UnixStream>>| {
        let mut guard = writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = write_json_line(&mut *guard, &ClientFrame::StdinEof);
    };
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
            send_eof(&writer);
            break;
        }
        if !stdin_events.intersects(PollFlags::POLLIN | PollFlags::POLLHUP) {
            continue;
        }
        match stdin.lock().read(&mut buf) {
            Ok(0) => {
                send_eof(&writer);
                break;
            }
            Ok(n) => {
                let mut guard = writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if write_json_line(
                    &mut *guard,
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
                send_eof(&writer);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_host_env_strips_view_markers_restores_temp_and_falls_back_to_wrapper_identity() {
        let context = WrapperContext {
            v: WRAPPER_EDGE_VERSION,
            caller_view: CallerView {
                temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
                host_bound_paths: vec![PathBuf::from("/tmp/shared")],
            },
            wrapper_temp_env: BTreeMap::from([
                ("TMPDIR".to_owned(), Some("/var/tmp/host".to_owned())),
                ("CLAUDE_CODE_TMPDIR".to_owned(), None),
                ("RIMZ_USER_TMPDIR".to_owned(), None),
            ]),
            wrapper_identity_env: BTreeMap::from([
                ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
                ("RIMZ_AGENT_ID".to_owned(), "launch-1".to_owned()),
                ("RIMZ_AGENT_NAME".to_owned(), "scout".to_owned()),
            ]),
            agent_handle: Some("scout".to_owned()),
        };
        let client_env = vec![
            (OsString::from("TMPDIR"), OsString::from("/tmp")),
            (OsString::from("CLAUDE_CODE_TMPDIR"), OsString::from("/tmp")),
            (
                OsString::from(Isolation::SCOPED_HOST_PATHS_ENV),
                OsString::from("[]"),
            ),
            (
                OsString::from(HOST_RELAY_ENV),
                OsString::from("/run/sock/relay.1.sock"),
            ),
            (
                OsString::from(Isolation::HOST_MNT_NS_ENV),
                OsString::from("5:100"),
            ),
            (OsString::from("BRIEF"), OsString::from("/tmp/brief.md")),
            (OsString::from("SHARED"), OsString::from("/tmp/shared/x")),
        ];
        let built: BTreeMap<String, String> = build_host_env(&client_env, &context)
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            built.get("TMPDIR").map(String::as_str),
            Some("/var/tmp/host")
        );
        assert!(!built.contains_key("CLAUDE_CODE_TMPDIR"));
        assert!(!built.contains_key(Isolation::SCOPED_HOST_PATHS_ENV));
        assert!(!built.contains_key(HOST_RELAY_ENV));
        assert!(!built.contains_key(Isolation::HOST_MNT_NS_ENV));
        assert_eq!(
            built.get("BRIEF").map(String::as_str),
            Some("/state/tmp/parent/brief.md")
        );
        assert_eq!(
            built.get("SHARED").map(String::as_str),
            Some("/tmp/shared/x")
        );
        assert_eq!(
            built.get("RIMZ_AGENT_KIND").map(String::as_str),
            Some("claude")
        );
        assert_eq!(
            built.get("RIMZ_AGENT_NAME").map(String::as_str),
            Some("scout")
        );
    }

    #[test]
    fn build_host_env_preserves_client_agent_or_loop_fire_identity() {
        let context = WrapperContext {
            v: WRAPPER_EDGE_VERSION,
            caller_view: CallerView {
                temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
                host_bound_paths: Vec::new(),
            },
            wrapper_temp_env: BTreeMap::new(),
            wrapper_identity_env: BTreeMap::from([
                ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
                ("RIMZ_AGENT_ID".to_owned(), "wrapper-id".to_owned()),
            ]),
            agent_handle: None,
        };
        let fire_id = crate::ids::FireId::new(&crate::ids::TaskId::new()).to_string();
        let with_fire = vec![(OsString::from("RIMZ_LOOP_FIRE"), OsString::from(&fire_id))];
        let built: BTreeMap<String, String> = build_host_env(&with_fire, &context)
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert!(!built.contains_key("RIMZ_AGENT_ID"));
        assert_eq!(
            built.get("RIMZ_LOOP_FIRE").map(String::as_str),
            Some(fire_id.as_str())
        );
    }

    #[test]
    fn build_host_env_falls_back_to_wrapper_identity_on_partial_agent_env() {
        let context = WrapperContext {
            v: WRAPPER_EDGE_VERSION,
            caller_view: CallerView {
                temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
                host_bound_paths: Vec::new(),
            },
            wrapper_temp_env: BTreeMap::new(),
            wrapper_identity_env: BTreeMap::from([
                ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
                ("RIMZ_AGENT_ID".to_owned(), "wrapper-id".to_owned()),
                ("RIMZ_AGENT_NAME".to_owned(), "scout".to_owned()),
            ]),
            agent_handle: Some("scout".to_owned()),
        };
        // Only RIMZ_AGENT_NAME is set (no RIMZ_AGENT_KIND), so CallerIdentity::from_env()
        // would resolve None; build_host_env must fill in the wrapper identity.
        let partial = vec![(OsString::from("RIMZ_AGENT_NAME"), OsString::from("scout"))];
        let built: BTreeMap<String, String> = build_host_env(&partial, &context)
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            built.get("RIMZ_AGENT_KIND").map(String::as_str),
            Some("claude")
        );
        assert_eq!(
            built.get("RIMZ_AGENT_ID").map(String::as_str),
            Some("wrapper-id")
        );
        assert_eq!(
            built.get("RIMZ_AGENT_NAME").map(String::as_str),
            Some("scout")
        );
    }

    #[test]
    fn build_host_env_drops_launch_answers_env() {
        let context = WrapperContext {
            v: WRAPPER_EDGE_VERSION,
            caller_view: CallerView {
                temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
                host_bound_paths: Vec::new(),
            },
            wrapper_temp_env: BTreeMap::new(),
            wrapper_identity_env: BTreeMap::from([(
                "RIMZ_AGENT_KIND".to_owned(),
                "claude".to_owned(),
            )]),
            agent_handle: Some("scout".to_owned()),
        };
        let client_env = vec![
            (OsString::from("RIMZ_LAUNCH_ANSWERS"), OsString::from("3")),
            (OsString::from("KEEP_ME"), OsString::from("yes")),
        ];
        let built: BTreeMap<String, String> = build_host_env(&client_env, &context)
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert!(
            !built.contains_key("RIMZ_LAUNCH_ANSWERS"),
            "build_host_env must drop RIMZ_LAUNCH_ANSWERS: {built:?}"
        );
        assert_eq!(built.get("KEEP_ME").map(String::as_str), Some("yes"));
    }

    #[cfg(unix)]
    #[test]
    fn read_frame_with_cancel_preserves_partial_line_across_timeouts() {
        use std::os::unix::net::UnixStream;

        let (mut writer_end, reader_end) = UnixStream::pair().unwrap();
        let (mut dummy_tx, _dummy_rx) = UnixStream::pair().unwrap();
        reader_end
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut reader = BufReader::new(reader_end);

        let frame = ServerFrame::McpAnswer {
            answer: McpAnswerWire::Text {
                text: "split—across—timeout".to_owned(),
            },
        };
        let encoded = format!("{}\n", serde_json::to_string(&frame).unwrap());
        let bytes = encoded.into_bytes();
        // Split right inside the multi-byte UTF-8 em-dash to verify byte accumulation too.
        let em_dash = bytes.windows(3).position(|w| w == "—".as_bytes()).unwrap();
        let split_at = em_dash + 1;
        let head = bytes[..split_at].to_vec();
        let tail = bytes[split_at..].to_vec();

        let writer_thread = std::thread::spawn(move || {
            writer_end.write_all(&head).unwrap();
            writer_end.flush().unwrap();
            std::thread::sleep(Duration::from_millis(160));
            writer_end.write_all(&tail).unwrap();
            writer_end.flush().unwrap();
        });

        let parsed: Option<ServerFrame> =
            read_frame_with_cancel(&mut reader, &mut dummy_tx, &|| false).unwrap();
        writer_thread.join().unwrap();
        match parsed {
            Some(ServerFrame::McpAnswer {
                answer: McpAnswerWire::Text { text },
            }) => assert_eq!(text, "split—across—timeout"),
            other => panic!("expected complete split McpAnswer frame, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn server_hello_read_times_out_as_dead_relay() {
        use std::os::unix::net::UnixStream;

        let (mut server_end, client_end) = UnixStream::pair().unwrap();
        let (mut dummy_tx, _dummy_rx) = UnixStream::pair().unwrap();
        client_end
            .set_read_timeout(Some(Duration::from_millis(40)))
            .unwrap();
        let mut reader = BufReader::new(client_end);

        // Server answers only after 300ms, past the 100ms handshake deadline.
        let server_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let _ = write_json_line(
                &mut server_end,
                &ServerHello {
                    v: CLIENT_PROTOCOL_VERSION,
                    status: HelloStatus::Ok,
                },
            );
        });

        let result = read_server_hello_with_timeout(
            &mut reader,
            &mut dummy_tx,
            &|| false,
            Duration::from_millis(100),
        );
        let _ = server_thread.join();
        assert_eq!(result, Err(RelayRefusal::DeadRelay));
    }

    #[cfg(unix)]
    #[test]
    fn client_hello_to_a_relay_that_closed_unread_is_a_version_mismatch() {
        let (mut client_end, server_end) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(server_end);
        let hello = ClientHello {
            v: CLIENT_PROTOCOL_VERSION,
            request: ClientRequest::Cli {
                argv: vec!["rimz".into()],
                cwd: PathBuf::from("/"),
                env: Vec::new(),
                ignore_hangup: false,
            },
        };

        let result = write_client_hello(&mut client_end, &hello);
        assert!(
            matches!(result, Err(RelayRefusal::VersionMismatch { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn relay_refusals_carry_contract_8_facts() {
        let cases = [
            (
                RelayRefusal::MissingRelay {
                    handle: Some("scout".to_owned()),
                },
                "this agent (@scout) was started before RimZ ran pane launches on the host",
                "run `rimz agents restart @scout` from a room terminal, or run this command there",
            ),
            (
                RelayRefusal::MissingRelay { handle: None },
                "this agent was started before RimZ ran pane launches on the host",
                "run `rimz agents restart` from a room terminal, or run this command there",
            ),
            (
                RelayRefusal::VersionMismatch {
                    handle: Some("scout".to_owned()),
                },
                "RimZ on the host changed since this agent (@scout) started",
                "run `rimz agents restart @scout` from a room terminal, or run this command there",
            ),
            (
                RelayRefusal::VersionMismatch { handle: None },
                "RimZ on the host changed since this agent started",
                "run `rimz agents restart` from a room terminal, or run this command there",
            ),
            (
                RelayRefusal::DeadRelay,
                "the agent that owned this pane has ended",
                "run this command from a room terminal",
            ),
            (
                RelayRefusal::Io("x".to_owned()),
                "communicating with the host launch relay failed: x",
                "run this command from a room terminal",
            ),
        ];
        for (refusal, fact, hint) in cases {
            assert_eq!(refusal.to_string(), format!("{fact}; {hint}"));
            let failure = refusal.into_failure();
            assert_eq!(failure.error, fact);
            assert_eq!(failure.hint.as_deref(), Some(hint));
        }

        let backstop = backstop_refusal("rimz agents explain");
        assert!(backstop.contains("rimz agents explain"));
        assert!(backstop.contains("RimZ bug"));
        assert!(backstop.contains("room terminal"));
    }

    #[test]
    fn build_host_env_uses_last_entry_for_agent_kind_and_loop_fire() {
        let context = WrapperContext {
            v: WRAPPER_EDGE_VERSION,
            caller_view: CallerView {
                temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
                host_bound_paths: Vec::new(),
            },
            wrapper_temp_env: BTreeMap::new(),
            wrapper_identity_env: BTreeMap::from([
                ("RIMZ_AGENT_KIND".to_owned(), "claude".to_owned()),
                ("RIMZ_AGENT_ID".to_owned(), "wrapper-id".to_owned()),
            ]),
            agent_handle: None,
        };
        let valid_fire = crate::ids::FireId::new(&crate::ids::TaskId::new()).to_string();
        let cases = [
            (
                vec![
                    (OsString::from("RIMZ_AGENT_KIND"), OsString::from("codex")),
                    (OsString::from("RIMZ_AGENT_KIND"), OsString::from("")),
                ],
                Some("wrapper-id"),
                Some("claude"),
            ),
            (
                vec![
                    (OsString::from("RIMZ_AGENT_KIND"), OsString::from("")),
                    (OsString::from("RIMZ_AGENT_KIND"), OsString::from("codex")),
                ],
                None,
                Some("codex"),
            ),
            (
                vec![
                    (
                        OsString::from("RIMZ_LOOP_FIRE"),
                        OsString::from(&valid_fire),
                    ),
                    (OsString::from("RIMZ_LOOP_FIRE"), OsString::from("invalid")),
                ],
                Some("wrapper-id"),
                Some("claude"),
            ),
            (
                vec![
                    (OsString::from("RIMZ_LOOP_FIRE"), OsString::from("invalid")),
                    (
                        OsString::from("RIMZ_LOOP_FIRE"),
                        OsString::from(&valid_fire),
                    ),
                ],
                None,
                None,
            ),
        ];
        for (client_env, expected_id, expected_kind) in cases {
            let built: BTreeMap<String, String> = build_host_env(&client_env, &context)
                .into_iter()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect();
            assert_eq!(built.get("RIMZ_AGENT_ID").map(String::as_str), expected_id);
            assert_eq!(
                built.get("RIMZ_AGENT_KIND").map(String::as_str),
                expected_kind
            );
        }
    }

    #[test]
    fn mint_relay_id_is_twelve_lowercase_hex_chars() {
        for _ in 0..16 {
            let id = mint_relay_id();
            assert_eq!(id.len(), 12, "{id:?}");
            assert!(
                id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{id:?}"
            );
        }
    }

    #[test]
    fn verify_reply_wire_v1_keeps_every_field_an_older_host_relay_requires() {
        const V1_OUTCOME: &str = r#"{"outcome":{"passed":true,"timed_out":false,"interrupted":false,"terminated":false,"output":"ok\nerr\n","code":0,"signal":null,"stderr_line":"err","stdout":null}}"#;

        assert_eq!(CLIENT_PROTOCOL_VERSION, 1);
        let sample: serde_json::Value = serde_json::from_str(V1_OUTCOME).unwrap();
        let decoded: VerifyOutcomeWire = serde_json::from_str(V1_OUTCOME).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), sample);
    }
}
