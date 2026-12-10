//! Hook apply execution: child pool, SCM_RIGHTS descriptor handoff, stream protocol, and frame
//! dispatch into lifecycle handling.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;
use tracing::{debug, warn};

use crate::Store;
use crate::agents::{AgentHookClass, HookIngressOwner, HookReply, definition_by_kind};
use crate::disk::lock::WorkspaceLock;
use crate::store::event::EventEnvelope;
use crate::store::ingress::HookIngress;
use crate::workspace::{self, WorkspaceResolver};

use super::lifecycle;
use super::proctree::sibling_agent_pins;
use super::{
    FrameApplier, FrameAttempt, FrameClaim, frame_timestamp, is_replay, wait_for_apply,
    with_frame_env,
};

#[cfg(test)]
mod tests;

pub(super) const FOCUSED_PANE_BIND_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(1_000);
const APPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Frames one stream apply child applies before it is closed: it bounds how long a child keeps
/// state it loaded once, such as the plugin registry.
const APPLY_RUN_CAP: usize = 256;
/// The most idle stream apply children one applier keeps, whatever the core count.
const APPLY_POOL_CAP_MAX: usize = 32;

fn process_in_child(
    store: &Store,
    frame: &HookIngress,
    recover_from: Option<crate::store::event_log::LogExtent>,
    lifetime: &WorkspaceLock,
    deadline: std::time::Instant,
) -> Result<HookReply> {
    use std::io::Write as _;
    use std::os::fd::AsFd;
    use std::process::Stdio;

    let frame = child_frame(store, frame)?;
    let timeout =
        apply_timeout().min(deadline.saturating_duration_since(std::time::Instant::now()));
    anyhow::ensure!(!timeout.is_zero(), "hook drain deadline reached");
    let mut command = apply_command(store, &frame)?;
    command.arg("--with-lifetime-lock");
    if let Some(extent) = recover_from {
        command
            .arg("--recover-from")
            .arg(serde_json::to_string(&extent)?);
    }
    let (mut sender, input) = std::os::unix::net::UnixStream::pair()?;
    sender.set_write_timeout(Some(timeout))?;
    let mut bytes = serde_json::to_vec(&frame)?;
    bytes.push(b'\n');
    command
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(input)))
        .stdout(Stdio::piped());
    let deadline = deadline.min(std::time::Instant::now() + timeout);
    let child = command.spawn().context("spawning hook apply child")?;
    let sent = send_descriptors(&sender, bytes[0], &[lifetime.as_fd()])
        .and_then(|()| Ok(sender.write_all(&bytes[1..])?));
    drop(sender);
    let output = wait_for_apply(child, deadline)?;
    sent?;
    anyhow::ensure!(
        output.status.success(),
        "hook apply child exited {}",
        output.status
    );
    if output.stdout.is_empty() {
        return Ok(HookReply::Silent);
    }
    Ok(HookReply::Json(serde_json::from_slice(&output.stdout)?))
}

const PAYLOAD_PATH_KEYS: [&str; 7] = [
    "cwd",
    "worktree_path",
    "transcript_path",
    "agent_transcript_path",
    "transcriptPath",
    "workspace_paths",
    "workspacePaths",
];

fn child_frame(store: &Store, frame: &HookIngress) -> Result<HookIngress> {
    let mut frame = frame.clone();
    map_sandbox_paths(store, &mut frame)?;
    if let Err(error) = std::fs::metadata(&frame.cwd) {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error.into());
        }
        frame.cwd = PathBuf::from(
            frame
                .env
                .get(workspace::ENV_PROJECT_ROOT)
                .context("hook apply requires a project root for a removed cwd")?,
        );
    }
    absolutize_payload_paths(&mut frame);
    Ok(frame)
}

fn absolutize_payload_paths(frame: &mut HookIngress) {
    if !frame.cwd.is_absolute() || frame.payload.trim().is_empty() {
        return;
    }
    let Ok(mut payload) = serde_json::from_str::<Value>(&frame.payload) else {
        return;
    };
    let Some(fields) = payload.as_object_mut() else {
        return;
    };
    let mut changed = false;
    for key in PAYLOAD_PATH_KEYS {
        let Some(value) = fields.get_mut(key) else {
            continue;
        };
        let values = match value {
            Value::Array(values) => values.as_mut_slice(),
            value => std::slice::from_mut(value),
        };
        for value in values {
            let Some(raw) = value.as_str() else {
                continue;
            };
            if raw.trim().is_empty() || Path::new(raw).is_absolute() {
                continue;
            }
            let joined = frame.cwd.join(raw);
            let resolved = crate::utils::env::absolute_path(&joined).unwrap_or(joined);
            *value = Value::String(resolved.display().to_string());
            changed = true;
        }
    }
    if changed && let Ok(serialized) = serde_json::to_string(&payload) {
        frame.payload = serialized;
    }
}

/// `hooks apply` under exactly the captured environment and cwd of `frame`, logging to the
/// drainer log.
fn apply_command(store: &Store, frame: &HookIngress) -> Result<std::process::Command> {
    let binary = crate::proc::rimz_exe();
    let mut command = crate::child_process::command(if binary.is_file() {
        binary
    } else {
        crate::utils::env::process::current_exe()?
    });
    command.args(["hooks", "apply"]);
    let log = crate::disk::capped_log::open(store.paths(), &store.paths().hook_drainer_log())?;
    crate::child_process::clear_env_preserving_coverage(&mut command);
    command.envs(&frame.env).current_dir(&frame.cwd).stderr(log);
    if let Some(ns) = crate::config::Isolation::current_mount_namespace() {
        command.env(crate::config::Isolation::HOST_MNT_NS_ENV, ns);
    }
    #[cfg(feature = "testkit")]
    if let Some(socket) =
        crate::utils::env::process::var_os("RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY")
    {
        command.env("RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY", socket);
    }
    Ok(command)
}

/// Send `byte` carrying `fds` by SCM_RIGHTS.
fn send_descriptors(
    sender: &std::os::unix::net::UnixStream,
    byte: u8,
    fds: &[std::os::fd::BorrowedFd<'_>],
) -> Result<()> {
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = rustix::net::SendAncillaryBuffer::new(&mut space);
    anyhow::ensure!(
        control.push(rustix::net::SendAncillaryMessage::ScmRights(fds)),
        "apply lock control buffer"
    );
    anyhow::ensure!(
        rustix::net::sendmsg(
            sender,
            &[io::IoSlice::new(&[byte])],
            &mut control,
            rustix::net::SendFlags::empty()
        )? == 1,
        "sending apply lifetime lock"
    );
    Ok(())
}

/// Receive the byte a drainer sent on `socket` and the descriptors it carried, each made
/// close-on-exec before anything here can spawn.
fn receive_descriptors_from(
    socket: impl std::os::fd::AsFd,
) -> Result<(u8, Vec<std::os::fd::OwnedFd>)> {
    let mut byte = [0];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = rustix::net::RecvAncillaryBuffer::new(&mut space);
    let received = rustix::net::recvmsg(
        socket,
        &mut [io::IoSliceMut::new(&mut byte)],
        &mut control,
        rustix::net::RecvFlags::empty(),
    )?;
    anyhow::ensure!(received.bytes == 1, "missing apply lifetime lock");
    let fds: Vec<_> = control
        .drain()
        .filter_map(|message| match message {
            rustix::net::RecvAncillaryMessage::ScmRights(fds) => Some(fds),
            _ => None,
        })
        .flatten()
        .collect();
    for fd in &fds {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
    }
    Ok((byte[0], fds))
}

/// The production applier: each first attempt goes to an idle `hooks apply --stream` child
/// spawned under an equal child environment, cwd, and cwd directory, or to a new one. Idle
/// children wait in a pool of at most [`apply_pool_cap`], which closes the child unused longest
/// to make room, and each child applies up to [`APPLY_RUN_CAP`] frames. Frames are applied one
/// at a time, a recovery runs with the pool empty, a timed-out apply closes the pool, and no
/// child outlives the applier.
#[derive(Default)]
pub(super) struct RunApplier {
    /// The idle children, the one unused longest first.
    pool: Vec<StreamChild>,
}

impl FrameApplier for RunApplier {
    fn apply(
        &mut self,
        store: &Store,
        frame: &HookIngress,
        claim: FrameClaim,
        lifetime: &WorkspaceLock,
        deadline: std::time::Instant,
    ) -> Result<HookReply> {
        // Each attempt is timed alone: the caller's window is re-anchored at the start of each
        // one, so closing pooled children or a failed stream attempt spends none of it.
        let budget = deadline.saturating_duration_since(std::time::Instant::now());
        let attempt_deadline = || std::time::Instant::now() + budget;
        if claim.recovering {
            close_children(std::mem::take(&mut self.pool));
            return process_in_child(
                store,
                frame,
                Some(claim.extent),
                lifetime,
                attempt_deadline(),
            );
        }
        let mapped = child_frame(store, frame)?;
        let directory = directory_id(&mapped.cwd)?;
        let timeout = apply_timeout().min(budget);
        anyhow::ensure!(!timeout.is_zero(), "hook drain deadline reached");
        let pooled = self.pool.iter().position(|child| {
            child.env == mapped.env && child.cwd == mapped.cwd && child.directory == directory
        });
        let mut pooled = pooled.map(|index| self.pool.remove(index));
        if pooled
            .as_ref()
            .is_some_and(|child| child.applied >= apply_run_cap())
        {
            close_children(pooled.take().into_iter().collect());
        }
        let mut child = match pooled {
            Some(child) => child,
            None => {
                let excess = self
                    .pool
                    .len()
                    .saturating_sub(apply_pool_cap().saturating_sub(1));
                close_children(self.pool.drain(..excess).collect());
                StreamChild::spawn(store, &mapped, directory, lifetime)?
            }
        };
        let exchange = child.exchange(&mapped, std::time::Instant::now() + timeout);
        let exchange = match exchange {
            Ok(exchange) => exchange,
            Err(error) => {
                self.pool.push(child);
                return Err(error);
            }
        };
        match exchange {
            Exchange::Reply(reply) => {
                child.applied += 1;
                self.pool.push(child);
                Ok(reply)
            }
            Exchange::TimedOut => {
                let pid = child.process.id();
                child.kill();
                close_children(std::mem::take(&mut self.pool));
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("hook apply child {pid} timed out"),
                )
                .into())
            }
            // The child may have died at any point of the frame, so the frame recovers from
            // its claim as a crashed attempt does. A child that ended its stream is exiting and
            // is reaped first, so its own error report reaches the drainer log.
            Exchange::Ended => {
                let mut closing = std::mem::take(&mut self.pool);
                closing.push(child);
                close_children(closing);
                process_in_child(
                    store,
                    frame,
                    Some(claim.extent),
                    lifetime,
                    attempt_deadline(),
                )
            }
            Exchange::Garbled => {
                child.kill();
                close_children(std::mem::take(&mut self.pool));
                process_in_child(
                    store,
                    frame,
                    Some(claim.extent),
                    lifetime,
                    attempt_deadline(),
                )
            }
        }
    }
}

/// Close every child's stream, then reap each, killing those that have not exited within one
/// apply timeout shared by all.
fn close_children(children: Vec<StreamChild>) {
    if children.is_empty() {
        return;
    }
    let processes: Vec<_> = children
        .into_iter()
        .map(|child| {
            drop(child.stream);
            child.process
        })
        .collect();
    let deadline = std::time::Instant::now() + apply_timeout();
    for process in processes {
        if let Err(error) = wait_for_apply(process, deadline) {
            warn!(%error, "hook apply stream child did not exit at end of stream");
        }
    }
}

impl Drop for RunApplier {
    fn drop(&mut self) {
        close_children(std::mem::take(&mut self.pool));
    }
}

struct StreamChild {
    process: std::process::Child,
    stream: io::BufReader<std::os::unix::net::UnixStream>,
    env: std::collections::BTreeMap<String, String>,
    cwd: PathBuf,
    /// The device and inode of `cwd` at spawn: the directory the child runs in.
    directory: (u64, u64),
    applied: usize,
}

#[derive(Debug, PartialEq)]
enum Exchange {
    Reply(HookReply),
    TimedOut,
    /// The stream ended or failed: the child is exiting.
    Ended,
    /// The child answered with a line that is not this frame's reply.
    Garbled,
}

fn directory_id(path: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;

    let metadata = std::fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// The exchange one reply line ends for the frame `ingress`: a missing `reply` is a silent reply.
fn reply_line(line: &[u8], ingress: &str) -> Exchange {
    let Ok(mut reply) = serde_json::from_slice::<serde_json::Map<String, Value>>(line) else {
        return Exchange::Garbled;
    };
    if reply.get("ingress").and_then(Value::as_str) != Some(ingress) {
        return Exchange::Garbled;
    }
    Exchange::Reply(match reply.remove("reply") {
        Some(value) => HookReply::Json(value),
        None => HookReply::Silent,
    })
}

/// Encode one stream reply line matching [`reply_line`] and write it whole to `writer`.
fn write_stream_reply(
    mut writer: impl io::Write,
    ingress: &crate::ids::EventId,
    reply: HookReply,
) -> Result<()> {
    let mut answer = serde_json::json!({ "ingress": ingress });
    if let HookReply::Json(value) = reply {
        answer["reply"] = value;
    }
    let mut bytes = serde_json::to_vec(&answer)?;
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    Ok(())
}

impl StreamChild {
    fn spawn(
        store: &Store,
        frame: &HookIngress,
        directory: (u64, u64),
        lifetime: &WorkspaceLock,
    ) -> Result<Self> {
        use std::os::fd::AsFd;
        use std::process::Stdio;

        let mut command = apply_command(store, frame)?;
        let (sender, input) = std::os::unix::net::UnixStream::pair()?;
        let (stream, child_end) = std::os::unix::net::UnixStream::pair()?;
        command
            .arg("--stream")
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(input)))
            .stdout(Stdio::null());
        let process = command.spawn().context("spawning hook apply child")?;
        sender.set_write_timeout(Some(apply_timeout()))?;
        // A child that took no descriptors exits on its closed stdin, which the first exchange
        // reads as the end of the stream.
        if let Err(error) = send_descriptors(&sender, b'\n', &[lifetime.as_fd(), child_end.as_fd()])
        {
            debug!(%error, "hook apply stream child took no descriptors");
        }
        Ok(Self {
            process,
            stream: io::BufReader::new(stream),
            env: frame.env.clone(),
            cwd: frame.cwd.clone(),
            directory,
            applied: 0,
        })
    }

    fn kill(mut self) {
        if let Err(error) = self
            .process
            .kill()
            .and_then(|()| self.process.wait().map(drop))
        {
            warn!(%error, "hook apply stream child could not be reaped");
        }
    }

    /// Send one frame and read its reply line by `deadline`.
    fn exchange(&mut self, frame: &HookIngress, deadline: std::time::Instant) -> Result<Exchange> {
        use std::io::{BufRead as _, Write as _};

        let timed_out = |error: &io::Error| {
            matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        };
        let mut bytes = serde_json::to_vec(frame)?;
        bytes.push(b'\n');
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Ok(Exchange::TimedOut);
        }
        self.stream.get_ref().set_write_timeout(Some(remaining))?;
        if let Err(error) = self.stream.get_ref().write_all(&bytes) {
            return Ok(if timed_out(&error) {
                Exchange::TimedOut
            } else {
                Exchange::Ended
            });
        }
        let mut line = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Ok(Exchange::TimedOut);
            }
            self.stream.get_ref().set_read_timeout(Some(remaining))?;
            let buffer = match self.stream.fill_buf() {
                Ok(buffer) => buffer,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if timed_out(&error) => return Ok(Exchange::TimedOut),
                Err(_) => return Ok(Exchange::Ended),
            };
            if buffer.is_empty() {
                return Ok(Exchange::Ended);
            }
            if let Some(end) = buffer.iter().position(|&byte| byte == b'\n') {
                line.extend_from_slice(&buffer[..end]);
                self.stream.consume(end + 1);
                break;
            }
            line.extend_from_slice(buffer);
            let read = buffer.len();
            self.stream.consume(read);
        }
        Ok(reply_line(&line, frame.event_id.as_str()))
    }
}

fn apply_run_cap() -> usize {
    #[cfg(feature = "testkit")]
    if let Some(cap) = crate::utils::env::var("RIMZ_TEST_HOOK_APPLY_RUN_CAP")
        .ok()
        .and_then(|raw| raw.parse().ok())
    {
        return cap;
    }
    APPLY_RUN_CAP
}

/// The most idle stream children one applier keeps: [`pool_cap`] of the cores this process may
/// run on.
fn apply_pool_cap() -> usize {
    #[cfg(feature = "testkit")]
    if let Some(cap) = crate::utils::env::var("RIMZ_TEST_HOOK_APPLY_POOL_CAP")
        .ok()
        .and_then(|raw| raw.parse().ok())
    {
        return cap;
    }
    pool_cap(
        std::thread::available_parallelism()
            .map(|cores| cores.get())
            .unwrap_or(4),
    )
}

fn pool_cap(cores: usize) -> usize {
    (2 * cores + 1).min(APPLY_POOL_CAP_MAX)
}

fn apply_timeout() -> std::time::Duration {
    test_duration("RIMZ_TEST_HOOK_APPLY_TIMEOUT_MS", APPLY_TIMEOUT)
}

/// A product duration, replaced under `testkit` by the milliseconds in `name`.
fn test_duration(name: &str, default: std::time::Duration) -> std::time::Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = crate::utils::env::var(name)
        .ok()
        .and_then(|raw| raw.parse().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    #[cfg(not(feature = "testkit"))]
    let _ = name;
    default
}

fn map_sandbox_paths(store: &Store, frame: &mut HookIngress) -> Result<()> {
    if !crate::config::Isolation::ambient(&frame.env)
        .is_some_and(crate::config::Isolation::is_scoped)
    {
        return Ok(());
    }
    let view = crate::sandbox::TmpView::current(
        crate::config::Isolation::Scoped,
        frame.env.get("RIMZ_AGENT_NAME").map(String::as_str),
        store.paths(),
    );
    let rebound: Vec<PathBuf> = serde_json::from_str(
        frame
            .env
            .get(crate::config::Isolation::SCOPED_HOST_PATHS_ENV)
            .context("sandbox hook requires RIMZ_SANDBOX_HOST_PATHS")?,
    )?;
    let caller_view = crate::sandbox::CallerView {
        temp_unit_dir: Some(view.unit_dir().to_path_buf()),
        host_bound_paths: rebound,
    };
    frame.cwd = caller_view.map_path(&frame.cwd);
    caller_view
        .map_env_map(&mut frame.env)
        .map_err(|msg| anyhow::anyhow!(msg))?;
    let mut payload: Value = if frame.payload.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&frame.payload)?
    };
    if let Some(fields) = payload.as_object_mut() {
        for key in PAYLOAD_PATH_KEYS {
            if let Some(value) = fields.get_mut(key) {
                let values = match value {
                    Value::Array(values) => values.as_mut_slice(),
                    value => std::slice::from_mut(value),
                };
                for value in values {
                    if let Some(path) = value.as_str().filter(|path| Path::new(path).is_absolute())
                    {
                        *value = Value::String(
                            caller_view.map_path(Path::new(path)).display().to_string(),
                        );
                    }
                }
            }
        }
    }
    frame.payload = serde_json::to_string(&payload)?;
    Ok(())
}

/// Apply one frame read from `input` (optionally receiving the drainer's lifetime lock by
/// SCM_RIGHTS before reading) and return its reply for the CLI to emit on stdout.
pub fn apply_stdin(
    input: impl std::os::fd::AsFd + Read,
    recover_from: Option<&str>,
    with_lifetime_lock: bool,
) -> Result<HookReply> {
    let mut prefix = Vec::new();
    let _lifetime = if with_lifetime_lock {
        let (byte, fds) = receive_descriptors_from(&input)?;
        let lock = fds
            .into_iter()
            .next()
            .context("missing apply lifetime lock descriptor")?;
        prefix.push(byte);
        Some(lock)
    } else {
        None
    };
    let mut frame: HookIngress =
        serde_json::from_reader(io::BufReader::new(io::Cursor::new(prefix).chain(input)))?;
    let root = frame_root(&frame)?;
    let store = open_room(&root)?;
    let mut recovered = Vec::new();
    let redo = recover_from.is_some();
    if let Some(extent) = recover_from {
        let extent = serde_json::from_str(extent)?;
        let mut tail = crate::store::follow::LaunchTail::from_cursor(store.paths().clone(), extent);
        for warning in tail.poll(|event| {
            if event.ingress.as_ref() == Some(&frame.event_id) {
                recovered.push(event);
            }
        })? {
            warn!(%warning, "hook drain recovery");
        }
    }
    let replay = recovered.iter().any(|event| {
        matches!(
            event.kind(),
            crate::store::event::EventKind::AgentLifecycle(_)
        )
    });
    // A claim the crashed attempt already recorded is not recorded again.
    if recovered.iter().any(|event| {
        matches!(
            event.kind(),
            crate::store::event::EventKind::AgentSoftCompactClaimed(_)
        )
    }) {
        frame.soft_compact_claim = None;
    }
    let attempt = match (redo, replay) {
        (_, true) => FrameAttempt::Replay,
        (true, false) => FrameAttempt::Redo,
        (false, false) => FrameAttempt::First,
    };
    with_frame_env(&frame, attempt, || {
        process_frame(
            &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
            &frame,
            if replay { &recovered } else { &[] },
        )
    })
}

/// Apply each frame read from the stream the drainer sent over `input`, as a first attempt on
/// this thread, answering each with one line; see `StreamChild::exchange` for the reader.
pub fn apply_stream(input: impl std::os::fd::AsFd) -> Result<()> {
    use std::io::BufRead as _;

    let (byte, fds) = receive_descriptors_from(input)?;
    anyhow::ensure!(byte == b'\n', "unexpected apply stream preamble");
    let mut fds = fds.into_iter();
    let (Some(_lifetime), Some(stream), None) = (fds.next(), fds.next(), fds.next()) else {
        anyhow::bail!("hook apply stream requires the lifetime lock and stream descriptors");
    };
    let stream = std::os::unix::net::UnixStream::from(stream);
    let mut frames = io::BufReader::new(&stream);
    let mut room: Option<(PathBuf, Store)> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if frames.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let frame: HookIngress = serde_json::from_str(&line)?;
        let root = frame_root(&frame)?;
        let store = match &room {
            Some((opened, store)) => {
                anyhow::ensure!(
                    *opened == root,
                    "hook apply stream frame belongs to another room"
                );
                store
            }
            None => &room.insert((root.clone(), open_room(&root)?)).1,
        };
        #[cfg(feature = "testkit")]
        anyhow::ensure!(
            crate::utils::env::var_os("RIMZ_TEST_HOOK_APPLY_STREAM_FAIL").is_none(),
            "hook apply stream failpoint refused frame {}",
            frame.event_id
        );
        let reply = with_frame_env(&frame, FrameAttempt::First, || {
            process_frame(
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                &frame,
                &[],
            )
        })?;
        write_stream_reply(&stream, &frame.event_id, reply)?;
    }
}

fn frame_root(frame: &HookIngress) -> Result<PathBuf> {
    frame
        .env
        .get(workspace::ENV_WORKSPACE_ID)
        .zip(frame.env.get(workspace::ENV_PROJECT_ROOT))
        .and_then(|(id, root)| workspace::verify_pin(id, Path::new(root)))
        .context("hook apply requires verified workspace pins")
}

fn open_room(root: &Path) -> Result<Store> {
    let paths = crate::StatePaths::for_project_root(root)?;
    let runtime = crate::RuntimePaths::for_state(&paths)?;
    Store::open_existing(paths, runtime).context("hook apply requires an existing room")
}

pub fn process_frame(
    store: &Store,
    frame: &HookIngress,
    recovered: &[EventEnvelope],
) -> Result<HookReply> {
    let agent = definition_by_kind(frame.source.as_str())?;
    let owner = HookIngressOwner {
        pid: frame
            .env
            .get("RIMZ_AGENT_PID")
            .and_then(|pid| pid.parse().ok()),
        kind: serde_json::from_value(Value::String(
            frame
                .env
                .get("RIMZ_HOOK_OWNER_KIND")
                .cloned()
                .unwrap_or_else(|| "agent".to_owned()),
        ))?,
    };
    let workspace = WorkspaceResolver::resolve_hook(
        &frame.cwd,
        // The frontend has already rejected ambient daemon pins and selected this room.
        false,
        &frame.env,
        &|cwd| sibling_agent_pins(frame.source.as_str(), cwd),
    )?;
    anyhow::ensure!(
        workspace.workspace_id == store.paths().workspace_id,
        "hook frame resolved outside its ingress room"
    );
    // A replayed frame already recorded its claim before the crashed attempt's lifecycle.
    if let Some(claim) = &frame.soft_compact_claim
        && !is_replay()
    {
        record_reminder_claim(store, &workspace.session_name, &frame.source, claim);
    }
    let payload: Value = if frame.payload.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&frame.payload)?
    };
    let event_name = frame
        .event
        .as_deref()
        .or_else(|| {
            payload
                .get("hook_event_name")
                .or_else(|| payload.get("hookEventName"))
                .and_then(Value::as_str)
        })
        .unwrap_or("unknown");
    let mut decoded = agent.decode_hook(event_name, &payload, &frame.env)?;
    if decoded.class() == AgentHookClass::AwaitingUser && !agent.spec().capabilities.native_ask_ui {
        return Ok(decoded.reply().clone());
    }
    lifecycle::handle_lifecycle_frame(
        &workspace,
        &frame.cwd,
        store,
        agent,
        &mut decoded,
        &payload,
        owner,
        workspace.mux_hint,
        recovered,
    )
}

/// Records a smart-compaction reminder a hook claimed and attached: the claim event the fold
/// reads to spend its rung, and the assist record. A failed append leaves the rung unspent in the
/// fold. The host's armed record keeps it from arming again only while the reminder stays due: a
/// pass that finds it not due (a turn end, a wait on the user, a capacity block) removes the
/// record, and the rung can arm again later in the epoch.
fn record_reminder_claim(
    store: &Store,
    session_name: &str,
    kind: &crate::ids::AgentKind,
    claim: &crate::store::event::SoftCompactClaim,
) {
    use crate::harness::assist_log::{Assist, AssistRecord};

    let event = EventEnvelope::agent_soft_compact_claimed(
        store.paths().workspace_id.clone(),
        session_name,
        kind,
        claim,
    );
    let error = store.append_event(&event).err().map(|error| {
        warn!(%error, agent = %claim.agent_id, "hooks apply: failed to record the reminder claim");
        error.to_string()
    });
    crate::harness::assist_log::append(&AssistRecord {
        at: frame_timestamp(),
        assist: Assist::SoftCompact {
            kind: kind.clone(),
            agent_id: claim.agent_id.clone(),
            label: claim.label.clone(),
            threshold: claim.threshold,
            occupied_tokens: claim.occupied_tokens,
            message_id: None,
            rung: Some(claim.rung),
            delivered: true,
            error,
        },
    });
}
