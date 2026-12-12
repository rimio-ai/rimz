//! Hook apply execution: single resident stream worker, SCM_RIGHTS descriptor handoff,
//! single-threaded poll exchange, one-shot crash recovery, and frame dispatch into lifecycle
//! handling.

use std::io::{self, Read};
use std::os::fd::{AsFd as _, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
    ControlPoll, FrameApplier, FrameAttempt, FrameClaim, frame_timestamp, is_replay,
    wait_for_apply, with_frame_env,
};

#[cfg(test)]
mod tests;

pub(super) const FOCUSED_PANE_BIND_TIMEOUT: Duration = Duration::from_millis(1_000);
const APPLY_TIMEOUT: Duration = Duration::from_secs(30);
const APPLY_RUN_CAP: usize = 256;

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
    let timeout = apply_timeout().min(deadline.saturating_duration_since(Instant::now()));
    anyhow::ensure!(!timeout.is_zero(), "hook drain deadline reached");
    let mut command = apply_command(store)?;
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

fn worker_cwd(store: &Store) -> PathBuf {
    if let Ok(record) = crate::workspace::record::read(&store.paths().workspace_record)
        && record.project_root.is_dir()
    {
        return record.project_root;
    }
    if store.runtime_paths().shared_root.is_dir() {
        return store.runtime_paths().shared_root.clone();
    }
    store.paths().root.clone()
}

fn apply_command(store: &Store) -> Result<std::process::Command> {
    let binary = crate::proc::rimz_exe();
    let mut command = crate::child_process::command(if binary.is_file() {
        binary
    } else {
        crate::utils::env::process::current_exe()?
    });
    command.args(["hooks", "apply"]);
    let log = crate::disk::capped_log::open(store.paths(), &store.paths().hook_drainer_log())?;
    super::apply_room_env(&mut command);
    command.current_dir(worker_cwd(store)).stderr(log);
    if let Some(ns) = crate::config::Isolation::current_mount_namespace() {
        command.env(crate::config::Isolation::HOST_MNT_NS_ENV, ns);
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

#[derive(Default)]
pub(super) struct ApplyWorker {
    worker: Option<StreamWorker>,
}

impl ApplyWorker {
    pub(super) fn close(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.close();
        }
    }

    pub(super) fn idle_poll(&mut self, limit: Duration) -> Option<(Duration, BorrowedFd<'_>)> {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.last_used.elapsed() >= limit)
        {
            self.close();
            return None;
        }
        self.worker.as_ref().map(|worker| {
            (
                limit.saturating_sub(worker.last_used.elapsed()),
                worker.stream.as_fd(),
            )
        })
    }
}

impl FrameApplier for ApplyWorker {
    fn apply(
        &mut self,
        store: &Store,
        frame: &HookIngress,
        claim: FrameClaim,
        lifetime: &WorkspaceLock,
        deadline: Instant,
        control: Option<&mut ControlPoll<'_>>,
    ) -> Result<HookReply> {
        let budget = deadline.saturating_duration_since(Instant::now());
        let attempt_deadline = || Instant::now() + budget;
        if claim.recovering {
            self.close();
            return process_in_child(
                store,
                frame,
                Some(claim.extent),
                lifetime,
                attempt_deadline(),
            );
        }
        let mapped = child_frame(store, frame)?;
        let mut outbound = serde_json::to_vec(&mapped)?;
        outbound.push(b'\n');
        let timeout = apply_timeout().min(budget);
        anyhow::ensure!(!timeout.is_zero(), "hook drain deadline reached");
        let cap = apply_run_cap();
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.applied >= cap)
        {
            self.close();
        }
        let mut worker = match self.worker.take() {
            Some(worker) => worker,
            None => StreamWorker::spawn(store, lifetime)?,
        };
        let exchange = match worker.exchange(
            &outbound,
            mapped.event_id.as_str(),
            Instant::now() + timeout,
            control,
        ) {
            Ok(exchange) => exchange,
            Err(error) => {
                worker.kill();
                return Err(error);
            }
        };
        match exchange {
            Exchange::Reply(reply) => {
                worker.applied += 1;
                worker.last_used = Instant::now();
                if worker.applied >= cap {
                    worker.close();
                } else {
                    self.worker = Some(worker);
                }
                Ok(reply)
            }
            Exchange::TimedOut => {
                let pid = worker.process.id();
                worker.kill();
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("hook apply worker {pid} timed out"),
                )
                .into())
            }
            Exchange::Ended => {
                worker.close();
                process_in_child(
                    store,
                    frame,
                    Some(claim.extent),
                    lifetime,
                    attempt_deadline(),
                )
            }
            Exchange::Garbled => {
                worker.kill();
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

impl Drop for ApplyWorker {
    fn drop(&mut self) {
        self.close();
    }
}

struct StreamWorker {
    process: std::process::Child,
    stream: std::os::unix::net::UnixStream,
    applied: usize,
    last_used: Instant,
}

#[derive(Debug, PartialEq)]
enum Exchange {
    Reply(HookReply),
    TimedOut,
    Ended,
    Garbled,
}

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

impl StreamWorker {
    fn spawn(store: &Store, lifetime: &WorkspaceLock) -> Result<Self> {
        use std::process::Stdio;

        let mut command = apply_command(store)?;
        let (sender, input) = std::os::unix::net::UnixStream::pair()?;
        let (stream, child_end) = std::os::unix::net::UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        command
            .arg("--stream")
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(input)))
            .stdout(Stdio::null());
        let process = command.spawn().context("spawning hook apply worker")?;
        sender.set_write_timeout(Some(apply_timeout()))?;
        if let Err(error) = send_descriptors(&sender, b'\n', &[lifetime.as_fd(), child_end.as_fd()])
        {
            debug!(%error, "hook apply worker took no descriptors");
        }
        Ok(Self {
            process,
            stream,
            applied: 0,
            last_used: Instant::now(),
        })
    }

    fn close(self) {
        drop(self.stream);
        let deadline = Instant::now() + apply_timeout();
        if let Err(error) = wait_for_apply(self.process, deadline) {
            warn!(%error, "hook apply worker did not exit at end of stream");
        }
    }

    fn kill(mut self) {
        drop(self.stream);
        if let Err(error) = self
            .process
            .kill()
            .and_then(|()| self.process.wait().map(drop))
        {
            warn!(%error, "hook apply worker could not be reaped");
        }
    }

    fn exchange(
        &mut self,
        outbound: &[u8],
        ingress: &str,
        deadline: Instant,
        mut control: Option<&mut ControlPoll<'_>>,
    ) -> Result<Exchange> {
        use std::io::Write as _;

        use nix::errno::Errno;
        use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

        let mut written = 0usize;
        let mut inbound = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            while written < outbound.len() {
                match self.stream.write(&outbound[written..]) {
                    Ok(0) => return Ok(Exchange::Ended),
                    Ok(count) => written += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return Ok(Exchange::Ended),
                }
            }
            loop {
                match self.stream.read(&mut chunk) {
                    Ok(0) => {
                        if let Some(end) = inbound.iter().position(|&byte| byte == b'\n') {
                            return Ok(if written == outbound.len() && end + 1 == inbound.len() {
                                reply_line(&inbound[..end], ingress)
                            } else {
                                Exchange::Garbled
                            });
                        }
                        return Ok(Exchange::Ended);
                    }
                    Ok(count) => {
                        inbound.extend_from_slice(&chunk[..count]);
                        if let Some(end) = inbound.iter().position(|&byte| byte == b'\n') {
                            return Ok(if written == outbound.len() && end + 1 == inbound.len() {
                                reply_line(&inbound[..end], ingress)
                            } else {
                                Exchange::Garbled
                            });
                        }
                        if inbound.len() > super::WIRE_LIMIT as usize {
                            return Ok(Exchange::Garbled);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return Ok(Exchange::Ended),
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(Exchange::TimedOut);
            }
            let stream_events = if written < outbound.len() {
                PollFlags::POLLIN | PollFlags::POLLOUT
            } else {
                PollFlags::POLLIN
            };
            let mut fds = Vec::new();
            fds.push(PollFd::new(self.stream.as_fd(), stream_events));
            if let Some(control) = control.as_deref() {
                control.push_poll_fds(&mut fds);
            }
            let timeout = PollTimeout::try_from(remaining).unwrap_or(PollTimeout::MAX);
            match poll(&mut fds, timeout) {
                Ok(0) | Err(Errno::EINTR) => continue,
                Ok(_) => {
                    let control_ready = fds[1..]
                        .iter()
                        .any(|fd| fd.revents().is_some_and(|flags| !flags.is_empty()));
                    drop(fds);
                    if control_ready && let Some(control) = control.as_deref_mut() {
                        control.service();
                    }
                }
                Err(error) => return Err(io::Error::from(error).into()),
            }
        }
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

fn apply_timeout() -> Duration {
    test_duration("RIMZ_TEST_HOOK_APPLY_TIMEOUT_MS", APPLY_TIMEOUT)
}

fn test_duration(name: &str, default: Duration) -> Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = crate::utils::env::var(name)
        .ok()
        .and_then(|raw| raw.parse().ok())
    {
        return Duration::from_millis(ms);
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
    let room = ApplyRoom::open(frame_root(&frame)?)?;
    let mut recovered = Vec::new();
    let redo = recover_from.is_some();
    if let Some(extent) = recover_from {
        let extent = serde_json::from_str(extent)?;
        let mut tail =
            crate::store::follow::LaunchTail::from_cursor(room.store.paths().clone(), extent);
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
            &room.store_for_frame(&frame)?,
            &frame,
            if replay { &recovered } else { &[] },
        )
    })
}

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
    let mut room: Option<ApplyRoom> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if frames.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let frame: HookIngress = serde_json::from_str(&line)?;
        let root = frame_root(&frame)?;
        let room = match &room {
            Some(room) => {
                anyhow::ensure!(
                    room.root == root,
                    "hook apply stream frame belongs to another room"
                );
                room
            }
            None => room.insert(ApplyRoom::open(root)?),
        };
        #[cfg(feature = "testkit")]
        anyhow::ensure!(
            !frame.env.contains_key("RIMZ_TEST_HOOK_APPLY_STREAM_FAIL"),
            "hook apply stream failpoint refused frame {}",
            frame.event_id
        );
        let reply = with_frame_env(&frame, FrameAttempt::First, || {
            process_frame(&room.store_for_frame(&frame)?, &frame, &[])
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

struct ApplyRoom {
    root: PathBuf,
    runtime_home: PathBuf,
    store: Store,
}

impl ApplyRoom {
    fn open(root: PathBuf) -> Result<Self> {
        let paths = crate::StatePaths::for_project_root(&root)?;
        Ok(Self {
            root,
            runtime_home: crate::disk::paths::runtime_home(),
            store: Self::open_existing_room(paths)?,
        })
    }

    fn store_for_frame(&self, frame: &HookIngress) -> Result<Store> {
        let id = frame.event_id.clone();
        if crate::disk::paths::runtime_home() == self.runtime_home {
            return Ok(self.store.for_hook_ingress(id, frame.ts));
        }
        Ok(Self::open_existing_room(self.store.paths().clone())?.for_hook_ingress(id, frame.ts))
    }

    fn open_existing_room(paths: crate::StatePaths) -> Result<Store> {
        let runtime = crate::RuntimePaths::for_state(&paths)?;
        Store::open_existing(paths, runtime).context("hook apply requires an existing room")
    }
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
        &frame.env,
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
