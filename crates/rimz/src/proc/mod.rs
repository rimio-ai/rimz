mod bounded;
pub mod cgroup;
pub(crate) mod command;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod memo;
pub(crate) mod memory;
mod pane_probe;
pub(crate) mod pressure;
pub mod stream;

pub(crate) use bounded::{
    BoundedOutput, KillScope, OutputLimits, pump_child, run_bounded_output, run_limited_output,
};

use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::time::Instant;

#[cfg(all(target_os = "linux", any(test, feature = "testkit")))]
use crate::testkit::host_pass::{Counter, count};

pub(crate) fn with_read_memo<T>(read: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "linux")]
    {
        memo::scope(read)
    }
    #[cfg(not(target_os = "linux"))]
    {
        read()
    }
}

pub fn boot_id() -> Option<String> {
    static BOOT_ID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    BOOT_ID
        .get_or_init(|| {
            if !cfg!(target_os = "linux") {
                return None;
            }
            let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
            let id = id.trim().to_owned();
            (!id.is_empty()).then_some(id)
        })
        .clone()
}

pub fn pid_namespace_id() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt as _;

        static PID_NS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        PID_NS
            .get_or_init(|| {
                std::fs::metadata("/proc/self/ns/pid")
                    .ok()
                    .map(|meta| meta.ino().to_string())
            })
            .as_deref()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessLiveness {
    Live,
    Dead,
    ForeignNamespace,
}

fn split_ns_token(token: &str) -> (Option<&str>, &str) {
    let Some(rest) = token.strip_prefix("ns:") else {
        return (None, token);
    };
    let Some((ns, payload)) = rest.split_once(':') else {
        return (None, token);
    };
    if ns.is_empty() || payload.is_empty() || !ns.bytes().all(|b| b.is_ascii_digit()) {
        return (None, token);
    }
    (Some(ns), payload)
}

pub(crate) fn start_tokens_compatible(a: &str, b: &str) -> bool {
    let (ns_a, payload_a) = split_ns_token(a);
    let (ns_b, payload_b) = split_ns_token(b);
    if payload_a != payload_b {
        return false;
    }
    match (ns_a, ns_b) {
        (Some(ns_a), Some(ns_b)) => ns_a == ns_b,
        _ => true,
    }
}

pub(crate) fn token_in_current_namespace(token: &str) -> bool {
    token_in_namespace(token, pid_namespace_id())
}

#[cfg(target_os = "linux")]
static HOST_PID_NS_AUTHORITY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    static TEST_HOST_PID_NS_AUTHORITY: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

pub(crate) fn mark_current_ns_is_host() {
    #[cfg(target_os = "linux")]
    HOST_PID_NS_AUTHORITY.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn has_host_pid_ns_authority() -> bool {
    #[cfg(target_os = "linux")]
    {
        #[cfg(test)]
        if let Some(override_val) = TEST_HOST_PID_NS_AUTHORITY.with(std::cell::Cell::get) {
            return override_val;
        }
        HOST_PID_NS_AUTHORITY.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn pid_shares_current_namespace(pid: u32) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Some(current_ns) = pid_namespace_id().and_then(|ns| ns.parse::<u64>().ok()) else {
        return false;
    };
    std::fs::metadata(format!("/proc/{pid}/ns/pid"))
        .ok()
        .is_some_and(|meta| meta.ino() == current_ns)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn pid_shares_current_namespace(_pid: u32) -> bool {
    true
}

fn token_in_namespace(token: &str, current_ns: Option<&str>) -> bool {
    match (split_ns_token(token).0, current_ns) {
        (Some(token_ns), Some(current_ns)) => token_ns == current_ns,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

#[cfg(target_os = "linux")]
fn format_start_token(ticks: u64, ns: Option<&str>) -> String {
    match ns {
        Some(ns) => format!("ns:{ns}:{ticks}"),
        None => ticks.to_string(),
    }
}

pub const REMOTE_LINEAGE_ENV: &str = "RIMZ_REMOTE_LINEAGE";

#[cfg(test)]
pub(crate) use pane_probe::in_pane_agent_starts_with_stdio;
pub use pane_probe::{HostedAgentProcess, hosted_agent_process_for_root};
pub(crate) use pane_probe::{
    command_starts_with_elevation_wrapper, elevated_in_pane_agent, hosted_agent_absent_under_root,
    in_pane_agent_process_for_root, in_pane_agent_start_for_root, in_pane_agent_starts,
};

#[doc(hidden)]
pub fn tail_output(bytes: &[u8], cap: usize) -> String {
    let start = bytes.len().saturating_sub(cap);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

#[cfg(target_os = "macos")]
pub use macos::{
    argv, children, clk_tck, comm, comm_and_ppid, cwd, env_var, list_processes, process_liveness,
    process_start_token, write_bytes,
};
#[cfg(target_os = "macos")]
pub(crate) use macos::{
    cmdline, environ, exe_path, io_bytes, process_start, real_uid, stat_metrics,
};

fn git_binary() -> PathBuf {
    crate::utils::env::which_cached("git")
}

pub(crate) fn git_command(worktree: &Path) -> Command {
    testkit::count_spawn();
    git_command_uncounted(worktree)
}

pub(crate) fn git_command_uncounted(worktree: &Path) -> Command {
    let mut cmd = crate::child_process::command(git_binary());
    cmd.arg("-C").arg(worktree);
    cmd
}

pub(crate) fn run_bounded_git_output(
    worktree: &Path,
    args: &[&str],
    timeout: Duration,
) -> std::io::Result<BoundedOutput> {
    let mut command = git_command_uncounted(worktree);
    command.args(args);
    run_bounded_output(&mut command, timeout)
}

fn bin_name(stem: &str) -> String {
    format!("{stem}{}", crate::utils::env::consts::EXE_SUFFIX)
}

pub fn rimz_exe() -> PathBuf {
    crate::disk::paths::env_path("RIMZ_BIN")
        .or_else(|| {
            crate::utils::env::process::current_exe()
                .ok()
                .and_then(|exe| resolve_existing_or_replacement(&exe))
        })
        .unwrap_or_else(|| PathBuf::from(bin_name("rimz")))
}

pub(crate) const USER_SHELL_ENV: &str = "RIMZ_USER_SHELL";

pub(crate) fn user_shell() -> Option<PathBuf> {
    user_shell_from(env_shell(USER_SHELL_ENV), env_shell("SHELL"))
}

fn user_shell_from(stamped: Option<PathBuf>, shell: Option<PathBuf>) -> Option<PathBuf> {
    match stamped.or(shell) {
        Some(shell) => launchable_shell(&shell).then_some(shell),
        None => passwd_shell().filter(|shell| launchable_shell(shell)),
    }
}

pub fn user_shell_program() -> String {
    user_shell()
        .unwrap_or_else(|| PathBuf::from("sh"))
        .to_string_lossy()
        .into_owned()
}

pub fn shell_pane_name() -> String {
    let shell = user_shell_program();
    Path::new(&shell)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| "sh".to_owned())
}

fn env_shell(key: &str) -> Option<PathBuf> {
    crate::utils::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn passwd_shell() -> Option<PathBuf> {
    let user = nix::unistd::User::from_uid(nix::unistd::Uid::current())
        .ok()
        .flatten()?;
    Some(user.shell)
}

pub(crate) fn launchable_shell(shell: &Path) -> bool {
    !is_login_disabled_shell(shell) && shell_exists(shell)
}

fn is_login_disabled_shell(shell: &Path) -> bool {
    shell
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| matches!(name, "false" | "nologin"))
        .unwrap_or(false)
}

fn shell_exists(shell: &Path) -> bool {
    if shell.is_absolute() {
        return shell.is_file();
    }
    crate::utils::env::which(shell).is_ok()
}

pub fn path_copies(program: &std::ffi::OsStr, exclude: Option<&Path>) -> Vec<(PathBuf, PathBuf)> {
    let path = crate::utils::env::var_os("PATH");
    let cwd = crate::utils::env::current_dir().ok();
    path_copies_with(program, path.as_deref(), cwd.as_deref(), exclude)
}

fn path_copies_with(
    program: &std::ffi::OsStr,
    path: Option<&std::ffi::OsStr>,
    cwd: Option<&Path>,
    exclude: Option<&Path>,
) -> Vec<(PathBuf, PathBuf)> {
    let Some(path) = path else {
        return Vec::new();
    };
    let mut seen: HashSet<_> = exclude.and_then(file_identity).into_iter().collect();
    crate::utils::env::which_in_all(program, Some(path), cwd)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|path| path.canonicalize().ok().map(|canonical| (path, canonical)))
        .filter(|(_, canonical)| file_identity(canonical).is_some_and(|key| seen.insert(key)))
        .collect()
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

pub fn resolve_existing_or_replacement(path: &Path) -> Option<PathBuf> {
    resolve_existing_or_replacement_with(path, Path::is_file)
}

fn resolve_existing_or_replacement_with(
    path: &Path,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if exists(path) {
        return Some(path.to_path_buf());
    }
    strip_deleted_suffix(path).filter(|candidate| exists(candidate))
}

fn strip_deleted_suffix(path: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    const DELETED_SUFFIX: &[u8] = b" (deleted)";
    let stripped = path.as_os_str().as_bytes().strip_suffix(DELETED_SUFFIX)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(stripped)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub real_uid: u32,
    pub cmdline: String,
}

#[cfg(target_os = "linux")]
fn proc_pids() -> Option<impl Iterator<Item = u32>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    Some(entries.flatten().filter_map(|entry| {
        entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
    }))
}

#[cfg(target_os = "linux")]
pub fn list_processes() -> Vec<ProcInfo> {
    let Some(pids) = proc_pids() else {
        return Vec::new();
    };
    pids.filter_map(read_proc).collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn list_processes() -> Vec<ProcInfo> {
    Vec::new()
}

fn process_group_has_env(pgid: u32, key: &str, value: &str) -> bool {
    use nix::unistd::{Pid, getpgid};

    let Ok(pgid) = i32::try_from(pgid) else {
        return false;
    };
    if pgid <= 0 {
        return false;
    }
    let group = Pid::from_raw(pgid);
    #[cfg(target_os = "linux")]
    let Some(mut pids) = proc_pids() else {
        return false;
    };
    #[cfg(not(target_os = "linux"))]
    let mut pids = list_processes().into_iter().map(|process| process.pid);
    pids.any(|pid| {
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        let member = Pid::from_raw(raw);
        getpgid(Some(member)) == Ok(group)
            && env_var(pid, key).as_deref() == Some(value)
            && process_liveness(pid, None) == ProcessLiveness::Live
            && getpgid(Some(member)) == Ok(group)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupKillAuth {
    Denied,
    LeaderAndGroup,
    GroupOnly,
}

pub(crate) fn kill_owned_group(pid: u32, start: Option<&str>, (key, value): (&str, &str)) {
    use nix::sys::signal::{Signal, kill, killpg};

    let auth = kill_owned_group_allows(
        pid_namespace_id(),
        start,
        || process_start_token(pid),
        || process_group_has_env(pid, key, value),
    );
    kill_owned_group_with(
        pid,
        auth,
        |pid| killpg(pid, Signal::SIGKILL),
        |pid| kill(pid, Signal::SIGKILL),
    );
}

fn kill_owned_group_with(
    pid: u32,
    auth: GroupKillAuth,
    kill_group: impl FnOnce(nix::unistd::Pid) -> Result<(), nix::errno::Errno>,
    kill_leader: impl FnOnce(nix::unistd::Pid) -> Result<(), nix::errno::Errno>,
) {
    if auth != GroupKillAuth::Denied
        && let Ok(pid) = i32::try_from(pid)
    {
        let pid = nix::unistd::Pid::from_raw(pid);
        if kill_group(pid) == Err(nix::errno::Errno::ESRCH) && auth == GroupKillAuth::LeaderAndGroup
        {
            let _ = kill_leader(pid);
        }
    }
}

fn kill_owned_group_allows(
    current_ns: Option<&str>,
    start: Option<&str>,
    actual_token: impl FnOnce() -> Option<String>,
    env_fallback: impl FnOnce() -> bool,
) -> GroupKillAuth {
    if start.is_some_and(|token| !token_in_namespace(token, current_ns)) {
        return GroupKillAuth::Denied;
    }
    match actual_token() {
        Some(token) if start.is_some_and(|expected| start_tokens_compatible(&token, expected)) => {
            GroupKillAuth::LeaderAndGroup
        }
        Some(_) => GroupKillAuth::Denied,
        None if env_fallback() => GroupKillAuth::GroupOnly,
        None => GroupKillAuth::Denied,
    }
}

#[cfg(target_os = "linux")]
pub fn comm(pid: u32) -> Option<String> {
    memo::text(Some(pid), "comm", parse_comm)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn comm(_pid: u32) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub fn comm_and_ppid(pid: u32) -> Option<(String, u32)> {
    memo::text(Some(pid), "status", parse_status_name_ppid)
}

#[cfg(target_os = "linux")]
pub fn argv(pid: u32) -> Option<Vec<std::ffi::OsString>> {
    parse_argv(&memo::file(Some(pid), "cmdline")?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn argv(_pid: u32) -> Option<Vec<std::ffi::OsString>> {
    None
}

#[cfg(target_os = "linux")]
fn parse_argv(raw: &[u8]) -> Option<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStringExt as _;

    if raw.is_empty() {
        return None;
    }
    let raw = raw.strip_suffix(b"\0").unwrap_or(raw);
    Some(
        raw.split(|byte| *byte == 0)
            .map(|arg| std::ffi::OsString::from_vec(arg.to_vec()))
            .collect(),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn comm_and_ppid(_pid: u32) -> Option<(String, u32)> {
    None
}

pub(crate) fn ancestor_pids() -> Vec<u32> {
    ancestor_pids_from(
        std::process::id(),
        std::os::unix::process::parent_id(),
        |pid| comm_and_ppid(pid).map(|(_, parent)| parent),
    )
}

fn ancestor_pids_from(
    self_pid: u32,
    initial_parent: u32,
    parent_of: impl Fn(u32) -> Option<u32>,
) -> Vec<u32> {
    let mut ancestors = Vec::new();
    let mut pid = initial_parent;
    for _ in 0..32 {
        if pid <= 1 || pid == self_pid || ancestors.contains(&pid) {
            break;
        }
        ancestors.push(pid);
        let Some(parent) = parent_of(pid) else {
            break;
        };
        pid = parent;
    }
    ancestors
}

pub(crate) fn whole_ancestor_pids(pid: u32) -> Vec<u32> {
    whole_parent_chain(pid, |pid| comm_and_ppid(pid).map(|(_, parent)| parent))
}

fn whole_parent_chain(pid: u32, parent_of: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut child = pid;
    for _ in 0..32 {
        let Some(parent) = parent_of(child) else {
            return Vec::new();
        };
        if parent <= 1 {
            return chain;
        }
        if parent == pid || chain.contains(&parent) {
            return Vec::new();
        }
        chain.push(parent);
        child = parent;
    }
    Vec::new()
}

#[cfg(target_os = "linux")]
pub fn env_var(pid: u32, key: &str) -> Option<String> {
    parse_environ(&std::fs::read(format!("/proc/{pid}/environ")).ok()?, key)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn env_var(_pid: u32, _key: &str) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn environ(pid: u32) -> Option<Vec<(String, String)>> {
    Some(parse_environ_pairs(
        &std::fs::read(format!("/proc/{pid}/environ")).ok()?,
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn environ(_pid: u32) -> Option<Vec<(String, String)>> {
    None
}

#[cfg(target_os = "linux")]
fn parse_environ(raw: &[u8], key: &str) -> Option<String> {
    String::from_utf8_lossy(raw)
        .split('\0')
        .filter_map(parse_environ_pair)
        .find_map(|(candidate, value)| (candidate == key).then(|| value.to_owned()))
}

#[cfg(target_os = "linux")]
fn parse_environ_pairs(raw: &[u8]) -> Vec<(String, String)> {
    String::from_utf8_lossy(raw)
        .split('\0')
        .filter_map(parse_environ_pair)
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

#[cfg(target_os = "linux")]
fn parse_environ_pair(pair: &str) -> Option<(&str, &str)> {
    pair.split_once('=')
}

#[cfg(target_os = "linux")]
const MAX_PROCESS_FDS_SCANNED: usize = 4096;

#[cfg(target_os = "linux")]
fn socket_inodes(fd_dir: &Path) -> BTreeSet<u64> {
    let Ok(entries) = std::fs::read_dir(fd_dir) else {
        return BTreeSet::new();
    };
    entries
        .flatten()
        .take(MAX_PROCESS_FDS_SCANNED)
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter_map(|target| socket_inode(target.as_os_str().to_string_lossy().as_ref()))
        .collect()
}

#[cfg(any(target_os = "linux", test))]
fn socket_inode(target: &str) -> Option<u64> {
    target
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
pub fn socket_inodes_for_env(
    proc_root: &Path,
    uid: u32,
    key: &str,
    value: &str,
    requested: &BTreeSet<u64>,
) -> BTreeSet<u64> {
    use std::os::unix::fs::MetadataExt as _;

    let mut found = BTreeSet::new();
    if requested.is_empty() {
        return found;
    }
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return found;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
            .is_none()
            || !entry.metadata().is_ok_and(|metadata| metadata.uid() == uid)
        {
            continue;
        }
        let inodes = socket_inodes(&entry.path().join("fd"));
        if inodes.is_disjoint(requested) {
            continue;
        }
        let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
            continue;
        };
        if parse_environ(&environ, key).as_deref() == Some(value) {
            found.extend(inodes.intersection(requested));
            if found.len() == requested.len() {
                break;
            }
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn parse_comm(raw: &str) -> Option<String> {
    let name = raw.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(target_os = "linux")]
fn read_proc(pid: u32) -> Option<ProcInfo> {
    let (ppid, real_uid) = memo::text(Some(pid), "status", parse_status_identity)?;
    Some(ProcInfo {
        pid,
        ppid,
        real_uid,
        cmdline: cmdline(pid)?,
    })
}

#[cfg(target_os = "linux")]
fn parse_status_identity(status: &str) -> Option<(u32, u32)> {
    let mut ppid = None;
    let mut real_uid = None;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            ppid = rest.trim().parse::<u32>().ok();
        } else if let Some(rest) = line.strip_prefix("Uid:") {
            real_uid = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u32>().ok());
        }
        if ppid.is_some() && real_uid.is_some() {
            break;
        }
    }
    Some((ppid?, real_uid?))
}

#[cfg(target_os = "linux")]
fn parse_status_name_ppid(status: &str) -> Option<(String, u32)> {
    let mut name = None;
    let mut ppid = None;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Name:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                name = Some(trimmed.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("PPid:") {
            ppid = rest.trim().parse::<u32>().ok();
        }
        if name.is_some() && ppid.is_some() {
            break;
        }
    }
    Some((name?, ppid?))
}

#[cfg(target_os = "linux")]
pub(crate) fn cmdline(pid: u32) -> Option<String> {
    let raw = memo::file(Some(pid), "cmdline")?;
    Some(
        String::from_utf8_lossy(&raw)
            .replace('\0', " ")
            .trim()
            .to_owned(),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn cmdline(_pid: u32) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn real_uid(pid: u32) -> Option<u32> {
    memo::text(Some(pid), "status", parse_status_identity).map(|(_, uid)| uid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn real_uid(_pid: u32) -> Option<u32> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn process_start(pid: u32) -> Option<jiff::Timestamp> {
    let ticks = memo::text(Some(pid), "stat", parse_starttime_ticks)?;
    let btime = memo::text(None, "stat", parse_btime)?;
    let seconds = btime.checked_add((ticks / clk_tck()) as i64)?;
    jiff::Timestamp::from_second(seconds).ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn process_start(_pid: u32) -> Option<jiff::Timestamp> {
    None
}

#[cfg(target_os = "linux")]
pub fn process_start_token(pid: u32) -> Option<String> {
    memo::text(Some(pid), "stat", parse_starttime_ticks)
        .map(|ticks| format_start_token(ticks, pid_namespace_id()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_start_token(_pid: u32) -> Option<String> {
    None
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn with_host_pid_ns_authority<T>(authorized: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_HOST_PID_NS_AUTHORITY.with(|cell| cell.set(self.0));
        }
    }
    let _reset = Reset(TEST_HOST_PID_NS_AUTHORITY.with(|cell| cell.replace(Some(authorized))));
    f()
}

#[cfg(target_os = "linux")]
pub fn process_liveness(pid: u32, expected_start: Option<&str>) -> ProcessLiveness {
    process_liveness_in(
        pid_namespace_id(),
        has_host_pid_ns_authority(),
        pid,
        expected_start,
        || stat_metrics(pid),
        child_ns_process_is_live,
    )
}

#[cfg(target_os = "linux")]
fn process_liveness_in(
    current_ns: Option<&str>,
    host_authority: bool,
    pid: u32,
    expected_start: Option<&str>,
    read_metrics: impl FnOnce() -> Option<StatMetrics>,
    child_ns_live: impl FnOnce(&str, u32, u64) -> bool,
) -> ProcessLiveness {
    if let Some(expected) = expected_start {
        let (token_ns, payload) = split_ns_token(expected);
        if let Some(token_ns) = token_ns {
            match current_ns {
                None => return ProcessLiveness::ForeignNamespace,
                Some(cur) if token_ns != cur => {
                    if !host_authority {
                        return ProcessLiveness::ForeignNamespace;
                    }
                    let Ok(ticks) = payload.parse::<u64>() else {
                        return ProcessLiveness::Dead;
                    };
                    return if child_ns_live(token_ns, pid, ticks) {
                        ProcessLiveness::ForeignNamespace
                    } else {
                        ProcessLiveness::Dead
                    };
                }
                Some(_) => {}
            }
        }
    }
    let Some(metrics) = read_metrics() else {
        return ProcessLiveness::Dead;
    };
    stat_metrics_liveness(metrics, expected_start, current_ns)
}

#[cfg(target_os = "linux")]
const FOREIGN_NS_CACHE_TTL: Duration = Duration::from_millis(500);

#[cfg(target_os = "linux")]
struct ForeignNsCache {
    scanned_at: Instant,
    scan_floor_ticks: Option<u64>,
    entries: HashMap<(u64, u32, u64), u32>,
}

#[cfg(target_os = "linux")]
fn parse_nspid_innermost(status: &str) -> Option<u32> {
    status.lines().find_map(|line| {
        line.strip_prefix("NSpid:")?
            .split_whitespace()
            .last()?
            .parse::<u32>()
            .ok()
    })
}

#[cfg(target_os = "linux")]
fn proc_uptime_floor_ticks() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let hz = clk_tck();
    let ticks = (secs * (hz as f64)).floor() as u64;
    Some(ticks.saturating_sub(hz))
}

#[cfg(target_os = "linux")]
fn verify_host_pid_in_ns(
    host_pid: u32,
    target_ino: u64,
    inner_pid: u32,
    expected_ticks: u64,
) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    if !std::fs::metadata(format!("/proc/{host_pid}/ns/pid"))
        .ok()
        .is_some_and(|meta| meta.ino() == target_ino)
    {
        return false;
    }
    let Some(stat) = std::fs::read_to_string(format!("/proc/{host_pid}/stat")).ok() else {
        return false;
    };
    let Some(metrics) = parse_stat_metrics(&stat, page_size_kb()) else {
        return false;
    };
    if matches!(metrics.state, 'Z' | 'X') || metrics.start_ticks != expected_ticks {
        return false;
    }
    std::fs::read_to_string(format!("/proc/{host_pid}/status"))
        .ok()
        .and_then(|status| parse_nspid_innermost(&status))
        == Some(inner_pid)
}

#[cfg(target_os = "linux")]
fn scan_foreign_ns_processes(current_ns_ino: u64) -> HashMap<(u64, u32, u64), u32> {
    use std::os::unix::fs::MetadataExt as _;

    let mut entries = HashMap::new();
    let Some(pids) = proc_pids() else {
        return entries;
    };
    let page_kb = page_size_kb();
    for host_pid in pids {
        let Ok(ns_meta) = std::fs::metadata(format!("/proc/{host_pid}/ns/pid")) else {
            continue;
        };
        let ns_ino = ns_meta.ino();
        if ns_ino == current_ns_ino {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{host_pid}/stat")) else {
            continue;
        };
        let Some(metrics) = parse_stat_metrics(&stat, page_kb) else {
            continue;
        };
        if matches!(metrics.state, 'Z' | 'X') {
            continue;
        }
        let Ok(status) = std::fs::read_to_string(format!("/proc/{host_pid}/status")) else {
            continue;
        };
        let Some(inner_pid) = parse_nspid_innermost(&status) else {
            continue;
        };
        entries.insert((ns_ino, inner_pid, metrics.start_ticks), host_pid);
    }
    entries
}

#[cfg(target_os = "linux")]
fn child_ns_process_is_live(target_ns: &str, inner_pid: u32, expected_ticks: u64) -> bool {
    static CACHE: std::sync::Mutex<Option<ForeignNsCache>> = std::sync::Mutex::new(None);

    let Ok(target_ino) = target_ns.parse::<u64>() else {
        return false;
    };
    let Some(current_ns_ino) = pid_namespace_id().and_then(|ns| ns.parse::<u64>().ok()) else {
        return false;
    };
    let key = (target_ino, inner_pid, expected_ticks);

    if let Some(entries) = memo::foreign_ns_entries(|| scan_foreign_ns_processes(current_ns_ino)) {
        return entries.contains_key(&key);
    }

    let cached_hit = {
        let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cache) = guard.as_ref() {
            if let Some(&host_pid) = cache.entries.get(&key) {
                Some(Ok(host_pid))
            } else if cache.scanned_at.elapsed() < FOREIGN_NS_CACHE_TTL
                && cache
                    .scan_floor_ticks
                    .is_some_and(|floor| expected_ticks < floor)
            {
                Some(Err(()))
            } else {
                None
            }
        } else {
            None
        }
    };

    match cached_hit {
        Some(Ok(host_pid)) => {
            if verify_host_pid_in_ns(host_pid, target_ino, inner_pid, expected_ticks) {
                return true;
            }
            let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cache) = guard.as_mut() {
                cache.entries.remove(&key);
            }
            false
        }
        Some(Err(())) => false,
        None => {
            let floor = proc_uptime_floor_ticks();
            let entries = scan_foreign_ns_processes(current_ns_ino);
            let found = entries.contains_key(&key);
            let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ForeignNsCache {
                scanned_at: Instant::now(),
                scan_floor_ticks: floor,
                entries,
            });
            found
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_liveness(pid: u32, _expected_start: Option<&str>) -> ProcessLiveness {
    if unix_kill_probe(pid) {
        ProcessLiveness::Live
    } else {
        ProcessLiveness::Dead
    }
}

#[cfg(not(target_os = "linux"))]
fn unix_kill_probe(pid: u32) -> bool {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    matches!(kill(Pid::from_raw(pid), None), Ok(()) | Err(Errno::EPERM))
}

#[cfg(target_os = "linux")]
pub fn cwd(pid: u32) -> Option<std::path::PathBuf> {
    memo::cwd(pid, || {
        #[cfg(any(test, feature = "testkit"))]
        count(Counter::ProcCwd);
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StdioTerminal {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Terminal,
    NotTerminal,
    Unreadable,
}

#[cfg(target_os = "linux")]
const TTY_DEVICE_MAJOR: u32 = 4;
#[cfg(target_os = "linux")]
const TTY_AUX_DEVICE_MAJOR: u32 = 5;
#[cfg(target_os = "linux")]
const UNIX98_PTS_MAJOR_START: u32 = 136;
#[cfg(target_os = "linux")]
const UNIX98_PTS_MAJOR_END: u32 = 143;

#[cfg(target_os = "linux")]
fn stdio_terminal(pid: u32) -> StdioTerminal {
    memo::stdio_terminal(pid, || {
        #[cfg(any(test, feature = "testkit"))]
        count(Counter::ProcStdio);
        let [stdin, stdout] = [0, 1].map(|fd| {
            rustix::fs::statx(
                rustix::fs::CWD,
                format!("/proc/{pid}/fd/{fd}"),
                rustix::fs::AtFlags::STATX_DONT_SYNC,
                rustix::fs::StatxFlags::TYPE,
            )
            .ok()
        });
        if stdin
            .as_ref()
            .is_some_and(|target| !is_terminal_device(target))
            || stdout
                .as_ref()
                .is_some_and(|target| !is_terminal_device(target) && !is_regular_file(target))
        {
            StdioTerminal::NotTerminal
        } else if stdin.is_some() && stdout.is_some() {
            StdioTerminal::Terminal
        } else {
            StdioTerminal::Unreadable
        }
    })
}

#[cfg(target_os = "linux")]
fn is_regular_file(target: &rustix::fs::Statx) -> bool {
    rustix::fs::FileType::from_raw_mode(u32::from(target.stx_mode))
        == rustix::fs::FileType::RegularFile
}

#[cfg(target_os = "linux")]
fn is_terminal_device(target: &rustix::fs::Statx) -> bool {
    let file_type = rustix::fs::FileType::from_raw_mode(u32::from(target.stx_mode));
    file_type == rustix::fs::FileType::CharacterDevice
        && matches!(
            target.stx_rdev_major,
            TTY_DEVICE_MAJOR | TTY_AUX_DEVICE_MAJOR | UNIX98_PTS_MAJOR_START..=UNIX98_PTS_MAJOR_END
        )
}

#[cfg(not(target_os = "linux"))]
fn stdio_terminal(_pid: u32) -> StdioTerminal {
    StdioTerminal::Unreadable
}

#[cfg(target_os = "linux")]
pub(crate) fn root_path_identity(pid: u32, path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    let seen = Path::new("/proc")
        .join(pid.to_string())
        .join("root")
        .join(path.strip_prefix("/").ok()?);
    let metadata = std::fs::metadata(seen).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn root_path_identity(_pid: u32, _path: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn exe_path(pid: u32) -> Option<(std::path::PathBuf, bool)> {
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    match strip_deleted_suffix(&path) {
        Some(stripped) => Some((stripped, true)),
        None => Some((path, false)),
    }
}

pub fn own_uid() -> Option<u32> {
    Some(nix::unistd::getuid().as_raw())
}

pub fn user_name(uid: u32) -> Option<String> {
    nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
        .ok()
        .flatten()
        .map(|user| user.name)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn cwd(_pid: u32) -> Option<std::path::PathBuf> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn exe_path(_pid: u32) -> Option<(std::path::PathBuf, bool)> {
    None
}

pub(crate) fn running_exe_paths() -> Option<Vec<PathBuf>> {
    #[cfg(target_os = "linux")]
    {
        Some(
            proc_pids()?
                .filter_map(|pid| exe_path(pid).map(|(path, _)| path))
                .collect(),
        )
    }
    #[cfg(target_os = "macos")]
    {
        macos::running_exe_paths()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[doc(hidden)]
pub mod testkit {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SPAWNS: AtomicU64 = AtomicU64::new(0);

    pub fn spawn_count() -> u64 {
        SPAWNS.load(Ordering::Relaxed)
    }

    pub(crate) fn count_spawn() {
        SPAWNS.fetch_add(1, Ordering::Relaxed);
        crate::lane::count_spawn();
    }
}

#[cfg(test)]
pub(crate) mod replay {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::io;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::{Command, ExitStatus};

    use super::BoundedOutput;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct CapturedSubprocess {
        pub exit_code: i32,
        pub stdout: Vec<u8>,
        pub stderr: Vec<u8>,
    }

    type SubprocessTable = BTreeMap<(String, Vec<String>), CapturedSubprocess>;
    type TimeoutMatcher = Box<dyn Fn(&str, &[String]) -> bool + Send + Sync>;

    thread_local! {
        static CAPTURE: RefCell<Option<SubprocessTable>> = const { RefCell::new(None) };
    }

    static TIMEOUT_MATCHER: std::sync::Mutex<Option<TimeoutMatcher>> = std::sync::Mutex::new(None);

    pub(crate) struct TimeoutGuard {
        previous: Option<TimeoutMatcher>,
    }

    impl Drop for TimeoutGuard {
        fn drop(&mut self) {
            *TIMEOUT_MATCHER
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = self.previous.take();
        }
    }

    pub(crate) fn timeout_matching(
        matcher: impl Fn(&str, &[String]) -> bool + Send + Sync + 'static,
    ) -> TimeoutGuard {
        let previous = TIMEOUT_MATCHER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(Box::new(matcher));
        TimeoutGuard { previous }
    }

    fn command_key(command: &Command) -> (String, Vec<String>) {
        let raw_program = command.get_program();
        let program = Path::new(raw_program)
            .file_name()
            .unwrap_or(raw_program)
            .to_string_lossy()
            .into_owned();
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        (program, args)
    }

    pub(super) fn try_timeout(command: &Command) -> Option<BoundedOutput> {
        let (program, args) = command_key(command);
        let matched = TIMEOUT_MATCHER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|matcher| matcher(&program, &args));
        matched.then(|| BoundedOutput {
            status: ExitStatus::from_raw(9),
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdin: None,
            timed_out: true,
            stdout_over_limit: false,
        })
    }

    pub(crate) struct ReplaySubprocessGuard {
        previous: Option<SubprocessTable>,
    }

    impl Drop for ReplaySubprocessGuard {
        fn drop(&mut self) {
            CAPTURE.with(|cell| {
                *cell.borrow_mut() = self.previous.take();
            });
        }
    }

    pub(crate) fn is_active() -> bool {
        CAPTURE.with(|cell| cell.borrow().is_some())
    }

    pub(crate) fn enter(responses: SubprocessTable) -> ReplaySubprocessGuard {
        let previous = CAPTURE.with(|cell| cell.borrow_mut().replace(responses));
        ReplaySubprocessGuard { previous }
    }

    pub(crate) fn try_capture(command: &Command) -> Option<io::Result<BoundedOutput>> {
        CAPTURE.with(|cell| {
            let borrow = cell.borrow();
            let table = borrow.as_ref()?;
            let key = command_key(command);
            Some(match table.get(&key) {
                Some(captured) => Ok(BoundedOutput {
                    status: ExitStatus::from_raw((captured.exit_code & 0xff) << 8),
                    stdout: captured.stdout.clone(),
                    stderr: captured.stderr.clone(),
                    stdin: None,
                    timed_out: false,
                    stdout_over_limit: false,
                }),
                None => Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "replay subprocess not captured: {} {}",
                        key.0,
                        key.1.join(" ")
                    ),
                )),
            })
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StatMetrics {
    pub(crate) state: char,
    pub(crate) num_threads: u32,
    pub(crate) cpu_ticks: u64,
    pub(crate) child_cpu_ticks: u64,
    pub(crate) rss_kb: u64,
    pub(crate) start_ticks: u64,
}

#[cfg(target_os = "linux")]
pub(crate) fn stat_metrics(pid: u32) -> Option<StatMetrics> {
    memo::text(Some(pid), "stat", |stat| {
        parse_stat_metrics(stat, page_size_kb())
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn stat_metrics(_pid: u32) -> Option<StatMetrics> {
    None
}

pub(crate) fn input_tty(provider_pid: u32) -> Option<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let tty = input_tty_path(provider_pid)?;
        let flags = nix::fcntl::OFlag::O_NOCTTY
            | nix::fcntl::OFlag::O_NONBLOCK
            | nix::fcntl::OFlag::O_CLOEXEC;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits())
            .open(tty)
            .ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = provider_pid;
        None
    }
}

pub(crate) fn input_tty_path(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        memo::text(Some(pid), "stat", parse_input_tty_path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "linux")]
fn parse_input_tty_path(stat: &str) -> Option<PathBuf> {
    let tty: i32 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(4)?
        .parse()
        .ok()?;
    let device = u64::from(tty.cast_unsigned());
    let major = nix::sys::stat::major(device);
    let minor = nix::sys::stat::minor(device);
    let pts_start = u64::from(UNIX98_PTS_MAJOR_START);
    let pts_end = u64::from(UNIX98_PTS_MAJOR_END);
    (pts_start..=pts_end)
        .contains(&major)
        .then(|| PathBuf::from(format!("/dev/pts/{}", (major - pts_start) * 256 + minor)))
}

#[cfg(target_os = "linux")]
fn parse_stat_metrics(stat: &str, page_kb: u64) -> Option<StatMetrics> {
    let tail = stat.rsplit_once(')')?.1;
    let mut fields = tail.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let utime: u64 = fields.nth(10)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let cutime: u64 = fields.next()?.parse().ok()?;
    let cstime: u64 = fields.next()?.parse().ok()?;
    let num_threads = fields.nth(2)?.parse().ok()?;
    let start_ticks: u64 = fields.nth(1)?.parse().ok()?;
    let rss_pages: u64 = fields.nth(1)?.parse().ok()?;
    Some(StatMetrics {
        state,
        num_threads,
        cpu_ticks: utime.saturating_add(stime),
        child_cpu_ticks: cutime.saturating_add(cstime),
        rss_kb: rss_pages.saturating_mul(page_kb),
        start_ticks,
    })
}

#[cfg(target_os = "linux")]
fn stat_metrics_liveness(
    metrics: StatMetrics,
    expected_start: Option<&str>,
    current_ns: Option<&str>,
) -> ProcessLiveness {
    if matches!(metrics.state, 'Z' | 'X') {
        return ProcessLiveness::Dead;
    }
    let live = expected_start.is_none_or(|expected| {
        let actual = format_start_token(metrics.start_ticks, current_ns);
        start_tokens_compatible(&actual, expected)
    });
    if live {
        ProcessLiveness::Live
    } else {
        ProcessLiveness::Dead
    }
}

#[cfg(target_os = "linux")]
const FALLBACK_PAGE_SIZE_KB: u64 = 4;

#[cfg(target_os = "linux")]
fn page_size_kb() -> u64 {
    nix::unistd::sysconf(nix::unistd::SysconfVar::PAGE_SIZE)
        .ok()
        .flatten()
        .and_then(|bytes| u64::try_from(bytes).ok())
        .map(|bytes| bytes / 1024)
        .filter(|&kb| kb > 0)
        .unwrap_or(FALLBACK_PAGE_SIZE_KB)
}

#[cfg(target_os = "linux")]
fn parse_io_bytes(io: &str) -> Option<u64> {
    let mut rchar: Option<u64> = None;
    let mut wchar: Option<u64> = None;
    for line in io.lines() {
        if let Some(rest) = line.strip_prefix("rchar:") {
            rchar = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("wchar:") {
            wchar = rest.trim().parse().ok();
        }
        if rchar.is_some() && wchar.is_some() {
            break;
        }
    }
    Some(rchar?.saturating_add(wchar?))
}

#[cfg(target_os = "linux")]
fn parse_write_bytes(io: &str) -> Option<u64> {
    io.lines()
        .find_map(|line| line.strip_prefix("wchar:"))?
        .trim()
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn parse_starttime_ticks(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn parse_btime(stat: &str) -> Option<i64> {
    stat.lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
pub fn children(pid: u32) -> Vec<u32> {
    memo::children(pid, || read_children(pid))
}

#[cfg(target_os = "linux")]
fn read_children(pid: u32) -> Vec<u32> {
    if stat_metrics(pid).is_some_and(|stat| stat.num_threads == 1) {
        #[cfg(any(test, feature = "testkit"))]
        count(Counter::ProcChildren);
        return std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
            .map(|raw| parse_children(&raw))
            .unwrap_or_default();
    }
    #[cfg(any(test, feature = "testkit"))]
    count(Counter::ProcTaskDir);
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };

    let mut children = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        #[cfg(any(test, feature = "testkit"))]
        count(Counter::ProcChildren);
        if let Ok(raw) = std::fs::read_to_string(entry.path().join("children")) {
            children.extend(parse_children(&raw));
        }
    }
    children
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn children(_pid: u32) -> Vec<u32> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn parse_children(raw: &str) -> Vec<u32> {
    raw.split_whitespace()
        .filter_map(|pid| pid.parse().ok())
        .collect()
}

#[cfg(target_os = "linux")]
pub(crate) fn io_bytes(pid: u32) -> Option<u64> {
    memo::text(Some(pid), "io", parse_io_bytes)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn io_bytes(_pid: u32) -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
pub fn write_bytes(pid: u32) -> Option<u64> {
    memo::text(Some(pid), "io", parse_write_bytes)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn write_bytes(_pid: u32) -> Option<u64> {
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeTotals {
    pub cpu_ticks: u64,
    pub rss_kb: u64,
    pub io_bytes: Option<u64>,
    pub process_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessSnapshot {
    pub(crate) pid: u32,
    pub(crate) command: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessSubtreeSample {
    pub(crate) cpu_ticks: u64,
    pub(crate) live_count: u32,
    pub(crate) all_stopped: bool,
    pub(crate) deepest: Option<ProcessSnapshot>,
}

pub(crate) fn sample_subtrees(
    root_pids: &[u32],
) -> Option<std::collections::BTreeMap<u32, ProcessSubtreeSample>> {
    #[cfg(target_os = "linux")]
    {
        if root_pids.is_empty() {
            return Some(std::collections::BTreeMap::new());
        }
        Some(with_read_memo(|| {
            let mut results = std::collections::BTreeMap::new();
            for &root_pid in root_pids {
                if let Some(sample) =
                    sample_subtree_with(root_pid, &stat_metrics, &children, &|pid| {
                        cmdline(pid)
                            .filter(|cmd| !cmd.is_empty())
                            .or_else(|| comm(pid))
                    })
                {
                    results.insert(root_pid, sample);
                }
            }
            results
        }))
    }
    #[cfg(target_os = "macos")]
    {
        macos::sample_subtrees(root_pids)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = root_pids;
        None
    }
}

#[cfg(any(test, target_os = "linux", target_os = "macos"))]
fn sample_subtree_with(
    root_pid: u32,
    stat: &dyn Fn(u32) -> Option<StatMetrics>,
    children: &dyn Fn(u32) -> Vec<u32>,
    command: &dyn Fn(u32) -> Option<String>,
) -> Option<ProcessSubtreeSample> {
    let root_stat = stat(root_pid)?;
    let mut queue = std::collections::VecDeque::from([(root_pid, 0u32)]);
    let mut seen = std::collections::BTreeSet::from([root_pid]);
    let mut cpu_ticks = root_stat.child_cpu_ticks;
    let mut live_count = 0u32;
    let mut all_stopped = true;
    let mut deepest: Option<(u32, u64, u32)> = None;
    while let Some((pid, depth)) = queue.pop_front() {
        for child in children(pid) {
            if seen.insert(child) {
                queue.push_back((child, depth.saturating_add(1)));
            }
        }
        if depth == 0 {
            continue;
        }
        let Some(metrics) = stat(pid) else {
            continue;
        };
        cpu_ticks = cpu_ticks
            .saturating_add(metrics.cpu_ticks)
            .saturating_add(metrics.child_cpu_ticks);
        if matches!(metrics.state, 'Z' | 'X') {
            continue;
        }
        live_count = live_count.saturating_add(1);
        all_stopped &= matches!(metrics.state, 'T' | 't');
        let candidate = (depth, metrics.start_ticks, pid);
        if deepest.is_none_or(|best| candidate > best) {
            deepest = Some(candidate);
        }
    }
    let deepest = deepest.map(|(_, _, pid)| ProcessSnapshot {
        pid,
        command: command(pid).unwrap_or_else(|| pid.to_string()),
    });
    Some(ProcessSubtreeSample {
        cpu_ticks,
        live_count,
        all_stopped: live_count > 0 && all_stopped,
        deepest,
    })
}

pub fn tree_totals(root_pid: u32) -> Option<TreeTotals> {
    tree_totals_with(root_pid, &stat_metrics, &children, &io_bytes)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeMemory {
    pub(crate) peak_rss_kb: u64,
    pub(crate) swap_kb: u64,
}

#[cfg(target_os = "linux")]
fn parse_tree_memory(status: &str) -> Option<TreeMemory> {
    let field = |name| {
        status.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key == name)
                .then_some(value.trim())?
                .strip_suffix(" kB")?
                .parse()
                .ok()
        })
    };
    Some(TreeMemory {
        peak_rss_kb: field("VmHWM")?,
        swap_kb: field("VmSwap").unwrap_or(0),
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn tree_memory_kb(root_pid: u32) -> Option<TreeMemory> {
    tree_memory_kb_with(
        root_pid,
        &|pid| {
            #[cfg(any(test, feature = "testkit"))]
            count(Counter::ProcStatus);
            parse_tree_memory(&std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
        },
        &children,
    )
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn tree_memory_kb(_root_pid: u32) -> Option<TreeMemory> {
    None
}

#[cfg(target_os = "linux")]
fn tree_memory_kb_with(
    root_pid: u32,
    memory: &dyn Fn(u32) -> Option<TreeMemory>,
    children: &dyn Fn(u32) -> Vec<u32>,
) -> Option<TreeMemory> {
    let mut stack = vec![root_pid];
    let mut seen = std::collections::BTreeSet::new();
    let mut total = TreeMemory::default();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        stack.extend(children(pid));
        match memory(pid) {
            Some(memory) => {
                total.peak_rss_kb = total.peak_rss_kb.saturating_add(memory.peak_rss_kb);
                total.swap_kb = total.swap_kb.saturating_add(memory.swap_kb);
            }
            None if pid == root_pid => return None,
            None => {}
        }
    }
    Some(total)
}

fn tree_totals_with(
    root_pid: u32,
    stat: &dyn Fn(u32) -> Option<StatMetrics>,
    children: &dyn Fn(u32) -> Vec<u32>,
    io: &dyn Fn(u32) -> Option<u64>,
) -> Option<TreeTotals> {
    let mut stack = vec![root_pid];
    let mut seen = std::collections::BTreeSet::new();
    let mut totals = TreeTotals {
        cpu_ticks: 0,
        rss_kb: 0,
        io_bytes: Some(0),
        process_count: 0,
    };
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        let children = children(pid);
        stack.extend(children);
        let metrics = match stat(pid) {
            Some(metrics) => metrics,
            None if pid == root_pid => return None,
            None => continue,
        };
        totals.cpu_ticks = totals
            .cpu_ticks
            .saturating_add(metrics.cpu_ticks)
            .saturating_add(metrics.child_cpu_ticks);
        totals.rss_kb = totals.rss_kb.saturating_add(metrics.rss_kb);
        totals.process_count = totals.process_count.saturating_add(1);
        totals.io_bytes = match (totals.io_bytes, io(pid)) {
            (Some(total), Some(bytes)) => Some(total.saturating_add(bytes)),
            _ => None,
        };
    }
    Some(totals)
}

#[cfg(not(target_os = "macos"))]
const FALLBACK_USER_HZ: u64 = 100;

#[cfg(target_os = "linux")]
pub fn clk_tck() -> u64 {
    nix::unistd::sysconf(nix::unistd::SysconfVar::CLK_TCK)
        .ok()
        .flatten()
        .and_then(|ticks| u64::try_from(ticks).ok())
        .filter(|&ticks| ticks > 0)
        .unwrap_or(FALLBACK_USER_HZ)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn clk_tck() -> u64 {
    FALLBACK_USER_HZ
}

#[cfg(test)]
mod tests;
