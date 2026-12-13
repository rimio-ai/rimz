use std::collections::VecDeque;
use std::io;
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const MAX_LINE_CHARS: usize = 4096;
pub const MAX_LINES: usize = 10_000;
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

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

struct StreamBuffer {
    lines: VecDeque<String>,
    dropped_lines: u64,
    bytes: usize,
    started_at: Instant,
    outcome: Option<StreamEnd>,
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
    shared: Arc<Mutex<StreamBuffer>>,
    revision: Arc<AtomicU64>,
    canceling: Arc<AtomicBool>,
}

impl StreamChild {
    pub fn spawn(_command: Command) -> io::Result<Self> {
        todo!("proc::stream::StreamChild::spawn implemented in T3")
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn output(&self) -> StreamOutput<'_> {
        let guard = self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        StreamOutput {
            guard,
            canceling: &self.canceling,
        }
    }

    pub fn is_running(&self) -> bool {
        self.output().is_running()
    }

    pub fn is_canceling(&self) -> bool {
        self.canceling.load(Ordering::Acquire) && self.is_running()
    }

    pub fn elapsed(&self) -> Duration {
        self.output().elapsed()
    }

    pub fn outcome(&self) -> Option<StreamEnd> {
        self.output().outcome()
    }

    pub fn cancel(&self) {
        todo!("proc::stream::StreamChild::cancel implemented in T3")
    }

    pub fn wait(&self) -> StreamEnd {
        todo!("proc::stream::StreamChild::wait implemented in T3")
    }
}
