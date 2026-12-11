mod ansi;
pub mod editor;
pub mod text_area;

#[cfg(any(test, feature = "testkit"))]
pub(crate) use self::ansi::display_cells;
pub use self::ansi::write_buffer_line_ansi;
pub(crate) use self::ansi::write_row_ansi;

use std::io;
use std::io::Write;
use std::panic::{self, PanicHookInfo};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};

use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use ratatui::crossterm::execute;
use ratatui::crossterm::queue;
use ratatui::crossterm::style::Print;
use ratatui::crossterm::{cursor, terminal};
use tracing_subscriber::fmt::MakeWriter;

type PanicHook = Box<dyn Fn(&PanicHookInfo<'_>) + Sync + Send + 'static>;
type SharedPanicHook = Arc<Mutex<Option<PanicHook>>>;
const LOG_CAPTURE_CAP: usize = 64 * 1024;

#[derive(Default)]
struct LogCapture {
    depth: usize,
    bytes: Vec<u8>,
}

fn log_capture() -> &'static Mutex<LogCapture> {
    static CAPTURE: OnceLock<Mutex<LogCapture>> = OnceLock::new();
    CAPTURE.get_or_init(|| Mutex::new(LogCapture::default()))
}

fn begin_log_capture() {
    let mut capture = log_capture()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if capture.depth == 0 {
        capture.bytes.clear();
    }
    capture.depth += 1;
}

fn end_log_capture() -> Option<Vec<u8>> {
    let mut capture = log_capture()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if capture.depth == 0 {
        return None;
    }
    capture.depth -= 1;
    (capture.depth == 0).then(|| std::mem::take(&mut capture.bytes))
}

fn end_log_capture_flush() {
    let Some(bytes) = end_log_capture() else {
        return;
    };
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(&bytes);
    let _ = stderr.flush();
}

pub struct TuiLogWriter;

struct CapturedLogOutput;

impl Write for CapturedLogOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut capture = log_capture()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if buf.len() >= LOG_CAPTURE_CAP {
            capture.bytes.clear();
            capture
                .bytes
                .extend_from_slice(&buf[buf.len() - LOG_CAPTURE_CAP..]);
        } else {
            let overflow = capture
                .bytes
                .len()
                .saturating_add(buf.len())
                .saturating_sub(LOG_CAPTURE_CAP);
            if overflow > 0 {
                capture.bytes.drain(..overflow);
            }
            capture.bytes.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for TuiLogWriter {
    type Writer = Box<dyn Write + 'a>;

    fn make_writer(&'a self) -> Self::Writer {
        let captured = log_capture()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .depth
            > 0;
        if captured {
            Box::new(CapturedLogOutput)
        } else {
            Box::new(anstream::AutoStream::auto(io::stderr()))
        }
    }
}

const ENABLE_CLICK_WHEEL_CAPTURE: &str = "\x1b[?1000h\x1b[?1006h";
const DISABLE_CLICK_WHEEL_CAPTURE: &str = "\x1b[?1006l\x1b[?1000l";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseCapture {
    Off,
    Stdout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Main,
    Alternate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BracketedPaste {
    Off,
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveModes {
    mouse: MouseCapture,
    screen: Screen,
    paste: BracketedPaste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardState {
    Active(ActiveModes),
    Suspended(ActiveModes),
    Restored,
}

pub struct TerminalModeGuard {
    state: GuardState,
    saved_hook: Option<SharedPanicHook>,
}

pub fn no_color() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| {
        crate::utils::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TruecolorSignals {
    pub colorterm: Option<String>,
    pub term: Option<String>,
    pub terminfo: bool,
}

impl TruecolorSignals {
    pub fn detect() -> Self {
        Self {
            colorterm: non_empty_env("COLORTERM"),
            term: non_empty_env("TERM"),
            terminfo: terminfo_truecolor(),
        }
    }

    pub fn truecolor(&self) -> bool {
        colorterm_truecolor(self.colorterm.as_deref()) || self.terminfo
    }
}

fn colorterm_truecolor(colorterm: Option<&str>) -> bool {
    matches!(colorterm, Some("truecolor" | "24bit"))
}

pub fn truecolor() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| {
        colorterm_truecolor(non_empty_env("COLORTERM").as_deref()) || terminfo_truecolor()
    })
}

fn write_crlf(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        let line_end = if index > start && bytes[index - 1] == b'\r' {
            index - 1
        } else {
            index
        };
        w.write_all(b"\x1b[K")?;
        w.write_all(&bytes[start..line_end])?;
        w.write_all(b"\r\n")?;
        start = index + 1;
    }
    queue!(w, terminal::Clear(terminal::ClearType::FromCursorDown))?;
    if start < bytes.len() {
        w.write_all(&bytes[start..])?;
    }
    Ok(())
}

pub fn replace_frame(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    queue!(w, cursor::MoveTo(0, 0))?;
    write_crlf(w, bytes)?;
    w.flush()
}

fn terminfo_truecolor() -> bool {
    let Some(term) = crate::utils::env::var_os("TERM").filter(|term| !term.is_empty()) else {
        return false;
    };
    terminfo_capability(&term, "Tc", &[])
        || terminfo_capability(&term, "RGB", &[])
        || (terminfo_capability(&term, "setrgbf", &["1", "2", "3"])
            && terminfo_capability(&term, "setrgbb", &["1", "2", "3"]))
}

fn non_empty_env(name: &str) -> Option<String> {
    crate::utils::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
}

fn terminfo_capability(term: &std::ffi::OsStr, capability: &str, params: &[&str]) -> bool {
    tput_capability(term, capability, params, true)
        || tput_capability(term, capability, params, false)
}

fn tput_capability(
    term: &std::ffi::OsStr,
    capability: &str,
    params: &[&str],
    extended: bool,
) -> bool {
    let mut command = crate::child_process::command("tput");
    if extended {
        command.arg("-x");
    }
    command
        .arg("-T")
        .arg(term)
        .arg(capability)
        .args(params)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

impl TerminalModeGuard {
    pub fn enable(mouse: MouseCapture, screen: Screen) -> io::Result<Self> {
        Self::enable_with_paste(mouse, screen, BracketedPaste::Off)
    }

    pub fn enable_with_paste(
        mouse: MouseCapture,
        screen: Screen,
        paste: BracketedPaste,
    ) -> io::Result<Self> {
        let modes = ActiveModes {
            mouse,
            screen,
            paste,
        };
        begin_log_capture();
        if let Err(err) = apply_terminal_modes(modes) {
            end_log_capture_flush();
            return Err(err);
        }
        let saved_hook = install_panic_hook(modes);
        Ok(Self {
            state: GuardState::Active(modes),
            saved_hook: Some(saved_hook),
        })
    }

    pub fn suspend(&mut self) -> io::Result<()> {
        self.suspend_with(restore_terminal_modes_checked)
    }

    fn suspend_with(
        &mut self,
        restore: impl FnOnce(ActiveModes) -> io::Result<()>,
    ) -> io::Result<()> {
        let GuardState::Active(modes) = self.state else {
            return Ok(());
        };
        restore(modes)?;
        self.state = GuardState::Suspended(modes);
        self.restore_hook();
        Ok(())
    }

    pub fn resume(&mut self) -> io::Result<()> {
        let GuardState::Suspended(modes) = self.state else {
            return Ok(());
        };
        apply_terminal_modes(modes)?;
        self.saved_hook = Some(install_panic_hook(modes));
        self.state = GuardState::Active(modes);
        Ok(())
    }

    pub(crate) fn preserve_for_handoff(mut self) {
        if let GuardState::Active(modes) = self.state {
            let _ = write_paste_mode(modes.paste, false);
        }
        end_log_capture_flush();
        self.restore_hook();
        std::mem::forget(self);
    }

    pub fn restore_modes_keep_capture(&mut self) {
        if let GuardState::Active(modes) = self.state {
            restore_terminal_modes(modes);
            self.state = GuardState::Restored;
        }
        self.restore_hook();
    }

    pub fn into_captured_logs(mut self) -> Vec<u8> {
        let bytes = end_log_capture().unwrap_or_default();
        self.restore_hook();
        std::mem::forget(self);
        bytes
    }

    pub fn handoff_keep_screen(mut self) -> io::Result<Self> {
        if let GuardState::Active(ref mut modes) = self.state {
            write_paste_mode(modes.paste, false)?;
            modes.paste = BracketedPaste::Off;
            if modes.screen == Screen::Alternate {
                execute!(io::stdout(), terminal::EnableLineWrap, cursor::Show)?;
            }
            terminal::disable_raw_mode()?;
        }
        self.restore_hook();
        Ok(self)
    }

    fn restore_hook(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let hook = self.saved_hook.take().and_then(|saved_hook| {
            saved_hook
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        });
        if let Some(hook) = hook {
            panic::set_hook(hook);
        }
    }
}

impl Drop for TerminalModeGuard {
    fn drop(&mut self) {
        if let GuardState::Active(modes) = self.state {
            restore_terminal_modes(modes);
        }
        self.state = GuardState::Restored;
        end_log_capture_flush();
        self.restore_hook();
    }
}

fn install_panic_hook(modes: ActiveModes) -> SharedPanicHook {
    let saved_hook = Arc::new(Mutex::new(Some(panic::take_hook())));
    let hook_for_panic = Arc::clone(&saved_hook);
    panic::set_hook(Box::new(move |info| {
        restore_terminal(modes);
        if let Some(previous) = hook_for_panic
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            previous(info);
        }
    }));
    saved_hook
}

fn apply_terminal_modes(modes: ActiveModes) -> io::Result<()> {
    terminal::enable_raw_mode()?;
    if modes.screen == Screen::Alternate
        && let Err(err) = execute!(
            io::stdout(),
            terminal::EnterAlternateScreen,
            cursor::Hide,
            terminal::DisableLineWrap
        )
    {
        restore_terminal_modes(ActiveModes {
            mouse: MouseCapture::Off,
            screen: modes.screen,
            paste: BracketedPaste::Off,
        });
        return Err(err);
    }
    if let Err(err) = write_mouse_mode(modes.mouse, ENABLE_CLICK_WHEEL_CAPTURE) {
        restore_terminal_modes(ActiveModes {
            mouse: modes.mouse,
            screen: modes.screen,
            paste: BracketedPaste::Off,
        });
        return Err(err);
    }
    if let Err(err) = write_paste_mode(modes.paste, true) {
        restore_terminal_modes(modes);
        return Err(err);
    }
    Ok(())
}

fn write_mouse_mode(mouse: MouseCapture, sequence: &str) -> io::Result<()> {
    match mouse {
        MouseCapture::Off => Ok(()),
        MouseCapture::Stdout => execute!(io::stdout(), Print(sequence)),
    }
}

fn write_paste_mode(paste: BracketedPaste, enable: bool) -> io::Result<()> {
    match (paste, enable) {
        (BracketedPaste::Off, _) => Ok(()),
        (BracketedPaste::On, true) => execute!(io::stdout(), EnableBracketedPaste),
        (BracketedPaste::On, false) => execute!(io::stdout(), DisableBracketedPaste),
    }
}

fn restore_terminal(modes: ActiveModes) {
    restore_terminal_modes(modes);
    end_log_capture_flush();
}

fn restore_terminal_modes(modes: ActiveModes) {
    let _ = restore_terminal_modes_checked(modes);
}

fn restore_terminal_modes_checked(modes: ActiveModes) -> io::Result<()> {
    let mut first_err = None;
    let mut record = |res: io::Result<()>| {
        if let Err(err) = res
            && first_err.is_none()
        {
            first_err = Some(err);
        }
    };
    record(write_paste_mode(modes.paste, false));
    record(write_mouse_mode(modes.mouse, DISABLE_CLICK_WHEEL_CAPTURE));
    if modes.screen == Screen::Alternate {
        record(execute!(
            io::stdout(),
            terminal::EnableLineWrap,
            cursor::Show,
            terminal::LeaveAlternateScreen
        ));
    }
    record(terminal::disable_raw_mode());
    first_err.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests;
