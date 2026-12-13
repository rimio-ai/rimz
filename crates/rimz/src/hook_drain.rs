//! Elected hook ingress draining, recovery, apply execution, and lifecycle processing.
//!
//! Drain-through callers poll the socket and lifetime lock until their deadline, requesting the
//! elected drainer's result or applying inline as soon as the lock is free.
//!
//! A change here keeps these:
//!
//! - A spawn lock elects starters and a lifetime lock admits one drainer. On every exit path the
//!   drainer unlinks its socket and closes its listener before reaping its apply worker, and
//!   releases the lifetime lock last.
//! - The drainer owns one resident `rimz hooks apply --stream` worker anchored in the project root,
//!   starting from the room allowlist (`HOOK_DRAINER_ENV_NAMES`) like the drainer itself. Each
//!   frame's captured environment and mapped cwd travel as data through `utils::env::with_frame`
//!   and `child_process::command`.
//! - Frames stamped with an earlier boot are dropped with diagnostic evidence before application or
//!   recovery. Claimed frames recover by ingress ID: existing lifecycle records are not appended
//!   again, keyed repairs can repeat, and signal firing and unkeyed transcript writes are
//!   at-most-once, never replayed.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(feature = "testkit")]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Store;
use crate::agents::hook_types::{HOOK_DRAINER_ENV_NAMES, HOOK_ENV_EXTRA_NAMES, HOOK_ENV_NAMES};
use crate::agents::{HookIngressOwner, HookReply};
use crate::disk::lock::WorkspaceLock;
use crate::harness::drainer_outage::LeaseRefresh;
use crate::ids::EventId;
use crate::store::event_log::LogExtent;
use crate::store::ingress::{self, HookIngress};

mod apply;
mod binding;
mod lifecycle;
mod owner;
mod proctree;
#[cfg(test)]
mod tests;

pub use apply::{apply_stdin, apply_stream, process_frame};
pub use owner::{HookAgentPid, hook_agent_pid};
pub use proctree::{ancestor_matches_workspace, sibling_agent_pins};

const DRAINER_IDLE: Duration = Duration::from_secs(60);
const SOCKET_WAIT: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_millis(5);
const LOCK_WAIT: Duration = Duration::from_secs(30);
const WIRE_LIMIT: u64 = 1024 * 1024;

/// The claim a frame is applied under: the cursor's log extent at claim, the crashed attempt's
/// when `recovering`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameClaim {
    extent: LogExtent,
    recovering: bool,
}

impl FrameClaim {
    /// The extent a recovering apply replays from; `None` for a first attempt.
    #[cfg(test)]
    fn recover_from(self) -> Option<LogExtent> {
        self.recovering.then_some(self.extent)
    }
}

trait FrameApplier {
    fn apply(
        &mut self,
        store: &Store,
        frame: &HookIngress,
        claim: FrameClaim,
        lifetime: &WorkspaceLock,
        deadline: Instant,
        control: Option<&mut ControlPoll<'_>>,
    ) -> anyhow::Result<HookReply>;
}

fn apply_room_env(command: &mut std::process::Command) {
    crate::child_process::clear_env_preserving_coverage(command);
    for name in HOOK_DRAINER_ENV_NAMES {
        if let Some(value) = crate::utils::env::var_os(name) {
            command.env(name, value);
        }
    }
    crate::child_process::restore_user_temp_env(command);
}

/// Capture an apply child's output until the deadline, killing and reaping its PID on timeout.
fn wait_for_apply(
    child: std::process::Child,
    deadline: Instant,
) -> io::Result<std::process::Output> {
    let pid = child.id();
    let output = crate::proc::pump_child(child, None, deadline, crate::proc::KillScope::Process)?;
    if output.timed_out {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("hook apply child {pid} timed out"),
        ));
    }
    Ok(std::process::Output {
        status: output.status,
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

/// How often the drainer has started the frame being applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameAttempt {
    First,
    /// A crashed attempt left no lifecycle envelope, so the apply runs whole.
    Redo,
    /// A crashed attempt published its lifecycle envelope, which is replayed.
    Replay,
}

struct FrameContext {
    attempt: FrameAttempt,
    timestamp: jiff::Timestamp,
}

thread_local! {
    static FRAME: RefCell<Option<FrameContext>> = const { RefCell::new(None) };
}

struct FrameGuard(Option<FrameContext>);
impl Drop for FrameGuard {
    fn drop(&mut self) {
        FRAME.with(|frame| {
            frame.replace(self.0.take());
        });
    }
}

pub fn capture_env() -> BTreeMap<String, String> {
    crate::utils::env::frame_env().unwrap_or_else(|| {
        let mut names = HOOK_ENV_NAMES.to_vec();
        names.extend(HOOK_ENV_EXTRA_NAMES);
        for agent in crate::agents::all_definitions() {
            names.extend(agent.config_home_env_keys());
            names.extend(agent.shared_login_home_env_key());
            names.extend(agent.temp_dir_env_keys());
            names.extend(agent.hook_env_keys());
        }
        crate::utils::env::vars_os()
            .filter_map(|(name, value)| {
                let name = name.to_str()?;
                if !name.starts_with("RIMZ_") && !names.contains(&name) {
                    return None;
                }
                match value.into_string() {
                    Ok(value) => Some((name.to_owned(), value)),
                    Err(_) => {
                        tracing::warn!(
                            variable = name,
                            "hook environment value is not UTF-8; omitted"
                        );
                        None
                    }
                }
            })
            .collect()
    })
}

/// Spawn a refresh helper with fresh null stdio and the captured hook environment, handing it to
/// the shared reaper without waiting for completion.
pub fn spawn_refresh_detached(
    spawn: &crate::agents::RefreshSpawn,
    label: &'static str,
) -> io::Result<u32> {
    crate::child_process::spawn_detached_reaped(
        crate::proc::rimz_exe(),
        |command| {
            configure_refresh_command(command, &spawn.args);
            Ok(())
        },
        label,
    )
}

fn configure_refresh_command(command: &mut std::process::Command, args: &[String]) {
    for name in HOOK_ENV_NAMES {
        command.env_remove(name);
    }
    command.args(args).envs(capture_env());
    crate::child_process::restore_user_temp_env(command);
}

pub fn with_frame_env<T>(
    frame: &HookIngress,
    attempt: FrameAttempt,
    apply: impl FnOnce() -> T,
) -> T {
    crate::utils::env::with_frame(frame.env.clone(), frame.cwd.clone(), || {
        let previous = FRAME.with(|context| {
            context.replace(Some(FrameContext {
                attempt,
                timestamp: frame.ts,
            }))
        });
        let _frame = FrameGuard(previous);
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_HOOK_APPLY");
        apply()
    })
}

/// Capture the accepted hook identity without probing it again in the drainer.
pub fn capture_ingress_env(owner: HookIngressOwner) -> BTreeMap<String, String> {
    let mut env = capture_env();
    env.insert(
        "RIMZ_HOOK_OWNER_KIND".to_owned(),
        match owner.kind {
            crate::RuntimeOwnerKind::Agent => "agent",
            crate::RuntimeOwnerKind::Daemon => "daemon",
            crate::RuntimeOwnerKind::Script => "script",
        }
        .to_owned(),
    );
    if let Some(pid) = owner.pid {
        env.insert("RIMZ_AGENT_PID".to_owned(), pid.to_string());
    } else {
        env.remove("RIMZ_AGENT_PID");
    }
    env
}

fn frame_attempt() -> FrameAttempt {
    FRAME
        .with(|frame| frame.borrow().as_ref().map(|frame| frame.attempt))
        .unwrap_or(FrameAttempt::First)
}

fn is_replay() -> bool {
    frame_attempt() == FrameAttempt::Replay
}

fn frame_timestamp() -> jiff::Timestamp {
    FRAME
        .with(|frame| frame.borrow().as_ref().map(|frame| frame.timestamp))
        .unwrap_or_else(jiff::Timestamp::now)
}

#[derive(Debug, thiserror::Error)]
pub enum HookDrainErr {
    #[error(
        "hook drainer did not answer within {waited:?}: its socket never accepted and its lifetime lock {path} stayed held (run `fuser {path}` to find the holder)"
    )]
    Unanswered {
        waited: Duration,
        path: std::path::PathBuf,
    },
    #[error("hook drainer accepted the request but sent no receipt within {waited:?}")]
    NoReceipt { waited: Duration },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error(transparent)]
    Paths(#[from] crate::disk::paths::PathErr),
    #[error(transparent)]
    Log(#[from] crate::store::event_log::EventLogErr),
    #[error(transparent)]
    Protocol(#[from] serde_json::Error),
}

pub type DrainOutcome = Result<DrainReceipt, HookDrainErr>;

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct DrainReceipt {
    pub applied: u64,
    #[serde(default)]
    pub epoch: Option<EventId>,
    pub reply: Option<Value>,
}

#[derive(Deserialize, Serialize)]
struct Request {
    through: u64,
    reply_for: Option<EventId>,
    #[serde(default)]
    epoch: Option<EventId>,
    #[serde(default)]
    stop: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    lease: bool,
}

pub struct Connection {
    stream: UnixStream,
}

impl Connection {
    pub fn connect(store: &Store) -> Result<Self, HookDrainErr> {
        Ok(Self {
            stream: UnixStream::connect(store.runtime_paths().hook_drainer_socket_path())?,
        })
    }

    pub fn nudge(mut self, through: u64) -> Result<(), HookDrainErr> {
        self.stream.set_write_timeout(Some(SOCKET_WAIT))?;
        write_line(
            &mut self.stream,
            &Request {
                through,
                reply_for: None,
                epoch: None,
                stop: false,
                lease: false,
            },
        )
    }

    pub fn reply(self, through: u64, reply_for: EventId, wait: Duration) -> DrainOutcome {
        self.receipt(through, Some(reply_for), wait)
    }

    fn receipt(mut self, through: u64, reply_for: Option<EventId>, wait: Duration) -> DrainOutcome {
        self.stream.set_write_timeout(Some(wait))?;
        self.stream.set_read_timeout(Some(wait))?;
        write_line(
            &mut self.stream,
            &Request {
                through,
                reply_for,
                epoch: None,
                stop: false,
                lease: false,
            },
        )?;
        read_line(&self.stream)
    }

    fn lease(mut self, deadline: Instant) -> Result<Self, HookDrainErr> {
        let remaining = || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "hook drainer lease timed out",
                ));
            }
            Ok(remaining)
        };
        self.stream.set_write_timeout(Some(remaining()?))?;
        write_line(
            &mut self.stream,
            &Request {
                through: 0,
                reply_for: None,
                epoch: None,
                stop: false,
                lease: true,
            },
        )?;
        self.stream.set_read_timeout(Some(remaining()?))?;
        let _: DrainReceipt = read_line(&self.stream)?;
        self.stream.set_nonblocking(true)?;
        Ok(self)
    }
}

pub struct DrainerLease {
    store: Store,
    connection: Connection,
}

impl DrainerLease {
    /// Return only after a live drainer answers and retains this lease connection.
    pub fn acquire(store: &Store, wait: Duration) -> Result<Self, HookDrainErr> {
        let deadline = Instant::now() + wait;
        loop {
            spawn(store)?;
            let round = Instant::now() + SOCKET_WAIT;
            loop {
                let connection = match Connection::connect(store) {
                    Ok(connection) => connection,
                    Err(error) => {
                        let now = Instant::now();
                        if now >= deadline {
                            return Err(error);
                        }
                        if now >= round {
                            break;
                        }
                        std::thread::sleep(RETRY.min(deadline.saturating_duration_since(now)));
                        continue;
                    }
                };
                match connection.lease(deadline) {
                    Ok(connection) => {
                        return Ok(Self {
                            store: store.clone(),
                            connection,
                        });
                    }
                    Err(_) if Instant::now() >= deadline => {
                        return Err(HookDrainErr::NoReceipt { waited: wait });
                    }
                    Err(_) => break,
                }
            }
        }
    }

    /// Keep this answered lease open across the next exec and return its inherited fd.
    pub fn prepare_handoff(&self) -> Result<RawFd, HookDrainErr> {
        nix::fcntl::fcntl(
            &self.connection.stream,
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::empty()),
        )
        .map_err(io::Error::from)?;
        Ok(self.connection.stream.as_raw_fd())
    }

    /// Re-arm close-on-exec on the inherited lease fd, run `after_cloexec` before waiting on
    /// lease acquisition, then acquire the parked image's answered lease before closing it.
    pub fn handover<E>(
        inherited: Option<RawFd>,
        after_cloexec: impl FnOnce() -> Result<(), E>,
        acquire: impl FnOnce() -> Result<Option<Self>, E>,
    ) -> Result<Option<Self>, E> {
        Self::handover_with(
            inherited,
            crate::child_process::adopt_inherited_fd,
            after_cloexec,
            acquire,
        )
    }

    fn handover_with<E>(
        inherited: Option<RawFd>,
        adopt: impl FnOnce(RawFd) -> io::Result<std::os::fd::OwnedFd>,
        after_cloexec: impl FnOnce() -> Result<(), E>,
        acquire: impl FnOnce() -> Result<Option<Self>, E>,
    ) -> Result<Option<Self>, E> {
        let _inherited = inherited.map(|fd| InheritedLeaseFd::adopt_with(fd, adopt));
        after_cloexec()?;
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_DRAINER_LEASE_HANDOVER");
        acquire()
    }

    pub fn refresh(&mut self) -> Result<LeaseRefresh, HookDrainErr> {
        match self.connection.stream.read(&mut [0]) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(LeaseRefresh::Healthy),
            _ => {
                *self = Self::acquire(&self.store, SOCKET_WAIT)?;
                Ok(LeaseRefresh::Reconnected)
            }
        }
    }
}

impl AsFd for DrainerLease {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.connection.stream.as_fd()
    }
}

enum InheritedLeaseFd {
    Adopted { _fd: std::os::fd::OwnedFd },
    Raw(RawFd),
}

impl InheritedLeaseFd {
    fn adopt_with(
        fd: RawFd,
        adopt: impl FnOnce(RawFd) -> io::Result<std::os::fd::OwnedFd>,
    ) -> Self {
        match adopt(fd) {
            Ok(_fd) => Self::Adopted { _fd },
            Err(error) => {
                tracing::debug!(
                    fd,
                    %error,
                    "could not mark inherited drainer lease close-on-exec; holding raw fd until handover completes"
                );
                Self::Raw(fd)
            }
        }
    }
}

impl Drop for InheritedLeaseFd {
    fn drop(&mut self) {
        if let Self::Raw(fd) = *self {
            let _ = nix::unistd::close(fd);
        }
    }
}

pub(crate) enum RestartOutcome {
    NotRunning,
    Restarted,
}

pub(crate) fn restart(
    store: &Store,
) -> Result<RestartOutcome, crate::store::event_log::EventLogErr> {
    if Connection::connect(store).is_err() {
        return Ok(RestartOutcome::NotRunning);
    }
    drop(ingress::stop_drainer(store.runtime_paths())?);
    // The next spawner uses the recorded build even if this latency hint fails.
    let _ = nudge(store, 0);
    Ok(RestartOutcome::Restarted)
}

pub fn nudge(store: &Store, through: u64) -> Result<(), HookDrainErr> {
    if let Ok(mut stream) = UnixStream::connect(store.runtime_paths().hook_drainer_socket_path()) {
        stream.set_write_timeout(Some(SOCKET_WAIT))?;
        return write_line(
            &mut stream,
            &Request {
                through,
                reply_for: None,
                epoch: None,
                stop: false,
                lease: false,
            },
        );
    }
    spawn(store)
}

fn spawn(store: &Store) -> Result<(), HookDrainErr> {
    if crate::config::Isolation::process_in_mount_view() {
        return Ok(());
    }
    let runtime = store.runtime_paths();
    runtime.ensure_dirs()?;
    let Some(_spawning) = WorkspaceLock::try_acquire(&runtime.hook_drainer_spawn_lock())? else {
        return Ok(());
    };
    if UnixStream::connect(runtime.hook_drainer_socket_path()).is_ok() {
        return Ok(());
    }
    let record = crate::workspace::record::read(&store.paths().workspace_record)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let binary = crate::disk::paths::env_path("RIMZ_BIN").unwrap_or_else(|| {
        crate::workspace::resolve_recorded_rimz_bin(
            &store.paths().workspace_id,
            record.rimz_bin.as_deref(),
        )
    });
    let log = crate::disk::capped_log::open(store.paths(), &store.paths().hook_drainer_log())?;
    crate::child_process::spawn_hook_drainer(binary, |command| {
        apply_room_env(command);
        crate::child_process::anchor_detached_command(command, runtime)
            .args(["hooks", "drain", "--project-root"])
            .arg(&record.project_root)
            .stderr(log.try_clone()?)
            .envs(crate::workspace::pin_env(
                &store.paths().workspace_id,
                &record.project_root,
            ));
        Ok(())
    })?;
    Ok(())
}

/// Apply the pending hooks through `through` and return the drainer's receipt, waiting up to
/// `wait` for a running drainer. Host callers only: when no drainer answers, this spawns one
/// and drains inline under the workspace lock, which can outlast `wait`. A caller that can
/// run inside a scoped sandbox view asks through `Connection` and never drains inline.
pub fn drain_through(
    store: &Store,
    through: u64,
    reply_for: Option<EventId>,
    wait: Duration,
) -> DrainOutcome {
    let mut inline_through = through;
    if reply_for.is_none() {
        match fs::metadata(&store.paths().hook_ingress_log) {
            Ok(metadata) if metadata.len() == 0 => {
                return Ok(DrainReceipt {
                    applied: 0,
                    epoch: None,
                    reply: None,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(DrainReceipt {
                    applied: 0,
                    epoch: None,
                    reply: None,
                });
            }
            Err(error) => return Err(error.into()),
            Ok(metadata) if through == 0 => inline_through = metadata.len(),
            Ok(_) => {}
        }
    }
    let deadline = Instant::now() + wait;
    let mut request = Request {
        through,
        reply_for,
        epoch: None,
        stop: false,
        lease: false,
    };
    let socket = store.runtime_paths().hook_drainer_socket_path();
    let lifetime_path = store.runtime_paths().hook_drainer_lock();
    let mut stream = UnixStream::connect(&socket).ok();
    #[cfg(feature = "testkit")]
    let skip_spawn = testkit::in_process_apply_active();
    #[cfg(not(feature = "testkit"))]
    let skip_spawn = false;
    if stream.is_none() && !skip_spawn {
        let _ = spawn(store);
    }
    let mut accepted = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() && accepted {
            return Err(HookDrainErr::NoReceipt { waited: wait });
        }
        if remaining.is_zero() {
            return Err(HookDrainErr::Unanswered {
                waited: wait,
                path: lifetime_path,
            });
        }
        if let Some(mut stream) = stream.take().or_else(|| UnixStream::connect(&socket).ok()) {
            accepted = true;
            stream.set_read_timeout(Some(remaining))?;
            stream.set_write_timeout(Some(remaining))?;
            if write_line(&mut stream, &request).is_ok()
                && let Ok(receipt) = read_line::<DrainReceipt>(&stream)
            {
                return Ok(receipt);
            }
        }
        if let Some(lifetime) = WorkspaceLock::try_acquire(&lifetime_path)? {
            request.through = inline_through;
            let mut drain = Drainer::new(store);
            let run = DrainContext {
                store,
                lifetime: &lifetime,
                socket: None,
                deadline: Some(deadline),
            };
            drain.drain(&run, None, |state, _| {
                request.epoch = Some(state.position(&request).0);
                let lock =
                    WorkspaceLock::acquire_with_timeout(&store.paths().workspace_lock, LOCK_WAIT)?;
                state.finish_if_drained(store, &lock)?;
                Ok(state.position(&request).1 >= request.through)
            })?;
            return Ok(drain.state.receipt(&request, None));
        }
        std::thread::sleep(RETRY.min(remaining));
    }
}

struct Client {
    stream: UnixStream,
    bytes: Vec<u8>,
    state: ClientState,
}

enum ClientState {
    Reading,
    Leased,
    Requested(Request),
}

struct ControlTarget<'a> {
    listener: &'a UnixListener,
    clients: &'a mut Vec<Client>,
    stopping: &'a mut bool,
}

struct ControlPoll<'a> {
    store: &'a Store,
    listener: &'a UnixListener,
    clients: &'a mut Vec<Client>,
    state: &'a mut DrainState,
    stopping: &'a mut bool,
}

impl ControlPoll<'_> {
    fn push_poll_fds<'fd>(&'fd self, fds: &mut Vec<PollFd<'fd>>) {
        fds.reserve(1 + self.clients.len());
        fds.push(PollFd::new(self.listener.as_fd(), PollFlags::POLLIN));
        fds.extend(
            self.clients
                .iter()
                .map(|client| PollFd::new(client.stream.as_fd(), PollFlags::POLLIN)),
        );
    }

    fn service(&mut self) {
        if let Err(error) = poll_clients(self.store, self.listener, self.clients, self.stopping) {
            tracing::debug!(%error, "hook drainer mid-frame client poll failed");
            return;
        }
        stamp_client_epochs(self.state, self.clients);
        if let Err(error) = answer_clients(self.state, self.clients, false) {
            tracing::debug!(%error, "hook drainer mid-frame client answer failed");
        }
    }
}

fn stamp_client_epochs(state: &DrainState, clients: &mut [Client]) {
    for client in clients {
        if let ClientState::Requested(request) = &mut client.state
            && request.epoch.is_none()
        {
            request.epoch = Some(state.position(request).0);
        }
    }
}

fn poll_clients(
    store: &Store,
    listener: &UnixListener,
    clients: &mut Vec<Client>,
    stopping: &mut bool,
) -> io::Result<bool> {
    let mut changed = false;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(true)?;
                clients.push(Client {
                    stream,
                    bytes: Vec::new(),
                    state: ClientState::Reading,
                });
                changed = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        }
    }
    clients.retain_mut(|client| {
        let mut buffer = [0; 4096];
        let keep = match client.stream.read(&mut buffer) {
            Ok(0) => false,
            Ok(count) => {
                client.bytes.extend_from_slice(&buffer[..count]);
                if !matches!(client.state, ClientState::Reading) {
                    false
                } else if let Some(end) = client.bytes.iter().position(|byte| *byte == b'\n') {
                    match serde_json::from_slice::<Request>(&client.bytes[..end]) {
                        Ok(request) if request.lease => {
                            if write_line(&mut client.stream, &DrainReceipt::default()).is_ok() {
                                client.state = ClientState::Leased;
                                true
                            } else {
                                false
                            }
                        }
                        Ok(request) if request.stop => {
                            *stopping = true;
                            let _ = write_line(&mut client.stream, &DrainReceipt::default());
                            false
                        }
                        Ok(mut request) => {
                            if request.through == 0 {
                                request.through = fs::metadata(&store.paths().hook_ingress_log)
                                    .map(|metadata| metadata.len())
                                    .unwrap_or(0);
                            }
                            client.state = ClientState::Requested(request);
                            true
                        }
                        Err(error) => {
                            tracing::debug!(%error, "hook drainer ignored an invalid request");
                            false
                        }
                    }
                } else {
                    client.bytes.len() < WIRE_LIMIT as usize
                }
            }
            Err(error) => error.kind() == io::ErrorKind::WouldBlock,
        };
        changed |= !keep;
        keep
    });
    Ok(changed)
}

fn drain_clients(
    drain: &mut Drainer,
    store: &Store,
    lifetime: &WorkspaceLock,
    listener: &UnixListener,
    socket: &OwnedSocket,
    clients: &mut Vec<Client>,
) -> Result<bool, HookDrainErr> {
    let mut stopping = false;
    let control = ControlTarget {
        listener,
        clients,
        stopping: &mut stopping,
    };
    let run = DrainContext {
        store,
        lifetime,
        socket: Some(socket),
        deadline: None,
    };
    drain.drain(&run, Some(control), |state, control| {
        let Some(control) = control.as_mut() else {
            return Ok(false);
        };
        poll_clients(store, control.listener, control.clients, control.stopping)?;
        stamp_client_epochs(state, control.clients);
        if *control.stopping {
            answer_clients(state, control.clients, false)?;
            return Ok(true);
        }
        let lock = WorkspaceLock::acquire(&store.paths().workspace_lock)?;
        state.finish_if_drained(store, &lock)?;
        drop(lock);
        answer_clients(state, control.clients, false)?;
        Ok(false)
    })?;
    if !stopping {
        answer_clients(&mut drain.state, clients, true)?;
    }
    Ok(stopping)
}

fn answer_clients(
    state: &mut DrainState,
    clients: &mut Vec<Client>,
    exhausted: bool,
) -> Result<(), HookDrainErr> {
    state.expire_replies();
    let mut index = 0;
    while index < clients.len() {
        let client = &mut clients[index];
        let ClientState::Requested(request) = &client.state else {
            index += 1;
            continue;
        };
        if !exhausted && state.position(request).1 < request.through {
            index += 1;
            continue;
        }
        client.stream.set_nonblocking(false)?;
        client.stream.set_write_timeout(Some(SOCKET_WAIT))?;
        let _ = write_line(&mut client.stream, &state.receipt(request, None));
        clients.swap_remove(index);
    }
    Ok(())
}

pub fn run(store: &Store) -> Result<(), HookDrainErr> {
    if crate::config::Isolation::process_in_mount_view() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "hook drainer cannot start inside a mount view; the host wrapper or room starts it",
        )
        .into());
    }
    store.runtime_paths().ensure_dirs()?;
    let socket = store.runtime_paths().hook_drainer_socket_path();
    let until = Instant::now() + LOCK_WAIT;
    let _lifetime = loop {
        if let Some(lock) = WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())?
        {
            break lock;
        }
        if UnixStream::connect(&socket).is_ok() {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "hook drainer succession timed out",
            )
            .into());
        }
        std::thread::sleep(RETRY);
    };
    crate::sock::validate_socket_path(&socket).map_err(io::Error::other)?;
    let _ = nix::unistd::setsid();
    remove_socket(&socket)?;
    let mut drain = Drainer::new(store);
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let socket_guard = OwnedSocket::new(socket.clone())?;
    let mut clients = Vec::new();
    if drain_clients(
        &mut drain,
        store,
        &_lifetime,
        &listener,
        &socket_guard,
        &mut clients,
    )? {
        return Ok(());
    }
    #[cfg(feature = "testkit")]
    let mut ticks = crate::utils::env::var_os("RIMZ_TEST_HOOK_DRAIN_TICKS")
        .map(UnixStream::connect)
        .transpose()?;
    #[cfg(feature = "testkit")]
    if let Some(ticks) = ticks.as_mut() {
        ticks.read_exact(&mut [0])?;
    }
    let mut active = Instant::now();
    loop {
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_HOOK_DRAIN_BEFORE_POLL_CLIENTS");
        let mut stopping = false;
        if poll_clients(store, &listener, &mut clients, &mut stopping)? {
            active = Instant::now();
        }
        if stopping {
            stamp_client_epochs(&drain.state, &mut clients);
            answer_clients(&mut drain.state, &mut clients, false)?;
            return Ok(());
        }
        if clients
            .iter()
            .any(|client| matches!(client.state, ClientState::Requested(_)))
        {
            stamp_client_epochs(&drain.state, &mut clients);
            if drain_clients(
                &mut drain,
                store,
                &_lifetime,
                &listener,
                &socket_guard,
                &mut clients,
            )? {
                return Ok(());
            }
            active = Instant::now();
        }
        if !socket_guard.is_current() {
            return Ok(());
        }
        let idle_limit = idle();
        if clients.is_empty() && active.elapsed() >= idle_limit {
            break;
        }
        let drainer_remaining = clients
            .is_empty()
            .then(|| idle_limit.saturating_sub(active.elapsed()));
        let worker_idle = drain.worker.idle_poll(idle_limit);
        let worker_remaining = worker_idle.map(|(remaining, _)| remaining);
        let timeout = match (drainer_remaining, worker_remaining) {
            (Some(a), Some(b)) => PollTimeout::try_from(a.min(b)).unwrap_or(PollTimeout::MAX),
            (Some(d), None) | (None, Some(d)) => {
                PollTimeout::try_from(d).unwrap_or(PollTimeout::MAX)
            }
            (None, None) => PollTimeout::NONE,
        };
        let worker_fd = worker_idle.map(|(_, fd)| fd);
        let mut fds = Vec::with_capacity(clients.len() + 1 + usize::from(worker_fd.is_some()));
        fds.push(PollFd::new(listener.as_fd(), PollFlags::POLLIN));
        fds.extend(
            clients
                .iter()
                .map(|client| PollFd::new(client.stream.as_fd(), PollFlags::POLLIN)),
        );
        let worker_index = worker_fd.map(|fd| {
            let index = fds.len();
            fds.push(PollFd::new(fd, PollFlags::POLLIN));
            index
        });
        #[cfg(feature = "testkit")]
        if let Some(ticks) = ticks.as_mut() {
            ticks.write_all(&[1])?;
        }
        match poll(&mut fds, timeout) {
            Ok(_) => {
                let worker_ready = worker_index.is_some_and(|index| {
                    fds[index].revents().is_some_and(|flags| !flags.is_empty())
                });
                drop(fds);
                if worker_ready {
                    drain.worker.close();
                }
            }
            Err(Errno::EINTR) => {}
            Err(error) => return Err(io::Error::from(error).into()),
        }
    }
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_HOOK_DRAIN_BEFORE_UNLINK");
    drop(socket_guard);
    drop(listener);
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_HOOK_DRAIN_BEFORE_FINAL_DRAIN");
    let final_run = DrainContext {
        store,
        lifetime: &_lifetime,
        socket: None,
        deadline: None,
    };
    drain.drain(&final_run, None, |_, _| Ok(false))?;
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_HOOK_DRAIN_AFTER_FINAL_DRAIN");
    Ok(())
}

struct OwnedSocket {
    path: std::path::PathBuf,
    inode: (u64, u64),
}

impl OwnedSocket {
    fn new(path: std::path::PathBuf) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            inode: (metadata.dev(), metadata.ino()),
        })
    }

    fn is_current(&self) -> bool {
        fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.inode)
    }
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        if self.is_current() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn validate_ownership(
    store: &Store,
    socket: Option<&OwnedSocket>,
    expected: &ingress::HookDrainCursor,
    identity: Option<(u64, u64)>,
) -> Result<(), HookDrainErr> {
    if socket.is_some_and(|socket| !socket.is_current())
        || ingress::read_cursor(store.paths())? != *expected
        || fs::metadata(&store.paths().hook_ingress_log)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()))
            != identity
    {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "hook drain ownership or ingress cursor changed",
        )
        .into());
    }
    Ok(())
}

fn idle() -> Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = crate::utils::env::var("RIMZ_TEST_HOOK_DRAIN_IDLE_MS")
        .ok()
        .and_then(|raw| raw.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    DRAINER_IDLE
}

#[cfg(feature = "testkit")]
struct DrainTiming(Value);

#[cfg(feature = "testkit")]
impl Drop for DrainTiming {
    fn drop(&mut self) {
        let _ = writeln!(io::stderr().lock(), "{}", self.0);
    }
}

struct CachedReply {
    epoch: EventId,
    value: Option<Value>,
    at: Instant,
}

struct DrainState {
    boot_id: Option<String>,
    applied: u64,
    epoch: EventId,
    replies: HashMap<EventId, CachedReply>,
    completed: HashMap<EventId, (u64, Instant)>,
    diag: crate::diag::DiagSink,
}

struct DrainContext<'a> {
    store: &'a Store,
    lifetime: &'a WorkspaceLock,
    socket: Option<&'a OwnedSocket>,
    deadline: Option<Instant>,
}

struct Drainer {
    state: DrainState,
    worker: apply::ApplyWorker,
}

impl Drainer {
    fn new(store: &Store) -> Self {
        Self {
            state: DrainState::new(store),
            worker: apply::ApplyWorker::default(),
        }
    }

    fn drain(
        &mut self,
        run: &DrainContext<'_>,
        control: Option<ControlTarget<'_>>,
        respond: impl FnMut(
            &mut DrainState,
            &mut Option<ControlTarget<'_>>,
        ) -> Result<bool, HookDrainErr>,
    ) -> Result<(), HookDrainErr> {
        #[cfg(feature = "testkit")]
        if testkit::in_process_apply_active() {
            let mut applier = testkit::InProcessApplier;
            return self.state.drain_with(run, control, &mut applier, respond);
        }
        self.state
            .drain_with(run, control, &mut self.worker, respond)
    }
}

impl DrainState {
    fn new(store: &Store) -> Self {
        let diag = crate::workspace::record::read(&store.paths().workspace_record)
            .map(|record| {
                crate::diag::DiagSink::under(
                    store.paths().root.clone(),
                    store.paths().workspace_id.clone(),
                    record.session_name,
                    None,
                )
            })
            .unwrap_or_else(|_| crate::diag::DiagSink::disabled());
        Self {
            boot_id: crate::proc::boot_id(),
            applied: 0,
            epoch: EventId::default(),
            replies: HashMap::new(),
            completed: HashMap::new(),
            diag,
        }
    }

    fn drain_with(
        &mut self,
        run: &DrainContext<'_>,
        mut control: Option<ControlTarget<'_>>,
        applier: &mut impl FrameApplier,
        mut respond: impl FnMut(&mut Self, &mut Option<ControlTarget<'_>>) -> Result<bool, HookDrainErr>,
    ) -> Result<(), HookDrainErr> {
        let &DrainContext {
            store,
            lifetime,
            socket,
            deadline,
        } = run;
        let remaining = || {
            deadline.map_or(LOCK_WAIT, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            })
        };
        let workspace_lock =
            || WorkspaceLock::acquire_with_timeout(&store.paths().workspace_lock, remaining());
        loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(
                    io::Error::new(io::ErrorKind::TimedOut, "hook drain deadline reached").into(),
                );
            }
            let (cursor, frames, identity) = {
                let lock = workspace_lock()?;
                let cursor = ingress::read_cursor(store.paths())?;
                let frames = ingress::repair_and_read(
                    store.paths(),
                    cursor.applied,
                    &lock,
                    remaining(),
                    &self.diag,
                )?;
                let identity = fs::metadata(&store.paths().hook_ingress_log)
                    .ok()
                    .map(|metadata| (metadata.dev(), metadata.ino()));
                (cursor, frames, identity)
            };
            self.applied = cursor.applied;
            if frames.is_empty() {
                return Ok(());
            }
            let mut expected = cursor.clone();
            let mut frames = frames.into_iter().peekable();
            while let Some((frame, mut end)) = frames.next() {
                let recovering = cursor.claimed > cursor.applied && end == cursor.claimed;
                let Some(frame) = frame else {
                    let lock = workspace_lock()?;
                    validate_ownership(store, socket, &expected, identity)?;
                    let mut cursor = expected.clone();
                    cursor.applied = end;
                    cursor.claimed = end;
                    cursor.applied_event_id = None;
                    cursor.claimed_event_id = None;
                    cursor.applied_frames = Some(expected.applied_frames.unwrap_or(0) + 1);
                    ingress::write_cursor_cache(store.paths(), &cursor, &lock)?;
                    expected = cursor;
                    self.applied = end;
                    drop(lock);
                    if respond(self, &mut control)? {
                        return Ok(());
                    }
                    continue;
                };
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "hook drain deadline reached",
                    )
                    .into());
                }
                let other_boot = |frame: &HookIngress| {
                    frame
                        .boot_id
                        .as_ref()
                        .zip(self.boot_id.as_ref())
                        .is_some_and(|(frame_boot, own_boot)| frame_boot != own_boot)
                };
                if other_boot(&frame) {
                    let first_ingress = frame.event_id;
                    let mut last_ingress = first_ingress.clone();
                    let mut dropped = 1;
                    while let Some((Some(frame), next_end)) =
                        frames.next_if(|(frame, _)| frame.as_ref().is_some_and(other_boot))
                    {
                        last_ingress = frame.event_id;
                        end = next_end;
                        dropped += 1;
                    }
                    let lock = workspace_lock()?;
                    validate_ownership(store, socket, &expected, identity)?;
                    self.diag
                        .emit(crate::diag::record::DiagEvent::HookIngressDropped {
                            dropped,
                            first_ingress,
                            last_ingress: last_ingress.clone(),
                        });
                    let mut cursor = expected.clone();
                    cursor.applied = end;
                    cursor.claimed = end;
                    cursor.applied_event_id = Some(last_ingress.clone());
                    cursor.claimed_event_id = Some(last_ingress);
                    cursor.applied_frames = Some(expected.applied_frames.unwrap_or(0) + dropped);
                    ingress::write_cursor_cache(store.paths(), &cursor, &lock)?;
                    expected = cursor;
                    self.applied = end;
                    drop(lock);
                    if respond(self, &mut control)? {
                        return Ok(());
                    }
                    continue;
                }
                let write_cursor = if self
                    .boot_id
                    .as_ref()
                    .is_some_and(|boot| frame.boot_id.as_ref() == Some(boot))
                {
                    ingress::write_cursor_cache
                } else {
                    ingress::write_cursor
                };
                #[cfg(feature = "testkit")]
                let mut processor_succeeded = true;
                #[cfg(feature = "testkit")]
                let timing_start = {
                    static ENABLED: OnceLock<bool> = OnceLock::new();
                    ENABLED
                        .get_or_init(|| {
                            crate::utils::env::var("RIMZ_TEST_HOOK_DRAIN_TIMING").as_deref()
                                == Ok("1")
                        })
                        .then(Instant::now)
                };
                {
                    let lock = workspace_lock()?;
                    validate_ownership(store, socket, &expected, identity)?;
                    let mut cursor = expected.clone();
                    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "hook drain deadline reached",
                        )
                        .into());
                    }
                    if !recovering {
                        cursor.log_extent_at_claim = LogExtent {
                            generation: crate::store::snapshot::lifecycle_log_generation(
                                store.paths(),
                            ),
                            offset: fs::metadata(&store.paths().events_log)
                                .map(|metadata| metadata.len())
                                .unwrap_or(0),
                        };
                    }
                    cursor.claimed = end;
                    cursor.claimed_event_id = Some(frame.event_id.clone());
                    write_cursor(store.paths(), &cursor, &lock)?;
                    expected = cursor;
                }
                let lag = jiff::Timestamp::now().duration_since(frame.ts);
                if lag > jiff::SignedDuration::from_secs(10)
                    && let Ok(metadata) = fs::metadata(&store.paths().hook_ingress_log)
                {
                    self.diag
                        .emit(crate::diag::record::DiagEvent::HookDrainLag {
                            ingress: frame.event_id.clone(),
                            hook_event: frame.event.clone(),
                            lag_ms: u64::try_from(lag.as_millis()).unwrap_or(u64::MAX),
                            pending_bytes: metadata.len().saturating_sub(expected.applied),
                        });
                }
                let claim = FrameClaim {
                    extent: expected.log_extent_at_claim,
                    recovering,
                };
                let applied = {
                    let mut control_poll = control.as_mut().map(|target| ControlPoll {
                        store,
                        listener: target.listener,
                        clients: target.clients,
                        state: self,
                        stopping: target.stopping,
                    });
                    applier.apply(
                        store,
                        &frame,
                        claim,
                        lifetime,
                        Instant::now() + LOCK_WAIT,
                        control_poll.as_mut(),
                    )
                };
                let reply = match applied {
                    Ok(reply) => reply,
                    Err(error) => {
                        #[cfg(feature = "testkit")]
                        {
                            processor_succeeded = false;
                        }
                        tracing::warn!(ingress = %frame.event_id, %error, "hook ingress apply failed");
                        self.diag
                            .emit(crate::diag::record::DiagEvent::HookApplyFailed {
                                ingress: frame.event_id.clone(),
                                error: format!("{error:#}"),
                            });
                        HookReply::Silent
                    }
                };
                #[cfg(feature = "testkit")]
                crate::testkit::rendezvous("RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY");
                let lock =
                    WorkspaceLock::acquire_with_timeout(&store.paths().workspace_lock, LOCK_WAIT)?;
                validate_ownership(store, socket, &expected, identity)?;
                let mut cursor = expected.clone();
                cursor.applied = end;
                cursor.applied_event_id = Some(frame.event_id.clone());
                cursor.applied_frames = Some(expected.applied_frames.unwrap_or(0) + 1);
                write_cursor(store.paths(), &cursor, &lock)?;
                expected = cursor;
                self.applied = end;
                #[cfg(feature = "testkit")]
                let elapsed = timing_start.map(|start| start.elapsed());
                #[cfg(feature = "testkit")]
                let _timing = elapsed.map(|elapsed| {
                    DrainTiming(serde_json::json!({"hook_drain_timing": {
                        "ingress": frame.event_id,
                        "hook_event": frame.event,
                        "claim_to_applied_us": u64::try_from(elapsed.as_micros())
                            .unwrap_or(u64::MAX),
                        "applied": processor_succeeded,
                    }}))
                });
                self.replies.insert(
                    frame.event_id,
                    CachedReply {
                        epoch: self.epoch.clone(),
                        value: match reply {
                            HookReply::Json(value) => Some(value),
                            HookReply::Silent => None,
                        },
                        at: Instant::now(),
                    },
                );
                drop(lock);
                if respond(self, &mut control)? {
                    return Ok(());
                }
            }
            let lock =
                WorkspaceLock::acquire_with_timeout(&store.paths().workspace_lock, LOCK_WAIT)?;
            if self.finish_if_drained(store, &lock)? {
                return Ok(());
            }
        }
    }

    fn finish_if_drained(
        &mut self,
        store: &Store,
        lock: &WorkspaceLock,
    ) -> Result<bool, HookDrainErr> {
        let len = match fs::metadata(&store.paths().hook_ingress_log) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if self.applied != len || !ingress::truncate_drained(store.paths(), lock)? {
            return Ok(false);
        }
        self.completed
            .insert(self.epoch.clone(), (self.applied, Instant::now()));
        self.epoch = EventId::new();
        self.applied = 0;
        Ok(true)
    }

    fn position(&self, request: &Request) -> (EventId, u64) {
        let epoch = request
            .epoch
            .as_ref()
            .or_else(|| {
                request
                    .reply_for
                    .as_ref()
                    .and_then(|id| self.replies.get(id))
                    .map(|reply| &reply.epoch)
            })
            .unwrap_or(&self.epoch);
        let applied = if epoch == &self.epoch {
            self.applied
        } else {
            self.completed.get(epoch).map_or(0, |(applied, _)| *applied)
        };
        (epoch.clone(), applied)
    }

    fn receipt(&mut self, request: &Request, reply: Option<Value>) -> DrainReceipt {
        let (epoch, applied) = self.position(request);
        let cached = request
            .reply_for
            .as_ref()
            .and_then(|id| self.replies.get_mut(id))
            .and_then(|reply| reply.value.take());
        DrainReceipt {
            applied,
            epoch: Some(epoch),
            reply: reply.or(cached),
        }
    }

    fn expire_replies(&mut self) {
        let retention = reply_retention();
        self.replies
            .retain(|_, reply| reply.at.elapsed() < retention);
        self.completed.retain(|_, (_, at)| at.elapsed() < retention);
    }
}

fn reply_retention() -> Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = crate::utils::env::var("RIMZ_TEST_HOOK_REPLY_RETENTION_MS")
        .ok()
        .and_then(|raw| raw.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    DRAINER_IDLE
}

fn read_line<T: serde::de::DeserializeOwned>(stream: &UnixStream) -> Result<T, HookDrainErr> {
    let mut reader = BufReader::new(stream).take(WIRE_LIMIT);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "incomplete hook drain frame").into(),
        );
    }
    Ok(serde_json::from_str(&line)?)
}

fn write_line(mut writer: impl Write, value: &impl Serialize) -> Result<(), HookDrainErr> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    Ok(())
}

fn remove_socket(path: &std::path::Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(feature = "testkit")]
#[doc(hidden)]
pub mod testkit {
    use std::cell::Cell;
    use std::path::Path;
    use std::time::Instant;

    use serde_json::Value;

    use crate::Store;
    use crate::agents::{AgentDefinition, HookIngressOwner, HookOutput, HookReply};
    use crate::disk::lock::WorkspaceLock;
    use crate::ids::MuxName;
    use crate::store::event::EventEnvelope;
    use crate::store::ingress::HookIngress;
    use crate::workspace::ResolvedWorkspace;

    use super::{
        ControlPoll, FrameApplier, FrameAttempt, FrameClaim, apply, lifecycle, with_frame_env,
    };

    thread_local! {
        static IN_PROCESS_APPLY: Cell<bool> = const { Cell::new(false) };
        static FIXTURE_USER_INPUT_ROOT: Cell<bool> = const { Cell::new(false) };
    }

    struct FlagGuard {
        slot: &'static std::thread::LocalKey<Cell<bool>>,
        previous: bool,
    }

    impl Drop for FlagGuard {
        fn drop(&mut self) {
            self.slot.with(|flag| flag.set(self.previous));
        }
    }

    fn with_flag<T>(
        slot: &'static std::thread::LocalKey<Cell<bool>>,
        run: impl FnOnce() -> T,
    ) -> T {
        let previous = slot.with(|flag| flag.replace(true));
        let _guard = FlagGuard { slot, previous };
        run()
    }

    pub(super) fn in_process_apply_active() -> bool {
        IN_PROCESS_APPLY.with(Cell::get)
    }

    pub(super) fn fixture_user_input_root_active() -> bool {
        FIXTURE_USER_INPUT_ROOT.with(Cell::get)
    }

    fn with_fixture_user_input_root<T>(run: impl FnOnce() -> T) -> T {
        with_flag(&FIXTURE_USER_INPUT_ROOT, run)
    }

    pub(super) struct InProcessApplier;

    impl FrameApplier for InProcessApplier {
        fn apply(
            &mut self,
            store: &Store,
            frame: &HookIngress,
            _claim: FrameClaim,
            _lifetime: &WorkspaceLock,
            _deadline: Instant,
            _control: Option<&mut ControlPoll<'_>>,
        ) -> anyhow::Result<HookReply> {
            with_fixture_user_input_root(|| {
                with_frame_env(frame, FrameAttempt::First, || {
                    apply::process_frame(
                        &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                        frame,
                        &[],
                    )
                })
            })
        }
    }

    /// Apply pending frames in-process during `run` instead of spawning `rimz hooks drain` or
    /// `rimz hooks apply` workers, while still talking to an already-listening drainer socket
    /// when one answers.
    pub fn with_in_process_apply<T>(run: impl FnOnce() -> T) -> T {
        with_flag(&IN_PROCESS_APPLY, run)
    }

    pub fn handle_lifecycle_hook(
        workspace: &ResolvedWorkspace,
        store: &Store,
        agent: &AgentDefinition,
        decoded: &mut HookOutput,
        payload: &Value,
        ingress_owner: HookIngressOwner,
        mux_hint: Option<MuxName>,
    ) -> anyhow::Result<HookReply> {
        handle_lifecycle_frame(
            workspace,
            &workspace.worktree_root,
            store,
            agent,
            decoded,
            payload,
            ingress_owner,
            mux_hint,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_lifecycle_frame(
        workspace: &ResolvedWorkspace,
        hook_cwd: &Path,
        store: &Store,
        agent: &AgentDefinition,
        decoded: &mut HookOutput,
        payload: &Value,
        ingress_owner: HookIngressOwner,
        mux_hint: Option<MuxName>,
        recovered: &[EventEnvelope],
    ) -> anyhow::Result<HookReply> {
        with_fixture_user_input_root(|| {
            let login_env = crate::utils::env::frame_env().unwrap_or_default();
            lifecycle::handle_lifecycle_frame(
                workspace,
                hook_cwd,
                store,
                agent,
                decoded,
                payload,
                &login_env,
                ingress_owner,
                mux_hint,
                recovered,
            )
        })
    }
}
