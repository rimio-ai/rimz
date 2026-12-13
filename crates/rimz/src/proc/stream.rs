use std::collections::VecDeque;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::signal::Signal;

use super::bounded::{self, KillScope};

pub const MAX_LINE_CHARS: usize = 4096;
pub const MAX_LINES: usize = 10_000;
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

const DEFAULT_TERM_DELAY: Duration = Duration::from_secs(2);
const DEFAULT_KILL_DELAY: Duration = Duration::from_secs(5);
const IDLE_EXIT_CHECK: Duration = Duration::from_millis(25);
const CANCEL_EXIT_CHECK: Duration = Duration::from_millis(10);
const MAX_BURST_READS: usize = 8;
const MAX_EXIT_DRAIN_READS: usize = bounded::MAX_TIMEOUT_DRAIN_READS * 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndKind {
    Exited(ExitStatus),
    Canceled,
    Killed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamEnd {
    pub kind: EndKind,
    pub elapsed: Duration,
}

#[derive(Clone, Copy)]
struct StreamConfig {
    max_line_chars: usize,
    max_lines: usize,
    max_bytes: usize,
    term_delay: Duration,
    kill_delay: Duration,
}

impl StreamConfig {
    const DEFAULT: Self = Self {
        max_line_chars: MAX_LINE_CHARS,
        max_lines: MAX_LINES,
        max_bytes: MAX_BYTES,
        term_delay: DEFAULT_TERM_DELAY,
        kill_delay: DEFAULT_KILL_DELAY,
    };
}

struct StreamBuffer {
    lines: VecDeque<String>,
    dropped_lines: u64,
    bytes: usize,
    started_at: Instant,
    outcome: Option<StreamEnd>,
}

impl StreamBuffer {
    fn push_lines(
        &mut self,
        incoming: &mut Vec<String>,
        max_lines: usize,
        max_bytes: usize,
    ) -> bool {
        if incoming.is_empty() {
            return false;
        }
        for line in incoming.drain(..) {
            self.bytes = self.bytes.saturating_add(line.len());
            self.lines.push_back(line);
            while self.lines.len() > max_lines || (self.bytes > max_bytes && self.lines.len() > 1) {
                if let Some(evicted) = self.lines.pop_front() {
                    self.bytes = self.bytes.saturating_sub(evicted.len());
                    self.dropped_lines = self.dropped_lines.saturating_add(1);
                }
            }
        }
        true
    }
}

struct StreamShared {
    buffer: Mutex<StreamBuffer>,
    done: Condvar,
    finished_end: OnceLock<StreamEnd>,
    revision: AtomicU64,
    canceling: AtomicBool,
    kill_requested: AtomicBool,
    wake_writer: Mutex<Option<PipeWriter>>,
}

impl StreamShared {
    fn lock_buffer(&self) -> MutexGuard<'_, StreamBuffer> {
        self.buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn wake_worker(&self) {
        let wake = self
            .wake_writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(writer) = wake.as_ref() {
            let _ = (&*writer).write(&[1]);
        }
    }
}

pub struct StreamOutput<'a> {
    guard: MutexGuard<'a, StreamBuffer>,
    canceling: &'a AtomicBool,
}

impl StreamOutput<'_> {
    pub fn len(&self) -> usize {
        self.guard.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.guard.lines.is_empty()
    }

    pub fn dropped_lines(&self) -> u64 {
        self.guard.dropped_lines
    }

    pub fn bytes(&self) -> usize {
        self.guard.bytes
    }

    pub fn line(&self, index: usize) -> Option<&str> {
        self.guard.lines.get(index).map(String::as_str)
    }

    pub fn as_slices(&self) -> (&[String], &[String]) {
        self.guard.lines.as_slices()
    }

    pub fn is_running(&self) -> bool {
        self.guard.outcome.is_none()
    }

    pub fn is_canceling(&self) -> bool {
        self.canceling.load(Ordering::Acquire) && self.guard.outcome.is_none()
    }

    pub fn elapsed(&self) -> Duration {
        self.guard
            .outcome
            .map_or_else(|| self.guard.started_at.elapsed(), |end| end.elapsed)
    }

    pub fn outcome(&self) -> Option<StreamEnd> {
        self.guard.outcome
    }
}

pub struct StreamChild {
    shared: Arc<StreamShared>,
    worker: Option<JoinHandle<()>>,
}

impl StreamChild {
    pub fn spawn(command: Command) -> io::Result<Self> {
        Self::spawn_with(command, StreamConfig::DEFAULT)
    }

    fn spawn_with(mut command: Command, config: StreamConfig) -> io::Result<Self> {
        super::testkit::count_spawn();
        let (pipe_reader, pipe_writer) = io::pipe()?;
        let stderr_writer = pipe_writer.try_clone()?;
        let (wake_reader, wake_writer) = io::pipe()?;
        bounded::set_nonblocking(pipe_reader.as_fd())?;
        bounded::set_nonblocking(wake_reader.as_fd())?;
        bounded::set_nonblocking(wake_writer.as_fd())?;

        command.process_group(0);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(pipe_writer))
            .stderr(Stdio::from(stderr_writer));
        let started_at = Instant::now();
        let child = command.spawn()?;
        drop(command);
        let mut child_guard = ChildReapGuard(Some(child));

        let shared = Arc::new(StreamShared {
            buffer: Mutex::new(StreamBuffer {
                lines: VecDeque::new(),
                dropped_lines: 0,
                bytes: 0,
                started_at,
                outcome: None,
            }),
            done: Condvar::new(),
            finished_end: OnceLock::new(),
            revision: AtomicU64::new(0),
            canceling: AtomicBool::new(false),
            kill_requested: AtomicBool::new(false),
            wake_writer: Mutex::new(Some(wake_writer)),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("rimz-stream".into())
            .spawn(move || {
                if let Some(child) = child_guard.0.take() {
                    StreamWorker::new(
                        child,
                        pipe_reader,
                        wake_reader,
                        worker_shared,
                        started_at,
                        config,
                    )
                    .run();
                }
            })?;

        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    pub fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    pub fn output(&self) -> StreamOutput<'_> {
        StreamOutput {
            guard: self.shared.lock_buffer(),
            canceling: &self.shared.canceling,
        }
    }

    pub fn cancel(&self) {
        if self.shared.finished_end.get().is_some() {
            return;
        }
        if !self.shared.canceling.swap(true, Ordering::AcqRel) {
            self.shared.revision.fetch_add(1, Ordering::Release);
            self.shared.wake_worker();
        }
    }

    pub fn wait(&self) -> StreamEnd {
        if let Some(&end) = self.shared.finished_end.get() {
            return end;
        }
        let mut guard = self.shared.lock_buffer();
        loop {
            if let Some(end) = guard.outcome {
                return end;
            }
            guard = self
                .shared
                .done
                .wait(guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

impl Drop for StreamChild {
    fn drop(&mut self) {
        if self.shared.finished_end.get().is_none() {
            self.shared.kill_requested.store(true, Ordering::Release);
            self.shared.wake_worker();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct ChildReapGuard(Option<Child>);

impl Drop for ChildReapGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = bounded::kill_and_reap(&mut child, &KillScope::Group);
        }
    }
}

#[derive(Clone, Copy)]
enum CancelPhase {
    Running,
    IntSent { started: Instant },
    TermSent { started: Instant },
}

impl CancelPhase {
    fn next_deadline(self, config: StreamConfig) -> Option<Instant> {
        match self {
            Self::Running => None,
            Self::IntSent { started } => Some(started + config.term_delay),
            Self::TermSent { started } => Some(started + config.kill_delay),
        }
    }

    fn end_kind_on_exit(self, status: ExitStatus) -> EndKind {
        match self {
            Self::Running => EndKind::Exited(status),
            Self::IntSent { .. } | Self::TermSent { .. } => EndKind::Canceled,
        }
    }
}

struct LineDecoder {
    max_line_chars: usize,
    current: String,
    current_chars: usize,
    discarding: bool,
    pending_cr: bool,
    utf8_pending: Vec<u8>,
}

impl LineDecoder {
    fn new(max_line_chars: usize) -> Self {
        Self {
            max_line_chars: max_line_chars.max(1),
            current: String::new(),
            current_chars: 0,
            discarding: false,
            pending_cr: false,
            utf8_pending: Vec::with_capacity(4),
        }
    }

    fn push_bytes(&mut self, mut bytes: &[u8], out: &mut Vec<String>) {
        while !bytes.is_empty() {
            if self.discarding {
                if let Some(pos) = bytes.iter().position(|&b| b == b'\n') {
                    self.finish_line(out);
                    bytes = &bytes[pos + 1..];
                } else {
                    return;
                }
                continue;
            }
            if !self.utf8_pending.is_empty() {
                let prev_len = self.utf8_pending.len();
                let take = (4 - prev_len).min(bytes.len());
                self.utf8_pending.extend_from_slice(&bytes[..take]);
                match std::str::from_utf8(&self.utf8_pending) {
                    Ok(valid) => {
                        let text = valid.to_owned();
                        self.utf8_pending.clear();
                        bytes = &bytes[take..];
                        self.push_str(&text, out);
                    }
                    Err(err) => {
                        let valid_up_to = err.valid_up_to();
                        if valid_up_to > 0 {
                            let valid = std::str::from_utf8(&self.utf8_pending[..valid_up_to])
                                .unwrap_or_default()
                                .to_owned();
                            let consumed = valid_up_to.saturating_sub(prev_len);
                            self.utf8_pending.clear();
                            bytes = &bytes[consumed..];
                            self.push_str(&valid, out);
                        } else if let Some(bad_len) = err.error_len() {
                            let remaining = prev_len.saturating_sub(bad_len);
                            let consumed = bad_len.saturating_sub(prev_len);
                            self.utf8_pending.drain(..bad_len.min(prev_len));
                            self.utf8_pending.truncate(remaining);
                            bytes = &bytes[consumed..];
                            self.push_char(char::REPLACEMENT_CHARACTER, out);
                        } else {
                            return;
                        }
                    }
                }
                continue;
            }
            match std::str::from_utf8(bytes) {
                Ok(valid) => {
                    self.push_str(valid, out);
                    return;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&bytes[..valid_up_to]) {
                            self.push_str(valid, out);
                        }
                        bytes = &bytes[valid_up_to..];
                        continue;
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            self.push_char(char::REPLACEMENT_CHARACTER, out);
                            bytes = &bytes[bad_len..];
                        }
                        None => {
                            self.utf8_pending.extend_from_slice(bytes);
                            return;
                        }
                    }
                }
            }
        }
    }

    fn push_str(&mut self, mut text: &str, out: &mut Vec<String>) {
        while !text.is_empty() {
            if self.discarding {
                if let Some(pos) = text.find('\n') {
                    self.finish_line(out);
                    text = &text[pos + 1..];
                } else {
                    return;
                }
                continue;
            }
            let Some(ch) = text.chars().next() else {
                return;
            };
            text = &text[ch.len_utf8()..];
            self.push_char(ch, out);
        }
    }

    fn push_char(&mut self, ch: char, out: &mut Vec<String>) {
        if ch == '\n' {
            self.pending_cr = false;
            self.finish_line(out);
            return;
        }
        if self.discarding {
            return;
        }
        if self.pending_cr {
            self.pending_cr = false;
            self.append_visible_char('\r');
            if self.discarding {
                return;
            }
        }
        if ch == '\r' {
            self.pending_cr = true;
            return;
        }
        self.append_visible_char(ch);
    }

    fn append_visible_char(&mut self, ch: char) {
        if self.current_chars < self.max_line_chars {
            self.current.push(ch);
            self.current_chars += 1;
        } else {
            self.current.pop();
            self.current.push('…');
            self.discarding = true;
        }
    }

    fn finish_line(&mut self, out: &mut Vec<String>) {
        out.push(std::mem::take(&mut self.current));
        self.current_chars = 0;
        self.discarding = false;
        self.pending_cr = false;
    }

    fn finish(&mut self, out: &mut Vec<String>) {
        if !self.utf8_pending.is_empty() {
            self.utf8_pending.clear();
            if !self.discarding {
                self.push_char(char::REPLACEMENT_CHARACTER, out);
            }
        }
        if self.pending_cr {
            self.pending_cr = false;
            if !self.discarding {
                self.append_visible_char('\r');
            }
        }
        if !self.current.is_empty() || self.discarding {
            self.finish_line(out);
        }
    }
}

struct StreamWorker {
    child: Child,
    pipe_reader: Option<PipeReader>,
    wake_reader: PipeReader,
    shared: Arc<StreamShared>,
    started_at: Instant,
    config: StreamConfig,
    read_buf: Vec<u8>,
    pending_lines: Vec<String>,
    decoder: LineDecoder,
    cancel_phase: CancelPhase,
    reap_step: Duration,
}

impl StreamWorker {
    fn new(
        child: Child,
        pipe_reader: PipeReader,
        wake_reader: PipeReader,
        shared: Arc<StreamShared>,
        started_at: Instant,
        config: StreamConfig,
    ) -> Self {
        Self {
            child,
            pipe_reader: Some(pipe_reader),
            wake_reader,
            shared,
            started_at,
            config,
            read_buf: Vec::with_capacity(bounded::PIPE_READ_BUFFER_BYTES),
            pending_lines: Vec::new(),
            decoder: LineDecoder::new(config.max_line_chars),
            cancel_phase: CancelPhase::Running,
            reap_step: bounded::REAP_STEP_MIN,
        }
    }

    fn run(mut self) {
        loop {
            if self.shared.kill_requested.load(Ordering::Acquire) {
                let _ = bounded::kill_and_reap(&mut self.child, &KillScope::Group);
                self.pipe_reader.take();
                self.finish(EndKind::Killed);
                return;
            }

            if self.step_cancel_ladder() {
                return;
            }

            match self.child.try_wait() {
                Ok(Some(status)) => {
                    let kind = self.cancel_phase.end_kind_on_exit(status);
                    self.finish_after_exit(kind);
                    return;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = bounded::kill_and_reap(&mut self.child, &KillScope::Group);
                    self.finish_after_exit(EndKind::Killed);
                    return;
                }
            }

            let wait_for = self.next_poll_timeout();
            let (wake_ready, pipe_ready) =
                poll_sources(&self.wake_reader, self.pipe_reader.as_ref(), wait_for);
            if wake_ready {
                drain_wake(&mut self.wake_reader);
            }
            if pipe_ready {
                self.read_pipe_burst(MAX_BURST_READS);
            }
        }
    }

    fn step_cancel_ladder(&mut self) -> bool {
        let now = Instant::now();
        match self.cancel_phase {
            CancelPhase::Running if self.shared.canceling.load(Ordering::Acquire) => {
                if let Ok(Some(status)) = self.child.try_wait() {
                    self.finish_after_exit(EndKind::Exited(status));
                    return true;
                }
                bounded::signal_group(self.child.id(), Signal::SIGINT);
                bounded::signal_group(self.child.id(), Signal::SIGCONT);
                self.cancel_phase = CancelPhase::IntSent { started: now };
                self.reap_step = bounded::REAP_STEP_MIN;
            }
            CancelPhase::IntSent { started }
                if now.saturating_duration_since(started) >= self.config.term_delay =>
            {
                if let Ok(Some(_)) = self.child.try_wait() {
                    self.finish_after_exit(EndKind::Canceled);
                    return true;
                }
                bounded::signal_group(self.child.id(), Signal::SIGTERM);
                bounded::signal_group(self.child.id(), Signal::SIGCONT);
                self.cancel_phase = CancelPhase::TermSent { started };
                self.reap_step = bounded::REAP_STEP_MIN;
            }
            CancelPhase::TermSent { started }
                if now.saturating_duration_since(started) >= self.config.kill_delay =>
            {
                if let Ok(Some(_)) = self.child.try_wait() {
                    self.finish_after_exit(EndKind::Canceled);
                    return true;
                }
                let _ = bounded::kill_and_reap(&mut self.child, &KillScope::Group);
                self.finish_after_exit(EndKind::Killed);
                return true;
            }
            _ => {}
        }
        false
    }

    fn next_poll_timeout(&mut self) -> Duration {
        let mut wait_for = match (&self.pipe_reader, self.cancel_phase) {
            (Some(_), CancelPhase::Running) => IDLE_EXIT_CHECK,
            (None, CancelPhase::Running) => {
                let step = self.reap_step;
                self.reap_step = (self.reap_step * 2).min(bounded::REAP_STEP_MAX);
                step
            }
            (_, CancelPhase::IntSent { .. } | CancelPhase::TermSent { .. }) => {
                let step = self.reap_step;
                self.reap_step = (self.reap_step * 2).min(CANCEL_EXIT_CHECK);
                step
            }
        };
        if let Some(deadline) = self.cancel_phase.next_deadline(self.config) {
            wait_for = wait_for.min(deadline.saturating_duration_since(Instant::now()));
        }
        wait_for
    }

    fn read_pipe_burst(&mut self, max_reads: usize) {
        for _ in 0..max_reads {
            self.read_buf.clear();
            let more = bounded::read_pipe(&mut self.pipe_reader, &mut self.read_buf);
            if !self.read_buf.is_empty() {
                self.decoder
                    .push_bytes(&self.read_buf, &mut self.pending_lines);
            }
            if !more {
                break;
            }
        }
        if !self.pending_lines.is_empty() {
            let mut guard = self.shared.lock_buffer();
            if guard.push_lines(
                &mut self.pending_lines,
                self.config.max_lines,
                self.config.max_bytes,
            ) {
                self.shared.revision.fetch_add(1, Ordering::Release);
            }
        }
    }

    fn finish_after_exit(&mut self, kind: EndKind) {
        self.read_pipe_burst(MAX_EXIT_DRAIN_READS);
        self.pipe_reader.take();
        self.finish(kind);
    }

    fn finish(&mut self, kind: EndKind) {
        self.decoder.finish(&mut self.pending_lines);
        let end = StreamEnd {
            kind,
            elapsed: self.started_at.elapsed(),
        };
        {
            let mut guard = self.shared.lock_buffer();
            guard.push_lines(
                &mut self.pending_lines,
                self.config.max_lines,
                self.config.max_bytes,
            );
            guard.outcome = Some(end);
            let _ = self.shared.finished_end.set(end);
            self.shared.revision.fetch_add(1, Ordering::Release);
            self.shared.done.notify_all();
        }
        let mut wake = self
            .shared
            .wake_writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        wake.take();
    }
}

fn poll_sources(
    wake_reader: &PipeReader,
    pipe_reader: Option<&PipeReader>,
    timeout: Duration,
) -> (bool, bool) {
    let mut fds = [
        PollFd::new(wake_reader.as_fd(), PollFlags::POLLIN),
        PollFd::new(
            pipe_reader.map_or(wake_reader.as_fd(), AsFd::as_fd),
            PollFlags::POLLIN,
        ),
    ];
    let count = if pipe_reader.is_some() { 2 } else { 1 };
    let slice = &mut fds[..count];
    match poll(slice, bounded::poll_timeout(timeout)) {
        Ok(_) => {
            let wake_ready = slice[0].revents().is_some_and(|events| !events.is_empty());
            let pipe_ready =
                count == 2 && slice[1].revents().is_some_and(|events| !events.is_empty());
            (wake_ready, pipe_ready)
        }
        Err(Errno::EINTR) => (false, false),
        Err(_) => (true, pipe_reader.is_some()),
    }
}

fn drain_wake(wake_reader: &mut PipeReader) {
    let mut buf = [0u8; 64];
    loop {
        match wake_reader.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests;
