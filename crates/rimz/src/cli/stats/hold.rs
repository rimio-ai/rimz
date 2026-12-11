use super::dashboard::{Dashboard, TabAssists, TabHit};
use super::panel::{PanelGlyphs, resolve_panel_glyphs};
use super::*;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

pub(super) struct RefreshWorker {
    pub(super) requests: mpsc::SyncSender<()>,
    pub(super) results: mpsc::Receiver<Result<Stats>>,
}

impl RefreshWorker {
    pub(super) fn new(load: impl Fn() -> Result<Stats> + Send + 'static) -> Result<Self> {
        let (requests, rx) = mpsc::sync_channel(1);
        let (tx, results) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("rimz-stats-refresh".to_owned())
            .spawn(move || {
                for () in rx {
                    if tx.send(refresh_result(&load)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { requests, results })
    }
}

pub(super) fn run_refresh(dollars: bool, hold: bool, active: Window) -> Result<()> {
    if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        anyhow::bail!("`rimz stats --refresh` needs a terminal; use `rimz stats` for one snapshot");
    }
    install_reload_signal()?;
    let glyphs = resolve_panel_glyphs(&super::super::machine_config().theme);
    let paths = RuntimePaths::shared();
    ensure_shared_runtime(&paths)?;
    // The alternate screen keeps this live dashboard full-screen and out of
    // mux scrollback. Raw mode turns keypresses and mouse reports into
    // typed events that the loop drains instead of echoing them.
    let _input = TerminalModeGuard::enable(MouseCapture::Stdout, Screen::Alternate)?;
    let mut state = HeldStats::new(dollars, glyphs, hold, active, &logs_dir());
    let worker = RefreshWorker::new(move || load_or_refresh_stats_via_service(&paths))?;
    loop {
        worker
            .requests
            .send(())
            .map_err(|_| anyhow!("stats refresh worker exited"))?;
        match hold_cycle(&mut state, &worker.results)? {
            CycleExit::Refresh => {}
            CycleExit::Reload => {
                if let Some(target) = rimz::reload::current_reexec_target() {
                    let error = rimz::reload::exec_current_args(&target);
                    return Err(anyhow!(
                        "failed to reload stats: re-exec {} failed: {error}",
                        target.display()
                    ));
                }
            }
            CycleExit::Quit => return Ok(()),
        }
    }
}

pub(super) fn reload_flag() -> &'static Arc<AtomicBool> {
    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    FLAG.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

/// Register SIGUSR1 -> reload flag so `rimz reload` can drive the same in-place
/// re-exec the `r` key runs. Registering replaces the default-terminate
/// disposition, so the dashboard catches the signal instead of dying.
#[cfg(unix)]
pub(super) fn install_reload_signal() -> std::io::Result<()> {
    use signal_hook::consts::signal::SIGUSR1;

    signal_hook::flag::register(SIGUSR1, reload_flag().clone()).map(|_| ())
}

#[cfg(not(unix))]
pub(super) fn install_reload_signal() -> std::io::Result<()> {
    Ok(())
}

/// Read-and-clear the reload request. Clearing on consume keeps a SIGUSR1 that
/// lands when no re-exec target resolves from latching into a busy loop.
pub(super) fn take_reload_request() -> bool {
    consume_reload_flag(reload_flag())
}

pub(super) fn consume_reload_flag(flag: &AtomicBool) -> bool {
    flag.swap(false, Ordering::SeqCst)
}

pub(super) enum CycleExit {
    Refresh,
    Reload,
    Quit,
}

pub(super) fn refresh_result(load: impl FnOnce() -> Result<Stats>) -> Result<Stats> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(load)).unwrap_or_else(|payload| {
        Err(anyhow!(
            "stats refresh panicked: {}",
            panic_payload_message(payload.as_ref())
        ))
    })
}

pub(super) fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

pub(super) struct HeldStats {
    current: Option<Stats>,
    refresh_failure: Option<String>,
    active: Window,
    dollars: bool,
    glyphs: PanelGlyphs,
    hold: bool,
    // At most one span for each of the four tabs in the last painted rail.
    tab_hits: Vec<TabHit>,
    assist_log: rimz::harness::assist_log::HeldAssistLog,
    assists: Option<TabAssists>,
}

impl HeldStats {
    pub(super) fn paint_frame(
        &mut self,
        text: &[u8],
        tab_hits: Vec<TabHit>,
        w: &mut impl Write,
    ) -> Result<()> {
        let choice = anstream::AutoStream::choice(&std::io::stdout());
        let mut output = anstream::AutoStream::new(Vec::new(), choice);
        output.write_all(text)?;
        let mut output = output.into_inner();
        while output.last() == Some(&b'\n') {
            output.pop();
        }
        rimz::tui::replace_frame(w, &output)?;
        self.tab_hits = tab_hits;
        Ok(())
    }

    pub(super) fn apply_mouse(
        &mut self,
        mouse: MouseEvent,
        w: &mut impl Write,
    ) -> Result<KeyOutcome> {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return Ok(KeyOutcome::Ignore);
        }
        let outcome = self
            .tab_hits
            .iter()
            .find(|hit| {
                hit.row == usize::from(mouse.row)
                    && hit.columns.contains(&usize::from(mouse.column))
            })
            .map_or(KeyOutcome::Ignore, |hit| {
                KeyOutcome::SelectWindow(hit.window)
            });
        self.apply_outcome(outcome, w)
    }

    pub(super) fn new(
        dollars: bool,
        glyphs: PanelGlyphs,
        hold: bool,
        active: Window,
        assist_root: &Path,
    ) -> Self {
        Self {
            current: None,
            refresh_failure: None,
            active,
            dollars,
            glyphs,
            hold,
            tab_hits: Vec::new(),
            assist_log: rimz::harness::assist_log::HeldAssistLog::new(assist_root),
            assists: None,
        }
    }

    pub(super) fn accept_refresh(
        &mut self,
        result: Result<Stats>,
        w: &mut impl Write,
    ) -> Result<()> {
        if self.assist_log.refresh() {
            self.assists = None;
        }
        match result {
            Ok(stats) => {
                self.refresh_failure = None;
                self.current = Some(stats);
                self.repaint(w)?;
            }
            Err(error) => {
                if self.refresh_failure.is_some() {
                    tracing::debug!(
                        error = %error,
                        "stats refresh still failing; holding the current frame"
                    );
                } else {
                    tracing::warn!(
                        error = %error,
                        "stats refresh failed; holding the current frame"
                    );
                }
                self.refresh_failure = Some(error.to_string());
                self.repaint(w)?;
            }
        }
        Ok(())
    }

    pub(super) fn has_frame(&self) -> bool {
        self.current.is_some()
    }

    #[cfg(test)]
    pub(super) fn has_refresh_failure(&self) -> bool {
        self.refresh_failure.is_some()
    }

    pub(super) fn apply_key(&mut self, key: KeyEvent, w: &mut impl Write) -> Result<KeyOutcome> {
        self.apply_outcome(key_outcome(key, self.hold), w)
    }

    fn apply_outcome(&mut self, outcome: KeyOutcome, w: &mut impl Write) -> Result<KeyOutcome> {
        match outcome {
            KeyOutcome::NextWindow => {
                self.active = self.active.next();
                self.repaint(w)?;
            }
            KeyOutcome::PrevWindow => {
                self.active = self.active.prev();
                self.repaint(w)?;
            }
            KeyOutcome::EarlierWindow => {
                if self.active != Window::Today {
                    self.active = self.active.prev();
                }
                self.repaint(w)?;
            }
            KeyOutcome::LaterWindow => {
                if self.active != Window::Year {
                    self.active = self.active.next();
                }
                self.repaint(w)?;
            }
            KeyOutcome::SelectWindow(window) => {
                self.active = window;
                self.repaint(w)?;
            }
            KeyOutcome::Reload | KeyOutcome::Quit | KeyOutcome::Ignore => {}
        }
        Ok(outcome)
    }

    #[cfg(test)]
    pub(super) fn active(&self) -> Window {
        self.active
    }

    pub(super) fn repaint(&mut self, w: &mut impl Write) -> Result<()> {
        let stdout = std::io::stdout();
        let choice = anstream::AutoStream::choice(&stdout);
        match (self.current.as_ref(), self.refresh_failure.as_deref()) {
            (Some(stats), _) => {
                let now = Timestamp::now();
                let starts = TabAssists::window_starts(now, &stats.timezone);
                if self
                    .assists
                    .as_ref()
                    .is_some_and(|cached| cached.starts != starts)
                {
                    self.assists = None;
                }
                let assists = self.assists.get_or_insert_with(|| {
                    TabAssists::from_records(self.assist_log.records(), starts)
                });
                let dashboard = Dashboard {
                    stats,
                    assists,
                    today: stats.today_day(now.as_second().max(0) as u64),
                    dollars: self.dollars,
                    glyphs: &self.glyphs,
                    hold: self.hold,
                    color: choice != anstream::ColorChoice::Never,
                };
                let cols = render::terminal_columns(80);
                let rows = stdout.is_terminal().then(|| render::terminal_rows(24));
                let frame = dashboard.frame(self.active, cols, rows);
                self.paint_frame(frame.text.as_bytes(), frame.tab_hits, w)
            }
            (None, Some(error)) => {
                let mut text = Vec::new();
                panel::render_unavailable(&mut text, error, "\n")?;
                self.paint_frame(&text, Vec::new(), w)
            }
            (None, None) => Ok(()),
        }
    }
}

pub(super) fn hold_cycle(
    state: &mut HeldStats,
    rx: &mpsc::Receiver<Result<Stats>>,
) -> Result<CycleExit> {
    let mut deadline = Instant::now() + REFRESH_INTERVAL;
    let mut refresh_finished = false;
    loop {
        if take_reload_request() {
            return Ok(CycleExit::Reload);
        }
        match rx.try_recv() {
            Ok(result) => {
                state.accept_refresh(result, &mut std::io::stdout().lock())?;
                refresh_finished = true;
                deadline = deadline_after_refresh(deadline, Instant::now(), state.has_frame());
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(anyhow!("stats refresh worker exited"));
            }
        }
        let now = Instant::now();
        if now >= deadline && refresh_finished {
            return Ok(CycleExit::Refresh);
        }
        let timeout = if now >= deadline {
            REFRESH_POLL_TICK
        } else {
            (deadline - now).min(REFRESH_POLL_TICK)
        };
        match event::poll(timeout) {
            Ok(true) => match event::read() {
                Ok(Event::Resize(_, _)) => {
                    state.repaint(&mut std::io::stdout().lock())?;
                }
                Ok(Event::Mouse(mouse)) => {
                    state.apply_mouse(mouse, &mut std::io::stdout().lock())?;
                }
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    match state.apply_key(key, &mut std::io::stdout().lock())? {
                        KeyOutcome::Reload => return Ok(CycleExit::Reload),
                        KeyOutcome::Quit => return Ok(CycleExit::Quit),
                        KeyOutcome::NextWindow
                        | KeyOutcome::PrevWindow
                        | KeyOutcome::EarlierWindow
                        | KeyOutcome::LaterWindow
                        | KeyOutcome::SelectWindow(_) => {}
                        KeyOutcome::Ignore => {}
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    if take_reload_request() {
                        return Ok(CycleExit::Reload);
                    }
                    return Ok(CycleExit::Quit);
                }
            },
            Ok(false) => {}
            Err(_) => {
                if take_reload_request() {
                    return Ok(CycleExit::Reload);
                }
                return Ok(CycleExit::Quit);
            }
        }
    }
}

pub(super) fn deadline_after_refresh(current: Instant, now: Instant, has_frame: bool) -> Instant {
    if has_frame {
        current
    } else {
        now + EMPTY_REFRESH_RETRY
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyOutcome {
    Reload,
    Quit,
    NextWindow,
    PrevWindow,
    EarlierWindow,
    LaterWindow,
    SelectWindow(Window),
    Ignore,
}

pub(super) fn key_outcome(key: KeyEvent, hold: bool) -> KeyOutcome {
    match key.code {
        KeyCode::Char('q') if !hold => KeyOutcome::Quit,
        KeyCode::Tab => KeyOutcome::NextWindow,
        KeyCode::BackTab => KeyOutcome::PrevWindow,
        KeyCode::Left | KeyCode::Char('h') => KeyOutcome::EarlierWindow,
        KeyCode::Right | KeyCode::Char('l') => KeyOutcome::LaterWindow,
        KeyCode::Char('t' | 'T') => KeyOutcome::SelectWindow(Window::Today),
        KeyCode::Char('w' | 'W') => KeyOutcome::SelectWindow(Window::Week),
        KeyCode::Char('m' | 'M') => KeyOutcome::SelectWindow(Window::Month),
        KeyCode::Char('y' | 'Y') => KeyOutcome::SelectWindow(Window::Year),
        KeyCode::Char('r') | KeyCode::Char('R') => KeyOutcome::Reload,
        KeyCode::Char('c') | KeyCode::Char('C') => {
            if key.modifiers.contains(KeyModifiers::CONTROL) && !hold {
                KeyOutcome::Quit
            } else {
                KeyOutcome::Ignore
            }
        }
        _ => KeyOutcome::Ignore,
    }
}

pub(super) fn load_cold_stats_with_spinner(paths: &RuntimePaths) -> Result<Stats> {
    let spinner = Spinner::delayed(
        progress_line(SpendProgress {
            finished_files: 0,
            total_files: 0,
        }),
        SPINNER_MIN_AGE,
    );
    let mut progress = |progress| spinner.set(progress_line(progress));
    load_direct_stats_with_progress(paths, &mut progress)
}

pub(super) fn should_animate_cold_stats(human: bool, stdout_tty: bool, stderr_tty: bool) -> bool {
    human && stdout_tty && stderr_tty
}

pub(super) fn progress_line(progress: SpendProgress) -> String {
    let total = progress.total_files;
    let done = progress.finished_files.min(total);
    let plural = if total == 1 { "" } else { "s" };
    let count_width = total.max(1).to_string().len();
    let bar = progress_bar(done, total);
    format!("Reading session file{plural} [{bar}] {done:>count_width$}/{total}")
}

pub(super) fn progress_bar(done: usize, total: usize) -> String {
    let filled = done
        .saturating_mul(PROGRESS_BAR_WIDTH)
        .checked_div(total)
        .unwrap_or(0)
        .min(PROGRESS_BAR_WIDTH);
    let mut bar = String::with_capacity(PROGRESS_BAR_WIDTH);
    bar.extend(std::iter::repeat_n('█', filled));
    bar.extend(std::iter::repeat_n('░', PROGRESS_BAR_WIDTH - filled));
    bar
}

// ── The grid ───────────────────────────────────────────────────────────────────
