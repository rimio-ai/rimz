use std::collections::HashSet;
use std::ffi::OsString;
use std::time::{Duration, Instant};

use crate::mux::{ClientFocusOptions, MuxBackend, MuxErr, Result as MuxResult};
use crate::proc::{self, ProcInfo, REMOTE_LINEAGE_ENV};

const REAP_TIMEOUT: Duration = Duration::from_secs(2);
const TERM_GRACE: Duration = Duration::from_millis(500);
const PROCESS_POLL_STEP: Duration = Duration::from_millis(50);
const CLIENT_POLL_STEP: Duration = Duration::from_millis(100);
const CLIENT_QUERY_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReapOutcome {
    pub killed_pids: Vec<u32>,
    pub pre_clients: Option<usize>,
    pub post_clients: Option<usize>,
    pub settled: bool,
    pub timed_out: bool,
    pub errors: Vec<String>,
}

pub fn reap_lineage_clients(
    engine: &dyn MuxBackend,
    session_name: &str,
    lineage: &str,
) -> MuxResult<ReapOutcome> {
    let started = Instant::now();
    let deadline = started + REAP_TIMEOUT;
    let processes = proc::list_processes();
    let own_pid = std::process::id();
    let protected = crate::mux::recovery::protected_pids(&processes, own_pid);
    let own_uid = proc::own_uid();
    let victims = select_lineage_clients(
        &processes,
        MatchContext {
            own_uid,
            protected: &protected,
            session_name,
            lineage,
        },
        proc::comm,
        proc::argv,
        proc::env_var,
    );

    if victims.is_empty() {
        return Ok(ReapOutcome {
            settled: true,
            ..ReapOutcome::default()
        });
    }

    let mut ops = ReapOps {
        start_token: &mut proc::process_start_token,
        pid_matches: &mut |pid| pid_matches(pid, session_name, lineage),
        send_signal: &mut send_signal,
        is_alive: &mut same_process_is_alive,
        query_client_count: &mut |limit| query_client_count(engine, session_name, limit),
    };
    reap_victims_with(
        victims,
        deadline,
        ReapTiming {
            term_grace: TERM_GRACE,
            process_poll_step: PROCESS_POLL_STEP,
            client_poll_step: CLIENT_POLL_STEP,
        },
        &mut ops,
    )
}

struct ReapTiming {
    term_grace: Duration,
    process_poll_step: Duration,
    client_poll_step: Duration,
}

struct ReapOps<'a> {
    start_token: &'a mut dyn FnMut(u32) -> Option<String>,
    pid_matches: &'a mut dyn FnMut(u32) -> bool,
    send_signal: &'a mut dyn FnMut(u32, ReapSignal) -> Result<(), String>,
    is_alive: &'a mut dyn FnMut(u32, &str) -> bool,
    query_client_count: &'a mut dyn FnMut(Instant) -> MuxResult<usize>,
}

fn reap_victims_with(
    victims: Vec<u32>,
    deadline: Instant,
    timing: ReapTiming,
    ops: &mut ReapOps<'_>,
) -> MuxResult<ReapOutcome> {
    let mut outcome = ReapOutcome::default();
    let pre_clients = query_client_count_until_with(
        deadline,
        timing.client_poll_step,
        &mut *ops.query_client_count,
    )?;
    outcome.pre_clients = Some(pre_clients);

    let mut signaled = Vec::new();
    for pid in victims {
        let Some(start_token) = (ops.start_token)(pid) else {
            outcome
                .errors
                .push(format!("pid {pid} vanished before it could be identified"));
            continue;
        };
        if !(ops.pid_matches)(pid) {
            outcome
                .errors
                .push(format!("pid {pid} changed before SIGTERM"));
            continue;
        }
        match (ops.send_signal)(pid, ReapSignal::Term) {
            Ok(()) => {
                outcome.killed_pids.push(pid);
                signaled.push((pid, start_token));
            }
            Err(err) => outcome
                .errors
                .push(format!("sending SIGTERM to pid {pid}: {err}")),
        }
    }

    let grace_deadline = (Instant::now() + timing.term_grace).min(deadline);
    while Instant::now() < grace_deadline
        && signaled
            .iter()
            .any(|(pid, token)| (ops.is_alive)(*pid, token))
    {
        std::thread::sleep(
            timing
                .process_poll_step
                .min(grace_deadline.saturating_duration_since(Instant::now())),
        );
    }
    for (pid, token) in &signaled {
        if (ops.is_alive)(*pid, token)
            && let Err(err) = (ops.send_signal)(*pid, ReapSignal::Kill)
        {
            outcome
                .errors
                .push(format!("sending SIGKILL to pid {pid}: {err}"));
        }
    }

    let target = pre_clients.saturating_sub(signaled.len());
    let mut last_poll_error = None;
    while Instant::now() < deadline {
        match (ops.query_client_count)(deadline) {
            Ok(count) => {
                outcome.post_clients = Some(count);
                if count <= target {
                    outcome.settled = true;
                    return Ok(outcome);
                }
            }
            Err(err) => last_poll_error = Some(err),
        }
        let now = Instant::now();
        if now < deadline {
            std::thread::sleep(timing.client_poll_step.min(deadline - now));
        }
    }
    if let Some(err) = last_poll_error {
        outcome
            .errors
            .push(format!("polling the post-reap client count: {err}"));
    }
    outcome.timed_out = true;
    Ok(outcome)
}

fn query_client_count(
    engine: &dyn MuxBackend,
    session_name: &str,
    deadline: Instant,
) -> MuxResult<usize> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(MuxErr::Timeout {
            program: engine.name().to_string(),
            args: format!("--session {session_name} action list-clients"),
            timeout: REAP_TIMEOUT,
        });
    }
    engine
        .client_view(ClientFocusOptions {
            session_name: Some(session_name.to_owned()),
            command_timeout: Some(CLIENT_QUERY_TIMEOUT.min(remaining)),
        })
        .map(|view| view.presence.human_clients)
}

fn query_client_count_until_with(
    deadline: Instant,
    poll_step: Duration,
    mut query: impl FnMut(Instant) -> MuxResult<usize>,
) -> MuxResult<usize> {
    loop {
        match query(deadline) {
            Ok(count) => return Ok(count),
            Err(err) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(err);
                }
                std::thread::sleep(poll_step.min(deadline - now));
            }
        }
    }
}

struct MatchContext<'a> {
    own_uid: Option<u32>,
    protected: &'a HashSet<u32>,
    session_name: &'a str,
    lineage: &'a str,
}

fn select_lineage_clients<C, A, E>(
    processes: &[ProcInfo],
    context: MatchContext<'_>,
    mut comm_lookup: C,
    mut argv_lookup: A,
    mut env_lookup: E,
) -> Vec<u32>
where
    C: FnMut(u32) -> Option<String>,
    A: FnMut(u32) -> Option<Vec<OsString>>,
    E: FnMut(u32, &str) -> Option<String>,
{
    let mut victims = processes
        .iter()
        .filter(|process| context.own_uid.is_none_or(|uid| process.real_uid == uid))
        .filter(|process| !context.protected.contains(&process.pid))
        .filter(|process| process.cmdline.contains("zellij"))
        .filter(|process| comm_lookup(process.pid).as_deref() == Some("zellij"))
        .filter(|process| {
            argv_lookup(process.pid)
                .as_deref()
                .is_some_and(|argv| attach_argv_matches(argv, context.session_name))
        })
        .filter(|process| {
            env_lookup(process.pid, REMOTE_LINEAGE_ENV).as_deref() == Some(context.lineage)
        })
        .map(|process| process.pid)
        .collect::<Vec<_>>();
    victims.sort_unstable();
    victims
}

fn attach_argv_matches(argv: &[OsString], session_name: &str) -> bool {
    argv.get(1).and_then(|arg| arg.to_str()) == Some("attach")
        && argv.get(2).and_then(|arg| arg.to_str()) == Some(session_name)
        && argv.get(3).and_then(|arg| arg.to_str()) == Some("options")
}

fn pid_matches(pid: u32, session_name: &str, lineage: &str) -> bool {
    proc::comm(pid).as_deref() == Some("zellij")
        && proc::argv(pid)
            .as_deref()
            .is_some_and(|argv| attach_argv_matches(argv, session_name))
        && proc::env_var(pid, REMOTE_LINEAGE_ENV).as_deref() == Some(lineage)
}

fn same_process_is_alive(pid: u32, start_token: &str) -> bool {
    proc::process_liveness(pid, Some(start_token)) == proc::ProcessLiveness::Live
}

#[derive(Clone, Copy)]
enum ReapSignal {
    Term,
    Kill,
}

#[cfg(unix)]
fn send_signal(pid: u32, signal: ReapSignal) -> Result<(), String> {
    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let signal = match signal {
        ReapSignal::Term => Signal::SIGTERM,
        ReapSignal::Kill => Signal::SIGKILL,
    };
    match kill(Pid::from_raw(pid as i32), signal) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(not(unix))]
fn send_signal(_pid: u32, _signal: ReapSignal) -> Result<(), String> {
    Err("process signals are unavailable on this platform".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, ppid: u32, uid: u32, cmdline: &str) -> ProcInfo {
        ProcInfo {
            pid,
            ppid,
            real_uid: uid,
            cmdline: cmdline.to_owned(),
        }
    }

    fn zellij_argv(session: &str) -> Vec<OsString> {
        ["/usr/bin/zellij", "attach", session, "options"]
            .into_iter()
            .map(OsString::from)
            .collect()
    }

    #[test]
    fn matcher_selects_only_same_lineage_clients_outside_own_ancestry() {
        let processes = vec![
            process(1, 0, 1000, "zellij attach room options"),
            process(10, 1, 1000, "zellij attach room options"),
            process(20, 10, 1000, "zellij attach room options"),
            process(30, 20, 1000, "rimz attach --attach room"),
            process(40, 30, 1000, "zellij attach room options"),
            process(41, 30, 1000, "zellij attach room options"),
            process(42, 30, 1000, "zellij attach other options"),
            process(43, 30, 2000, "zellij attach room options"),
        ];
        let protected = crate::mux::recovery::protected_pids(&processes, 30);
        let lineage = |pid| match pid {
            1 | 10 | 20 | 30 | 40 | 42 | 43 => Some("same".to_owned()),
            41 => Some("other".to_owned()),
            _ => None,
        };
        let argv = |pid| match pid {
            42 => Some(zellij_argv("other")),
            _ => Some(zellij_argv("room")),
        };

        assert_eq!(
            select_lineage_clients(
                &processes,
                MatchContext {
                    own_uid: Some(1000),
                    protected: &protected,
                    session_name: "room",
                    lineage: "same",
                },
                |_| Some("zellij".to_owned()),
                argv,
                |pid, _| lineage(pid),
            ),
            vec![40]
        );
    }

    #[test]
    fn matcher_requires_the_rimz_attach_argv_shape() {
        for (args, expected) in [
            (&["zellij", "attach", "room", "options"][..], true),
            (
                &[
                    "zellij",
                    "attach",
                    "room",
                    "options",
                    "--default-mode",
                    "locked",
                ][..],
                true,
            ),
            (&["zellij", "attach", "room"][..], false),
            (
                &["zellij", "attach", "room", "--default-mode", "locked"][..],
                false,
            ),
            (&["zellij", "attach", "other", "options"][..], false),
            (
                &["zellij", "attach", "--create", "room", "options"][..],
                false,
            ),
            (
                &["zellij", "--session", "room", "action", "list-clients"][..],
                false,
            ),
            (&[][..], false),
        ] {
            let argv = args.iter().map(OsString::from).collect::<Vec<_>>();
            assert_eq!(attach_argv_matches(&argv, "room"), expected, "{args:?}");
        }
    }

    #[test]
    fn initial_client_count_retries_transient_mux_errors() {
        let mut attempts = 0;
        let count = query_client_count_until_with(
            Instant::now() + Duration::from_secs(1),
            Duration::ZERO,
            |_| {
                attempts += 1;
                if attempts < 3 {
                    Err(super::super::output_error("transient list-clients failure"))
                } else {
                    Ok(1)
                }
            },
        )
        .expect("client count after transient failures");

        assert_eq!(count, 1);
        assert_eq!(attempts, 3);
    }

    #[test]
    fn reap_victims_counts_only_signaled_victims_in_client_drop_target() {
        let timing = || ReapTiming {
            term_grace: Duration::from_millis(10),
            process_poll_step: Duration::from_millis(5),
            client_poll_step: Duration::from_millis(5),
        };

        let mut skipped_queries = 0;
        let mut skipped_ops = ReapOps {
            start_token: &mut |pid| match pid {
                101 => None,
                _ => Some(format!("tok-{pid}")),
            },
            pid_matches: &mut |pid| pid != 102,
            send_signal: &mut |_, _| Ok(()),
            is_alive: &mut |_, _| false,
            query_client_count: &mut |_| {
                skipped_queries += 1;
                Ok(if skipped_queries == 1 { 2 } else { 1 })
            },
        };
        let skipped = reap_victims_with(
            vec![101, 102, 103],
            Instant::now() + Duration::from_millis(60),
            timing(),
            &mut skipped_ops,
        )
        .expect("reap with skipped victims");

        let mut err_ops = ReapOps {
            start_token: &mut |pid| Some(format!("tok-{pid}")),
            pid_matches: &mut |_| true,
            send_signal: &mut |_, _| Err("EPERM".to_owned()),
            is_alive: &mut |_, _| true,
            query_client_count: &mut |_| Ok(1),
        };
        let term_failed = reap_victims_with(
            vec![201],
            Instant::now() + Duration::from_millis(60),
            timing(),
            &mut err_ops,
        )
        .expect("reap with SIGTERM failure");

        assert_eq!(
            (
                skipped.settled,
                skipped.timed_out,
                skipped.killed_pids.clone(),
                skipped.pre_clients,
                skipped.post_clients,
                skipped.errors.len(),
                term_failed.settled,
                term_failed.timed_out,
                term_failed.killed_pids.clone(),
                term_failed.pre_clients,
                term_failed.post_clients,
                term_failed.errors.clone(),
            ),
            (
                true,
                false,
                vec![103],
                Some(2),
                Some(1),
                2,
                true,
                false,
                Vec::new(),
                Some(1),
                Some(1),
                vec!["sending SIGTERM to pid 201: EPERM".to_owned()],
            ),
            "skipped={skipped:?} term_failed={term_failed:?}"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn same_process_is_alive_treats_zombie_as_dead() {
        struct ReapGuard(std::process::Child);
        impl Drop for ReapGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let mut child = ReapGuard(
            crate::child_process::command("sleep")
                .arg("30")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn sleep child"),
        );
        let pid = child.0.id();
        let start_token = proc::process_start_token(pid).expect("live child start token");
        assert!(same_process_is_alive(pid, &start_token));

        child.0.kill().expect("kill child without reaping");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut became_zombie = false;
        while Instant::now() < deadline {
            if matches!(proc::stat_metrics(pid), Some(metrics) if metrics.state == 'Z') {
                became_zombie = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            became_zombie,
            "killed unwaited child {pid} never reached state Z"
        );
        assert!(
            !same_process_is_alive(pid, &start_token),
            "zombie process {pid} must not read as alive"
        );
    }
}
