//! Child process lifecycle helpers. Long-lived RimZ processes hand
//! fire-and-forget children to the global reaper and supervise foreground
//! children with event-driven exit and signal waits. A child that outlives an
//! agent's call gets the user's temp environment back, not the agent's unit.
//! A change that moves a child onto another spawn path keeps every `Command`
//! setting the old path made: session, process group, stdin, and environment.

use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::RuntimePaths;

#[cfg(unix)]
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const WAIT_STEP: Duration = Duration::from_millis(25);

const TAIL_BYTES: usize = 8 * 1024;

pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    if let Some(frame) = crate::utils::env::current_frame() {
        clear_env_preserving_coverage(&mut cmd);
        cmd.envs(frame.env());
        if frame.cwd().is_dir() {
            cmd.current_dir(frame.cwd());
        }
        if !crate::config::Isolation::process_in_mount_view()
            && let Some(ns) = crate::config::Isolation::current_mount_namespace()
        {
            cmd.env(crate::config::Isolation::HOST_MNT_NS_ENV, ns);
        }
    }
    if crate::utils::env::var_os(LAUNCH_ANSWERS_ENV).is_some() {
        cmd.env_remove(LAUNCH_ANSWERS_ENV);
    }
    cmd
}

/// Clear inherited environment while preserving this process's LLVM profile path.
pub fn clear_env_preserving_coverage(command: &mut Command) {
    command.env_clear();
    if let Some(profile) = crate::utils::env::process::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
}

/// A line-boundary stderr tail with an 8 KiB text budget.
#[derive(Default)]
pub struct StderrTail {
    bytes: Vec<u8>,
    cut: bool,
}

impl StderrTail {
    pub fn append(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() > TAIL_BYTES {
            let excess = self.bytes.len() - TAIL_BYTES;
            self.cut = self.bytes[excess - 1] != b'\n';
            self.bytes.drain(..excess);
        }
    }

    pub fn text(&self) -> String {
        let start = if self.cut {
            self.bytes
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(self.bytes.len(), |index| index + 1)
        } else {
            0
        };
        let text = String::from_utf8_lossy(&self.bytes[start..]);
        if text.len() <= TAIL_BYTES {
            return text.into_owned();
        }
        // Lossy replacement can expand invalid bytes beyond the byte budget.
        let excess = text.len() - TAIL_BYTES;
        let start = text.as_bytes()[excess..]
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(text.len(), |index| excess + index + 1);
        text[start..].to_owned()
    }
}

static REAPER: OnceLock<Sender<Child>> = OnceLock::new();
static REAPER_INIT: Mutex<()> = Mutex::new(());

#[cfg(test)]
static REAPER_STARTS: AtomicUsize = AtomicUsize::new(0);

/// Keep cleanup signals pending across an image handoff and out of worker threads.
///
/// A thread started, or a child spawned, while this mask is held inherits it:
/// std's `Command` keeps the parent's signal mask. Unblock before spawning
/// anything that must receive `SIGINT`, `SIGHUP`, or `SIGTERM`, or unblock at
/// the child's entry.
#[cfg(unix)]
pub struct CleanupSignalMask {
    previous: nix::sys::signal::SigSet,
}

#[cfg(unix)]
impl CleanupSignalMask {
    pub fn block() -> io::Result<Self> {
        use nix::sys::signal::{SigSet, SigmaskHow, pthread_sigmask};
        let mut previous = SigSet::empty();
        pthread_sigmask(
            SigmaskHow::SIG_BLOCK,
            Some(&Self::signals()),
            Some(&mut previous),
        )?;
        Ok(Self { previous })
    }

    pub fn unblock() -> io::Result<()> {
        use nix::sys::signal::{SigmaskHow, pthread_sigmask};
        pthread_sigmask(SigmaskHow::SIG_UNBLOCK, Some(&Self::signals()), None)?;
        Ok(())
    }

    fn signals() -> nix::sys::signal::SigSet {
        use nix::sys::signal::{SigSet, Signal};
        let mut signals = SigSet::empty();
        for signal in [Signal::SIGHUP, Signal::SIGTERM, Signal::SIGINT] {
            signals.add(signal);
        }
        signals
    }
}

#[cfg(unix)]
impl Drop for CleanupSignalMask {
    fn drop(&mut self) {
        use nix::sys::signal::{SigmaskHow, pthread_sigmask};
        if let Err(error) = pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(&self.previous), None) {
            tracing::error!(%error, "could not restore cleanup signal mask");
        }
    }
}

/// Adopt an inherited raw file descriptor as a close-on-exec [`std::os::fd::OwnedFd`]
/// without `unsafe`, transferring it over a local `SCM_RIGHTS` socket pair.
///
/// Closes `inherited` only on success; on error `inherited` remains open so a
/// caller holding a lease across an exec handoff can keep it alive until
/// replacement completes, or close it itself.
#[cfg(unix)]
pub fn adopt_inherited_fd(inherited: std::os::fd::RawFd) -> io::Result<std::os::fd::OwnedFd> {
    adopt_inherited_fd_with(inherited, std::os::unix::net::UnixStream::pair)
}

#[cfg(unix)]
pub(crate) fn adopt_inherited_fd_if(
    inherited: std::os::fd::RawFd,
    accept: impl FnOnce(&std::os::fd::OwnedFd) -> bool,
) -> io::Result<Option<std::os::fd::OwnedFd>> {
    adopt_inherited_fd_matching(inherited, std::os::unix::net::UnixStream::pair, accept)
}

#[cfg(unix)]
fn adopt_inherited_fd_with(
    inherited: std::os::fd::RawFd,
    make_pair: impl FnOnce() -> io::Result<(
        std::os::unix::net::UnixStream,
        std::os::unix::net::UnixStream,
    )>,
) -> io::Result<std::os::fd::OwnedFd> {
    adopt_inherited_fd_matching(inherited, make_pair, |_| true)?
        .ok_or_else(|| io::Error::other("inherited fd was not accepted"))
}

#[cfg(unix)]
fn adopt_inherited_fd_matching(
    inherited: std::os::fd::RawFd,
    make_pair: impl FnOnce() -> io::Result<(
        std::os::unix::net::UnixStream,
        std::os::unix::net::UnixStream,
    )>,
    accept: impl FnOnce(&std::os::fd::OwnedFd) -> bool,
) -> io::Result<Option<std::os::fd::OwnedFd>> {
    use std::mem::MaybeUninit;
    use std::os::fd::AsRawFd as _;

    use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};

    #[cfg(target_os = "linux")]
    let flags = RecvFlags::CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = RecvFlags::empty();

    if inherited < 0
        || matches!(
            nix::sys::socket::getsockname::<nix::sys::socket::SockaddrStorage>(inherited),
            Err(nix::errno::Errno::EBADF)
        )
    {
        return Err(nix::errno::Errno::EBADF.into());
    }

    let (sender, receiver) = make_pair()?;
    if inherited == sender.as_raw_fd() || inherited == receiver.as_raw_fd() {
        return Err(nix::errno::Errno::EBADF.into());
    }
    sendmsg::<()>(
        sender.as_raw_fd(),
        &[io::IoSlice::new(&[0])],
        &[ControlMessage::ScmRights(&[inherited])],
        MsgFlags::empty(),
        None,
    )?;
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    recvmsg(
        &receiver,
        &mut [io::IoSliceMut::new(&mut [0])],
        &mut control,
        flags,
    )?;
    let fd = control
        .drain()
        .find_map(|message| match message {
            RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
            _ => None,
        })
        .ok_or_else(|| io::Error::other("inherited fd was not received"))?;
    #[cfg(not(target_os = "linux"))]
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    if !accept(&fd) {
        return Ok(None);
    }
    let _ = nix::unistd::close(inherited);
    Ok(Some(fd))
}

/// A child whose exit can wake an event-driven supervisor.
pub struct SupervisedChild {
    #[cfg(unix)]
    pid: u32,
    #[cfg(unix)]
    status: Arc<Mutex<Option<io::Result<std::process::ExitStatus>>>>,
    #[cfg(not(unix))]
    child: Child,
    _wake: Sender<()>,
}

impl SupervisedChild {
    /// Adopt the child retained across a same-process exec.
    #[cfg(unix)]
    pub fn adopt_pid(pid: u32, wake: Sender<()>) -> Self {
        Self::adopt_target(pid, WaitTarget::Pid(pid), wake)
    }

    #[cfg(unix)]
    fn adopt_target(pid: u32, target: WaitTarget, wake: Sender<()>) -> Self {
        let _worker_mask = CleanupSignalMask::block()
            .inspect_err(|error| tracing::warn!(%error, "could not mask child waiter signals"))
            .ok();
        let status = Arc::new(Mutex::new(None));
        let waiter = SupervisedWaiter {
            target: Some(target),
            status: status.clone(),
            wake: wake.clone(),
        };
        if let Err(err) = std::thread::Builder::new()
            .name("rimz-child-wait".to_owned())
            .spawn(move || waiter.wait())
        {
            tracing::warn!(pid, error = %err, "supervised child waiter could not start; child waited inline");
        }
        Self {
            pid,
            status,
            _wake: wake,
        }
    }

    /// Move `child` into a waiter thread and notify `wake` when it exits.
    pub fn adopt(child: Child, wake: Sender<()>) -> Self {
        #[cfg(unix)]
        {
            Self::adopt_target(child.id(), WaitTarget::Child(child), wake)
        }

        #[cfg(not(unix))]
        Self { child, _wake: wake }
    }

    /// Check whether the child has exited without blocking.
    pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        #[cfg(unix)]
        {
            let status = match self.status.lock() {
                Ok(status) => status,
                Err(poisoned) => poisoned.into_inner(),
            };
            match status.as_ref() {
                Some(Ok(status)) => Ok(Some(*status)),
                Some(Err(err)) => Err(io::Error::new(err.kind(), err.to_string())),
                None => Ok(None),
            }
        }
        #[cfg(not(unix))]
        loop {
            match self.child.try_wait() {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }

    /// Ask the child to terminate.
    pub fn signal_term(&mut self) {
        #[cfg(unix)]
        signal_term_with_scope(self.pid, crate::proc::cgroup::scope_of(self.pid), |pid| {
            signal_child(pid, ChildSignal::Term)
        });
        #[cfg(not(unix))]
        let _ = self.child.kill();
    }

    /// Force the child to exit.
    pub fn signal_kill(&mut self) {
        #[cfg(unix)]
        signal_child(self.pid, ChildSignal::Kill);
        #[cfg(not(unix))]
        let _ = self.child.kill();
    }
}

#[cfg(unix)]
fn signal_term_with_scope(
    pid: u32,
    scope: Option<crate::proc::cgroup::ScopePath>,
    signal: impl FnOnce(u32),
) {
    if let Some(scope) = scope
        && let Err(error) = crate::proc::cgroup::thaw(&scope)
    {
        tracing::warn!(pid, %error, "could not thaw supervised child before SIGTERM");
    }
    signal(pid);
}

#[cfg(unix)]
struct SupervisedWaiter {
    target: Option<WaitTarget>,
    status: Arc<Mutex<Option<io::Result<std::process::ExitStatus>>>>,
    wake: Sender<()>,
}

#[cfg(unix)]
impl SupervisedWaiter {
    fn wait(mut self) {
        if let Some(target) = self.target.take() {
            self.finish(target.wait());
        }
    }

    fn finish(&self, result: io::Result<std::process::ExitStatus>) {
        let mut status = match self.status.lock() {
            Ok(status) => status,
            Err(poisoned) => poisoned.into_inner(),
        };
        *status = Some(result);
        drop(status);
        let _ = self.wake.send(());
    }
}

#[cfg(unix)]
impl Drop for SupervisedWaiter {
    fn drop(&mut self) {
        if let Some(target) = self.target.take() {
            self.finish(target.wait());
        }
    }
}

#[cfg(unix)]
enum WaitTarget {
    Child(Child),
    Pid(u32),
}

#[cfg(unix)]
impl WaitTarget {
    fn wait(self) -> io::Result<std::process::ExitStatus> {
        match self {
            Self::Child(mut child) => child.wait(),
            Self::Pid(pid) => wait_pid(pid),
        }
    }
}

#[cfg(unix)]
fn wait_pid(pid: u32) -> io::Result<std::process::ExitStatus> {
    use nix::sys::wait::{WaitStatus, waitpid};
    use nix::unistd::Pid;
    use std::os::unix::process::ExitStatusExt;

    loop {
        match waitpid(Pid::from_raw(pid as i32), None) {
            Ok(WaitStatus::Exited(_, code)) => {
                return Ok(std::process::ExitStatus::from_raw(code << 8));
            }
            Ok(WaitStatus::Signaled(_, signal, core_dumped)) => {
                return Ok(std::process::ExitStatus::from_raw(
                    signal as i32 | if core_dumped { 0x80 } else { 0 },
                ));
            }
            Ok(_) | Err(nix::errno::Errno::EINTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Deliver each process signal to an event-driven supervisor's callback.
#[cfg(unix)]
pub fn register_signal_wake(
    signals: Vec<i32>,
    mut on_signal: impl FnMut(i32) + Send + 'static,
) -> io::Result<()> {
    let _worker_mask = CleanupSignalMask::block()?;
    let mut signals = signal_hook::iterator::Signals::new(signals)?;
    std::thread::Builder::new()
        .name("rimz-signal-wake".to_owned())
        .spawn(move || {
            for signal in signals.forever() {
                on_signal(signal);
            }
        })?;
    Ok(())
}

/// Reap, on a thread of its own, every child this process has when it calls
/// this: the children an earlier image of the same process spawned before it
/// replaced itself in place, whose `Child` handles that image's reaper lost in
/// the exec. Call it before this image spawns a child, so it takes no
/// `Child`'s status from under its handle. Off Linux nothing reaps them: each
/// one that ends stays a zombie under this process until it exits, and only
/// then does `init` reap it.
pub(crate) fn reap_inherited_children() {
    #[cfg(target_os = "linux")]
    reap_inherited_linux_children();
}

#[cfg(target_os = "linux")]
fn reap_inherited_linux_children() {
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    use nix::unistd::Pid;

    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    let mut inherited: Vec<Pid> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| crate::proc::comm_and_ppid(*pid).is_some_and(|(_, parent)| parent == me))
        .filter_map(|pid| i32::try_from(pid).ok().map(Pid::from_raw))
        .collect();
    if inherited.is_empty() {
        return;
    }
    let _worker_mask = CleanupSignalMask::block()
        .inspect_err(
            |error| tracing::warn!(%error, "could not mask the inherited reaper's signals"),
        )
        .ok();
    let spawned = std::thread::Builder::new()
        .name("rimz-inherited-reaper".to_owned())
        .spawn(move || {
            while !inherited.is_empty() {
                inherited.retain(|pid| {
                    matches!(
                        waitpid(*pid, Some(WaitPidFlag::WNOHANG)),
                        Ok(WaitStatus::StillAlive) | Err(nix::errno::Errno::EINTR)
                    )
                });
                std::thread::sleep(POLL_INTERVAL);
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "the children of an earlier image stay unreaped");
    }
}

/// Signal wakeups are unavailable off Unix; polling remains bounded there.
#[cfg(not(unix))]
pub fn register_signal_wake(
    _signals: Vec<i32>,
    _on_signal: impl FnMut(i32) + Send + 'static,
) -> io::Result<()> {
    Ok(())
}

/// Block until an event arrives or the optional deadline expires.
pub fn wait_wake(rx: &Receiver<()>, deadline: Option<Instant>) {
    #[cfg(unix)]
    let timeout = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
    #[cfg(not(unix))]
    let timeout = Some(
        deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
            .unwrap_or(WAIT_STEP)
            .min(WAIT_STEP),
    );

    let result = match timeout {
        Some(timeout) => rx.recv_timeout(timeout).map(|_| ()),
        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
    };
    if matches!(result, Err(RecvTimeoutError::Disconnected)) {
        std::thread::sleep(WAIT_STEP);
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
enum ChildSignal {
    Term,
    Kill,
}

#[cfg(unix)]
fn signal_child(pid: u32, signal: ChildSignal) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let signal = match signal {
        ChildSignal::Term => Signal::SIGTERM,
        ChildSignal::Kill => Signal::SIGKILL,
    };
    let _ = kill(Pid::from_raw(pid as i32), signal);
}

/// SIGTERM a process only while its durable start token still identifies it.
pub fn signal_process_term(pid: u32, expected_start: Option<&str>) -> bool {
    if crate::proc::process_liveness(pid, expected_start) != crate::proc::ProcessLiveness::Live {
        return false;
    }
    #[cfg(unix)]
    {
        signal_child(pid, ChildSignal::Term);
        true
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// The `TMPDIR` a launch replaced with the agent's temp unit, kept so a child
/// that outlives the agent's call gets the user's value instead. Present and
/// empty means the user had none; absent means the process is not in an
/// agent's tree.
pub(crate) const USER_TMPDIR_ENV: &str = "RIMZ_USER_TMPDIR";

/// The provider temp-root keys a launch pointed at the agent's temp unit,
/// space-separated, so the restore can drop them beside `TMPDIR` without
/// naming any provider.
pub(crate) const TEMP_ROOT_KEYS_ENV: &str = "RIMZ_TEMP_ROOT_KEYS";
pub(crate) const LAUNCH_ANSWERS_ENV: &str = "RIMZ_LAUNCH_ANSWERS";

/// The user's temp environment for a child spawned from an agent's tree.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UserTempEnv<'a> {
    /// The `TMPDIR` to set; `None` removes it.
    pub(crate) tmpdir: Option<&'a str>,
    /// The listed temp-root keys and both save variables, none of which may
    /// reach the child.
    pub(crate) removed: Vec<&'a str>,
}

/// Decide the user's temp environment from the caller's saved `TMPDIR`
/// ([`USER_TMPDIR_ENV`]) and temp-root key list ([`TEMP_ROOT_KEYS_ENV`]).
/// `None` means the caller is not in an agent's tree: leave the child alone.
pub(crate) fn user_temp_env<'a>(
    saved: Option<&'a str>,
    temp_root_keys: Option<&'a str>,
) -> Option<UserTempEnv<'a>> {
    let saved = saved?;
    let removed = [USER_TMPDIR_ENV, TEMP_ROOT_KEYS_ENV]
        .into_iter()
        .chain(temp_root_keys.unwrap_or_default().split_whitespace())
        .collect();
    Some(UserTempEnv {
        tmpdir: (!saved.is_empty()).then_some(saved),
        removed,
    })
}

/// Give `cmd` the user's temp environment, as `user_temp_env` decides from
/// this process's save variables, so a child that outlives the agent's call
/// never carries the agent's temp unit, which GC removes after its owner ends.
pub fn restore_user_temp_env(cmd: &mut Command) {
    apply_user_temp_env(
        cmd,
        crate::utils::env::var(USER_TMPDIR_ENV).ok().as_deref(),
        crate::utils::env::var(TEMP_ROOT_KEYS_ENV).ok().as_deref(),
    );
}

fn apply_user_temp_env(cmd: &mut Command, saved: Option<&str>, temp_root_keys: Option<&str>) {
    let Some(restore) = user_temp_env(saved, temp_root_keys) else {
        return;
    };
    for key in restore.removed {
        cmd.env_remove(key);
    }
    match restore.tmpdir {
        Some(tmpdir) => cmd.env("TMPDIR", tmpdir),
        None => cmd.env_remove("TMPDIR"),
    };
}

/// Build a detached `rimz` command with fresh null stdio, anchored to RimZ-owned
/// shared disk usage so a deleted launch CWD cannot ENOENT the spawn.
pub(crate) fn detached_rimz_command(exe: PathBuf, runtime: &RuntimePaths) -> Command {
    let mut cmd = command(exe);
    anchor_detached_command(&mut cmd, runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub(crate) fn anchor_detached_command<'a>(
    cmd: &'a mut Command,
    runtime: &RuntimePaths,
) -> &'a mut Command {
    cmd.current_dir(&runtime.shared_root)
}

/// Render one typed hidden-agent-helper request as a single JSON argv value.
/// Tests invoke a hidden helper through this function, often with the verb on
/// its own line, so a grep for `"agents", "<verb>"` misses them; find a helper's
/// test callers with `rg -l -U 'agent_helper_argv\(\s*"<verb>"' crates/rimz/tests`.
pub fn agent_helper_argv<T: Serialize>(verb: &str, request: &T) -> Vec<String> {
    // These internal request types contain only scalar values and cannot fail
    // JSON serialization.
    let request = serde_json::to_string(request)
        .expect("scalar hidden-agent-helper request serializes as JSON");
    vec![
        "agents".to_owned(),
        verb.to_owned(),
        "--request".to_owned(),
        request,
    ]
}

/// Spawn one detached RimZ helper. Unit tests compile the exact command but
/// suppress the subprocess centrally so policy tests cannot leak helpers.
pub(crate) fn spawn_detached_rimz<I, S>(
    runtime: &RuntimePaths,
    args: I,
    label: &'static str,
) -> io::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_os_string())
        .collect();
    #[cfg(not(test))]
    {
        spawn_detached_reaped(
            crate::proc::rimz_exe(),
            |cmd| {
                anchor_detached_command(cmd, runtime).args(&args);
                Ok(())
            },
            label,
        )
        .map(drop)
    }
    #[cfg(test)]
    {
        let _ = (runtime, args, label);
        if FAIL_DETACHED_RIMZ.get() {
            return Err(io::Error::other("a test failed this spawn"));
        }
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    /// Set by a test whose suppressed `spawn_detached_rimz` calls must fail on this thread.
    pub(crate) static FAIL_DETACHED_RIMZ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Spawn a detached program in its own process group. Unit tests suppress the
/// subprocess and return no pid.
pub(crate) fn spawn_detached_program(
    program: &OsStr,
    args: &[std::ffi::OsString],
    runtime: &RuntimePaths,
    label: &'static str,
) -> io::Result<Option<u32>> {
    #[cfg(not(test))]
    {
        spawn_detached_reaped(
            program,
            |cmd| {
                anchor_detached_command(cmd, runtime).args(args);
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    cmd.process_group(0);
                }
                Ok(())
            },
            label,
        )
        .map(Some)
    }
    #[cfg(test)]
    {
        let _ = (program, args, runtime, label);
        Ok(None)
    }
}

/// Spawn a configured command and hand its `Child` to the global reaper so the
/// exited helper is `wait()`ed and never lingers as a zombie under a long-lived
/// parent. Stdio starts null; `configure` sets arguments, environment and logs.
/// It may run twice when a scope spawn fails, preserving configuration on retry.
/// `label` is a static tag for tracing. Returns the spawned pid. The child
/// gets the user's temp environment ([`restore_user_temp_env`]), since it
/// outlives the call that starts it. The child stays in the caller's process
/// group. A helper that must outlive the pane its caller runs in sets
/// `process_group(0)` in `configure`, as `workflow::engine::spawn`, the
/// signal wake of workflows and the exec wrapper's worktree cleanup do.
pub fn spawn_detached_reaped(
    program: impl AsRef<OsStr>,
    configure: impl FnMut(&mut Command) -> io::Result<()>,
    label: &'static str,
) -> io::Result<u32> {
    let prefix = cfg!(target_os = "linux")
        .then(|| std::fs::read_to_string("/proc/self/cgroup").ok())
        .flatten()
        .and_then(|text| helper_scope_argv(&text));
    spawn_detached_with(program.as_ref(), configure, label, prefix.as_deref())
}

/// Ten times systemd's default weight: the drainer outranks busy siblings in
/// `app.slice` without starving interactive agents. Helpers its apply worker
/// spawns, a signal-fired loop run among them, inherit the scope and its weight.
const DRAINER_SCOPE_PROPERTIES: [&str; 2] = ["-p", "CPUWeight=1000"];

/// [`spawn_detached_reaped`] for the hook drainer, which on Linux requests its
/// own weighted helper scope from every spawner, with the same plain fallback.
pub(crate) fn spawn_hook_drainer(
    program: impl AsRef<OsStr>,
    configure: impl FnMut(&mut Command) -> io::Result<()>,
) -> io::Result<u32> {
    spawn_detached_with(
        program.as_ref(),
        configure,
        "hook-drainer",
        drainer_scope_prefix().as_deref(),
    )
}

fn drainer_scope_prefix() -> Option<Vec<String>> {
    cfg!(target_os = "linux").then(|| scope_argv(&DRAINER_SCOPE_PROPERTIES))
}

fn spawn_detached_with(
    program: &OsStr,
    mut configure: impl FnMut(&mut Command) -> io::Result<()>,
    label: &'static str,
    prefix: Option<&[String]>,
) -> io::Result<u32> {
    let mut command = match prefix.and_then(|argv| argv.split_first()) {
        Some((wrapper, args)) => {
            let mut command = command(wrapper);
            command.args(args).arg(program);
            command
        }
        None => command(program),
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure(&mut command)?;
    restore_user_temp_env(&mut command);
    let sender = reaper_sender()?;
    crate::proc::testkit::count_spawn();
    match command.spawn() {
        Ok(mut child) => {
            let unit = prefix.and_then(|argv| {
                argv.windows(2)
                    .find(|pair| pair[0] == "--unit")
                    .map(|pair| pair[1].as_str())
            });
            if prefix.is_some()
                && !wait_for_helper_scope(&mut child, unit).unwrap_or_else(|error| {
                    tracing::debug!(label, %error, "could not confirm helper scope handoff");
                    false
                })
            {
                let _ = child.kill();
                child.wait()?;
                tracing::debug!(
                    label,
                    "helper scope handoff failed; spawning without scope escape"
                );
                return spawn_detached_with(program, configure, label, None);
            }
            Ok(reap_child(child, sender, label))
        }
        Err(error) if prefix.is_some() => {
            tracing::debug!(label, %error, "helper scope spawn failed; spawning without scope escape");
            spawn_detached_with(program, configure, label, None)
        }
        Err(error) => Err(error),
    }
}

fn helper_scope_matches(cgroup: &str, unit: Option<&str>) -> bool {
    cgroup
        .lines()
        .filter_map(|line| line.strip_prefix("0::"))
        .any(|group| {
            std::path::Path::new(group)
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| Some(name) == unit)
        })
}

fn wait_for_helper_scope(child: &mut Child, unit: Option<&str>) -> io::Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let membership = format!("/proc/{}/cgroup", child.id());
    loop {
        if std::fs::read_to_string(&membership).is_ok_and(|text| helper_scope_matches(&text, unit))
        {
            return Ok(true);
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(remaining.min(WAIT_STEP));
    }
}

fn helper_scope_argv(cgroup: &str) -> Option<Vec<String>> {
    let group = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let name = std::path::Path::new(group).file_name()?.to_str()?;
    if !name.starts_with("rimz-agent-") || !name.ends_with(".scope") {
        return None;
    }
    Some(scope_argv(&[]))
}

fn scope_argv(properties: &[&str]) -> Vec<String> {
    let mut argv: Vec<_> = [
        "systemd-run",
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--unit",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    argv.push(format!(
        "rimz-helper-{}.scope",
        uuid::Uuid::now_v7().simple()
    ));
    argv.extend(properties.iter().map(|property| (*property).to_owned()));
    argv.push("--".into());
    argv
}

/// Place `command` in a new session before exec so the child leads its own
/// session and process group with no controlling terminal.
#[cfg(unix)]
pub(crate) fn new_session(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;

    #[expect(
        unsafe_code,
        reason = "setsid is async-signal-safe and touches no memory of the forked child"
    )]
    // SAFETY: the closure only calls setsid(2), which is async-signal-safe.
    unsafe {
        command.pre_exec(|| nix::unistd::setsid().map(drop).map_err(Into::into));
    }
}

/// [`spawn_detached_reaped`] without the temp restore, for a child that runs
/// the agent's own command and so keeps the agent's temp unit.
pub(crate) fn spawn_detached_reaped_as_agent(
    cmd: &mut Command,
    label: &'static str,
) -> io::Result<u32> {
    let sender = reaper_sender()?;
    let child = cmd.spawn()?;
    Ok(reap_child(child, sender, label))
}

fn reap_child(child: Child, sender: &Sender<Child>, label: &'static str) -> u32 {
    let pid = child.id();

    match sender.send(child) {
        Ok(()) => {
            tracing::debug!(label, pid, "detached child handed to reaper");
        }
        Err(err) => {
            tracing::warn!(
                label,
                pid,
                "global child reaper unavailable; using fallback waiter"
            );
            spawn_fallback_waiter(err.0, label);
        }
    }

    pid
}

fn reaper_sender() -> io::Result<&'static Sender<Child>> {
    if let Some(sender) = REAPER.get() {
        return Ok(sender);
    }

    let _guard = match REAPER_INIT.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(sender) = REAPER.get() {
        return Ok(sender);
    }

    #[cfg(unix)]
    let _worker_mask = CleanupSignalMask::block()?;
    let (tx, rx) = mpsc::channel::<Child>();
    std::thread::Builder::new()
        .name("rimz-child-reaper".to_owned())
        .spawn(move || reaper_loop(rx))?;
    #[cfg(test)]
    REAPER_STARTS.fetch_add(1, Ordering::SeqCst);
    let _ = REAPER.set(tx);

    REAPER
        .get()
        .ok_or_else(|| io::Error::other("child reaper sender unavailable after initialization"))
}

fn reaper_loop(rx: Receiver<Child>) {
    let mut pending = Vec::new();

    loop {
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(child) => pending.push(child),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) if pending.is_empty() => return,
            Err(RecvTimeoutError::Disconnected) => {}
        }

        while let Ok(child) = rx.try_recv() {
            pending.push(child);
        }

        pending.retain_mut(|child| match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                tracing::debug!(pid = child.id(), ?status, "detached child reaped");
                false
            }
            Err(err) => {
                tracing::debug!(pid = child.id(), error = %err, "detached child reap failed");
                false
            }
        });
    }
}

fn spawn_fallback_waiter(child: Child, label: &'static str) {
    #[cfg(unix)]
    let _worker_mask = CleanupSignalMask::block()
        .inspect_err(|error| tracing::warn!(%error, "could not mask fallback waiter signals"))
        .ok();
    let pid = child.id();
    let waiter = WaitOnDrop {
        child: Some(child),
        label,
        pid,
    };
    if let Err(err) = std::thread::Builder::new()
        .name("rimz-child-fallback-reaper".to_owned())
        .spawn(move || waiter.wait())
    {
        tracing::warn!(
            label,
            pid,
            error = %err,
            "fallback child waiter could not start; child waited inline"
        );
    }
}

struct WaitOnDrop {
    child: Option<Child>,
    label: &'static str,
    pid: u32,
}

impl WaitOnDrop {
    fn wait(mut self) {
        if let Some(mut child) = self.child.take() {
            log_wait_result(child.wait(), self.label, self.pid);
        }
    }
}

impl Drop for WaitOnDrop {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            log_wait_result(child.wait(), self.label, self.pid);
        }
    }
}

fn log_wait_result(result: io::Result<std::process::ExitStatus>, label: &'static str, pid: u32) {
    match result {
        Ok(status) => tracing::debug!(label, pid, ?status, "detached child reaped"),
        Err(err) => tracing::debug!(label, pid, error = %err, "detached child reap failed"),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

#[cfg(all(test, unix))]
mod command_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    fn make_script(path: &std::path::Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn outside_frame_inherits_process_env_and_cwd() {
        let (process_key, process_val) = std::env::vars()
            .find(|(key, val)| {
                !val.is_empty()
                    && !val.contains('\n')
                    && key
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    && !matches!(key.as_str(), "PWD" | "OLDPWD" | "SHLVL" | "_")
            })
            .expect("test process has an ASCII environment variable");
        let output = command("/bin/sh")
            .args([
                "-c",
                &format!("printf '%s\\n%s\\n' \"$(pwd -P)\" \"${{{process_key}-}}\""),
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut lines = stdout.lines();
        let observed_cwd = std::path::PathBuf::from(lines.next().unwrap());
        let observed_val = lines.next().unwrap_or("");
        assert_eq!(
            observed_cwd,
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
        assert_eq!(observed_val, process_val);
    }

    #[test]
    fn inside_frame_receives_frame_env_and_cwd_only() {
        let dir = tempfile::tempdir().unwrap();
        let frame_cwd = dir.path().join("work");
        let frame_bin = dir.path().join("bin");
        std::fs::create_dir_all(&frame_cwd).unwrap();
        std::fs::create_dir_all(&frame_bin).unwrap();
        let frame_cwd = frame_cwd.canonicalize().unwrap();

        let (process_key, _) = std::env::vars()
            .find(|(key, val)| {
                !val.is_empty()
                    && key
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    && !matches!(
                        key.as_str(),
                        "PATH"
                            | "FRAME_ONLY"
                            | "PWD"
                            | "OLDPWD"
                            | "SHLVL"
                            | "_"
                            | "LLVM_PROFILE_FILE"
                            | "RIMZ_HOST_MNT_NS"
                    )
            })
            .expect("test process has an env var absent from the frame");

        make_script(
            &frame_bin.join("frame-probe"),
            &format!(
                "printf 'cwd=%s\\nframe=%s\\nproc=%s\\nmnt=%s\\n' \
                 \"$(/bin/pwd -P)\" \"${{FRAME_ONLY-}}\" \"${{{process_key}-}}\" \"${{RIMZ_HOST_MNT_NS-}}\""
            ),
        );

        let frame_env = BTreeMap::from([
            ("PATH".to_owned(), frame_bin.display().to_string()),
            ("FRAME_ONLY".to_owned(), "from-frame".to_owned()),
        ]);

        let output = crate::utils::env::with_frame(frame_env, frame_cwd.clone(), || {
            command("frame-probe").output()
        })
        .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut fields = BTreeMap::new();
        for line in stdout.lines() {
            let (k, v) = line.split_once('=').unwrap();
            fields.insert(k.to_owned(), v.to_owned());
        }
        assert_eq!(std::path::PathBuf::from(&fields["cwd"]), frame_cwd);
        assert_eq!(fields["frame"], "from-frame");
        assert_eq!(fields["proc"], "");
        if !crate::config::Isolation::process_in_mount_view()
            && let Some(expected_ns) = crate::config::Isolation::current_mount_namespace()
        {
            assert_eq!(fields["mnt"], expected_ns);
        }
    }

    #[test]
    fn inside_frame_per_site_edits_and_temp_restore_override_frame_base() {
        let dir = tempfile::tempdir().unwrap();
        let frame_cwd = dir.path().join("frame-cwd");
        let override_cwd = dir.path().join("override-cwd");
        std::fs::create_dir_all(&frame_cwd).unwrap();
        std::fs::create_dir_all(&override_cwd).unwrap();
        let override_cwd = override_cwd.canonicalize().unwrap();

        let frame_env = BTreeMap::from([
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            ("FRAME_KEPT".to_owned(), "kept".to_owned()),
            ("FRAME_ONLY".to_owned(), "from-frame".to_owned()),
            ("DROP_ME".to_owned(), "present".to_owned()),
            ("TMPDIR".to_owned(), "/agent/unit/tmp".to_owned()),
            (
                "CLAUDE_CODE_TMPDIR".to_owned(),
                "/agent/unit/tmp".to_owned(),
            ),
            (USER_TMPDIR_ENV.to_owned(), "/user/tmp".to_owned()),
            (
                TEMP_ROOT_KEYS_ENV.to_owned(),
                "CLAUDE_CODE_TMPDIR".to_owned(),
            ),
        ]);

        let output = crate::utils::env::with_frame(frame_env, frame_cwd, || {
            let mut cmd = command("/bin/sh");
            cmd.current_dir(&override_cwd)
                .env("FRAME_ONLY", "from-site")
                .env_remove("DROP_ME")
                .args([
                    "-c",
                    "printf 'cwd=%s\\nkept=%s\\nframe=%s\\ndrop=%s\\ntmp=%s\\nclaude_tmp=%s\\nsaved=%s\\nkeys=%s\\n' \
                     \"$(/bin/pwd -P)\" \"${FRAME_KEPT-}\" \"${FRAME_ONLY-}\" \"${DROP_ME-}\" \"${TMPDIR-}\" \
                     \"${CLAUDE_CODE_TMPDIR-}\" \"${RIMZ_USER_TMPDIR-}\" \"${RIMZ_TEMP_ROOT_KEYS-}\"",
                ]);
            restore_user_temp_env(&mut cmd);
            cmd.output()
        })
        .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut fields = BTreeMap::new();
        for line in stdout.lines() {
            let (k, v) = line.split_once('=').unwrap();
            fields.insert(k.to_owned(), v.to_owned());
        }
        assert_eq!(std::path::PathBuf::from(&fields["cwd"]), override_cwd);
        assert_eq!(fields["kept"], "kept");
        assert_eq!(fields["frame"], "from-site");
        assert_eq!(fields["drop"], "");
        assert_eq!(fields["tmp"], "/user/tmp");
        assert_eq!(fields["claude_tmp"], "");
        assert_eq!(fields["saved"], "");
        assert_eq!(fields["keys"], "");
    }

    #[test]
    fn inside_frame_with_missing_cwd_inherits_process_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let missing_cwd = dir.path().join("removed-cwd");
        let frame_env = BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);

        let output = crate::utils::env::with_frame(frame_env, missing_cwd, || {
            command("/bin/sh").args(["-c", "/bin/pwd -P"]).output()
        })
        .unwrap_or_else(|err| {
            panic!("helper spawn should inherit process cwd when frame cwd is missing: {err}")
        });
        assert!(output.status.success(), "status: {}", output.status);
        let observed_cwd =
            std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
        assert_eq!(
            observed_cwd,
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
    }

    #[test]
    fn command_strips_launch_answers_env_and_attach_still_wins() {
        const REEXEC_ENV: &str = "RIMZ_TEST_CMD_STRIP_ANSWERS_CHILD";
        const TEST_NAME: &str =
            "child_process::command_tests::command_strips_launch_answers_env_and_attach_still_wins";

        if std::env::var_os(REEXEC_ENV).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(REEXEC_ENV, "1")
                .env(LAUNCH_ANSWERS_ENV, "42")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "reexec failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let outside = command("/bin/sh")
            .args(["-c", "printf '%s' \"${RIMZ_LAUNCH_ANSWERS-}\""])
            .output()
            .unwrap();
        assert!(outside.status.success());
        assert_eq!(String::from_utf8(outside.stdout).unwrap(), "");

        let frame_env = BTreeMap::from([
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            (LAUNCH_ANSWERS_ENV.to_owned(), "99".to_owned()),
        ]);
        let inside = crate::utils::env::with_frame(frame_env, PathBuf::from("/"), || {
            command("/bin/sh")
                .args(["-c", "printf '%s' \"${RIMZ_LAUNCH_ANSWERS-}\""])
                .output()
        })
        .unwrap();
        assert!(inside.status.success());
        assert_eq!(String::from_utf8(inside.stdout).unwrap(), "");

        let mut attached = command("/bin/sh");
        attached.args(["-c", "printf '%s' \"${RIMZ_LAUNCH_ANSWERS-}\""]);
        let pending = crate::launcher::answer_channel::AnswerHost::attach(&mut attached).unwrap();
        let output = attached.output().unwrap();
        let _host = pending.after_spawn();
        assert!(output.status.success());
        let observed = String::from_utf8(output.stdout).unwrap();
        let parsed: i32 = observed
            .parse()
            .unwrap_or_else(|err| panic!("expected attached fd number, got {observed:?}: {err}"));
        assert!(parsed > 2, "{parsed}");
    }
}
