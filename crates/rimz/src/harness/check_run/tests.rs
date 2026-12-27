use std::collections::BTreeMap;
use std::fs::File;
use std::time::{Duration, Instant};

use super::*;

#[test]
fn run_check_captures_output_status_and_timeout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let check = |cmd: &str, timeout| run_check(dir.path(), cmd, timeout).expect("check ran");

    let passed = check("printf out; printf err >&2", Duration::from_secs(1));
    assert!(passed.passed);
    assert_eq!(passed.code, Some(0));
    assert!(passed.output.contains("out"), "stdout is captured");
    assert!(passed.output.contains("err"), "stderr is captured too");

    let failed = check("printf nope; exit 1", Duration::from_secs(1));
    assert!(!failed.passed);
    assert!(!failed.timed_out);
    assert_eq!(failed.code, Some(1));
    assert!(failed.output.contains("nope"));

    let expired = check("(sleep 1; printf leaked) & wait", Duration::from_millis(50));
    assert!(!expired.passed);
    assert!(expired.timed_out);
    assert!(
        expired.output.is_empty(),
        "timed-out descendants cannot keep writing to the check pipes"
    );
    let orphan = check(
        "( (sleep 1; printf orphaned) & ); sleep 30",
        Duration::from_millis(50),
    );
    assert!(orphan.timed_out);
    assert!(
        orphan.output.is_empty(),
        "a reparented pipe holder cannot prevent timeout recording"
    );
}

#[test]
fn hosted_check_publishes_its_process_group_and_tees_both_streams() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("check.log");
    let mut published = None;
    let output = run_command(
        dir.path(),
        "printf out; printf err >&2; exit 7",
        WatchDeadline::Hosted {
            interrupted: &|| false,
            spawned: &mut |pid| {
                assert_eq!(
                    nix::unistd::getpgid(Some(Pid::from_raw(pid as i32)))?.as_raw(),
                    pid as i32
                );
                published = Some(pid);
                Ok(())
            },
        },
        CheckEcho::Tee {
            file: File::create(&path).unwrap(),
        },
        &BTreeMap::new(),
    );
    assert!(
        output.is_ok(),
        "hosted checks must run and publish their PID"
    );
    let output = output.unwrap();
    assert!(published.is_some());
    assert_eq!(output.code, Some(7));
    assert!(!output.passed);
    assert!(!output.timed_out);
    assert!(!output.interrupted);
    let log = std::fs::read_to_string(path).unwrap();
    assert!(log.contains("out") && log.contains("err"), "{log}");
}

#[test]
fn hosted_command_keeps_its_stdout_apart_and_logs_both_streams() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("command.log");
    let output = run_command(
        dir.path(),
        "printf '{\"a\":1}'; printf err >&2; printf '{\"b\":2}'",
        WatchDeadline::Hosted {
            interrupted: &|| false,
            spawned: &mut |_| Ok(()),
        },
        CheckEcho::TeeApart {
            file: File::create(&path).unwrap(),
            stdout_cap: 7,
        },
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(output.passed, "{}", output.output);
    assert_eq!(
        output.stdout(),
        Some("{\"b\":2}"),
        "the last bytes of stdout, without stderr"
    );
    let log = std::fs::read_to_string(path).unwrap();
    assert!(log.contains("err") && log.contains("{\"a\":1}"), "{log}");
    assert!(output.output.contains("err"), "the tail keeps both streams");
}

#[test]
fn hosted_check_keeps_an_exited_childs_status_when_the_interrupt_is_due() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_command(
        dir.path(),
        "exec >/dev/null 2>&1; sleep 0.1; exit 7",
        WatchDeadline::Hosted {
            interrupted: &|| true,
            spawned: &mut |pid| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while crate::proc::process_liveness(pid, None) == crate::proc::ProcessLiveness::Live
                {
                    assert!(Instant::now() < deadline, "child {pid} did not exit");
                    std::thread::sleep(CHECK_POLL_INTERVAL);
                }
                Ok(())
            },
        },
        CheckEcho::Capture,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(output.code, Some(7));
    assert!(!output.interrupted, "an exited child was not interrupted");
}

#[test]
fn hosted_check_interrupt_kills_the_group_without_a_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let polls = std::cell::Cell::new(0);
    let mut published = None;
    let output = run_command(
        dir.path(),
        "sleep 60 & echo $! > descendant.pid; wait",
        WatchDeadline::Hosted {
            interrupted: &|| {
                polls.set(polls.get() + 1);
                polls.get() >= 3
                    && std::fs::read_to_string(dir.path().join("descendant.pid"))
                        .ok()
                        .is_some_and(|pid| pid.trim().parse::<u32>().is_ok())
            },
            spawned: &mut |pid| {
                published = Some(pid);
                Ok(())
            },
        },
        CheckEcho::Capture,
        &BTreeMap::new(),
    );
    assert!(output.is_ok(), "hosted interruption must return an outcome");
    let output = output.unwrap();
    assert!(output.interrupted);
    assert!(!output.timed_out);
    assert!(!output.passed);
    assert_eq!(
        crate::proc::process_liveness(published.unwrap(), None),
        crate::proc::ProcessLiveness::Dead
    );
    let descendant = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        wait_for_process_exit(descendant, Duration::from_secs(2)),
        "descendant {descendant} outlived the group kill"
    );
}

#[test]
fn hosted_check_interrupts_pipe_holders_after_the_shell_exits() {
    let dir = tempfile::tempdir().unwrap();
    let polls = std::cell::Cell::new(0);
    let output = run_command(
        dir.path(),
        "sleep 60 & echo $! > descendant.pid",
        WatchDeadline::Hosted {
            interrupted: &|| {
                polls.set(polls.get() + 1);
                polls.get() >= 3
                    && std::fs::read_to_string(dir.path().join("descendant.pid"))
                        .ok()
                        .is_some_and(|pid| pid.trim().parse::<u32>().is_ok())
            },
            spawned: &mut |_| Ok(()),
        },
        CheckEcho::Capture,
        &BTreeMap::new(),
    );
    assert!(
        output.is_ok(),
        "hosted checks must keep polling while draining"
    );
    let output = output.unwrap();
    assert!(output.interrupted);
    assert!(!output.passed);
    let descendant = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        wait_for_process_exit(descendant, Duration::from_secs(2)),
        "descendant {descendant} outlived the group kill"
    );
}

#[test]
fn hosted_check_publication_error_kills_the_group_and_returns_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut published = None;
    let output = run_command(
        dir.path(),
        "sleep 60 & echo $! > descendant.pid; wait",
        WatchDeadline::Hosted {
            interrupted: &|| false,
            spawned: &mut |pid| {
                published = Some(pid);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !std::fs::read_to_string(dir.path().join("descendant.pid"))
                    .ok()
                    .is_some_and(|pid| pid.trim().parse::<u32>().is_ok())
                {
                    assert!(Instant::now() < deadline, "child did not start");
                    std::thread::sleep(CHECK_POLL_INTERVAL);
                }
                Err(std::io::Error::other("publication refused"))
            },
        },
        CheckEcho::Capture,
        &BTreeMap::new(),
    );
    assert!(
        published.is_some(),
        "hosted checks must call the publication hook"
    );
    assert!(output.is_err_and(|error| format!("{error:#}").contains("publication refused")));
    assert_eq!(
        crate::proc::process_liveness(published.unwrap(), None),
        crate::proc::ProcessLiveness::Dead
    );
    let descendant = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        wait_for_process_exit(descendant, Duration::from_secs(2)),
        "descendant {descendant} outlived the group kill"
    );
}

#[test]
fn polled_watch_probe_runs_to_exit() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_command(
        dir.path(),
        "printf probe; exit 3",
        WatchDeadline::Watch,
        CheckEcho::Capture,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(output.code, Some(3));
    assert_eq!(output.output, "probe");
    assert!(!output.timed_out);
}

#[test]
fn a_watch_past_its_timeout_is_killed_whole() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_command(
        dir.path(),
        "sleep 300 & printf '%s' \"$!\" > descendant.pid; wait",
        WatchDeadline::WatchKillAfter(Duration::from_millis(500)),
        CheckEcho::Capture,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(output.timed_out && !output.passed);
    let descendant = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        wait_for_process_exit(descendant, Duration::from_secs(2)),
        "descendant {descendant} outlived the timeout"
    );
}

#[test]
fn a_watch_whose_background_child_holds_its_pipe_is_killed_at_its_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let output = run_command(
        dir.path(),
        "sleep 30 & printf '%s' \"$!\" > descendant.pid",
        WatchDeadline::WatchKillAfter(Duration::from_millis(500)),
        CheckEcho::Capture,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(output.timed_out && !output.passed, "{:?}", output.code);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    let descendant = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        wait_for_process_exit(descendant, Duration::from_secs(2)),
        "descendant {descendant} outlived the timeout"
    );
}

#[test]
fn a_check_whose_background_child_holds_its_pipe_is_killed_at_its_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let output = run_check(
        dir.path(),
        "(sleep 15 & printf '%s' \"$!\" > descendant.pid); echo parent done; exit 1",
        Duration::from_millis(500),
    )
    .unwrap();
    assert!(
        output.timed_out && !output.passed,
        "outcome={output:?} elapsed={:?}",
        started.elapsed()
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "outcome={output:?} elapsed={:?}",
        started.elapsed()
    );
    let pid_text = std::fs::read_to_string(dir.path().join("descendant.pid")).unwrap();
    let descendant = pid_text
        .trim()
        .parse()
        .unwrap_or_else(|err| panic!("invalid descendant pid `{pid_text}`: {err}"));
    assert!(
        wait_for_process_exit(descendant, Duration::from_secs(2)),
        "descendant {descendant} outlived the timeout (outcome={output:?})"
    );
}

#[test]
fn watched_check_keeps_full_output_and_a_bounded_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("watch.log");
    let output = run_command(
        dir.path(),
        "seq 1 5000; printf stderr >&2",
        WatchDeadline::KillAfter(Duration::from_secs(5)),
        CheckEcho::Tee {
            file: File::create(&path).unwrap(),
        },
        &BTreeMap::new(),
    )
    .unwrap();
    let full = std::fs::read_to_string(path).unwrap();
    assert!(output.passed());
    assert!(full.contains("1\n2\n3\n"));
    assert!(full.contains("4999\n5000\n"));
    assert!(full.contains("stderr"));
    assert!(full.len() > WAIT_TAIL_CAP);
    assert!(output.output.len() <= WAIT_TAIL_CAP);
    assert!(full.ends_with(&output.output));
    assert!(output.output.contains("5000"));
}

#[test]
fn check_capture_bounds_chatty_chunks_before_decoding() {
    let mut capture = CheckCapture {
        file: None,
        tail: Vec::new(),
        cap: WAIT_TAIL_CAP,
    };
    for chunk in [
        vec![b'a'; WAIT_TAIL_CAP * 3],
        vec![b'b'; 17],
        vec![b'c'; WAIT_TAIL_CAP],
    ] {
        capture.push(&chunk).unwrap();
        assert!(capture.tail.len() <= WAIT_TAIL_CAP);
    }
    assert_eq!(capture.tail, vec![b'c'; WAIT_TAIL_CAP]);
}

fn wait_for_process_exit(pid: u32, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    while crate::proc::process_liveness(pid, None) == crate::proc::ProcessLiveness::Live {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10).min(remaining));
    }
    true
}

#[test]
#[cfg(unix)]
fn drop_room_identity_removes_every_inherited_room_and_waker_key() {
    const CHILD_ENV: &str = "RIMZ_TEST_DROP_ROOM_IDENTITY_CHILD";
    let test_name = concat!(
        "harness::check_run::tests::",
        "drop_room_identity_removes_every_inherited_room_and_waker_key"
    );
    let dirty = [
        ("RIMZ_CHANNEL", "stale-channel"),
        ("RIMZ_WORKTREE_PATH", "/foreign/checkout"),
        ("RIMZ_AGENT_ID", "stale-launch"),
        ("RIMZ_AGENT_KIND", "claude"),
        ("RIMZ_AGENT_NAME", "stale-agent"),
        ("RIMZ_AGENT_PROFILE", "stale-profile"),
        ("RIMZ_AGENT_ROLE", "stale-role"),
        ("RIMZ_AGENT_MODEL", "stale-model"),
        ("RIMZ_AGENT_EFFORT", "high"),
        ("RIMZ_AGENT_BUDGET", "99"),
        ("RIMZ_AGENT_PID", "42"),
        ("RIMZ_LOOP_TASK", "foreign-task"),
        ("RIMZ_LOOP_FIRE", "fire_0190b8172c0070008000000000000009"),
        ("RIMZ_LOOP_TRIGGER", "foreign trigger"),
        ("RIMZ_LOOP_BOOKED_BY", "[]"),
        ("RIMZ_LOOP_BOOKED_TIER", "machine"),
        ("RIMZ_LOOP_ON", "{}"),
        ("RIMZ_RUN_ID", "run_stale"),
        ("RIMZ_TEAM", "forge"),
        ("RIMZ_LAUNCH_GROUP", "group-1"),
        ("RIMZ_LAUNCH_ORDINAL", "2"),
        ("RIMZ_WORKFLOW_RUN", "wf_0190b8172c0070008000000000000009"),
        ("RIMZ_WORKFLOW_STEP", "9.1"),
        ("RIMZ_ISOLATION", "scoped"),
        ("RIMZ_SANDBOX_HOST_PATHS", "[]"),
        ("RIMZ_HOST_MNT_NS", "5:100"),
        ("RIMZ_HOST_RELAY", "/tmp/fake-relay.sock"),
        ("ZELLIJ_PANE_ID", "7"),
        ("TMUX_PANE", "%7"),
    ];
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_ENV, "1")
            .envs(dirty)
            .env("RIMZ_TEST_USER_KEEP", "kept-value")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let mut command = std::process::Command::new("sh");
    drop_room_identity(&mut command);
    let keys = dirty.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(" ");
    let script = format!(
        "leaked=''; \
         for k in {keys}; do \
           eval \"is_set=\\${{$k+set}}\"; \
           if [ -n \"$is_set\" ]; then leaked=\"$leaked $k\"; fi; \
         done; \
         printf 'leaked=%s|keep=%s' \"$leaked\" \"${{RIMZ_TEST_USER_KEEP-}}\""
    );
    let output = command.args(["-c", &script]).output().unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout, "leaked=|keep=kept-value");
    assert_eq!(crate::sandbox::HOST_RELAY_ENV, "RIMZ_HOST_RELAY");
}

#[test]
#[cfg(unix)]
fn dropping_signal_guard_restores_default_sigterm_termination() {
    use std::os::unix::process::ExitStatusExt as _;

    const CHILD_ENV: &str = "RIMZ_TEST_CHECK_SIGNAL_DEFAULT_CHILD";
    let test_name = concat!(
        "harness::check_run::tests::",
        "dropping_signal_guard_restores_default_sigterm_termination"
    );
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        assert_eq!(
            output.status.signal(),
            Some(signal_hook::consts::SIGTERM),
            "status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let signals = CheckSignals::new(&[signal_hook::consts::SIGTERM]).unwrap();
    drop(signals);
    nix::sys::signal::raise(Signal::SIGTERM).unwrap();
    panic!("SIGTERM remained ignored after dropping CheckSignals");
}

#[test]
#[cfg(all(unix, feature = "testkit"))]
fn kill_after_check_reads_stop_before_exit_and_keeps_completed_status() {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;

    const CHILD_ENV: &str = "RIMZ_TEST_CHECK_STOP_BEFORE_EXIT_CHILD";
    const DIR_ENV: &str = "RIMZ_TEST_CHECK_STOP_BEFORE_EXIT_DIR";
    let test_name = concat!(
        "harness::check_run::tests::",
        "kill_after_check_reads_stop_before_exit_and_keeps_completed_status"
    );
    if std::env::var_os(CHILD_ENV).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("before-signal.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let fifo_path = dir.path().join("go.fifo");
        nix::unistd::mkfifo(
            &fifo_path,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env(DIR_ENV, dir.path())
            .env("RIMZ_TEST_CHECK_BEFORE_SIGNAL_READ", &sock_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let (mut conn, _) = listener.accept().unwrap();
        let pid_path = dir.path().join("shell.pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        let shell_pid: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "shell did not record its pid");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut fifo = File::create(&fifo_path).unwrap();
        fifo.write_all(b"go\n").unwrap();
        drop(fifo);

        assert!(
            wait_for_process_exit(shell_pid, Duration::from_secs(5)),
            "shell {shell_pid} did not exit after FIFO release"
        );
        std::thread::sleep(Duration::from_millis(50));
        nix::sys::signal::kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        conn.write_all(&[1]).unwrap();
        drop(conn);

        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dir = std::path::PathBuf::from(std::env::var_os(DIR_ENV).unwrap());
    let outcome = run_command(
        &dir,
        "printf '%s' \"$$\" > shell.pid; read _ < go.fifo; exit 7",
        WatchDeadline::KillAfter(Duration::from_secs(5)),
        CheckEcho::Capture,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(outcome.code, Some(7), "outcome={outcome:?}");
    assert!(!outcome.interrupted, "outcome={outcome:?}");
    assert!(!outcome.terminated, "outcome={outcome:?}");
}

#[test]
#[cfg(unix)]
fn terminated_check_keeps_leader_unreaped_until_group_closes_pipes() {
    const CHILD_ENV: &str = "RIMZ_TEST_CHECK_TERMINATED_DRAIN_CHILD";
    const DIR_ENV: &str = "RIMZ_TEST_CHECK_TERMINATED_DRAIN_DIR";
    let test_name = concat!(
        "harness::check_run::tests::",
        "terminated_check_keeps_leader_unreaped_until_group_closes_pipes"
    );
    if std::env::var_os(CHILD_ENV).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env(DIR_ENV, dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let ready_path = dir.path().join("ready.flag");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready_path.is_file() {
            assert!(
                Instant::now() < deadline,
                "check child did not become ready"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        nix::sys::signal::kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).unwrap();

        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dir = std::path::PathBuf::from(std::env::var_os(DIR_ENV).unwrap());
    let outcome = run_command(
        &dir,
        "(trap 'sleep 1.4; printf cleaned; exit 0' TERM; printf ready > ready.flag; sleep 30 & wait) & wait",
        WatchDeadline::KillAfter(Duration::from_secs(5)),
        CheckEcho::Capture,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(outcome.terminated, "outcome={outcome:?}");
    assert!(outcome.interrupted, "outcome={outcome:?}");
    assert!(
        outcome.output.contains("cleaned"),
        "terminated check must hold the leader until TERM handlers close pipes: {outcome:?}"
    );
}
