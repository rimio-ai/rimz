use std::io;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use super::*;

fn sh(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

fn collect_lines(output: &StreamOutput<'_>) -> Vec<String> {
    let (front, back) = output.as_slices();
    front.iter().chain(back.iter()).cloned().collect()
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    predicate()
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn stream_child_is_send_and_sync() {
    assert_send_sync::<StreamChild>();
}

#[test]
fn merged_pipe_preserves_interleaved_stdout_stderr_order() {
    let script = "\
i=0
while [ \"$i\" -lt 25 ]; do
    printf 'out-%d\\n' \"$i\"
    printf 'err-%d\\n' \"$i\" >&2
    i=$((i + 1))
done
";
    let child = StreamChild::spawn(sh(script)).expect("spawn");
    let end = child.wait();
    assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));

    let output = child.output();
    assert!(!output.is_running());
    assert!(!output.is_canceling());
    assert_eq!(output.outcome(), Some(end));
    assert_eq!(output.elapsed(), end.elapsed);
    assert_eq!(output.dropped_lines(), 0);
    assert_eq!(output.len(), 50);
    assert!(!output.is_empty());
    let expected: Vec<String> = (0..25)
        .flat_map(|i| [format!("out-{i}"), format!("err-{i}")])
        .collect();
    assert_eq!(collect_lines(&output), expected);
    for (idx, line) in expected.iter().enumerate() {
        assert_eq!(output.line(idx), Some(line.as_str()));
    }
    assert_eq!(output.line(expected.len()), None);
    let expected_bytes: usize = expected.iter().map(String::len).sum();
    assert_eq!(output.bytes(), expected_bytes);
    assert!(child.revision() > 0);
}

#[test]
fn cuts_lines_past_max_line_chars_with_ellipsis_and_handles_crlf_and_partial_eof() {
    let script = r#"
awk 'BEGIN {
    exact = ""
    for (i = 0; i < 4096; i++) exact = exact "a"
    printf "%s\n", exact
    printf "%s\r\n", exact
    printf "%sb\n", exact
    printf "%s%s\n", exact, exact
    printf "crlf\r\n"
    printf "\n"
    printf "tail-without-newline"
}'
"#;
    let child = StreamChild::spawn(sh(script)).expect("spawn");
    let end = child.wait();
    assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));

    let output = child.output();
    let lines = collect_lines(&output);
    let exact = "a".repeat(MAX_LINE_CHARS);
    let cut = format!("{}…", "a".repeat(MAX_LINE_CHARS - 1));
    assert_eq!(lines.len(), 7);
    assert_eq!(lines[0], exact);
    assert_eq!(lines[1], exact);
    assert_eq!(lines[2], cut);
    assert_eq!(lines[2].chars().count(), MAX_LINE_CHARS);
    assert_eq!(lines[3], cut);
    assert_eq!(lines[3].chars().count(), MAX_LINE_CHARS);
    assert_eq!(lines[4], "crlf");
    assert_eq!(lines[5], "");
    assert_eq!(lines[6], "tail-without-newline");
}

#[test]
fn cuts_multibyte_utf8_by_chars_and_preserves_utf8_across_pipe_reads() {
    let dir = tempfile::tempdir().unwrap();
    let payload_path = dir.path().join("payload.bin");
    let mut payload = Vec::new();
    let wide_line = "é".repeat(MAX_LINE_CHARS + 200);
    payload.extend_from_slice(wide_line.as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(&vec![b'x'; 8191]);
    payload.extend_from_slice("€".as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(&[b'b', b'a', b'd', 0xFF, b'!', b'\n']);
    payload.extend_from_slice(&[b'e', b'n', b'd', 0xC3]);
    std::fs::write(&payload_path, &payload).unwrap();

    let mut command = Command::new("cat");
    command.arg(&payload_path);
    let child = StreamChild::spawn(command).expect("spawn");
    let end = child.wait();
    assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));

    let output = child.output();
    let lines = collect_lines(&output);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], format!("{}…", "é".repeat(MAX_LINE_CHARS - 1)));
    assert_eq!(lines[0].chars().count(), MAX_LINE_CHARS);
    assert_eq!(lines[1], format!("{}…", "x".repeat(MAX_LINE_CHARS - 1)));
    assert_eq!(lines[2], "bad\u{FFFD}!");
    assert_eq!(lines[3], "end\u{FFFD}");

    let split_path = dir.path().join("split.bin");
    let mut split_payload = Vec::new();
    for _ in 0..819 {
        split_payload.extend_from_slice(b"012345678\n");
    }
    split_payload.extend_from_slice(b"a");
    split_payload.extend_from_slice("€".as_bytes());
    split_payload.push(b'\n');
    std::fs::write(&split_path, &split_payload).unwrap();

    let mut split_cmd = Command::new("cat");
    split_cmd.arg(&split_path);
    let split_child = StreamChild::spawn(split_cmd).expect("spawn");
    let split_end = split_child.wait();
    assert!(matches!(split_end.kind, EndKind::Exited(status) if status.success()));
    let split_output = split_child.output();
    assert_eq!(split_output.line(split_output.len() - 1), Some("a€"));
}

#[test]
fn handles_four_byte_utf8_at_cap_split_crlf_huge_lines_and_eof_cr() {
    let dir = tempfile::tempdir().unwrap();
    let payload_path = dir.path().join("boundaries.bin");
    let exact_four_byte = "😀".repeat(MAX_LINE_CHARS);
    let cut_four_byte = format!("{}…", "😀".repeat(MAX_LINE_CHARS - 1));
    let mut payload = Vec::new();
    payload.extend_from_slice(exact_four_byte.as_bytes());
    payload.extend_from_slice(b"\r\n");
    payload.extend_from_slice(exact_four_byte.as_bytes());
    payload.extend_from_slice(b"x\n");
    payload.extend_from_slice(exact_four_byte.as_bytes());
    payload.extend_from_slice(b"\rx\n");
    payload.extend_from_slice(&vec![b'z'; 64 * 1024]);
    payload.push(b'\n');
    payload.extend_from_slice(b"after-huge\n");
    payload.extend_from_slice(b"double-cr\r\r\n");
    payload.extend_from_slice(&[b'b', b'a', b'd', 0xC3, b'\n']);
    payload.extend_from_slice(b"eof-cr\r");
    std::fs::write(&payload_path, &payload).unwrap();

    let mut command = Command::new("cat");
    command.arg(&payload_path);
    let child = StreamChild::spawn(command).expect("spawn");
    let end = child.wait();
    assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));

    let output = child.output();
    let lines = collect_lines(&output);
    assert_eq!(lines.len(), 8);
    assert_eq!(lines[0], exact_four_byte);
    assert_eq!(lines[1], cut_four_byte);
    assert_eq!(lines[2], cut_four_byte);
    assert_eq!(lines[3], format!("{}…", "z".repeat(MAX_LINE_CHARS - 1)));
    assert_eq!(lines[4], "after-huge");
    assert_eq!(lines[5], "double-cr\r");
    assert_eq!(lines[6], "bad\u{FFFD}");
    assert_eq!(lines[7], "eof-cr\r");

    let crlf_split_path = dir.path().join("crlf-split.bin");
    let mut crlf_split = Vec::new();
    for _ in 0..819 {
        crlf_split.extend_from_slice(b"012345678\n");
    }
    crlf_split.extend_from_slice(b"a\r\n");
    std::fs::write(&crlf_split_path, &crlf_split).unwrap();

    let mut crlf_cmd = Command::new("cat");
    crlf_cmd.arg(&crlf_split_path);
    let crlf_child = StreamChild::spawn(crlf_cmd).expect("spawn");
    let crlf_end = crlf_child.wait();
    assert!(matches!(crlf_end.kind, EndKind::Exited(status) if status.success()));
    let crlf_output = crlf_child.output();
    assert_eq!(crlf_output.line(crlf_output.len() - 1), Some("a"));
}

#[test]
fn bounds_ring_by_max_lines_and_tracks_dropped_lines() {
    let total = MAX_LINES + 125;
    let script =
        format!("awk 'BEGIN {{ for (i = 1; i <= {total}; i++) printf \"line-%d\\n\", i }}'");
    let child = StreamChild::spawn(sh(&script)).expect("spawn");
    let end = child.wait();
    assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));

    let output = child.output();
    assert_eq!(output.len(), MAX_LINES);
    assert_eq!(output.dropped_lines(), 125);
    assert_eq!(output.line(0), Some("line-126"));
    assert_eq!(output.line(MAX_LINES - 1), Some("line-10125"));
    let slice_lines = collect_lines(&output);
    assert_eq!(slice_lines.len(), MAX_LINES);
    assert_eq!(slice_lines.first().map(String::as_str), Some("line-126"));
    assert_eq!(slice_lines.last().map(String::as_str), Some("line-10125"));
    let measured_bytes: usize = slice_lines.iter().map(String::len).sum();
    assert_eq!(output.bytes(), measured_bytes);
    assert!(output.bytes() <= MAX_BYTES);
}

#[test]
fn bounds_ring_by_max_bytes_and_tracks_dropped_lines() {
    let total = 5000usize;
    let script = format!(
        "awk 'BEGIN {{ pad = sprintf(\"%01024d\", 0); for (i = 1; i <= {total}; i++) printf \"%05d-%s\\n\", i, pad }}'"
    );
    let child = StreamChild::spawn(sh(&script)).expect("spawn");
    let end = child.wait();
    assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));

    let output = child.output();
    assert!(output.bytes() <= MAX_BYTES, "bytes={}", output.bytes());
    assert!(output.len() < MAX_LINES, "len={}", output.len());
    assert!(output.dropped_lines() > 0);
    assert_eq!(output.dropped_lines() as usize + output.len(), total);
    let expected_first_prefix = format!("{:05}-", output.dropped_lines() + 1);
    assert!(
        output
            .line(0)
            .is_some_and(|line| line.starts_with(&expected_first_prefix)),
        "first={:?} expected_prefix={expected_first_prefix}",
        output.line(0)
    );
    assert!(
        output
            .line(output.len() - 1)
            .is_some_and(|line| line.starts_with("05000-"))
    );
    let measured_bytes: usize = collect_lines(&output).iter().map(String::len).sum();
    assert_eq!(output.bytes(), measured_bytes);
}

#[test]
fn cancel_reaches_canceled_on_sigint_honoring_child() {
    let child = StreamChild::spawn(sh("echo ready; exec sleep 30")).expect("spawn");
    assert!(wait_until(Duration::from_secs(2), || {
        let out = child.output();
        !out.is_empty() && out.is_running() && !out.is_canceling() && out.outcome().is_none()
    }));
    let rev_before = child.revision();
    let started = Instant::now();
    {
        let out = child.output();
        assert!(out.is_running());
        child.cancel();
        assert!(out.is_canceling());
    }
    let end = child.wait();
    assert_eq!(end.kind, EndKind::Canceled);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "sigint cancel took {:?}",
        started.elapsed()
    );
    assert!(child.revision() > rev_before);
    let output = child.output();
    assert!(!output.is_running());
    assert!(!output.is_canceling());
    assert_eq!(output.outcome(), Some(end));
    assert_eq!(output.line(0), Some("ready"));
    assert_eq!(child.wait(), end);
}

#[test]
fn k4_follow_style_loop_stops_cleanly_on_sigint() {
    let script = "\
trap 'echo stopping; exit 0' INT
i=0
while :; do
    i=$((i + 1))
    echo \"tick-$i\"
    sleep 0.1
done
";
    let child = StreamChild::spawn(sh(script)).expect("spawn");
    assert!(wait_until(Duration::from_secs(2), || {
        !child.output().is_empty()
    }));
    let started = Instant::now();
    child.cancel();
    let end = child.wait();
    assert_eq!(end.kind, EndKind::Canceled);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "follow cancel took {:?}",
        started.elapsed()
    );
    let output = child.output();
    let lines = collect_lines(&output);
    assert!(
        lines.iter().any(|line| line == "tick-1"),
        "missing tick-1: {lines:?}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("stopping"),
        "expected clean SIGINT handler output: {lines:?}"
    );
}

#[test]
fn cancel_escalates_to_sigterm_when_sigint_is_ignored() {
    let config = StreamConfig {
        term_delay: Duration::from_millis(80),
        kill_delay: Duration::from_secs(2),
        ..StreamConfig::DEFAULT
    };
    let child = StreamChild::spawn_with(sh("trap '' INT; echo ready; exec sleep 30"), config)
        .expect("spawn");
    assert!(wait_until(Duration::from_secs(2), || {
        !child.output().is_empty()
    }));
    let started = Instant::now();
    child.cancel();
    assert!(child.output().is_canceling());
    let end = child.wait();
    let elapsed = started.elapsed();
    assert_eq!(end.kind, EndKind::Canceled);
    assert!(
        elapsed >= Duration::from_millis(70) && elapsed < Duration::from_secs(1),
        "expected SIGTERM step around 80ms, took {elapsed:?}"
    );
}

#[test]
fn cancel_ladder_reaches_killed_after_int_and_term() {
    assert_eq!(DEFAULT_TERM_DELAY, Duration::from_secs(2));
    assert_eq!(DEFAULT_KILL_DELAY, Duration::from_secs(5));
    assert_eq!(StreamConfig::DEFAULT.term_delay, DEFAULT_TERM_DELAY);
    assert_eq!(StreamConfig::DEFAULT.kill_delay, DEFAULT_KILL_DELAY);

    let config = StreamConfig {
        term_delay: Duration::from_millis(200),
        kill_delay: Duration::from_millis(450),
        ..StreamConfig::DEFAULT
    };
    let script = "\
trap 'echo got-int' INT
trap 'echo got-term' TERM
echo ready
while :; do
    sleep 0.05
done
";
    let child = StreamChild::spawn_with(sh(script), config).expect("spawn");
    assert!(wait_until(Duration::from_secs(2), || {
        !child.output().is_empty()
    }));
    let cancel_started = Instant::now();
    child.cancel();
    assert!(wait_until(Duration::from_secs(1), || {
        let out = child.output();
        out.is_canceling() && collect_lines(&out).iter().any(|line| line == "got-int")
    }));
    assert!(wait_until(Duration::from_secs(2), || {
        collect_lines(&child.output())
            .iter()
            .any(|line| line == "got-term")
    }));
    let term_at = cancel_started.elapsed();
    assert!(
        term_at >= Duration::from_millis(170),
        "SIGTERM arrived too early: {term_at:?}"
    );
    assert!(child.output().is_running());
    let end = child.wait();
    let kill_at = cancel_started.elapsed();
    assert_eq!(end.kind, EndKind::Killed);
    assert!(
        kill_at >= Duration::from_millis(400) && kill_at < Duration::from_secs(2),
        "SIGKILL arrived outside expected window: {kill_at:?}"
    );
    let output = child.output();
    assert!(!output.is_running());
    assert!(!output.is_canceling());
    assert_eq!(output.outcome(), Some(end));
}

#[test]
fn normal_exit_with_pipe_holding_background_child_does_not_hang() {
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("holder.pid");
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "sleep 3 & echo $! > \"$1\"; echo done",
        "_",
        pid_path.to_str().unwrap(),
    ]);
    let started = Instant::now();
    let child = StreamChild::spawn(command).expect("spawn");
    let end = child.wait();
    let elapsed = started.elapsed();

    if let Ok(raw) = std::fs::read_to_string(&pid_path)
        && let Ok(pid) = raw.trim().parse::<i32>()
    {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }

    assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));
    assert!(
        elapsed < Duration::from_secs(1),
        "background pipe holder delayed exit: {elapsed:?}"
    );
    assert_eq!(collect_lines(&child.output()), vec!["done"]);
}

#[cfg(target_os = "linux")]
#[test]
fn canceled_child_with_escaped_setsid_pipe_holder_does_not_hang() {
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("escaped.pid");
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "setsid sh -c 'echo $$ > \"$1\"; printf \"escaped\\n\"; sleep 3' _ \"$1\" & echo ready; exec sleep 30",
        "_",
        pid_path.to_str().unwrap(),
    ]);
    let child = StreamChild::spawn(command).expect("spawn");
    assert!(wait_until(Duration::from_secs(2), || {
        let lines = collect_lines(&child.output());
        lines.iter().any(|l| l == "ready") && lines.iter().any(|l| l == "escaped")
    }));
    let started = Instant::now();
    child.cancel();
    let end = child.wait();
    let elapsed = started.elapsed();

    if let Ok(raw) = std::fs::read_to_string(&pid_path)
        && let Ok(pid) = raw.trim().parse::<i32>()
    {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }

    assert_eq!(end.kind, EndKind::Canceled);
    assert!(
        elapsed < Duration::from_secs(1),
        "escaped setsid pipe holder delayed cancel: {elapsed:?}"
    );
}

#[test]
fn spawn_failure_returns_io_error() {
    let err = match StreamChild::spawn(Command::new("/nonexistent-rimz-stream-command-404")) {
        Ok(_) => panic!("expected spawn error"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn empty_output_nonzero_exit_null_stdin_early_close_and_drop_cleanup() {
    let empty = StreamChild::spawn(Command::new("true")).expect("spawn true");
    let empty_end = empty.wait();
    assert!(matches!(empty_end.kind, EndKind::Exited(status) if status.success()));
    {
        let out = empty.output();
        assert!(out.is_empty());
        assert_eq!(out.len(), 0);
        assert_eq!(out.bytes(), 0);
        assert_eq!(out.dropped_lines(), 0);
        assert_eq!(out.as_slices(), (&[][..], &[][..]));
    }
    let rev_after_done = empty.revision();
    empty.cancel();
    assert_eq!(empty.revision(), rev_after_done);
    assert_eq!(empty.output().outcome(), Some(empty_end));

    let failed = StreamChild::spawn(sh("echo failure-note >&2; exit 7")).expect("spawn fail");
    let failed_end = failed.wait();
    assert!(matches!(failed_end.kind, EndKind::Exited(status) if status.code() == Some(7)));
    assert_eq!(collect_lines(&failed.output()), vec!["failure-note"]);

    let stdin_eof = StreamChild::spawn(Command::new("cat")).expect("spawn cat");
    let stdin_end = stdin_eof.wait();
    assert!(matches!(stdin_end.kind, EndKind::Exited(status) if status.success()));
    assert!(stdin_eof.output().is_empty());

    let closed_stdio = StreamChild::spawn(sh("exec >/dev/null 2>&1; sleep 0.08; exit 0"))
        .expect("spawn closed stdio");
    let closed_end = closed_stdio.wait();
    assert!(matches!(closed_end.kind, EndKind::Exited(status) if status.success()));
    assert!(closed_end.elapsed >= Duration::from_millis(60));

    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("drop.pid");
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "echo $$ > \"$1\"; echo alive; exec sleep 30",
        "_",
        pid_path.to_str().unwrap(),
    ]);
    let dropped = StreamChild::spawn(command).expect("spawn drop target");
    assert!(wait_until(Duration::from_secs(2), || {
        !dropped.output().is_empty()
    }));
    let pid: u32 = std::fs::read_to_string(&pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let drop_started = Instant::now();
    drop(dropped);
    assert!(
        drop_started.elapsed() < Duration::from_secs(1),
        "drop took {:?}",
        drop_started.elapsed()
    );
    assert_eq!(
        crate::proc::process_liveness(pid, None),
        crate::proc::ProcessLiveness::Dead,
        "dropping running StreamChild must kill and reap pid {pid}"
    );
}

fn read_pid_file(path: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn kill_pid_if_alive(pid: u32) {
    if let Ok(raw) = i32::try_from(pid)
        && raw > 0
    {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(raw),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

#[test]
fn cancel_ladder_escalates_to_sigterm_for_int_ignoring_group_member_after_leader_exits() {
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("bg-int.pid");
    let leader_pid_path = dir.path().join("leader-int.pid");
    let config = StreamConfig {
        term_delay: Duration::from_millis(80),
        kill_delay: Duration::from_secs(2),
        ..StreamConfig::DEFAULT
    };
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "sh -c 'trap \"\" INT; echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; echo bg-ready; exec sleep 30' _ \"$1\" & echo $$ > \"$2.tmp\" && mv \"$2.tmp\" \"$2\"; echo ready; exec sleep 30",
        "_",
        pid_path.to_str().unwrap(),
        leader_pid_path.to_str().unwrap(),
    ]);
    let child = StreamChild::spawn_with(command, config).expect("spawn");
    assert!(wait_until(Duration::from_secs(2), || {
        let lines = collect_lines(&child.output());
        lines.iter().any(|l| l == "ready")
            && lines.iter().any(|l| l == "bg-ready")
            && read_pid_file(&pid_path).is_some()
            && read_pid_file(&leader_pid_path).is_some()
    }));
    let bg_pid = read_pid_file(&pid_path).expect("background pid");
    let leader_pid = read_pid_file(&leader_pid_path).expect("leader pid");
    assert_ne!(
        bg_pid, leader_pid,
        "background member must have its own pid"
    );

    let started = Instant::now();
    child.cancel();
    let end = child.wait();
    let elapsed = started.elapsed();
    let liveness = crate::proc::process_liveness(bg_pid, None);
    if liveness != crate::proc::ProcessLiveness::Dead {
        kill_pid_if_alive(bg_pid);
    }

    assert_eq!(end.kind, EndKind::Canceled);
    assert!(
        elapsed >= Duration::from_millis(70) && elapsed < Duration::from_secs(1),
        "expected SIGTERM escalation for in-group member around 80ms, took {elapsed:?}"
    );
    assert_eq!(
        liveness,
        crate::proc::ProcessLiveness::Dead,
        "in-group descendant {bg_pid} must be terminated before cancel completes"
    );
}

#[test]
fn cancel_ladder_escalates_to_sigkill_for_int_and_term_ignoring_group_member_after_leader_exits() {
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("bg-term.pid");
    let leader_pid_path = dir.path().join("leader-term.pid");
    let config = StreamConfig {
        term_delay: Duration::from_millis(50),
        kill_delay: Duration::from_millis(160),
        ..StreamConfig::DEFAULT
    };
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "sh -c 'trap \"\" INT; trap \"\" TERM; echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; echo bg-ready; exec sleep 30' _ \"$1\" & echo $$ > \"$2.tmp\" && mv \"$2.tmp\" \"$2\"; echo ready; exec sleep 30",
        "_",
        pid_path.to_str().unwrap(),
        leader_pid_path.to_str().unwrap(),
    ]);
    let child = StreamChild::spawn_with(command, config).expect("spawn");
    assert!(wait_until(Duration::from_secs(2), || {
        let lines = collect_lines(&child.output());
        lines.iter().any(|l| l == "ready")
            && lines.iter().any(|l| l == "bg-ready")
            && read_pid_file(&pid_path).is_some()
            && read_pid_file(&leader_pid_path).is_some()
    }));
    let bg_pid = read_pid_file(&pid_path).expect("background pid");
    let leader_pid = read_pid_file(&leader_pid_path).expect("leader pid");
    assert_ne!(
        bg_pid, leader_pid,
        "background member must have its own pid"
    );

    let started = Instant::now();
    child.cancel();
    let end = child.wait();
    let elapsed = started.elapsed();
    let liveness = crate::proc::process_liveness(bg_pid, None);
    if liveness != crate::proc::ProcessLiveness::Dead {
        kill_pid_if_alive(bg_pid);
    }

    assert_eq!(end.kind, EndKind::Killed);
    assert!(
        elapsed >= Duration::from_millis(140) && elapsed < Duration::from_secs(2),
        "expected SIGKILL escalation for in-group member around 160ms, took {elapsed:?}"
    );
    assert_eq!(
        liveness,
        crate::proc::ProcessLiveness::Dead,
        "in-group descendant {bg_pid} must be killed before wait returns"
    );
}

#[test]
fn wait_does_not_deadlock_while_same_thread_holds_stream_output() {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        let child = StreamChild::spawn(sh("echo first; sleep 0.08; echo second")).expect("spawn");
        assert!(wait_until(Duration::from_secs(2), || {
            !child.output().is_empty()
        }));
        let held = child.output();
        assert!(held.is_running());
        let end = child.wait();
        assert!(matches!(end.kind, EndKind::Exited(status) if status.success()));
        assert_eq!(held.outcome(), Some(end));
        drop(held);
        assert_eq!(collect_lines(&child.output()), vec!["first", "second"]);

        let capped_config = StreamConfig {
            max_lines: 4,
            ..StreamConfig::DEFAULT
        };
        let capped = StreamChild::spawn_with(
            sh("echo line-0; sleep 0.08; for i in 1 2 3 4 5 6 7 8; do echo line-$i; done"),
            capped_config,
        )
        .expect("spawn capped");
        assert!(wait_until(Duration::from_secs(2), || {
            !capped.output().is_empty()
        }));
        let held_capped = capped.output();
        let capped_end = capped.wait();
        assert!(matches!(capped_end.kind, EndKind::Exited(status) if status.success()));
        drop(held_capped);
        let final_out = capped.output();
        assert_eq!(
            collect_lines(&final_out),
            vec!["line-5", "line-6", "line-7", "line-8"]
        );
        assert_eq!(final_out.dropped_lines(), 5);
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("StreamChild::wait deadlocked while holding StreamOutput");
    handle.join().expect("worker thread panicked");
}
