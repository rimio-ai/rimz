//! Host-memory client membership and lazy presentation ownership.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::fetch::{FetchUpdate, SnapshotSource, Subscribers, WorkspaceFold};
use super::view_state::ViewContext;
use crate::ids::{MuxClientId, PaneId};
#[cfg(test)]
use crate::pane::ClientPaneView;
use crate::sidebar::frame::PaneFrame;
use crate::sidebar_pane::render::ViewState;
use crate::store::snapshot::SidebarSnapshot;

pub(super) struct ViewsHandle {
    views: Mutex<Views>,
    record: Mutex<Arc<ViewsRecord>>,
    generation: AtomicU64,
    pub(super) mirrors: Arc<super::mirror_queue::MirrorQueue>,
    mirror_driver: Mutex<Option<super::mirror_queue::Driver>>,
}

impl Default for ViewsHandle {
    fn default() -> Self {
        Self::from(Views::default())
    }
}

impl From<Views> for ViewsHandle {
    fn from(views: Views) -> Self {
        let mirrors = Arc::new(super::mirror_queue::MirrorQueue::new(
            views.subscribers.clone(),
        ));
        let record = Arc::new(ViewsRecord::new(&views, 0));
        mirrors.observe(record.clone());
        Self {
            record: Mutex::new(record),
            views: Mutex::new(views),
            generation: AtomicU64::new(0),
            mirrors,
            mirror_driver: Mutex::new(None),
        }
    }
}

impl ViewsHandle {
    pub(super) fn start_mirrors(&self) {
        let mut driver = self
            .mirror_driver
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if driver.is_none() {
            *driver = Some(self.mirrors.spawn());
        }
    }

    pub(super) fn read(&self) -> Arc<ViewsRecord> {
        self.record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn release(&self, views: &Views) {
        let previous = self.read();
        if previous.matches(views) {
            return;
        }
        let generation = previous.generation + 1;
        let record = Arc::new(ViewsRecord::new(views, generation));
        *self.record.lock().unwrap_or_else(PoisonError::into_inner) = record.clone();
        self.generation.store(generation, Ordering::Release);
        self.mirrors.observe(record);
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(super) fn lock(&self) -> ViewsGuard<'_> {
        #[cfg(any(test, feature = "testkit"))]
        crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::ViewsLock);
        ViewsGuard {
            views: self.views.lock().unwrap_or_else(PoisonError::into_inner),
            handle: self,
        }
    }

    #[cfg(test)]
    pub(super) fn try_lock(&self) -> Option<ViewsGuard<'_>> {
        let views = match self.views.try_lock() {
            Ok(views) => views,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::ViewsLock);
        Some(ViewsGuard {
            views,
            handle: self,
        })
    }

    /// Leaves the handle as a release descheduled between its two stores does: the record
    /// one generation ahead of the published generation.
    #[cfg(test)]
    pub(super) fn install_ahead_of_generation(&self) {
        let views = self.views.lock().unwrap_or_else(PoisonError::into_inner);
        let record = ViewsRecord::new(&views, self.read().generation + 1);
        *self.record.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(record);
    }
}

#[derive(Default)]
pub(super) struct ViewsRecord {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) latest: Latest,
    pub(super) mirror_target: Option<(ViewId, u64)>,
    /// The revision the mirror source last composed a frame from
    /// ([`ViewContext::composed_revision`]), from the same step as `mirror_target`.
    pub(super) mirror_composed: u64,
    pub(super) mirror_pane: Option<PaneId>,
    pub(super) fold: Option<Arc<WorkspaceFold>>,
    mapped_panes: HashSet<PaneId>,
    resolved_panes: HashSet<PaneId>,
    /// The sidebars the last fresh client sample routes a client to; routing,
    /// landing and input never write it.
    on_screen_panes: HashSet<PaneId>,
    /// Fresh client samples that held a client id the previous sample lacked,
    /// counting the clients that draw pane output but route no view (tmux's
    /// read-only share).
    pub(super) client_attaches: u64,
}

impl ViewsRecord {
    pub(super) fn watched(&self) -> bool {
        !self.mapped_panes.is_empty() || !self.resolved_panes.is_empty()
    }

    fn new(views: &Views, generation: u64) -> Self {
        let mirror = views.mirror_view();
        Self {
            generation,
            revision: views.revision,
            latest: views.latest.clone(),
            mirror_target: mirror.map(|(id, state, _, _)| (id, state.layout_sequence)),
            mirror_composed: mirror.map_or(0, |(_, _, context, _)| context.composed_revision),
            mirror_pane: mirror.and_then(|(id, ..)| views.mirror_pane(id)),
            fold: views.fold.clone(),
            mapped_panes: views.panes.keys().cloned().collect(),
            resolved_panes: views.resolved_panes().cloned().collect(),
            on_screen_panes: views.on_screen_panes().cloned().collect(),
            client_attaches: views.client_attaches,
        }
    }

    fn matches(&self, views: &Views) -> bool {
        let mirror = views.mirror_view();
        self.revision == views.revision
            && self.client_attaches == views.client_attaches
            && self.mirror_target == mirror.map(|(id, state, _, _)| (id, state.layout_sequence))
            && self.mirror_composed
                == mirror.map_or(0, |(_, _, context, _)| context.composed_revision)
            && self.mirror_pane == mirror.and_then(|(id, ..)| views.mirror_pane(id))
            && self.fold.as_ref().map(Arc::as_ptr) == views.fold.as_ref().map(Arc::as_ptr)
            && self.mapped_panes.len() == views.panes.len()
            && views.panes.keys().all(|pane| self.mapped(pane))
            && views.resolved_panes().all(|pane| self.resolved(pane))
            && self.resolved_panes.iter().all(|pane| views.resolved(pane))
            && views.on_screen_panes().all(|pane| self.on_screen(pane))
            && self
                .on_screen_panes
                .iter()
                .all(|pane| views.on_screen_panes().any(|sampled| sampled == pane))
    }

    pub(super) fn mapped(&self, pane: &PaneId) -> bool {
        self.mapped_panes.contains(pane)
    }

    pub(super) fn resolved(&self, pane: &PaneId) -> bool {
        self.resolved_panes.contains(pane)
    }

    pub(super) fn on_screen(&self, pane: &PaneId) -> bool {
        self.on_screen_panes.contains(pane)
    }

    pub(super) fn observed(&self, pane: &PaneId) -> Option<bool> {
        observed(self.fold.as_deref(), pane)
    }

    #[cfg(test)]
    pub(super) fn set_mapped_for_test(&mut self, panes: impl IntoIterator<Item = PaneId>) {
        self.mapped_panes = panes.into_iter().collect();
    }
}

/// The pane `q` returns to from `sidebar`: the CLI's rule
/// ([`crate::pane::work_pane_behind`]) over the frame's tabs, whose panes keep
/// the backend's listing order, and the frame's remembered work panes.
pub(super) fn toggle_back(frame: &PaneFrame, sidebar: &PaneId) -> Option<PaneId> {
    let panes: Vec<_> = frame
        .tabs
        .iter()
        .flat_map(|tab| {
            tab.panes.iter().map(|pane| {
                let chrome = pane
                    .current
                    .command
                    .as_deref()
                    .is_some_and(crate::pane::command_is_sidebar_chrome);
                (&pane.pane_id, Some(tab.view_id.as_str()), chrome)
            })
        })
        .collect();
    let remembered: Vec<_> = frame.work_panes().collect();
    crate::pane::work_pane_behind(&panes, sidebar, &remembered).cloned()
}

fn observed(fold: Option<&WorkspaceFold>, pane: &PaneId) -> Option<bool> {
    let fold = fold?;
    let tab = fold
        .frame
        .as_ref()?
        .tabs
        .iter()
        .find(|tab| tab.panes.iter().any(|candidate| candidate.pane_id == *pane));
    Some(tab.is_none_or(|tab| {
        tab.panes.iter().any(|candidate| {
            fold.workspace
                .snapshot()
                .viewed_panes
                .contains(&candidate.pane_id)
                && (candidate.pane_id == *pane
                    || !candidate
                        .current
                        .command
                        .as_deref()
                        .is_some_and(crate::pane::command_is_sidebar_chrome))
        })
    }))
}

pub(super) struct ViewsGuard<'a> {
    views: MutexGuard<'a, Views>,
    handle: &'a ViewsHandle,
}

impl Drop for ViewsGuard<'_> {
    fn drop(&mut self) {
        self.handle.release(&self.views);
    }
}

impl Deref for ViewsGuard<'_> {
    type Target = Views;

    fn deref(&self) -> &Views {
        &self.views
    }
}

impl DerefMut for ViewsGuard<'_> {
    fn deref_mut(&mut self) -> &mut Views {
        &mut self.views
    }
}

/// The host's only fetch-content store, including replay and reduction baselines.
#[derive(Default)]
pub(super) struct Views {
    pub(super) subscribers: Subscribers,
    pub(super) latest: Latest,
    pub(super) fold: Option<Arc<WorkspaceFold>>,
    pub(super) revision: u64,
    pub(super) reductions: Reductions,
    /// The outcomes as the fetch worker published them, before departed panes leave them.
    published: Latest,
    /// Panes a tab close is about to remove, each with the instant its departure lapses.
    departed: HashMap<PaneId, Instant>,
    sampled_frame: Option<Arc<PaneFrame>>,
    entries: BTreeMap<ViewId, Entry>,
    clients: BTreeMap<MuxClientId, Client>,
    panes: HashMap<PaneId, ViewId>,
    last_sample: Option<Vec<ClientRoute>>,
    /// Every client id of the last fresh sample, routed or not.
    last_attached: Option<BTreeSet<MuxClientId>>,
    client_attaches: u64,
    retention: Option<Duration>,
    next_id: u64,
    activity: u64,
    sample_activity: u64,
    focus_event: Option<(u64, Vec<PaneId>)>,
    /// Focus events recorded since the fetch worker last took them, each its
    /// send stamp and panes in the order the work-pane memory applies them.
    work_focus: Vec<(u64, Vec<PaneId>)>,
    fold_waiter: Option<FoldWaiter>,
}

struct FoldWaiter {
    requested_at: Instant,
    reply: SyncSender<Result<Arc<WorkspaceFold>, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct ViewId(u64);

impl ViewId {
    pub(super) fn raw(self) -> u64 {
        self.0
    }

    pub(super) fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

/// The newest outcomes a lagging view replays, each tagged with its publication revision.
///
/// Views retain content once: success precedes failure, and an interim never
/// replaces a completion the consumer has not reduced.
#[derive(Clone, Default)]
pub(super) struct Latest {
    completed: Option<(u64, FetchUpdate)>,
    interim: Option<(u64, FetchUpdate)>,
    failed: Option<(u64, FetchUpdate)>,
    /// The panes these outcomes lack because a tab close departed them, with those the newest
    /// publication forgot because its produced snapshot no longer lists them: an empty frame
    /// they explain is the close, not a regression to hold.
    departed: Vec<PaneId>,
}

impl Latest {
    fn push(&mut self, revision: u64, update: FetchUpdate) {
        if !update.is_success() {
            self.failed = Some((revision, update));
        } else if update.is_final() {
            self.completed = Some((revision, update));
            self.interim = None;
            self.failed = None;
        } else {
            self.interim = Some((revision, update));
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.completed.is_none() && self.interim.is_none() && self.failed.is_none()
    }

    pub(super) fn departed(&self) -> &[PaneId] {
        &self.departed
    }

    #[cfg(test)]
    pub(super) fn set_departed_for_test(&mut self, panes: Vec<PaneId>) {
        self.departed = panes;
    }

    /// The newest success, the one a caught-up view last replayed.
    fn newest(&self) -> Option<&FetchUpdate> {
        self.interim
            .as_ref()
            .or(self.completed.as_ref())
            .map(|(_, update)| update)
    }

    /// Outcomes published after `seen`, in replay order.
    pub(super) fn since(&self, seen: u64) -> Vec<FetchUpdate> {
        self.unseen(seen).cloned().collect()
    }

    pub(super) fn unseen(&self, seen: u64) -> impl Iterator<Item = &FetchUpdate> {
        fn unseen(slot: &Option<(u64, FetchUpdate)>, seen: u64) -> Option<&FetchUpdate> {
            slot.as_ref()
                .filter(|(revision, _)| *revision > seen)
                .map(|(_, update)| update)
        }
        let success = unseen(&self.completed, seen).or_else(|| unseen(&self.interim, seen));
        success.into_iter().chain(unseen(&self.failed, seen))
    }
}

fn content_of(update: &FetchUpdate) -> &FetchUpdate {
    match update {
        FetchUpdate::Shared { update, .. } => update,
        update => update,
    }
}

fn snapshot_of(update: &FetchUpdate) -> Option<&SidebarSnapshot> {
    match content_of(update) {
        FetchUpdate::Fold { fold, .. } => Some(fold.workspace.snapshot()),
        FetchUpdate::Snapshot { snapshot, .. } => Some(snapshot),
        _ => None,
    }
}

fn produced_snapshot(update: &FetchUpdate) -> Option<&SidebarSnapshot> {
    match content_of(update) {
        FetchUpdate::Fold {
            source: SnapshotSource::Produced,
            ..
        }
        | FetchUpdate::Snapshot {
            source: SnapshotSource::Produced,
            ..
        } => snapshot_of(update),
        _ => None,
    }
}

fn sorted(panes: impl Iterator<Item = PaneId>) -> Vec<PaneId> {
    let mut panes: Vec<_> = panes.collect();
    panes.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    panes.dedup();
    panes
}

/// Whether `snapshot` draws `pane`, as a card's own pane or a child entry's.
fn lists(snapshot: &SidebarSnapshot, pane: &PaneId) -> bool {
    snapshot.row_owning_pane(pane).is_some()
}

/// `update` as it reads once the mux has removed `panes`: the fold's own rule for a pane
/// that closed (`SidebarSnapshot::remove_pane_rows`).
fn without_panes(update: &FetchUpdate, panes: &HashMap<PaneId, Instant>) -> FetchUpdate {
    let strip = |snapshot: &SidebarSnapshot| {
        let listed: Vec<_> = panes.keys().filter(|pane| lists(snapshot, pane)).collect();
        (!listed.is_empty()).then(|| {
            let mut snapshot = snapshot.clone();
            for pane in listed {
                snapshot.remove_pane_rows(pane);
            }
            snapshot
        })
    };
    match update {
        FetchUpdate::Shared { update, context } => FetchUpdate::Shared {
            update: Box::new(without_panes(update, panes)),
            context: context.clone(),
        },
        FetchUpdate::Fold {
            fold,
            phase,
            source,
        } => match strip(fold.workspace.snapshot()) {
            Some(snapshot) => FetchUpdate::Fold {
                fold: Arc::new(WorkspaceFold {
                    sampled_at: fold.sampled_at,
                    workspace: crate::sidebar::enrich::WorkspaceSnapshot(snapshot),
                    frame: fold.frame.clone(),
                }),
                phase: *phase,
                source: *source,
            },
            None => update.clone(),
        },
        FetchUpdate::Snapshot {
            snapshot,
            phase,
            source,
        } => match strip(snapshot) {
            Some(snapshot) => FetchUpdate::Snapshot {
                snapshot: Box::new(snapshot),
                phase: *phase,
                source: *source,
            },
            None => update.clone(),
        },
        update => update.clone(),
    }
}

/// Strip any producer-health verdict from `update` so a republish carries paintable data
/// without resetting a view's failure streak or marking an active outage recovered.
fn as_cached(update: FetchUpdate) -> FetchUpdate {
    match update {
        FetchUpdate::Shared { update, context } => FetchUpdate::Shared {
            update: Box::new(as_cached(*update)),
            context,
        },
        FetchUpdate::Fold { fold, phase, .. } => FetchUpdate::Fold {
            fold,
            phase,
            source: SnapshotSource::Cached,
        },
        FetchUpdate::Snapshot {
            snapshot, phase, ..
        } => FetchUpdate::Snapshot {
            snapshot,
            phase,
            source: SnapshotSource::Cached,
        },
        update => update,
    }
}

#[derive(Clone, Default)]
pub(super) struct Cursor {
    pub(super) revision: u64,
    pub(super) accepted: Option<Arc<FetchUpdate>>,
}

impl Cursor {
    pub(super) fn replay(
        &mut self,
        update: FetchUpdate,
        project: impl FnOnce(&WorkspaceFold) -> crate::store::snapshot::SidebarSnapshot,
        clock_only: bool,
    ) -> FetchUpdate {
        let (update, context) = update.into_parts();
        let update = match update {
            FetchUpdate::Fold {
                fold,
                phase,
                source,
            } => FetchUpdate::Snapshot {
                snapshot: Box::new(project(&fold)),
                phase,
                source,
            },
            update => update,
        };
        let full = Arc::new(match context {
            Some(context) => FetchUpdate::Shared {
                update: Box::new(update),
                context,
            },
            None => update,
        });
        let update = if clock_only
            && self
                .accepted
                .as_ref()
                .is_some_and(|prior| full.same_content(prior))
        {
            FetchUpdate::unchanged(full.clone())
        } else {
            (*full).clone()
        };
        if full.is_success() {
            self.accepted = Some(full);
        }
        update
    }
}

#[derive(Default)]
pub(super) struct Reductions {
    pub(super) content: u64,
    pub(super) unchanged: u64,
}

pub(super) struct Entry {
    pub(super) state: ViewState,
    pub(super) context: Option<ViewContext>,
    pub(super) cursor: Cursor,
    pub(super) last_pane: Option<PaneId>,
    pub(super) unpainted: bool,
    pub(super) activity: u64,
    input_seen: bool,
    /// Retention starts when the last client and painter leave. A sampled view whose clients
    /// all moved to other views is dropped instead if no client or painter still holds it.
    unbound_since: Option<Instant>,
}

#[derive(Clone)]
struct Client {
    view: ViewId,
    pane: Option<PaneId>,
    focused: PaneId,
    departed: Option<Instant>,
}

#[derive(Clone, PartialEq, Eq)]
struct ClientRoute {
    client_id: MuxClientId,
    pane: Option<PaneId>,
    focused: PaneId,
}

impl Views {
    #[cfg(test)]
    pub(super) fn selections_for_test(&self) -> Vec<(ViewId, Option<PaneId>)> {
        self.entries
            .iter()
            .map(|(id, entry)| (*id, entry.state.selected_pane.clone()))
            .collect()
    }

    pub(super) fn command_target(&self) -> Result<(ViewId, &PaneId), &'static str> {
        let mut clients = self
            .clients
            .values()
            .filter(|client| client.departed.is_none());
        let first = clients.next().ok_or("no attached clients")?;
        let pane = first.pane.as_ref().ok_or("client's tab has no sidebar")?;
        for client in clients {
            if client.pane.is_none() {
                return Err("client's tab has no sidebar");
            }
            if client.view != first.view {
                return Err("clients view different tabs; focus one client");
            }
        }
        if self.panes.get(pane) != Some(&first.view) {
            return Err("sidebar view is not ready; try again");
        }
        Ok((first.view, pane))
    }

    /// The one live client viewing the sidebar `pane`, if exactly one does.
    pub(super) fn sole_viewer(&self, pane: &PaneId) -> Option<&MuxClientId> {
        let mut viewers = self.viewers(pane);
        let id = viewers.next()?;
        viewers.next().is_none().then_some(id)
    }

    /// The live clients viewing the sidebar `pane`.
    pub(super) fn viewers(&self, pane: &PaneId) -> impl Iterator<Item = &MuxClientId> {
        self.live_clients()
            .filter(move |(_, client)| client.pane.as_ref() == Some(pane))
            .map(|(id, _)| id)
    }

    fn live_clients(&self) -> impl Iterator<Item = (&MuxClientId, &Client)> {
        self.clients
            .iter()
            .filter(|(_, client)| client.departed.is_none())
    }

    pub(super) fn mapped(&self, pane: &PaneId) -> bool {
        self.panes.contains_key(pane)
    }

    pub(super) fn mirror_view(&self) -> Option<(ViewId, &ViewState, &ViewContext, u64)> {
        let id = self.most_recent(|id| {
            self.entries[&id].state.layout_sequence != 0
                && self.panes.values().any(|painted| *painted == id)
        })?;
        let entry = &self.entries[&id];
        Some((
            id,
            &entry.state,
            entry.context.as_ref()?,
            entry.cursor.revision,
        ))
    }

    fn mirror_pane(&self, id: ViewId) -> Option<PaneId> {
        self.entries[&id]
            .last_pane
            .as_ref()
            .filter(|pane| self.panes.get(*pane) == Some(&id))
            .cloned()
            .or_else(|| {
                self.panes
                    .iter()
                    .filter(|(_, view)| **view == id)
                    .map(|(pane, _)| pane)
                    .min_by(|left, right| left.as_str().cmp(right.as_str()))
                    .cloned()
            })
    }

    pub(super) fn fresh_fold(
        &self,
        now: Instant,
        tick: Duration,
        watched: bool,
    ) -> Option<Arc<WorkspaceFold>> {
        let max_age = super::timing::fold_interval(watched, tick).saturating_add(tick);
        self.fold
            .as_ref()
            .filter(|fold| now.saturating_duration_since(fold.sampled_at) < max_age)
            .cloned()
    }

    /// One refresher waits at a time; retain its first qualifying outcome, not a queue.
    pub(super) fn wait_for_fold(
        &mut self,
        requested_at: Instant,
    ) -> Receiver<Result<Arc<WorkspaceFold>, String>> {
        let (reply, receiver) = sync_channel(1);
        self.fold_waiter = Some(FoldWaiter {
            requested_at,
            reply,
        });
        receiver
    }

    /// Enter `update` into every view with what departed panes draw already removed. A
    /// departure lapses at its bound and is forgotten once a produced snapshot no longer
    /// lists its pane.
    pub(super) fn publish(&mut self, update: FetchUpdate, now: Instant) {
        self.departed.retain(|_, until| now < *until);
        let mut forgotten = Vec::new();
        if let Some(snapshot) = produced_snapshot(&update) {
            self.departed.retain(|pane, _| {
                let listed = lists(snapshot, pane);
                if !listed {
                    forgotten.push(pane.clone());
                }
                listed
            });
        }
        let raw = update;
        let update = without_panes(&raw, &self.departed);
        let content = match &update {
            FetchUpdate::Shared { update, .. } => update.as_ref(),
            update => update,
        };
        if let FetchUpdate::Fold { fold, .. } = content {
            self.fold = Some(fold.clone());
        }
        let reply = self.fold_waiter.as_ref().and_then(|waiter| match content {
            FetchUpdate::Fold { fold, .. } if fold.sampled_at > waiter.requested_at => {
                Some(Ok(fold.clone()))
            }
            FetchUpdate::Failed { error } => Some(Err(error.clone())),
            _ => None,
        });
        self.revision += 1;
        self.published.push(self.revision, raw);
        self.latest.push(self.revision, update);
        self.latest.departed = sorted(self.departed.keys().cloned().chain(forgotten));
        self.refresh(now);
        if let Some(reply) = reply
            && let Some(waiter) = self.fold_waiter.take()
        {
            let _ = waiter.reply.try_send(reply);
        }
    }

    pub(super) fn refresh(&mut self, now: Instant) {
        if let Some(fold) = &self.fold {
            let retention = Duration::from_millis(fold.workspace.snapshot().sidebar.afk_after_ms());
            if let Some(frame) = fold.frame.clone()
                && self
                    .sampled_frame
                    .as_ref()
                    .is_none_or(|old| !Arc::ptr_eq(old, &frame))
            {
                self.reconcile_frame(&frame, now, retention);
                self.sampled_frame = Some(frame);
            }
            self.retention = Some(retention);
        }
        if let Some(retention) = self.retention {
            self.expire(now, retention);
        }
    }

    pub(super) fn resolved(&self, pane: &PaneId) -> bool {
        self.resolved_panes().any(|resolved| resolved == pane)
    }

    fn resolved_panes(&self) -> impl Iterator<Item = &PaneId> {
        self.clients
            .values()
            .filter(|client| client.departed.is_none())
            .filter_map(|client| client.pane.as_ref())
    }

    fn on_screen_panes(&self) -> impl Iterator<Item = &PaneId> {
        self.last_sample
            .iter()
            .flatten()
            .filter_map(|route| route.pane.as_ref())
    }

    pub(super) fn has_sample(&self) -> bool {
        self.last_sample.is_some()
    }

    pub(super) fn note_focus_event(&mut self, focused: &[PaneId], unfocused: &[PaneId], sent: u64) {
        if self
            .focus_event
            .as_ref()
            .is_none_or(|(stamp, _)| sent >= *stamp)
        {
            self.focus_event = Some((sent, focused.iter().chain(unfocused).cloned().collect()));
        }
        // The pane left behind applies first, so the pane focused now wins its tab.
        self.work_focus
            .push((sent, unfocused.iter().chain(focused).cloned().collect()));
    }

    /// Mark the card owning `pane` as closing in every view until the loop-clock `until_ms`,
    /// or lift the mark from every view with `None`.
    pub(super) fn note_closing(&mut self, pane: &PaneId, until_ms: Option<u64>) {
        for entry in self.entries.values_mut() {
            match until_ms {
                Some(until_ms) => entry.state.closing.insert(pane.clone(), until_ms),
                None => entry.state.closing.remove(pane),
            };
        }
    }

    /// Treat `panes` as gone from every view until `CLOSING_MARK_BOUND_MS` past `now`:
    /// their own rows leave, and a child entry keeps no pane. True when a view drew one.
    pub(super) fn depart(&mut self, panes: &[PaneId], now: Instant) -> bool {
        let drawn = self
            .published
            .newest()
            .and_then(snapshot_of)
            .is_some_and(|snapshot| {
                panes
                    .iter()
                    .any(|pane| !self.departed.contains_key(pane) && lists(snapshot, pane))
            });
        let until = now + Duration::from_millis(super::plane::CLOSING_MARK_BOUND_MS);
        self.departed
            .extend(panes.iter().map(|pane| (pane.clone(), until)));
        if drawn {
            self.republish();
        }
        drawn
    }

    /// Whether a client views the tab `panes` close, by this host's own routing: a sidebar of
    /// that tab paints a view or a client resolves to it. `None` when it cannot tell: no frame
    /// yet, or no tab or sidebar of the tab in it.
    pub(super) fn closing_tab_viewed(&self, panes: &[PaneId]) -> Option<bool> {
        let frame = self.fold.as_ref()?.frame.as_ref()?;
        let tab = frame.tabs.iter().find(|tab| {
            tab.panes
                .iter()
                .any(|listed| panes.contains(&listed.pane_id))
        })?;
        let mut sidebars = tab
            .panes
            .iter()
            .filter(|listed| {
                listed
                    .current
                    .command
                    .as_deref()
                    .is_some_and(crate::pane::command_is_sidebar_chrome)
            })
            .peekable();
        sidebars.peek()?;
        Some(
            sidebars
                .any(|sidebar| self.mapped(&sidebar.pane_id) || self.resolved(&sidebar.pane_id)),
        )
    }

    /// Bring a departed `pane` back into every view; true when it had departed.
    pub(super) fn restore(&mut self, pane: &PaneId) -> bool {
        let restored = self.departed.remove(pane).is_some();
        if restored {
            self.republish();
        }
        restored
    }

    /// Derive every view's outcomes again from what the worker published, under a new
    /// revision, so each view replays its newest one. Republished successes are stamped
    /// `SnapshotSource::Cached` so they carry no producer-health verdict and leave a view's
    /// failure streak and outage alert untouched; any newer failure keeps its revision so a
    /// lagging view still replays it after the success while a caught-up view does not count it
    /// twice.
    fn republish(&mut self) {
        self.revision += 1;
        let mut latest = self.published.clone();
        for (_, update) in [&mut latest.completed, &mut latest.interim]
            .into_iter()
            .flatten()
        {
            *update = as_cached(without_panes(update, &self.departed));
        }
        if let Some((revision, update)) = latest.interim.as_mut().or(latest.completed.as_mut()) {
            *revision = self.revision;
            if let FetchUpdate::Fold { fold, .. } = content_of(update) {
                self.fold = Some(fold.clone());
            }
        }
        latest.departed = sorted(self.departed.keys().cloned());
        self.latest = latest;
    }

    /// Mark the paneless child `id` as reopening in every view until `until_ms`,
    /// or lift the mark from every view with `None`.
    pub(super) fn note_reopening(&mut self, id: &str, until_ms: Option<u64>) {
        for entry in self.entries.values_mut() {
            match until_ms {
                Some(until_ms) => entry.state.reopening.insert(id.to_owned(), until_ms),
                None => entry.state.reopening.remove(id),
            };
        }
    }

    /// The focus events recorded since the last take, in recorded order.
    pub(super) fn take_work_focus(&mut self) -> Vec<(u64, Vec<PaneId>)> {
        std::mem::take(&mut self.work_focus)
    }

    pub(super) fn attributed_focus_event(&self, pane: &PaneId) -> Option<u64> {
        let (stamp, panes) = self.focus_event.as_ref()?;
        if pane.mux() == crate::MuxName::Tmux || !self.has_sample() {
            return Some(*stamp);
        }
        let id = self.panes.get(pane)?;
        let frame = self.fold.as_ref()?.frame.as_ref()?;
        let mut witnessed = false;
        for tab in frame.tabs.iter().filter(|tab| {
            tab.panes
                .iter()
                .any(|candidate| panes.contains(&candidate.pane_id))
        }) {
            for client in self.clients.values().filter(|client| {
                client.departed.is_none()
                    && tab
                        .panes
                        .iter()
                        .any(|candidate| candidate.pane_id == client.focused)
            }) {
                witnessed = true;
                if client.view != *id {
                    return None;
                }
            }
        }
        witnessed.then_some(*stamp)
    }

    /// Whether the latest frame shows `pane`'s tab viewed; a frameless fold observes nothing.
    pub(super) fn observed(&self, pane: &PaneId) -> Option<bool> {
        observed(self.fold.as_deref(), pane)
    }

    #[cfg(test)]
    pub(super) fn presentation(
        &mut self,
        pane: &PaneId,
        now: Instant,
        input: bool,
    ) -> (ViewId, &mut Entry) {
        let (id, entry, _) = self.catch_up(pane, now, input);
        (id, entry)
    }

    /// Route `pane` to its view, with the outcomes that view has not reduced yet.
    pub(super) fn catch_up(
        &mut self,
        pane: &PaneId,
        now: Instant,
        input: bool,
    ) -> (ViewId, &mut Entry, &Latest) {
        let id = self.route(pane, now);
        if input {
            self.touch(id, now);
            self.entry_mut(id).input_seen = true;
        }
        // IDs originate in `fork`; expiry removes their routing references in the same transition.
        let entry = self.entries.get_mut(&id).expect("routed view exists");
        (id, entry, &self.latest)
    }

    /// The retained view whose dispatched jump targets `target`.
    pub(super) fn dispatched(
        &mut self,
        target: &PaneId,
    ) -> Option<(&mut ViewState, &mut ViewContext)> {
        self.entries.values_mut().find_map(|entry| {
            let Entry { state, context, .. } = entry;
            let context = context.as_mut()?;
            let dispatched = context
                .focus_rollback
                .as_ref()
                .is_some_and(|rollback| rollback.target == *target)
                || context.pending_input_focus.as_ref() == Some(target);
            dispatched.then_some((state, context))
        })
    }

    pub(super) fn supersede_focus_input(&mut self, input: crate::ids::FocusNonce) {
        for entry in self.entries.values_mut() {
            if let Some(context) = &mut entry.context {
                context.supersede_focus_input(&mut entry.state, input);
            }
        }
    }

    pub(super) fn acknowledge_focus_input(
        &mut self,
        input: crate::ids::FocusNonce,
        nonce: crate::ids::FocusNonce,
    ) {
        for entry in self.entries.values_mut() {
            if let Some(context) = &mut entry.context {
                context.acknowledge_focus_input(input, nonce);
            }
        }
    }

    /// Roll back or notify any views whose active pick or rollback belongs to
    /// the failed jump so retirement of the anchor file (including by another
    /// attachment) cannot strand them without the rollback or failure notice.
    /// Returns every painted pane currently mapped to a changed view so the
    /// caller can wake those attachments to refold and repaint.
    pub(super) fn roll_back_matching(
        &mut self,
        pane: &PaneId,
        nonce: crate::ids::FocusNonce,
        now: Instant,
    ) -> Vec<PaneId> {
        let mut changed_views = HashSet::new();
        for (&id, entry) in &mut self.entries {
            let Some(context) = &mut entry.context else {
                continue;
            };
            if !context.matches_focus_anchor(pane, nonce) {
                continue;
            }
            context.retired_anchor_nonce = Some(nonce);
            let effect = context.apply_focus_failure(&mut entry.state, pane, now);
            if effect == super::view_state::FocusFailureEffect::RolledBack {
                super::selection::reconcile_selection(&mut entry.state, &context.current, None);
            }
            if effect != super::view_state::FocusFailureEffect::None {
                context.rollback_refold_pending = true;
                changed_views.insert(id);
            }
        }
        if changed_views.is_empty() {
            return Vec::new();
        }
        self.panes
            .iter()
            .filter(|(_, id)| changed_views.contains(id))
            .map(|(pane, _)| pane.clone())
            .collect()
    }

    pub(super) fn retained(&mut self, id: ViewId) -> Option<&mut ViewContext> {
        self.entries.get_mut(&id)?.context.as_mut()
    }

    #[cfg(test)]
    pub(super) fn retained_state(&self, id: ViewId) -> Option<&ViewState> {
        Some(&self.entries.get(&id)?.state)
    }

    pub(super) fn peek(&self, pane: &PaneId) -> Option<(&ViewState, &ViewContext)> {
        let entry = self.entries.get(self.panes.get(pane)?)?;
        Some((&entry.state, entry.context.as_ref()?))
    }

    pub(super) fn unpaint(&mut self, pane: &PaneId, now: Instant) {
        if self.resolved(pane) {
            return;
        }
        let Some(id) = self.panes.remove(pane) else {
            return;
        };
        let entry = self.entry_mut(id);
        entry.unpainted = true;
        entry.unbound_since = Some(now);
        if let Some(context) = &mut entry.context {
            context.tab_read_dwell_until = None;
        }
    }

    pub(super) fn reconcile_frame(&mut self, frame: &PaneFrame, now: Instant, retention: Duration) {
        if !frame.client_view_fresh {
            self.retention = Some(retention);
            return;
        }
        let clients: Vec<_> = frame
            .client_views
            .iter()
            .map(|client| ClientRoute {
                client_id: client.client_id.clone(),
                pane: frame
                    .tabs
                    .iter()
                    .find(|tab| tab.panes.iter().any(|pane| pane.pane_id == client.pane_id))
                    .and_then(|tab| {
                        let focused = tab
                            .panes
                            .iter()
                            .find(|pane| pane.pane_id == client.pane_id)?;
                        if focused
                            .current
                            .command
                            .as_deref()
                            .is_some_and(crate::pane::command_is_sidebar_chrome)
                        {
                            return Some(focused);
                        }
                        tab.panes.iter().find(|pane| {
                            pane.current
                                .command
                                .as_deref()
                                .is_some_and(crate::pane::command_is_sidebar_chrome)
                        })
                    })
                    .map(|pane| pane.pane_id.clone()),
                focused: client.pane_id.clone(),
            })
            .collect();
        self.reconcile_routes(&clients, &frame.unrouted_clients, true, now, retention);
    }

    pub(super) fn focused(&self, pane: &PaneId) -> Option<PaneId> {
        let id = *self.panes.get(pane)?;
        let mut focused = self
            .clients
            .values()
            .filter(|client| client.view == id && client.departed.is_none())
            .map(|client| &client.focused);
        let first = focused.next()?;
        (first != pane && focused.all(|focus| focus == first)).then(|| first.clone())
    }

    pub(super) fn parked(&self, pane: &PaneId) -> bool {
        self.panes.get(pane).is_some_and(|id| {
            self.clients.values().any(|client| {
                client.view == *id && client.departed.is_none() && &client.focused == pane
            })
        })
    }

    pub(super) fn focused_panes(&self, pane: &PaneId) -> Vec<PaneId> {
        let Some(id) = self.panes.get(pane) else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        self.clients
            .values()
            .filter(|client| client.view == *id && client.departed.is_none())
            .filter(|client| &client.focused != pane)
            .filter(|client| seen.insert(client.focused.clone()))
            .map(|client| client.focused.clone())
            .collect()
    }

    #[cfg(test)]
    pub(super) fn context(
        &mut self,
        pane: &PaneId,
        now: Instant,
        initial: SidebarSnapshot,
    ) -> &mut ViewContext {
        let id = self.route(pane, now);
        self.entry_mut(id)
            .context
            .get_or_insert_with(|| ViewContext::new(initial, now))
    }

    #[cfg(test)]
    pub(super) fn reconcile(
        &mut self,
        clients: &[ClientPaneView],
        fresh: bool,
        now: Instant,
        retention: Duration,
    ) {
        let clients: Vec<_> = clients
            .iter()
            .map(|client| ClientRoute {
                client_id: client.client_id.clone(),
                pane: Some(client.pane_id.clone()),
                focused: client.pane_id.clone(),
            })
            .collect();
        self.reconcile_routes(&clients, &[], fresh, now, retention);
    }

    fn reconcile_routes(
        &mut self,
        clients: &[ClientRoute],
        unrouted: &[MuxClientId],
        fresh: bool,
        now: Instant,
        retention: Duration,
    ) {
        self.retention = Some(retention);
        if !fresh {
            return;
        }
        self.expire(now, retention);
        let attached: BTreeSet<_> = clients
            .iter()
            .map(|route| route.client_id.clone())
            .chain(unrouted.iter().cloned())
            .collect();
        if self
            .last_attached
            .as_ref()
            .is_some_and(|last| !attached.is_subset(last))
        {
            self.client_attaches += 1;
        }
        self.last_attached = Some(attached);
        let mut sample = clients.to_vec();
        sample.sort_by(|left, right| left.client_id.cmp(&right.client_id));
        if self.last_sample.as_ref() == Some(&sample) {
            return;
        }

        let old_clients = self.clients.clone();
        let old_views: HashSet<_> = old_clients.values().map(|client| client.view).collect();
        let activity: BTreeMap<_, _> = self
            .entries
            .iter()
            .map(|(&id, entry)| (id, entry.activity))
            .collect();
        let most_recent = self.most_recent(|_| true);
        let mut destinations: HashMap<PaneId, Vec<MuxClientId>> = HashMap::new();
        for client in &sample {
            let Some(pane) = &client.pane else {
                continue;
            };
            destinations
                .entry(pane.clone())
                .or_default()
                .push(client.client_id.clone());
        }
        let mut destinations: Vec<_> = destinations.into_iter().collect();
        destinations.sort_by(|(_, left), (_, right)| {
            let priority = |clients: &[MuxClientId]| {
                clients
                    .iter()
                    .filter_map(|client| old_clients.get(client))
                    .map(|client| activity[&client.view])
                    .max()
                    .unwrap_or(0)
            };
            priority(right)
                .cmp(&priority(left))
                .then_with(|| left[0].cmp(&right[0]))
        });

        let mut panes = HashMap::new();
        let mut assigned = HashSet::new();
        // Continuing viewers reserve their destination before any arrival can take it.
        for (pane, clients) in &destinations {
            if let Some(client) = clients.iter().find_map(|id| {
                old_clients
                    .get(id)
                    .filter(|client| client.pane.as_ref() == Some(pane))
            }) {
                panes.insert(pane.clone(), client.view);
                assigned.insert(client.view);
            }
        }
        for (pane, clients) in &destinations {
            if let Some(&view) = panes.get(pane) {
                if clients.iter().any(|id| {
                    old_clients
                        .get(id)
                        .is_none_or(|client| client.pane.as_ref() != Some(pane))
                }) {
                    self.touch(view, now);
                }
                continue;
            }
            let source = clients
                .iter()
                .filter_map(|id| old_clients.get(id).map(|client| (id, client.view)))
                .max_by(|(left_client, left), (right_client, right)| {
                    activity[left]
                        .cmp(&activity[right])
                        .then_with(|| right_client.cmp(left_client))
                })
                .map(|(_, view)| view)
                .or(most_recent);
            let source_shared = old_clients.iter().any(|(id, client)| {
                Some(client.view) == source && client.departed.is_none() && !clients.contains(id)
            });
            let source = self
                .panes
                .get(pane)
                .copied()
                .filter(|id| {
                    !old_clients.values().any(|client| client.view == *id)
                        && activity[id] > self.sample_activity
                        && (source_shared
                            || source.is_none_or(|source| activity[id] >= activity[&source]))
                })
                .or(source);
            let view = match source {
                Some(source)
                    if !assigned.contains(&source)
                        && !old_clients.iter().any(|(id, client)| {
                            client.view == source
                                && client.departed.is_some()
                                && !clients.contains(id)
                        }) =>
                {
                    source
                }
                source => self.fork(source, now),
            };
            self.touch(view, now);
            panes.insert(pane.clone(), view);
            assigned.insert(view);
        }

        let mut next_clients = BTreeMap::new();
        for client in &sample {
            let view = if let Some(pane) = &client.pane {
                panes[pane]
            } else {
                let source = old_clients
                    .get(&client.client_id)
                    .map(|client| client.view)
                    .or(most_recent);
                match source {
                    Some(id)
                        if !assigned.contains(&id)
                            && !old_clients
                                .values()
                                .any(|client| client.view == id && client.departed.is_some()) =>
                    {
                        id
                    }
                    source => self.fork(source, now),
                }
            };
            assigned.insert(view);
            self.entry_mut(view).unbound_since = None;
            next_clients.insert(
                client.client_id.clone(),
                Client {
                    view,
                    pane: client.pane.clone(),
                    focused: client.focused.clone(),
                    departed: None,
                },
            );
        }
        let mut departed_copies = HashMap::new();
        for (id, mut client) in old_clients {
            if next_clients.contains_key(&id) {
                continue;
            }
            if client.departed.is_none() {
                if assigned.contains(&client.view) {
                    client.view = *departed_copies
                        .entry(client.view)
                        .or_insert_with(|| self.fork(Some(client.view), now));
                }
                client.departed = Some(now);
                client.pane = None;
                self.entry_mut(client.view).unbound_since = Some(now);
            }
            next_clients.insert(id, client);
        }
        self.clients = next_clients;
        self.entries.retain(|id, _| {
            !old_views.contains(id)
                || self.clients.values().any(|client| client.view == *id)
                || panes.values().any(|painted| painted == id)
        });
        for (id, entry) in &mut self.entries {
            if !panes.values().any(|painted| painted == id) {
                if self.panes.values().any(|painted| painted == id)
                    && !self.clients.values().any(|client| client.view == *id)
                {
                    entry.unbound_since = Some(now);
                }
                entry.unpainted = true;
                if let Some(context) = &mut entry.context {
                    context.tab_read_dwell_until = None;
                }
            }
        }
        self.panes = panes;
        self.last_sample = Some(sample);
        self.sample_activity = self.activity;
        self.expire(now, retention);
    }

    #[cfg(test)]
    pub(super) fn paint(&mut self, pane: &PaneId, now: Instant) -> &mut ViewState {
        let id = self.route(pane, now);
        &mut self.entry_mut(id).state
    }

    #[cfg(test)]
    pub(super) fn input(&mut self, pane: &PaneId, now: Instant) -> &mut ViewState {
        let id = self.route(pane, now);
        self.touch(id, now);
        self.entry_mut(id).input_seen = true;
        &mut self.entry_mut(id).state
    }

    pub(super) fn land(&mut self, source: ViewId, pane: &PaneId, now: Instant) {
        self.refresh(now);
        if self.resolved(pane) || !self.entries.contains_key(&source) {
            return;
        }
        let held_elsewhere = self
            .panes
            .iter()
            .any(|(held_pane, id)| held_pane != pane && *id == source);
        let departed = self
            .clients
            .values()
            .any(|client| client.view == source && client.departed.is_some());
        let view = if held_elsewhere || departed {
            self.fork(Some(source), now)
        } else {
            source
        };
        if self.panes.get(pane).is_some_and(|current| *current != view) {
            self.unpaint(pane, now);
        }
        self.touch(view, now);
        self.panes.insert(pane.clone(), view);
    }

    /// A change to this routing or to `reconcile_routes` rules on, and tests, each
    /// retained view a pane can land on against a live client's current view: an
    /// anonymous view, a view another pane holds, a departed client's own view, and
    /// the copy `fork` makes of a departed or held view.
    fn route(&mut self, pane: &PaneId, now: Instant) -> ViewId {
        if let Some(retention) = self.retention {
            self.expire(now, retention);
        }
        if let Some(&view) = self.panes.get(pane) {
            return view;
        }
        let attached: Vec<_> = self
            .clients
            .iter()
            .filter(|(_, client)| client.departed.is_none())
            .map(|(id, client)| (id.clone(), client.view, client.pane.clone()))
            .collect();
        let view = if let [(client, view, None)] = attached.as_slice() {
            let view = *view;
            self.panes.retain(|_, held| *held != view);
            // `attached` was collected from this unchanged client map above.
            self.clients.get_mut(client).expect("attached client").pane = Some(pane.clone());
            view
        } else if let Some(view) = self.most_recent(|id| {
            let departed = self
                .clients
                .values()
                .any(|client| client.view == id && client.departed.is_some());
            !self.panes.values().any(|held| *held == id)
                && !(departed && !attached.is_empty())
                && (self.entries[&id].input_seen
                    || self.clients.values().any(|client| client.view == id))
        }) {
            if self
                .clients
                .values()
                .any(|client| client.view == view && client.departed.is_some())
            {
                self.fork(Some(view), now)
            } else {
                view
            }
        } else {
            let painting = |id| self.panes.values().any(|held| *held == id);
            let source = self
                .most_recent(|id| {
                    painting(id)
                        && self
                            .clients
                            .values()
                            .any(|client| client.view == id && client.departed.is_none())
                })
                .or_else(|| self.most_recent(painting))
                .or_else(|| self.most_recent(|_| true));
            self.fork(source, now)
        };
        self.touch(view, now);
        self.panes.insert(pane.clone(), view);
        view
    }

    fn most_recent(&self, include: impl Fn(ViewId) -> bool) -> Option<ViewId> {
        self.entries
            .iter()
            .filter(|(id, _)| include(**id))
            .max_by_key(|(id, entry)| (entry.activity, **id))
            .map(|(&id, _)| id)
    }

    fn fork(&mut self, source: Option<ViewId>, now: Instant) -> ViewId {
        let state = source
            .map(|id| self.entries[&id].state.clone())
            .unwrap_or_default();
        let activity = source.map_or(0, |id| self.entries[&id].activity);
        let context = source.and_then(|id| self.entries[&id].context.clone());
        let (cursor, last_pane, unpainted) = source.map_or((Cursor::default(), None, true), |id| {
            let source = &self.entries[&id];
            (
                source.cursor.clone(),
                source.last_pane.clone(),
                source.unpainted,
            )
        });
        self.next_id += 1;
        let id = ViewId(self.next_id);
        self.entries.insert(
            id,
            Entry {
                state,
                context,
                cursor,
                last_pane,
                unpainted,
                activity,
                // Input on the source does not establish an anonymous viewer of this copy.
                input_seen: false,
                unbound_since: Some(now),
            },
        );
        id
    }

    fn touch(&mut self, id: ViewId, now: Instant) {
        self.activity += 1;
        let activity = self.activity;
        let entry = self.entry_mut(id);
        entry.activity = activity;
        if entry.unbound_since.is_some() {
            entry.unbound_since = Some(now);
        }
    }

    fn expire(&mut self, now: Instant, retention: Duration) {
        self.clients.retain(|_, client| {
            client
                .departed
                .is_none_or(|departed| now.saturating_duration_since(departed) < retention)
        });
        self.entries.retain(|id, entry| {
            self.clients.values().any(|client| client.view == *id)
                || self.panes.values().any(|painted| painted == id)
                || entry
                    .unbound_since
                    .is_some_and(|since| now.saturating_duration_since(since) < retention)
        });
        self.panes.retain(|_, view| self.entries.contains_key(view));
    }

    fn entry_mut(&mut self, id: ViewId) -> &mut Entry {
        // IDs originate in `fork`; expiry removes their routing references in the same transition.
        self.entries.get_mut(&id).expect("routed view exists")
    }
}

#[cfg(test)]
mod tests;
