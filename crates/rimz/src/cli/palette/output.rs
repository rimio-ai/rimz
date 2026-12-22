use std::collections::VecDeque;
use std::io;
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use rimz::proc::stream::{EndKind, StreamChild, StreamOutput};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::cli::catalog::{CatalogEntry, classify::match_known_path};
use crate::cli::spinner::{SPINNER_FRAMES, SPINNER_TICK, format_elapsed};

use super::actions::CardActionsState;
use super::command_form::is_session_name_arg;
use super::model::{Notice, NoticeTone, PaletteState, extract_error_line};
use super::mouse::{BreadcrumbHit, BreadcrumbTarget, FrameHits};
use super::ui::{
    PaletteTheme, ScrollState, put_char, put_scrolled_text, put_str, put_truncated,
    render_query_breadcrumb, render_scroll_gutter,
};

pub(super) const ACT_RUNNING_SHOW_AFTER: Duration = Duration::from_millis(150);
pub(super) const OUTPUT_RUNNING_SHOW_AFTER: Duration = Duration::from_millis(150);
const HORIZ_SCROLL_STEP: usize = 8;
const CANCEL_DRAIN_WAIT: Duration = Duration::from_millis(200);
const CANCEL_DRAIN_POLL: Duration = Duration::from_millis(10);
const LARGE_OUTPUT_WIDTH: u16 = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutputOrigin {
    Commands {
        entry: Option<&'static CatalogEntry>,
        form_args: Vec<String>,
    },
    Keys,
    CardActions(Box<CardActionsState>),
}

impl OutputOrigin {
    pub(super) fn can_open_form(&self) -> bool {
        match self {
            Self::Commands { entry, .. } => {
                entry.is_some_and(|e| e.args.iter().any(|arg| !is_session_name_arg(arg)))
            }
            Self::Keys | Self::CardActions(_) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutputStatus {
    Running {
        elapsed: Duration,
        frame: usize,
    },
    Exited {
        code: Option<i32>,
        elapsed: Duration,
    },
    CouldNotStart {
        error: String,
    },
    Static,
}

impl OutputStatus {
    pub(super) const fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub(super) const fn is_static(&self) -> bool {
        matches!(self, Self::Static)
    }

    pub(super) const fn is_exited(&self) -> bool {
        !self.is_running() && !self.is_static()
    }

    pub(super) const fn is_failed(&self) -> bool {
        matches!(self, Self::Exited { code, .. } if !matches!(code, Some(0)))
            || matches!(self, Self::CouldNotStart { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FindMatch {
    pub(super) line_idx: usize,
    pub(super) char_start: usize,
    pub(super) char_end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OutputViewState {
    pub(super) origin: OutputOrigin,
    pub(super) command_path: String,
    pub(super) args: Vec<String>,
    pub(super) records_history: bool,
    pub(super) stream_follow_default: bool,
    pub(super) lines: VecDeque<String>,
    pub(super) dropped_lines: u64,
    pub(super) status: OutputStatus,
    pub(super) canceling: bool,
    pub(super) wrap: bool,
    pub(super) follow: bool,
    pub(super) scroll: ScrollState,
    pub(super) horiz_scroll: usize,
    pub(super) find_active: bool,
    pub(super) find_query: String,
    pub(super) last_find_query: String,
    pub(super) matches: Vec<FindMatch>,
    pub(super) current_match: usize,
    pub(super) last_viewport_width: usize,
    pub(super) last_viewport_height: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutputKeyAction {
    Continue,
    ClosePalette,
    CancelRunning,
    Rerun,
    Back,
    OpenForm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VisualSlice {
    char_start: usize,
    char_end: usize,
    is_continuation: bool,
}

impl OutputViewState {
    pub(super) fn starting(
        origin: OutputOrigin,
        command_path: String,
        args: Vec<String>,
        records_history: bool,
        stream_follow_default: bool,
    ) -> Self {
        Self {
            origin,
            command_path,
            args,
            records_history,
            stream_follow_default,
            lines: VecDeque::new(),
            dropped_lines: 0,
            status: OutputStatus::Running {
                elapsed: Duration::ZERO,
                frame: 0,
            },
            canceling: false,
            wrap: true,
            follow: stream_follow_default,
            scroll: ScrollState::default(),
            horiz_scroll: 0,
            find_active: false,
            find_query: String::new(),
            last_find_query: String::new(),
            matches: Vec::new(),
            current_match: 0,
            last_viewport_width: 98,
            last_viewport_height: 20,
        }
    }

    pub(super) fn static_text(
        origin: OutputOrigin,
        command_path: String,
        lines: Vec<String>,
    ) -> Self {
        let mut view = Self::starting(origin, command_path, Vec::new(), false, false);
        view.lines = lines
            .iter()
            .map(|line| sanitize_output_line(line))
            .collect();
        view.status = OutputStatus::Static;
        view
    }

    pub(super) fn can_open_form(&self) -> bool {
        self.origin.can_open_form()
    }

    pub(super) fn start_error_notice(&self) -> Option<Notice> {
        match &self.status {
            OutputStatus::CouldNotStart { error } => Some(Notice {
                tone: NoticeTone::Alarm,
                text: format!("could not start: {error}"),
            }),
            _ => None,
        }
    }

    pub(super) fn restart(&mut self) {
        self.lines.clear();
        self.dropped_lines = 0;
        self.status = OutputStatus::Running {
            elapsed: Duration::ZERO,
            frame: 0,
        };
        self.canceling = false;
        self.follow = self.stream_follow_default;
        self.scroll = ScrollState::default();
        self.horiz_scroll = 0;
        self.matches.clear();
        self.current_match = 0;
    }

    pub(super) fn set_start_error(&mut self, error: String) {
        self.status = OutputStatus::CouldNotStart { error };
    }

    pub(super) fn handle_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> OutputKeyAction {
        if modifiers.contains(KeyModifiers::CONTROL) && matches!(code, KeyCode::Char('c' | 'C')) {
            return OutputKeyAction::ClosePalette;
        }
        if self.find_active {
            return self.handle_find_key(code, modifiers);
        }
        self.handle_reading_key(code, modifiers, page_size)
    }

    pub(super) fn clear_find(&mut self) -> bool {
        if !self.find_active {
            return false;
        }
        if !self.find_query.is_empty() {
            self.last_find_query = std::mem::take(&mut self.find_query);
        }
        self.find_active = false;
        self.matches.clear();
        self.current_match = 0;
        true
    }

    fn handle_find_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> OutputKeyAction {
        match code {
            KeyCode::Esc => {
                self.clear_find();
                OutputKeyAction::Continue
            }
            KeyCode::Enter => {
                if !self.matches.is_empty() {
                    self.current_match = (self.current_match + 1) % self.matches.len();
                    self.follow = false;
                    self.scroll_to_current_match();
                }
                OutputKeyAction::Continue
            }
            KeyCode::Backspace => {
                if modifiers.contains(KeyModifiers::CONTROL)
                    || modifiers.contains(KeyModifiers::ALT)
                {
                    pop_word(&mut self.find_query);
                } else {
                    self.find_query.pop();
                }
                self.on_find_query_changed();
                OutputKeyAction::Continue
            }
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.find_query.clear();
                self.on_find_query_changed();
                OutputKeyAction::Continue
            }
            KeyCode::Char('w') if modifiers.contains(KeyModifiers::CONTROL) => {
                pop_word(&mut self.find_query);
                self.on_find_query_changed();
                OutputKeyAction::Continue
            }
            KeyCode::Char(ch)
                if !modifiers.contains(KeyModifiers::CONTROL)
                    && !modifiers.contains(KeyModifiers::ALT) =>
            {
                self.find_query.push(ch);
                self.on_find_query_changed();
                OutputKeyAction::Continue
            }
            _ => OutputKeyAction::Continue,
        }
    }

    fn handle_reading_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> OutputKeyAction {
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        let alt = modifiers.contains(KeyModifiers::ALT);
        let step_page = page_size.max(1);
        match code {
            KeyCode::Esc => {
                if self.status.is_running() {
                    if self.canceling {
                        return OutputKeyAction::Continue;
                    }
                    self.canceling = true;
                    return OutputKeyAction::CancelRunning;
                }
                OutputKeyAction::Back
            }
            KeyCode::Enter => {
                if self.status.is_exited() {
                    OutputKeyAction::Rerun
                } else {
                    OutputKeyAction::Continue
                }
            }
            KeyCode::Tab => {
                if self.status.is_exited() && self.can_open_form() {
                    OutputKeyAction::OpenForm
                } else {
                    OutputKeyAction::Continue
                }
            }
            KeyCode::Char('/') if !ctrl && !alt => {
                self.find_active = true;
                self.find_query.clear();
                self.matches.clear();
                self.current_match = 0;
                OutputKeyAction::Continue
            }
            KeyCode::Char('w') if !ctrl && !alt => {
                self.wrap = !self.wrap;
                if self.wrap {
                    self.horiz_scroll = 0;
                }
                if self.follow {
                    self.scroll_to_bottom(self.viewport_height(step_page));
                } else {
                    self.clamp_scroll(self.viewport_height(step_page));
                }
                OutputKeyAction::Continue
            }
            KeyCode::Char('n') if !ctrl && !alt => {
                self.step_match(true);
                OutputKeyAction::Continue
            }
            KeyCode::Char('N') if !ctrl && !alt => {
                self.step_match(false);
                OutputKeyAction::Continue
            }
            KeyCode::Down => {
                self.scroll_down(1, step_page);
                OutputKeyAction::Continue
            }
            KeyCode::Char('j') if !alt => {
                self.scroll_down(1, step_page);
                OutputKeyAction::Continue
            }
            KeyCode::Char('n') if ctrl => {
                self.scroll_down(1, step_page);
                OutputKeyAction::Continue
            }
            KeyCode::Up => {
                self.scroll_up(1);
                OutputKeyAction::Continue
            }
            KeyCode::Char('k') if !alt => {
                self.scroll_up(1);
                OutputKeyAction::Continue
            }
            KeyCode::Char('p') if ctrl => {
                self.scroll_up(1);
                OutputKeyAction::Continue
            }
            KeyCode::PageDown => {
                self.scroll_down(step_page, step_page);
                OutputKeyAction::Continue
            }
            KeyCode::Char(' ') if !ctrl && !alt => {
                self.scroll_down(step_page, step_page);
                OutputKeyAction::Continue
            }
            KeyCode::PageUp => {
                self.scroll_up(step_page);
                OutputKeyAction::Continue
            }
            KeyCode::Char('b') if !ctrl && !alt => {
                self.scroll_up(step_page);
                OutputKeyAction::Continue
            }
            KeyCode::Home => {
                self.follow = false;
                self.scroll.offset = 0;
                OutputKeyAction::Continue
            }
            KeyCode::Char('g') if !ctrl && !alt => {
                self.follow = false;
                self.scroll.offset = 0;
                OutputKeyAction::Continue
            }
            KeyCode::End => {
                self.scroll_to_bottom(self.viewport_height(step_page));
                if self.status.is_running() {
                    self.follow = true;
                }
                OutputKeyAction::Continue
            }
            KeyCode::Char('G') if !ctrl && !alt => {
                self.scroll_to_bottom(self.viewport_height(step_page));
                if self.status.is_running() {
                    self.follow = true;
                }
                OutputKeyAction::Continue
            }
            KeyCode::Right if !self.wrap => {
                let max = self.max_horiz_scroll();
                self.horiz_scroll = self.horiz_scroll.saturating_add(HORIZ_SCROLL_STEP).min(max);
                OutputKeyAction::Continue
            }
            KeyCode::Char('l') if !ctrl && !alt && !self.wrap => {
                let max = self.max_horiz_scroll();
                self.horiz_scroll = self.horiz_scroll.saturating_add(HORIZ_SCROLL_STEP).min(max);
                OutputKeyAction::Continue
            }
            KeyCode::Left if !self.wrap => {
                self.horiz_scroll = self.horiz_scroll.saturating_sub(HORIZ_SCROLL_STEP);
                OutputKeyAction::Continue
            }
            KeyCode::Char('h') if !ctrl && !alt && !self.wrap => {
                self.horiz_scroll = self.horiz_scroll.saturating_sub(HORIZ_SCROLL_STEP);
                OutputKeyAction::Continue
            }
            _ => OutputKeyAction::Continue,
        }
    }

    pub(super) fn handle_paste(&mut self, raw: &str) {
        if !self.find_active {
            return;
        }
        let cleaned: String = raw
            .chars()
            .filter(|ch| !ch.is_control() && *ch != '\n' && *ch != '\r')
            .collect();
        if cleaned.is_empty() {
            return;
        }
        self.find_query.push_str(&cleaned);
        self.on_find_query_changed();
    }

    #[cfg(test)]
    pub(super) fn set_lines_for_test(&mut self, lines: Vec<String>, dropped_lines: u64) {
        self.lines = lines.into();
        self.dropped_lines = dropped_lines;
        self.recompute_matches();
    }

    pub(super) fn recompute_matches(&mut self) {
        let query = self.active_find_query();
        if query.is_empty() {
            self.matches.clear();
            self.current_match = 0;
            return;
        }
        let query_owned = query.to_owned();
        self.matches = find_matches(&self.lines, &query_owned);
        if self.matches.is_empty() {
            self.current_match = 0;
        } else if self.current_match >= self.matches.len() {
            self.current_match = self.matches.len() - 1;
        }
    }

    fn active_find_query(&self) -> &str {
        if self.find_active {
            self.find_query.as_str()
        } else if !self.matches.is_empty() {
            self.last_find_query.as_str()
        } else {
            ""
        }
    }

    fn on_find_query_changed(&mut self) {
        if !self.find_query.is_empty() {
            self.last_find_query = self.find_query.clone();
        }
        self.matches = find_matches(&self.lines, &self.find_query);
        self.current_match = 0;
        if !self.matches.is_empty() {
            self.follow = false;
            self.scroll_to_current_match();
        }
    }

    fn step_match(&mut self, forward: bool) {
        if self.matches.is_empty() {
            if self.last_find_query.is_empty() {
                return;
            }
            self.matches = find_matches(&self.lines, &self.last_find_query);
            if self.matches.is_empty() {
                self.current_match = 0;
                return;
            }
            self.current_match = if forward { 0 } else { self.matches.len() - 1 };
        } else {
            let len = self.matches.len();
            self.current_match = if forward {
                (self.current_match + 1) % len
            } else {
                (self.current_match + len - 1) % len
            };
        }
        self.follow = false;
        self.scroll_to_current_match();
    }

    fn text_width(&self) -> usize {
        self.last_viewport_width.max(1)
    }

    fn viewport_height(&self, fallback: usize) -> usize {
        if self.last_viewport_height > 0 {
            self.last_viewport_height
        } else {
            fallback.max(1)
        }
    }

    fn dropped_prefix_rows(&self) -> usize {
        usize::from(self.dropped_lines > 0)
    }

    fn total_visual_rows(&self, text_width: usize) -> usize {
        let prefix = self.dropped_prefix_rows();
        if !self.wrap {
            return prefix + self.lines.len();
        }
        let width = text_width.max(1);
        prefix
            + self
                .lines
                .iter()
                .map(|line| wrapped_row_count(line, width))
                .sum::<usize>()
    }

    fn scroll_up(&mut self, amount: usize) {
        self.follow = false;
        self.scroll.offset = self.scroll.offset.saturating_sub(amount);
    }

    fn scroll_down(&mut self, amount: usize, fallback_height: usize) {
        let vh = self.viewport_height(fallback_height);
        let total = self.total_visual_rows(self.text_width());
        let max_offset = total.saturating_sub(vh);
        self.scroll.offset = self.scroll.offset.saturating_add(amount).min(max_offset);
    }

    pub(super) fn wheel_scroll_up(&mut self, amount: usize, fallback_height: usize) -> bool {
        let prev_offset = self.scroll.offset;
        let prev_follow = self.follow;
        if self.follow {
            self.scroll_to_bottom(self.viewport_height(fallback_height));
        }
        self.scroll_up(amount);
        self.scroll.offset != prev_offset
            || (self.status.is_running() && self.follow != prev_follow)
    }

    pub(super) fn wheel_scroll_down(&mut self, amount: usize, fallback_height: usize) -> bool {
        let prev_offset = self.scroll.offset;
        let prev_follow = self.follow;
        let vh = self.viewport_height(fallback_height);
        let total = self.total_visual_rows(self.text_width());
        let max_offset = total.saturating_sub(vh);
        self.scroll.offset = self.scroll.offset.saturating_add(amount).min(max_offset);
        if self.status.is_running() && self.scroll.offset >= max_offset {
            self.follow = true;
        }
        self.scroll.offset != prev_offset
            || (self.status.is_running() && self.follow != prev_follow)
    }

    pub(super) fn wheel_scroll_horiz(&mut self, right: bool) -> bool {
        if self.wrap {
            return false;
        }
        let prev = self.horiz_scroll;
        if right {
            let max = self.max_horiz_scroll();
            self.horiz_scroll = self.horiz_scroll.saturating_add(HORIZ_SCROLL_STEP).min(max);
        } else {
            self.horiz_scroll = self.horiz_scroll.saturating_sub(HORIZ_SCROLL_STEP);
        }
        self.horiz_scroll != prev
    }

    fn scroll_to_bottom(&mut self, viewport_height: usize) {
        let total = self.total_visual_rows(self.text_width());
        self.scroll.offset = total.saturating_sub(viewport_height.max(1));
    }

    fn clamp_scroll(&mut self, viewport_height: usize) {
        let total = self.total_visual_rows(self.text_width());
        let max_offset = total.saturating_sub(viewport_height.max(1));
        if self.scroll.offset > max_offset {
            self.scroll.offset = max_offset;
        }
    }

    fn max_horiz_scroll(&self) -> usize {
        let tw = self.text_width();
        self.lines
            .iter()
            .map(|line| UnicodeWidthStr::width(line.as_str()).saturating_sub(tw))
            .max()
            .unwrap_or(0)
    }

    fn scroll_to_current_match(&mut self) {
        let Some(matched) = self.matches.get(self.current_match).cloned() else {
            return;
        };
        let tw = self.text_width();
        let vh = self.last_viewport_height.max(1);
        let mut visual_row = self.dropped_prefix_rows();
        if self.wrap {
            for line in self.lines.iter().take(matched.line_idx) {
                visual_row += wrapped_row_count(line, tw);
            }
            if let Some(line) = self.lines.get(matched.line_idx) {
                let slices = wrap_output_line(line, tw);
                if let Some(pos) = slices
                    .iter()
                    .position(|s| matched.char_start < s.char_end || s.char_start == s.char_end)
                {
                    visual_row += pos;
                }
            }
        } else {
            visual_row += matched.line_idx;
            if let Some(line) = self.lines.get(matched.line_idx) {
                let (col_start, col_end) = match_display_cols(line, &matched);
                if col_start < self.horiz_scroll {
                    self.horiz_scroll = col_start.saturating_sub(4);
                } else if col_end > self.horiz_scroll + tw {
                    let target = col_end.saturating_sub(tw.saturating_sub(4));
                    self.horiz_scroll = target.min(self.max_horiz_scroll());
                }
            }
        }
        let total = self.total_visual_rows(tw);
        let max_offset = total.saturating_sub(vh);
        if visual_row < self.scroll.offset || visual_row >= self.scroll.offset + vh {
            self.scroll.offset = visual_row.saturating_sub(vh / 3).min(max_offset);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActRunningState {
    pub(super) display_command: String,
    pub(super) command_path: String,
    pub(super) elapsed: Duration,
    pub(super) frame: usize,
    pub(super) canceling: bool,
}

impl ActRunningState {
    pub(super) fn starting(display_command: String, command_path: String) -> Self {
        Self {
            display_command,
            command_path,
            elapsed: Duration::ZERO,
            frame: 0,
            canceling: false,
        }
    }

    pub(super) fn is_visible(&self) -> bool {
        self.canceling || self.elapsed >= ACT_RUNNING_SHOW_AFTER
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ActOutcome {
    Success,
    Failed { notice: String },
    Canceled { command_path: String, killed: bool },
}

impl ActOutcome {
    pub(super) fn from_end<'a>(
        end: EndKind,
        command_path: &str,
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        match end {
            EndKind::Exited(status) if status.success() => Self::Success,
            EndKind::Exited(status) => {
                let mut joined = String::new();
                for (idx, line) in lines.into_iter().enumerate() {
                    if idx > 0 {
                        joined.push('\n');
                    }
                    joined.push_str(line);
                }
                Self::Failed {
                    notice: format_act_failure_notice(command_path, status.code(), &joined),
                }
            }
            EndKind::Canceled => Self::Canceled {
                command_path: command_path.to_owned(),
                killed: false,
            },
            EndKind::Killed => Self::Canceled {
                command_path: command_path.to_owned(),
                killed: true,
            },
        }
    }

    pub(super) fn into_notice(self, command_path: &str) -> Notice {
        match self {
            Self::Success => Notice {
                tone: NoticeTone::Muted,
                text: format!("{command_path} finished before esc could cancel it"),
            },
            Self::Failed { notice } => Notice {
                tone: NoticeTone::Alarm,
                text: notice,
            },
            Self::Canceled {
                command_path,
                killed,
            } => {
                let verb = if killed { "killed" } else { "canceled" };
                Notice {
                    tone: NoticeTone::Muted,
                    text: format!("{verb} {command_path}"),
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ActPoll {
    Running {
        elapsed: Duration,
        frame: usize,
        canceling: bool,
    },
    Done(ActOutcome),
}

pub(super) struct RunningOutput {
    child: StreamChild,
    last_revision: u64,
    seen_total: u64,
}

impl RunningOutput {
    pub(super) fn spawn(command: Command) -> io::Result<Self> {
        let child = StreamChild::spawn(command)?;
        Ok(Self {
            child,
            last_revision: 0,
            seen_total: 0,
        })
    }

    pub(super) fn cancel(&self) {
        self.child.cancel();
    }

    pub(super) fn cancel_and_drain(self) {
        drain_canceled_child(self.child);
    }

    pub(super) fn poll_into(&mut self, view: &mut OutputViewState) -> (bool, Option<EndKind>) {
        let rev = self.child.revision();
        let out = self.child.output();
        poll_into_locked(
            &self.child,
            &mut self.last_revision,
            &mut self.seen_total,
            view,
            rev,
            out,
        )
    }

    #[cfg(test)]
    pub(super) fn poll_into_with_hook(
        &mut self,
        view: &mut OutputViewState,
        after_lock: impl FnOnce(&StreamChild),
    ) -> (bool, Option<EndKind>) {
        let rev = self.child.revision();
        let out = self.child.output();
        after_lock(&self.child);
        poll_into_locked(
            &self.child,
            &mut self.last_revision,
            &mut self.seen_total,
            view,
            rev,
            out,
        )
    }
}

fn poll_into_locked<'a>(
    child: &'a StreamChild,
    last_revision: &mut u64,
    seen_total: &mut u64,
    view: &mut OutputViewState,
    mut rev: u64,
    mut out: StreamOutput<'a>,
) -> (bool, Option<EndKind>) {
    let mut changed = false;
    let outcome = out.outcome();
    if outcome.is_some() {
        drop(out);
        out = child.output();
        rev = child.revision();
    }

    if rev != *last_revision || outcome.is_some() {
        if sync_output_lines(
            view,
            seen_total,
            out.dropped_lines(),
            out.len(),
            |idx| out.line(idx),
            sanitize_output_line,
        ) {
            changed = true;
        }
        *last_revision = rev;
    }

    if let Some(end) = outcome {
        view.status = OutputStatus::Exited {
            code: match end.kind {
                EndKind::Exited(status) => status.code(),
                EndKind::Canceled | EndKind::Killed => None,
            },
            elapsed: end.elapsed,
        };
        return (true, Some(end.kind));
    }

    let elapsed = out.elapsed();
    let frame = (elapsed.as_millis() / SPINNER_TICK.as_millis()) as usize;
    let (prev_visible, prev_secs, prev_frame) = match view.status {
        OutputStatus::Running {
            elapsed: prev_e,
            frame: prev_f,
        } => (
            view.canceling || prev_e >= OUTPUT_RUNNING_SHOW_AFTER,
            prev_e.as_secs(),
            prev_f % SPINNER_FRAMES.len(),
        ),
        _ => (false, 0, 0),
    };
    let now_visible = view.canceling || elapsed >= OUTPUT_RUNNING_SHOW_AFTER;
    if now_visible != prev_visible
        || (now_visible
            && (elapsed.as_secs() != prev_secs || frame % SPINNER_FRAMES.len() != prev_frame))
    {
        changed = true;
    }
    view.status = OutputStatus::Running { elapsed, frame };
    (changed, None)
}

pub(super) fn sync_output_lines<'a>(
    view: &mut OutputViewState,
    seen_total: &mut u64,
    current_dropped: u64,
    current_len: usize,
    line_at: impl Fn(usize) -> Option<&'a str>,
    mut sanitize: impl FnMut(&str) -> String,
) -> bool {
    let current_total = current_dropped.saturating_add(current_len as u64);
    let prev_dropped = view.dropped_lines;
    let prev_len = view.lines.len();
    let expected_total = prev_dropped.saturating_add(prev_len as u64);
    let text_width = view.text_width();
    let prev_prefix = usize::from(prev_dropped > 0);
    let next_prefix = usize::from(current_dropped > 0);

    let mut changed = false;
    let mut evicted_count = 0usize;

    if current_dropped >= prev_dropped
        && current_total >= *seen_total
        && *seen_total == expected_total
        && (current_dropped - prev_dropped) < prev_len as u64
    {
        let evict = (current_dropped - prev_dropped) as usize;
        let kept = prev_len - evict;
        if kept <= current_len {
            let mut dropped_visual_rows = 0usize;
            for _ in 0..evict {
                if let Some(evicted) = view.lines.pop_front() {
                    dropped_visual_rows += if view.wrap {
                        wrapped_row_count(&evicted, text_width)
                    } else {
                        1
                    };
                }
            }
            evicted_count = evict;
            if evict > 0 {
                view.dropped_lines = current_dropped;
                if !view.follow {
                    view.scroll.offset = view
                        .scroll
                        .offset
                        .saturating_add(next_prefix)
                        .saturating_sub(prev_prefix)
                        .saturating_sub(dropped_visual_rows);
                }
                changed = true;
            }
            let new_count = current_len - kept;
            if new_count > 0 {
                view.lines.reserve(new_count);
                for idx in kept..current_len {
                    if let Some(raw) = line_at(idx) {
                        view.lines.push_back(sanitize(raw));
                    }
                }
                changed = true;
            }
        } else {
            reset_output_lines(view, current_dropped, current_len, &line_at, &mut sanitize);
            changed = true;
        }
    } else if current_dropped == prev_dropped
        && current_total >= *seen_total
        && (current_total - *seen_total) as usize <= current_len
    {
        let new_count = (current_total - *seen_total) as usize;
        if new_count > 0 {
            let start = current_len - new_count;
            view.lines.reserve(new_count);
            for idx in start..current_len {
                if let Some(raw) = line_at(idx) {
                    view.lines.push_back(sanitize(raw));
                }
            }
            changed = true;
        }
    } else {
        reset_output_lines(view, current_dropped, current_len, &line_at, &mut sanitize);
        changed = true;
    }

    *seen_total = current_total;
    if changed && (view.find_active || !view.matches.is_empty()) {
        if evicted_count > 0 && !view.matches.is_empty() {
            let dropped_matches = view.matches.partition_point(|m| m.line_idx < evicted_count);
            view.current_match = view.current_match.saturating_sub(dropped_matches);
        }
        view.recompute_matches();
    }
    changed
}

fn reset_output_lines<'a>(
    view: &mut OutputViewState,
    current_dropped: u64,
    current_len: usize,
    line_at: &impl Fn(usize) -> Option<&'a str>,
    sanitize: &mut impl FnMut(&str) -> String,
) {
    let had_lines = !view.lines.is_empty() || view.dropped_lines > 0;
    view.lines.clear();
    view.lines.reserve(current_len);
    for idx in 0..current_len {
        if let Some(raw) = line_at(idx) {
            view.lines.push_back(sanitize(raw));
        }
    }
    view.dropped_lines = current_dropped;
    if !view.follow && had_lines {
        view.scroll.offset = 0;
    }
}

pub(super) struct RunningAct {
    child: StreamChild,
    command_path: String,
}

impl RunningAct {
    pub(super) fn spawn(command: Command, command_path: String) -> io::Result<Self> {
        let child = StreamChild::spawn(command)?;
        Ok(Self {
            child,
            command_path,
        })
    }

    pub(super) fn cancel(&self) {
        self.child.cancel();
    }

    pub(super) fn cancel_and_drain(self) {
        drain_canceled_child(self.child);
    }

    pub(super) fn poll(&self) -> ActPoll {
        let out = self.child.output();
        self.poll_locked(out)
    }

    #[cfg(test)]
    pub(super) fn poll_with_hook(&self, after_lock: impl FnOnce(&StreamChild)) -> ActPoll {
        let out = self.child.output();
        after_lock(&self.child);
        self.poll_locked(out)
    }

    fn poll_locked<'a>(&'a self, mut out: StreamOutput<'a>) -> ActPoll {
        if let Some(end) = out.outcome() {
            drop(out);
            out = self.child.output();
            let (head, tail) = out.as_slices();
            return ActPoll::Done(ActOutcome::from_end(
                end.kind,
                &self.command_path,
                head.iter().chain(tail.iter()).map(String::as_str),
            ));
        }
        let elapsed = out.elapsed();
        let frame = (elapsed.as_millis() / SPINNER_TICK.as_millis()) as usize;
        ActPoll::Running {
            elapsed,
            frame,
            canceling: out.is_canceling(),
        }
    }
}

fn drain_canceled_child(child: StreamChild) {
    child.cancel();
    let deadline = Instant::now() + CANCEL_DRAIN_WAIT;
    while Instant::now() < deadline {
        if child.output().outcome().is_some() {
            break;
        }
        thread::sleep(CANCEL_DRAIN_POLL);
    }
}

pub(super) fn command_path_for_args(args: &[String]) -> String {
    if let Some(path) = match_known_path(args) {
        return path.join(" ");
    }
    let mut tokens = Vec::new();
    for arg in args.iter().take(2) {
        if arg.starts_with('-') || arg.starts_with('@') || arg.starts_with('#') {
            break;
        }
        tokens.push(arg.as_str());
    }
    if tokens.is_empty() {
        args.first().cloned().unwrap_or_default()
    } else {
        tokens.join(" ")
    }
}

pub(super) fn format_act_failure_notice(
    command_path: &str,
    exit_code: Option<i32>,
    output_text: &str,
) -> String {
    let stripped = anstream::adapter::strip_str(output_text).to_string();
    let reason = extract_error_line(&stripped);
    match (reason, exit_code) {
        (Some(reason), Some(code)) => format!("{reason} · exit {code}"),
        (Some(reason), None) => reason,
        (None, Some(code)) => format!("{command_path} exited {code}"),
        (None, None) => format!("{command_path} terminated by signal"),
    }
}

pub(super) fn format_handoff_banner(
    cmd_display: &str,
    status: &io::Result<ExitStatus>,
) -> (String, String, String, bool) {
    let prefix = format!("── {cmd_display} ");
    let suffix = " · any key returns to the palette ──".to_owned();
    match status {
        Ok(exit) if exit.success() => (prefix, "exited 0".to_owned(), suffix, false),
        Ok(exit) => match exit.code() {
            Some(code) => (prefix, format!("exited {code}"), suffix, true),
            None => (prefix, "terminated by signal".to_owned(), suffix, true),
        },
        Err(err) => (prefix, format!("could not start: {err}"), suffix, true),
    }
}

pub(super) fn render_output_input(
    buf: &mut Buffer,
    area: Rect,
    view: &OutputViewState,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    if area.width < 4 || area.height == 0 {
        return;
    }
    let y = area.y;
    let right_spans = build_input_status_spans(view, area.width, theme);
    let right_w: usize = right_spans
        .iter()
        .map(|(text, _)| UnicodeWidthStr::width(text.as_str()))
        .sum();
    let right_edge = area.right().saturating_sub(1);
    let right_x = if right_w > 0 {
        right_edge.saturating_sub(right_w as u16).max(area.x + 1)
    } else {
        right_edge
    };
    if right_w > 0 {
        let mut rx = right_x;
        for (text, style) in &right_spans {
            rx = put_str(buf, rx, y, right_edge, text, *style);
        }
    }
    let left_limit = if right_w > 0 {
        right_x.saturating_sub(1)
    } else {
        right_edge
    };
    let (sigil, parent_label, actions_seg0) = match &view.origin {
        OutputOrigin::Commands { .. } => (">", view.command_path.clone(), None),
        OutputOrigin::Keys => ("?", view.command_path.clone(), None),
        OutputOrigin::CardActions(actions) => {
            let seg0 = actions.input_label();
            let label = format!("{seg0} › {}", view.command_path);
            ("", label, Some(seg0))
        }
    };
    let x = area.x + 1;
    let parent_span = if view.find_active {
        let avail = usize::from(left_limit.saturating_sub(x));
        let min_input = if avail >= 32 { 12 } else { 6 }.min(avail);
        let (after_crumb, parent_span) = render_query_breadcrumb(
            buf,
            x,
            y,
            left_limit,
            sigil,
            &parent_label,
            "find: ",
            min_input,
            theme,
        );
        let field_avail = usize::from(left_limit.saturating_sub(after_crumb));
        let text_budget = field_avail.saturating_sub(1);
        let scroll = PaletteState::clamp_scroll_for_text(&view.find_query, text_budget);
        let end_x = put_scrolled_text(
            buf,
            after_crumb,
            y,
            text_budget,
            &view.find_query,
            scroll,
            theme.body(),
        );
        if end_x < left_limit {
            put_char(buf, end_x, y, '█', theme.body());
        }
        parent_span
    } else {
        let (_, parent_span) = render_query_breadcrumb(
            buf,
            x,
            y,
            left_limit,
            sigil,
            &parent_label,
            "output",
            0,
            theme,
        );
        parent_span
    };

    if !view.status.is_running()
        && let Some(cols) = parent_span
    {
        let step_target = if view.find_active {
            BreadcrumbTarget::OutputClearFind
        } else {
            BreadcrumbTarget::OutputClose
        };
        if let Some(seg0) = actions_seg0 {
            let seg0_w = UnicodeWidthStr::width(seg0.as_str()) as u16;
            let span_len = cols.end.saturating_sub(cols.start);
            if span_len <= seg0_w {
                hits.breadcrumbs.push(BreadcrumbHit {
                    y,
                    columns: cols,
                    target: BreadcrumbTarget::OutputCloseToAgents,
                });
            } else {
                let seg0_end = cols.start + seg0_w;
                hits.breadcrumbs.push(BreadcrumbHit {
                    y,
                    columns: cols.start..seg0_end,
                    target: BreadcrumbTarget::OutputCloseToAgents,
                });
                let seg1_start = seg0_end + 3;
                if cols.end > seg1_start {
                    hits.breadcrumbs.push(BreadcrumbHit {
                        y,
                        columns: seg1_start..cols.end,
                        target: step_target,
                    });
                }
            }
        } else {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns: cols,
                target: step_target,
            });
        }
    }
}

fn build_input_status_spans(
    view: &OutputViewState,
    area_width: u16,
    theme: &PaletteTheme,
) -> Vec<(String, Style)> {
    if view.find_active {
        if view.find_query.is_empty() {
            return Vec::new();
        }
        let text = if view.matches.is_empty() {
            "no match".to_owned()
        } else {
            format!("{}/{}", view.current_match + 1, view.matches.len())
        };
        return vec![(text, theme.muted())];
    }

    let show_count = area_width >= LARGE_OUTPUT_WIDTH && !view.lines.is_empty();
    let count_prefix = if show_count {
        let count = view.lines.len();
        if count == 1 {
            Some("1 line  ".to_owned())
        } else {
            Some(format!("{} lines  ", format_commas(count as u64)))
        }
    } else {
        None
    };

    match &view.status {
        OutputStatus::Running { elapsed, frame } => {
            if !view.canceling && *elapsed < OUTPUT_RUNNING_SHOW_AFTER {
                return Vec::new();
            }
            let spinner = SPINNER_FRAMES[frame % SPINNER_FRAMES.len()];
            let label = if view.canceling {
                format!(" canceling · {}", format_elapsed(*elapsed))
            } else if view.follow {
                format!(" {} · following", format_elapsed(*elapsed))
            } else {
                format!(" {}", format_elapsed(*elapsed))
            };
            vec![
                (spinner.to_string(), theme.accent()),
                (label, theme.muted()),
            ]
        }
        OutputStatus::Exited {
            code: Some(0),
            elapsed,
        } => {
            let mut spans = Vec::new();
            if let Some(prefix) = count_prefix {
                spans.push((prefix, theme.muted()));
            }
            spans.push(("✓".to_owned(), theme.accent()));
            spans.push((
                format!(" exit 0 · {}", format_output_elapsed(*elapsed)),
                theme.muted(),
            ));
            spans
        }
        OutputStatus::Exited { code, elapsed } => {
            let mut spans = Vec::new();
            if let Some(prefix) = count_prefix {
                spans.push((prefix, theme.muted()));
            }
            let text = match code {
                Some(code) => format!("✗ exit {code} · {}", format_output_elapsed(*elapsed)),
                None => format!("✗ terminated · {}", format_output_elapsed(*elapsed)),
            };
            spans.push((text, theme.alarm()));
            spans
        }
        OutputStatus::CouldNotStart { .. } => {
            vec![("✗ could not start".to_owned(), theme.alarm())]
        }
        OutputStatus::Static => count_prefix
            .map(|prefix| vec![(prefix.trim_end().to_owned(), theme.muted())])
            .unwrap_or_default(),
    }
}

pub(super) fn render_output_view(
    buf: &mut Buffer,
    area: Rect,
    view: &mut OutputViewState,
    theme: &PaletteTheme,
) {
    if area.width < 3 || area.height == 0 {
        return;
    }
    let text_width = usize::from(area.width.saturating_sub(2)).max(1);
    let vh = usize::from(area.height);
    view.last_viewport_width = text_width;
    view.last_viewport_height = vh;

    if view.lines.is_empty() && view.dropped_lines == 0 {
        view.scroll.offset = 0;
        if view.status.is_exited() && !matches!(view.status, OutputStatus::CouldNotStart { .. }) {
            put_truncated(
                buf,
                area.x + 1,
                area.y,
                text_width,
                "no output",
                theme.muted(),
            );
        }
        return;
    }

    let total_rows = view.total_visual_rows(text_width);
    let max_offset = total_rows.saturating_sub(vh);
    if view.follow || view.scroll.offset > max_offset {
        view.scroll.offset = max_offset;
    }
    let scroll_offset = view.scroll.offset;
    let can_up = scroll_offset > 0;
    let can_down = scroll_offset + vh < total_rows;

    let mut visual_row = 0usize;
    let mut screen_row = 0usize;

    if view.dropped_lines > 0 {
        if visual_row >= scroll_offset && screen_row < vh {
            let marker = format!(
                "… {} earlier lines dropped",
                format_commas(view.dropped_lines)
            );
            put_truncated(
                buf,
                area.x + 1,
                area.y + screen_row as u16,
                text_width,
                &marker,
                theme.muted(),
            );
            screen_row += 1;
        }
        visual_row += 1;
    }

    let active_match = view.matches.get(view.current_match);
    if view.wrap {
        for (line_idx, line) in view.lines.iter().enumerate() {
            if screen_row >= vh {
                break;
            }
            let row_count = wrapped_row_count(line, text_width);
            if visual_row + row_count <= scroll_offset {
                visual_row += row_count;
                continue;
            }
            let slices = wrap_output_line(line, text_width);
            let line_matches = line_matches_slice(&view.matches, line_idx);
            for slice in slices {
                if screen_row >= vh {
                    break;
                }
                if visual_row >= scroll_offset {
                    let y = area.y + screen_row as u16;
                    if slice.is_continuation {
                        put_char(buf, area.x, y, '↪', theme.faint());
                    }
                    render_wrapped_slice(
                        buf,
                        area.x + 1,
                        y,
                        text_width,
                        line,
                        slice,
                        line_matches,
                        active_match,
                        theme,
                    );
                    screen_row += 1;
                }
                visual_row += 1;
            }
        }
    } else {
        let start_line = scroll_offset.saturating_sub(visual_row);
        for (line_idx, line) in view.lines.iter().enumerate().skip(start_line) {
            if screen_row >= vh {
                break;
            }
            let y = area.y + screen_row as u16;
            let line_matches = line_matches_slice(&view.matches, line_idx);
            render_unwrapped_line(
                buf,
                area.x + 1,
                y,
                text_width,
                line,
                view.horiz_scroll,
                line_matches,
                active_match,
                theme,
            );
            screen_row += 1;
        }
    }

    render_scroll_gutter(buf, area, can_up, can_down, theme);
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one wrapped output row with per-cell find highlighting"
)]
fn render_wrapped_slice(
    buf: &mut Buffer,
    start_x: u16,
    y: u16,
    text_width: usize,
    line: &str,
    slice: VisualSlice,
    line_matches: &[FindMatch],
    active_match: Option<&FindMatch>,
    theme: &PaletteTheme,
) {
    let max_x = start_x + text_width as u16;
    let mut cx = start_x;
    for (char_idx, ch) in line
        .chars()
        .enumerate()
        .skip(slice.char_start)
        .take(slice.char_end.saturating_sub(slice.char_start))
    {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w == 0 {
            continue;
        }
        if cx + w as u16 > max_x {
            break;
        }
        let style = cell_style(char_idx, line_matches, active_match, theme);
        put_char(buf, cx, y, ch, style);
        cx += w as u16;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one horizontally scrolled output row with cut arrow and find highlighting"
)]
fn render_unwrapped_line(
    buf: &mut Buffer,
    start_x: u16,
    y: u16,
    text_width: usize,
    line: &str,
    horiz_scroll: usize,
    line_matches: &[FindMatch],
    active_match: Option<&FindMatch>,
    theme: &PaletteTheme,
) {
    let total_w = UnicodeWidthStr::width(line);
    let cut = total_w > horiz_scroll.saturating_add(text_width);
    let draw_width = if cut {
        text_width.saturating_sub(1)
    } else {
        text_width
    };
    let mut col = 0usize;
    let mut drawn = 0usize;
    for (char_idx, ch) in line.chars().enumerate() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w == 0 {
            continue;
        }
        if col + w <= horiz_scroll {
            col += w;
            continue;
        }
        if col < horiz_scroll {
            col += w;
            continue;
        }
        if drawn + w > draw_width {
            break;
        }
        let style = cell_style(char_idx, line_matches, active_match, theme);
        put_char(buf, start_x + drawn as u16, y, ch, style);
        drawn += w;
        col += w;
    }
    if cut && text_width > 0 {
        put_char(
            buf,
            start_x + (text_width - 1) as u16,
            y,
            '→',
            theme.faint(),
        );
    }
}

fn cell_style(
    char_idx: usize,
    line_matches: &[FindMatch],
    active_match: Option<&FindMatch>,
    theme: &PaletteTheme,
) -> Style {
    if line_matches.is_empty() {
        return theme.body();
    }
    if let Some(active) = active_match
        && let Some(first) = line_matches.first()
        && active.line_idx == first.line_idx
        && char_idx >= active.char_start
        && char_idx < active.char_end
    {
        return theme.match_style(true);
    }
    for m in line_matches {
        if char_idx >= m.char_start && char_idx < m.char_end {
            return theme.match_style(false);
        }
    }
    theme.body()
}

fn line_matches_slice(matches: &[FindMatch], line_idx: usize) -> &[FindMatch] {
    if matches.is_empty() {
        return &[];
    }
    let start = matches.partition_point(|m| m.line_idx < line_idx);
    let end = matches[start..].partition_point(|m| m.line_idx == line_idx) + start;
    &matches[start..end]
}

fn sanitize_output_line(raw: &str) -> String {
    let stripped = anstream::adapter::strip_str(raw).to_string();
    let mut out = String::with_capacity(stripped.len());
    let mut col = 0usize;
    for ch in stripped.chars() {
        if ch == '\t' {
            let spaces = 4 - (col % 4);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else if ch.is_control() {
            continue;
        } else {
            out.push(ch);
            col += UnicodeWidthChar::width(ch).unwrap_or(0);
        }
    }
    out
}

fn wrapped_row_count(line: &str, text_width: usize) -> usize {
    let width = text_width.max(1);
    let mut rows = 1usize;
    let mut col = 0usize;
    for ch in line.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col > 0 && col + w > width {
            rows += 1;
            col = w;
        } else {
            col += w;
        }
    }
    rows
}

fn wrap_output_line(line: &str, text_width: usize) -> Vec<VisualSlice> {
    let width = text_width.max(1);
    if line.is_empty() {
        return vec![VisualSlice {
            char_start: 0,
            char_end: 0,
            is_continuation: false,
        }];
    }
    let mut slices = Vec::new();
    let mut seg_start = 0usize;
    let mut col = 0usize;
    let mut char_count = 0usize;
    for (idx, ch) in line.chars().enumerate() {
        char_count = idx + 1;
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col > 0 && col + w > width {
            slices.push(VisualSlice {
                char_start: seg_start,
                char_end: idx,
                is_continuation: !slices.is_empty(),
            });
            seg_start = idx;
            col = w;
        } else {
            col += w;
        }
    }
    slices.push(VisualSlice {
        char_start: seg_start,
        char_end: char_count,
        is_continuation: !slices.is_empty(),
    });
    slices
}

fn match_display_cols(line: &str, matched: &FindMatch) -> (usize, usize) {
    let mut col = 0usize;
    let mut start = 0usize;
    let mut end = 0usize;
    for (idx, ch) in line.chars().enumerate() {
        if idx == matched.char_start {
            start = col;
        }
        col += UnicodeWidthChar::width(ch).unwrap_or(0);
        if idx + 1 == matched.char_end {
            end = col;
            break;
        }
    }
    if end < start {
        end = start;
    }
    (start, end)
}

fn find_matches(lines: &VecDeque<String>, query: &str) -> Vec<FindMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let case_sensitive = query.chars().any(char::is_uppercase);
    let query_chars: Vec<char> = query.chars().collect();
    let query_len = query_chars.len();
    let query_ascii = (!case_sensitive && query.is_ascii()).then(|| query.to_ascii_lowercase());
    let query_lower: Vec<char> = if case_sensitive {
        Vec::new()
    } else {
        query.chars().flat_map(char::to_lowercase).collect()
    };

    let mut out = Vec::new();
    for (line_idx, line) in lines.iter().enumerate() {
        if case_sensitive {
            let mut byte_cursor = 0usize;
            let mut char_cursor = 0usize;
            for (byte_start, _) in line.match_indices(query) {
                char_cursor += line[byte_cursor..byte_start].chars().count();
                byte_cursor = byte_start;
                out.push(FindMatch {
                    line_idx,
                    char_start: char_cursor,
                    char_end: char_cursor + query_len,
                });
            }
            continue;
        }
        if let Some(q_ascii) = query_ascii.as_ref()
            && line.is_ascii()
        {
            let haystack = line.as_bytes();
            let needle = q_ascii.as_bytes();
            if needle.len() > haystack.len() {
                continue;
            }
            let mut idx = 0usize;
            while idx + needle.len() <= haystack.len() {
                if haystack[idx..idx + needle.len()].eq_ignore_ascii_case(needle) {
                    out.push(FindMatch {
                        line_idx,
                        char_start: idx,
                        char_end: idx + needle.len(),
                    });
                    idx += needle.len();
                } else {
                    idx += 1;
                }
            }
            continue;
        }
        if query_lower.is_empty() {
            continue;
        }
        let mut folded: Vec<(usize, char)> = Vec::new();
        for (orig_idx, ch) in line.chars().enumerate() {
            for low in ch.to_lowercase() {
                folded.push((orig_idx, low));
            }
        }
        if query_lower.len() > folded.len() {
            continue;
        }
        let mut idx = 0usize;
        while idx + query_lower.len() <= folded.len() {
            let matched = query_lower
                .iter()
                .enumerate()
                .all(|(off, qch)| folded[idx + off].1 == *qch);
            if matched {
                let char_start = folded[idx].0;
                let char_end = folded[idx + query_lower.len() - 1].0 + 1;
                out.push(FindMatch {
                    line_idx,
                    char_start,
                    char_end,
                });
                idx += query_lower.len();
            } else {
                idx += 1;
            }
        }
    }
    out
}

fn pop_word(text: &mut String) {
    while text.ends_with(char::is_whitespace) {
        text.pop();
    }
    while let Some(ch) = text.chars().last() {
        if ch.is_whitespace() {
            break;
        }
        text.pop();
    }
}

fn format_output_elapsed(elapsed: Duration) -> String {
    if elapsed < Duration::from_secs(10) {
        format!("{:.1}s", elapsed.as_secs_f64())
    } else {
        format_elapsed(elapsed)
    }
}

fn format_commas(value: u64) -> String {
    let digits = value.to_string();
    let len = digits.len();
    if len <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
