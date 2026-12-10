//! Managed background-view child supervisors.
//!
//! `run_supervisor` runs the dashboard's live stats pane (`rimz stats --refresh
//! --hold`) and `run_host` wraps a foreground daemon host; both follow the
//! room's recorded build so `rimz reload` moves them cleanly without overlapping
//! children.
//!
//! Internals: `docs/internals/rimzd.md`.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::child_process::CleanupSignalMask;
use crate::child_process::{SupervisedChild, register_signal_wake, wait_wake};
use crate::ids::WorkspaceId;
use crate::reload::{RoomBuildFollower, exec_current_args};

const STATS_TOKEN: &str = "stats";

const CHILD_SIGNAL_GRACE: Duration = Duration::from_millis(300);
const HOST_STOP_GRACE: Duration = Duration::from_secs(10);
const CHILD_TREE_POLL: Duration = Duration::from_millis(25);

struct DaemonChild {
    process: SupervisedChild,
    pid: u32,
    start: Option<String>,
}

impl DaemonChild {
    fn adopt(child: Child, wake: mpsc::Sender<()>) -> Self {
        let pid = child.id();
        let start = crate::proc::process_start_token(pid);
        Self {
            process: SupervisedChild::adopt(child, wake),
            pid,
            start,
        }
    }
}

struct SupervisorWake {
    tx: mpsc::Sender<()>,
    rx: mpsc::Receiver<()>,
    signals: mpsc::Receiver<i32>,
}

fn stats_argv(rimz_bin: &Path) -> Vec<String> {
    vec![
        rimz_bin.to_string_lossy().into_owned(),
        STATS_TOKEN.to_owned(),
        "--refresh".to_owned(),
        "--hold".to_owned(),
    ]
}

/// Supervise the dashboard's live stats pane, following the room's recorded
/// build so `rimz reload` restarts it cleanly on the new binary.
pub fn run_supervisor(workspace_id: &WorkspaceId) -> io::Result<ExitStatus> {
    let rimz_bin = crate::build_id::current()
        .map(|build| crate::disk::paths::builds_dir().join(build).join("rimz"))
        .filter(|path| path.is_file())
        .or_else(crate::reload::current_reexec_target)
        .unwrap_or_else(crate::proc::rimz_exe);
    let wake = signal_wake_channel()?;
    let mut follower = RoomBuildFollower::new(workspace_id);
    let argv = stats_argv(&rimz_bin);
    let mut child = DaemonChild::adopt(spawn_stats(&argv)?, wake.tx.clone());

    loop {
        if terminate_signal_received() {
            return terminate_child(&mut child, &wake);
        }

        if follower.poll_if_due(Instant::now()).is_some() {
            let status = terminate_child(&mut child, &wake)?;
            {
                #[cfg(unix)]
                let _handoff_mask = CleanupSignalMask::block()?;
                if terminate_signal_received() {
                    return Ok(status);
                }
                if let Some(target) = follower.recheck() {
                    let error = exec_current_args(&target);
                    tracing::warn!(%error, "daemon content exec failed; restarting current child");
                }
            }
            if terminate_signal_received() {
                return Ok(status);
            }
            child = DaemonChild::adopt(spawn_stats(&argv)?, wake.tx.clone());
        }

        match child.process.try_wait()? {
            Some(status) => return Ok(status),
            None => wait_wake(&wake.rx, Some(follower.next_poll())),
        }
    }
}

/// Hold a foreground host, restarting it only after a room-build change.
pub fn run_host(workspace_id: &WorkspaceId, argv: &[OsString]) -> io::Result<ExitStatus> {
    let Some((program, args)) = argv.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "daemon host needs a command",
        ));
    };
    let wake = signal_wake_channel()?;
    let mut follower = RoomBuildFollower::new(workspace_id);
    let mut command = crate::child_process::command(program);
    command.args(args);
    let child = command.spawn()?;
    let mut child = DaemonChild::adopt(child, wake.tx.clone());
    loop {
        if terminate_signal_received() {
            return wait_host_exit(&mut child, &wake);
        }
        if follower.poll_if_due(Instant::now()).is_some() {
            let status = stop_child_tree(
                &mut child,
                signal_hook::consts::signal::SIGHUP,
                host_stop_grace(),
                &wake,
            )?;
            {
                #[cfg(unix)]
                let _handoff_mask = CleanupSignalMask::block()?;
                if terminate_signal_received() {
                    return Ok(status);
                }
                if let Some(target) = follower.recheck() {
                    let error = exec_current_args(&target);
                    tracing::warn!(%error, "daemon host exec failed; restarting current host");
                }
            }
            if terminate_signal_received() {
                return Ok(status);
            }
            child = DaemonChild::adopt(command.spawn()?, wake.tx.clone());
        }
        if let Some(status) = child.process.try_wait()? {
            return Ok(status);
        }
        wait_wake(&wake.rx, Some(follower.next_poll()));
    }
}

fn wait_host_exit(child: &mut DaemonChild, wake: &SupervisorWake) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = child.process.try_wait()? {
            return Ok(status);
        }
        for signal in wake.signals.try_iter() {
            signal_unreaped_child(child.pid, child.start.as_deref(), |pid| {
                signal_host(pid, signal);
            });
        }
        wait_wake(&wake.rx, None);
    }
}

fn signal_unreaped_child(pid: u32, start: Option<&str>, signal: impl FnOnce(u32)) {
    if start.is_none_or(|start| remembered_process_is_live(pid, start)) {
        signal(pid);
    }
}

fn stop_child_tree(
    child: &mut DaemonChild,
    signal: i32,
    grace: Duration,
    wake: &SupervisorWake,
) -> io::Result<ExitStatus> {
    let mut tree: Vec<_> = child
        .start
        .clone()
        .into_iter()
        .map(|start| (child.pid, start))
        .collect();
    if signal == signal_hook::consts::signal::SIGTERM
        && child.process.try_wait()?.is_none()
        && child
            .start
            .as_deref()
            .is_none_or(|start| remembered_process_is_live(child.pid, start))
        && let Some(scope) = crate::proc::cgroup::scope_of(child.pid)
        && let Err(error) = crate::proc::cgroup::thaw(&scope)
    {
        tracing::warn!(pid = child.pid, %error, "could not thaw daemon child before SIGTERM");
    }
    if child.start.is_none() && child.process.try_wait()?.is_none() {
        remember_children(child.pid, &mut tree);
    }
    extend_child_tree(&mut tree);
    for (pid, start) in tree.iter().rev() {
        if remembered_process_is_live(*pid, start) {
            signal_host(*pid, signal);
        }
    }
    if child.start.is_none() && child.process.try_wait()?.is_none() {
        signal_host(child.pid, signal);
    }
    let mut deadline = Instant::now().checked_add(grace);
    loop {
        let status = if signal == signal_hook::consts::signal::SIGHUP && terminate_signal_received()
        {
            Some(wait_host_exit(child, wake)?)
        } else {
            child.process.try_wait()?
        };
        tree.retain(|(pid, start)| remembered_process_is_live(*pid, start));
        if let Some(status) = status
            && tree.is_empty()
        {
            return Ok(status);
        }
        let now = Instant::now();
        if deadline.is_some_and(|deadline| now >= deadline) {
            if child.start.is_none() && status.is_none() {
                remember_children(child.pid, &mut tree);
            }
            extend_child_tree(&mut tree);
            for (pid, start) in tree.iter().rev() {
                if remembered_process_is_live(*pid, start) {
                    signal_host(*pid, signal_hook::consts::signal::SIGKILL);
                }
            }
            if child.start.is_none() && child.process.try_wait()?.is_none() {
                signal_host(child.pid, signal_hook::consts::signal::SIGKILL);
            }
            deadline = None;
        }
        // Orphaned descendants do not wake the child's waiter.
        let poll = (!tree.is_empty()).then(|| now + CHILD_TREE_POLL);
        wait_wake(&wake.rx, deadline.into_iter().chain(poll).min());
    }
}

fn extend_child_tree(tree: &mut Vec<(u32, String)>) {
    let mut index = 0;
    while index < tree.len() {
        let (pid, start) = &tree[index];
        if remembered_process_is_live(*pid, start) {
            remember_children(*pid, tree);
        }
        index += 1;
    }
}

fn remember_children(parent: u32, tree: &mut Vec<(u32, String)>) {
    for pid in crate::proc::children(parent) {
        if !tree.iter().any(|(known, _)| *known == pid)
            && let Some(start) = crate::proc::process_start_token(pid)
        {
            tree.push((pid, start));
        }
    }
}

fn remembered_process_is_live(pid: u32, start: &str) -> bool {
    // macOS's liveness fallback can succeed without checking the start token.
    crate::proc::process_start_token(pid)
        .as_deref()
        .is_some_and(|actual| crate::proc::start_tokens_compatible(actual, start))
        && crate::proc::process_liveness(pid, Some(start)) == crate::proc::ProcessLiveness::Live
}

fn signal_host(pid: u32, signal: i32) {
    #[cfg(unix)]
    if let Ok(signal) = nix::sys::signal::Signal::try_from(signal) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), signal);
    }
}

fn host_stop_grace() -> Duration {
    #[cfg(feature = "testkit")]
    if let Some(millis) = crate::utils::env::var("RIMZ_TEST_DAEMON_HOST_STOP_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
    {
        return Duration::from_millis(millis);
    }
    HOST_STOP_GRACE
}

fn signal_wake_channel() -> io::Result<SupervisorWake> {
    reset_signal_flags();
    install_signal_handlers()?;
    let (tx, rx) = mpsc::channel();
    let (signal_tx, signals) = mpsc::channel();
    #[cfg(unix)]
    let cleanup_signals = vec![
        signal_hook::consts::signal::SIGHUP,
        signal_hook::consts::signal::SIGTERM,
    ];
    #[cfg(not(unix))]
    let cleanup_signals = Vec::new();
    let wake = tx.clone();
    register_signal_wake(cleanup_signals, move |signal| {
        let _ = signal_tx.send(signal);
        let _ = wake.send(());
    })?;
    #[cfg(unix)]
    CleanupSignalMask::unblock()?;
    Ok(SupervisorWake { tx, rx, signals })
}

fn spawn_stats(argv: &[String]) -> io::Result<Child> {
    let Some((program, rest)) = argv.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "daemon content pane resolved to an empty argv",
        ));
    };
    crate::child_process::command(program).args(rest).spawn()
}

fn reset_signal_flags() {
    terminate_signal_flag().store(0, Ordering::SeqCst);
    ignored_sigint_flag().store(false, Ordering::SeqCst);
}

fn terminate_signal_received() -> bool {
    terminate_signal_flag().load(Ordering::SeqCst) != 0
}

fn terminate_signal_flag() -> &'static Arc<AtomicUsize> {
    static FLAG: OnceLock<Arc<AtomicUsize>> = OnceLock::new();
    FLAG.get_or_init(|| Arc::new(AtomicUsize::new(0)))
}

fn ignored_sigint_flag() -> &'static Arc<AtomicBool> {
    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    FLAG.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

#[cfg(unix)]
fn install_signal_handlers() -> io::Result<()> {
    use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM};

    signal_hook::flag::register(SIGINT, ignored_sigint_flag().clone())?;
    for signal in [SIGHUP, SIGTERM] {
        signal_hook::flag::register_usize(
            signal,
            terminate_signal_flag().clone(),
            signal as usize,
        )?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_signal_handlers() -> io::Result<()> {
    Ok(())
}

fn terminate_child(child: &mut DaemonChild, wake: &SupervisorWake) -> io::Result<ExitStatus> {
    stop_child_tree(
        child,
        signal_hook::consts::signal::SIGTERM,
        CHILD_SIGNAL_GRACE,
        wake,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreaped_child_without_a_start_token_still_receives_its_signal() {
        let mut signalled = None;
        signal_unreaped_child(42, None, |pid| signalled = Some(pid));
        assert_eq!(signalled, Some(42));
    }

    #[test]
    fn stats_argv_runs_refreshing_held_stats() {
        assert_eq!(
            stats_argv(Path::new("/usr/bin/rimz")),
            vec![
                "/usr/bin/rimz".to_owned(),
                "stats".to_owned(),
                "--refresh".to_owned(),
                "--hold".to_owned(),
            ]
        );
    }

    #[test]
    fn daemon_content_wrapper_is_not_a_managed_host_marker() {
        assert!(!crate::pane::command_is_host(
            "/usr/bin/rimz daemon content --workspace-id ws_0123456789abcdef01234567"
        ));
    }
}
