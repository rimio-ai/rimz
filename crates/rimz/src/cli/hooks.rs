//! Hook subcommands. Installed hooks `exec` into these — stdout is the
//! agent decision channel; stderr is for diagnostics. The CLI marks the
//! whole subtree `hide = true` because users don't run it by hand.
//!
//! Ask hooks queue their payload and return the agent-native neutral no-op.
//! The drainer records `Waiting` when the agent has its own prompt surface;
//! the agent's UI stays the answer surface.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde_json::Value;
use tracing::{debug, warn};

use super::{GlobalFlags, open_existing_store};
use rimz::Store;
use rimz::agents::lifecycle::LifecycleSignal;
use rimz::agents::{
    AgentDefinition, AgentHookClass, AgentLifecycleObservation, HookIngressAcceptance,
    HookIngressDecision, HookOutput, definition_by_kind,
};
use rimz::disk::lock::{SharedAppendLock, WorkspaceLock};
use rimz::harness::hook_drain;
use rimz::ids::{EventId, MuxName, PaneId};
use rimz::store::ingress::{self, HookIngress};
use rimz::store::writer::AgentLifecycleIntent;
use rimz::workspace::{self, ResolvedWorkspace, WorkspaceResolver};

mod binding;
mod hook_install;
mod install;
mod lifecycle;
mod owner;
mod proctree;

#[cfg(test)]
mod tests;

use binding::{enrich_pane_stamp_from_cache, recover_focused_pane_binding};
pub(in crate::cli) use hook_install::{
    HookInstallMode, ensure_detected_agent_hooks, install_hooks_quietly,
};
pub(crate) use install::uninstall_managed_hooks;
use install::{run_install, run_uninstall};
pub(in crate::cli) use lifecycle::entry_lane_name;
use owner::{HookAgentPid, attach_agent_owner, attach_agent_pane, hook_agent_pid};
use proctree::sibling_agent_pins;
pub(super) const FOCUSED_PANE_BIND_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(1_000);
/// How long Antigravity and later prompt-context replies (for delivered stage notices)
/// wait for the drainer before they return neutral on a miss; a first prompt's
/// Environment block is built here in the frontend.
const REPLY_WAIT: std::time::Duration = std::time::Duration::from_millis(1_200);
/// Sampling window for high-rate nested tool hooks, per session and class.
const HOOK_SAMPLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);
const APPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Frames one stream apply child applies before it is closed: it bounds how long a child keeps
/// state it loaded once, such as the plugin registry.
const APPLY_RUN_CAP: usize = 256;
/// The most idle stream apply children one applier keeps, whatever the core count.
const APPLY_POOL_CAP_MAX: usize = 32;
#[derive(Debug, Args)]
pub struct HooksArgs {
    #[command(subcommand)]
    command: HooksSubcmd,
}

#[derive(Debug, Subcommand)]
enum HooksSubcmd {
    /// Receive a hook payload on stdin and route it through the agent
    /// adapter. Prints the agent-native stdout payload.
    #[command(hide = true)]
    Feed {
        #[arg(long)]
        source: String,
        /// Optional explicit event name. If absent, parsed from the payload.
        #[arg(long)]
        event: Option<String>,
    },
    #[command(hide = true)]
    Drain {
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        once: bool,
    },
    #[command(hide = true)]
    Apply {
        #[arg(long)]
        recover_from: Option<String>,
        #[arg(long)]
        with_lifetime_lock: bool,
        #[arg(long, conflicts_with_all = ["recover_from", "with_lifetime_lock"])]
        stream: bool,
    },
    /// Install the adapter's hooks into the agent's per-user config file.
    /// Pass --dry-run to preview the config diff without writing files.
    /// Visible top-level command (not hidden) — the help text doubles as the
    /// install instruction.
    Install {
        /// Preview the hook config diff without writing files.
        #[arg(long)]
        dry_run: bool,
        /// Agent kind. Omit to install every detected agent.
        agent: Option<String>,
    },
    /// Remove the adapter's RimZ-managed hook block.
    Uninstall {
        /// Agent kind. Omit to remove every RimZ-managed hook set.
        agent: Option<String>,
    },
}

impl HooksArgs {
    #[cfg(unix)]
    pub(super) fn restore_owner_env(&self) -> io::Result<()> {
        use std::os::unix::process::CommandExt;

        let HooksSubcmd::Feed { source, .. } = &self.command else {
            return Ok(());
        };
        let Some(env) = rimz::agents::definition::hook_owner_env(source)? else {
            return Ok(());
        };
        let mut command = std::process::Command::new(std::env::current_exe()?);
        rimz::child_process::clear_env_preserving_coverage(&mut command);
        Err(command.args(std::env::args_os().skip(1)).envs(env).exec())
    }

    /// The low-cardinality command label and the agent it acts on — the hook
    /// `source` for `feed`, the named agent for install/uninstall — for the
    /// Sentry command scope.
    pub(crate) fn scope(&self) -> (&'static str, Option<&str>) {
        match &self.command {
            HooksSubcmd::Feed { source, .. } => ("hooks feed", Some(source.as_str())),
            HooksSubcmd::Drain { .. } => ("hooks drain", None),
            HooksSubcmd::Apply { .. } => ("hooks apply", None),
            HooksSubcmd::Install { agent, .. } => ("hooks install", agent.as_deref()),
            HooksSubcmd::Uninstall { agent } => ("hooks uninstall", agent.as_deref()),
        }
    }
}

pub fn run(args: HooksArgs, globals: &GlobalFlags) -> Result<()> {
    match args.command {
        HooksSubcmd::Feed { source, event } => run_feed(source, event, globals),
        HooksSubcmd::Drain { project_root, once } => run_drain(project_root, once),
        HooksSubcmd::Apply { stream: true, .. } => run_apply_stream(),
        HooksSubcmd::Apply {
            recover_from,
            with_lifetime_lock,
            stream: false,
        } => run_apply(recover_from, with_lifetime_lock),
        HooksSubcmd::Install { agent, dry_run } => run_install(agent, dry_run),
        HooksSubcmd::Uninstall { agent } => run_uninstall(agent),
    }
}

pub(super) fn register_drainer() {
    hook_drain::register_applier(|| Box::<RunApplier>::default());
}

#[cfg(test)]
pub(super) fn register_test_drainer() {
    hook_drain::register_processor(|store, frame, _, _, _| {
        hook_drain::with_frame_env(frame, hook_drain::FrameAttempt::First, || {
            process_frame(
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                frame,
                &[],
            )
        })
    });
}

fn process_in_child(
    store: &Store,
    frame: &HookIngress,
    recover_from: Option<rimz::store::event_log::LogExtent>,
    lifetime: &WorkspaceLock,
    deadline: std::time::Instant,
) -> Result<rimz::agents::HookReply> {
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
    let output = hook_drain::wait_for_apply(child, deadline)?;
    sent?;
    anyhow::ensure!(
        output.status.success(),
        "hook apply child exited {}",
        output.status
    );
    if output.stdout.is_empty() {
        return Ok(rimz::agents::HookReply::Silent);
    }
    Ok(rimz::agents::HookReply::Json(serde_json::from_slice(
        &output.stdout,
    )?))
}

/// The frame as its apply child runs it: sandbox paths mapped to the host, and a removed cwd
/// replaced by the project root.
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
    Ok(frame)
}

/// `hooks apply` under exactly the captured environment and cwd of `frame`, logging to the
/// drainer log.
fn apply_command(store: &Store, frame: &HookIngress) -> Result<std::process::Command> {
    let binary = rimz::proc::rimz_exe();
    let mut command = std::process::Command::new(if binary.is_file() {
        binary
    } else {
        std::env::current_exe()?
    });
    command.args(["hooks", "apply"]);
    let log = rimz::disk::capped_log::open(store.paths(), &store.paths().hook_drainer_log())?;
    rimz::child_process::clear_env_preserving_coverage(&mut command);
    command.envs(&frame.env).current_dir(&frame.cwd).stderr(log);
    if let Some(ns) = rimz::config::Isolation::current_mount_namespace() {
        command.env(rimz::config::Isolation::HOST_MNT_NS_ENV, ns);
    }
    #[cfg(feature = "testkit")]
    if let Some(socket) = std::env::var_os("RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY") {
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

/// Receive the byte a drainer sent on stdin and the descriptors it carried, each made
/// close-on-exec before anything here can spawn.
fn receive_descriptors() -> Result<(u8, Vec<std::os::fd::OwnedFd>)> {
    let mut byte = [0];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = rustix::net::RecvAncillaryBuffer::new(&mut space);
    let received = rustix::net::recvmsg(
        io::stdin(),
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
struct RunApplier {
    /// The idle children, the one unused longest first.
    pool: Vec<StreamChild>,
}

impl hook_drain::FrameApplier for RunApplier {
    fn apply(
        &mut self,
        store: &Store,
        frame: &HookIngress,
        claim: hook_drain::FrameClaim,
        lifetime: &WorkspaceLock,
        deadline: std::time::Instant,
    ) -> Result<rimz::agents::HookReply> {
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
    let processes: Vec<_> = children
        .into_iter()
        .map(|child| {
            drop(child.stream);
            child.process
        })
        .collect();
    let deadline = std::time::Instant::now() + apply_timeout();
    for process in processes {
        if let Err(error) = hook_drain::wait_for_apply(process, deadline) {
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
    Reply(rimz::agents::HookReply),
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
        Some(value) => rimz::agents::HookReply::Json(value),
        None => rimz::agents::HookReply::Silent,
    })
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
    if let Some(cap) = std::env::var("RIMZ_TEST_HOOK_APPLY_RUN_CAP")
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
    if let Some(cap) = std::env::var("RIMZ_TEST_HOOK_APPLY_POOL_CAP")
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

fn reply_wait() -> std::time::Duration {
    test_duration("RIMZ_TEST_HOOK_REPLY_WAIT_MS", REPLY_WAIT)
}

fn hook_sample_window() -> std::time::Duration {
    test_duration("RIMZ_TEST_HOOK_SAMPLE_WINDOW_MS", HOOK_SAMPLE_WINDOW)
}

/// A product duration, replaced under `testkit` by the milliseconds in `name`.
fn test_duration(name: &str, default: std::time::Duration) -> std::time::Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = std::env::var(name).ok().and_then(|raw| raw.parse().ok()) {
        return std::time::Duration::from_millis(ms);
    }
    #[cfg(not(feature = "testkit"))]
    let _ = name;
    default
}

fn map_sandbox_paths(store: &Store, frame: &mut HookIngress) -> Result<()> {
    if !rimz::config::Isolation::ambient(&frame.env).is_some_and(rimz::config::Isolation::is_scoped)
    {
        return Ok(());
    }
    let view = rimz::sandbox::TmpView::current(
        rimz::config::Isolation::Scoped,
        frame.env.get("RIMZ_AGENT_NAME").map(String::as_str),
        store.paths(),
    );
    let rebound: Vec<PathBuf> = serde_json::from_str(
        frame
            .env
            .get(rimz::config::Isolation::SCOPED_HOST_PATHS_ENV)
            .context("sandbox hook requires RIMZ_SANDBOX_HOST_PATHS")?,
    )?;
    let caller_view = rimz::sandbox::CallerView {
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
        for key in [
            "cwd",
            "worktree_path",
            "transcript_path",
            "agent_transcript_path",
            "transcriptPath",
            "workspace_paths",
            "workspacePaths",
        ] {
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

fn run_apply(recover_from: Option<String>, with_lifetime_lock: bool) -> Result<()> {
    let mut prefix = Vec::new();
    let _lifetime = if with_lifetime_lock {
        let (byte, fds) = receive_descriptors()?;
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
        serde_json::from_reader(io::Cursor::new(prefix).chain(io::stdin().lock()))?;
    let root = frame_root(&frame)?;
    let store = open_room(&root)?;
    let mut recovered = Vec::new();
    let redo = recover_from.is_some();
    if let Some(extent) = recover_from {
        let extent = serde_json::from_str(&extent)?;
        let mut tail = rimz::store::follow::LaunchTail::from_cursor(store.paths().clone(), extent);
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
            rimz::store::event::EventKind::AgentLifecycle(_)
        )
    });
    // A claim the crashed attempt already recorded is not recorded again.
    if recovered.iter().any(|event| {
        matches!(
            event.kind(),
            rimz::store::event::EventKind::AgentSoftCompactClaimed(_)
        )
    }) {
        frame.soft_compact_claim = None;
    }
    let attempt = match (redo, replay) {
        (_, true) => hook_drain::FrameAttempt::Replay,
        (true, false) => hook_drain::FrameAttempt::Redo,
        (false, false) => hook_drain::FrameAttempt::First,
    };
    let reply = hook_drain::with_frame_env(&frame, attempt, || {
        process_frame(
            &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
            &frame,
            if replay { &recovered } else { &[] },
        )
    })?;
    emit_reply(&reply)
}

/// Apply each frame read from the stream the drainer sent, as a first attempt on this thread,
/// answering each with one line; see [`StreamChild::exchange`] for the reader.
fn run_apply_stream() -> Result<()> {
    use std::io::{BufRead as _, Write as _};

    let (byte, fds) = receive_descriptors()?;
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
            std::env::var_os("RIMZ_TEST_HOOK_APPLY_STREAM_FAIL").is_none(),
            "hook apply stream failpoint refused frame {}",
            frame.event_id
        );
        let reply = hook_drain::with_frame_env(&frame, hook_drain::FrameAttempt::First, || {
            process_frame(
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                &frame,
                &[],
            )
        })?;
        let mut answer = serde_json::json!({ "ingress": frame.event_id });
        if let rimz::agents::HookReply::Json(value) = reply {
            answer["reply"] = value;
        }
        let mut bytes = serde_json::to_vec(&answer)?;
        bytes.push(b'\n');
        (&stream).write_all(&bytes)?;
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
    let paths = rimz::StatePaths::for_project_root(root)?;
    let runtime = rimz::RuntimePaths::for_state(&paths)?;
    Store::open_existing(paths, runtime).context("hook apply requires an existing room")
}

fn run_drain(project_root: PathBuf, once: bool) -> Result<()> {
    let workspace =
        WorkspaceResolver::resolve_participant(&project_root, Some(project_root.clone()))?;
    let store =
        open_existing_store(&workspace)?.context("hook drainer requires an existing room")?;
    if once {
        let wait = test_duration(
            "RIMZ_TEST_HOOK_DRAIN_ONCE_WAIT_MS",
            std::time::Duration::from_secs(30),
        );
        rimz::harness::hook_drain::drain_through(&store, 0, None, wait)?;
    } else {
        rimz::disk::capped_log::watch_own_stderr(store.paths(), &store.paths().hook_drainer_log());
        rimz::harness::hook_drain::run(&store)?;
    }
    Ok(())
}

fn process_frame(
    store: &Store,
    frame: &rimz::store::ingress::HookIngress,
    recovered: &[rimz::store::event::EventEnvelope],
) -> Result<rimz::agents::HookReply> {
    let agent = definition_by_kind(frame.source.as_str())?;
    let owner = rimz::agents::HookIngressOwner {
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
        && !hook_drain::is_replay()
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
    let globals = GlobalFlags {
        mux: workspace.mux_hint,
        zellij: false,
        tmux: false,
        root: None,
        color: super::ColorWhen::Auto,
    };
    lifecycle::handle_lifecycle_frame(
        &workspace,
        &frame.cwd,
        store,
        agent,
        &mut decoded,
        &payload,
        owner,
        &globals,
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
    kind: &rimz::ids::AgentKind,
    claim: &rimz::store::event::SoftCompactClaim,
) {
    use rimz::harness::assist_log::{Assist, AssistRecord};

    let event = rimz::store::event::EventEnvelope::agent_soft_compact_claimed(
        store.paths().workspace_id.clone(),
        session_name,
        kind,
        claim,
    );
    let error = store.append_event(&event).err().map(|error| {
        warn!(%error, agent = %claim.agent_id, "hooks apply: failed to record the reminder claim");
        error.to_string()
    });
    rimz::harness::assist_log::append(&AssistRecord {
        at: hook_drain::frame_timestamp(),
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

fn run_feed(source: String, event: Option<String>, globals: &GlobalFlags) -> Result<()> {
    let result = run_feed_inner(source.clone(), event.clone(), globals);
    if let Err(error) = &result {
        rimz::diag::hook_feed::append(&rimz::diag::hook_feed::Record {
            at: jiff::Timestamp::now(),
            source,
            event,
            error: format!("{error:#}"),
        });
    }
    result
}

fn run_feed_inner(source: String, event: Option<String>, globals: &GlobalFlags) -> Result<()> {
    let resolved_agent_pid = hook_agent_pid(&source);
    let raw_agent_pid = resolved_agent_pid.map(HookAgentPid::pid);
    let adapter = definition_by_kind(&source);
    let ingress = adapter
        .as_ref()
        .ok()
        .map(|adapter| adapter.hook_ingress(raw_agent_pid));
    if let Some(HookIngressDecision::Ignore(reason)) = ingress.as_ref() {
        debug!(
            source = %source,
            reason = reason.as_str(),
            "hooks feed: suppressed by adapter ingress policy",
        );
        return Ok(());
    }

    let agent = match adapter {
        Ok(agent) => agent,
        Err(err)
            if rimz::agents::plugins::loaded()
                .errors
                .iter()
                .any(|load_error| load_error.kind_hint.as_deref() == Some(source.as_str())) =>
        {
            warn!(source, error = %err, "hooks feed: invalid agent plugin skipped");
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let acceptance = match ingress {
        Some(HookIngressDecision::Accept(acceptance)) => acceptance,
        Some(HookIngressDecision::Ignore(_)) => return Ok(()),
        None => HookIngressAcceptance::agent(raw_agent_pid),
    };
    let mut ingress_owner = acceptance.owner;
    let scan = |cwd: &Path| sibling_agent_pins(&source, cwd);
    // A daemon's environment is unattributable: it can carry a valid workspace
    // pin for the unrelated room that launched the shared daemon. Daemon-owned
    // hooks never consult it. Pane-owned hooks keep the env pin first and use
    // sibling recovery when a daemon route cannot be classified.
    let mut env = hook_drain::capture_ingress_env(ingress_owner);
    let pinned_root = (globals.root.is_none()
        && ingress_owner.kind != rimz::RuntimeOwnerKind::Daemon)
        .then(|| {
            workspace::verify_pin(
                env.get(workspace::ENV_WORKSPACE_ID)?,
                Path::new(env.get(workspace::ENV_PROJECT_ROOT)?),
            )
        })
        .flatten();
    let project_root = if let Some(root) = pinned_root {
        root
    } else if ingress_owner.kind == rimz::RuntimeOwnerKind::Daemon {
        WorkspaceResolver::resolve_daemon_participant_with_pin_recovery(
            ".",
            globals.root.clone(),
            &scan,
        )?
        .project_root
    } else {
        WorkspaceResolver::resolve_participant_with_pin_recovery(".", globals.root.clone(), &scan)?
            .project_root
    };
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .context("reading hook stdin")?;
    let payload: Value = if buf.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&buf).context("parsing hook payload")?
    };
    if agent.is_foreign_hook_payload(&payload) {
        return Ok(());
    }
    let event_name = event
        .or_else(|| {
            payload
                .get("hook_event_name")
                .or_else(|| payload.get("hookEventName"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let mut reply = agent.payload_hook_reply(&event_name, &payload);
    let paths = rimz::StatePaths::for_project_root(&project_root)?;
    let runtime = rimz::RuntimePaths::for_state(&paths)?;
    let Some(store) = Store::open_existing(paths, runtime) else {
        warn!(
            "rimz hooks feed: no room at {}; ignoring {} (run `rimz start` there)",
            project_root.display(),
            event_name,
        );
        return emit_reply(&reply);
    };
    // A hook without `RIMZ_AGENT_PID` must not adopt an ancestor from another
    // verified room in the same state world (such as a host agent pane above
    // `xtask sandbox in`). Clear the owner pid and `RIMZ_AGENT_PID` before
    // building the ingress frame so replay copies neither liveness nor env.
    if matches!(resolved_agent_pid, Some(HookAgentPid::Ancestor(_)))
        && ingress_owner.kind != rimz::RuntimeOwnerKind::Daemon
        && ingress_owner.pid.is_some_and(|pid| {
            !proctree::ancestor_matches_workspace(pid, &store.paths().workspace_id)
        })
    {
        ingress_owner.pid = None;
        env.remove("RIMZ_AGENT_PID");
    }
    env.extend(workspace::pin_env(
        &store.paths().workspace_id,
        &project_root,
    ));
    let reminder = claim_reminder(&store, agent, ingress_owner.kind, &event_name, &payload);
    let sampled_class = agent.sampled_hook_class(&event_name, &payload);
    let session = payload_session(&payload)
        .map(str::trim)
        .filter(|session| !session.is_empty());
    let now = jiff::Timestamp::now();
    let kind = agent.spec().kind_id();
    if let (Some(class), Some(session)) = (sampled_class.as_deref(), session) {
        if reminder.is_some() {
            ingress::record_sampled(store.runtime_paths(), &kind, session, class, now);
        } else if !ingress::admit_sampled(
            store.runtime_paths(),
            &kind,
            session,
            class,
            now,
            hook_sample_window(),
        ) {
            let context = attach_context(
                &store,
                agent,
                ingress_owner.kind,
                &event_name,
                &payload,
                None,
            );
            if context != rimz::agents::HookReply::Silent {
                reply = context;
            }
            return emit_reply(&reply);
        }
    }
    let queued = agent
        .queued_hook_payload(&event_name, &payload)
        .and_then(|queued| serde_json::to_string(&queued).ok());
    let frame = HookIngress {
        soft_compact_claim: reminder.clone(),
        boot_id: rimz::proc::boot_id(),
        schema_version: "1".to_owned(),
        event_id: EventId::new(),
        ts: now,
        source: kind.clone(),
        event: Some(event_name.clone()),
        payload: queued.unwrap_or(buf),
        cwd: match Path::new(".").canonicalize() {
            Ok(cwd) => cwd,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let lexical = std::env::current_dir()
                    .ok()
                    .or_else(|| {
                        std::env::var_os("PWD")
                            .map(PathBuf::from)
                            .filter(|cwd| cwd.is_absolute())
                    })
                    .unwrap_or_else(|| project_root.clone());
                rimz::utils::path::normalize_path_lexical(&lexical)
            }
            Err(error) => return Err(error.into()),
        },
        hook_pid: std::process::id(),
        env,
    };
    let first_prompt =
        check_first_prompt_claim(&store, agent, ingress_owner, &event_name, &payload);
    let unpinned_scoped = frame
        .env
        .get(rimz::config::Isolation::ENV)
        .map(String::as_str)
        == Some("scoped")
        && !frame
            .env
            .contains_key(rimz::config::Isolation::SCOPED_HOST_PATHS_ENV);
    let sandbox_connection = if rimz::config::Isolation::in_mount_view(&frame.env)
        || unpinned_scoped
    {
        match (!unpinned_scoped).then(|| hook_drain::Connection::connect(&store)) {
            Some(Ok(connection)) => Some(connection),
            connection => {
                if let Some(Err(error)) = connection {
                    debug!(%error, "hooks feed: host drainer unavailable; applying in caller view");
                }
                let inline =
                    hook_drain::with_frame_env(&frame, hook_drain::FrameAttempt::First, || {
                        process_frame(&store, &frame, &[])
                    })?;
                if sampled_class.is_none()
                    && let Some(session) = session
                {
                    ingress::clear_sampled(store.runtime_paths(), &kind, session);
                }
                if inline != rimz::agents::HookReply::Silent {
                    reply = inline;
                }
                spend_side_conversation_claim(
                    &store,
                    agent,
                    ingress_owner,
                    &event_name,
                    &payload,
                    &frame.env,
                );
                if let Some(claim) = first_prompt {
                    let block = (reply == rimz::agents::HookReply::Silent)
                        .then(|| sample_frontend_runtime_env(&frame, &source))
                        .flatten();
                    if claim.spend()
                        && let Some(block) = block
                    {
                        reply = attach_prompt_context_reply(agent, &event_name, &block);
                    }
                }
                let context = attach_context(
                    &store,
                    agent,
                    ingress_owner.kind,
                    &event_name,
                    &payload,
                    reminder.as_ref(),
                );
                if context != rimz::agents::HookReply::Silent {
                    reply = context;
                }
                return emit_reply(&reply);
            }
        }
    } else {
        None
    };
    let through = {
        let lock = SharedAppendLock::acquire(&store.paths().hook_ingress_lock)?;
        ingress::append(store.paths(), &frame, &lock)?
    };
    if sampled_class.is_none()
        && let Some(session) = session
    {
        ingress::clear_sampled(store.runtime_paths(), &kind, session);
    }
    spend_side_conversation_claim(
        &store,
        agent,
        ingress_owner,
        &event_name,
        &payload,
        &frame.env,
    );
    if let Some(claim) = first_prompt {
        nudge_or_drain(&store, sandbox_connection, through);
        let block = sample_frontend_runtime_env(&frame, &source);
        if claim.spend()
            && let Some(block) = block
        {
            reply = attach_prompt_context_reply(agent, &event_name, &block);
        }
        return emit_reply(&reply);
    }
    if agent.waits_for_hook_reply(&event_name) {
        let receipt = match sandbox_connection {
            Some(connection) => connection.reply(through, frame.event_id, reply_wait()),
            None => hook_drain::drain_through(&store, through, Some(frame.event_id), reply_wait()),
        };
        match receipt {
            Ok(receipt) => {
                if let Some(payload) = receipt.reply {
                    reply = rimz::agents::HookReply::Json(payload);
                }
            }
            Err(error) => debug!(%error, "hooks feed: prompt context was late"),
        }
        let context = attach_context(
            &store,
            agent,
            ingress_owner.kind,
            &event_name,
            &payload,
            reminder.as_ref(),
        );
        if context != rimz::agents::HookReply::Silent {
            reply = context;
        }
        return emit_reply(&reply);
    }
    let context = attach_context(
        &store,
        agent,
        ingress_owner.kind,
        &event_name,
        &payload,
        reminder.as_ref(),
    );
    if context != rimz::agents::HookReply::Silent {
        reply = context;
    }
    nudge_or_drain(&store, sandbox_connection, through);
    emit_reply(&reply)
}

fn nudge_or_drain(store: &Store, sandbox_connection: Option<hook_drain::Connection>, through: u64) {
    if let Some(connection) = sandbox_connection {
        if let Err(error) = connection.nudge(through) {
            debug!(%error, "hooks feed: host drainer nudge failed");
        }
        return;
    }
    if let Err(error) = hook_drain::nudge(store, through) {
        warn!(%error, "hooks feed: drainer unavailable; draining inline");
        if let Err(error) = hook_drain::drain_through(store, through, None, reply_wait()) {
            warn!(%error, "hooks feed: inline drain failed");
        }
    }
}

/// Whether this hook's launch gets the prompt-time Environment block from the frontend. A
/// daemon-owned hook's environment belongs to the daemon, so it says nothing of the launch.
fn runtime_env_launch(agent: &AgentDefinition, owner: rimz::agents::HookIngressOwner) -> bool {
    agent.spec().capabilities.prompt_context
        && owner.kind != rimz::RuntimeOwnerKind::Daemon
        && hook_drain::env_value(rimz::harness::launch::ENV_RUNTIME_ENV).as_deref() == Some("1")
}

/// Spends a side conversation's first-prompt claim after its `SessionStart` frame is durable, so
/// the side session's first prompt gets no Environment block. Pre-filters with the adapter's pure
/// predicate so other `SessionStart` events run no adapter decode or provider I/O.
fn spend_side_conversation_claim(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::agents::HookIngressOwner,
    event: &str,
    payload: &Value,
    env: &std::collections::BTreeMap<String, String>,
) {
    if event != "SessionStart"
        || !runtime_env_launch(agent, owner)
        || !agent.may_start_side_conversation(event, payload)
    {
        return;
    }
    let Ok(decoded) = agent.decode_hook(event, payload, env) else {
        return;
    };
    let Some(session) = decoded
        .lifecycle()
        .filter(|observation| {
            observation.origin == Some(rimz::agents::SessionOrigin::SideConversation)
        })
        .and_then(|observation| observation.agent_id.as_deref())
    else {
        return;
    };
    if let Some(claim) = rimz::harness::runtime_env::Claim::check(
        store.runtime_paths(),
        agent.spec().kind,
        session,
        owner.pid,
    ) {
        let _ = claim.spend();
    }
}

/// The unspent first-prompt claim of a root agent's prompt, on a launch that gets the block.
fn check_first_prompt_claim(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::agents::HookIngressOwner,
    event: &str,
    payload: &Value,
) -> Option<rimz::harness::runtime_env::Claim> {
    if event != "UserPromptSubmit" || !runtime_env_launch(agent, owner) || native_child(payload) {
        return None;
    }
    let session = payload_session(payload).filter(|session| !session.is_empty())?;
    rimz::harness::runtime_env::Claim::check(
        store.runtime_paths(),
        agent.spec().kind,
        session,
        owner.pid,
    )
}

/// The Environment block for the seat the launch environment names, sampling git at the hook's
/// worktree root and the team listing at `scratch::nearest_team_checkout` from the frame's cwd.
fn sample_frontend_runtime_env(frame: &HookIngress, source: &str) -> Option<String> {
    let workspace = WorkspaceResolver::resolve_hook(&frame.cwd, false, &frame.env, &|cwd| {
        sibling_agent_pins(source, cwd)
    })
    .inspect_err(|error| warn!(%error, "hooks feed: no worktree root for the runtime environment"))
    .ok()?;
    let seat = |name| hook_drain::env_value(name).filter(|value| !value.is_empty());
    let team = seat(rimz::harness::launch::ENV_TEAM);
    let role = seat(rimz::harness::launch::ENV_AGENT_ROLE);
    rimz::harness::runtime_env::sample(&workspace, &frame.cwd, team.as_deref(), role.as_deref())
}

fn attach_prompt_context_reply(
    agent: &AgentDefinition,
    event: &str,
    block: &str,
) -> rimz::agents::HookReply {
    let mut decoded = HookOutput::new(rimz::agents::ClassifiedHook {
        class: AgentHookClass::Unknown,
        ask_kind: None,
        event_name: event.to_owned(),
    });
    agent.attach_prompt_context(&mut decoded, block);
    decoded.reply().clone()
}

/// Whether `event` is the adapter's hook-context reply event fired for the root agent.
fn root_context_event(agent: &AgentDefinition, event: &str, payload: &Value) -> bool {
    agent
        .spec()
        .capabilities
        .hook_context
        .is_some_and(|reply| reply.event() == event)
        && !native_child(payload)
}

/// A native subagent's payload carries a non-empty `agent_id`.
fn native_child(payload: &Value) -> bool {
    payload
        .get("agent_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
}

fn payload_session(payload: &Value) -> Option<&str> {
    payload
        .get("session_id")
        .or_else(|| payload.get("sessionId"))
        .or_else(|| payload.get("conversation_id"))
        .or_else(|| payload.get("conversationId"))
        .and_then(Value::as_str)
}

/// Takes the smart-compaction reminder the host pass armed for this hook's agent, from a carrier
/// that reads the reply. The take is the claim: the caller carries it on the ingress frame for
/// the apply side to record, and [`attach_context`] renders it. A daemon-owned hook's
/// environment belongs to the daemon, so it claims by the payload's session key alone.
fn claim_reminder(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::RuntimeOwnerKind,
    event: &str,
    payload: &Value,
) -> Option<rimz::store::event::SoftCompactClaim> {
    if !root_context_event(agent, event, payload) || !agent.reads_hook_reply(payload) {
        return None;
    }
    let launch_id = (owner != rimz::RuntimeOwnerKind::Daemon)
        .then(|| hook_drain::env_value(rimz::harness::launch::ENV_AGENT_ID))
        .flatten();
    rimz::harness::soft_compact::claim_pending(
        store.runtime_paths(),
        &agent.spec().kind_id(),
        launch_id.as_deref(),
        payload_session(payload),
    )
}

/// The hook-context reply for the root agent's hook-context event: the supervised run's deadline
/// rung it claims and the claimed smart-compaction `reminder`, each its own wrapped block in one
/// reply, the rung first. A daemon-owned hook's reminder names the bare compact command, since the
/// daemon's environment says nothing of this session's tools.
fn attach_context(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::RuntimeOwnerKind,
    event: &str,
    payload: &Value,
    reminder: Option<&rimz::store::event::SoftCompactClaim>,
) -> rimz::agents::HookReply {
    use rimz::harness::launch_reminders::wrap_hook_context;

    if !root_context_event(agent, event, payload) {
        return rimz::agents::HookReply::Silent;
    }
    let mut decoded = HookOutput::new(rimz::agents::ClassifiedHook {
        class: AgentHookClass::Unknown,
        ask_kind: None,
        event_name: event.to_owned(),
    });
    let carries_stop = agent
        .spec()
        .capabilities
        .hook_context
        .is_some_and(|reply| reply.carries_stop());
    let mut blocks = Vec::new();
    if let Some(run_id) =
        hook_drain::env_value("RIMZ_RUN_ID").and_then(|id| rimz::RunId::parse(&id).ok())
        && let Err(error) = rimz::harness::run::claim_rung(
            store.paths(),
            &run_id,
            jiff::Timestamp::now(),
            |record| rimz::harness::run::result_file::seen(store, record),
            |record, rung, result_file| {
                if matches!(rung, rimz::harness::deadline::Rung::Stop { .. }) && !carries_stop {
                    return false;
                }
                if record
                    .agent_id
                    .as_deref()
                    .zip(payload_session(payload))
                    .is_some_and(|(owner, session)| owner != session)
                {
                    return false;
                }
                let block = wrap_hook_context(&rung.text(result_file));
                let attached = agent.attach_hook_context(&mut decoded, &block);
                if attached {
                    blocks.push(block);
                }
                attached
            },
        )
    {
        warn!(%run_id, %error, "hooks feed: failed to claim deadline context");
    }
    if reminder.is_some() {
        let self_compact_tool = owner != rimz::RuntimeOwnerKind::Daemon
            && hook_drain::env_value(rimz::harness::launch::ENV_SELF_COMPACT_TOOL).as_deref()
                == Some("1");
        blocks.push(wrap_hook_context(&rimz::agents::compact_reminder(
            self_compact_tool,
        )));
        agent.attach_hook_context(&mut decoded, &blocks.join("\n\n"));
    }
    decoded.reply().clone()
}

fn emit_reply(reply: &rimz::agents::HookReply) -> Result<()> {
    if let rimz::agents::HookReply::Json(payload) = reply {
        let rendered = serde_json::to_string(payload)?;
        #[expect(clippy::print_stdout, reason = "hook stdout is the decision channel")]
        {
            println!("{rendered}");
        }
    }
    Ok(())
}
