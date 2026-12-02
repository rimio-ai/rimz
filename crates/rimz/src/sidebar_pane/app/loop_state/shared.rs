//! `ViewAccess` lends explicit client views to `PaneState` with a pre-lock overlay cut.

use super::super::selection::unseat_selection;
use super::super::views::{ViewId, ViewsHandle, ViewsRecord};
use super::*;
use std::cell::{Ref, RefCell};

pub(in crate::sidebar_pane::app) struct ViewAccess {
    pub(in crate::sidebar_pane::app) registry: Arc<ViewsHandle>,
    pub(in crate::sidebar_pane::app) events: Arc<Mutex<EventStore>>,
    scratch_state: ViewState,
    scratch_context: ViewContext,
    was_resolved: bool,
    view_advanced: bool,
    cached: RefCell<Arc<ViewsRecord>>,
    pub(super) mirror_offer: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewTarget {
    Scratch,
    Shared(ViewId),
}

impl ViewTarget {
    pub(super) fn shared_id(self) -> Option<ViewId> {
        match self {
            Self::Scratch => None,
            Self::Shared(id) => Some(id),
        }
    }

    pub(super) fn from_raw(target_view: Option<u64>) -> Self {
        match target_view {
            None => Self::Scratch,
            Some(raw) => Self::Shared(ViewId::from_raw(raw)),
        }
    }
}

pub(super) struct ViewBorrow<'a> {
    pub(super) command_refusal: Option<&'static str>,
    pub(super) state: &'a mut ViewState,
    pub(super) context: &'a mut ViewContext,
    pub(super) target: ViewTarget,
    pub(super) token: Option<(ViewId, u64, u64)>,
    pub(super) latest: bool,
    pub(super) focused: Option<Option<PaneId>>,
    pub(super) held_panes: Option<Vec<PaneId>>,
    /// The live clients viewing this pane, read under the views lock; empty
    /// for a scratch borrow.
    pub(super) viewers: Vec<MuxClientId>,
    pub(super) focus_event: Option<u64>,
    pub(super) parked: Option<bool>,
    pub(super) resolved: bool,
    pub(super) observed: Option<bool>,
    pub(super) frame: Option<Arc<crate::sidebar::frame::PaneFrame>>,
    pub(super) events: EventStore,
    /// The departed panes read with the outcomes this borrow reduces
    /// ([`super::super::views::Latest::departed`]).
    pub(super) departed: Vec<PaneId>,
}

pub(super) struct Route<'a> {
    command: Option<&'a super::super::card_commands::CardInput>,
    input: bool,
    advancing: bool,
    prepared: Option<&'a FoldPreparation>,
}

impl<'a> Route<'a> {
    pub(super) const READ: Self = Self {
        command: None,
        input: false,
        advancing: false,
        prepared: None,
    };
    pub(super) const PAINT: Self = Self {
        command: None,
        input: false,
        advancing: true,
        prepared: None,
    };

    pub(super) fn fold(
        input: bool,
        command: Option<&'a super::super::card_commands::CardInput>,
        prepared: &'a FoldPreparation,
    ) -> Self {
        Self {
            command,
            input,
            advancing: true,
            prepared: Some(prepared),
        }
    }
}

impl ViewAccess {
    pub(super) fn new(scratch_state: ViewState, scratch_context: ViewContext) -> Self {
        let registry = Arc::<ViewsHandle>::default();
        Self {
            cached: RefCell::new(registry.read()),
            registry,
            events: Arc::default(),
            scratch_state,
            scratch_context,
            was_resolved: false,
            view_advanced: false,
            mirror_offer: Arc::default(),
        }
    }

    pub(super) fn record(&self) -> Ref<'_, ViewsRecord> {
        // A release installs its record before it stores the generation, so a cached record
        // ahead of the published generation is already the newest.
        if self.registry.generation() > self.cached.borrow().generation {
            self.cached.replace(self.registry.read());
            #[cfg(any(test, feature = "testkit"))]
            host_pass::count(Counter::ViewsRecord);
        }
        Ref::map(self.cached.borrow(), Arc::as_ref)
    }

    pub(super) fn inspect<T>(
        &self,
        own_pane: &PaneId,
        inspect: impl FnOnce(&ViewState, &ViewContext) -> T,
    ) -> T {
        if !self.record().mapped(own_pane) {
            return inspect(&self.scratch_state, &self.scratch_context);
        }
        let views = self.registry.lock();
        if let Some((state, context)) = views.peek(own_pane) {
            return inspect(state, context);
        }
        drop(views);
        inspect(&self.scratch_state, &self.scratch_context)
    }

    pub(in crate::sidebar_pane::app) fn mirror(&self) -> &SidebarSnapshot {
        &self.scratch_context.current
    }

    pub(super) fn visibility(&self, pane: &PaneId) -> (bool, Option<bool>) {
        let record = self.record();
        (record.resolved(pane), record.observed(pane))
    }

    pub(super) fn mirror_source(&self, pane: &PaneState) -> Option<MirrorSource> {
        let views = self.registry.lock();
        let own = &pane.config.own_pane;
        let visible = pane
            .optimistic_watch_until
            .is_some_and(|until| pane.clock.now() < until)
            || views
                .observed(own)
                .unwrap_or_else(|| pane.watches_snapshot(self.mirror()));
        if views.mapped(own) || views.resolved(own) || visible {
            return None;
        }
        let (id, state, context, _revision) = views.mirror_view()?;
        Some(MirrorSource {
            target: (id, state.layout_sequence),
            view: state.hidden_mirror(),
            snapshot: context.current.clone(),
            alert: context.health.alert.clone(),
            gate_notice: context.gate.rule.map(|rule| render::GateNotice { rule }),
            nonce: context.last_folded_focus_intent,
            #[cfg(feature = "testkit")]
            revision: _revision,
        })
    }

    pub(super) fn share(&mut self, views: Arc<ViewsHandle>, own: &PaneId) -> Option<PaneId> {
        self.mirror_offer = views.mirrors.flag(own);
        self.cached = RefCell::new(views.read());
        self.registry = views;
        self.view_advanced = false;
        self.scratch_state.baseline_pane.take()
    }

    fn scratch(
        &mut self,
        events: EventStore,
        resolved: bool,
        observed: Option<bool>,
        frame: Option<Arc<crate::sidebar::frame::PaneFrame>>,
    ) -> ViewBorrow<'_> {
        let departed = self.record().latest.departed().to_vec();
        ViewBorrow {
            command_refusal: None,
            state: &mut self.scratch_state,
            context: &mut self.scratch_context,
            target: ViewTarget::Scratch,
            token: None,
            latest: false,
            focused: None,
            held_panes: None,
            viewers: Vec::new(),
            focus_event: None,
            parked: None,
            resolved,
            observed,
            frame,
            events,
            departed,
        }
    }

    pub(super) fn with<T>(
        &mut self,
        pane: &mut PaneState,
        route: Route<'_>,
        advance: impl FnOnce(&mut PaneState, &mut ViewBorrow<'_>) -> T,
    ) -> T {
        let mut preparation = None;
        loop {
            let prepared = route.prepared.or(preparation.as_ref());
            let events = prepared.map_or_else(
                || {
                    #[cfg(any(test, feature = "testkit"))]
                    host_pass::count(Counter::EventsTake);
                    self.events
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                },
                |prepared| prepared.events.clone(),
            );
            let own_pane = &pane.config.own_pane;
            let record = self.record();
            let now = pane.clock.now();
            let resolved = record.resolved(own_pane);
            let observed = record.observed(own_pane);
            let departing = self.was_resolved && !resolved && !route.input;
            let visible = (!departing
                && pane.optimistic_watch_until.is_some_and(|until| now < until))
                || observed.unwrap_or_else(|| {
                    prepared
                        .and_then(|prepared| prepared.visible)
                        .unwrap_or_else(|| pane.watches_snapshot(self.mirror()))
                });
            if !route.input && !record.mapped(own_pane) && !resolved && !visible {
                let frame = record.fold.as_ref().and_then(|fold| fold.frame.clone());
                drop(record);
                if departing {
                    pane.optimistic_watch_until = None;
                }
                self.was_resolved = false;
                self.view_advanced |= route.advancing;
                return advance(pane, &mut self.scratch(events, resolved, observed, frame));
            }
            drop(record);
            let mut views = self.registry.lock();
            let now = pane.clock.now();
            if let Some(command) = route.command
                && let Err(reason) = command.check(&views, own_pane, now)
            {
                let frame = views.fold.as_ref().and_then(|fold| fold.frame.clone());
                drop(views);
                let mut borrow = self.scratch(events, resolved, observed, frame);
                borrow.command_refusal = Some(reason);
                return advance(pane, &mut borrow);
            }
            let resolved = views.resolved(own_pane);
            if self.was_resolved && !resolved && !route.input {
                pane.optimistic_watch_until = None;
            }
            self.was_resolved = resolved;
            let observed = views.observed(own_pane);
            let visible = pane.optimistic_watch_until.is_some_and(|until| now < until)
                || observed.unwrap_or_else(|| {
                    prepared
                        .and_then(|prepared| prepared.visible)
                        .unwrap_or_else(|| pane.watches_snapshot(self.mirror()))
                });
            if !route.input && !resolved && !visible {
                let frame = views.fold.as_ref().and_then(|fold| fold.frame.clone());
                views.unpaint(own_pane, now);
                drop(views);
                self.view_advanced |= route.advancing;
                return advance(pane, &mut self.scratch(events, resolved, observed, frame));
            }
            let own_pane = own_pane.clone();
            let frame_arc = views.fold.as_ref().and_then(|fold| fold.frame.clone());
            let frame = frame_arc.as_deref();
            let own_view = frame.and_then(|frame| SidebarOwnView::from_frame(&own_pane, frame));
            let own_pane_unlisted = frame.is_some() && own_view.is_none();
            // Unresolved copies never follow an unrelated client's session focus.
            let focused = views.has_sample().then(|| views.focused(&own_pane));
            let held_panes = views.has_sample().then(|| views.focused_panes(&own_pane));
            let viewers = views.viewers(&own_pane).cloned().collect();
            let parked = views.has_sample().then(|| views.parked(&own_pane));
            let focus_event = views.attributed_focus_event(&own_pane);
            let revision = views.revision;
            let (id, entry, latest) = views.catch_up(&own_pane, now, route.input);
            let has_latest = !latest.is_empty();
            let departed = latest.departed().to_vec();
            if route.advancing
                && entry.cursor.revision != revision
                && has_latest
                && prepared.is_none()
            {
                drop(views);
                #[cfg(test)]
                {
                    pane.fold_preparations += 1;
                }
                #[cfg(any(test, feature = "testkit"))]
                host_pass::count(Counter::EventsTake);
                let events = self
                    .events
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                preparation = Some(FoldPreparation::load(
                    &pane.runtime,
                    &pane.effects,
                    None,
                    None,
                    events,
                ));
                continue;
            }
            if entry.context.is_none() {
                entry.context = Some(ViewContext::new(self.scratch_context.current.clone(), now));
                entry.state.toggles.make_up_filter =
                    self.scratch_state.toggles.make_up_filter.clone();
            }
            // Presentation initialization above guarantees the portable context exists.
            let context = entry.context.as_mut().expect("initialized view context");
            if let Some(own_view) = own_view {
                context.set_own_view(&own_pane, Some(own_view));
            }
            let mut arrival_until = None;
            if route.advancing && (entry.unpainted || entry.last_pane.as_ref() != Some(&own_pane)) {
                pane.dirty = true;
                // A pick arriving from another pane belongs there until topology lists this pane.
                if own_pane_unlisted && entry.last_pane.as_ref() != Some(&own_pane) {
                    context.set_own_view(&own_pane, None);
                    unseat_selection(&mut entry.state);
                }
                if entry.last_pane.is_some() || self.view_advanced {
                    entry.state.arrival_pending = true;
                    context.tab_read_dwell_until =
                        Some(now + crate::sidebar::timing::TAB_READ_DWELL);
                    entry.state.viewing_own_tab = Some(true);
                    arrival_until = context.tab_read_dwell_until;
                    if entry.state.freeze.is_none() {
                        layout_freeze::arm_freeze(
                            &mut entry.state,
                            pane.clock.timestamp().as_millisecond(),
                        );
                    }
                    if entry.unpainted {
                        entry.state.tally = Default::default();
                        entry.state.cost_rolls = Default::default();
                    }
                    entry.state.request(render::ViewportIntent::LandGlide);
                }
                entry.last_pane = Some(own_pane.clone());
                entry.unpainted = false;
            }
            self.view_advanced |= route.advancing;
            let mut borrow = ViewBorrow {
                command_refusal: None,
                state: &mut entry.state,
                context,
                target: ViewTarget::Shared(id),
                token: None,
                latest: has_latest,
                focused,
                held_panes,
                viewers,
                focus_event,
                parked,
                resolved,
                observed,
                frame: frame_arc,
                events,
                departed,
            };
            let mut reductions = super::super::views::Reductions::default();
            if route.advancing
                && let Some(prepared) = prepared.filter(|_| entry.cursor.revision != revision)
            {
                for latest in latest.since(entry.cursor.revision) {
                    let clock_only = pane.admits_clock_only(
                        borrow.state,
                        borrow.context,
                        false,
                        borrow.held_panes.as_deref(),
                    );
                    let update = entry.cursor.replay(
                        latest,
                        |fold| {
                            #[cfg(test)]
                            {
                                pane.projections += 1;
                            }
                            LoopState::project_fold(
                                fold,
                                Some(&own_pane),
                                pane.config.refresh_ms_override,
                            )
                        },
                        clock_only,
                    );
                    if update.is_success() {
                        if update.is_unchanged() {
                            reductions.unchanged += 1;
                        } else {
                            reductions.content += 1;
                        }
                    }
                    pane.reduce_snapshot(&mut borrow, prepared, update, false);
                }
                entry.cursor.revision = revision;
            }
            // Catch-up can replay hidden content older than the evidence that routed this arrival.
            if let Some(until) = arrival_until {
                borrow.context.tab_read_dwell_until = Some(until);
                borrow.state.viewing_own_tab = Some(true);
            }
            borrow.token = Some((id, entry.cursor.revision, entry.activity));
            let result = advance(pane, &mut borrow);
            self.scratch_state = ViewState::default();
            if super::super::fetch::same_snapshot_content(self.mirror(), &context.current) {
                super::super::fetch::SnapshotClock::of(&context.current)
                    .apply(&mut self.scratch_context.current);
            } else {
                self.scratch_context.current.clone_from(&context.current);
            }
            views.reductions.content += reductions.content;
            views.reductions.unchanged += reductions.unchanged;
            return result;
        }
    }

    pub(super) fn retire_anchor(
        &mut self,
        target: ViewTarget,
        anchor: &crate::mux::focus_anchor::FocusAnchor,
        now: impl FnOnce() -> Instant,
    ) {
        match target {
            ViewTarget::Scratch => self.scratch_context.retire_anchor(anchor, now()),
            ViewTarget::Shared(id) => {
                if let Some(context) = self.registry.lock().retained(id) {
                    context.retire_anchor(anchor, now());
                }
            }
        }
    }

    pub(super) fn count_reduction(&self, unchanged: bool) {
        let mut views = self.registry.lock();
        if unchanged {
            views.reductions.unchanged += 1;
        } else {
            views.reductions.content += 1;
        }
    }

    #[cfg(test)]
    pub(in crate::sidebar_pane::app) fn scratch_for_test(
        &mut self,
    ) -> (&mut ViewState, &mut ViewContext) {
        (&mut self.scratch_state, &mut self.scratch_context)
    }

    #[cfg(test)]
    pub(super) fn rig(&mut self, own_pane: &PaneId, now: Instant) -> super::tests::RigView<'_> {
        let views = self.registry.lock();
        let pane = views.peek(own_pane).is_some().then(|| own_pane.clone());
        super::tests::RigView::new(
            views,
            pane,
            now,
            &mut self.scratch_state,
            &mut self.scratch_context,
        )
    }
}
