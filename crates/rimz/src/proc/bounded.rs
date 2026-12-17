use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;

pub(crate) enum KillScope {
    Process,
    Group,
}

pub(super) const PIPE_READ_BUFFER_BYTES: usize = 8192;
const DEFAULT_PIPE_CAPACITY_BYTES: usize = 64 * 1024;
pub(super) const MAX_TIMEOUT_DRAIN_READS: usize =
    DEFAULT_PIPE_CAPACITY_BYTES / PIPE_READ_BUFFER_BYTES;

pub(super) const REAP_STEP_MIN: Duration = Duration::from_micros(40);
pub(super) const REAP_STEP_MAX: Duration = Duration::from_millis(1);

#[derive(Debug)]
pub(crate) struct BoundedOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    pub(crate) stdin: Option<io::Result<()>>,
    pub(crate) timed_out: bool,
    pub(crate) stdout_over_limit: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct OutputLimits {
    pub(crate) stdout: usize,
    pub(crate) stderr_tail: usize,
}

impl OutputLimits {
    const NONE: Self = Self {
        stdout: usize::MAX,
        stderr_tail: usize::MAX,
    };
}

pub(crate) fn pump_child(
    child: Child,
    input: Option<&[u8]>,
    deadline: Instant,
    kill_scope: KillScope,
) -> io::Result<BoundedOutput> {
    pump_child_with(
        child,
        input,
        deadline,
        kill_scope,
        OutputLimits::NONE,
        set_nonblocking,
    )
}

fn pump_child_with(
    mut child: Child,
    input: Option<&[u8]>,
    deadline: Instant,
    kill_scope: KillScope,
    limits: OutputLimits,
    mut set_nonblocking_fd: impl FnMut(std::os::fd::BorrowedFd<'_>) -> io::Result<()>,
) -> io::Result<BoundedOutput> {
    let mut stdout = match nonblocking(child.stdout.take(), &mut set_nonblocking_fd) {
        Ok(pipe) => pipe,
        Err(err) => {
            let _ = kill_and_reap(&mut child, &kill_scope);
            return Err(err);
        }
    };
    let mut stderr = match nonblocking(child.stderr.take(), &mut set_nonblocking_fd) {
        Ok(pipe) => pipe,
        Err(err) => {
            drop(stdout);
            let _ = kill_and_reap(&mut child, &kill_scope);
            return Err(err);
        }
    };
    let mut stdin = input.map(|_| {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "child stdin unavailable or payload incomplete",
        ))
    });
    let mut input_pipe = match nonblocking(
        input.and_then(|_| child.stdin.take()),
        &mut set_nonblocking_fd,
    ) {
        Ok(pipe) => pipe,
        Err(err) => {
            stdin = Some(Err(err));
            None
        }
    };
    let bytes = input.unwrap_or_default();
    let mut written = 0;
    if input_pipe.is_some() && bytes.is_empty() {
        input_pipe.take();
        stdin = Some(Ok(()));
    }
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut reap_step = REAP_STEP_MIN;
    let (status, timed_out, stdout_over_limit) = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let status = kill_and_reap(&mut child, &kill_scope)?;
            drain_after_kill(
                &mut stdout,
                &mut stdout_bytes,
                &mut stderr,
                &mut stderr_bytes,
                limits.stderr_tail,
            );
            break (status, true, false);
        }
        if stdout.is_none() && stderr.is_none() && input_pipe.is_none() {
            if let Some(status) = child.try_wait()? {
                break (status, false, false);
            }
            std::thread::sleep(remaining.min(reap_step));
            reap_step = (reap_step * 2).min(REAP_STEP_MAX);
            continue;
        }
        let ready = {
            let mut fds: Vec<_> = [
                stdout
                    .as_ref()
                    .map(|pipe| PollFd::new(pipe.as_fd(), PollFlags::POLLIN)),
                stderr
                    .as_ref()
                    .map(|pipe| PollFd::new(pipe.as_fd(), PollFlags::POLLIN)),
                input_pipe
                    .as_ref()
                    .map(|pipe| PollFd::new(pipe.as_fd(), PollFlags::POLLOUT)),
            ]
            .into_iter()
            .flatten()
            .collect();
            match poll(&mut fds, poll_timeout(remaining)) {
                Ok(_) => {
                    let mut events = fds.iter();
                    [stdout.is_some(), stderr.is_some(), input_pipe.is_some()].map(|open| {
                        open && events
                            .next()
                            .is_some_and(|fd| fd.revents().is_some_and(|events| !events.is_empty()))
                    })
                }
                Err(Errno::EINTR) => continue,
                Err(_) => [true; 3],
            }
        };
        if ready[0] {
            read_pipe(&mut stdout, &mut stdout_bytes);
            if stdout_bytes.len() > limits.stdout {
                let status = kill_and_reap(&mut child, &kill_scope)?;
                stdout.take();
                drain_after_kill(
                    &mut stdout,
                    &mut stdout_bytes,
                    &mut stderr,
                    &mut stderr_bytes,
                    limits.stderr_tail,
                );
                break (status, false, true);
            }
        }
        if ready[1] {
            read_pipe(&mut stderr, &mut stderr_bytes);
            keep_tail(&mut stderr_bytes, limits.stderr_tail);
        }
        if ready[2]
            && let Some(pipe) = input_pipe.as_mut()
        {
            match pipe.write(&bytes[written..]) {
                Ok(0) => {
                    input_pipe.take();
                    stdin = Some(Err(io::ErrorKind::WriteZero.into()));
                }
                Ok(count) => {
                    written += count;
                    if written == bytes.len() {
                        input_pipe.take();
                        stdin = Some(Ok(()));
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(err) => {
                    input_pipe.take();
                    stdin = Some(Err(err));
                }
            }
        }
    };
    Ok(BoundedOutput {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        stdin,
        timed_out,
        stdout_over_limit,
    })
}

fn drain_after_kill(
    stdout: &mut Option<impl Read>,
    stdout_bytes: &mut Vec<u8>,
    stderr: &mut Option<impl Read>,
    stderr_bytes: &mut Vec<u8>,
    stderr_tail: usize,
) {
    for _ in 0..MAX_TIMEOUT_DRAIN_READS {
        let more_stdout = read_pipe(stdout, stdout_bytes);
        let more_stderr = read_pipe(stderr, stderr_bytes);
        keep_tail(stderr_bytes, stderr_tail);
        if !more_stdout && !more_stderr {
            break;
        }
    }
}

fn keep_tail(bytes: &mut Vec<u8>, limit: usize) {
    if let Some(excess) = bytes.len().checked_sub(limit) {
        bytes.drain(..excess);
    }
}

pub(super) fn signal_group(pid: u32, signal: Signal) {
    let Ok(raw) = i32::try_from(pid) else {
        return;
    };
    if raw <= 0 {
        return;
    }
    let pid = Pid::from_raw(raw);
    if killpg(pid, signal) == Err(Errno::ESRCH) {
        let _ = kill(pid, signal);
    }
}

pub(super) fn kill_and_reap(child: &mut Child, kill_scope: &KillScope) -> io::Result<ExitStatus> {
    match kill_scope {
        KillScope::Process => {
            if let Ok(raw) = i32::try_from(child.id())
                && raw > 0
            {
                let _ = kill(Pid::from_raw(raw), Signal::SIGKILL);
            }
        }
        KillScope::Group => signal_group(child.id(), Signal::SIGKILL),
    }
    child.wait()
}

pub(super) fn poll_timeout(remaining: Duration) -> PollTimeout {
    PollTimeout::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(PollTimeout::MAX)
}

fn nonblocking<T: AsFd>(
    pipe: Option<T>,
    set_nonblocking_fd: &mut impl FnMut(std::os::fd::BorrowedFd<'_>) -> io::Result<()>,
) -> io::Result<Option<T>> {
    if let Some(pipe) = pipe.as_ref() {
        set_nonblocking_fd(pipe.as_fd())?;
    }
    Ok(pipe)
}

pub(super) fn set_nonblocking(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?);
    fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

pub(super) fn read_pipe(pipe: &mut Option<impl Read>, bytes: &mut Vec<u8>) -> bool {
    let Some(reader) = pipe.as_mut() else {
        return false;
    };
    let mut buffer = [0; PIPE_READ_BUFFER_BYTES];
    match reader.read(&mut buffer) {
        Ok(0) => {
            pipe.take();
            false
        }
        Ok(count) => {
            bytes.extend_from_slice(&buffer[..count]);
            true
        }
        Err(err) if err.kind() == io::ErrorKind::Interrupted => true,
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => false,
        Err(_) => {
            pipe.take();
            false
        }
    }
}

pub(crate) fn run_bounded_output(
    command: &mut Command,
    timeout: Duration,
) -> io::Result<BoundedOutput> {
    run_limited_output(command, timeout, OutputLimits::NONE)
}

pub(crate) fn run_limited_output(
    command: &mut Command,
    timeout: Duration,
    limits: OutputLimits,
) -> io::Result<BoundedOutput> {
    #[cfg(test)]
    if let Some(captured) = super::replay::try_capture(command) {
        return captured;
    }
    super::testkit::count_spawn();
    #[cfg(test)]
    if let Some(timed_out) = super::replay::try_timeout(command) {
        return Ok(timed_out);
    }
    command.process_group(0);
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let output = pump_child_with(
        child,
        None,
        Instant::now() + timeout,
        KillScope::Group,
        limits,
        set_nonblocking,
    )?;
    if output.timed_out {
        tracing::debug!(
            program = %command.get_program().to_string_lossy(),
            timeout_ms = timeout.as_millis(),
            "bounded subprocess timed out",
        );
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::thread::{self, spawn};
    use std::time::{Duration, Instant};

    use super::{OutputLimits, run_bounded_output, run_limited_output};

    fn probe_thread_id() -> u64 {
        let id = spawn(|| thread::current().id())
            .join()
            .expect("probe thread");
        format!("{id:?}")
            .strip_prefix("ThreadId(")
            .and_then(|id| id.strip_suffix(')'))
            .expect("ThreadId debug format")
            .parse()
            .expect("numeric ThreadId")
    }

    #[cfg(target_os = "linux")]
    fn thread_count() -> usize {
        std::fs::read_to_string("/proc/self/status")
            .expect("process status")
            .lines()
            .find_map(|line| line.strip_prefix("Threads:"))
            .expect("thread count")
            .trim()
            .parse()
            .expect("numeric thread count")
    }

    #[test]
    fn bounded_output_creates_no_threads() {
        #[cfg(target_os = "linux")]
        let threads = thread_count();
        let before = probe_thread_id();
        for _ in 0..4 {
            let output = run_bounded_output(
                Command::new("sh").args(["-c", "printf out; printf err >&2"]),
                Duration::from_secs(2),
            )
            .expect("bounded output");
            assert!(!output.timed_out);
            assert!(output.status.success());
            assert_eq!(output.stdout, b"out");
            assert_eq!(output.stderr, b"err");
        }
        for script in ["sleep 30 & exec sleep 30", "sleep 1 & exit 0"] {
            let output = run_bounded_output(
                Command::new("sh").args(["-c", script]),
                Duration::from_millis(100),
            )
            .expect("bounded output");
            assert!(output.timed_out, "{script}");
        }
        #[cfg(target_os = "linux")]
        assert_eq!(thread_count(), threads, "bounded runs leave no threads");
        assert_eq!(
            probe_thread_id(),
            before + 1,
            "bounded runs spawn no threads"
        );
    }

    #[test]
    fn bounded_output_captures_large_concurrent_streams() {
        let output = run_bounded_output(
            Command::new("sh").args([
                "-c",
                "head -c 300000 /dev/zero >&2 & head -c 300000 /dev/zero; wait",
            ]),
            Duration::from_secs(5),
        )
        .expect("bounded output");
        assert!(output.status.success());
        assert!(!output.timed_out);
        assert_eq!(output.stdout, vec![0; 300000]);
        assert_eq!(output.stderr, vec![0; 300000]);
    }

    #[test]
    fn limited_output_kills_the_group_once_stdout_passes_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("survivor");
        let started = Instant::now();
        let output = run_limited_output(
            Command::new("sh")
                .args(["-c", "(sleep 1; touch \"$1\") & yes", "sh"])
                .arg(&mark),
            Duration::from_secs(10),
            OutputLimits {
                stdout: 4096,
                stderr_tail: 4096,
            },
        )
        .expect("limited output");
        let elapsed = started.elapsed();
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(
            (output.stdout_over_limit, output.timed_out, mark.exists()),
            (true, false, false),
            "status {:?} after {elapsed:?}",
            output.status
        );
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");

        let ready = dir.path().join("ready");
        let child = Command::new("sh")
            .args([
                "-c",
                "printf late >&2; head -c 10000 /dev/zero; touch \"$1\"; exec sleep 30",
                "sh",
            ])
            .arg(&ready)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn writer");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let unread = super::pump_child_with(
            child,
            None,
            deadline,
            super::KillScope::Group,
            OutputLimits {
                stdout: 4096,
                stderr_tail: 4096,
            },
            super::set_nonblocking,
        )
        .expect("limited output");
        assert_eq!(
            (
                unread.stdout_over_limit,
                String::from_utf8_lossy(&unread.stderr)
            ),
            (true, "late".into()),
            "the stderr written before the cap stays in the tail"
        );
    }

    #[test]
    fn limited_output_keeps_the_stderr_tail() {
        let output = run_limited_output(
            Command::new("sh").args([
                "-c",
                "head -c 100000 /dev/zero | tr '\\0' a >&2; printf END >&2; printf ok",
            ]),
            Duration::from_secs(5),
            OutputLimits {
                stdout: 4096,
                stderr_tail: 8,
            },
        )
        .expect("limited output");
        assert_eq!(
            (
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                output.stdout_over_limit,
                output.status.success()
            ),
            ("ok".into(), "aaaaaEND".into(), false, true)
        );
    }

    #[test]
    fn bounded_output_captures_both_streams() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf rimz; printf trace >&2"]);

        let output = run_bounded_output(&mut cmd, Duration::from_secs(1)).expect("bounded output");

        assert!(output.status.success());
        assert!(!output.timed_out);
        assert_eq!(output.stdout, b"rimz");
        assert_eq!(output.stderr, b"trace");
    }

    #[test]
    fn bounded_output_kills_and_reaps_on_timeout() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 5"]);

        let output =
            run_bounded_output(&mut cmd, Duration::from_millis(20)).expect("bounded output");

        assert!(output.timed_out);
        assert!(!output.status.success());
    }

    #[test]
    fn bounded_output_kills_pipe_holding_grandchildren_on_timeout() {
        for script in ["sleep 30 & exec sleep 30", "sleep 1 & exit 0"] {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            let started = Instant::now();

            let output =
                run_bounded_output(&mut cmd, Duration::from_millis(100)).expect("bounded output");

            assert!(output.timed_out, "{script}");
            assert!(started.elapsed() < Duration::from_secs(1));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bounded_output_deadline_survives_an_escaped_pipe_holder() {
        let mut command = Command::new("sh");
        command.args(["-c", "setsid sh -c 'printf escaped; sleep 2' & wait"]);
        let started = Instant::now();
        let output = run_bounded_output(&mut command, Duration::from_millis(100)).unwrap();
        assert!(output.timed_out);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "escaped pipe holder delayed the timeout: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn replay_subprocess_capture_matches_and_fails_unmatched_without_spawning() {
        use std::collections::BTreeMap;

        use crate::proc::replay::{CapturedSubprocess, enter, is_active};
        use crate::proc::testkit::spawn_count;

        assert!(!is_active());
        let responses = BTreeMap::from([(
            (
                "claude".to_owned(),
                vec!["auth".to_owned(), "status".to_owned()],
            ),
            CapturedSubprocess {
                exit_code: 0,
                stdout: br#"{"loggedIn":true}"#.to_vec(),
                stderr: b"notice".to_vec(),
            },
        )]);

        let before_spawns = spawn_count();
        {
            let _guard = enter(responses);
            assert!(is_active());

            let mut matched = Command::new("/opt/bin/claude");
            matched.args(["auth", "status"]);
            let output = run_bounded_output(&mut matched, Duration::from_secs(1))
                .expect("matched command returns captured response");
            assert!(output.status.success());
            assert_eq!(output.status.code(), Some(0));
            assert!(!output.timed_out);
            assert_eq!(output.stdout, br#"{"loggedIn":true}"#);
            assert_eq!(output.stderr, b"notice");

            let mut unmatched = Command::new("sh");
            unmatched.args(["-c", "echo must-not-run"]);
            let err = run_bounded_output(&mut unmatched, Duration::from_secs(1))
                .expect_err("unmatched command must fail offline during replay");
            assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

            assert_eq!(
                spawn_count(),
                before_spawns,
                "replay capture must neither spawn nor count spawns"
            );
        }
        assert!(!is_active());
    }

    #[test]
    fn nonblocking_preserves_existing_flags_and_setup_error_reaps_child() {
        use std::os::fd::AsFd as _;
        use std::process::Stdio;

        use nix::fcntl::{FcntlArg, OFlag, fcntl};

        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.path().join("append.log"))
            .unwrap();
        super::set_nonblocking(file.as_fd()).expect("set O_NONBLOCK");
        let flags = OFlag::from_bits_retain(fcntl(file.as_fd(), FcntlArg::F_GETFL).unwrap());
        assert!(
            flags.contains(OFlag::O_NONBLOCK | OFlag::O_APPEND),
            "expected O_NONBLOCK | O_APPEND, got {flags:?}"
        );

        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let result = super::pump_child_with(
            child,
            None,
            Instant::now() + Duration::from_millis(100),
            super::KillScope::Process,
            super::OutputLimits::NONE,
            |_| Err(std::io::Error::other("fcntl failed")),
        );
        assert!(
            result.is_err(),
            "stdout nonblocking failure must error instead of dropping pipe: {result:?}"
        );
        assert_eq!(
            crate::proc::process_liveness(pid, None),
            crate::proc::ProcessLiveness::Dead,
            "failed pipe setup must kill and reap child pid {pid}"
        );
    }

    #[test]
    fn pump_child_writes_full_stdin_without_output_pipes() {
        use std::process::Stdio;

        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("captured");
        let payload = vec![b'x'; 128 * 1024];
        let child = Command::new("sh")
            .args(["-c", "cat > \"$1\"", "_", out_path.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = super::pump_child(
            child,
            Some(&payload),
            Instant::now() + Duration::from_secs(5),
            super::KillScope::Process,
        )
        .expect("pump child with null output pipes");
        assert!(!output.timed_out, "{output:?}");
        assert!(output.status.success(), "{output:?}");
        assert!(
            matches!(output.stdin, Some(Ok(()))),
            "expected complete stdin write, got {:?}",
            output.stdin
        );
        assert_eq!(std::fs::read(&out_path).unwrap(), payload);

        let closed_reader = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let broken = super::pump_child(
            closed_reader,
            Some(&payload),
            Instant::now() + Duration::from_secs(5),
            super::KillScope::Process,
        )
        .expect("pump child exiting without reading stdin");
        assert!(!broken.timed_out, "{broken:?}");
        assert!(
            matches!(
                &broken.stdin,
                Some(Err(err)) if err.kind() == std::io::ErrorKind::BrokenPipe
            ),
            "expected BrokenPipe when child exits without reading stdin, got {:?}",
            broken.stdin
        );
    }

    #[test]
    fn poll_timeout_rounds_submillisecond_remaining_up() {
        use nix::poll::PollTimeout;

        assert_eq!(super::poll_timeout(Duration::ZERO), PollTimeout::ZERO);
        assert_eq!(
            super::poll_timeout(Duration::from_nanos(1)).as_millis(),
            Some(1)
        );
        assert_eq!(
            super::poll_timeout(Duration::from_micros(999)).as_millis(),
            Some(1)
        );
        assert_eq!(
            super::poll_timeout(Duration::from_millis(1)).as_millis(),
            Some(1)
        );
        assert_eq!(
            super::poll_timeout(Duration::from_micros(1_001)).as_millis(),
            Some(2)
        );
        assert_eq!(super::poll_timeout(Duration::MAX), PollTimeout::MAX);
    }

    #[test]
    fn run_bounded_output_detaches_parent_stdin() {
        const REEXEC_ENV: &str = "RIMZ_TEST_BOUNDED_DETACH_STDIN";
        const TEST_NAME: &str = "proc::bounded::tests::run_bounded_output_detaches_parent_stdin";

        if std::env::var_os(REEXEC_ENV).is_none() {
            use std::io::Write as _;
            use std::process::Stdio;

            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(REEXEC_ENV, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"leaked-stdin")
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "reexec failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let mut cmd = Command::new("cat");
        let output = super::run_bounded_output(&mut cmd, Duration::from_secs(5)).unwrap();
        assert!(!output.timed_out, "{output:?}");
        assert!(output.status.success(), "{output:?}");
        assert!(
            output.stdout.is_empty(),
            "run_bounded_output must detach stdin, got {:?}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
