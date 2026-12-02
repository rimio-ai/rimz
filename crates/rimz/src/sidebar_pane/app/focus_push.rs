//! Click-ordered host jumps, priority push delivery to the jump's resolved owners, and
//! post-dispatch verdict tracing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TrySendError, channel};
use std::time::{Duration, Instant};

use crate::SidebarInstanceId;
use crate::diag::DiagSink;
use crate::diag::focus_trace::{FocusTraceEvent, PushDelivery, PushOutcome, PushPeer, PushVerdict};
use crate::ids::PaneId;
use crate::mux::focus_anchor::FocusAnchor;
use crate::sidebar::frame::PaneFrame;
use crate::store::snapshot::SidebarOwnView;

use super::fetch::{Subscriber, Subscribers};
use super::input::Wakeup;
use super::timing::duration_millis;

mod lease;
pub(super) use lease::JumpHost;
use lease::{JumpLease, LeaseStamp};

/// How long a jump waits for its destination's paint, and a tab close for its hidden sidebars'.
pub(in crate::sidebar_pane) const PAINT_WAIT: Duration = Duration::from_millis(500);
const REPORT_HORIZON: Duration = Duration::from_secs(1);

type PushReceipt = (
    Instant,
    Instant,
    Option<u64>,
    Receiver<PushPeer>,
    Vec<PushPeer>,
);

#[derive(Clone, Debug)]
pub(in crate::sidebar_pane) struct PushAck(Arc<Sender<PushPeer>>);

impl PartialEq for PushAck {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PushAck {}

impl PushAck {
    pub(super) fn new(sender: Sender<PushPeer>) -> Self {
        Self(Arc::new(sender))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) struct FocusPush {
    pub(super) source_view: Option<super::views::ViewId>,
    pub(in crate::sidebar_pane) anchor: FocusAnchor,
    pub(in crate::sidebar_pane) expected_panes:
        Option<Arc<HashMap<PaneId, crate::mux::FittedPane>>>,
    ack: PushAck,
    sent: Instant,
    pub(super) until: Instant,
    pub(super) peer: PushPeer,
    lease: LeaseStamp,
}

impl FocusPush {
    pub(super) fn is_current(&self) -> bool {
        self.lease.is_current()
    }

    fn new(
        anchor: FocusAnchor,
        ack: PushAck,
        instance_id: SidebarInstanceId,
        sent: Instant,
        until: Instant,
        lease: LeaseStamp,
    ) -> Self {
        Self {
            source_view: None,
            anchor,
            expected_panes: None,
            ack,
            sent,
            until,
            peer: PushPeer::new(instance_id),
            lease,
        }
    }

    pub(super) fn elapsed_ms(&self, now: Instant) -> u64 {
        duration_millis(now.duration_since(self.sent))
    }

    pub(in crate::sidebar_pane) fn finish(mut self, verdict: PushVerdict, now: Instant) {
        self.peer.finished_ms = Some(self.elapsed_ms(now));
        self.peer.verdict = Some(verdict);
        let _ = self.ack.0.send(self.peer);
    }

    pub(super) fn finish_painted(mut self, verdict: PushVerdict, painted: Instant, now: Instant) {
        let (elapsed, sign) = if painted >= self.sent {
            (painted.duration_since(self.sent), 1)
        } else {
            (self.sent.duration_since(painted), -1)
        };
        self.peer.painted_ms =
            Some(sign * i64::try_from(duration_millis(elapsed)).unwrap_or(i64::MAX));
        self.finish(verdict, now);
    }
}

pub(super) type FitView =
    Arc<dyn Fn(&FocusAnchor) -> Option<HashMap<PaneId, crate::mux::FittedPane>> + Send + Sync>;

#[derive(Clone)]
pub(in crate::sidebar_pane) struct FocusPeers {
    source_view: Option<super::views::ViewId>,
    subscribers: Subscribers,
    source: SidebarInstanceId,
    fit: Option<FitView>,
    diag: DiagSink,
    jumps: Arc<JumpHost>,
    views: Arc<super::views::ViewsHandle>,
    lease: Option<Arc<JumpLease>>,
    push_layout: bool,
}

impl FocusPeers {
    pub(super) fn without_push(mut self) -> Self {
        self.push_layout = false;
        self
    }

    pub(super) fn with_source_view(mut self, view: Option<super::views::ViewId>) -> Self {
        self.source_view = view;
        self
    }
    pub(super) fn trace_stage(&self, stage: &str) {
        let Some(lease) = &self.lease else {
            return;
        };
        self.diag.trace_focus(
            FocusTraceEvent::JumpProgress {
                sequence: lease.stamp.sequence,
                target: lease.target.clone(),
                stage: stage.to_owned(),
                elapsed_ms: duration_millis(lease.clicked.elapsed()),
            },
            HashSet::new(),
        );
    }

    pub(super) fn release(&self) {
        if let Some(lease) = &self.lease {
            lease.release();
        }
    }

    #[cfg(test)]
    pub(super) fn arm(&self, target: PaneId, clicked: Instant) -> Self {
        let record = self.views.read();
        let frame = record.fold.as_ref().and_then(|fold| fold.frame.as_deref());
        self.arm_with_frame(target, clicked, frame)
    }

    pub(super) fn arm_with_frame(
        &self,
        target: PaneId,
        clicked: Instant,
        frame: Option<&PaneFrame>,
    ) -> Self {
        if !self.push_layout {
            self.supersede();
        }
        let owners = if self.push_layout {
            self.resolve_owner_ids(&target, frame)
        } else {
            HashSet::new()
        };
        let mut peers = self.clone();
        peers.lease = Some(self.jumps.arm(
            self.subscribers.clone(),
            self.source.clone(),
            target,
            clicked,
            self.push_layout,
            owners,
        ));
        peers.trace_stage("armed");
        peers
    }

    fn resolve_owner_ids(
        &self,
        target: &PaneId,
        frame: Option<&PaneFrame>,
    ) -> HashSet<SidebarInstanceId> {
        let peers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        frame.map_or_else(HashSet::new, |frame| {
            owners(frame, target, &self.source, peers.values())
                .into_iter()
                .map(|peer| peer.instance_id.clone())
                .collect()
        })
    }

    pub(super) fn record_nonce(&self, nonce: crate::ids::FocusNonce) {
        if let Some(lease) = &self.lease {
            self.jumps.record_nonce(&lease.stamp, nonce);
        }
    }

    pub(super) fn supersede(&self) {
        self.jumps.supersede(&self.subscribers, &self.diag);
    }

    pub(super) fn request<T>(&self, request: impl FnOnce() -> T) -> Option<T> {
        match &self.lease {
            Some(lease) => {
                self.trace_stage("request_waiting");
                let result = self
                    .jumps
                    .request(&lease.stamp, || {
                        self.trace_stage("request_started");
                        lease.stamp.is_current().then(request)
                    })
                    .flatten();
                if result.is_none() {
                    self.trace_stage("request_superseded");
                }
                result
            }
            None => Some(request()),
        }
    }

    pub(super) fn new(
        subscribers: Subscribers,
        source: SidebarInstanceId,
        diag: DiagSink,
        jumps: Arc<JumpHost>,
        views: Arc<super::views::ViewsHandle>,
    ) -> Self {
        Self {
            source_view: None,
            subscribers,
            source,
            fit: None,
            diag,
            jumps,
            views,
            lease: None,
            push_layout: true,
        }
    }

    pub(super) fn clicked(&self) -> Option<Instant> {
        self.lease.as_ref().map(|lease| lease.clicked)
    }

    pub(super) fn is_current(&self) -> bool {
        self.lease
            .as_ref()
            .is_none_or(|lease| lease.stamp.is_current())
    }

    pub(super) fn take_push(&self) -> Option<FocusPush> {
        self.jumps.take(&self.source)
    }

    pub(super) fn paint_hold_until(
        &self,
        nonce: Option<crate::ids::FocusNonce>,
        now: Instant,
    ) -> Option<Instant> {
        self.jumps.paint_hold_until(&self.source, nonce, now)
    }

    pub(super) fn accepts(&self, nonce: Option<crate::ids::FocusNonce>, now: Instant) -> bool {
        self.jumps.accepts(&self.source, nonce, now)
    }

    pub(super) fn accepts_intent(&self, nonce: crate::ids::FocusNonce, now: Instant) -> bool {
        self.jumps.accepts_intent(nonce, now)
    }

    pub(super) fn paint_fence(
        &self,
        nonce: Option<crate::ids::FocusNonce>,
        now: Instant,
    ) -> Option<impl Fn() -> bool + use<>> {
        self.jumps.paint_fence(&self.source, nonce, now)
    }

    pub(super) fn lands_on(&self, pane: &PaneId, now: Instant) -> bool {
        self.jumps.lands_on(pane, now)
    }

    pub(in crate::sidebar_pane) fn with_fit(mut self, fit: Option<FitView>) -> Self {
        self.fit = fit;
        self
    }

    /// Dispatch the jump to `anchor` once its push wait ends. `vet` runs after that last
    /// wait and before the dispatch, outside the click-ordered gate, and its `Some` answer
    /// ends the jump in place of the dispatch.
    pub(in crate::sidebar_pane) fn dispatch<T>(
        &self,
        anchor: FocusAnchor,
        clicked: Instant,
        vet: impl FnOnce() -> Option<T>,
        dispatch: impl FnOnce() -> T,
    ) -> Option<T> {
        self.vetted_dispatch_with(
            anchor,
            clicked,
            vet,
            dispatch,
            Instant::now,
            |rx, timeout| rx.recv_timeout(timeout),
            true,
        )
    }

    #[cfg(test)]
    fn dispatch_with<T>(
        &self,
        anchor: FocusAnchor,
        clicked: Instant,
        dispatch: impl FnOnce() -> T,
        now: impl FnMut() -> Instant,
        receive: impl FnMut(&Receiver<PushPeer>, Duration) -> Result<PushPeer, RecvTimeoutError>,
    ) -> Option<T> {
        self.vetted_dispatch_with(anchor, clicked, || None, dispatch, now, receive, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn vetted_dispatch_with<T>(
        &self,
        anchor: FocusAnchor,
        clicked: Instant,
        vet: impl FnOnce() -> Option<T>,
        dispatch: impl FnOnce() -> T,
        mut now: impl FnMut() -> Instant,
        mut receive: impl FnMut(&Receiver<PushPeer>, Duration) -> Result<PushPeer, RecvTimeoutError>,
        detach_late_reports: bool,
    ) -> Option<T> {
        if !self.is_current() {
            self.trace_stage("push_superseded");
            return None;
        }
        if !self.push_layout {
            self.record_nonce(anchor.nonce);
            if let Some(verdict) = vet() {
                self.release();
                return Some(verdict);
            }
            let result = self.request(dispatch);
            self.release();
            return result;
        }
        let (sent, until, fit_ms, rx, traces) = self.push(&anchor, clicked, &mut now)?;
        if !self.is_current() && traces.is_empty() {
            self.trace_stage("push_superseded");
            return None;
        }
        let mut reports = Vec::new();
        let mut outcome = wait_for_paint(
            until,
            &mut now,
            |timeout| {
                if !self.is_current() {
                    return Err(RecvTimeoutError::Disconnected);
                }
                receive(&rx, timeout)
            },
            &mut reports,
        );
        let verdict = self.is_current().then(vet).flatten();
        let decided = now();
        let (result, dispatched) = if let Some(verdict) = verdict {
            self.release();
            (Some(verdict), None)
        } else if self.is_current() {
            let result = dispatch();
            let dispatched = now();
            self.release();
            (Some(result), Some(dispatched))
        } else {
            outcome = PushOutcome::Superseded;
            self.release();
            (None, None)
        };
        let mut tail = PushHandshakeTail {
            diag: self.diag.clone(),
            nonce: anchor.nonce,
            target: anchor.pane_id,
            outcome,
            budget_ms: duration_millis(until.saturating_duration_since(sent)),
            lead_ms: Some(duration_millis(sent.duration_since(clicked))),
            fit_ms,
            decided_ms: duration_millis(decided.duration_since(sent)),
            dispatched_ms: dispatched
                .map(|dispatched| duration_millis(dispatched.duration_since(sent))),
            traces,
        };
        let horizon = sent + REPORT_HORIZON;
        if detach_late_reports {
            for report in reports {
                tail.merge_report(report);
            }
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    Ok(report) => tail.merge_report(report),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected || !tail.needs_more_reports() || Instant::now() >= horizon {
                tail.emit();
            } else {
                // Collect late diagnostic peer reports off `rimz-focus` so a
                // held peer never stalls subsequent clicks behind REPORT_HORIZON.
                let slot = Arc::new(std::sync::Mutex::new(Some(tail)));
                let worker_slot = Arc::clone(&slot);
                let spawned = std::thread::Builder::new()
                    .name("rimz-push-trace".into())
                    .spawn(move || {
                        let Some(mut tail) = worker_slot
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .take()
                        else {
                            return;
                        };
                        while tail.needs_more_reports() {
                            let remaining = horizon.saturating_duration_since(Instant::now());
                            if remaining.is_zero() {
                                break;
                            }
                            match rx.recv_timeout(remaining) {
                                Ok(report) => tail.merge_report(report),
                                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                                    break;
                                }
                            }
                        }
                        tail.emit();
                    });
                if spawned.is_err()
                    && let Some(tail) = slot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take()
                {
                    tail.emit();
                }
            }
        } else {
            while let Ok(report) = receive(&rx, horizon.saturating_duration_since(now())) {
                reports.push(report);
            }
            for report in reports {
                tail.merge_report(report);
            }
            tail.emit();
        }
        result
    }

    pub(super) fn push(
        &self,
        anchor: &FocusAnchor,
        clicked: Instant,
        mut now: impl FnMut() -> Instant,
    ) -> Option<PushReceipt> {
        let lease = self.lease.as_ref()?;
        let started = now();
        let expected_panes = self.fit.as_ref().and_then(|fit| fit(anchor)).map(Arc::new);
        let record = self.views.read();
        let peers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let owners = record
            .fold
            .as_ref()
            .and_then(|fold| fold.frame.as_deref())
            .map_or_else(Vec::new, |frame| {
                owners(frame, &anchor.pane_id, &self.source, peers.values())
            });
        let (tx, rx) = channel();
        let ack = PushAck::new(tx);
        let mut traces = Vec::with_capacity(owners.len());
        let sent = now();
        let until = self.jumps.paint_until(clicked);
        let owner_ids = owners.iter().map(|peer| peer.instance_id.clone()).collect();
        self.jumps
            .register_wait(&lease.stamp, &ack, anchor.nonce, owner_ids);
        if let Some(first) = owners.first() {
            self.jumps.name_landing(&lease.stamp, &first.own_pane, sent);
        }
        for peer in &owners {
            if !self.is_current() {
                break;
            }
            let mut push = FocusPush::new(
                anchor.clone(),
                ack.clone(),
                peer.instance_id.clone(),
                sent,
                until,
                lease.stamp.clone(),
            );
            push.expected_panes = expected_panes.clone();
            push.source_view = self.source_view;
            let mut trace = push.peer.clone();
            self.jumps.offer(push);
            trace.delivery = match peer.wake.try_send(Wakeup::Tick) {
                Ok(()) | Err(TrySendError::Full(_)) => PushDelivery::Sent,
                Err(TrySendError::Disconnected(_)) => {
                    self.jumps.forget(&peer.instance_id);
                    PushDelivery::InboxClosed
                }
            };
            traces.push(trace);
        }
        let unresolved = owners.is_empty();
        drop(peers);
        drop(ack);
        if unresolved {
            self.trace_stage("owner_unresolved");
        }
        let fit_ms = self
            .fit
            .as_ref()
            .map(|_| duration_millis(sent.duration_since(started)))
            .filter(|elapsed| *elapsed != 0);
        Some((sent, until, fit_ms, rx, traces))
    }
}

/// The subscribers other than `source` that own `target` in `frame`, in the target tab's
/// pane order: each passes the peer's own rule (`SidebarOwnView::from_frame` read through
/// `own_tab_viewed`). A target no tab lists has no owner.
fn owners<'a>(
    frame: &PaneFrame,
    target: &PaneId,
    source: &SidebarInstanceId,
    subscribers: impl Iterator<Item = &'a Subscriber> + Clone,
) -> Vec<&'a Subscriber> {
    let Some(tab) = frame
        .tabs
        .iter()
        .find(|tab| tab.panes.iter().any(|pane| pane.pane_id == *target))
    else {
        return Vec::new();
    };
    tab.panes
        .iter()
        .flat_map(|pane| {
            subscribers
                .clone()
                .filter(move |peer| peer.own_pane == pane.pane_id && peer.instance_id != *source)
        })
        .filter(|peer| {
            SidebarOwnView::from_frame(&peer.own_pane, frame).is_some_and(|view| {
                super::loop_state::own_tab_viewed(
                    std::slice::from_ref(target),
                    &view,
                    &peer.own_pane,
                )
            })
        })
        .collect()
}

fn wait_for_paint(
    until: Instant,
    mut now: impl FnMut() -> Instant,
    mut receive: impl FnMut(Duration) -> Result<PushPeer, RecvTimeoutError>,
    reports: &mut Vec<PushPeer>,
) -> PushOutcome {
    loop {
        let remaining = until.saturating_duration_since(now());
        if remaining.is_zero() {
            return PushOutcome::TimedOut;
        }
        let result = receive(remaining);
        let expired = now() >= until;
        match result {
            Ok(report) => {
                let painted = matches!(
                    report.verdict,
                    Some(PushVerdict::Painted | PushVerdict::Displaced)
                );
                reports.push(report);
                if expired {
                    return PushOutcome::TimedOut;
                }
                if painted {
                    return PushOutcome::Painted;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return if expired {
                    PushOutcome::TimedOut
                } else {
                    PushOutcome::Released
                };
            }
            Err(RecvTimeoutError::Timeout) => return PushOutcome::TimedOut,
        }
    }
}

struct PushHandshakeTail {
    diag: DiagSink,
    nonce: crate::ids::FocusNonce,
    target: PaneId,
    outcome: PushOutcome,
    budget_ms: u64,
    lead_ms: Option<u64>,
    fit_ms: Option<u64>,
    decided_ms: u64,
    dispatched_ms: Option<u64>,
    traces: Vec<PushPeer>,
}

impl PushHandshakeTail {
    fn merge_report(&mut self, mut report: PushPeer) {
        if report
            .finished_ms
            .is_some_and(|finished| finished >= duration_millis(REPORT_HORIZON))
        {
            return;
        }
        if let Some(trace) = self
            .traces
            .iter_mut()
            .find(|trace| trace.instance_id == report.instance_id)
        {
            report.delivery = trace.delivery;
            *trace = report;
        }
    }

    fn needs_more_reports(&self) -> bool {
        self.traces
            .iter()
            .any(|trace| trace.delivery == PushDelivery::Sent && trace.verdict.is_none())
    }

    fn emit(self) {
        self.diag.trace_focus(
            FocusTraceEvent::PushHandshake {
                nonce: self.nonce,
                target: self.target,
                outcome: self.outcome,
                budget_ms: self.budget_ms,
                lead_ms: self.lead_ms,
                fit_ms: self.fit_ms,
                decided_ms: self.decided_ms,
                dispatched_ms: self.dispatched_ms,
                peers: self.traces,
            },
            HashSet::new(),
        );
    }
}

#[cfg(test)]
mod tests;
