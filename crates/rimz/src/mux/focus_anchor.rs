//! Durable two-phase intent for RimZ-initiated attached-client focus actions.
//!
//! The request supplies a short presentation overlay before mux dispatch.
//! Command acceptance and native client observations confirm, supersede,
//! invalidate, fence, or fail that overlay independently.
//! A card placement carries the source frame's opening set so its landing paint
//! can reproduce that geometry.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::disk::{atomic, paths::RuntimePaths};
use crate::ids::{FocusNonce, PaneId};
use crate::mux::{ClientFocusOptions, MuxBackend};
use crate::pane::ClientPaneView;

/// How long a jump scroll anchor stays applicable. Long enough for the
/// destination tab to refold and adopt the focus after the jump's nudge. This
/// also bounds how long an unconfirmed jump intent outranks observed focus; an
/// older anchor is a stale jump and is ignored.
pub(crate) const FOCUS_ANCHOR_FRESH: Duration = Duration::from_millis(2500);

const FOCUS_ANCHOR_VERSION: &str = "rimz.focus-anchor.v4";

#[cfg(test)]
thread_local! {
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_reads() -> usize {
    READS.with(|reads| reads.replace(0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FocusOrigin {
    User,
    AutomaticRepair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FocusIntentState {
    Requested,
    Applied,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusAnchor {
    pub(crate) nonce: FocusNonce,
    pub(crate) session_name: String,
    pub(crate) pane_id: PaneId,
    pub(crate) origin: FocusOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repair_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) input_at_ms: Option<u64>,
    pub(crate) issued_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) applied_at_ms: Option<u64>,
    pub(crate) state: FocusIntentState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) pre_action: Vec<ClientPaneView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_pane: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) placement: Option<FocusPlacement>,
    #[serde(default)]
    pub(crate) order: Option<FrozenOrder>,
}

impl FocusAnchor {
    pub(crate) fn stamp_ms(&self) -> u64 {
        self.applied_at_ms.unwrap_or(self.issued_at_ms)
    }

    pub(crate) fn is_fresh_at(&self, now_ms: u64) -> bool {
        is_fresh(self.stamp_ms(), now_ms)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusPresentation {
    Target(Box<FocusAnchor>),
    Fence,
}

/// Compact pulled truth retained by the renderer while no realtime overlay
/// needs the full snapshot. Focus resolution reads only pane membership,
/// session/client observations, and the pane observation stamp.
#[derive(Clone, Debug)]
pub(crate) struct FocusObservation {
    pub(crate) panes_observed_at_ms: Option<u64>,
    pub(crate) pane_session_name: Option<String>,
    pub(crate) pane_ids: HashSet<PaneId>,
    extra_pane_ids: HashSet<PaneId>,
    pub(crate) presence_known: bool,
    pub(crate) client_views: Vec<ClientPaneView>,
}

impl FocusObservation {
    pub(crate) fn from_snapshot(
        snapshot: &crate::store::snapshot::SidebarSnapshot,
        own_pane: Option<&PaneId>,
    ) -> Self {
        let mut extra_pane_ids = HashSet::new();
        if let Some(view) = &snapshot.own_view {
            if let Some(own) = own_pane {
                extra_pane_ids.insert(own.clone());
            }
            extra_pane_ids.extend(view.working_pane_ids.iter().cloned());
        }
        Self {
            panes_observed_at_ms: snapshot.panes_observed_at_ms,
            pane_session_name: snapshot.pane_session_name.clone(),
            pane_ids: snapshot
                .rows()
                .flat_map(|row| row.pane_ids().cloned())
                .collect(),
            extra_pane_ids,
            presence_known: snapshot.presence.is_some(),
            client_views: snapshot.client_views.clone(),
        }
    }

    fn contains_pane(&self, pane_id: &PaneId) -> bool {
        self.pane_ids.contains(pane_id) || self.extra_pane_ids.contains(pane_id)
    }
}

pub(crate) struct FocusActionRequest<'a> {
    pub pane_id: PaneId,
    pub source_pane: Option<&'a PaneId>,
    pub origin: FocusOrigin,
    pub input_at_ms: Option<u64>,
    pub repair_generation: Option<u64>,
    pub expected_pre_action: Option<&'a [ClientPaneView]>,
    pub placement: Option<FocusPlacement>,
    pub order: Option<FrozenOrder>,
}

/// A card's own first line relative to the source pane's scroll-zone top; negative when clipped
/// above it. Its opening set is consumed with the placement by the destination's landing
/// paint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FocusPlacement {
    pub(crate) row_id: String,
    pub(crate) viewport_row: isize,
    /// Row ids the source frame had open by hold or selection: the opening
    /// state `viewport_row` was measured under. The destination composes its
    /// landing frame from this set in place of its own holds and previous
    /// selection.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) held: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FocusDispatchRetries {
    pub(super) attempts: u32,
    pub(super) delay: Duration,
}

impl Default for FocusDispatchRetries {
    fn default() -> Self {
        Self {
            attempts: 1,
            delay: Duration::ZERO,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusFailureReason {
    OffTarget,
    NoObservation,
}

impl fmt::Display for FocusFailureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OffTarget => {
                f.write_str("focus did not land on target pane before observation bound")
            }
            Self::NoObservation => {
                f.write_str("no post-dispatch focus observation arrived before bound")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusObservationOutcome {
    Present,
    Fence,
    Confirmed,
    Superseded,
    Invalidated,
    Failed(FocusFailureReason),
}

#[derive(Debug, thiserror::Error)]
pub enum FocusActionError {
    #[error("sampling attached clients before focus: {0}")]
    ClientSample(#[source] crate::mux::MuxErr),
    #[error("attached-client focus changed before repair dispatch")]
    PreObservationChanged { observed: Vec<ClientPaneView> },
    #[error("serializing focus action intent: {0}")]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error("writing focus action intent: {0}")]
    Store(#[from] atomic::AtomicErr),
    #[error("dispatching focus action: {0}")]
    Dispatch(#[source] crate::mux::MuxErr),
    #[error("focus action was superseded before dispatch")]
    Superseded,
}

/// A snapshot of painted row/group order and the rows visible in that frame.
///
/// Group keys and row ids preserve presentation order. `visible` names the row
/// ids the renderer painted, so a peer renderer can keep cap exemptions stable
/// while it adopts a shared hold.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FrozenOrder {
    pub(crate) groups: Vec<String>,
    pub(crate) rows: Vec<FrozenRow>,
    pub(crate) visible: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FrozenRow {
    pub(crate) id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pane: Option<String>,
}

pub(crate) fn store(runtime: &RuntimePaths, anchor: &FocusAnchor) -> atomic::Result<()> {
    let path = runtime.focus_anchor_path();
    let file = FocusAnchorFile {
        v: FOCUS_ANCHOR_VERSION.to_owned(),
        anchor: anchor.clone(),
    };
    atomic::write_temp_then_rename_cache(&path, &file)
}

pub(crate) fn load(runtime: &RuntimePaths) -> Option<FocusAnchor> {
    #[cfg(test)]
    READS.with(|reads| reads.set(reads.get() + 1));
    let path = runtime.focus_anchor_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            debug!(path = %path.display(), error = %err, "sidebar focus anchor unreadable");
            return None;
        }
    };
    let mut file: FocusAnchorFile = match serde_json::from_slice(&bytes) {
        Ok(file) => file,
        Err(err) => {
            debug!(path = %path.display(), error = %err, "sidebar focus anchor invalid");
            return None;
        }
    };
    // Upgrade compatibility; remove the v3 reader after the next release.
    if file.v == "rimz.focus-anchor.v3" {
        file.anchor.placement = None;
    } else if file.v != FOCUS_ANCHOR_VERSION {
        debug!(
            path = %path.display(),
            version = file.v,
            "sidebar focus anchor version ignored",
        );
        return None;
    }
    Some(file.anchor)
}

fn is_fresh(stamp_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(stamp_ms) <= FOCUS_ANCHOR_FRESH.as_millis() as u64
}

fn live_client_sample(
    backend: &dyn MuxBackend,
    session_name: &str,
) -> Result<Vec<ClientPaneView>, FocusActionError> {
    backend
        .client_view(ClientFocusOptions {
            session_name: Some(session_name.to_owned()),
            command_timeout: None,
        })
        .map(|view| view.clients)
        .map_err(FocusActionError::ClientSample)
}

pub(crate) fn request_action(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    request: FocusActionRequest<'_>,
) -> Result<FocusNonce, FocusActionError> {
    request_action_if_current_with_client_sample(
        runtime,
        session_name,
        request,
        || true,
        || live_client_sample(backend, session_name),
        crate::utils::time::unix_now_ms,
    )
}

/// Variant of [`request_action`] for sidebar user clicks: when `request.origin`
/// is [`FocusOrigin::User`], `request.expected_pre_action` is `None`, and
/// `request.pane_id` targets Zellij, samples `pre_action` from
/// [`MuxBackend::cached_client_view`] before falling back to live
/// [`MuxBackend::client_view`]. Checks `still_current` under
/// `focus-dispatch.lock` so a superseded request exits without writing a stale
/// anchor.
pub(crate) fn request_user_action(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    request: FocusActionRequest<'_>,
    still_current: impl Fn() -> bool,
) -> Result<FocusNonce, FocusActionError> {
    let use_cached_topology = request.origin == FocusOrigin::User
        && request.expected_pre_action.is_none()
        && request.pane_id.mux() == crate::ids::MuxName::Zellij;
    request_action_if_current_with_client_sample(
        runtime,
        session_name,
        request,
        still_current,
        || {
            if use_cached_topology
                && let Some((_, view)) = backend.cached_client_view(runtime, session_name)
            {
                return Ok(view.clients);
            }
            live_client_sample(backend, session_name)
        },
        crate::utils::time::unix_now_ms,
    )
}

#[cfg(test)]
pub(crate) fn request_action_with_test_sample(
    runtime: &RuntimePaths,
    session_name: &str,
    request: FocusActionRequest<'_>,
    sample: impl FnOnce() -> Result<Vec<ClientPaneView>, FocusActionError>,
    now_ms: impl FnOnce() -> u64,
) -> Result<FocusNonce, FocusActionError> {
    request_action_if_current_with_client_sample(
        runtime,
        session_name,
        request,
        || true,
        sample,
        now_ms,
    )
}

fn request_action_if_current_with_client_sample(
    runtime: &RuntimePaths,
    session_name: &str,
    request: FocusActionRequest<'_>,
    still_current: impl Fn() -> bool,
    sample: impl FnOnce() -> Result<Vec<ClientPaneView>, FocusActionError>,
    now_ms: impl FnOnce() -> u64,
) -> Result<FocusNonce, FocusActionError> {
    let FocusActionRequest {
        pane_id,
        source_pane,
        origin,
        input_at_ms,
        repair_generation,
        expected_pre_action,
        placement,
        order,
    } = request;
    let source_pane = source_pane.filter(|_| pane_id.mux() == crate::ids::MuxName::Zellij);
    // Lock order: outer `focus-dispatch.lock` serializes client sampling,
    // anchor storage, and mux dispatches across processes so a repair or slower
    // click observes any in-flight focus change and cannot overwrite a newer
    // request. Inner `focus-anchor.lock` is held only around anchor file I/O.
    let _dispatch_guard =
        crate::disk::lock::WorkspaceLock::acquire(&runtime.focus_dispatch_lock())?;
    if !still_current() {
        return Err(FocusActionError::Superseded);
    }
    let prior_anchor = expected_pre_action
        .is_some()
        .then(|| load(runtime).map(|anchor| (anchor.nonce, anchor.state)));
    let mut pre_action = sample()?;
    normalize_views(&mut pre_action);
    if let Some(expected) = expected_pre_action {
        let mut expected = expected.to_vec();
        normalize_views(&mut expected);
        let matches = match source_pane {
            Some(source) => {
                expected.retain(|view| view.pane_id == *source);
                let mut on_source: Vec<_> = pre_action
                    .iter()
                    .filter(|view| view.pane_id == *source)
                    .cloned()
                    .collect();
                normalize_views(&mut on_source);
                on_source == expected
            }
            None => pre_action == expected,
        };
        if !matches {
            return Err(FocusActionError::PreObservationChanged {
                observed: pre_action,
            });
        }
    }
    if !still_current() {
        return Err(FocusActionError::Superseded);
    }
    let _anchor_guard = crate::disk::lock::WorkspaceLock::acquire(&runtime.focus_anchor_lock())?;
    if !still_current() {
        return Err(FocusActionError::Superseded);
    }
    if let Some(prior) = prior_anchor
        && load(runtime).map(|anchor| (anchor.nonce, anchor.state)) != prior
    {
        return Err(FocusActionError::PreObservationChanged {
            observed: pre_action,
        });
    }
    let nonce = FocusNonce::new();
    let event_pane_id = pane_id.clone();
    let source_pane = source_pane.cloned();
    let anchor = FocusAnchor {
        nonce,
        session_name: session_name.to_owned(),
        pane_id,
        origin,
        repair_generation,
        input_at_ms,
        issued_at_ms: now_ms(),
        applied_at_ms: None,
        state: FocusIntentState::Requested,
        pre_action,
        source_pane,
        placement,
        order,
    };
    store(runtime, &anchor)?;
    drop(_anchor_guard);
    drop(_dispatch_guard);
    if let Err(err) = crate::wakeup::broadcast(
        runtime,
        Some(session_name),
        crate::wakeup::events::SidebarEvent::FocusIntent {
            pane_id: event_pane_id.clone(),
            nonce,
        },
    ) {
        debug!(pane = %event_pane_id, error = %err, "focus intent broadcast failed");
    }
    Ok(nonce)
}

fn dispatch_action(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    pane_id: &PaneId,
    nonce: FocusNonce,
    retries: FocusDispatchRetries,
) -> Result<bool, FocusActionError> {
    dispatch_action_with_focus(
        runtime,
        nonce,
        retries,
        || true,
        || backend.focus_pane(pane_id, Some(session_name)),
    )
}

pub(crate) fn dispatch_action_if_current(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    pane_id: &PaneId,
    source_pane: Option<&PaneId>,
    nonce: FocusNonce,
    still_current: impl Fn() -> bool,
) -> Result<bool, FocusActionError> {
    dispatch_action_with_focus(
        runtime,
        nonce,
        FocusDispatchRetries::default(),
        still_current,
        || match source_pane {
            Some(source) => backend.focus_pane_from(pane_id, source, session_name, runtime),
            None => backend.focus_pane(pane_id, Some(session_name)),
        },
    )
}

fn dispatch_action_with_focus(
    runtime: &RuntimePaths,
    nonce: FocusNonce,
    retries: FocusDispatchRetries,
    still_current: impl Fn() -> bool,
    mut focus: impl FnMut() -> crate::mux::Result<()>,
) -> Result<bool, FocusActionError> {
    let attempts = retries.attempts.max(1);
    let mut accepted_at_ms = None;
    let mut last_error = None;
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(retries.delay);
        }
        // Lock order: outer `focus-dispatch.lock` serializes client sampling,
        // anchor storage, and mux dispatches across processes, while inner
        // `focus-anchor.lock` is held only for brief file reads/writes and
        // never across `focus()` or retry sleeps. On the final attempt, keep
        // `_dispatch_guard` alive across the final anchor write so a queued
        // repair cannot sample and store between `focus()` and `Applied`.
        let _dispatch_guard =
            crate::disk::lock::WorkspaceLock::acquire(&runtime.focus_dispatch_lock())?;
        {
            let _anchor_guard =
                crate::disk::lock::WorkspaceLock::acquire(&runtime.focus_anchor_lock())?;
            let Some(mut anchor) = load(runtime).filter(|anchor| anchor.nonce == nonce) else {
                return Ok(false);
            };
            if !still_current() {
                if let Some(applied_at_ms) = accepted_at_ms
                    && anchor.state == FocusIntentState::Requested
                {
                    anchor.state = FocusIntentState::Applied;
                    anchor.applied_at_ms = Some(applied_at_ms);
                    store(runtime, &anchor)?;
                }
                return Ok(false);
            }
        }
        // Stamp dispatch start before invoking `focus()` so a post-focus sample
        // published by the plugin while `zellij pipe` is still returning reads
        // as post-dispatch (`panes_observed_at_ms >= applied_at_ms`).
        let dispatch_started_at_ms = crate::utils::time::unix_now_ms();
        match focus() {
            Ok(()) => {
                accepted_at_ms.get_or_insert(dispatch_started_at_ms);
            }
            Err(err) => last_error = Some(err),
        }
        if attempt + 1 == attempts {
            let _anchor_guard =
                crate::disk::lock::WorkspaceLock::acquire(&runtime.focus_anchor_lock())?;
            let Some(applied_at_ms) = accepted_at_ms else {
                let owns_anchor = load(runtime).is_some_and(|anchor| anchor.nonce == nonce);
                if owns_anchor {
                    if let Err(clear_err) = fs::remove_file(runtime.focus_anchor_path())
                        && clear_err.kind() != std::io::ErrorKind::NotFound
                    {
                        debug!(
                            error = %clear_err,
                            "failed focus intent cleanup after dispatch error"
                        );
                    }
                } else if !still_current() {
                    return Ok(false);
                }
                // `attempts.max(1)` guarantees an all-error run retains its final error.
                return Err(FocusActionError::Dispatch(
                    last_error.expect("focus retry loop ran at least once"),
                ));
            };
            return match load(runtime) {
                Some(mut anchor) if anchor.nonce == nonce => {
                    anchor.state = FocusIntentState::Applied;
                    anchor.applied_at_ms = Some(applied_at_ms);
                    store(runtime, &anchor)?;
                    Ok(still_current())
                }
                Some(_) => Ok(false),
                // `focus()` already landed in the mux and no newer anchor replaced `nonce`.
                None => Ok(still_current()),
            };
        }
    }
    // `attempts >= 1` guarantees the final iteration returns above.
    unreachable!("focus retry loop ran at least once")
}

pub fn execute_action(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    pane_id: PaneId,
) -> Result<(), FocusActionError> {
    execute_action_with(
        backend,
        runtime,
        session_name,
        &pane_id,
        FocusDispatchRetries::default(),
        || {},
    )
}

pub(super) fn execute_action_with(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    pane_id: &PaneId,
    retries: FocusDispatchRetries,
    before_dispatch: impl FnOnce(),
) -> Result<(), FocusActionError> {
    let nonce = request_action(
        backend,
        runtime,
        session_name,
        FocusActionRequest {
            pane_id: pane_id.clone(),
            source_pane: None,
            origin: FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
    )?;
    before_dispatch();
    if dispatch_action(backend, runtime, session_name, pane_id, nonce, retries)? {
        Ok(())
    } else {
        Err(FocusActionError::Superseded)
    }
}

pub(crate) fn observation_outcome_from(
    anchor: &FocusAnchor,
    observation: &FocusObservation,
    in_frame: bool,
    now_ms: u64,
) -> FocusObservationOutcome {
    if observation.pane_session_name.is_none() {
        return if anchor.state == FocusIntentState::Requested
            && is_fresh(anchor.issued_at_ms, now_ms)
        {
            FocusObservationOutcome::Present
        } else {
            FocusObservationOutcome::Invalidated
        };
    }
    if observation.pane_session_name.as_deref() != Some(anchor.session_name.as_str())
        || (!observation.contains_pane(&anchor.pane_id) && !in_frame)
    {
        return FocusObservationOutcome::Invalidated;
    }
    if anchor.state == FocusIntentState::Requested {
        return if is_fresh(anchor.issued_at_ms, now_ms) {
            FocusObservationOutcome::Present
        } else {
            FocusObservationOutcome::Invalidated
        };
    }
    let Some(applied_at_ms) = anchor.applied_at_ms else {
        return FocusObservationOutcome::Invalidated;
    };
    let fresh = is_fresh(applied_at_ms, now_ms);
    let obs_at = observation.panes_observed_at_ms;
    let pre_request = obs_at.is_some_and(|at| at < anchor.issued_at_ms);
    let post_dispatch = obs_at.is_some_and(|at| at >= applied_at_ms);
    if let Some(source) = anchor.source_pane.as_ref() {
        if !observation.presence_known || !post_dispatch {
            return if fresh {
                FocusObservationOutcome::Present
            } else {
                FocusObservationOutcome::Failed(FocusFailureReason::NoObservation)
            };
        }
        let mut observed = observation.client_views.clone();
        normalize_views(&mut observed);
        if observed.is_empty() {
            return FocusObservationOutcome::Invalidated;
        }
        let observed_by_client: HashMap<_, _> = observed
            .iter()
            .map(|view| (&view.client_id, &view.pane_id))
            .collect();
        let pre_by_client: HashMap<_, _> = anchor
            .pre_action
            .iter()
            .map(|view| (&view.client_id, &view.pane_id))
            .collect();
        let any_on_source =
            *source != anchor.pane_id && observed.iter().any(|view| view.pane_id == *source);
        let arrived_on_target = observed.iter().any(|view| {
            view.pane_id == anchor.pane_id
                && pre_by_client.get(&view.client_id).copied() != Some(&anchor.pane_id)
        });
        let any_on_target = observed.iter().any(|view| view.pane_id == anchor.pane_id);
        let pre_source_all_left_targetless =
            anchor.pre_action.iter().any(|view| view.pane_id == *source)
                && anchor
                    .pre_action
                    .iter()
                    .filter(|view| view.pane_id == *source)
                    .all(|view| {
                        observed_by_client.get(&view.client_id).copied() != Some(&anchor.pane_id)
                    });
        if !any_on_source
            && (arrived_on_target || (any_on_target && !pre_source_all_left_targetless))
        {
            return FocusObservationOutcome::Confirmed;
        }
        if any_on_source {
            return if fresh {
                FocusObservationOutcome::Present
            } else {
                FocusObservationOutcome::Failed(FocusFailureReason::OffTarget)
            };
        }
        if anchor.pre_action.is_empty()
            || anchor.pre_action.iter().any(|pre| {
                observed_by_client
                    .get(&pre.client_id)
                    .is_some_and(|current| *current != &pre.pane_id)
            })
        {
            return FocusObservationOutcome::Superseded;
        }
        if anchor
            .pre_action
            .iter()
            .any(|pre| !observed_by_client.contains_key(&pre.client_id))
        {
            return FocusObservationOutcome::Invalidated;
        }
        return if fresh {
            FocusObservationOutcome::Present
        } else {
            FocusObservationOutcome::Failed(FocusFailureReason::OffTarget)
        };
    }
    if !observation.presence_known || pre_request {
        return if fresh {
            FocusObservationOutcome::Present
        } else {
            FocusObservationOutcome::Fence
        };
    }
    let mut observed = observation.client_views.clone();
    normalize_views(&mut observed);
    if observed.is_empty() {
        return FocusObservationOutcome::Invalidated;
    }
    let expected_ids = anchor
        .pre_action
        .iter()
        .map(|view| &view.client_id)
        .collect::<HashSet<_>>();
    let observed_ids = observed
        .iter()
        .map(|view| &view.client_id)
        .collect::<HashSet<_>>();
    if expected_ids != observed_ids {
        return FocusObservationOutcome::Invalidated;
    }
    if observed.iter().all(|view| view.pane_id == anchor.pane_id) {
        return FocusObservationOutcome::Confirmed;
    }
    let mut expected = anchor.pre_action.clone();
    normalize_views(&mut expected);
    if observed != expected {
        return FocusObservationOutcome::Superseded;
    }
    if fresh {
        FocusObservationOutcome::Present
    } else if post_dispatch {
        FocusObservationOutcome::Failed(FocusFailureReason::OffTarget)
    } else {
        FocusObservationOutcome::Fence
    }
}

#[cfg(test)]
fn observation_outcome(
    anchor: &FocusAnchor,
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    now_ms: u64,
) -> FocusObservationOutcome {
    observation_outcome_from(
        anchor,
        &FocusObservation::from_snapshot(snapshot, None),
        false,
        now_ms,
    )
}

pub(crate) fn clear_matching(runtime: &RuntimePaths, nonce: FocusNonce) -> bool {
    let Ok(_guard) = crate::disk::lock::WorkspaceLock::acquire(&runtime.focus_anchor_lock()) else {
        return false;
    };
    if load(runtime).is_none_or(|anchor| anchor.nonce != nonce) {
        return false;
    }
    match fs::remove_file(runtime.focus_anchor_path()) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            debug!(error = %err, "focus intent clear failed");
            false
        }
    }
}

fn normalize_views(views: &mut Vec<ClientPaneView>) {
    views.sort();
    views.dedup();
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct FocusAnchorFile {
    v: String,
    #[serde(flatten)]
    anchor: FocusAnchor,
}

#[cfg(test)]
mod tests;
