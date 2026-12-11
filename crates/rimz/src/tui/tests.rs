use super::{
    Arc, BracketedPaste, DISABLE_CLICK_WHEEL_CAPTURE, ENABLE_CLICK_WHEEL_CAPTURE, LOG_CAPTURE_CAP,
    MouseCapture, Screen, TerminalModeGuard, TruecolorSignals, TuiLogWriter, begin_log_capture,
    end_log_capture, io, log_capture, panic, replace_frame, terminal, write_crlf,
};
use std::io::Write;
use std::process::Command;
use tracing_subscriber::fmt::MakeWriter;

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

#[test]
fn truecolor_signals_accept_colorterm_or_terminfo() {
    assert!(signals(Some("truecolor"), false).truecolor());
    assert!(signals(Some("24bit"), false).truecolor());
    assert!(signals(None, true).truecolor());
    assert!(signals(Some("8bit"), true).truecolor());
    assert!(!signals(Some("8bit"), false).truecolor());
    assert!(!signals(Some(""), false).truecolor());
    assert!(!signals(None, false).truecolor());
}

#[test]
fn raw_mode_writer_uses_crlf_line_endings_and_clears_each_line() {
    let mut out = Vec::new();

    write_crlf(&mut out, b"head\nrow\r\ntail").expect("write frame");

    assert_eq!(out, b"\x1b[Khead\r\n\x1b[Krow\r\n\x1b[Jtail");
}

#[test]
fn frame_replacement_orders_multiline_output_and_flushes_once() {
    let mut out = RecordingWriter::default();

    replace_frame(&mut out, b"head\nrow").expect("replace frame");

    assert_eq!(out.bytes, b"\x1b[1;1H\x1b[Khead\r\n\x1b[Jrow");
    assert_eq!(out.flushes, 1);
}

#[test]
fn frame_replacement_preserves_trailing_newline() {
    let mut out = RecordingWriter::default();

    replace_frame(&mut out, b"head\n").expect("replace frame");

    assert_eq!(out.bytes, b"\x1b[1;1H\x1b[Khead\r\n\x1b[J");
    assert_eq!(out.flushes, 1);
}

#[test]
fn frame_replacement_clears_unterminated_final_line() {
    let mut out = RecordingWriter::default();

    replace_frame(&mut out, b"head").expect("replace frame");

    assert_eq!(out.bytes, b"\x1b[1;1H\x1b[Jhead");
    assert_eq!(out.flushes, 1);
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
fn tracing_writer_captures_and_bounds_full_screen_logs() {
    let writer = TuiLogWriter;
    begin_log_capture();
    let mut output = writer.make_writer();
    output
        .write_all(b"\x1b[31mwarning\x1b[0m\nnext\n")
        .expect("capture log");
    assert_eq!(
        end_log_capture().expect("drain capture"),
        b"\x1b[31mwarning\x1b[0m\nnext\n"
    );
    begin_log_capture();
    assert!(
        end_log_capture()
            .expect("drain capture after previous drain")
            .is_empty()
    );

    begin_log_capture();
    let oversized = vec![b'x'; LOG_CAPTURE_CAP + 1];
    writer
        .make_writer()
        .write_all(&oversized)
        .expect("capture oversized log");
    assert_eq!(
        end_log_capture().expect("drain bounded capture").len(),
        LOG_CAPTURE_CAP
    );
}

#[test]
fn nested_capture_leaves_the_buffer_to_the_outer_release() {
    let writer = TuiLogWriter;
    begin_log_capture();
    begin_log_capture();
    writer
        .make_writer()
        .write_all(b"nested log\n")
        .expect("capture nested log");

    assert_eq!(end_log_capture(), None);
    assert_eq!(
        end_log_capture().expect("outer release drains buffer"),
        b"nested log\n"
    );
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
