use std::collections::BTreeSet;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use jiff::Timestamp;

use crate::agents::{AgentState, AnswerStep};
use crate::ids::{AgentKind, AgentSessionId, AskId, MuxClientId, MuxName, PaneId};
use crate::launcher::agent_pane::{AgentPane, FindErr};
use crate::mux::{ClientFocusOptions, ClientView, MuxBackend, MuxErr};
use crate::transcript::{AskAnswer, TranscriptEntry, TranscriptKind};
use crate::{ResolvedWorkspace, RuntimePaths, Store};

pub const DEFAULT_ANSWER_WAIT: Duration = Duration::from_secs(30);
const CONFIRM_POLL: Duration = Duration::from_millis(100);

/// Inputs for driving one native prompt through the pane-locked answer path.
pub struct NativeAnswerDelivery<'a> {
    pub workspace: &'a ResolvedWorkspace,
    pub store: &'a Store,
    pub mux: Option<MuxName>,
    /// The agent whose ask is being answered (may be a native subagent whose
    /// pane belongs to `owner`).
    pub agent: &'a AgentState,
    /// The pane-owning agent (`agent` itself for top-level agents, or its host
    /// for a native subagent).
    pub owner: &'a AgentState,
    pub ask_id: &'a AskId,
    pub steps: Vec<AnswerStep>,
    /// Structured answers written to the transcript once lifecycle confirmation
    /// lands.
    pub answers: Vec<AskAnswer>,
    /// `from` stamp on the transcript `Answer` entry (`HUMAN_FROM` for
    /// `rimz answer`, `HARNESS_FROM` for `auto-approve`).
    pub from: &'static str,
    /// `Some(timeout)` waits for lifecycle confirmation and records the
    /// transcript entry; `None` returns immediately after sending.
    pub confirm_wait: Option<Duration>,
    /// When true (the automated `auto-approve` path), require hook ingress to
    /// have no unapplied bytes before the snapshot ask recheck and again right
    /// before the first keystroke, declining with [`NativeAnswerErr::PendingIngress`]
    /// so the caller can drain outside the pane write lock and retry.
    pub check_pending_ingress: bool,
}

/// Outcome after keys were delivered into the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeAnswerOutcome {
    /// Keys were sent and confirmation arrived (and the transcript entry was
    /// appended if missing).
    Confirmed,
    /// Keys were sent without waiting for confirmation.
    SentWithoutWait,
    /// Keys were sent, but the ask did not clear within the confirmation wait.
    Unconfirmed,
}

/// Why [`deliver_native_answer`] did not complete cleanly.
#[derive(Debug)]
pub enum NativeAnswerErr<H> {
    /// Waking a hibernated pane failed (`rimz answer` surfaces exit 1).
    Wake(Box<FindErr>),
    /// The owner has no live bound pane.
    NoPane,
    /// Another session of the same launch holds the pane.
    HolderChanged {
        pane_id: PaneId,
        holder: AgentSessionId,
    },
    /// Opening or locking the pane failed.
    PaneOpen(Box<FindErr>),
    /// Reading the snapshot or writing the transcript failed.
    Store(anyhow::Error),
    /// The ask was already answered or replaced before the first keystroke.
    AskGone,
    /// Caller's pre-send gate declined under the pane lock before any keystroke.
    BeforeSend(H),
    /// Unapplied or unreadable hook ingress was observed under the pane lock
    /// before sending, so the caller must drain outside the pane lock first.
    PendingIngress,
    /// Sending a keystroke step into the pane failed. `sent_any` is true when
    /// at least one earlier step already reached the pane.
    Send { err: MuxErr, sent_any: bool },
}

pub fn deliver_native_answer<H>(
    delivery: NativeAnswerDelivery<'_>,
    notices: &mut Vec<String>,
    before_send: impl FnOnce(&AgentPane, &AgentState) -> std::result::Result<(), H>,
    commit_send: impl FnOnce(&AgentPane) -> std::result::Result<(), H>,
) -> std::result::Result<NativeAnswerOutcome, NativeAnswerErr<H>> {
    let found = crate::launcher::agent_pane::open_writer(
        delivery.workspace,
        delivery.store,
        delivery.mux,
        &delivery.owner.kind,
        delivery.owner.launch_key(),
        notices,
    );
    let (pane, writer) = match found {
        Ok((pane, writer))
            if pane.holder.0 == delivery.owner.kind && pane.holder.1 == delivery.owner.agent_id =>
        {
            (pane, writer)
        }
        Ok((pane, _)) => {
            return Err(NativeAnswerErr::HolderChanged {
                pane_id: pane.pane_id,
                holder: pane.holder.1,
            });
        }
        Err(err @ FindErr::Wake { .. }) => return Err(NativeAnswerErr::Wake(Box::new(err))),
        Err(FindErr::Nowhere) => return Err(NativeAnswerErr::NoPane),
        Err(err) => return Err(NativeAnswerErr::PaneOpen(Box::new(err))),
    };

    if delivery.check_pending_ingress
        && crate::store::ingress::has_pending_ingress(delivery.store.paths()).unwrap_or(true)
    {
        return Err(NativeAnswerErr::PendingIngress);
    }

    // Re-read immediately before the first keystroke. This is the compare half
    // of the ask-id CAS; a prompt answered or superseded during validation gets
    // no input.
    let current = delivery
        .store
        .snapshot_cached()
        .context("rechecking current ask")
        .map_err(NativeAnswerErr::Store)?;
    let Some(fresh_agent) = current.agents.iter().find(|agent| {
        agent.kind == delivery.agent.kind
            && agent.agent_id == delivery.agent.agent_id
            && agent
                .actionable_asks()
                .any(|(ask, _)| &ask.id == delivery.ask_id)
    }) else {
        return Err(NativeAnswerErr::AskGone);
    };

    before_send(&pane, fresh_agent).map_err(NativeAnswerErr::BeforeSend)?;

    if delivery.check_pending_ingress
        && crate::store::ingress::has_pending_ingress(delivery.store.paths()).unwrap_or(true)
    {
        return Err(NativeAnswerErr::PendingIngress);
    }

    commit_send(&pane).map_err(NativeAnswerErr::BeforeSend)?;

    let mut pacer = crate::message::send::Pacer::from_env();
    let mut sent_any = false;
    let mut send_err = None;
    for step in delivery.steps {
        pacer.tick();
        let result = match step {
            AnswerStep::Text(text) => writer.type_text(&text),
            AnswerStep::Key(key) => writer.press(key),
            AnswerStep::Paste(text) => writer.paste(&text),
        };
        match result {
            Ok(()) => sent_any = true,
            Err(err) => {
                send_err = Some(err);
                break;
            }
        }
    }
    drop(writer);
    if let Some(err) = send_err {
        return Err(NativeAnswerErr::Send { err, sent_any });
    }

    let Some(wait) = delivery.confirm_wait else {
        return Ok(NativeAnswerOutcome::SentWithoutWait);
    };

    if !wait_for_confirmation(
        delivery.store,
        &delivery.agent.kind,
        &delivery.agent.agent_id,
        delivery.ask_id,
        wait,
    )
    .map_err(NativeAnswerErr::Store)?
    {
        return Ok(NativeAnswerOutcome::Unconfirmed);
    }
    record_answer_if_missing(
        delivery.store,
        delivery.agent,
        delivery.ask_id,
        delivery.answers,
        delivery.from,
    )
    .map_err(NativeAnswerErr::Store)?;
    Ok(NativeAnswerOutcome::Confirmed)
}

fn wait_for_confirmation(
    store: &Store,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    ask_id: &AskId,
    timeout: Duration,
) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let snapshot = store
            .snapshot_cached()
            .context("checking answer confirmation")?;
        let still_open = snapshot.agents.iter().any(|agent| {
            &agent.kind == kind
                && &agent.agent_id == agent_id
                && agent.actionable_asks().any(|(ask, _)| &ask.id == ask_id)
        });
        if !still_open || crate::transcript::has_recent_answer(store.paths(), ask_id)? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        sleep(CONFIRM_POLL);
    }
}

fn record_answer_if_missing(
    store: &Store,
    agent: &AgentState,
    ask_id: &AskId,
    answers: Vec<AskAnswer>,
    from: &'static str,
) -> Result<()> {
    if crate::transcript::has_recent_answer(store.paths(), ask_id)? {
        return Ok(());
    }
    let mut entry = TranscriptEntry::new(
        jiff::Timestamp::now(),
        agent.kind.clone(),
        agent.agent_id.clone(),
        TranscriptKind::Answer,
        crate::transcript::answers_text(&answers),
    );
    entry.id = Some(ask_id.clone());
    entry.channel = agent.lane_name();
    entry.name = agent.name.clone();
    entry.profile = agent.profile.clone();
    entry.role = agent.role.clone();
    if agent.is_launched_child() {
        entry.parent_agent_id = agent.parent_agent_id.clone();
        entry.parent_agent_kind = agent.parent_agent_kind.clone();
    }
    entry.from = Some(from.to_owned());
    entry.answers = answers;
    crate::transcript::append_answer_if_missing(store.paths(), &entry)?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneHoldReason {
    Restart {
        at: Timestamp,
        viewers: Option<BTreeSet<MuxClientId>>,
    },
    FocusUnreadable,
}

fn input_within_delay(input_ms: u64, now_ms: u64, delay: Duration) -> bool {
    now_ms
        .checked_sub(input_ms)
        .is_none_or(|elapsed_ms| Duration::from_millis(elapsed_ms) < delay)
}

fn latest_pane_input_ms(view: &ClientView, pane_id: &PaneId) -> Option<u64> {
    view.clients
        .iter()
        .filter(|client| &client.pane_id == pane_id)
        .filter_map(|client| {
            view.presence
                .client_input_ms
                .get(&client.client_id)
                .copied()
        })
        .max()
}

fn latest_unplaced_input_ms(view: &ClientView) -> Option<u64> {
    let unrouted = view.presence.unrouted_client_input_ms.values().copied();
    let unlisted = view
        .presence
        .client_input_ms
        .iter()
        .filter(|(client_id, _)| {
            !view
                .clients
                .iter()
                .any(|client| &client.client_id == *client_id)
        })
        .map(|(_, &at_ms)| at_ms);
    unrouted.chain(unlisted).max()
}

pub fn check_pane_hold(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    pane_id: &PaneId,
    delay: Duration,
    accounted_viewers: &[&BTreeSet<MuxClientId>],
) -> std::result::Result<BTreeSet<MuxClientId>, PaneHoldReason> {
    check_pane_hold_with(
        runtime,
        session_name,
        pane_id,
        crate::utils::time::unix_now_ms(),
        delay,
        accounted_viewers,
        || {
            backend.client_view(ClientFocusOptions {
                session_name: Some(session_name.to_owned()),
                command_timeout: Some(Duration::from_millis(500)),
            })
        },
    )
}

fn check_pane_hold_with(
    runtime: &RuntimePaths,
    session_name: &str,
    pane_id: &PaneId,
    now_ms: u64,
    delay: Duration,
    accounted_viewers: &[&BTreeSet<MuxClientId>],
    read_view: impl FnOnce() -> Result<ClientView, MuxErr>,
) -> std::result::Result<BTreeSet<MuxClientId>, PaneHoldReason> {
    let Ok(view) = read_view() else {
        return Err(PaneHoldReason::FocusUnreadable);
    };
    let live_viewers: BTreeSet<MuxClientId> = view
        .clients
        .iter()
        .filter(|client| &client.pane_id == pane_id)
        .map(|client| client.client_id.clone())
        .collect();

    let recent_input = |input_ms: Option<u64>| {
        input_ms
            .filter(|&input_ms| input_within_delay(input_ms, now_ms, delay))
            .map(|input_ms| input_ms.min(now_ms))
    };
    let anchored = crate::mux::focus_anchor::load(runtime).is_some_and(|anchor| {
        anchor.session_name == session_name
            && &anchor.pane_id == pane_id
            && anchor.is_fresh_at(now_ms)
    });
    let viewers_changed =
        !accounted_viewers.is_empty() && !accounted_viewers.iter().any(|set| **set == live_viewers);
    let restart_ms = [
        recent_input(latest_pane_input_ms(&view, pane_id)),
        recent_input(latest_unplaced_input_ms(&view)),
        (anchored || viewers_changed).then_some(now_ms),
    ]
    .into_iter()
    .flatten()
    .max();

    match restart_ms {
        Some(at_ms) => Err(PaneHoldReason::Restart {
            at: crate::utils::time::timestamp_from_unix_ms(at_ms),
            viewers: viewers_changed.then_some(live_viewers),
        }),
        None => Ok(live_viewers),
    }
}

#[cfg(test)]
mod tests;
