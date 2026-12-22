//! Ranked hidden paints share four slots and one host-wide input pause. Its condvar wakes
//! the driver and any tab close waiting for its candidate landing tabs' hidden sidebars to mirror.
//!
//! A change here also runs the live test
//! `backend::tmux::sidebar::hidden_sidebar_mirrors_a_new_card_before_native_switch` and its twin
//! `backend::zellij::shared_view::hidden_sidebar_mirrors_a_new_card_before_native_switch`:
//! `gate` does not run them, the `live` nextest profile does.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::ids::{PaneId, ViewId};

use super::timing::MIRROR_QUIET;
use super::views::ViewsRecord;

const MIRROR_POOL: usize = 4;

/// Maximum number of visited tabs kept in `Queue::history`.
const VISIT_HISTORY_CAP: usize = 16;

/// Views and panes the painted tab frame cannot place rank after every known tab.
const UNKNOWN_RANK: (u8, usize, bool) = (4, 0, false);

// An attachment has many frame intervals to claim a wake before its slot is recycled.
const OFFER_LEASE: Duration = Duration::from_secs(4);

#[derive(Default)]
pub(super) struct MirrorQueue {
    state: Mutex<Queue>,
    changed: Condvar,
    subscribers: Mutex<super::fetch::Subscribers>,
}

#[derive(Default)]
struct Queue {
    record: Arc<ViewsRecord>,
    // Subscriber-backed state is pruned each step; offers plus grants are capped by MIRROR_POOL.
    subscribers: Vec<PaneId>,
    members: HashSet<PaneId>,
    target_changed: bool,
    pending: HashSet<PaneId>,
    flags: HashMap<PaneId, Arc<AtomicBool>>,
    offers: HashMap<PaneId, Instant>,
    grants: HashSet<PaneId>,
    quiet_until: Option<Instant>,
    // Bounded visit history keyed by stable sidebar pane id (back = most recent), pruned to
    // panes present in the current frame so Zellij's `tab_{position}` renumbering after a close
    // still resolves each entry to the tab it lives in.
    history: Vec<PaneId>,
    depart_priority: Vec<(u64, HashSet<PaneId>)>,
    next_depart_id: u64,
    epoch: u64,
}

pub(super) struct Driver {
    queue: Arc<MirrorQueue>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub(super) struct Grant {
    queue: Arc<MirrorQueue>,
    pane: PaneId,
}

pub(super) struct DepartWait {
    queue: Arc<MirrorQueue>,
    id: Option<u64>,
    awaited: Option<HashSet<PaneId>>,
}

impl Drop for DepartWait {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let mut state = self.queue.lock();
            state.depart_priority.retain(|(entry, _)| *entry != id);
        }
    }
}

impl MirrorQueue {
    pub(super) fn quiet_until(&self) -> Option<Instant> {
        self.lock().quiet_until
    }

    pub(super) fn rank_views(&self, views: &mut [ViewId]) {
        let state = self.lock();
        if state.record.mirror_target.is_none() {
            return;
        }
        let ranks = state.view_ranks();
        views.sort_by_key(|view| ranks.get(view).copied().unwrap_or(UNKNOWN_RANK));
    }

    pub(super) fn new(subscribers: super::fetch::Subscribers) -> Self {
        Self {
            subscribers: Mutex::new(subscribers),
            ..Self::default()
        }
    }

    pub(super) fn bind(&self, subscribers: super::fetch::Subscribers) {
        *self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = subscribers;
        self.notify();
    }

    pub(super) fn notify(&self) {
        let mut state = self.lock();
        state.epoch += 1;
        self.changed.notify_all();
    }
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn flag(&self, pane: &PaneId) -> Arc<AtomicBool> {
        let subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let flag = subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .find(|subscriber| subscriber.own_pane == *pane)
            .map(|subscriber| subscriber.mirror_offer.clone());
        let mut state = self.lock();
        let Some(flag) = flag else {
            return state.flags.entry(pane.clone()).or_default().clone();
        };
        flag.store(state.offers.contains_key(pane), Ordering::Release);
        state.flags.insert(pane.clone(), flag.clone());
        if state.members.insert(pane.clone()) {
            state.subscribers.push(pane.clone());
        }
        state.epoch += 1;
        self.changed.notify_all();
        flag
    }

    pub(super) fn observe(&self, record: Arc<ViewsRecord>) {
        let mut state = self.lock();
        state.target_changed |= record.mirror_target != state.record.mirror_target;
        if let Some(frame) = record.fold.as_ref().and_then(|fold| fold.frame.as_ref()) {
            state
                .history
                .retain(|pane| frame_tab_of_pane(frame, pane).is_some());
            if let Some(pane) = record.mirror_pane.as_ref()
                && let Some(tab) = frame_tab_of_pane(frame, pane)
            {
                let view = &tab.view_id;
                state.history.retain(|entry| {
                    frame_tab_of_pane(frame, entry).is_some_and(|tab| &tab.view_id != view)
                });
                state.history.push(pane.clone());
                if state.history.len() > VISIT_HISTORY_CAP {
                    let excess = state.history.len() - VISIT_HISTORY_CAP;
                    state.history.drain(..excess);
                }
            }
        }
        state.record = record;
        state.epoch += 1;
        self.changed.notify_all();
    }

    pub(super) fn hold(&self, now: Instant) {
        let mut state = self.lock();
        state.quiet_until = Some(now + MIRROR_QUIET);
        if state.offers.is_empty() {
            return;
        }
        let offers = state.offers.keys().cloned().collect::<Vec<_>>();
        for pane in offers {
            state.clear_offer(&pane);
            state.pending.insert(pane);
        }
        state.epoch += 1;
        self.changed.notify_all();
    }

    pub(super) fn take(self: &Arc<Self>, pane: &PaneId, now: Instant) -> Option<Grant> {
        let mut state = self.lock();
        if !state.eligible(pane) {
            state.clear_offer(pane);
            state.epoch += 1;
            self.changed.notify_all();
            return None;
        }
        if state.members.contains(pane)
            && state.offers.get(pane).is_some_and(|until| now < *until)
            && state.quiet_until.is_none_or(|until| now >= until)
        {
            state.clear_offer(pane);
            state.pending.remove(pane);
            state.grants.insert(pane.clone());
            state.epoch += 1;
            self.changed.notify_all();
            return Some(Grant {
                queue: self.clone(),
                pane: pane.clone(),
            });
        }
        state.clear_offer(pane);
        state.pending.insert(pane.clone());
        state.epoch += 1;
        self.changed.notify_all();
        None
    }

    /// Record the candidate landing tabs for a depart of `departing` before waking panes, so the
    /// mirror dispatcher offers those hidden sidebars first on the depart's step and
    /// [`MirrorQueue::wait_mirrored`] awaits only them (falling back to every eligible hidden
    /// sidebar when the departing tab or its position is unknown).
    pub(super) fn arm_depart(self: &Arc<Self>, departing: &[PaneId]) -> DepartWait {
        let mut state = self.lock();
        let awaited = state.awaited_depart_panes(departing);
        let id = awaited
            .as_ref()
            .filter(|panes| !panes.is_empty())
            .map(|panes| {
                let id = state.next_depart_id;
                state.next_depart_id = state.next_depart_id.wrapping_add(1);
                state.depart_priority.push((id, panes.clone()));
                state.epoch += 1;
                self.changed.notify_all();
                id
            });
        DepartWait {
            queue: self.clone(),
            id,
            awaited,
        }
    }

    /// Wait until the mirror source has composed a frame from `revision` or a later one and none
    /// of the hidden sidebars awaited by `wait` still awaits, holds an offer of, or paints its
    /// layout, or until `deadline`. A composition that moves no layout leaves the hidden panes
    /// nothing to paint. A room with no painted view or no hidden pane that can mirror waits for
    /// nothing.
    pub(super) fn wait_mirrored(&self, revision: u64, wait: DepartWait, deadline: Instant) {
        let mut state = self.lock();
        while !state.mirrored_past(revision, wait.awaited.as_ref()) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    pub(super) fn discard_offer(&self, pane: &PaneId) {
        let mut state = self.lock();
        if !state.offers.contains_key(pane) {
            return;
        }
        state.clear_offer(pane);
        state.pending.remove(pane);
        state.epoch += 1;
        self.changed.notify_all();
    }

    #[cfg(test)]
    pub(super) fn step(
        &self,
        now: Instant,
        subscribers: Vec<PaneId>,
    ) -> (Vec<PaneId>, Option<Instant>) {
        let stepped = self.lock().step(now, subscribers);
        self.changed.notify_all();
        stepped
    }

    pub(super) fn dispatch(&self, now: Instant) -> (Option<Instant>, u64) {
        let subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let flags = subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|subscriber| (subscriber.own_pane.clone(), subscriber.mirror_offer.clone()))
            .collect::<Vec<_>>();
        let (wakes, deadline, epoch) = {
            let mut state = self.lock();
            for (pane, flag) in &flags {
                flag.store(state.offers.contains_key(pane), Ordering::Release);
                state.flags.insert(pane.clone(), flag.clone());
            }
            let panes = flags.into_iter().map(|(pane, _)| pane).collect();
            let (wakes, deadline) = state.step(now, panes);
            (wakes, deadline, state.epoch)
        };
        self.changed.notify_all();
        if !wakes.is_empty() {
            for subscriber in subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .filter(|subscriber| wakes.contains(&subscriber.own_pane))
            {
                let _ = subscriber.wake.try_send(super::input::Wakeup::Tick);
            }
        }
        (deadline, epoch)
    }

    pub(super) fn spawn(self: &Arc<Self>) -> Driver {
        let queue = self.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || queue.run(&stopped));
        Driver {
            queue: self.clone(),
            stop,
            thread: Some(thread),
        }
    }

    fn run(&self, stop: &AtomicBool) {
        loop {
            let (deadline, epoch) = self.dispatch(Instant::now());
            let state = self.lock();
            if stop.load(Ordering::Acquire) {
                return;
            }
            if state.epoch != epoch {
                continue;
            }
            if let Some(deadline) = deadline {
                drop(
                    self.changed
                        .wait_timeout(state, deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or_else(PoisonError::into_inner),
                );
            } else {
                drop(
                    self.changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
        }
    }
}

#[cfg(test)]
impl Grant {
    /// A grant from a private queue, for painter tests that compose a mirror directly.
    pub(super) fn for_test(pane: PaneId) -> Self {
        Self {
            queue: Arc::default(),
            pane,
        }
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        let mut state = self.queue.lock();
        state.grants.remove(&self.pane);
        state.epoch += 1;
        self.queue.changed.notify_all();
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.queue.notify();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Queue {
    fn pane_in_departed_tab(&self, pane: &PaneId) -> bool {
        let departed = self.record.latest.departed();
        if departed.is_empty() {
            return false;
        }
        self.record
            .fold
            .as_ref()
            .and_then(|fold| fold.frame.as_ref())
            .and_then(|frame| frame_tab_of_pane(frame, pane))
            .is_some_and(|tab| tab_departed(tab, departed))
    }

    fn eligible(&self, pane: &PaneId) -> bool {
        !self.record.mapped(pane) && !self.record.resolved(pane) && !self.pane_in_departed_tab(pane)
    }

    // The record publishes `mirror_composed` with the `mirror_target` that composition laid
    // out, and `observe` raises `target_changed` with that record, so a composed revision is
    // never read before the layout its hidden panes still have to paint.
    fn mirrored_past(&self, revision: u64, awaited: Option<&HashSet<PaneId>>) -> bool {
        if self.record.mirror_target.is_none()
            || !self.subscribers.iter().any(|pane| self.eligible(pane))
        {
            return true;
        }
        self.record.mirror_composed >= revision
            && !self.target_changed
            && match awaited {
                Some(panes) => !panes.iter().any(|pane| {
                    self.pending.contains(pane)
                        || self.offers.contains_key(pane)
                        || self.grants.contains(pane)
                }),
                None => self.pending.is_empty() && self.offers.is_empty() && self.grants.is_empty(),
            }
    }

    fn clear_offer(&mut self, pane: &PaneId) {
        self.offers.remove(pane);
        if let Some(flag) = self.flags.get(pane) {
            flag.store(false, Ordering::Release);
        }
    }

    fn sync_subscribers(&mut self, subscribers: Vec<PaneId>) {
        // Pending panes and offer flags never outlive their subscriber's next queue step.
        let eligible = subscribers
            .iter()
            .filter(|pane| self.eligible(pane))
            .cloned()
            .collect::<HashSet<_>>();
        self.pending.retain(|pane| eligible.contains(pane));
        self.members = subscribers.iter().cloned().collect();
        let retired = self
            .offers
            .keys()
            .filter(|pane| !eligible.contains(*pane))
            .cloned()
            .collect::<Vec<_>>();
        for pane in retired {
            self.clear_offer(&pane);
        }
        self.flags.retain(|pane, _| self.members.contains(pane));
        self.subscribers = subscribers;
    }

    fn step(&mut self, now: Instant, subscribers: Vec<PaneId>) -> (Vec<PaneId>, Option<Instant>) {
        self.sync_subscribers(subscribers);
        if std::mem::take(&mut self.target_changed) {
            if self.record.mirror_target.is_some() {
                let pending = self
                    .subscribers
                    .iter()
                    .filter(|pane| self.eligible(pane))
                    .cloned()
                    .collect::<Vec<_>>();
                self.pending.extend(pending);
            } else {
                self.pending.clear();
                let offers = self.offers.keys().cloned().collect::<Vec<_>>();
                for pane in offers {
                    self.clear_offer(&pane);
                }
            }
        }
        let expired = self
            .offers
            .iter()
            .filter(|(_, until)| now >= **until)
            .map(|(pane, _)| pane.clone())
            .collect::<Vec<_>>();
        for pane in expired {
            self.clear_offer(&pane);
        }
        let quiet = self.quiet_until.filter(|until| now < *until);
        let mut wakes = Vec::new();
        let slots = MIRROR_POOL.saturating_sub(self.offers.len() + self.grants.len());
        if quiet.is_none() && slots != 0 {
            for pane in self.ranked().into_iter().take(slots) {
                self.pending.remove(&pane);
                self.offers.insert(pane.clone(), now + OFFER_LEASE);
                self.flags
                    .entry(pane.clone())
                    .or_default()
                    .store(true, Ordering::Release);
                wakes.push(pane);
            }
        }
        let deadline = self
            .offers
            .values()
            .copied()
            .chain(quiet.filter(|_| !self.pending.is_empty()))
            .min();
        (wakes, deadline)
    }

    fn most_recent_other_tab<'a>(
        &self,
        frame: &'a crate::sidebar::frame::PaneFrame,
        exclude: &ViewId,
    ) -> Option<&'a crate::sidebar::frame::TabFrame> {
        let departed = self.record.latest.departed();
        self.history
            .iter()
            .rev()
            .filter_map(|pane| frame_tab_of_pane(frame, pane))
            .find(|tab| tab.view_id != *exclude && !tab_departed(tab, departed))
    }

    /// Panes belonging to the candidate landing tabs when `departing` closes: left neighbour
    /// (wrapping to the last position when first), right neighbour, most recent still-present tab
    /// in the visit history, and first-position tab. Skips tabs whose listed working panes have
    /// already departed. Returns `None` when the frame, departing tab, or its position is unknown
    /// so the caller falls back to waiting for every eligible hidden sidebar.
    fn awaited_depart_panes(&self, departing: &[PaneId]) -> Option<HashSet<PaneId>> {
        let frame = self
            .record
            .fold
            .as_ref()
            .and_then(|fold| fold.frame.as_ref())?;
        let departing_tab = frame.tabs.iter().find(|tab| {
            tab.panes
                .iter()
                .any(|pane| departing.contains(&pane.pane_id))
        })?;
        let departing_pos = departing_tab.position?;
        let departed = self.record.latest.departed();
        let mut positions = frame
            .tabs
            .iter()
            .filter(|tab| tab.view_id == departing_tab.view_id || !tab_departed(tab, departed))
            .filter_map(|tab| tab.position)
            .collect::<Vec<_>>();
        positions.sort_unstable();
        positions.dedup();
        let ordinal = positions.binary_search(&departing_pos).ok()?;

        let mut target_positions = Vec::with_capacity(3);
        if positions.len() > 1 {
            let left = if ordinal == 0 {
                positions.len() - 1
            } else {
                ordinal - 1
            };
            target_positions.push(positions[left]);
        }
        if ordinal + 1 < positions.len() {
            target_positions.push(positions[ordinal + 1]);
        }
        if let Some(&first) = positions.first() {
            target_positions.push(first);
        }
        let recent_view = self
            .most_recent_other_tab(frame, &departing_tab.view_id)
            .map(|tab| &tab.view_id);

        let mut panes = HashSet::new();
        for tab in &frame.tabs {
            if tab.view_id == departing_tab.view_id || tab_departed(tab, departed) {
                continue;
            }
            let by_position = tab
                .position
                .is_some_and(|pos| target_positions.contains(&pos));
            let by_history = recent_view.is_some_and(|view| *view == tab.view_id);
            if by_position || by_history {
                panes.extend(tab.panes.iter().map(|pane| pane.pane_id.clone()));
            }
        }
        Some(panes)
    }

    fn is_depart_priority(&self, pane: &PaneId) -> bool {
        self.depart_priority
            .iter()
            .any(|(_, panes)| panes.contains(pane))
    }

    fn view_ranks(&self) -> HashMap<&ViewId, (u8, usize, bool)> {
        let frame = self
            .record
            .fold
            .as_ref()
            .and_then(|fold| fold.frame.as_ref());
        let departed = self.record.latest.departed();
        let current_tab = frame.and_then(|frame| {
            self.history
                .last()
                .and_then(|pane| frame_tab_of_pane(frame, pane))
        });
        let mut positions = frame
            .into_iter()
            .flat_map(|frame| {
                frame
                    .tabs
                    .iter()
                    .filter(|tab| {
                        current_tab.is_some_and(|current| current.view_id == tab.view_id)
                            || !tab_departed(tab, departed)
                    })
                    .filter_map(|tab| tab.position)
            })
            .collect::<Vec<_>>();
        positions.sort_unstable();
        positions.dedup();
        let current = current_tab.and_then(|tab| {
            tab.position
                .and_then(|position| positions.binary_search(&position).ok())
        });
        let previous = frame.and_then(|frame| {
            current_tab.and_then(|tab| {
                self.most_recent_other_tab(frame, &tab.view_id)
                    .map(|other| &other.view_id)
            })
        });
        let mut ranks = HashMap::new();
        if let (Some(frame), Some(current)) = (frame, current) {
            for tab in &frame.tabs {
                if tab_departed(tab, departed) {
                    continue;
                }
                let rank = tab
                    .position
                    .and_then(|position| positions.binary_search(&position).ok())
                    .map_or(UNKNOWN_RANK, |ordinal| {
                        if ordinal.checked_add(1) == Some(current) {
                            return (0, 0, false);
                        }
                        if current.checked_add(1) == Some(ordinal) {
                            return (1, 0, false);
                        }
                        if previous.is_some_and(|view| *view == tab.view_id) {
                            return (2, 0, false);
                        }
                        (3, ordinal.abs_diff(current), ordinal > current)
                    });
                ranks.insert(&tab.view_id, rank);
            }
        }
        ranks
    }

    fn ranked(&self) -> Vec<PaneId> {
        let view_ranks = self.view_ranks();
        let mut ranks = HashMap::new();
        if let Some(frame) = self
            .record
            .fold
            .as_ref()
            .and_then(|fold| fold.frame.as_ref())
        {
            for tab in &frame.tabs {
                let rank = view_ranks
                    .get(&tab.view_id)
                    .copied()
                    .unwrap_or(UNKNOWN_RANK);
                for pane in &tab.panes {
                    ranks.insert(&pane.pane_id, rank);
                }
            }
        }
        let mut pending = self
            .subscribers
            .iter()
            .enumerate()
            .filter(|(_, pane)| {
                self.pending.contains(*pane)
                    && !self.offers.contains_key(*pane)
                    && !self.grants.contains(*pane)
            })
            .map(|(index, pane)| {
                (
                    (
                        !self.is_depart_priority(pane),
                        ranks.get(pane).copied().unwrap_or(UNKNOWN_RANK),
                        index,
                    ),
                    pane.clone(),
                )
            })
            .collect::<Vec<_>>();
        pending.sort_by_key(|(rank, _)| *rank);
        pending.into_iter().map(|(_, pane)| pane).collect()
    }
}

fn is_working_pane(pane: &crate::sidebar::frame::PaneState) -> bool {
    !pane.is_floating
        && !pane
            .current
            .command
            .as_deref()
            .is_some_and(crate::pane::command_is_sidebar_chrome)
}

fn tab_departed(tab: &crate::sidebar::frame::TabFrame, departed: &[PaneId]) -> bool {
    if departed.is_empty() {
        return false;
    }
    let mut working = tab
        .panes
        .iter()
        .filter(|pane| is_working_pane(pane))
        .peekable();
    working.peek().is_some() && working.all(|pane| departed.contains(&pane.pane_id))
}

fn frame_tab_of_pane<'a>(
    frame: &'a crate::sidebar::frame::PaneFrame,
    pane: &PaneId,
) -> Option<&'a crate::sidebar::frame::TabFrame> {
    frame
        .tabs
        .iter()
        .find(|tab| tab.panes.iter().any(|candidate| candidate.pane_id == *pane))
}

#[cfg(test)]
mod tests;
