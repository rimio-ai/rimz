//! Background mux focus execution, persistent warm user-focus worker, and repair retry pacing.

use super::focus_push::FocusPeers;
use super::input::Wakeup;
use crate::ids::{AgentKind, AgentSessionId, FocusNonce, PaneId};
use crate::mux::focus_anchor::{FocusActionError, FocusOrigin};
use crate::sidebar::consumer::RollupCursor;
use crate::sidebar::timing::FOCUS_REPAIR_RETRY_STEP;
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tracing::debug;

pub(super) struct FocusRepairDispatch {
    pub(super) generation: u64,
    pub(super) deadline_ms: Option<u64>,
}

/// Diagnostic sink and card/pane label carried for a user-initiated focus so a
/// failure appends `sidebar_key_failed` even if the wakeup channel drops.
pub(super) struct FocusKeyDiag {
    pub(super) diag: crate::diag::DiagSink,
    pub(super) target: Option<String>,
}

pub(super) struct FocusRequestOutcome {
    pub(super) requested: Option<std::result::Result<FocusNonce, FocusActionError>>,
    pub(super) observed: Vec<crate::pane::ClientPaneView>,
    pub(super) attempts: u32,
}

/// The agent a card focus is aimed at, as the reducing snapshot showed it in the pane:
/// the card's `(kind, session id)`, or a child entry's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardAgent {
    pub(super) kind: AgentKind,
    pub(super) session: AgentSessionId,
}

impl CardAgent {
    /// The agent `row` shows in `pane`: the card's own agent when `pane` is the card's, else
    /// the child entry's; none for a process card.
    pub(super) fn in_row(row: &crate::store::snapshot::SidebarRow, pane: &PaneId) -> Option<Self> {
        if row.pane.as_ref().is_some_and(|own| own.pane_id == *pane) {
            return row.is_agent().then(|| Self {
                kind: AgentKind::new_unchecked(row.name.clone()),
                session: AgentSessionId::from(row.id.clone()),
            });
        }
        row.sub_agents()
            .iter()
            .find(|child| child.pane.as_ref() == Some(pane))
            .map(|child| Self {
                kind: child.kind.clone(),
                session: AgentSessionId::from(child.id.clone()),
            })
    }
}

/// Why a focus ended without the mux focusing its pane.
#[derive(Debug, thiserror::Error)]
pub(super) enum FocusFailure {
    #[error(transparent)]
    Action(#[from] FocusActionError),
    /// The hosting lookup says the card's agent is not in the focus's pane.
    #[error("{0}")]
    Refused(String),
}

/// Where the hosting lookup puts a card's agent now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CardHosting {
    /// No stored agent answers to the card's key: the card stands for its pane.
    Unheld,
    Pane(PaneId),
    Nowhere,
}

/// Judge a focus of `pane` aimed at `agent` by `ask`, one hosting read, before its dispatch.
/// `None` lets the dispatch go on, and an unkeyed focus (`q`, a process card, a repair)
/// takes no read. `Some(Ok(false))` ends it superseded, when the click stopped being current
/// during the read or its intent (nonce `nonce`) is no longer its own. `Some(Err(_))`
/// refuses it, once that intent is cleared.
pub(super) fn vet_card_focus(
    agent: Option<&CardAgent>,
    pane: &PaneId,
    nonce: FocusNonce,
    runtime: &crate::RuntimePaths,
    peers: Option<&FocusPeers>,
    ask: impl FnOnce(&CardAgent) -> Result<CardHosting, String>,
) -> Option<Result<bool, FocusFailure>> {
    let agent = agent?;
    if let Some(peers) = peers {
        peers.trace_stage("hosting_read");
    }
    let answer = ask(agent);
    if peers.is_some_and(|peers| !peers.is_current()) {
        if let Some(peers) = peers {
            peers.trace_stage("read_superseded");
        }
        return Some(Ok(false));
    }
    let reason = match answer {
        Ok(CardHosting::Unheld) => return None,
        Ok(CardHosting::Pane(hosted)) if hosted == *pane => return None,
        Ok(CardHosting::Pane(hosted)) => format!("the agent is in pane {hosted} now"),
        Ok(CardHosting::Nowhere) => "no pane hosts the agent now".to_owned(),
        Err(error) => error,
    };
    // A clear also fails on a lock or remove error, which leaves this click's own intent standing:
    // only an intent that is gone or names another click supersedes the refusal.
    let superseded = !crate::mux::focus_anchor::clear_matching(runtime, nonce)
        && crate::mux::focus_anchor::load(runtime).is_none_or(|anchor| anchor.nonce != nonce);
    if superseded {
        return Some(Ok(false));
    }
    Some(Err(FocusFailure::Refused(reason)))
}

pub(super) fn request_focus_until(
    deadline_ms: Option<u64>,
    expected: &[crate::pane::ClientPaneView],
    mut request: impl FnMut() -> std::result::Result<FocusNonce, FocusActionError>,
    mut now_ms: impl FnMut() -> u64,
    mut sleep: impl FnMut(Duration),
) -> FocusRequestOutcome {
    let mut outcome = FocusRequestOutcome {
        requested: None,
        observed: Vec::new(),
        attempts: 0,
    };
    while deadline_ms.is_none_or(|deadline| now_ms() < deadline) {
        outcome.attempts += 1;
        let requested = request();
        match &requested {
            Err(FocusActionError::PreObservationChanged { observed }) => {
                outcome.observed = observed.clone();
            }
            Ok(_) | Err(FocusActionError::Store(_)) => {
                outcome.observed = expected.to_vec();
                outcome.observed.sort();
                outcome.observed.dedup();
            }
            _ => {}
        }
        let retry = matches!(
            &requested,
            Err(FocusActionError::PreObservationChanged { .. })
        );
        outcome.requested = Some(requested);
        if !retry {
            return outcome;
        }
        let Some(deadline) = deadline_ms else {
            return outcome;
        };
        let remaining_ms = deadline.saturating_sub(now_ms());
        if remaining_ms == 0 {
            return outcome;
        }
        sleep(FOCUS_REPAIR_RETRY_STEP.min(Duration::from_millis(remaining_ms)));
    }
    outcome
}

struct FocusJob {
    clicked: Instant,
    requested_at_ms: u64,
    input_at_ms: Option<u64>,
    pane_id: PaneId,
    source_pane: Option<PaneId>,
    session_name: String,
    runtime: crate::disk::paths::RuntimePaths,
    origin: FocusOrigin,
    expected_pre_action: Option<Vec<crate::pane::ClientPaneView>>,
    presentation: (
        Option<crate::mux::focus_anchor::FocusPlacement>,
        Option<crate::mux::focus_anchor::FrozenOrder>,
    ),
    repair: Option<FocusRepairDispatch>,
    peers: Option<FocusPeers>,
    wake: Option<SyncSender<Wakeup>>,
    input: Option<FocusNonce>,
    agent: Option<CardAgent>,
    key_diag: Option<FocusKeyDiag>,
}

enum FocusWorkerMsg {
    Run(Box<FocusJob>),
}

struct FocusWorker {
    tx: Option<Sender<FocusWorkerMsg>>,
    handle: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct FocusWorkerInner {
    worker: Mutex<Option<FocusWorker>>,
}

impl Drop for FocusWorkerInner {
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

/// Persistent warm focus worker for user-initiated sidebar clicks.
///
/// Holds a warm [`RollupCursor`] across clicks on a dedicated `"rimz-focus"`
/// thread so card-focus vetting avoids cold `rollup.json` parses and double
/// event-log folds. Superseded clicks queued behind an in-flight dispatch are
/// dropped before touching the store or spawning mux commands. Automatic focus
/// repairs stay off this queue so repair backoff sleeps never delay user input.
#[derive(Clone, Default)]
pub(super) struct FocusWorkerHandle {
    inner: Arc<FocusWorkerInner>,
}

impl FocusWorkerHandle {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn enqueue(&self, job: FocusJob) {
        let mut job = Box::new(job);
        let mut dead = None;
        {
            let mut guard = self
                .inner
                .worker
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(tx) = guard.as_ref().and_then(|worker| worker.tx.as_ref()) {
                match tx.send(FocusWorkerMsg::Run(job)) {
                    Ok(()) => return,
                    Err(mpsc::SendError(FocusWorkerMsg::Run(returned))) => {
                        job = returned;
                        dead = guard.take();
                    }
                }
            }
            if guard.is_none() {
                match spawn_focus_worker() {
                    Ok((tx, handle)) => match tx.send(FocusWorkerMsg::Run(job)) {
                        Ok(()) => {
                            *guard = Some(FocusWorker {
                                tx: Some(tx),
                                handle: Some(handle),
                            });
                            drop(guard);
                            join_dead_worker(dead);
                            return;
                        }
                        Err(mpsc::SendError(FocusWorkerMsg::Run(returned))) => {
                            job = returned;
                            drop(tx);
                            let _ = handle.join();
                        }
                    },
                    Err(err) => {
                        debug!(error = %err, "focus worker spawn failed; running focus job inline");
                    }
                }
            }
        }
        join_dead_worker(dead);
        run_queued_focus_job(*job, &mut RollupCursor::new());
    }
}

fn join_dead_worker(worker: Option<FocusWorker>) {
    if let Some(mut worker) = worker {
        drop(worker.tx.take());
        if let Some(handle) = worker.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_queued_focus_job(job: FocusJob, cursor: &mut RollupCursor) {
    if job.peers.as_ref().is_some_and(|peers| !peers.is_current()) {
        if let Some(peers) = &job.peers {
            peers.release();
        }
        wake_superseded_input(job.wake.as_ref(), job.input);
        return;
    }
    run_focus_job(job, cursor);
}

fn spawn_focus_worker() -> std::io::Result<(Sender<FocusWorkerMsg>, JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel::<FocusWorkerMsg>();
    let handle = std::thread::Builder::new()
        .name("rimz-focus".into())
        .spawn(move || {
            let mut cursor = RollupCursor::new();
            while let Ok(msg) = rx.recv() {
                match msg {
                    FocusWorkerMsg::Run(job) => run_queued_focus_job(*job, &mut cursor),
                }
            }
        })?;
    Ok((tx, handle))
}

/// Focus the pane off the render loop so the keypress/click returns instantly:
/// `focus_pane_from` / `focus_pane` forks the mux client (`zellij pipe --name
/// rimz:focus_pane` for sidebar-pane input and automatic repairs, `zellij
/// action focus-pane-id` for host card RPC, or the tmux equivalent), which
/// must never block the loop. User-initiated clicks run on
/// the host's persistent `"rimz-focus"` worker with a warm [`RollupCursor`];
/// automatic repairs run on a separate detached thread so retry backoff sleeps
/// never delay user clicks. The pane is focused directly, with no
/// `rimz pane focus` child; a card focus (`agent` set) first takes one hosting
/// read after its last wait, outside the click-ordered gate and the
/// focus-anchor lock, and is refused unless the read puts the agent in the pane
/// or answers no stored agent. On Zellij user clicks without an
/// `expected_pre_action` fence, `pre_action` reads fresh non-withheld pushed
/// topology and card-focus vetting reads fresh pushed topology plus live
/// `/proc` repair (confirming once authoritatively when absent/stale or before
/// refusing a runtime-visible agent). An automatic Zellij repair keeps live
/// `list-clients` sampling and re-samples a mismatching fence until its strand
/// deadline. Errors emit `DiagEvent::SidebarKeyFailed` on the worker and return
/// to the attachment via non-blocking `try_send` for selection rollback and a
/// `focus failed` pane notice. A superseded request or
/// dispatch releases its input without a failure alert. A cross-tab user
/// request pushes the stored anchor to the host attachments that own its target
/// in the host's fold and waits for the destination's frame until click + 500 ms
/// before mux dispatch; request work and any stale tmux fit spend that same
/// budget, without resetting it. Late `PushHandshake` diagnostic reports detach
/// off `"rimz-focus"` once the lease releases so a held peer never stalls the
/// next click. The source arms its click-ordered lease before the input paint.
/// Attachments offered no push keep painting and handling room work and user
/// input without waiting on the jump lease; only offered destination owners
/// hold ordinary paints until the pushed nonce folds or the lease expires, and
/// the destination consumes the priority push first. `focus-dispatch.lock`
/// serializes client sampling, anchor storage, and mux dispatches around the
/// brief `focus-anchor.lock`, with lease checkpoints before store, after
/// fitting, and before each mux dispatch attempt. The lease is released before
/// error rollback, on return, and on unwinding. Same-tab requests keep a lease
/// without pushing or waiting; automatic repairs have none. The durable request
/// also wakes renderers outside the push path; command acceptance applies it,
/// and later native observations confirm, supersede, invalidate, fence, or fail it.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_pane_focus(
    clock: &super::clock::LoopClock,
    clicked: Instant,
    pane_id: PaneId,
    source_pane: Option<PaneId>,
    session_name: &str,
    runtime: crate::disk::paths::RuntimePaths,
    origin: FocusOrigin,
    expected_pre_action: Option<Vec<crate::pane::ClientPaneView>>,
    presentation: (
        Option<crate::mux::focus_anchor::FocusPlacement>,
        Option<crate::mux::focus_anchor::FrozenOrder>,
    ),
    repair: Option<FocusRepairDispatch>,
    peers: Option<FocusPeers>,
    wake: Option<SyncSender<Wakeup>>,
    input: Option<FocusNonce>,
    agent: Option<CardAgent>,
    key_diag: Option<FocusKeyDiag>,
    worker: Option<&FocusWorkerHandle>,
) {
    let session_name = session_name.to_owned();
    let input_at_ms = input_at_ms(clock, clicked, input);
    let requested_at_ms = crate::utils::time::unix_now_ms();
    let use_warm_worker = origin == FocusOrigin::User && repair.is_none();
    let worker = use_warm_worker.then_some(worker).flatten().cloned();
    clock.focus(|| {
        let job = FocusJob {
            clicked,
            requested_at_ms,
            input_at_ms,
            pane_id,
            source_pane,
            session_name,
            runtime,
            origin,
            expected_pre_action,
            presentation,
            repair,
            peers,
            wake,
            input,
            agent,
            key_diag,
        };
        if let Some(worker) = worker {
            worker.enqueue(job);
        } else {
            let _ = std::thread::Builder::new()
                .name("rimz-focus-repair".into())
                .spawn(move || {
                    let mut cursor = RollupCursor::new();
                    run_focus_job(job, &mut cursor);
                });
        }
    });
}

fn run_focus_job(job: FocusJob, cursor: &mut RollupCursor) {
    let FocusJob {
        clicked,
        requested_at_ms,
        input_at_ms,
        pane_id,
        source_pane,
        session_name,
        runtime,
        origin,
        expected_pre_action,
        presentation,
        repair,
        peers,
        wake,
        input,
        agent,
        key_diag,
    } = job;
    crate::harness::hibernate::spawn_wake(&runtime, &pane_id, requested_at_ms);
    let backend = crate::mux::backend_for(pane_id.mux());
    let repair_generation = repair.as_ref().map(|repair| repair.generation);
    let use_user_request = origin == FocusOrigin::User && expected_pre_action.is_none();
    let request = || {
        request_focus_until(
            repair.as_ref().and_then(|repair| repair.deadline_ms),
            expected_pre_action.as_deref().unwrap_or_default(),
            || {
                let req = crate::mux::focus_anchor::FocusActionRequest {
                    pane_id: pane_id.clone(),
                    source_pane: source_pane.as_ref(),
                    origin,
                    input_at_ms,
                    repair_generation,
                    expected_pre_action: expected_pre_action.as_deref(),
                    placement: presentation.0.clone(),
                    order: presentation.1.clone(),
                };
                if use_user_request {
                    crate::mux::focus_anchor::request_user_action(
                        backend.as_ref(),
                        &runtime,
                        &session_name,
                        req,
                        || peers.as_ref().is_none_or(FocusPeers::is_current),
                    )
                } else {
                    crate::mux::focus_anchor::request_action(
                        backend.as_ref(),
                        &runtime,
                        &session_name,
                        req,
                    )
                }
            },
            crate::utils::time::unix_now_ms,
            std::thread::sleep,
        )
    };
    let requested = match &peers {
        Some(peers) => peers.request(|| {
            let outcome = request();
            if let Some(Ok(nonce)) = &outcome.requested {
                peers.record_nonce(*nonce);
            }
            outcome
        }),
        None => Some(request()),
    };
    let Some(FocusRequestOutcome {
        requested,
        observed,
        attempts,
    }) = requested
    else {
        wake_superseded_input(wake.as_ref(), input);
        return;
    };
    let dispatch = |nonce| {
        let dispatch = || {
            crate::mux::focus_anchor::dispatch_action_if_current(
                backend.as_ref(),
                &runtime,
                &session_name,
                &pane_id,
                source_pane.as_ref(),
                nonce,
                Default::default(),
                || peers.as_ref().is_none_or(FocusPeers::is_current),
            )
            .map_err(FocusFailure::from)
        };
        let mut vet = || {
            vet_card_focus(
                agent.as_ref(),
                &pane_id,
                nonce,
                &runtime,
                peers.as_ref(),
                |agent| ask_hosting(&runtime, &session_name, &pane_id, agent, cursor),
            )
        };
        if let Some(peers) = &peers
            && let Some(anchor) =
                crate::mux::focus_anchor::load(&runtime).filter(|anchor| anchor.nonce == nonce)
        {
            peers
                .dispatch(anchor, clicked, vet, dispatch)
                .unwrap_or(Ok(false))
        } else if let Some(peers) = &peers {
            // Another intent replaced this one: the brief anchor-lock check in
            // dispatch finds it gone and ends superseded, so no read is due.
            peers.trace_stage("anchor_changed");
            let result = peers.request(dispatch).unwrap_or(Ok(false));
            peers.release();
            result
        } else {
            vet().unwrap_or_else(dispatch)
        }
    };
    let outcome = finish_focus_request(
        &pane_id,
        wake.as_ref(),
        requested,
        peers.as_ref(),
        input,
        key_diag.as_ref(),
        dispatch,
    );
    if let Some(generation) = repair_generation {
        use crate::diag::focus_repair::{FocusRepairOutcome, FocusRepairRecord};
        crate::diag::focus_repair::spawn_append(
            &runtime,
            &FocusRepairRecord {
                at: jiff::Timestamp::now(),
                nonce: outcome.0.map(|nonce| nonce.to_string()),
                workspace_id: runtime.workspace_id.clone(),
                session_name: session_name.clone(),
                generation,
                evidence: expected_pre_action.clone().unwrap_or_default(),
                observed: observed.clone(),
                attempts,
                target: pane_id.clone(),
                outcome: if outcome.1 == "accepted_unconfirmed" {
                    FocusRepairOutcome::AcceptedUnconfirmed
                } else {
                    FocusRepairOutcome::Failed
                },
                error: outcome.2.clone(),
            },
        );
    }
    if let Some(error) = outcome.2 {
        debug!(pane = %pane_id, error, expected = ?expected_pre_action, observed = ?observed, attempts, "sidebar pane focus failed");
    }
}

/// One non-destructive hosting read of the room for `agent`, reusing the
/// focus worker's warm [`RollupCursor`]: the room's existing store handle is
/// opened for this read alone and dropped with it.
fn ask_hosting(
    runtime: &crate::RuntimePaths,
    session_name: &str,
    pane: &PaneId,
    agent: &CardAgent,
    cursor: &mut RollupCursor,
) -> Result<CardHosting, String> {
    let store = crate::StatePaths::for_workspace(runtime.workspace_id.clone())
        .ok()
        .and_then(|state| crate::Store::open_existing(state, runtime.clone()))
        .ok_or_else(|| "the room's store could not be opened".to_owned())?;
    let answer = crate::sidebar::produce::hosting::read_card_focus_hosting_with_cursor(
        &runtime.workspace_id,
        session_name,
        &store,
        pane,
        &agent.kind,
        &agent.session,
        cursor,
    )
    .map_err(|error| error.to_string())?;
    Ok(match answer {
        None => CardHosting::Unheld,
        Some(crate::sidebar::produce::hosting::Hosting::Pane { pane_id, .. }) => {
            CardHosting::Pane(pane_id)
        }
        Some(crate::sidebar::produce::hosting::Hosting::Nowhere) => CardHosting::Nowhere,
    })
}

/// The wall-clock instant of the keypress or click behind a user-input focus
/// request, which pending-pick release compares with; repairs carry none.
pub(super) fn input_at_ms(
    clock: &super::clock::LoopClock,
    clicked: Instant,
    input: Option<FocusNonce>,
) -> Option<u64> {
    input.map(|_| clock.timestamp_at(clicked).as_millisecond().max(0) as u64)
}

pub(super) fn finish_focus_request(
    pane: &PaneId,
    wake: Option<&SyncSender<Wakeup>>,
    requested: Option<std::result::Result<FocusNonce, FocusActionError>>,
    peers: Option<&FocusPeers>,
    input: Option<FocusNonce>,
    key_diag: Option<&FocusKeyDiag>,
    dispatch: impl FnOnce(FocusNonce) -> std::result::Result<bool, FocusFailure>,
) -> (Option<FocusNonce>, &'static str, Option<String>) {
    let (nonce, dispatched) = match requested {
        Some(Ok(nonce)) => (Some(nonce), dispatch(nonce)),
        Some(Err(FocusActionError::Superseded)) => (None, Ok(false)),
        Some(Err(error)) => (None, Err(error.into())),
        None => {
            if let Some(peers) = peers {
                peers.release();
            }
            return (
                None,
                "failed",
                Some("strand TTL expired before focus request".into()),
            );
        }
    };
    if let Some(peers) = peers {
        peers.release();
        if nonce.is_none() {
            peers.trace_stage(if matches!(dispatched, Ok(false)) {
                "request_superseded"
            } else {
                "request_failed"
            });
        }
    }
    match dispatched {
        Ok(true) => {
            if let (Some(wake), Some(input), Some(nonce)) = (wake, input, nonce) {
                let _ = wake.try_send(Wakeup::FocusDispatched { input, nonce });
            }
            (nonce, "accepted_unconfirmed", None)
        }
        Ok(false) => {
            wake_superseded_input(wake, input);
            (
                nonce,
                "failed",
                Some("superseded before focus dispatch".into()),
            )
        }
        Err(error) => {
            let error = error.to_string();
            if let Some(key_diag) = key_diag {
                key_diag
                    .diag
                    .emit(crate::diag::record::DiagEvent::SidebarKeyFailed {
                        action: crate::diag::record::SidebarKeyAction::Focus,
                        target: key_diag.target.clone(),
                        error: error.clone(),
                    });
            }
            if let Some(wake) = wake {
                let _ = wake.try_send(Wakeup::FocusFailed { pane: pane.clone() });
            }
            (nonce, "failed", Some(error))
        }
    }
}

fn wake_superseded_input(wake: Option<&SyncSender<Wakeup>>, input: Option<FocusNonce>) {
    if let (Some(wake), Some(input)) = (wake, input) {
        let _ = wake.try_send(Wakeup::FocusSuperseded { input });
    }
}
