//! Pane-local process probes layered on the minimal process reader.

use std::path::{Path, PathBuf};

use crate::ids::AgentKind;
use crate::pane::ElevatedAgent;
use crate::proc::StdioTerminal;
use crate::proc::command::basename;

/// Maximum process-tree depth walked below a pane root when looking for an
/// elevated or pane-hosted agent. `sudo su` + login shell + node launcher +
/// agent is shallow; this cap keeps a pathological pane from turning a sidebar
/// tick into an unbounded tree walk.
const PANE_AGENT_DESCENT_DEPTH: usize = 8;

/// A live in-pane agent CLI found below a pane root for a requested kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InPaneAgentProcess {
    pub pid: u32,
    pub started_at: jiff::Timestamp,
    pub cwd: Option<PathBuf>,
}

/// A live known agent CLI proven along a pane root's single-child process chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedAgentProcess {
    pub kind: AgentKind,
    pub pid: u32,
    pub started_at: jiff::Timestamp,
    pub cwd: Option<PathBuf>,
}

/// Whether a mux foreground command is an elevation entrypoint. The producer
/// uses this as the cheap gate before walking descendants of a pane root.
pub(crate) fn command_starts_with_elevation_wrapper(command: &str) -> bool {
    command
        .split_whitespace()
        .next()
        .map(basename)
        .is_some_and(is_elevation_wrapper)
}

/// A different-real-uid agent descendant under an elevation wrapper in this
/// pane, if one is visible through the process backend. The marker is display-only; callers
/// must keep the pane's original command unchanged so the sidebar never binds a
/// foreign-user agent as a local store session.
pub(crate) fn elevated_in_pane_agent(pane_pid: u32) -> Option<ElevatedAgent> {
    elevated_in_pane_agent_with(
        pane_pid,
        crate::proc::own_uid()?,
        &|pid| crate::proc::children(pid),
        &|pid| crate::proc::cmdline(pid),
        &|pid| crate::proc::comm(pid),
        &|pid| crate::proc::real_uid(pid),
    )
}

fn elevated_in_pane_agent_with(
    pane_pid: u32,
    own_uid: u32,
    children: &dyn Fn(u32) -> Vec<u32>,
    cmdline: &dyn Fn(u32) -> Option<String>,
    comm: &dyn Fn(u32) -> Option<String>,
    real_uid: &dyn Fn(u32) -> Option<u32>,
) -> Option<ElevatedAgent> {
    let mut stack = vec![(pane_pid, 0, false)];
    let mut seen = std::collections::HashSet::new();
    while let Some((pid, depth, wrapper_seen)) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        let command = cmdline(pid).unwrap_or_default();
        let comm = comm(pid);
        let wrapper_seen = wrapper_seen || command_starts_with_elevation_wrapper(&command);
        if wrapper_seen
            && let Some(kind) =
                crate::agents::registry::command_agent_kind_with_comm(&command, comm.as_deref())
            && let Some(uid) = real_uid(pid)
            && uid != own_uid
        {
            return Some(ElevatedAgent {
                kind: AgentKind::new_unchecked(kind),
                uid,
            });
        }
        if depth >= PANE_AGENT_DESCENT_DEPTH {
            continue;
        }
        for child in children(pid) {
            stack.push((child, depth + 1, wrapper_seen));
        }
    }
    None
}

fn is_elevation_wrapper(program: &str) -> bool {
    matches!(program, "sudo" | "su" | "doas")
}

/// Start times for in-pane agent CLI processes whose process cwd equals
/// `pane_cwd`. Callers that know other panes' exact starts subtract those before
/// deciding whether one unaccounted process remains.
pub(crate) fn in_pane_agent_starts(kind: &str, pane_cwd: &str) -> Vec<jiff::Timestamp> {
    in_pane_agent_starts_with(
        kind,
        pane_cwd,
        &crate::proc::list_processes,
        &crate::proc::cwd,
        &crate::proc::process_start,
        &crate::proc::stdio_terminal,
    )
}

#[cfg(test)]
pub(crate) fn in_pane_agent_starts_with_stdio(
    kind: &str,
    pane_cwd: &str,
    list_processes: &dyn Fn() -> Vec<crate::proc::ProcInfo>,
    cwd: &dyn Fn(u32) -> Option<PathBuf>,
    process_start: &dyn Fn(u32) -> Option<jiff::Timestamp>,
    stdio_is_terminal: &dyn Fn(u32) -> Option<bool>,
) -> Vec<jiff::Timestamp> {
    in_pane_agent_starts_with(kind, pane_cwd, list_processes, cwd, process_start, &|pid| {
        match stdio_is_terminal(pid) {
            Some(true) => StdioTerminal::Terminal,
            Some(false) => StdioTerminal::NotTerminal,
            None => StdioTerminal::Unreadable,
        }
    })
}

fn in_pane_agent_starts_with(
    kind: &str,
    pane_cwd: &str,
    list_processes: &dyn Fn() -> Vec<crate::proc::ProcInfo>,
    cwd: &dyn Fn(u32) -> Option<PathBuf>,
    process_start: &dyn Fn(u32) -> Option<jiff::Timestamp>,
    stdio: &dyn Fn(u32) -> StdioTerminal,
) -> Vec<jiff::Timestamp> {
    if !in_pane_agent_probe_supported(kind) {
        return Vec::new();
    }
    let pane_cwd = Path::new(pane_cwd);
    let mut starts = list_processes()
        .into_iter()
        .filter(|process| in_pane_agent_cmdline_matches(kind, &process.cmdline))
        .filter(|process| cwd(process.pid).as_deref() == Some(pane_cwd))
        .filter(|process| stdio(process.pid) != StdioTerminal::NotTerminal)
        .filter_map(|process| process_start(process.pid))
        .collect::<Vec<_>>();
    starts.sort();
    starts.dedup();
    starts
}

/// Start time of the in-pane agent CLI behind a pane's bound root process —
/// the per-pane exact signal the frame stamp prefers over the cwd scan above.
/// The root is the CLI itself when its cmdline reads as the agent TUI (a pane
/// running it directly); shell-hosted and wrapper-hosted CLIs are accepted only
/// along a single-child chain from the pane root. The cmdline check is
/// load-bearing twice over: a shell outlives the agents it hosts, so stamping
/// its older start would re-admit the very sessions `pane_start_allows_bind`
/// refuses, and a re-run CLI is a fresh child pid even when the hosting shell
/// survives, so re-tenancy stays visible. `None` for an unknown kind, a branchy
/// process tree, or when no descendant reads as the CLI, so the caller falls
/// back rather than guesses.
pub(crate) fn in_pane_agent_start_for_root(kind: &str, root_pid: u32) -> Option<jiff::Timestamp> {
    in_pane_agent_process_for_root(kind, root_pid).map(|process| process.started_at)
}

/// The requested in-pane agent CLI process backing a live pane, including its cwd
/// when readable. RimZ walks only a single-child chain from the pane root:
/// direct agent launches, shell-hosted agents, and wrapper-spawned subshells
/// such as `chezmoi cd -> zsh -> codex` are unambiguous, while a branching
/// process tree abstains. A CLI proven not driven from the terminal (see
/// `StdioTerminal`) is an ordinary process here, as in
/// [`hosted_agent_process_for_root`].
pub fn in_pane_agent_process_for_root(kind: &str, root_pid: u32) -> Option<InPaneAgentProcess> {
    in_pane_agent_process_for_root_with(
        kind,
        root_pid,
        &crate::proc::cmdline,
        &crate::proc::children,
        &crate::proc::process_start,
        &crate::proc::cwd,
        &crate::proc::stdio_terminal,
    )
}

/// The outermost known agent CLI hosted below a pane root. RimZ classifies the
/// full command line at each node on one single-child walk, passes over a CLI
/// proven not driven from the terminal (see `StdioTerminal`), and abstains when
/// the tree cannot prove one unambiguous live CLI.
pub fn hosted_agent_process_for_root(root_pid: u32) -> Option<HostedAgentProcess> {
    hosted_agent_process_for_root_with(
        root_pid,
        &crate::proc::cmdline,
        &crate::proc::children,
        &crate::proc::process_start,
        &crate::proc::cwd,
        &crate::proc::stdio_terminal,
    )
}

/// Whether an agent of the requested kind is authoritatively absent below a pane root.
/// This is stricter than [`in_pane_agent_process_for_root`]: unreadable or
/// empty cmdlines, branching trees, and depth exhaustion are indeterminate, so they
/// return `false` and keep callers on their transient-miss path. A matching CLI
/// proven not driven from the terminal (see `StdioTerminal`) is no match, so both
/// walks agree on it.
pub(crate) fn hosted_agent_absent_under_root(kind: &str, root_pid: u32) -> bool {
    hosted_agent_absent_under_root_with(
        kind,
        root_pid,
        &crate::proc::cmdline,
        &crate::proc::children,
        &crate::proc::stdio_terminal,
    )
}

fn in_pane_agent_process_for_root_with(
    kind: &str,
    root_pid: u32,
    cmdline: &dyn Fn(u32) -> Option<String>,
    children: &dyn Fn(u32) -> Vec<u32>,
    process_start: &dyn Fn(u32) -> Option<jiff::Timestamp>,
    cwd: &dyn Fn(u32) -> Option<PathBuf>,
    stdio: &dyn Fn(u32) -> StdioTerminal,
) -> Option<InPaneAgentProcess> {
    if !in_pane_agent_probe_supported(kind) {
        return None;
    }
    pane_agent_process_for_root_with(
        root_pid,
        &|cmdline| {
            in_pane_agent_cmdline_matches(kind, cmdline)
                .then(|| AgentKind::new_unchecked(kind.to_owned()))
        },
        cmdline,
        children,
        process_start,
        cwd,
        stdio,
    )
    .map(|process| InPaneAgentProcess {
        pid: process.pid,
        started_at: process.started_at,
        cwd: process.cwd,
    })
}

fn hosted_agent_process_for_root_with(
    root_pid: u32,
    cmdline: &dyn Fn(u32) -> Option<String>,
    children: &dyn Fn(u32) -> Vec<u32>,
    process_start: &dyn Fn(u32) -> Option<jiff::Timestamp>,
    cwd: &dyn Fn(u32) -> Option<PathBuf>,
    stdio: &dyn Fn(u32) -> StdioTerminal,
) -> Option<HostedAgentProcess> {
    pane_agent_process_for_root_with(
        root_pid,
        &|cmdline| {
            crate::agents::registry::command_agent_kind(cmdline).map(AgentKind::new_unchecked)
        },
        cmdline,
        children,
        process_start,
        cwd,
        stdio,
    )
}

/// The single-child walk both hosted-agent questions share. A node counts only
/// when its command line classifies and it is not proven off the terminal (see
/// [`StdioTerminal`]): stdin not a terminal, or stdout neither a terminal nor a file.
/// A CLI another command runs with piped or null stdio, such as a version probe,
/// is an ordinary process the walk goes on past.
fn pane_agent_process_for_root_with(
    root_pid: u32,
    classify: &dyn Fn(&str) -> Option<AgentKind>,
    cmdline: &dyn Fn(u32) -> Option<String>,
    children: &dyn Fn(u32) -> Vec<u32>,
    process_start: &dyn Fn(u32) -> Option<jiff::Timestamp>,
    cwd: &dyn Fn(u32) -> Option<PathBuf>,
    stdio: &dyn Fn(u32) -> StdioTerminal,
) -> Option<HostedAgentProcess> {
    let mut pid = root_pid;
    for _ in 0..=PANE_AGENT_DESCENT_DEPTH {
        let command = proven_cmdline(cmdline, pid)?;
        if let Some(kind) = classify(&command)
            && stdio(pid) != StdioTerminal::NotTerminal
        {
            return Some(HostedAgentProcess {
                kind,
                pid,
                started_at: process_start(pid)?,
                cwd: cwd(pid),
            });
        }
        let children = children(pid);
        let [child] = children.as_slice() else {
            return None;
        };
        pid = *child;
    }
    None
}

fn hosted_agent_absent_under_root_with(
    kind: &str,
    root_pid: u32,
    cmdline: &dyn Fn(u32) -> Option<String>,
    children: &dyn Fn(u32) -> Vec<u32>,
    stdio: &dyn Fn(u32) -> StdioTerminal,
) -> bool {
    if !in_pane_agent_probe_supported(kind) {
        return false;
    }
    let mut pid = root_pid;
    for _ in 0..=PANE_AGENT_DESCENT_DEPTH {
        let Some(cmdline) = proven_cmdline(cmdline, pid) else {
            return false;
        };
        if in_pane_agent_cmdline_matches(kind, &cmdline) && stdio(pid) != StdioTerminal::NotTerminal
        {
            return false;
        }
        let children = children(pid);
        match children.as_slice() {
            [] => return true,
            [child] => pid = *child,
            _ => return false,
        }
    }
    false
}

/// A node's command line as evidence. An empty one (a process mid-execve, such
/// as the exec wrapper parking into its supervisor, or an unreaped zombie)
/// proves no more than an unreadable one, so both walks abstain on it rather
/// than descend.
fn proven_cmdline(cmdline: &dyn Fn(u32) -> Option<String>, pid: u32) -> Option<String> {
    cmdline(pid).filter(|command| !command.trim().is_empty())
}

fn in_pane_agent_cmdline_matches(kind: &str, cmdline: &str) -> bool {
    // The caller already owns provider identity from a durable session or hook.
    // Admit a colliding native basename for liveness without exposing that
    // candidate to generic pane classification.
    crate::agents::registry::command_may_be_agent_kind(cmdline, kind)
}

fn in_pane_agent_probe_supported(kind: &str) -> bool {
    crate::agents::spec_by_kind(kind).is_some()
}

#[cfg(test)]
mod tests;
