use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::ids::{MuxName, PaneId};
use crate::mux::domain::ProcessDomain;
use crate::proc::ProcInfo;

#[cfg(unix)]
const SWEEP_GRACE: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KillOutcome {
    pub(crate) signalled: Vec<u32>,
    pub(crate) sigkilled: Vec<u32>,
}

#[cfg(any(unix, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequiredDomainCheck {
    World,
    Mux(MuxName),
}

fn names_session(cmdline: &str, session_name: &str, server_socket_name: Option<&str>) -> bool {
    let server_socket_name = server_socket_name.filter(|name| !name.is_empty());
    cmdline
        .split(|c: char| c.is_whitespace() || c == '/')
        .any(|token| token == session_name || server_socket_name == Some(token))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SweepScope {
    Teardown,
    LivenessProbe,
}

#[cfg(any(unix, test))]
fn classify_sweep_target(
    cmdline: &str,
    session_name: &str,
    server_socket_name: Option<&str>,
    workspace_id: &str,
    scope: SweepScope,
) -> Option<RequiredDomainCheck> {
    if !names_session(cmdline, session_name, server_socket_name) {
        return None;
    }
    let mux_server = super::binaries::is_zellij_server_cmdline(cmdline);
    let workspace_daemon = cmdline.contains(workspace_id)
        && (cmdline.contains("sidebar") || cmdline.contains("app-server"));
    if !(scope == SweepScope::Teardown && mux_server || workspace_daemon) {
        return None;
    }
    Some(if mux_server {
        RequiredDomainCheck::Mux(MuxName::Zellij)
    } else {
        RequiredDomainCheck::World
    })
}

#[cfg(any(unix, test))]
#[derive(Clone, Copy)]
struct SweepTarget<'a> {
    workspace_id: &'a str,
    session_name: &'a str,
    server_socket_name: Option<&'a str>,
}

#[cfg(any(unix, test))]
fn select_sweep_targets(
    procs: &[ProcInfo],
    my_uid: u32,
    target: SweepTarget<'_>,
    protected: &HashSet<u32>,
    scope: SweepScope,
    hook_identity: impl Fn(u32) -> Option<(Vec<std::ffi::OsString>, String)>,
) -> Vec<(u32, RequiredDomainCheck)> {
    procs
        .iter()
        .filter(|proc| proc.real_uid == my_uid)
        .filter(|proc| !protected.contains(&proc.pid))
        .filter_map(|proc| {
            classify_sweep_target(
                &proc.cmdline,
                target.session_name,
                target.server_socket_name,
                target.workspace_id,
                scope,
            )
            .or_else(|| {
                if scope != SweepScope::Teardown
                    || !["hooks feed", "hooks drain", "hooks apply"]
                        .iter()
                        .any(|command| proc.cmdline.contains(command))
                {
                    return None;
                }
                let (argv, pin) = hook_identity(proc.pid)?;
                let [program, command, subcommand, ..] = argv.as_slice() else {
                    return None;
                };
                (std::path::Path::new(program)
                    .file_name()
                    .is_some_and(|name| name == "rimz")
                    && command == "hooks"
                    && ["feed", "drain", "apply"]
                        .iter()
                        .any(|name| subcommand == name)
                    && pin == target.workspace_id)
                    .then_some(RequiredDomainCheck::World)
            })
            .map(|check| (proc.pid, check))
        })
        .collect()
}

pub(crate) fn protected_pids(procs: &[ProcInfo], self_pid: u32) -> HashSet<u32> {
    let parents: HashMap<u32, u32> = procs.iter().map(|proc| (proc.pid, proc.ppid)).collect();
    let mut protected = HashSet::new();
    let mut current = self_pid;
    while current != 0 && protected.insert(current) {
        let Some(parent) = parents.get(&current).copied() else {
            break;
        };
        current = parent;
    }
    protected
}

#[cfg(unix)]
pub(crate) fn sweep_orphan_processes(
    workspace_id: &str,
    session_name: &str,
    server_socket_name: Option<&str>,
    scope: SweepScope,
) -> KillOutcome {
    if let Ok(workspace) = crate::ids::WorkspaceId::parse(workspace_id)
        && let Err(error) = crate::proc::cgroup::thaw_workspace(&workspace)
    {
        tracing::warn!(%error, "could not thaw workspace before process sweep");
    }
    let procs = crate::proc::list_processes();
    let protected = protected_pids(&procs, std::process::id());
    let own_domain = ProcessDomain::current();
    let targets = select_sweep_targets(
        &procs,
        crate::proc::own_uid().unwrap_or(u32::MAX),
        SweepTarget {
            workspace_id,
            session_name,
            server_socket_name,
        },
        &protected,
        scope,
        |pid| {
            Some((
                crate::proc::argv(pid)?,
                crate::proc::env_var(pid, crate::workspace::ENV_WORKSPACE_ID)?,
            ))
        },
    )
    .into_iter()
    .filter_map(|(pid, check)| {
        let matches = match check {
            RequiredDomainCheck::World => own_domain.same_world_as_process(pid),
            RequiredDomainCheck::Mux(mux) => own_domain.same_mux_endpoint_as_process(pid, mux),
        };
        if matches { Some(pid) } else { None }
    })
    .collect::<Vec<_>>();
    kill_pids(&targets)
}

#[cfg(not(unix))]
pub(crate) fn sweep_orphan_processes(
    _workspace_id: &str,
    _session_name: &str,
    _server_socket_name: Option<&str>,
    _scope: SweepScope,
) -> KillOutcome {
    KillOutcome::default()
}

fn select_temp_unit_holders(
    procs: Vec<ProcInfo>,
    my_uid: u32,
    protected: &HashSet<u32>,
    units: &HashSet<(u64, u64)>,
    tmp_identity: impl Fn(u32) -> Option<(u64, u64)>,
) -> Vec<ProcInfo> {
    procs
        .into_iter()
        .filter(|proc| proc.real_uid == my_uid)
        .filter(|proc| !protected.contains(&proc.pid))
        .filter(|proc| tmp_identity(proc.pid).is_some_and(|tmp| units.contains(&tmp)))
        .collect()
}

pub(crate) fn temp_unit_holders(units: &[std::path::PathBuf]) -> Vec<ProcInfo> {
    let me = std::process::id();
    let tmp = std::path::Path::new("/tmp");
    let units: HashSet<(u64, u64)> = units
        .iter()
        .filter_map(|unit| crate::proc::root_path_identity(me, unit))
        .collect();
    if units.is_empty() {
        return Vec::new();
    }
    let procs = crate::proc::list_processes();
    let protected = protected_pids(&procs, me);
    select_temp_unit_holders(
        procs,
        crate::proc::own_uid().unwrap_or(u32::MAX),
        &protected,
        &units,
        |pid| {
            let identity = crate::proc::root_path_identity(pid, tmp);
            if identity.is_none() {
                tracing::debug!(
                    pid,
                    "cannot read the process root; not a scoped view holder"
                );
            }
            identity
        },
    )
}

#[cfg(unix)]
pub(crate) fn reload_stats_dashboards() -> Vec<u32> {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    #[cfg(feature = "testkit")]
    if crate::utils::env::var_os("RIMZ_TEST_SKIP_STATS_RELOAD").is_some() {
        return Vec::new();
    }
    let procs = crate::proc::list_processes();
    let protected = protected_pids(&procs, std::process::id());
    let my_uid = crate::proc::own_uid().unwrap_or(u32::MAX);
    let own_domain = ProcessDomain::current();
    let targets: Vec<u32> = procs
        .iter()
        .filter(|proc| proc.real_uid == my_uid)
        .filter(|proc| !protected.contains(&proc.pid))
        .filter(|proc| stats_reload_candidate(proc, &procs))
        .filter(|proc| own_domain.same_world_as_process(proc.pid))
        .map(|proc| proc.pid)
        .collect();
    for &pid in &targets {
        let _ = kill(Pid::from_raw(pid as i32), Signal::SIGUSR1);
    }
    targets
}

#[cfg(not(unix))]
pub(crate) fn reload_stats_dashboards() -> Vec<u32> {
    Vec::new()
}

#[cfg(any(unix, test))]
fn is_stats_refresh(cmdline: &str) -> bool {
    let Some(args) = cmdline
        .strip_prefix("rimz ")
        .or_else(|| cmdline.rsplit_once("/rimz ").map(|(_, args)| args))
    else {
        return false;
    };
    let mut saw_stats = false;
    for arg in args.split_whitespace() {
        if arg == "stats" {
            saw_stats = true;
        } else if saw_stats && arg == "--refresh" {
            return true;
        }
    }
    false
}

#[cfg(any(unix, test))]
fn stats_reload_candidate(proc: &ProcInfo, procs: &[ProcInfo]) -> bool {
    is_stats_refresh(&proc.cmdline)
        && !procs
            .iter()
            .find(|parent| parent.pid == proc.ppid)
            .is_some_and(|parent| following_content_supervisor(&parent.cmdline))
}

#[cfg(any(unix, test))]
fn following_content_supervisor(cmdline: &str) -> bool {
    let mut words = cmdline.split_whitespace().peekable();
    let mut content = false;
    let mut workspace = false;
    while let Some(word) = words.next() {
        content |= word == "daemon" && words.peek() == Some(&"content");
        workspace |= word == "--workspace-id" || word.starts_with("--workspace-id=");
    }
    content && workspace
}

pub(crate) fn is_sidebar_serve(cmdline: &str, workspace_id: &str, session_name: &str) -> bool {
    let mut words = cmdline.split_whitespace().peekable();
    let mut serve_command = false;
    while let Some(word) = words.next() {
        serve_command |= word == "sidebar" && words.peek() == Some(&"serve");
    }
    serve_command && names_session(cmdline, session_name, None) && cmdline.contains(workspace_id)
}

pub(crate) fn attributed_pane(pid: u32, mux: MuxName) -> Option<PaneId> {
    let key = super::pane_env_key(mux);
    Some(super::pane_from_env_value(
        mux,
        &crate::proc::env_var(pid, key)?,
    ))
}

pub(super) fn kill_sidebar_serve_for_pane(
    workspace_id: &str,
    session_name: &str,
    pane: &PaneId,
    mux: MuxName,
) -> usize {
    let procs = crate::proc::list_processes();
    let protected = protected_pids(&procs, std::process::id());
    let my_uid = crate::proc::own_uid().unwrap_or(u32::MAX);
    let own_domain = ProcessDomain::current();
    let targets: Vec<u32> = procs
        .iter()
        .filter(|proc| proc.real_uid == my_uid)
        .filter(|proc| !protected.contains(&proc.pid))
        .filter(|proc| is_sidebar_serve(&proc.cmdline, workspace_id, session_name))
        .filter(|proc| attributed_pane(proc.pid, mux).as_ref() == Some(pane))
        .filter(|proc| own_domain.same_mux_endpoint_as_process(proc.pid, mux))
        .map(|proc| proc.pid)
        .collect();
    kill_pids(&targets).signalled.len()
}

#[cfg(unix)]
pub(crate) fn kill_pids(targets: &[u32]) -> KillOutcome {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    if targets.is_empty() {
        return KillOutcome::default();
    }
    let signal = |pid: u32, sig: Signal| {
        let _ = kill(Pid::from_raw(pid as i32), sig);
    };
    let mut live = targets
        .iter()
        .map(|&pid| (pid, crate::proc::process_start_token(pid)))
        .collect::<Vec<_>>();
    for &pid in targets {
        if let Some(scope) = crate::proc::cgroup::scope_of(pid)
            && let Err(error) = crate::proc::cgroup::thaw(&scope)
        {
            tracing::warn!(%error, pid, "could not thaw process scope before termination");
        }
        signal(pid, Signal::SIGTERM);
    }
    wait_for_exit(&mut live, SWEEP_GRACE);
    let sigkilled = live.iter().map(|(pid, _)| *pid).collect::<Vec<_>>();
    for &pid in &sigkilled {
        signal(pid, Signal::SIGKILL);
    }
    wait_for_exit(&mut live, Duration::from_secs(2));
    if !live.is_empty() {
        let survived = live.iter().map(|(pid, _)| *pid).collect::<Vec<_>>();
        tracing::warn!(pids = ?survived, "processes survived the room process sweep");
    }
    KillOutcome {
        signalled: targets.to_vec(),
        sigkilled,
    }
}

#[cfg(unix)]
fn wait_for_exit(targets: &mut Vec<(u32, Option<String>)>, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        targets.retain(|(pid, start)| {
            crate::proc::process_liveness(*pid, start.as_deref())
                == crate::proc::ProcessLiveness::Live
        });
        if targets.is_empty() || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(
            Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_pids(_targets: &[u32]) -> KillOutcome {
    KillOutcome::default()
}

#[cfg(test)]
mod tests;
