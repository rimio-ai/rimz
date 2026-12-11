use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::agents::{AgentState, AnswerStep};
use crate::ids::{AgentKind, AgentSessionId, AskId, MuxName, PaneId};
use crate::launcher::agent_pane::{AgentPane, FindErr};
use crate::mux::{ClientFocusOptions, ClientView, MuxBackend, MuxErr};
use crate::transcript::{AskAnswer, TranscriptEntry, TranscriptKind};
use crate::{ResolvedWorkspace, RuntimePaths, StatePaths, Store};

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
        if !still_open || transcript_has_answer(store.paths(), ask_id)? {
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
    if transcript_has_answer(store.paths(), ask_id)? {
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

/// Whether recent transcript buckets already hold a `TranscriptKind::Answer`
/// stamped with `ask_id`.
pub fn transcript_has_answer(paths: &StatePaths, ask_id: &AskId) -> Result<bool> {
    Ok(
        crate::transcript::read_since(paths, crate::transcript::recent_floor())?
            .entries
            .into_iter()
            .any(|entry| {
                entry.entry == TranscriptKind::Answer && entry.id.as_ref() == Some(ask_id)
            }),
    )
}

/// Why automated pane input must hold off rather than press keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneHoldReason {
    /// A client is currently viewing or focused on the pane.
    Focused,
    /// At least one attached human viewer cannot be placed on a specific pane
    /// (for example a tmux `ignore-size` read-only share or a Zellij `-` pane
    /// row), so focus holds fail closed.
    UnplacedViewer,
    /// A fresh RimZ focus jump is in flight to this pane.
    FocusAnchor,
    /// Live focus could not be read from the multiplexer (fail-closed).
    FocusUnreadable,
}

fn has_unplaced_viewer(view: &ClientView) -> bool {
    if !view.presence.unrouted_clients.is_empty() {
        return true;
    }
    if view.presence.human_clients == 0 {
        return false;
    }
    let routed_clients: std::collections::BTreeSet<&crate::ids::MuxClientId> = view
        .clients
        .iter()
        .map(|client| &client.client_id)
        .collect();
    view.presence.human_clients > routed_clients.len()
}

pub fn check_pane_hold(
    backend: &dyn MuxBackend,
    runtime: &RuntimePaths,
    session_name: &str,
    pane_id: &PaneId,
) -> Option<PaneHoldReason> {
    check_pane_hold_with(
        runtime,
        session_name,
        pane_id,
        crate::utils::time::unix_now_ms(),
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
    read_view: impl FnOnce() -> Result<ClientView, MuxErr>,
) -> Option<PaneHoldReason> {
    let Ok(view) = read_view() else {
        return Some(PaneHoldReason::FocusUnreadable);
    };
    if view.viewed_panes.contains(pane_id)
        || view.clients.iter().any(|client| &client.pane_id == pane_id)
    {
        return Some(PaneHoldReason::Focused);
    }
    if has_unplaced_viewer(&view) {
        return Some(PaneHoldReason::UnplacedViewer);
    }

    if let Some(anchor) = crate::mux::focus_anchor::load(runtime)
        && anchor.session_name == session_name
        && &anchor.pane_id == pane_id
        && crate::mux::focus_anchor::is_fresh(
            anchor.applied_at_ms.unwrap_or(anchor.issued_at_ms),
            now_ms,
        )
    {
        return Some(PaneHoldReason::FocusAnchor);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{FocusNonce, MuxClientId, MuxName, WorkspaceId};
    use crate::mux::ClientPresence;
    use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState, FocusOrigin};
    use crate::pane::ClientPaneView;

    fn test_runtime(dir: &std::path::Path) -> RuntimePaths {
        RuntimePaths::under(WorkspaceId::from_project_root(dir), dir).expect("runtime")
    }

    fn pane(mux: MuxName, id: &str) -> PaneId {
        PaneId::from_parts(mux, id)
    }

    fn client(mux: MuxName, pane_id: &PaneId) -> ClientPaneView {
        let client_id = match mux {
            MuxName::Tmux => MuxClientId::Tmux("c1".to_owned()),
            MuxName::Zellij => MuxClientId::Zellij(1),
        };
        ClientPaneView {
            client_id,
            pane_id: pane_id.clone(),
        }
    }

    #[test]
    fn unfocused_pane_with_no_anchor_clears_hold() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = test_runtime(dir.path());
        for (mux, target, other) in [
            (
                MuxName::Tmux,
                pane(MuxName::Tmux, "%1"),
                pane(MuxName::Tmux, "%2"),
            ),
            (
                MuxName::Zellij,
                pane(MuxName::Zellij, "terminal_1"),
                pane(MuxName::Zellij, "terminal_2"),
            ),
        ] {
            let hold = check_pane_hold_with(&runtime, "room", &target, 50_000, || {
                Ok(ClientView {
                    viewed_panes: vec![other.clone()],
                    clients: vec![client(mux, &other)],
                    presence: ClientPresence::default(),
                })
            });
            assert_eq!(hold, None, "unfocused {mux:?} pane should clear hold");
        }
    }

    #[test]
    fn focused_pane_in_viewed_panes_or_clients_holds_on_tmux_and_zellij() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = test_runtime(dir.path());
        for (mux, target) in [
            (MuxName::Tmux, pane(MuxName::Tmux, "%1")),
            (MuxName::Zellij, pane(MuxName::Zellij, "terminal_1")),
        ] {
            let in_viewed = check_pane_hold_with(&runtime, "room", &target, 50_000, || {
                Ok(ClientView {
                    viewed_panes: vec![target.clone()],
                    clients: Vec::new(),
                    presence: ClientPresence::default(),
                })
            });
            assert_eq!(
                in_viewed,
                Some(PaneHoldReason::Focused),
                "{mux:?} viewed_panes"
            );

            let in_clients = check_pane_hold_with(&runtime, "room", &target, 50_000, || {
                Ok(ClientView {
                    viewed_panes: Vec::new(),
                    clients: vec![client(mux, &target)],
                    presence: ClientPresence::default(),
                })
            });
            assert_eq!(in_clients, Some(PaneHoldReason::Focused), "{mux:?} clients");
        }
    }

    #[test]
    fn unplaced_tmux_readonly_share_and_zellij_dash_pane_hold() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = test_runtime(dir.path());
        let tmux_target = pane(MuxName::Tmux, "%1");
        let zellij_target = pane(MuxName::Zellij, "terminal_1");

        // tmux read-only share (`ignore-size` without `no-output`) lands in
        // `presence.unrouted_clients` and must hold.
        let readonly_view = crate::mux::tmux::parse_client_view(
            b"human|%2|1|root||focused\nreadonly|%2|1|root||ignore-size,read-only\n",
        );
        assert!(!readonly_view.presence.unrouted_clients.is_empty());
        assert_eq!(
            check_pane_hold_with(&runtime, "room", &tmux_target, 50_000, || Ok(
                readonly_view.clone()
            )),
            Some(PaneHoldReason::UnplacedViewer)
        );

        // A headless monitor (`ignore-size,no-output`) is not an unrouted viewer.
        let headless_view = crate::mux::tmux::parse_client_view(
            b"human|%2|1|root||focused\nprobe|%2|1|root||ignore-size,no-output\n",
        );
        assert!(headless_view.presence.unrouted_clients.is_empty());
        assert_eq!(
            check_pane_hold_with(&runtime, "room", &tmux_target, 50_000, || Ok(
                headless_view.clone()
            )),
            None
        );

        // Zellij client row with pane `-` increments `human_clients` with no
        // routed pane entry and must hold.
        let dash_view = crate::mux::zellij::parse_client_view(
            b"CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_2 zsh\n2 - zsh\n",
            |_| None,
        )
        .expect("zellij client view");
        assert_eq!(dash_view.presence.human_clients, 2);
        assert_eq!(dash_view.clients.len(), 1);
        assert_eq!(
            check_pane_hold_with(&runtime, "room", &zellij_target, 50_000, || Ok(
                dash_view.clone()
            )),
            Some(PaneHoldReason::UnplacedViewer)
        );

        // Once every counted Zellij client is placed on another pane, the hold clears.
        let placed_view = crate::mux::zellij::parse_client_view(
            b"CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_2 zsh\n2 terminal_3 zsh\n",
            |_| None,
        )
        .expect("zellij client view");
        assert_eq!(
            check_pane_hold_with(&runtime, "room", &zellij_target, 50_000, || Ok(
                placed_view.clone()
            )),
            None
        );
    }

    #[test]
    fn unreadable_client_view_fails_closed_on_tmux_and_zellij() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = test_runtime(dir.path());
        for target in [
            pane(MuxName::Tmux, "%1"),
            pane(MuxName::Zellij, "terminal_1"),
        ] {
            let hold = check_pane_hold_with(&runtime, "room", &target, 50_000, || {
                Err(MuxErr::Command {
                    program: "mux".to_owned(),
                    args: "list-clients".to_owned(),
                    stderr: "server down".to_owned(),
                })
            });
            assert_eq!(hold, Some(PaneHoldReason::FocusUnreadable));
        }
    }

    #[test]
    fn fresh_focus_anchor_holds_and_stale_or_other_pane_anchor_clears() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = test_runtime(dir.path());
        let target = pane(MuxName::Tmux, "%1");
        let other = pane(MuxName::Tmux, "%2");
        let now_ms = 50_000u64;

        let make_anchor = |session: &str, pane_id: &PaneId, issued_at_ms: u64| FocusAnchor {
            nonce: FocusNonce::new(),
            session_name: session.to_owned(),
            pane_id: pane_id.clone(),
            origin: FocusOrigin::User,
            repair_generation: None,
            input_at_ms: None,
            issued_at_ms,
            applied_at_ms: None,
            state: FocusIntentState::Requested,
            pre_action: Vec::new(),
            source_pane: None,
            placement: None,
            order: None,
        };

        crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &target, now_ms - 500))
            .expect("store fresh anchor");
        assert_eq!(
            check_pane_hold_with(&runtime, "room", &target, now_ms, || Ok(
                ClientView::default()
            )),
            Some(PaneHoldReason::FocusAnchor)
        );

        crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &target, now_ms - 10_000))
            .expect("store stale anchor");
        assert_eq!(
            check_pane_hold_with(&runtime, "room", &target, now_ms, || Ok(
                ClientView::default()
            )),
            None
        );

        crate::mux::focus_anchor::store(&runtime, &make_anchor("room", &other, now_ms - 100))
            .expect("store other pane anchor");
        assert_eq!(
            check_pane_hold_with(&runtime, "room", &target, now_ms, || Ok(
                ClientView::default()
            )),
            None
        );
    }
}
