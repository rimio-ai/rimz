//! Non-blocking FIFO worker for render-thread lock-acquiring view effects.
//!
//! Offloads `write_read_marks` (`read-marks.lock`) and `focus_anchor::clear_matching`
//! (`focus-anchor.lock`) off the attachment render loop while keeping an in-memory
//! pending read-mark overlay so intervening folds cannot flash a cleared row unread.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use tracing::{debug, warn};

use crate::RuntimePaths;
use crate::diag::DiagSink;
use crate::mux::focus_anchor::{FocusAnchor, FocusObservationOutcome, FocusOrigin};
use crate::sidebar::read_marks::{ReadMarks, write_read_marks};
use crate::sidebar::unread::ClearedUnread;

use super::fetch::FetchRequest;
use super::input::Wakeup;

/// Post-persistence notification for read-mark writes: emits `UnreadCleared`
/// traces and wakes the room only after `marks.json` succeeds, and triggers a
/// convergence fetch for explicit user mark-read actions (`m` / `U`) on both
/// success and failure so a failed write restores unread state on disk.
pub(super) struct PostReadMarkWake {
    pub(super) diag: DiagSink,
    pub(super) trace: Vec<ClearedUnread>,
    pub(super) wake_room: bool,
    pub(super) fetch_tx: Option<Sender<FetchRequest>>,
}

pub(super) fn record_focus_resolution(
    runtime: &RuntimePaths,
    anchor: &FocusAnchor,
    outcome: FocusObservationOutcome,
    at: jiff::Timestamp,
) {
    if anchor.origin != FocusOrigin::AutomaticRepair {
        return;
    }
    use crate::diag::focus_repair::{FocusRepairOutcome, FocusRepairRecord};
    let (outcome, error) = match outcome {
        FocusObservationOutcome::Confirmed => (FocusRepairOutcome::Confirmed, None),
        FocusObservationOutcome::Superseded => (FocusRepairOutcome::Superseded, None),
        FocusObservationOutcome::Invalidated => (FocusRepairOutcome::Invalidated, None),
        FocusObservationOutcome::Failed(reason) => {
            (FocusRepairOutcome::Failed, Some(reason.to_string()))
        }
        _ => return,
    };
    crate::diag::focus_repair::spawn_append(
        runtime,
        &FocusRepairRecord {
            at,
            nonce: Some(anchor.nonce.to_string()),
            workspace_id: runtime.workspace_id.clone(),
            session_name: anchor.session_name.clone(),
            generation: anchor.repair_generation.unwrap_or_default(),
            evidence: anchor.pre_action.clone(),
            observed: Vec::new(),
            attempts: 0,
            target: anchor.pane_id.clone(),
            outcome,
            error,
        },
    );
}

#[derive(Default)]
struct PendingReadMarks {
    next_gen: u64,
    marks: BTreeMap<String, (i64, u64)>,
}

enum EffectJob {
    WriteReadMarks {
        runtime: RuntimePaths,
        ids: Vec<String>,
        cleared_at_ms: i64,
        generation: u64,
        warn_on_err: bool,
        after: Option<PostReadMarkWake>,
    },
    ClearAnchor {
        runtime: RuntimePaths,
        target_view: Option<u64>,
        anchor: Box<FocusAnchor>,
        outcome: Option<FocusObservationOutcome>,
        key_diag: Option<super::focus::FocusKeyDiag>,
        wake: Option<SyncSender<Wakeup>>,
    },
    #[cfg(any(test, feature = "testkit"))]
    Flush(SyncSender<()>),
}

struct Worker {
    tx: Option<Sender<EffectJob>>,
    handle: Option<JoinHandle<()>>,
}

struct ViewEffectsInner {
    pending: Arc<Mutex<PendingReadMarks>>,
    worker: Mutex<Option<Worker>>,
}

impl Drop for ViewEffectsInner {
    fn drop(&mut self) {
        if let Some(mut worker) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            drop(worker.tx.take());
            if let Some(handle) = worker.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct ViewEffectsHandle {
    inner: Arc<ViewEffectsInner>,
}

impl Default for ViewEffectsHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewEffectsHandle {
    pub(super) fn new() -> Self {
        Self {
            inner: Arc::new(ViewEffectsInner {
                pending: Arc::default(),
                worker: Mutex::new(None),
            }),
        }
    }

    pub(super) fn write_read_marks(
        &self,
        runtime: RuntimePaths,
        ids: Vec<String>,
        cleared_at_ms: i64,
        warn_on_err: bool,
        after: Option<PostReadMarkWake>,
    ) {
        if ids.is_empty() {
            return;
        }
        let generation = {
            let mut pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pending.next_gen += 1;
            let generation = pending.next_gen;
            for id in &ids {
                pending
                    .marks
                    .entry(id.clone())
                    .and_modify(|(stamp, entry_gen)| {
                        *stamp = (*stamp).max(cleared_at_ms);
                        *entry_gen = generation;
                    })
                    .or_insert((cleared_at_ms, generation));
            }
            generation
        };
        self.enqueue(EffectJob::WriteReadMarks {
            runtime,
            ids,
            cleared_at_ms,
            generation,
            warn_on_err,
            after,
        });
    }

    pub(super) fn clear_anchor(
        &self,
        runtime: RuntimePaths,
        target_view: Option<u64>,
        anchor: FocusAnchor,
        outcome: Option<FocusObservationOutcome>,
        key_diag: Option<super::focus::FocusKeyDiag>,
        wake: Option<SyncSender<Wakeup>>,
    ) {
        self.enqueue(EffectJob::ClearAnchor {
            runtime,
            target_view,
            anchor: Box::new(anchor),
            outcome,
            key_diag,
            wake,
        });
    }

    pub(super) fn load_read_marks(
        &self,
        runtime: &RuntimePaths,
    ) -> (Arc<ReadMarks>, BTreeMap<String, i64>) {
        let pending: BTreeMap<String, i64> = {
            let pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if pending.marks.is_empty() {
                return (ReadMarks::load(runtime), BTreeMap::new());
            }
            pending
                .marks
                .iter()
                .map(|(id, (stamp, _))| (id.clone(), *stamp))
                .collect()
        };
        let disk = ReadMarks::load(runtime);
        let overlaid =
            Arc::new(disk.with_overlay(pending.iter().map(|(id, stamp)| (id.clone(), *stamp))));
        (overlaid, pending)
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(super) fn flush(&self) {
        let tx = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|worker| worker.tx.clone());
        let Some(tx) = tx else {
            return;
        };
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        if tx.send(EffectJob::Flush(done_tx)).is_ok() {
            let _ = done_rx.recv();
        }
    }

    fn enqueue(&self, mut job: EffectJob) {
        let mut dead = None;
        {
            let mut guard = self
                .inner
                .worker
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(tx) = guard.as_ref().and_then(|worker| worker.tx.as_ref()) {
                match tx.send(job) {
                    Ok(()) => return,
                    Err(mpsc::SendError(returned)) => {
                        job = returned;
                        dead = guard.take();
                    }
                }
            }
            if guard.is_none() {
                match spawn_worker(self.inner.pending.clone()) {
                    Ok((tx, handle)) => match tx.send(job) {
                        Ok(()) => {
                            *guard = Some(Worker {
                                tx: Some(tx),
                                handle: Some(handle),
                            });
                            drop(guard);
                            join_dead_worker(dead);
                            return;
                        }
                        Err(mpsc::SendError(returned)) => {
                            job = returned;
                            drop(tx);
                            let _ = handle.join();
                        }
                    },
                    Err(err) => {
                        debug!(error = %err, "view effects worker spawn failed; running job inline");
                    }
                }
            }
        }
        join_dead_worker(dead);
        run_job(job, &self.inner.pending);
    }
}

fn join_dead_worker(worker: Option<Worker>) {
    if let Some(mut worker) = worker {
        drop(worker.tx.take());
        if let Some(handle) = worker.handle.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_worker(
    pending: Arc<Mutex<PendingReadMarks>>,
) -> std::io::Result<(Sender<EffectJob>, JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel::<EffectJob>();
    let handle = std::thread::Builder::new()
        .name("rimz-effects".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                run_job(job, &pending);
            }
        })?;
    Ok((tx, handle))
}

fn run_job(job: EffectJob, pending: &Arc<Mutex<PendingReadMarks>>) {
    match job {
        EffectJob::WriteReadMarks {
            runtime,
            ids,
            cleared_at_ms,
            generation,
            warn_on_err,
            after,
        } => {
            let write_ok = match write_read_marks(&runtime, ids.clone(), cleared_at_ms) {
                Ok(_) => true,
                Err(err) => {
                    if warn_on_err {
                        warn!(error = %err, "mark-read receipt write failed");
                    } else {
                        debug!(error = %err, "sidebar read-mark write failed");
                    }
                    false
                }
            };
            let mut guard = pending.lock().unwrap_or_else(PoisonError::into_inner);
            for id in &ids {
                if guard
                    .marks
                    .get(id)
                    .is_some_and(|(_, entry_gen)| *entry_gen <= generation)
                {
                    guard.marks.remove(id);
                }
            }
            drop(guard);
            if let Some(after) = after {
                if write_ok {
                    super::state::emit_unread_cleared_trace(&after.diag, &after.trace);
                    if after.wake_room
                        && let Err(err) = crate::wakeup::wake_store_delta(&runtime, None, None)
                    {
                        debug!(error = %err, "mark read/unread sidebar wake failed");
                    }
                }
                if let Some(fetch_tx) = after.fetch_tx {
                    let _ = fetch_tx.send(FetchRequest::default());
                }
            }
        }
        EffectJob::ClearAnchor {
            runtime,
            target_view,
            anchor,
            outcome,
            key_diag,
            wake,
        } => {
            if crate::mux::focus_anchor::clear_matching(&runtime, anchor.nonce) {
                if let (Some(FocusObservationOutcome::Failed(reason)), Some(key_diag)) =
                    (outcome, key_diag)
                {
                    key_diag
                        .diag
                        .emit(crate::diag::record::DiagEvent::SidebarKeyFailed {
                            action: crate::diag::record::SidebarKeyAction::Focus,
                            target: key_diag.target,
                            error: reason.to_string(),
                        });
                }
                if let Some(wake) = wake {
                    if let Err(
                        mpsc::TrySendError::Full(wakeup) | mpsc::TrySendError::Disconnected(wakeup),
                    ) = wake.try_send(Wakeup::FocusAnchorCleared {
                        target_view,
                        anchor,
                        outcome,
                    }) && let Wakeup::FocusAnchorCleared {
                        anchor,
                        outcome: Some(outcome),
                        ..
                    } = wakeup
                    {
                        record_focus_resolution(&runtime, &anchor, outcome, jiff::Timestamp::now());
                    }
                } else if let Some(outcome) = outcome {
                    record_focus_resolution(&runtime, &anchor, outcome, jiff::Timestamp::now());
                }
            }
        }
        #[cfg(any(test, feature = "testkit"))]
        EffectJob::Flush(done) => {
            let _ = done.send(());
        }
    }
}
