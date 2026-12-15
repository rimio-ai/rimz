#[cfg(unix)]
use super::truecolor;
use super::{
    Arc, BracketedPaste, DISABLE_CLICK_WHEEL_CAPTURE, ENABLE_CLICK_WHEEL_CAPTURE, LOG_CAPTURE_CAP,
    MouseCapture, Screen, TerminalModeGuard, TruecolorSignals, TuiLogWriter, begin_log_capture,
    end_log_capture, io, log_capture, panic, replace_frame, terminal,
};
#[cfg(unix)]
use std::collections::BTreeMap;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use tempfile::TempDir;
use tracing_subscriber::fmt::MakeWriter;

#[cfg(unix)]
use crate::utils::env::with_frame;

const ENABLE_BRACKETED_PASTE_SEQ: &str = "\x1b[?2004h";
const DISABLE_BRACKETED_PASTE_SEQ: &str = "\x1b[?2004l";
const ENTER_ALT_SCREEN_SEQ: &str = "\x1b[?1049h";
const LEAVE_ALT_SCREEN_SEQ: &str = "\x1b[?1049l";

#[derive(Default)]
struct RecordingWriter {
    bytes: Vec<u8>,
    flushes: usize,
}

impl Write for RecordingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

fn signals(colorterm: Option<&str>, terminfo: bool) -> TruecolorSignals {
    TruecolorSignals {
        colorterm: colorterm.map(str::to_owned),
        term: None,
        terminfo,
    }
}

#[cfg(unix)]
fn run_in_pty(test_name: &str, env_key: &str, env_val: &str) -> Vec<u8> {
    let pty = nix::pty::openpty(None, None).unwrap();
    let output = std::fs::File::from(pty.slave);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture"])
        .env(env_key, env_val)
        .stdin(output.try_clone().unwrap())
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn()
        .unwrap();
    let mut reader = std::fs::File::from(pty.master);
    let capture = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = io::Read::read_to_end(&mut reader, &mut bytes);
        bytes
    });
    let status = child.wait().unwrap();
    let bytes = capture.join().unwrap();
    assert!(
        status.success(),
        "pty child {env_val} failed ({status:?}):\n{}",
        String::from_utf8_lossy(&bytes)
    );
    bytes
}

#[cfg(unix)]
fn emit_marker(label: &str) {
    let mut stdout = io::stdout().lock();
    write!(stdout, "<<MARK:{label}>>").unwrap();
    stdout.flush().unwrap();
}

#[cfg(unix)]
fn slice_between<'a>(bytes: &'a [u8], start_label: &str, end_label: &str) -> &'a [u8] {
    let start_token = format!("<<MARK:{start_label}>>");
    let end_token = format!("<<MARK:{end_label}>>");
    let start = bytes
        .windows(start_token.len())
        .position(|w| w == start_token.as_bytes())
        .unwrap_or_else(|| {
            panic!(
                "missing start marker {start_token} in {:?}",
                String::from_utf8_lossy(bytes)
            )
        })
        + start_token.len();
    let rest = &bytes[start..];
    let end = rest
        .windows(end_token.len())
        .position(|w| w == end_token.as_bytes())
        .unwrap_or_else(|| {
            panic!(
                "missing end marker {end_token} in {:?}",
                String::from_utf8_lossy(bytes)
            )
        });
    &rest[..end]
}

#[cfg(unix)]
fn count_seq(haystack: &[u8], needle: &str) -> usize {
    let needle = needle.as_bytes();
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

#[cfg(unix)]
fn write_fake_tput(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("tput");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn truecolor_signals_accept_colorterm_or_terminfo() {
    assert!(signals(Some("truecolor"), false).truecolor());
    assert!(signals(Some("24bit"), false).truecolor());
    assert!(signals(None, true).truecolor());
    assert!(signals(Some("8bit"), true).truecolor());
    assert!(!signals(Some("TRUECOLOR"), false).truecolor());
    assert!(!signals(Some("8bit"), false).truecolor());
    assert!(!signals(Some(""), false).truecolor());
    assert!(!signals(None, false).truecolor());
}

#[test]
#[cfg(unix)]
fn truecolor_signals_detect_probes_terminfo_capabilities_and_ignores_empty_env() {
    let dir = TempDir::new().unwrap();
    write_fake_tput(
        dir.path(),
        r#"
if [ -n "$RIMZ_TEST_TPUT_LOG" ]; then
  printf '%s\n' "$*" >> "$RIMZ_TEST_TPUT_LOG"
fi
case "$RIMZ_TEST_TPUT_MODE:$*" in
  "tc_ext:-x -T xterm-256color Tc") exit 0 ;;
  "tc_plain:-T xterm-256color Tc") exit 0 ;;
  "rgb:-x -T xterm-256color RGB") exit 0 ;;
  "setrgbf_only:-x -T xterm-256color setrgbf 1 2 3") exit 0 ;;
  "setrgbb_only:-x -T xterm-256color setrgbb 1 2 3") exit 0 ;;
  "setrgbf_and_b:-x -T xterm-256color setrgbf 1 2 3") exit 0 ;;
  "setrgbf_and_b:-x -T xterm-256color setrgbb 1 2 3") exit 0 ;;
  *) exit 1 ;;
esac
"#,
    );
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let cwd = dir.path().to_path_buf();

    let empty_log = dir.path().join("empty.log");
    for vars in [&[("COLORTERM", ""), ("TERM", "")][..], &[][..]] {
        let mut env = BTreeMap::from([
            ("PATH".to_owned(), path.clone()),
            (
                "RIMZ_TEST_TPUT_LOG".to_owned(),
                empty_log.to_str().unwrap().to_owned(),
            ),
        ]);
        for &(key, value) in vars {
            env.insert(key.to_owned(), value.to_owned());
        }
        let detected = with_frame(env, cwd.clone(), TruecolorSignals::detect);
        assert_eq!(
            detected,
            TruecolorSignals {
                colorterm: None,
                term: None,
                terminfo: false,
            }
        );
        assert!(!detected.truecolor());
    }
    assert!(!empty_log.exists());

    let cases = [
        ("tc_ext", Some("256color"), "xterm-256color", true),
        ("tc_plain", None, "xterm-256color", true),
        ("rgb", None, "xterm-256color", true),
        ("setrgbf_only", None, "xterm-256color", false),
        ("setrgbb_only", None, "xterm-256color", false),
        ("setrgbf_and_b", None, "xterm-256color", true),
        ("none", None, "xterm-256color", false),
    ];
    let tc_plain_log = dir.path().join("tc-plain.log");
    let observed: Vec<_> = cases
        .iter()
        .map(|&(mode, colorterm, term, _)| {
            let mut env = BTreeMap::from([
                ("PATH".to_owned(), path.clone()),
                ("TERM".to_owned(), term.to_owned()),
                ("RIMZ_TEST_TPUT_MODE".to_owned(), mode.to_owned()),
            ]);
            if let Some(ct) = colorterm {
                env.insert("COLORTERM".to_owned(), ct.to_owned());
            }
            if mode == "tc_plain" {
                env.insert(
                    "RIMZ_TEST_TPUT_LOG".to_owned(),
                    tc_plain_log.to_str().unwrap().to_owned(),
                );
            }
            let detected = with_frame(env, cwd.clone(), TruecolorSignals::detect);
            (mode, detected)
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|&(mode, colorterm, term, terminfo)| {
            (
                mode,
                TruecolorSignals {
                    colorterm: colorterm.map(str::to_owned),
                    term: Some(term.to_owned()),
                    terminfo,
                },
            )
        })
        .collect();
    assert_eq!(observed, expected);
    assert_eq!(
        std::fs::read_to_string(&tc_plain_log).unwrap(),
        "-x -T xterm-256color Tc\n-T xterm-256color Tc\n"
    );
}

#[test]
#[cfg(unix)]
fn truecolor_short_circuits_terminfo_probe_when_colorterm_matches() {
    let dir = TempDir::new().unwrap();
    write_fake_tput(
        dir.path(),
        r#"
printf 'invoked\n' > "$RIMZ_TEST_TPUT_MARKER"
exit 1
"#,
    );
    let marker = dir.path().join("tput-ran");
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let env = BTreeMap::from([
        ("PATH".to_owned(), path),
        ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ("TERM".to_owned(), "xterm-256color".to_owned()),
        (
            "RIMZ_TEST_TPUT_MARKER".to_owned(),
            marker.to_str().unwrap().to_owned(),
        ),
    ]);

    assert!(with_frame(env, dir.path().to_path_buf(), truecolor));
    assert!(!marker.exists());
}

#[test]
fn replace_frame_normalizes_lines_clears_tails_and_flushes() {
    let cases: &[(&str, &[u8], &[u8])] = &[
        (
            "mixed_lf_and_crlf",
            b"head\nrow\r\ntail",
            b"\x1b[1;1H\x1b[Khead\r\n\x1b[Krow\r\n\x1b[Jtail",
        ),
        (
            "multiline",
            b"head\nrow",
            b"\x1b[1;1H\x1b[Khead\r\n\x1b[Jrow",
        ),
        (
            "trailing_newline",
            b"head\n",
            b"\x1b[1;1H\x1b[Khead\r\n\x1b[J",
        ),
        ("unterminated_line", b"head", b"\x1b[1;1H\x1b[Jhead"),
        ("empty", b"", b"\x1b[1;1H\x1b[J"),
        (
            "leading_and_consecutive_newlines",
            b"\n\r\n\n",
            b"\x1b[1;1H\x1b[K\r\n\x1b[K\r\n\x1b[K\r\n\x1b[J",
        ),
        (
            "midline_cr_preserved",
            b"a\rb\n",
            b"\x1b[1;1H\x1b[Ka\rb\r\n\x1b[J",
        ),
    ];
    let observed: Vec<_> = cases
        .iter()
        .map(|&(label, input, _)| {
            let mut out = RecordingWriter::default();
            replace_frame(&mut out, input).expect(label);
            (label, out.bytes, out.flushes)
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|&(label, _, want)| (label, want.to_vec(), 1usize))
        .collect();
    assert_eq!(observed, expected);
}

#[test]
fn frame_replacement_preserves_full_width_lines_and_removes_stale_content() {
    let mut terminal = vt100::Parser::new(4.try_into().unwrap(), 8.try_into().unwrap(), 0);
    terminal.process(b"old-old!\r\nstale...\r\nremove!!\r\nmore...");
    let mut out = RecordingWriter::default();

    replace_frame(&mut out, b"12345678\nabcdefgX").expect("replace full-width frame");
    terminal.process(&out.bytes);
    assert_eq!(terminal.screen().contents(), "12345678\nabcdefgX");
    assert_eq!(out.flushes, 1);

    out.bytes.clear();
    replace_frame(&mut out, b"new\n").expect("replace with shorter frame");
    terminal.process(&out.bytes);
    assert_eq!(terminal.screen().contents(), "new");
    assert_eq!(terminal.screen().cursor_position(), (1, 0));

    out.bytes.clear();
    replace_frame(&mut out, b"").expect("clear frame");
    terminal.process(&out.bytes);
    assert_eq!(terminal.screen().contents(), "");
}

#[test]
fn mouse_capture_requests_only_click_wheel_and_sgr_modes() {
    assert_eq!(ENABLE_CLICK_WHEEL_CAPTURE, "\x1b[?1000h\x1b[?1006h");
    assert_eq!(DISABLE_CLICK_WHEEL_CAPTURE, "\x1b[?1006l\x1b[?1000l");
}

#[test]
fn log_capture_nesting_and_tail_cap() {
    let writer = TuiLogWriter;
    assert_eq!(end_log_capture(), None);

    begin_log_capture();
    writer
        .make_writer()
        .write_all(b"\x1b[31mwarning\x1b[0m\nnext\n")
        .expect("capture log");
    assert_eq!(
        end_log_capture(),
        Some(b"\x1b[31mwarning\x1b[0m\nnext\n".to_vec())
    );
    begin_log_capture();
    assert_eq!(end_log_capture(), Some(Vec::new()));
    assert_eq!(end_log_capture(), None);

    begin_log_capture();
    writer
        .make_writer()
        .write_all(b"outer\n")
        .expect("capture outer log");
    begin_log_capture();
    writer
        .make_writer()
        .write_all(b"inner\n")
        .expect("capture inner log");
    assert_eq!(end_log_capture(), None);
    writer
        .make_writer()
        .write_all(b"tail\n")
        .expect("capture tail log");
    assert_eq!(end_log_capture(), Some(b"outer\ninner\ntail\n".to_vec()));

    begin_log_capture();
    let mut first = vec![b'X'; 100];
    first.resize(LOG_CAPTURE_CAP - 50, b'a');
    let second = vec![b'b'; 150];
    writer
        .make_writer()
        .write_all(&first)
        .expect("capture first chunk");
    writer
        .make_writer()
        .write_all(&second)
        .expect("capture overflowing chunk");
    let mut expected_incremental = vec![b'a'; LOG_CAPTURE_CAP - 150];
    expected_incremental.extend_from_slice(&second);
    assert_eq!(end_log_capture(), Some(expected_incremental));

    begin_log_capture();
    writer
        .make_writer()
        .write_all(b"stale-seed\n")
        .expect("capture seed before oversized write");
    let mut oversized = vec![b'p'; 500];
    oversized.resize(500 + LOG_CAPTURE_CAP - 16, b'm');
    oversized.extend_from_slice(&[b'z'; 16]);
    writer
        .make_writer()
        .write_all(&oversized)
        .expect("capture oversized log");
    assert_eq!(end_log_capture(), Some(oversized[500..].to_vec()));
}

#[test]
#[cfg(unix)]
fn repeated_in_process_handoffs_keep_modes_without_capture_or_hook_leaks() {
    const CHILD: &str = "RIMZ_TEST_TUI_HANDOFF_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let bytes = run_in_pty(
            "tui::tests::repeated_in_process_handoffs_keep_modes_without_capture_or_hook_leaks",
            CHILD,
            "1",
        );
        assert!(
            !bytes
                .windows(DISABLE_CLICK_WHEEL_CAPTURE.len())
                .any(|bytes| bytes == DISABLE_CLICK_WHEEL_CAPTURE.as_bytes()),
            "handoffs must not drop mouse reporting"
        );
        return;
    }

    let previous = panic::take_hook();
    let invoked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = invoked.clone();
    panic::set_hook(Box::new(move |info| {
        observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = writeln!(io::stderr(), "{info}");
    }));
    for _ in 0..3 {
        let guard = TerminalModeGuard::enable(MouseCapture::Stdout, Screen::Main).unwrap();
        let installed = Arc::downgrade(guard.saved_hook.as_ref().unwrap());
        let modes = nix::sys::termios::tcgetattr(io::stdout()).unwrap();
        guard.preserve_for_handoff();
        let capture_depth = log_capture().lock().unwrap().depth;
        assert_eq!(
            capture_depth, 0,
            "in-process handoff must release its capture"
        );
        assert!(
            installed.upgrade().is_none(),
            "in-process handoff must restore its predecessor hook"
        );
        assert!(terminal::is_raw_mode_enabled().unwrap());
        assert_eq!(nix::sys::termios::tcgetattr(io::stdout()).unwrap(), modes);
    }
    let mut guard = TerminalModeGuard::enable(MouseCapture::Off, Screen::Main).unwrap();
    guard.restore_modes_keep_capture();
    assert!(
        !terminal::is_raw_mode_enabled().unwrap(),
        "step-out must restore modes without ending capture"
    );
    TuiLogWriter
        .make_writer()
        .write_all(b"warning while the room runs\n")
        .unwrap();
    assert_eq!(log_capture().lock().unwrap().depth, 1);
    assert_eq!(
        guard.into_captured_logs(),
        b"warning while the room runs\n",
        "session completion must return logs emitted after step-out"
    );
    assert_eq!(log_capture().lock().unwrap().depth, 0);
    terminal::enable_raw_mode().unwrap();
    assert!(panic::catch_unwind(|| panic!("test restored hook")).is_err());
    assert_eq!(invoked.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        terminal::is_raw_mode_enabled().unwrap(),
        "the terminal-restore hook must be gone"
    );
    panic::set_hook(previous);
    terminal::disable_raw_mode().unwrap();
}

#[test]
#[cfg(unix)]
fn enable_with_paste_toggles_bracketed_paste_on_drop_and_respects_off() {
    const CASE_ENV: &str = "RIMZ_TEST_TUI_PASTE_DROP_CASE";
    const TEST_NAME: &str =
        "tui::tests::enable_with_paste_toggles_bracketed_paste_on_drop_and_respects_off";

    let Ok(case) = std::env::var(CASE_ENV) else {
        let on_bytes = run_in_pty(TEST_NAME, CASE_ENV, "on");
        let enabled = slice_between(&on_bytes, "START", "ENABLED");
        let dropped = slice_between(&on_bytes, "ENABLED", "DROPPED");
        assert_eq!(count_seq(enabled, ENABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(enabled, ENTER_ALT_SCREEN_SEQ), 1);
        assert_eq!(count_seq(dropped, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(dropped, LEAVE_ALT_SCREEN_SEQ), 1);

        let off_bytes = run_in_pty(TEST_NAME, CASE_ENV, "off");
        let enabled_off = slice_between(&off_bytes, "START", "ENABLED");
        let dropped_off = slice_between(&off_bytes, "ENABLED", "DROPPED");
        assert_eq!(count_seq(enabled_off, ENABLE_BRACKETED_PASTE_SEQ), 0);
        assert_eq!(count_seq(dropped_off, DISABLE_BRACKETED_PASTE_SEQ), 0);
        assert_eq!(count_seq(enabled_off, ENTER_ALT_SCREEN_SEQ), 1);
        assert_eq!(count_seq(dropped_off, LEAVE_ALT_SCREEN_SEQ), 1);
        return;
    };

    let paste = match case.as_str() {
        "on" => BracketedPaste::On,
        "off" => BracketedPaste::Off,
        other => panic!("unexpected case: {other}"),
    };
    emit_marker("START");
    let guard =
        TerminalModeGuard::enable_with_paste(MouseCapture::Off, Screen::Alternate, paste).unwrap();
    assert!(terminal::is_raw_mode_enabled().unwrap());
    emit_marker("ENABLED");
    drop(guard);
    assert!(!terminal::is_raw_mode_enabled().unwrap());
    emit_marker("DROPPED");
}

#[test]
#[cfg(unix)]
fn bracketed_paste_is_disabled_on_panic_hook_restore_and_handoff_paths() {
    const CASE_ENV: &str = "RIMZ_TEST_TUI_PASTE_RESTORE_CASE";
    const TEST_NAME: &str =
        "tui::tests::bracketed_paste_is_disabled_on_panic_hook_restore_and_handoff_paths";

    let Ok(case) = std::env::var(CASE_ENV) else {
        let panic_bytes = run_in_pty(TEST_NAME, CASE_ENV, "panic_hook");
        let after_panic = slice_between(&panic_bytes, "BEFORE_PANIC", "AFTER_PANIC");
        assert_eq!(count_seq(after_panic, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(after_panic, LEAVE_ALT_SCREEN_SEQ), 1);

        let panic_mouse_bytes = run_in_pty(TEST_NAME, CASE_ENV, "panic_hook_mouse");
        let enabled_mouse = slice_between(&panic_mouse_bytes, "START", "BEFORE_PANIC");
        let after_panic_mouse = slice_between(&panic_mouse_bytes, "BEFORE_PANIC", "AFTER_PANIC");
        assert_eq!(count_seq(enabled_mouse, ENABLE_CLICK_WHEEL_CAPTURE), 1);
        assert_eq!(count_seq(enabled_mouse, "\x1b[?1003"), 0);
        assert_eq!(count_seq(after_panic_mouse, DISABLE_CLICK_WHEEL_CAPTURE), 1);
        assert_eq!(count_seq(after_panic_mouse, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(after_panic_mouse, LEAVE_ALT_SCREEN_SEQ), 1);

        let restore_bytes = run_in_pty(TEST_NAME, CASE_ENV, "restore_keep_capture");
        let restored = slice_between(&restore_bytes, "ENABLED", "RESTORED");
        let dropped = slice_between(&restore_bytes, "RESTORED", "DROPPED");
        assert_eq!(count_seq(restored, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(dropped, DISABLE_BRACKETED_PASTE_SEQ), 0);

        let handoff_keep = run_in_pty(TEST_NAME, CASE_ENV, "handoff_keep_screen");
        let handed = slice_between(&handoff_keep, "ENABLED", "HANDED");
        let dropped = slice_between(&handoff_keep, "HANDED", "DROPPED");
        assert_eq!(count_seq(handed, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(handed, LEAVE_ALT_SCREEN_SEQ), 0);
        assert_eq!(count_seq(dropped, DISABLE_BRACKETED_PASTE_SEQ), 0);
        assert_eq!(count_seq(dropped, LEAVE_ALT_SCREEN_SEQ), 1);

        let preserve = run_in_pty(TEST_NAME, CASE_ENV, "preserve_for_handoff");
        let preserved = slice_between(&preserve, "ENABLED", "PRESERVED");
        assert_eq!(count_seq(preserved, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(preserved, DISABLE_CLICK_WHEEL_CAPTURE), 0);
        return;
    };

    match case.as_str() {
        "panic_hook" => {
            let guard = std::mem::ManuallyDrop::new(
                TerminalModeGuard::enable_with_paste(
                    MouseCapture::Off,
                    Screen::Alternate,
                    BracketedPaste::On,
                )
                .unwrap(),
            );
            assert!(terminal::is_raw_mode_enabled().unwrap());
            emit_marker("BEFORE_PANIC");
            assert!(panic::catch_unwind(|| panic!("forced panic")).is_err());
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            emit_marker("AFTER_PANIC");
            let mut guard = std::mem::ManuallyDrop::into_inner(guard);
            guard.restore_hook();
            std::mem::forget(guard);
        }
        "panic_hook_mouse" => {
            emit_marker("START");
            let guard = std::mem::ManuallyDrop::new(
                TerminalModeGuard::enable_with_paste(
                    MouseCapture::Stdout,
                    Screen::Alternate,
                    BracketedPaste::On,
                )
                .unwrap(),
            );
            assert!(terminal::is_raw_mode_enabled().unwrap());
            emit_marker("BEFORE_PANIC");
            assert!(panic::catch_unwind(|| panic!("forced panic")).is_err());
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            emit_marker("AFTER_PANIC");
            let mut guard = std::mem::ManuallyDrop::into_inner(guard);
            guard.restore_hook();
            std::mem::forget(guard);
        }
        "restore_keep_capture" => {
            let mut guard = TerminalModeGuard::enable_with_paste(
                MouseCapture::Off,
                Screen::Alternate,
                BracketedPaste::On,
            )
            .unwrap();
            emit_marker("ENABLED");
            guard.restore_modes_keep_capture();
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            assert_eq!(log_capture().lock().unwrap().depth, 1);
            emit_marker("RESTORED");
            drop(guard);
            assert_eq!(log_capture().lock().unwrap().depth, 0);
            emit_marker("DROPPED");
        }
        "handoff_keep_screen" => {
            let guard = TerminalModeGuard::enable_with_paste(
                MouseCapture::Stdout,
                Screen::Alternate,
                BracketedPaste::On,
            )
            .unwrap();
            emit_marker("ENABLED");
            let guard = guard.handoff_keep_screen().unwrap();
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            emit_marker("HANDED");
            drop(guard);
            emit_marker("DROPPED");
        }
        "preserve_for_handoff" => {
            let guard = TerminalModeGuard::enable_with_paste(
                MouseCapture::Stdout,
                Screen::Main,
                BracketedPaste::On,
            )
            .unwrap();
            emit_marker("ENABLED");
            guard.preserve_for_handoff();
            assert!(terminal::is_raw_mode_enabled().unwrap());
            emit_marker("PRESERVED");
            let _ = terminal::disable_raw_mode();
        }
        other => panic!("unexpected case: {other}"),
    }
}

#[test]
#[cfg(unix)]
fn suspend_and_resume_restore_exact_modes_and_drop_while_suspended_avoids_double_restore() {
    const CASE_ENV: &str = "RIMZ_TEST_TUI_SUSPEND_CASE";
    const TEST_NAME: &str = "tui::tests::suspend_and_resume_restore_exact_modes_and_drop_while_suspended_avoids_double_restore";

    let Ok(case) = std::env::var(CASE_ENV) else {
        let full = run_in_pty(TEST_NAME, CASE_ENV, "all_on");
        let suspended = slice_between(&full, "ENABLED", "SUSPENDED");
        let resumed = slice_between(&full, "SUSPENDED", "RESUMED");
        let dropped = slice_between(&full, "RESUMED", "DROPPED");
        assert_eq!(count_seq(suspended, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(suspended, DISABLE_CLICK_WHEEL_CAPTURE), 1);
        assert_eq!(count_seq(suspended, LEAVE_ALT_SCREEN_SEQ), 1);
        assert_eq!(count_seq(resumed, ENABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(resumed, ENABLE_CLICK_WHEEL_CAPTURE), 1);
        assert_eq!(count_seq(resumed, ENTER_ALT_SCREEN_SEQ), 1);
        assert_eq!(count_seq(dropped, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(dropped, DISABLE_CLICK_WHEEL_CAPTURE), 1);
        assert_eq!(count_seq(dropped, LEAVE_ALT_SCREEN_SEQ), 1);

        let paste_only = run_in_pty(TEST_NAME, CASE_ENV, "main_paste_only");
        let suspended = slice_between(&paste_only, "ENABLED", "SUSPENDED");
        let resumed = slice_between(&paste_only, "SUSPENDED", "RESUMED");
        assert_eq!(count_seq(suspended, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(suspended, LEAVE_ALT_SCREEN_SEQ), 0);
        assert_eq!(count_seq(suspended, DISABLE_CLICK_WHEEL_CAPTURE), 0);
        assert_eq!(count_seq(resumed, ENABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(resumed, ENTER_ALT_SCREEN_SEQ), 0);
        assert_eq!(count_seq(resumed, ENABLE_CLICK_WHEEL_CAPTURE), 0);

        let alt_no_paste = run_in_pty(TEST_NAME, CASE_ENV, "alt_no_paste");
        let suspended = slice_between(&alt_no_paste, "ENABLED", "SUSPENDED");
        let resumed = slice_between(&alt_no_paste, "SUSPENDED", "RESUMED");
        assert_eq!(count_seq(suspended, DISABLE_BRACKETED_PASTE_SEQ), 0);
        assert_eq!(count_seq(suspended, LEAVE_ALT_SCREEN_SEQ), 1);
        assert_eq!(count_seq(resumed, ENABLE_BRACKETED_PASTE_SEQ), 0);
        assert_eq!(count_seq(resumed, ENTER_ALT_SCREEN_SEQ), 1);

        let drop_suspended = run_in_pty(TEST_NAME, CASE_ENV, "drop_while_suspended");
        let suspended = slice_between(&drop_suspended, "ENABLED", "SUSPENDED");
        let dropped = slice_between(&drop_suspended, "SUSPENDED", "DROPPED");
        assert_eq!(count_seq(suspended, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(suspended, DISABLE_CLICK_WHEEL_CAPTURE), 1);
        assert_eq!(count_seq(suspended, LEAVE_ALT_SCREEN_SEQ), 1);
        assert!(
            !dropped.contains(&0x1b),
            "dropping while suspended must emit no restore sequences: {:?}",
            String::from_utf8_lossy(dropped)
        );
        return;
    };

    match case.as_str() {
        "all_on" => {
            let mut guard = TerminalModeGuard::enable_with_paste(
                MouseCapture::Stdout,
                Screen::Alternate,
                BracketedPaste::On,
            )
            .unwrap();
            assert!(terminal::is_raw_mode_enabled().unwrap());
            emit_marker("ENABLED");
            guard.suspend().unwrap();
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            assert_eq!(log_capture().lock().unwrap().depth, 1);
            guard.suspend().unwrap();
            emit_marker("SUSPENDED");
            guard.resume().unwrap();
            assert!(terminal::is_raw_mode_enabled().unwrap());
            guard.resume().unwrap();
            emit_marker("RESUMED");
            drop(guard);
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            assert_eq!(log_capture().lock().unwrap().depth, 0);
            emit_marker("DROPPED");
        }
        "main_paste_only" => {
            let mut guard = TerminalModeGuard::enable_with_paste(
                MouseCapture::Off,
                Screen::Main,
                BracketedPaste::On,
            )
            .unwrap();
            emit_marker("ENABLED");
            guard.suspend().unwrap();
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            emit_marker("SUSPENDED");
            guard.resume().unwrap();
            assert!(terminal::is_raw_mode_enabled().unwrap());
            emit_marker("RESUMED");
            drop(guard);
        }
        "alt_no_paste" => {
            let mut guard = TerminalModeGuard::enable_with_paste(
                MouseCapture::Off,
                Screen::Alternate,
                BracketedPaste::Off,
            )
            .unwrap();
            emit_marker("ENABLED");
            guard.suspend().unwrap();
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            emit_marker("SUSPENDED");
            guard.resume().unwrap();
            assert!(terminal::is_raw_mode_enabled().unwrap());
            emit_marker("RESUMED");
            drop(guard);
        }
        "drop_while_suspended" => {
            let mut guard = TerminalModeGuard::enable_with_paste(
                MouseCapture::Stdout,
                Screen::Alternate,
                BracketedPaste::On,
            )
            .unwrap();
            emit_marker("ENABLED");
            guard.suspend().unwrap();
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            emit_marker("SUSPENDED");
            drop(guard);
            assert!(!terminal::is_raw_mode_enabled().unwrap());
            assert_eq!(log_capture().lock().unwrap().depth, 0);
            emit_marker("DROPPED");
        }
        other => panic!("unexpected case: {other}"),
    }
}

#[test]
#[cfg(unix)]
fn panic_hook_survives_caught_panic_when_guard_drops_unwinding() {
    const CASE_ENV: &str = "RIMZ_TEST_TUI_CAUGHT_PANIC_HOOK_CASE";
    const TEST_NAME: &str =
        "tui::tests::panic_hook_survives_caught_panic_when_guard_drops_unwinding";

    if std::env::var_os(CASE_ENV).is_none() {
        let _ = run_in_pty(TEST_NAME, CASE_ENV, "1");
        return;
    }

    let previous = panic::take_hook();
    let invoked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = invoked.clone();
    panic::set_hook(Box::new(move |_| {
        observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    let first = panic::catch_unwind(|| {
        let _guard = TerminalModeGuard::enable_with_paste(
            MouseCapture::Off,
            Screen::Main,
            BracketedPaste::On,
        )
        .unwrap();
        panic!("first caught panic");
    });
    assert!(first.is_err());
    assert_eq!(invoked.load(std::sync::atomic::Ordering::SeqCst), 1);

    let second = panic::catch_unwind(|| panic!("second caught panic"));
    assert!(second.is_err());
    assert_eq!(
        invoked.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "predecessor panic hook must still run after caught panic dropped guard"
    );
    panic::set_hook(previous);
}

#[test]
#[cfg(unix)]
fn failed_suspend_remains_active_for_retry_and_drop_restore() {
    const CASE_ENV: &str = "RIMZ_TEST_TUI_FAILED_SUSPEND_CASE";
    const TEST_NAME: &str = "tui::tests::failed_suspend_remains_active_for_retry_and_drop_restore";

    if std::env::var_os(CASE_ENV).is_none() {
        let failed = run_in_pty(TEST_NAME, CASE_ENV, "1");
        let after_retry = slice_between(&failed, "FAILED_SUSPEND", "AFTER_DROP");
        assert_eq!(count_seq(after_retry, DISABLE_BRACKETED_PASTE_SEQ), 1);
        assert_eq!(count_seq(after_retry, LEAVE_ALT_SCREEN_SEQ), 1);
        return;
    }

    let mut guard = TerminalModeGuard::enable_with_paste(
        MouseCapture::Off,
        Screen::Alternate,
        BracketedPaste::On,
    )
    .unwrap();
    assert!(terminal::is_raw_mode_enabled().unwrap());
    let err = guard
        .suspend_with(|_| Err(io::Error::other("injected restore error")))
        .expect_err("injected failure must surface");
    assert_eq!(err.kind(), io::ErrorKind::Other);
    assert!(guard.saved_hook.is_some());

    let mut retried = false;
    let retry_err = guard
        .suspend_with(|_| {
            retried = true;
            Err(io::Error::other("still failing"))
        })
        .expect_err("retry must invoke restore again");
    assert_eq!(retry_err.kind(), io::ErrorKind::Other);
    assert!(retried, "failed suspend must leave guard active for retry");

    emit_marker("FAILED_SUSPEND");
    drop(guard);
    assert!(!terminal::is_raw_mode_enabled().unwrap());
    emit_marker("AFTER_DROP");
}
