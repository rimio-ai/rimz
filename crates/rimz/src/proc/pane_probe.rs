use std::path::{Path, PathBuf};

use crate::ids::AgentKind;
use crate::pane::ElevatedAgent;
use crate::proc::StdioTerminal;
use crate::proc::command::basename;

const PANE_AGENT_DESCENT_DEPTH: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedAgentProcess {
    pub kind: AgentKind,
    pub pid: u32,
    pub started_at: jiff::Timestamp,
    pub cwd: Option<PathBuf>,
}

pub(crate) fn command_starts_with_elevation_wrapper(command: &str) -> bool {
    command
        .split_whitespace()
        .next()
        .map(basename)
        .is_some_and(is_elevation_wrapper)
}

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

pub(crate) fn in_pane_agent_start_for_root(kind: &str, root_pid: u32) -> Option<jiff::Timestamp> {
    in_pane_agent_process_for_root(kind, root_pid).map(|process| process.started_at)
}

pub(crate) fn in_pane_agent_process_for_root(
    kind: &str,
    root_pid: u32,
) -> Option<HostedAgentProcess> {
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
) -> Option<HostedAgentProcess> {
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

fn proven_cmdline(cmdline: &dyn Fn(u32) -> Option<String>, pid: u32) -> Option<String> {
    cmdline(pid).filter(|command| !command.trim().is_empty())
}

fn in_pane_agent_cmdline_matches(kind: &str, cmdline: &str) -> bool {
    crate::agents::registry::command_may_be_agent_kind(cmdline, kind)
}

fn in_pane_agent_probe_supported(kind: &str) -> bool {
    crate::agents::spec_by_kind(kind).is_some()
}

#[cfg(test)]
mod tests;
