//! Portable reconciliation state advanced by the attachment painting a view.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;

use jiff::Timestamp;

use crate::MuxName;
use crate::diag::record::DiagEvent;
use crate::ids::{FocusNonce, PaneId};
use crate::mux::focus_anchor::{
    FocusAnchor, FocusObservation, FocusObservationOutcome, FocusOrigin, FocusPresentation,
};
use crate::sidebar::event_store::EventStore;
use crate::sidebar::fuse::{focus_intent_confirmed_from, fuse_owned};
use crate::sidebar::observe;
use crate::sidebar::read_marks::ReadMarks;
use crate::sidebar::timing::{FOCUS_MARKER_TMUX_DWELL, FOCUS_MARKER_ZELLIJ_DWELL, TAB_READ_DWELL};
use crate::sidebar::unread::UnreadClearCause;
use crate::sidebar_pane::render::{self, ViewState, ViewportIntent};
use crate::store::snapshot::{HeldRank, SidebarOwnView, SidebarRow, SidebarSnapshot};

use super::clock::LoopClock;
use super::fetch::{FetchUpdate, FoldInputs, SnapshotSource};
use super::gate::{GateState, apply_gate};
use super::health::Health;
use super::layout_freeze;
use super::loop_state::own_tab_viewed;
use super::selection::{
    reconcile_selection, reconcile_selection_with_previous, set_make_up_filter,
};
use super::state::{
    FetchDiagnostics, ReadClear, apply_manual_unread_guard, compute_next_state, fetch_diagnostics,
    read_receipt_for_row, read_receipts_for_tab, read_row_ids_of_pane, session_focus_baseline,
    set_rows_unread,
};
use super::timing::frame_clock;

/// How long a view remembers a row new to it, on the fold clock: the focus reaching the row
/// inside this window reveals it.
const BIRTH_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

pub(super) struct ReadContext<'a> {
    pub(super) own_pane: &'a PaneId,
    pub(super) marks: &'a ReadMarks,
    pub(super) now: Timestamp,
    pub(super) at: Instant,
}

pub(super) struct SelectionFold<'a> {
    /// The previously presented snapshot. On a view's first fetch it has no rows,
    /// so a rule that compares with it states and tests what it does on that fetch.
    pub(super) previous: &'a SidebarSnapshot,
    pub(super) selected: Option<PaneId>,
    pub(super) focused: Option<PaneId>,
    pub(super) held_panes: Vec<PaneId>,
    pub(super) cleared: bool,
    pub(super) filter: Option<crate::sidebar_pane::view::BodyLens>,
    pub(super) mux: MuxName,
    pub(super) clock: &'a LoopClock,
    pub(super) now: Instant,
    pub(super) parked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusFailureEffect {
    None,
    NoticeOnly,
    RolledBack,
}

#[derive(Clone, Copy)]
pub(super) enum FocusMarker {
    Dwelling(Instant),
    Ready,
}

#[derive(Clone)]
pub(super) struct FocusRollback {
    pub(super) input: FocusNonce,
    pub(super) dispatched_nonce: Option<FocusNonce>,
    pub(super) anchor_before_input: Option<FocusNonce>,
    pub(super) observed_nonce: Option<FocusNonce>,
    pub(super) started_at_ms: u64,
    pub(super) target: PaneId,
    pub(super) baseline: Option<PaneId>,
    pub(super) current_card: Option<PaneId>,
    pub(super) previous_card: Option<PaneId>,
    pub(super) older_cards: Vec<PaneId>,
    pub(super) entry_focus: Option<PaneId>,
    pub(super) label: String,
    /// The agent a card focus is aimed at, read from the reducing snapshot; `None` for a
    /// process card and for `q`, which the worker focuses without a hosting read.
    pub(super) agent: Option<super::focus::CardAgent>,
}

#[derive(Clone)]
pub(super) struct ViewContext {
    pub(super) current: SidebarSnapshot,
    pub(super) anim_start: Instant,
    /// Full pulled truth retained only while an overlay, focus fence, or gate
    /// hold can outlive its source. The steady overlay-free path moves the pull
    /// directly into `current` and keeps only the compact projections below.
    pub(super) overlay_baseline: Option<SidebarSnapshot>,
    pub(super) own_view_pane: Option<PaneId>,
    pub(super) last_focus_observation: FocusObservation,
    pub(super) observation: Option<Arc<observe::FrameSig>>,
    pub(super) fold_inputs: Option<Arc<FoldInputs>>,
    pub(super) observed_anchor: Option<(Instant, Option<FocusAnchor>)>,
    pub(super) last_folded_focus_intent: Option<FocusNonce>,
    pub(super) live_focus_source: Option<FocusNonce>,
    pub(super) focus_landing: Option<(FocusAnchor, Instant)>,
    // Intent adoption can replace the hold-last baseline before dispatch fails.
    pub(super) focus_rollback: Option<FocusRollback>,
    pub(super) pending_input_focus: Option<PaneId>,
    pub(super) focus_marker: Option<FocusMarker>,
    pub(super) retired_anchor: Option<(Instant, u64)>,
    pub(super) retired_anchor_nonce: Option<FocusNonce>,
    pub(super) fenced_anchor_nonce: Option<FocusNonce>,
    pub(super) rollback_refold_pending: bool,
    pub(super) filter_observed_at: Option<Instant>,
    pub(super) last_pulled_rows: usize,
    /// Deadline for the tab-view read sweep: armed when the own tab comes on
    /// screen, disarmed when it leaves. The sweep fires on the first fold at or
    /// past it while the tab is still viewed, so a pass-through never clears
    /// siblings. `None` when no dwell is pending.
    pub(super) tab_read_dwell_until: Option<Instant>,
    pub(super) confirmed_focus_intent_ms: u64,
    pub(super) health: Health,
    pub(super) gate: GateState,
    // Active keys are bounded by client focuses; released keys by row panes and the timed freeze.
    pub(super) held_ranks: HashMap<PaneId, HeldRank>,
    pub(super) released_ranks: HashMap<PaneId, HeldRank>,
    /// The publication revision of the last routed frame this view composed, set in the views
    /// lock step that moves `layout_sequence`, so a reader never sees a reduction before the
    /// frame that lays it out.
    pub(super) composed_revision: u64,
}

impl ViewContext {
    pub(super) fn new(current: SidebarSnapshot, now: Instant) -> Self {
        Self {
            last_focus_observation: FocusObservation::from_snapshot(&current, None),
            current,
            anim_start: now,
            overlay_baseline: None,
            own_view_pane: None,
            observation: None,
            fold_inputs: None,
            observed_anchor: None,
            last_folded_focus_intent: None,
            live_focus_source: None,
            focus_landing: None,
            focus_rollback: None,
            pending_input_focus: None,
            focus_marker: None,
            retired_anchor: None,
            retired_anchor_nonce: None,
            fenced_anchor_nonce: None,
            rollback_refold_pending: false,
            filter_observed_at: None,
            last_pulled_rows: 0,
            tab_read_dwell_until: None,
            confirmed_focus_intent_ms: 0,
            health: Health::default(),
            gate: GateState::default(),
            held_ranks: HashMap::new(),
            released_ranks: HashMap::new(),
            composed_revision: 0,
        }
    }

    pub(super) fn supersede_focus_input(&mut self, ui: &mut ViewState, input: FocusNonce) {
        if self
            .focus_rollback
            .take_if(|rollback| rollback.input == input)
            .is_none()
        {
            return;
        }
        self.pending_input_focus = None;
        ui.browse = None;
    }

    pub(super) fn acknowledge_focus_input(&mut self, input: FocusNonce, nonce: FocusNonce) {
        if let Some(rollback) = self
            .focus_rollback
            .as_mut()
            .filter(|rollback| rollback.input == input)
        {
            rollback.dispatched_nonce = Some(nonce);
        }
    }

    pub(super) fn set_own_view(&mut self, own_pane: &PaneId, own_view: Option<SidebarOwnView>) {
        if self.current.own_view == own_view
            && self.own_view_pane.as_ref() == Some(own_pane)
            && self
                .overlay_baseline
                .as_ref()
                .is_none_or(|baseline| baseline.own_view == own_view)
        {
            return;
        }
        self.own_view_pane = Some(own_pane.clone());
        if let Some(baseline) = &mut self.overlay_baseline {
            baseline.own_view = own_view.clone();
        }
        self.current.own_view = own_view;
        let baseline = self.overlay_baseline.as_ref().unwrap_or(&self.current);
        self.last_focus_observation = FocusObservation::from_snapshot(baseline, Some(own_pane));
    }

    fn accepts_focus_anchor(&self, anchor: &FocusAnchor, own_pane: Option<&PaneId>) -> bool {
        self.retired_anchor_nonce != Some(anchor.nonce)
            && own_pane.is_none_or(|own| {
                own == &anchor.pane_id
                    || self
                        .current
                        .own_view
                        .as_ref()
                        .is_some_and(|view| view.working_pane_ids.contains(&anchor.pane_id))
                    || self.pending_input_focus.as_ref() == Some(&anchor.pane_id)
                    || self.live_focus_source == Some(anchor.nonce)
            })
    }

    pub(super) fn observe_focus_anchor(
        &mut self,
        session: &str,
        observed: Instant,
        loaded: Option<FocusAnchor>,
        own_pane: Option<&PaneId>,
    ) -> Option<FocusAnchor> {
        let accepts = |anchor: &FocusAnchor| {
            anchor.session_name == session && self.accepts_focus_anchor(anchor, own_pane)
        };
        if let Some(inputs) = &self.fold_inputs {
            if let Some((observed, anchor)) = &self.observed_anchor
                && inputs.sampled_at <= *observed
            {
                return anchor.as_ref().filter(|anchor| accepts(anchor)).cloned();
            }
            let anchor = inputs
                .anchor
                .as_ref()
                .filter(|anchor| accepts(anchor))
                .cloned();
            self.observed_anchor = Some((inputs.sampled_at, anchor.clone()));
            return anchor;
        }
        let anchor = loaded.filter(accepts);
        if anchor.is_none()
            && let Some((_, Some(previous))) = &self.observed_anchor
        {
            self.retired_anchor = Some((observed, previous.issued_at_ms));
        }
        self.observed_anchor = Some((observed, anchor.clone()));
        anchor
    }

    /// Whether this view's active pick or rollback belongs to the focus anchor
    /// identified by `(pane, nonce)`.
    pub(super) fn matches_focus_anchor(&self, pane: &PaneId, nonce: FocusNonce) -> bool {
        match &self.focus_rollback {
            Some(rollback) => {
                rollback.dispatched_nonce == Some(nonce)
                    || (rollback.dispatched_nonce.is_none()
                        && Some(nonce) != rollback.anchor_before_input
                        && rollback.target == *pane)
            }
            None => self.pending_input_focus.as_ref() == Some(pane),
        }
    }

    pub(super) fn focus_anchor_deadline_remaining(
        &self,
        now_ms: u64,
    ) -> Option<std::time::Duration> {
        let ttl_ms = crate::mux::focus_anchor::FOCUS_ANCHOR_FRESH.as_millis() as u64;
        if let Some((_, Some(anchor))) = &self.observed_anchor
            && self.fenced_anchor_nonce != Some(anchor.nonce)
            && self.accepts_focus_anchor(anchor, self.own_view_pane.as_ref())
            && (self.matches_focus_anchor(&anchor.pane_id, anchor.nonce)
                || anchor.origin == FocusOrigin::AutomaticRepair)
        {
            let stamp_ms = anchor.applied_at_ms.unwrap_or(anchor.issued_at_ms);
            let bound_ms = stamp_ms.saturating_add(ttl_ms).saturating_add(1);
            return Some(std::time::Duration::from_millis(
                bound_ms.saturating_sub(now_ms),
            ));
        }
        // Only an active pending pick with a rollback has a pre-anchor expiry transition in
        // `pending_focus_intent`; a rollback left behind after its pick landed must not arm a
        // timer that nothing disarms.
        self.pending_input_focus.as_ref()?;
        let rollback = self.focus_rollback.as_ref()?;
        let bound_ms = rollback.started_at_ms.saturating_add(ttl_ms);
        Some(std::time::Duration::from_millis(
            bound_ms.saturating_sub(now_ms),
        ))
    }

    pub(super) fn pending_focus_intent(
        &mut self,
        ui: &mut ViewState,
        anchor: Option<&FocusAnchor>,
        frame: Option<&crate::sidebar::frame::PaneFrame>,
        events: &EventStore,
        now_ms: u64,
    ) -> (Option<FocusPresentation>, Option<FocusObservationOutcome>) {
        if self.pending_input_focus.is_some() && self.focus_rollback.is_some() {
            if let Some(rollback) = &mut self.focus_rollback
                && let Some(anchor) = anchor
                && Some(anchor.nonce) != rollback.anchor_before_input
                && anchor.pane_id == rollback.target
            {
                rollback.observed_nonce = Some(anchor.nonce);
            }
            let matching_anchor = anchor
                .is_some_and(|anchor| self.matches_focus_anchor(&anchor.pane_id, anchor.nonce));
            let release = self.focus_rollback.as_ref().is_some_and(|rollback| {
                // Keep `pending_input_focus` and `focus_rollback` alive while the
                // matching anchor is still open so observation-bound failures can
                // roll back; release unacked picks with no matching anchor at the
                // focus-anchor bound (2.5 s).
                let expired = now_ms.saturating_sub(rollback.started_at_ms)
                    >= crate::mux::focus_anchor::FOCUS_ANCHOR_FRESH.as_millis() as u64;
                // Sidebar anchors carry a separate input stamp, even if dispatch lags.
                // An ack can beat its sample, and an equal millisecond cannot order inputs;
                // wait for our nonce or a strictly newer anchor.
                let replaced = rollback.dispatched_nonce.is_some_and(|nonce| {
                    anchor.is_none_or(|anchor| anchor.nonce != nonce)
                        && (rollback.observed_nonce == Some(nonce)
                            || anchor.is_some_and(|anchor| {
                                Some(anchor.nonce) != rollback.anchor_before_input
                                    && anchor.input_at_ms.unwrap_or(anchor.issued_at_ms)
                                        > rollback.started_at_ms
                            }))
                });
                (!matching_anchor && expired) || replaced
            });
            if release {
                self.pending_input_focus = None;
                self.focus_rollback = None;
                ui.browse = None;
            }
        }
        let Some(anchor) = anchor else {
            // A live retirement must fence an older cut's focus observation,
            // not revive either the intent or the pre-jump selection.
            let presentation = self
                .fold_inputs
                .as_ref()
                .filter(|inputs| {
                    self.retired_anchor
                        .as_ref()
                        .is_some_and(|(retired, issued_at_ms)| {
                            inputs.sampled_at <= *retired
                                && !events.has_focus_since(*issued_at_ms, now_ms)
                        })
                })
                .map(|_| FocusPresentation::Fence);
            return (presentation, None);
        };
        let observation = observation_with_frame(&self.last_focus_observation, frame);
        let outcome = if focus_intent_confirmed_from(&observation, events, anchor, now_ms) {
            FocusObservationOutcome::Confirmed
        } else {
            let in_frame = frame.is_some_and(|frame| {
                frame
                    .tabs
                    .iter()
                    .any(|tab| tab.panes.iter().any(|pane| pane.pane_id == anchor.pane_id))
            });
            crate::mux::focus_anchor::observation_outcome_from(
                anchor,
                &observation,
                in_frame,
                now_ms,
            )
        };
        let release_pick = |ctx: &mut Self, ui: &mut ViewState| {
            if ctx.matches_focus_anchor(&anchor.pane_id, anchor.nonce) {
                ctx.pending_input_focus = None;
                ctx.focus_rollback = None;
                ui.browse = None;
            }
        };
        match outcome {
            FocusObservationOutcome::Present => (
                Some(FocusPresentation::Target(Box::new(anchor.clone()))),
                None,
            ),
            FocusObservationOutcome::Fence => {
                self.fenced_anchor_nonce = Some(anchor.nonce);
                release_pick(self, ui);
                (Some(FocusPresentation::Fence), None)
            }
            FocusObservationOutcome::Confirmed => {
                if anchor.origin == FocusOrigin::User {
                    self.confirmed_focus_intent_ms = anchor.issued_at_ms;
                    return (None, None);
                }
                (None, Some(outcome))
            }
            FocusObservationOutcome::Superseded | FocusObservationOutcome::Invalidated => {
                release_pick(self, ui);
                (None, Some(outcome))
            }
            FocusObservationOutcome::Failed(_) => (None, Some(outcome)),
        }
    }

    pub(super) fn apply_focus_anchor(
        &mut self,
        ui: &mut ViewState,
        anchor: &FocusAnchor,
        clock: &LoopClock,
    ) -> bool {
        let now_ms = clock.now_ms();
        let presentation_at_ms = anchor.applied_at_ms.unwrap_or(anchor.issued_at_ms);
        if self
            .current
            .row_owning_pane(&anchor.pane_id)
            .and_then(|row| row.pane.as_ref())
            .is_some_and(|pane| ui.selected_pane.as_ref() == Some(&pane.pane_id))
            && anchor.issued_at_ms > ui.last_focus_anchor_ms
            && crate::mux::focus_anchor::is_fresh(presentation_at_ms, now_ms)
        {
            self.focus_landing = anchor
                .placement
                .as_ref()
                .map(|_| (anchor.clone(), clock.now()));
            if let Some(placement) = &anchor.placement {
                ui.request(ViewportIntent::Jump(placement.clone()));
            }
            if let Some(order) = &anchor.order
                && self.live_focus_source != Some(anchor.nonce)
            {
                layout_freeze::adopt_shared_order(
                    ui,
                    &mut self.current,
                    order.clone(),
                    Some(now_ms as i64),
                );
            }
            ui.last_focus_anchor_ms = anchor.issued_at_ms;
        }
        if self.confirmed_focus_intent_ms == anchor.issued_at_ms {
            // A focus event can confirm before the held clients catch up. Keep the input
            // identity until its pending pick releases, including for a delayed dispatch ack.
            if self.pending_input_focus.is_none()
                && self
                    .focus_rollback
                    .as_ref()
                    .is_some_and(|request| request.target == anchor.pane_id)
            {
                self.focus_rollback = None;
            }
            self.confirmed_focus_intent_ms = 0;
            self.retired_anchor_nonce = Some(anchor.nonce);
            return true;
        }
        false
    }

    pub(super) fn retire_anchor(&mut self, anchor: &FocusAnchor, retired: Instant) {
        self.retired_anchor_nonce = Some(anchor.nonce);
        if self.confirmed_focus_intent_ms == anchor.issued_at_ms {
            self.confirmed_focus_intent_ms = 0;
        }
        match &self.observed_anchor {
            Some((_, Some(current))) if current.nonce != anchor.nonce => return,
            Some((_, Some(_))) | None => {
                self.observed_anchor = Some((retired, None));
            }
            // Already observed absent by a newer cut; avoid advancing the stamp
            // past any newer `fold_inputs` sample not yet folded into this view.
            Some((_, None)) => {}
        }
        if self
            .retired_anchor
            .is_none_or(|(_, previous)| anchor.issued_at_ms >= previous)
        {
            self.retired_anchor = Some((retired, anchor.issued_at_ms));
        }
    }

    /// Clear any matching pending pick and undo a matching optimistic jump on
    /// failure, recording the failure notice whether a rollback existed or only
    /// `pending_input_focus` matched.
    pub(super) fn apply_focus_failure(
        &mut self,
        state: &mut ViewState,
        target: &PaneId,
        now: Instant,
    ) -> FocusFailureEffect {
        let pending_matched = self.pending_input_focus.as_ref() == Some(target);
        if pending_matched {
            self.pending_input_focus = None;
        }
        if self.roll_back_focus(state, target, now) {
            return FocusFailureEffect::RolledBack;
        }
        if pending_matched {
            state.notice = Some(render::PaneNotice::Failed {
                action: crate::diag::record::SidebarKeyAction::Focus,
            });
            return FocusFailureEffect::NoticeOnly;
        }
        FocusFailureEffect::None
    }

    /// Undo this view's optimistic jump to `target` and record the failed-focus
    /// notice; returns `false` when this view did not dispatch it.
    pub(super) fn roll_back_focus(
        &mut self,
        state: &mut ViewState,
        target: &PaneId,
        now: Instant,
    ) -> bool {
        let Some(rollback) = self
            .focus_rollback
            .take_if(|request| request.target == *target)
        else {
            return false;
        };
        state.baseline_pane = rollback.baseline;
        state.current_card = rollback.current_card;
        state.previous_card = rollback.previous_card;
        state.older_cards = rollback.older_cards;
        state.entry_focus = rollback.entry_focus;
        state.entry_cursor = state.entry_focus.clone().map(render::EntryCursor::SubAgent);
        state.browse = None;
        state.notice = Some(render::PaneNotice::Failed {
            action: crate::diag::record::SidebarKeyAction::Focus,
        });
        state.request(ViewportIntent::DropJump);
        self.focus_landing = None;
        // Dispatch removed the failed intent. Fence older retained cuts from reviving it,
        // but do not fence the pulled baseline that the failed jump must restore.
        self.observed_anchor = Some((now, None));
        self.retired_anchor = None;
        true
    }

    pub(super) fn fuse_pulled(
        &mut self,
        pulled: SidebarSnapshot,
        events: EventStore,
        intent: Option<&FocusPresentation>,
        now_ms: u64,
    ) -> (SidebarSnapshot, Option<u64>) {
        let (snapshot, baseline, sent_at_ms) = fuse_owned(pulled, events, intent, now_ms);
        self.overlay_baseline = baseline;
        (snapshot, sent_at_ms)
    }

    /// Commit one fetch outcome through the gate. `departed` names the panes a tab close
    /// departed, which the outcome lacks by design ([`super::views::Latest`]).
    ///
    /// A clock-only delivery never reaches this, so view state that must advance with time
    /// while content stands still is fed from `PaneState::reduce_snapshot`, which every
    /// delivery passes.
    pub(super) fn commit_fetch(
        &mut self,
        update: FetchUpdate,
        ui: &mut ViewState,
        departed: &[PaneId],
        now: Timestamp,
    ) -> (SidebarSnapshot, bool, Vec<DiagEvent>) {
        let (snapshot, source) = match update {
            FetchUpdate::Snapshot {
                snapshot, source, ..
            } => (Ok(*snapshot), Some(source)),
            FetchUpdate::Failed { error } => (Err(error), None),
            FetchUpdate::Shared { .. } => unreachable!("unwrapped before application"),
            FetchUpdate::Fold { .. } => unreachable!("projected at take"),
            FetchUpdate::Unchanged { .. } => {
                unreachable!("clock-only delivery bypasses the content path")
            }
        };
        // The gate compares the incoming snapshot against the last frame we actually
        // committed; `current` still holds it until we overwrite it below.
        let fetch_was_ok = snapshot.is_ok();
        let fetch_failure = snapshot.as_ref().err().cloned();
        let producer_verdict = source == Some(SnapshotSource::Produced);
        let mut computed = compute_next_state(snapshot, &self.current, &self.health, now);
        if fetch_was_ok && !producer_verdict {
            // Published fast folds are paintable data, not a producer-health
            // verdict. Only a completed produce can recover the refresh episode,
            // so frameless/status-only folds cannot mask repeated pane-read failure.
            computed.health = self.health.clone();
        }
        let incoming_panes_produced_at_ms = computed.snapshot.panes_produced_at_ms;
        // A frame that lacks only departed panes is their tab's close, so the gate compares it
        // against the committed frame less those panes, and an empty one commits.
        let explained = departed
            .iter()
            .any(|pane| self.current.row_owning_pane(pane).is_some())
            .then(|| {
                let mut prev = self.current.clone();
                for pane in departed {
                    prev.remove_pane_rows(pane);
                }
                prev
            });
        let prev_good = explained.as_ref().unwrap_or(&self.current);
        let (state, next_gate, rejected, released_via_escape_hatch, rejected_snapshot) =
            apply_gate(computed, fetch_was_ok, prev_good, &self.gate, now);
        if self.overlay_baseline.is_none() {
            self.overlay_baseline = rejected_snapshot;
        }
        let diagnostics = fetch_diagnostics(FetchDiagnostics {
            prev_snapshot: &self.current,
            incoming_panes_produced_at_ms,
            next_snapshot: &state.snapshot,
            prev_health: &self.health,
            next_health: &state.health,
            prev_gate: &self.gate,
            next_gate: &next_gate,
            fetch_failure,
            rejected,
            released_via_escape_hatch,
            now,
        });
        self.gate = next_gate;
        self.health = state.health;
        let previous = std::mem::replace(&mut self.current, state.snapshot);
        if self.health.alert.is_some() {
            ui.toggles.search_draft = None;
        }
        (previous, rejected, diagnostics)
    }

    pub(super) fn read_receipts(
        &mut self,
        ui: &mut ViewState,
        context: &ReadContext<'_>,
    ) -> (Option<PaneId>, ReadClear) {
        let ReadContext {
            own_pane,
            marks,
            now,
            ..
        } = *context;
        let focused_pane = session_focus_baseline(&self.current, own_pane);
        let viewing_register_pane = self
            .current
            .focused_pane
            .as_ref()
            .is_some_and(|pane| self.current.viewed_panes.contains(pane));
        let focused_row_ids = self
            .current
            .focused_pane
            .as_ref()
            .filter(|_| focused_pane.is_some() && viewing_register_pane)
            .map(|pane| read_row_ids_of_pane(&self.current, pane))
            .unwrap_or_default();
        let mut clear = ReadClear::default();
        for row_id in &focused_row_ids {
            clear.merge(read_receipt_for_row(
                &self.current,
                Some(row_id),
                UnreadClearCause::Focus,
                marks,
                now,
            ));
        }
        self.sweep_tab_read_receipts(ui, &focused_row_ids, context, &mut clear);
        apply_manual_unread_guard(ui, &focused_row_ids, &mut clear);
        set_rows_unread(&mut self.current, &clear.ids, false);
        (focused_pane, clear)
    }

    pub(super) fn sweep_tab_read_receipts(
        &mut self,
        ui: &mut ViewState,
        focused_row_ids: &[String],
        context: &ReadContext<'_>,
        clear: &mut ReadClear,
    ) {
        let ReadContext {
            own_pane,
            marks,
            now,
            at,
        } = *context;
        let Some(view) = self.current.own_view.as_ref() else {
            return;
        };
        let now_viewing = own_tab_viewed(&self.current.viewed_panes, view, own_pane);
        let switched_in = ui.viewing_own_tab == Some(false) && now_viewing;
        ui.viewing_own_tab = Some(now_viewing);
        if !now_viewing {
            // Left the tab: a scan, not a read. Drop the pending sweep.
            self.tab_read_dwell_until = None;
        } else if switched_in {
            self.tab_read_dwell_until = Some(at + TAB_READ_DWELL);
            layout_freeze::arm_freeze(ui, now.as_millisecond());
            // Spend that accrued while hidden is not a climb the user watched:
            // unseeded rolls make this fold's `fold_spend_rolls` snap.
            ui.tally = Default::default();
            ui.cost_rolls = Default::default();
        }
        if now_viewing
            && self.tab_read_dwell_until.is_some_and(|until| at >= until)
            && let Some(view) = self.current.own_view.as_ref()
        {
            self.tab_read_dwell_until = None;
            clear.merge(read_receipts_for_tab(
                &self.current,
                &view.working_pane_ids,
                focused_row_ids,
                marks,
                now,
            ));
        }
    }

    pub(super) fn reconcile_selection_and_order(
        &mut self,
        ui: &mut ViewState,
        fold: SelectionFold<'_>,
    ) -> (bool, bool) {
        let SelectionFold {
            previous,
            selected,
            focused,
            mut held_panes,
            cleared,
            filter,
            mux,
            clock,
            now,
            parked,
        } = fold;
        let now_ms = clock.timestamp_at(now).as_millisecond();
        held_panes.retain(|pane| self.current.row_owning_pane(pane).is_some());
        let mut focus_released = false;
        self.held_ranks.retain(|pane, rank| {
            if held_panes.contains(pane) {
                return true;
            }
            self.released_ranks.insert(pane.clone(), rank.clone());
            focus_released = true;
            false
        });
        self.released_ranks
            .retain(|pane, _| self.current.row_owning_pane(pane).is_some());
        for pane in &held_panes {
            if self.held_ranks.contains_key(pane) {
                continue;
            }
            let mut capture_ranks = self.released_ranks.clone();
            capture_ranks.extend(self.held_ranks.clone());
            // First fetch and new panes have no previous row: capture this fold's rank.
            if let Some(rank) = previous
                .capture_held_rank(pane, &capture_ranks)
                .or_else(|| self.current.capture_held_rank(pane, &capture_ranks))
            {
                self.held_ranks.insert(pane.clone(), rank);
            }
        }
        // Presentation sort reorders the snapshot's full row set. The layout freeze
        // below can keep this sorted order stable across a read-clear long enough
        // for the user to confirm where they landed.
        self.current.sort_groups_with_holds(&self.held_ranks);
        // Keep the viewed row visible before selection reconciliation can lose it.
        let mut deferred = layout_freeze::defer_inactive_admission(
            &mut self.current,
            previous,
            ui.selected_pane.as_ref(),
            &held_panes,
            false,
        );
        // Reconcile the highlight as part of the fold, before the next frame paints:
        // re-anchor the identity-keyed selection to its row (so a status-churn
        // reorder never slides it onto a neighbour) and re-derive the baseline from
        // the view's agreed working-pane focus. Its pending intent takes priority
        // over the sampled clients. The derivation is filtered to a non-sidebar
        // row: sidebar focus, disagreement or non-row focus derives `None` and the
        // baseline holds its last value. It is
        // deliberately blind to the make-up filter — the focused pane is real
        // however the body is narrowed, so a hidden baseline holds rather than
        // blanks.
        let derived_focus_pane = focused.is_some();
        let authoritative_filter_fold = filter.is_some();
        if let Some(filter) = filter {
            set_make_up_filter(ui, &self.current, filter);
        }
        let previous_filter = ui.toggles.make_up_filter.filter;
        let pending_pick = self
            .pending_input_focus
            .as_ref()
            .filter(|pane| ui.selected_pane.as_ref() == Some(pane))
            .cloned();
        // A delayed landing must not replace history already advanced by an input.
        let pending_history = self
            .pending_input_focus
            .as_ref()
            .map(|_| (ui.previous_card.clone(), ui.older_cards.clone()));
        reconcile_selection_with_previous(ui, &self.current, focused.clone(), Some(previous));
        if let Some((previous_card, older_cards)) = pending_history {
            ui.previous_card = previous_card;
            ui.older_cards = older_cards;
            super::selection::prune_card_history(ui, &self.current);
        }
        if let Some(pane) = pending_pick
            && focused.as_ref() != Some(&pane)
            && self.current.row_owning_pane(&pane).is_some()
        {
            ui.selected_pane = Some(pane.clone());
            ui.entry_cursor = None;
            ui.browse = Some(render::Browse {
                pane,
                baseline_at_start: ui.baseline_pane.clone(),
            });
            super::selection::anchor_selection(ui, &self.current);
        }
        if derived_focus_pane && ui.selected_pane.is_some() && ui.selected_pane != selected {
            let dwell = match mux {
                MuxName::Tmux => FOCUS_MARKER_TMUX_DWELL,
                MuxName::Zellij => FOCUS_MARKER_ZELLIJ_DWELL,
            };
            self.focus_marker = Some(FocusMarker::Dwelling(clock.now() + dwell));
        }
        if derived_focus_pane && let Some(requested) = &self.pending_input_focus {
            if self
                .current
                .row_owning_pane(requested)
                .and_then(|row| row.pane.as_ref())
                .is_some_and(|pane| focused.as_ref() == Some(&pane.pane_id))
            {
                ui.request(ViewportIntent::OwnInput);
            }
            // Fused focus can precede dispatch; only native client consensus confirms a landing.
            let landed = held_panes.as_slice() == std::slice::from_ref(requested);
            if landed || ui.selected_pane != selected {
                self.pending_input_focus = None;
            }
        }
        let interacted = cleared || ui.selected_pane != selected || focus_released;
        let held = ui.freeze.is_some();
        layout_freeze::apply_freeze(ui, &mut self.current, interacted, now_ms, parked);
        if ui.freeze.is_none() {
            self.released_ranks.clear();
        }
        deferred |= layout_freeze::defer_inactive_admission(
            &mut self.current,
            previous,
            ui.selected_pane.as_ref(),
            &held_panes,
            ui.freeze.is_some(),
        );
        if deferred {
            if let Some(hold) = &ui.freeze {
                layout_freeze::reorder_to_frozen(&mut self.current, &hold.frozen);
            } else {
                self.current.sort_presented_groups(&self.held_ranks);
            }
            super::selection::anchor_selection(ui, &self.current);
        }
        self.note_births(ui, previous, focused.as_ref(), now_ms);
        if ui.freeze.is_none()
            && let Some(filter) = ui.toggles.make_up_filter.filter
            && filter.total(&self.current.worktree_groups) == 0
        {
            ui.toggles.make_up_filter.filter = None;
            reconcile_selection(ui, &self.current, focused);
        }
        let persist_filter = authoritative_filter_fold
            && !self.current.worktree_groups.is_empty()
            && previous_filter.is_some()
            && ui.toggles.make_up_filter.filter.is_none();
        (persist_filter, held && ui.freeze.is_none())
    }

    /// Remember the rows this fold made new to a view that has painted, forget each past the
    /// birth window or gone, and reveal once the newborn card the view's derived focus sits
    /// on. A card that takes over another card's pane under a new id (a provider registration
    /// adopting its launch row) is no birth: it takes over the departed card's newborn record,
    /// unchanged, and its birth hold. A rule keyed on a row being new is tested for a process
    /// row (a new shell pane, or an agent exiting to its shell), an agent row, and an adopted id.
    fn note_births(
        &self,
        ui: &mut ViewState,
        previous: &SidebarSnapshot,
        focused: Option<&PaneId>,
        now_ms: i64,
    ) {
        let window = i64::try_from(BIRTH_WINDOW.as_millis()).unwrap_or(i64::MAX);
        let current: BTreeSet<&str> = self.current.rows().map(|row| row.id.as_str()).collect();
        let presented: BTreeSet<&str> = previous.rows().map(|row| row.id.as_str()).collect();
        // A view's first fetch, a fold before its first paint, or one after it painted only the
        // placeholder of a host with no fold yet, has no rows it presented.
        if !presented.is_empty() && ui.layout_key.is_some() {
            for row in self.current.rows() {
                if presented.contains(row.id.as_str()) {
                    continue;
                }
                if let Some(adopted) = adopted_card(previous, &current, row) {
                    if ui.birth_hold.as_deref() == Some(adopted) {
                        ui.birth_hold = Some(row.id.clone());
                    }
                    if let Some(born) = ui.newborns.remove(adopted) {
                        ui.newborns.insert(row.id.clone(), born);
                    }
                    continue;
                }
                ui.newborns
                    .entry(row.id.clone())
                    .or_insert(render::Newborn {
                        born_ms: now_ms,
                        revealed: false,
                        laid_out: false,
                    });
            }
        }
        ui.newborns.retain(|id, born| {
            now_ms.saturating_sub(born.born_ms) <= window && current.contains(id.as_str())
        });
        let Some(row) = focused
            .and_then(|pane| self.current.row_owning_pane(pane))
            .filter(|row| row.as_agent().is_some())
        else {
            return;
        };
        if let Some(born) = ui.newborns.get_mut(&row.id)
            && !born.revealed
        {
            born.revealed = true;
            ui.request(ViewportIntent::RevealBirth(row.id.clone()));
        }
    }

    pub(super) fn fold_spend_rolls(&self, ui: &mut ViewState, clock: &LoopClock) {
        let refresh_ms = self.current.theme.display.resolved_refresh_ms();
        frame_clock(clock.now(), self.anim_start, refresh_ms).stamp(ui);
        // Fold the fresh headline spend into the count-up: a higher figure starts a
        // stepped roll that the next frames paint, a reset or first value snaps,
        // and an unchanged one is a no-op that leaves a climb in flight. The live
        // overlay is the preferred target — it moves with every statusline push —
        // falling back to the walked tally on a pre-overlay snapshot. A fetch
        // carrying neither leaves the roll untouched, so a transient missing
        // snapshot never snaps the figure to zero. The serve loop paints the
        // folded state on its next frame boundary; this path never draws.
        if let Some((usd, epoch)) = render::cockpit_spend_target(&self.current) {
            let shown = ui.spend_ratchet.observe(epoch, usd);
            ui.tally.observe(shown, ui.frame_ms, refresh_ms);
        }
        // The per-card cost rolls fold beside it: live cards observe session cost,
        // while a finished cohort observes each durable seat's lifetime cost.
        // Both use the same resolved target the renderer paints, keyed by durable
        // row id, so finishing a group rolls each card up to the receipt figures.
        // A row without cost enrichment is not observed; its first cost snaps.
        ui.cost_rolls.observe(
            self.current.worktree_groups.iter().flat_map(|group| {
                group.rows.iter().filter_map(|row| {
                    render::agent_card_cost_usd(group, row).map(|usd| (row.id.clone(), usd))
                })
            }),
            ui.frame_ms,
            refresh_ms,
        );
    }
}

/// The id of the card that showed `row`'s pane in `previous` and has left the roster, when
/// `row` is a card too: the same agent adopted under a new id, not a birth.
fn adopted_card<'a>(
    previous: &'a SidebarSnapshot,
    current: &BTreeSet<&str>,
    row: &SidebarRow,
) -> Option<&'a str> {
    row.as_agent()?;
    let pane = &row.pane.as_ref()?.pane_id;
    let before = previous.row_owning_pane(pane)?;
    before.as_agent()?;
    (!current.contains(before.id.as_str())).then_some(before.id.as_str())
}

/// Overlay fresh, non-withheld client views from the live [`PaneFrame`] when
/// available (including tmux's 1 s presence refresh while the pane frame's
/// topology stamp is still cached), and treat withheld or carried-over samples
/// as unknown presence.
fn observation_with_frame<'a>(
    base: &'a FocusObservation,
    frame: Option<&crate::sidebar::frame::PaneFrame>,
) -> Cow<'a, FocusObservation> {
    let Some(frame) = frame else {
        return Cow::Borrowed(base);
    };
    if base.pane_session_name.as_deref() != Some(frame.session_name.as_str()) {
        return Cow::Borrowed(base);
    }
    if frame.client_sample_withheld {
        let mut obs = base.clone();
        obs.presence_known = false;
        obs.client_views.clear();
        return Cow::Owned(obs);
    }
    let topology_sample = frame
        .client_view_fresh
        .then_some(frame.client_view_at_ms)
        .flatten()
        .map(|at_ms| (at_ms, &frame.client_views));
    let presence_sample = frame
        .presence
        .as_ref()
        .zip(frame.presence_views_at_ms)
        .map(|(presence, at_ms)| (at_ms, &presence.client_views));
    if let Some((at_ms, views)) = [presence_sample, topology_sample]
        .into_iter()
        .flatten()
        .max_by_key(|(at_ms, _)| *at_ms)
    {
        let mut obs = base.clone();
        obs.presence_known = true;
        obs.client_views = views.clone();
        obs.panes_observed_at_ms = Some(at_ms);
        return Cow::Owned(obs);
    }
    // Carried-over Zellij views from
    // `crates/rimz/src/sidebar/produce/panes.rs::frame_client_view` lack a fresh
    // stamp and must read as unknown presence.
    if !frame.client_view_fresh
        && frame
            .presence
            .as_ref()
            .is_some_and(|presence| !presence.client_views.is_empty())
    {
        let mut obs = base.clone();
        obs.presence_known = false;
        obs.client_views.clear();
        return Cow::Owned(obs);
    }
    Cow::Borrowed(base)
}
