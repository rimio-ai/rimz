//! Live-pane payload construction, exclusive paced writes, and the durable Sent-before-submit
//! barrier.
//!
//! The bytes a delivery pastes into a real agent pane are proven only by the live
//! `journey::deep::tmux_steer_delivers_text_and_enter_to_real_agent_pane` test, which runs under
//! `cargo xtask test -P live`, not `gate`: a change to those bytes runs it.

use std::thread::sleep;
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::Store;
use crate::agents::{AgentState, AgentStatus, CompactMidTurn, CompactRequest, DeliverRequest};
use crate::harness::auto_continue::CardStatus;
use crate::launcher::agent_pane::AgentPane;
use crate::message::{
    DeliveryKind, InterruptConfirmation, MessageDraft, Recipient, command_segments,
    command_submit_delay_from_env, message_interval_from_env,
};
use crate::mux::PaneWriter;
use crate::mux::typing::InputSource;
use crate::sidebar::produce::hosting::HostingErr;
use crate::store::message::{
    AutoCompact, HarnessNotice, MessageBody, MessageRecord, MessageSender, Premise,
};
use crate::store::snapshot::{PaneAgent, SidebarSnapshot};
use crate::workspace::ResolvedWorkspace;

type Result<T> = std::result::Result<T, SendErr>;

#[derive(Debug, thiserror::Error)]
pub enum SendErr {
    #[error(transparent)]
    Hibernate(#[from] crate::harness::hibernate::HibernateErr),
    #[error(transparent)]
    Store(#[from] crate::store::StoreErr),
    #[error("{0}")]
    Mux(#[from] crate::mux::MuxErr),
    #[error("someone is using the receiver's pane; retry at {until}")]
    TypingHeld { until: Timestamp },
    #[error("not sent: {reason}")]
    Deferred { reason: String },
    #[error("agent kind `{kind}` does not support {request} delivery")]
    Unsupported {
        kind: crate::ids::AgentKind,
        request: DeliverRequest,
    },
}

/// Why a write stopped on the row read after its waits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Deferral {
    Status(AgentStatus),
    ProviderStarting,
    ModelHeld(crate::agents::ModelHold),
}

impl std::fmt::Display for Deferral {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(status) => write!(f, "the receiver is {}", status.as_str()),
            Self::ProviderStarting => f.write_str("the receiver's provider is still starting"),
            Self::ModelHeld(hold) => hold.fmt(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Receipt {
    Sent {
        compacted: bool,
        interrupt: InterruptConfirmation,
    },
    SkippedWaiting(super::InputWait),
    CompactionPending,
    Released {
        compacted: bool,
        reason: &'static str,
    },
    TypingHeld {
        until: Timestamp,
        compacted: bool,
    },
    /// An interrupt's receiver no longer holds the claim's pane, before its key or after its
    /// stop wait (`pressed`): nothing more is written, and the claims go back to the queue.
    InterruptWithheld {
        compacted: bool,
        cause: &'static str,
        pressed: bool,
    },
    Deferred(Deferral),
    /// A cache keepalive whose cache went cold before its write: the ping would only pay to
    /// rebuild it.
    CacheCold,
    /// Every member's premise broke before the write and each was withdrawn, or one could not
    /// be checked and the batch's claims were released.
    Withdrawn {
        compacted: bool,
    },
}

impl Receipt {
    fn claim_lost(compacted: bool) -> Self {
        Self::Released {
            compacted,
            reason: "pane write stopped: message claim no longer held",
        }
    }
}

/// How a live-pane send is delivered: whether to send past Waiting, and pacing
/// state.
pub(super) struct LiveSend {
    pub(super) force: bool,
    pub(super) kind: DeliveryKind,
    /// A forced cache keepalive: the typing hold is the one check it skips.
    pub(super) past_typing_hold: bool,
    /// An interrupt pressed the receiver's key, whatever the write did after it.
    pub(super) key_pressed: bool,
    pacer: Pacer,
    command_submit_delay: Duration,
}

impl LiveSend {
    /// Pacing comes from the environment; one value per send batch.
    pub(super) fn new(force: bool, kind: DeliveryKind) -> Self {
        Self {
            force,
            kind,
            past_typing_hold: false,
            key_pressed: false,
            pacer: Pacer::from_env(),
            command_submit_delay: command_submit_delay_from_env(),
        }
    }

    fn typing_hold_until(
        &self,
        workspace: &ResolvedWorkspace,
        runtime: &crate::RuntimePaths,
        pane: &crate::ids::PaneId,
    ) -> Option<Timestamp> {
        if self.past_typing_hold || (self.kind == DeliveryKind::Interrupt && self.force) {
            return None;
        }
        let hold = crate::config::MachineConfig::load_lenient()
            .harness
            .typing_hold?;
        let now_ms = u64::try_from(Timestamp::now().as_millisecond()).ok()?;
        let until = match InputSource::observe_deadline(runtime, pane, hold, now_ms, || {
            crate::mux::backend_for(pane.mux()).client_view(crate::mux::ClientFocusOptions {
                session_name: Some(workspace.session_name.clone()),
                command_timeout: Some(Duration::from_millis(500)),
            })
        }) {
            Ok(until) => until?,
            Err(error) => {
                tracing::debug!(%error, %pane, "cannot read typing hold; sending without it");
                return None;
            }
        };
        let until = i64::try_from(until).ok()?;
        Timestamp::from_millisecond(until)
            .ok()
            .filter(|until| *until > Timestamp::now())
    }

    fn pause_raw_typing(&self, body: MessageBody) {
        self.pause_raw_typing_with(body, sleep);
    }

    fn pause_raw_typing_with(&self, body: MessageBody, sleeper: impl FnOnce(Duration)) -> bool {
        let should_sleep = body == MessageBody::Command && !self.command_submit_delay.is_zero();
        if should_sleep {
            sleeper(self.command_submit_delay);
        }
        should_sleep
    }
}

#[derive(Clone, Copy)]
pub(super) struct LiveTarget<'a> {
    pub(super) workspace: &'a ResolvedWorkspace,
    pub(super) store: &'a Store,
    pub(super) snapshot: &'a SidebarSnapshot,
    pub(super) pane: &'a PaneAgent,
    pub(super) bound: Option<&'a AgentState>,
    pub(super) card_status: &'a CardStatus,
}

impl LiveTarget<'_> {
    pub(super) fn send_batch_to_live_pane(
        &self,
        batch: &[MessageRecord],
        send: &mut LiveSend,
    ) -> Result<Receipt> {
        if let Some(until) = send.typing_hold_until(
            self.workspace,
            self.store.runtime_paths(),
            &self.pane.pane_id,
        ) {
            return Ok(Receipt::TypingHeld {
                until,
                compacted: false,
            });
        }
        match crate::harness::hibernate::wake_pane(
            self.store,
            &self.pane.pane_id,
            crate::harness::hibernate::WakeCause::Message,
        )? {
            crate::harness::hibernate::Woken::NotHibernating => {}
            crate::harness::hibernate::Woken::Resuming { .. } => {
                return Ok(Receipt::Deferred(Deferral::ProviderStarting));
            }
        }
        let writer = PaneWriter::open(
            Some(self.store.runtime_paths()),
            &self.pane.pane_id,
            &self.workspace.session_name,
        )?;
        self.write_live(batch, send, &writer)
    }

    /// Press the receiver's interrupt keys and wait for the stop, before any text is written. A
    /// resting receiver gets no key: its text opens a fresh turn as it is.
    fn interrupt_first(
        &self,
        head: &MessageRecord,
        decided: Option<&AgentState>,
        writer: &PaneWriter,
    ) -> Result<Interrupted> {
        let Some(running) = decided.filter(|agent| {
            matches!(
                agent.effective_status(Timestamp::now()),
                AgentStatus::Running | AgentStatus::Waiting
            )
        }) else {
            return Ok(Interrupted::NoKey);
        };
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_MESSAGE_BEFORE_INTERRUPT_KEY");
        // Queued records can retain a provisional launch id; the row carries the live card's
        // session.
        if let Some(cause) = self.interrupt_withheld(&running.agent_id) {
            return Ok(Interrupted::Withheld {
                cause,
                pressed: false,
            });
        }
        let (first, follow_up) = interrupt_requests(head.body, running);
        let interrupt_keys = preflight_requests(
            &running.kind,
            first,
            Some(follow_up),
            crate::agents::plan_deliver,
        )?;
        writer.press_keys(interrupt_keys)?;
        if head.premises.iter().any(Premise::ends_at_key)
            || matches!(
                head.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::StallInterrupt
                }
            )
        {
            self.store.retire_premises_at_key(&head.message_id)?;
        }
        let window = super::interrupt_confirmation_window_from_env();
        let stopped = wait_for_stop(self.store, head, running, window)?;
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_MESSAGE_AFTER_INTERRUPT_STOP");
        if let Some(cause) = self.interrupt_withheld(&running.agent_id) {
            return Ok(Interrupted::Withheld {
                cause,
                pressed: true,
            });
        }
        Ok(Interrupted::Pressed(if stopped {
            InterruptConfirmation::Confirmed
        } else {
            InterruptConfirmation::NotConfirmed { window }
        }))
    }

    /// Write a batch: an interrupt's keys and stop wait first, then every write decision again on
    /// the row the wait left, then the text and its submit keys.
    fn write_live(
        &self,
        batch: &[MessageRecord],
        send: &mut LiveSend,
        writer: &PaneWriter,
    ) -> Result<Receipt> {
        let (fresh, fallback, batch) = match self.wait_and_decide(batch, false, send)? {
            Decided::Write {
                row,
                fallback,
                batch,
            } => (row, fallback, batch),
            Decided::Stop(receipt) => return Ok(receipt),
        };
        let head = batch
            .first()
            .expect("a write decision keeps at least one message");
        let interrupted = if send.kind == DeliveryKind::Interrupt {
            self.interrupt_first(head, fresh.as_ref(), writer)?
        } else {
            Interrupted::NoKey
        };
        send.key_pressed = matches!(
            interrupted,
            Interrupted::Pressed(_) | Interrupted::Withheld { pressed: true, .. }
        );
        let mut batch = batch;
        if send.key_pressed {
            for message in &mut batch {
                message.retire_premises_at_key();
                message.key_pressed = true;
            }
        }
        let (fresh, fallback, batch, interrupt) = match interrupted {
            Interrupted::NoKey => (fresh, fallback, batch, InterruptConfirmation::NotChecked),
            // The stop wait outlasts every decision made before the key, so they are made again
            // on the receiver as the wait left it.
            Interrupted::Pressed(confirmation) => match self.decide_now(&batch, false, send)? {
                Decided::Write {
                    row,
                    fallback,
                    batch,
                } => (row, fallback, batch, confirmation),
                Decided::Stop(receipt) => return Ok(receipt),
            },
            Interrupted::Withheld { cause, pressed } => {
                return Ok(Receipt::InterruptWithheld {
                    compacted: false,
                    cause,
                    pressed,
                });
            }
        };
        let head = batch
            .first()
            .expect("a write decision keeps at least one message");
        let sent = |compacted| Receipt::Sent {
            compacted,
            interrupt,
        };
        if head.body == MessageBody::Command {
            debug_assert!(
                batch.len() == 1
                    || (batch.len() == 2
                        && batch[1].follows_command.as_ref() == Some(&head.message_id))
            );
            self.write_text(writer, &batch, fresh.as_ref().or(fallback.as_ref()), send)?;
            return Ok(sent(false));
        }
        debug_assert!(
            batch
                .iter()
                .all(|message| message.body == MessageBody::Prompt)
        );
        // An interrupt that pressed its key never compacts first: the key can restore natively
        // queued text into the composer, where the command would join it as a prompt.
        let compact = (interrupt == InterruptConfirmation::NotChecked)
            .then(|| {
                batch.iter().find_map(|message| {
                    compact_message_for_target(self.store, self.pane, fresh.as_ref(), message)
                })
            })
            .flatten();
        let Some((command, threshold, agent)) = compact else {
            self.write_text(writer, &batch, fresh.as_ref().or(fallback.as_ref()), send)?;
            return Ok(sent(false));
        };
        let receiver = fresh.as_ref().or(fallback.as_ref());
        let receiver_kind = receiver.map_or(&command.kind, |row| &row.kind);
        let steers_command = crate::agents::plan_compact(receiver_kind, CompactRequest::Plain)
            .recipe()
            .is_some_and(|recipe| recipe.mid_turn == CompactMidTurn::Steer);
        let (command_request, prompt_request) =
            compact_first_requests(send.kind, steers_command, receiver);
        preflight_requests(
            receiver_kind,
            command_request,
            prompt_request,
            crate::agents::plan_deliver,
        )?;
        // Claimed only once the decisions above passed, so the command record
        // exists only for a write that follows at once.
        let command = self.store.queue_claimed_message(
            &command,
            &self.workspace.session_name,
            Timestamp::now(),
        )?;
        if let Err(err) = self.write_text(writer, std::slice::from_ref(&command), receiver, send) {
            self.store.record_send_error(
                &command,
                &err.to_string(),
                &self.workspace.session_name,
            )?;
            return Err(err);
        }
        let peers = crate::address::addressable_agents(self.snapshot);
        // `agent` carries the under-lock heartbeat, sign-in, and budget park, so whole-row equality
        // against `snapshot`'s peers misses; resolve the peer by card identity to match the sidebar
        // handle.
        let handle_agent = peers
            .iter()
            .copied()
            .find(|peer| agent.card_ref().matches(peer.card_ref()))
            .unwrap_or(agent);
        crate::harness::assist_log::append(&crate::harness::assist_log::AssistRecord {
            at: Timestamp::now(),
            assist: crate::harness::assist_log::Assist::AutoCompact {
                kind: self.pane.kind.clone(),
                agent_id: agent.agent_id.clone(),
                label: Some(crate::address::agent_handle(handle_agent, &peers, false)),
                threshold,
                occupied_tokens: command.compacted_context_tokens,
                message_id: command.message_id.to_string(),
            },
        });
        if send.kind == DeliveryKind::Boundary {
            return Ok(Receipt::CompactionPending);
        }
        // The prompts wait their own turn and decide on the row as it stands after the command.
        let (fresh, fallback, batch) = match self.wait_and_decide(&batch, true, send)? {
            Decided::Write {
                row,
                fallback,
                batch,
            } => (row, fallback, batch),
            Decided::Stop(receipt) => return Ok(receipt),
        };
        self.write_text(writer, &batch, fresh.as_ref().or(fallback.as_ref()), send)?;
        Ok(sent(true))
    }

    /// Where the hosting lookup finds the receiver bound to `self.pane`, read once on its
    /// backend. `None` when the target pane carries no session or binds no row: the lookup has
    /// no answer for such a pane, and its write goes ahead as bound.
    fn locate_receiver(&self) -> Option<std::result::Result<Option<AgentPane>, HostingErr>> {
        self.pane.agent_id.as_ref()?;
        let bound = self.bound?;
        let mut notices = Vec::new();
        let answer = crate::launcher::agent_pane::locate(
            self.workspace,
            self.store,
            Some(self.pane.pane_id.mux()),
            &bound.kind,
            bound.launch_key(),
            &mut notices,
        );
        for notice in notices {
            tracing::debug!(%notice, pane = %self.pane.pane_id, "delivery's hosting read");
        }
        Some(answer)
    }

    /// Why the lookup does not answer `self.pane` for the receiver bound to it, or `None`
    /// when it does or has no answer for the pane (see [`Self::locate_receiver`]).
    pub(super) fn lookup_miss(&self) -> Option<LookupMiss> {
        match self.locate_receiver()? {
            Ok(Some(found)) if found.pane_id == self.pane.pane_id => None,
            Ok(Some(found)) => Some(LookupMiss::Elsewhere(found.pane_id)),
            Ok(None) => Some(LookupMiss::Nowhere),
            Err(err) => Some(LookupMiss::Unread(err.to_string())),
        }
    }

    /// Why an interrupt must write nothing more: the lookup no longer answers the claim's pane, or
    /// holds a session there other than `agent_id`, the one the write decided on.
    fn interrupt_withheld(&self, agent_id: &crate::ids::AgentSessionId) -> Option<&'static str> {
        match self.locate_receiver()? {
            Ok(Some(found))
                if found.pane_id == self.pane.pane_id && found.holder.1 == *agent_id =>
            {
                None
            }
            Ok(Some(found)) if found.pane_id == self.pane.pane_id => {
                Some("another session of the receiver holds its pane now")
            }
            Ok(_) => Some("the receiver left its pane"),
            Err(_) => Some("the receiver's pane could not be read"),
        }
    }

    /// Run a write's waits, then make every write decision ([`Self::decide_now`]).
    fn wait_and_decide(
        &self,
        batch: &[MessageRecord],
        compacted: bool,
        send: &mut LiveSend,
    ) -> Result<Decided> {
        // Dispatch and delivery claims always pass a non-empty batch.
        let head = batch
            .first()
            .expect("wait_and_decide requires at least one message");
        send.pacer.tick();
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_MESSAGE_BEFORE_WRITE");
        let pane = claimed_pane(head);
        if let Some(until) =
            send.typing_hold_until(self.workspace, self.store.runtime_paths(), pane)
        {
            return Ok(Decided::Stop(Receipt::TypingHeld { until, compacted }));
        }
        self.decide_now(batch, compacted, send)
    }

    /// Read the receiver's row and make every write decision on it: the receiver can open a turn,
    /// raise a prompt, or start compacting while the write waits. Every member whose premise that
    /// row (or its harness subject) shows broken is withdrawn here and never typed; after a
    /// withdrawal the row is read again and the survivors judged again.
    fn decide_now(
        &self,
        batch: &[MessageRecord],
        compacted: bool,
        send: &LiveSend,
    ) -> Result<Decided> {
        let head = batch
            .first()
            .expect("decide_now requires at least one message");
        let pane = claimed_pane(head);
        // The lookup lists the room's panes, so it comes before the claim check and the row read:
        // only store reads sit between those and the decisions made on them.
        let not_hosted = || {
            self.lookup_miss().map(|miss| Receipt::Released {
                compacted,
                reason: miss.release_reason(),
            })
        };
        if let Some(receipt) = not_hosted() {
            return Ok(Decided::Stop(receipt));
        }
        if !self.store.message_claims_held(batch)? {
            return Ok(Decided::Stop(Receipt::claim_lost(compacted)));
        }
        let enrich_judged = |fresh: &mut Option<AgentState>| -> Option<AgentState> {
            let now = Timestamp::now();
            if let Some(row) = fresh.as_mut() {
                super::attach_delivery_judgments(self.workspace, self.store, row, now);
                None
            } else {
                self.bound
                    .cloned()
                    .map(|row| super::delivery_row(self.workspace, self.store, row, now))
            }
        };
        let mut fresh = row_under_lock(self.store, head)?;
        if claim_moved(head, fresh.as_ref(), pane) {
            return Ok(Decided::Stop(Receipt::claim_lost(compacted)));
        }
        let mut fallback = enrich_judged(&mut fresh);
        let mut batch = batch.to_vec();
        // A withdrawal commit waits on the workspace lock, behind any hook frame applied meanwhile,
        // and can cancel a "still queued" warning in the batch: judge the survivors again on a
        // fresh row until a pass withdraws nothing.
        while let Some(survivors) =
            self.withdraw_broken(&batch, fresh.as_ref().or(fallback.as_ref()), compacted)?
        {
            if survivors.is_empty() {
                return Ok(Decided::Stop(Receipt::Withdrawn { compacted }));
            }
            if let Some(receipt) = not_hosted() {
                return Ok(Decided::Stop(receipt));
            }
            if !self.store.message_claims_held(&survivors)? {
                return Ok(Decided::Stop(Receipt::claim_lost(compacted)));
            }
            fresh = row_under_lock(self.store, &survivors[0])?;
            if claim_moved(head, fresh.as_ref(), pane) {
                return Ok(Decided::Stop(Receipt::claim_lost(compacted)));
            }
            fallback = enrich_judged(&mut fresh);
            batch = survivors;
        }
        if batch.len() > 1 && batch[0].body == MessageBody::Command {
            let live_kind = fresh
                .as_ref()
                .or(fallback.as_ref())
                .map_or(&batch[0].kind, |row| &row.kind);
            if !crate::store::message::next_prompt_compact_kind(live_kind) {
                self.store.release_message_claims(
                    &batch[1..],
                    "deferred: receiver kind does not fold a compaction continue",
                    compacted,
                    &self.workspace.session_name,
                )?;
                batch.truncate(1);
            }
        }
        let head = &batch[0];
        let Some(agent) = fresh.as_ref().or(fallback.as_ref()) else {
            return Ok(Decided::Write {
                row: fresh,
                fallback,
                batch,
            });
        };
        if matches!(
            head.sender,
            MessageSender::Harness {
                notice: HarnessNotice::CacheKeepalive
            }
        ) && crate::config::MachineConfig::load_lenient()
            .harness
            .cache_cold_at(agent)
            .is_none_or(|cold_at| Timestamp::now() >= cold_at)
        {
            return Ok(Decided::Stop(Receipt::CacheCold));
        }
        let now = Timestamp::now();
        // No kind or gate, forced or not, goes into an agent its provider refuses. The waits above
        // can outlast a refusal record landing, so the record is read again here.
        if let Some(hold) = self.card_status.held_now(self.snapshot, agent, now) {
            return Ok(Decided::Stop(Receipt::Deferred(Deferral::ModelHeld(hold))));
        }
        if crate::harness::hibernate::pane_hibernate_state(
            self.store.paths(),
            self.store.runtime_paths(),
            pane,
            Some(agent),
            now,
        ) != crate::harness::hibernate::PaneHibernateState::None
        {
            return Ok(Decided::Stop(Receipt::Deferred(Deferral::ProviderStarting)));
        }
        if !send.force && agent.is_awaiting_input() {
            return Ok(Decided::Stop(Receipt::SkippedWaiting(
                super::InputWait::for_agent(agent, now),
            )));
        }
        if send.kind == DeliveryKind::Boundary
            && !super::gate_open_for_agent(
                head.gate,
                agent,
                send.force,
                now,
                self.snapshot,
                self.card_status,
            )
        {
            let status = super::gate_status(head.gate, agent, now, self.snapshot, self.card_status);
            return Ok(Decided::Stop(Receipt::Deferred(Deferral::Status(status))));
        }
        // A resume follow-up or a compaction command waits for the provider's own session start
        // under every unforced kind: typing into a provider that has not started one is
        // what kills the resume, and a command outranks the follow-up in FIFO. Only a kind
        // whose resume reports that start is held here; another keeps the boundary's timed
        // hold.
        let awaits_resume =
            head.awaits_resumed_provider() && (send.kind == DeliveryKind::Boundary || !send.force);
        if super::provider_start_pending(agent, send.kind, awaits_resume, now) {
            return Ok(Decided::Stop(Receipt::Deferred(Deferral::ProviderStarting)));
        }
        Ok(Decided::Write {
            row: fresh,
            fallback,
            batch,
        })
    }

    /// Withdraw each member of `batch` whose premise no longer holds and return the rest, in order,
    /// or `None` when every member holds; the survivors alone set their `batch_id`. A premise that
    /// cannot be checked (a fleet digest's run scan failing) releases the whole batch's claims and
    /// returns no survivors.
    fn withdraw_broken(
        &self,
        batch: &[MessageRecord],
        row: Option<&AgentState>,
        compacted: bool,
    ) -> Result<Option<Vec<MessageRecord>>> {
        let now = Timestamp::now();
        let mut broken = Vec::new();
        let mut held = Vec::with_capacity(batch.len());
        for message in batch {
            match super::premise::broken(self.store, message, row, now) {
                Ok(Some(reason)) => broken.push((message.message_id.clone(), reason)),
                Ok(None) => held.push(message.clone()),
                Err(error) => {
                    tracing::warn!(
                        message_id = %message.message_id,
                        %error,
                        "deferring message: cannot check whether its premises hold"
                    );
                    self.store.release_message_claims(
                        batch,
                        "deferred: cannot check or settle joined runs",
                        compacted,
                        &self.workspace.session_name,
                    )?;
                    return Ok(Some(Vec::new()));
                }
            }
        }
        if broken.is_empty() {
            return Ok(None);
        }
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_MESSAGE_BEFORE_WITHDRAW");
        self.store
            .withdraw_messages(&self.workspace.session_name, |message| {
                broken
                    .iter()
                    .find(|(id, _)| *id == message.message_id)
                    .map(|(_, reason)| reason.clone())
            })?;
        let batch_id = (held.len() > 1 && held[0].body == MessageBody::Prompt)
            .then(|| held[0].message_id.clone());
        for message in &mut held {
            message.batch_id = batch_id.clone();
        }
        Ok(Some(held))
    }

    /// Paste or type the batch, record it `Sent` at the epoch of `receiver` (the row the write was
    /// checked against), then submit it. A command records the text it typed.
    fn write_text(
        &self,
        writer: &PaneWriter,
        batch: &[MessageRecord],
        receiver: Option<&AgentState>,
        send: &LiveSend,
    ) -> Result<()> {
        let head = batch
            .first()
            .expect("write_text requires at least one message");
        let kind = receiver.map_or(&head.kind, |row| &row.kind);
        let mut typed = None;
        let mut folded_tail = None;
        let (write_plan, submit_keys) = match head.body {
            MessageBody::Command => {
                debug_assert!(
                    batch.len() == 1
                        || (batch.len() == 2
                            && batch[1].follows_command.as_ref() == Some(&head.message_id))
                );
                let compact = crate::agents::plan_compact(kind, CompactRequest::Plain).recipe();
                let declared = compact.map(|recipe| recipe.token);
                let steers_command =
                    compact.is_some_and(|recipe| recipe.mid_turn == CompactMidTurn::Steer);
                let cmd_text =
                    compaction_for_receiver(head, receiver).unwrap_or_else(|| head.text.clone());
                let line = if let Some(tail) = batch.get(1) {
                    let folded = tail.text.split_whitespace().collect::<Vec<_>>().join(" ");
                    let full = format!("{cmd_text} {folded}");
                    folded_tail = Some(folded);
                    full
                } else {
                    cmd_text.clone()
                };
                let folded = folded_tail.as_deref().is_some_and(|text| !text.is_empty());
                let (request, allow_chord) = submit_request(
                    head.body,
                    send.kind,
                    folded,
                    steers_command,
                    false,
                    receiver,
                );
                let submit_keys = super::resolve_submit_keys(kind, request, allow_chord, receiver)?;
                typed = Some(cmd_text);
                (PreparedWrite::Command { line, declared }, submit_keys)
            }
            MessageBody::Prompt => {
                debug_assert!(
                    batch
                        .iter()
                        .all(|message| message.body == MessageBody::Prompt)
                );
                let peers = crate::address::addressable_agents(self.snapshot);
                let payload = prompt_payload(batch, &peers);
                let slash_led = crate::store::message::opens_slash_command(&payload);
                let (request, allow_chord) =
                    submit_request(head.body, send.kind, false, false, slash_led, receiver);
                let submit_keys = super::resolve_submit_keys(kind, request, allow_chord, receiver)?;
                (PreparedWrite::Prompt(payload), submit_keys)
            }
        };
        match write_plan {
            PreparedWrite::Command { line, declared } => type_command_with(
                &line,
                declared,
                send,
                |segment| writer.type_text(segment),
                sleep,
            )?,
            PreparedWrite::Prompt(payload) => writer.paste(&payload)?,
        }
        // Record the send once the text lands and before the submit keystroke, so a
        // submitted message is always preceded by its durable record and audit event.
        let stamped = batch
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let mut message = message.clone();
                message.sent_epoch = receiver.map(|row| row.epoch);
                if index == 0 {
                    if let Some(text) = &typed {
                        message.text.clone_from(text);
                    }
                } else if let Some(text) = &folded_tail {
                    message.text.clone_from(text);
                }
                message
            })
            .collect::<Vec<_>>();
        let recorded = self
            .store
            .record_sent_batch(&stamped, &self.workspace.session_name)?;
        let unrecorded = batch
            .iter()
            .filter(|message| {
                !recorded
                    .iter()
                    .any(|sent| sent.message_id == message.message_id)
            })
            .map(|message| message.message_id.as_str())
            .collect::<Vec<_>>();
        if !unrecorded.is_empty() {
            tracing::warn!(
                ?unrecorded,
                "text written for messages finalized during the write"
            );
        }
        // Raw-typed commands carry no paste close marker, so wait for composer
        // paste-burst state to flush before submitting.
        send.pause_raw_typing(head.body);
        writer.press_keys(submit_keys)?;
        Ok(())
    }
}

/// How an interrupt's key went before its text.
enum Interrupted {
    /// A resting receiver: no key, and its text opens a fresh turn as it is.
    NoKey,
    /// The key went and the stop wait ended, seeing the stop or not.
    Pressed(InterruptConfirmation),
    /// The receiver no longer holds the claim's pane, before the key or after the stop wait
    /// (`pressed`): no text follows.
    Withheld { cause: &'static str, pressed: bool },
}

/// Read the receiver's row until it shows the stop of the turn `before` held, or `window`
/// elapses; returns whether the stop showed. Text typed before the stop takes hold can be
/// lost: agy read text 15 ms after Escape as one Alt chord.
fn wait_for_stop(
    store: &Store,
    head: &MessageRecord,
    before: &AgentState,
    window: Duration,
) -> Result<bool> {
    let started = Instant::now();
    loop {
        let row = row_under_lock(store, head)?;
        if row.as_ref().is_some_and(|row| stop_took_hold(before, row)) {
            return Ok(true);
        }
        let remaining = window.saturating_sub(started.elapsed());
        if remaining.is_zero() || row.is_none() {
            return Ok(false);
        }
        sleep(remaining.min(STOP_POLL));
    }
}

const STOP_POLL: Duration = Duration::from_millis(25);

/// Whether `after` no longer holds the turn `before` held: the turn closed, or another
/// started. A `before` that held no open turn (agy parked on background work) shows only the
/// second.
fn stop_took_hold(before: &AgentState, after: &AgentState) -> bool {
    (before.holds_open_turn() && !after.holds_open_turn())
        || after.turn_started_at != before.turn_started_at
}

/// The receiver's live holder row as it stands now, with its live context and runtime activity
/// heartbeat folded in; a session a restart or molt replaced is never the receiver.
fn row_under_lock(store: &Store, head: &MessageRecord) -> Result<Option<AgentState>> {
    let current = store.snapshot_with_context(|_, _| false)?;
    let holders = crate::agents::state::LaunchHolders::new(current.agents.iter());
    Ok(store
        .rows_with_live_context(current.agents.iter().find(|agent| {
            head.same_agent_card(agent) && agent.ended_at.is_none() && !holders.replaced(agent)
        }))
        .into_iter()
        .next()
        .map(|row| {
            let mut row = row.into_owned();
            super::attach_delivery_activity(store.runtime_paths(), &mut row);
            row
        }))
}

/// The agent moved off the claim's pane while the write waited, or a launch record's agent has
/// no live holder yet: the record goes back to its queue for the holder's pane. A record an
/// older binary wrote, without a launch, is checked the same way against a holder of a launch,
/// the only rows a swap replaces; a hand-started root's records carry no launch id.
fn claim_moved(
    head: &MessageRecord,
    fresh: Option<&AgentState>,
    pane: &crate::ids::PaneId,
) -> bool {
    match fresh {
        Some(row) if head.launch_id.is_some() || row.launch_id.is_some() => {
            !holder_on_pane(fresh, pane)
        }
        Some(_) => false,
        None => head.launch_id.is_some(),
    }
}

fn holder_on_pane(holder: Option<&AgentState>, pane: &crate::ids::PaneId) -> bool {
    holder.is_some_and(|row| row.pane.as_ref().is_none_or(|bound| &bound.pane_id == pane))
}

/// Why the hosting lookup did not answer the pane a write into `target` is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LookupMiss {
    /// No listed pane hosts the receiver.
    Nowhere,
    /// The receiver is in this other pane.
    Elsewhere(crate::ids::PaneId),
    /// The multiplexer could not be read.
    Unread(String),
}

impl LookupMiss {
    /// The reason a claim released under the pane lock records.
    fn release_reason(&self) -> &'static str {
        match self {
            Self::Nowhere | Self::Elsewhere(_) => {
                "pane write stopped: the receiver is not in the claim's pane"
            }
            Self::Unread(_) => "pane write stopped: the receiver's pane could not be read",
        }
    }
}

pub struct Pacer {
    interval: Duration,
    started: bool,
}

impl Pacer {
    /// Pace pane writes using `RIMZ_MESSAGE_INTERVAL_MS`.
    pub fn from_env() -> Self {
        Self::new(message_interval_from_env())
    }

    fn new(interval: Duration) -> Self {
        Self {
            interval,
            started: false,
        }
    }

    /// Sleep before every delivered message after the first, so fan-outs land
    /// paced rather than coalesced.
    pub fn tick(&mut self) {
        self.tick_with(sleep);
    }

    fn tick_with(&mut self, sleeper: impl FnOnce(Duration)) -> bool {
        let should_sleep = self.started && !self.interval.is_zero();
        if should_sleep {
            sleeper(self.interval);
        }
        self.started = true;
        should_sleep
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "built once per pane write and matched at once"
)]
enum Decided {
    /// Write `batch`, the members whose premises still hold, deciding on `row` (the live holder
    /// row) or `fallback` (the enriched `bound` row when no live holder existed).
    Write {
        row: Option<AgentState>,
        fallback: Option<AgentState>,
        batch: Vec<MessageRecord>,
    },
    Stop(Receipt),
}

fn claimed_pane(head: &MessageRecord) -> &crate::ids::PaneId {
    // Every delivery binds its claim to the pane before entering the write path.
    head.pane_id
        .as_ref()
        .expect("a claimed send carries its pane")
}

enum PreparedWrite {
    Command {
        line: String,
        declared: Option<&'static str>,
    },
    Prompt(String),
}

fn interrupt_requests(body: MessageBody, running: &AgentState) -> (DeliverRequest, DeliverRequest) {
    let (follow_up, _) = submit_request(
        body,
        DeliveryKind::Interrupt,
        false,
        false,
        false,
        Some(running),
    );
    (DeliverRequest::Interrupt, follow_up)
}

fn compact_first_requests(
    delivery: DeliveryKind,
    steers_command: bool,
    receiver: Option<&AgentState>,
) -> (DeliverRequest, Option<DeliverRequest>) {
    let (command, _) = submit_request(
        MessageBody::Command,
        delivery,
        false,
        steers_command,
        false,
        receiver,
    );
    let prompts = (delivery != DeliveryKind::Boundary)
        .then(|| submit_request(MessageBody::Prompt, delivery, false, false, false, receiver).0);
    (command, prompts)
}

/// Resolve `first` and verify any `follow_up` request in the same attempt, returning `first`'s
/// recipe so a composed delivery fails with [`SendErr::Unsupported`] before any pane write or
/// command claim.
fn preflight_requests<R>(
    kind: &crate::ids::AgentKind,
    first: DeliverRequest,
    follow_up: Option<DeliverRequest>,
    plan: impl Fn(&crate::ids::AgentKind, DeliverRequest) -> crate::agents::ActionPlan<R>,
) -> Result<R> {
    let first_keys = super::require_deliver_plan(kind, first, plan(kind, first))?;
    if let Some(next) = follow_up {
        super::require_deliver_plan(kind, next, plan(kind, next))?;
    }
    Ok(first_keys)
}

fn submit_request(
    body: MessageBody,
    delivery: DeliveryKind,
    folded: bool,
    steers_command: bool,
    slash_led: bool,
    receiver: Option<&AgentState>,
) -> (DeliverRequest, bool) {
    match (body, delivery) {
        (MessageBody::Command, DeliveryKind::Steer)
            if (folded || steers_command) && receiver.is_some_and(AgentState::holds_open_turn) =>
        {
            (DeliverRequest::SendNow, true)
        }
        (MessageBody::Command, _) => (DeliverRequest::SlashCommand, false),
        (MessageBody::Prompt, DeliveryKind::Boundary) if slash_led => {
            (DeliverRequest::SlashCommand, false)
        }
        (MessageBody::Prompt, DeliveryKind::Boundary) => (DeliverRequest::Queue, false),
        (MessageBody::Prompt, DeliveryKind::Steer) => (DeliverRequest::SendNow, true),
        (MessageBody::Prompt, DeliveryKind::Interrupt) => (DeliverRequest::SendNow, false),
    }
}

/// One paste of a prompt batch: each member's header and text in paste order, joined by a
/// blank line.
fn prompt_payload(batch: &[MessageRecord], peers: &[&AgentState]) -> String {
    crate::store::message::paste_order(batch)
        .into_iter()
        .map(
            |message| match crate::address::record_header(message, peers) {
                Some(header) => format!("{header}{}", message.text),
                None => message.text.clone(),
            },
        )
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The receiver's own compaction command for a queued compaction its agent's molt to another kind
/// left in the old kind's words, rendered through the receiver's `CompactRecipe::render` (so the
/// queued instruction rides only onto `CompactGuidance::Trailing` and `Bare` drops it); `None`
/// for any other command or a receiver of the queued kind. A receiver without a compaction
/// command types it as queued.
fn compaction_for_receiver(head: &MessageRecord, receiver: Option<&AgentState>) -> Option<String> {
    let receiver = receiver.filter(|row| row.kind != head.kind)?;
    let queued = crate::agents::plan_compact(&head.kind, CompactRequest::Plain).recipe()?;
    let rest = head.text.strip_prefix(queued.token)?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(
        crate::agents::plan_compact(&receiver.kind, CompactRequest::Plain)
            .recipe()?
            .render(rest.trim()),
    )
}

fn type_command_with<E>(
    text: &str,
    declared: Option<&str>,
    send: &LiveSend,
    mut write: impl FnMut(&str) -> std::result::Result<(), E>,
    sleeper: impl FnOnce(Duration),
) -> std::result::Result<(), E> {
    let (token, arguments) =
        declared.map_or((text, None), |command| command_segments(text, command));
    write(token)?;
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_COMMAND_TOKEN_WRITTEN");
    if let Some(arguments) = arguments {
        send.pause_raw_typing_with(MessageBody::Command, sleeper);
        write(arguments)?;
    }
    Ok(())
}

fn compact_message_for_target<'a>(
    store: &Store,
    target: &PaneAgent,
    bound: Option<&'a AgentState>,
    prompt: &MessageRecord,
) -> Option<(MessageRecord, AutoCompact, &'a AgentState)> {
    let threshold = prompt.auto_compact?;
    let agent = bound?;
    if agent.holds_open_turn() || !threshold.triggered(agent) {
        return None;
    }
    let now = jiff::Timestamp::now();
    // RimZ compacts nothing while the login reads a spent usage window that no usable paid
    // extra usage carries, so the prompt goes uncompacted.
    if agent.compaction_unprompted(now)
        || crate::agents::ProviderCapacity::login_compaction_blocked(
            store.runtime_paths(),
            agent,
            now,
        )
    {
        return None;
    }
    let config = crate::config::MachineConfig::load_lenient();
    let command = crate::agents::compact_command(agent, &config.harness)?;
    let occupied = agent
        .context_fill()
        .and_then(crate::agents::context::reading::ContextFill::tokens);
    if let Some(used) = occupied
        && already_compacted_at(store, agent, used)
    {
        return None;
    }
    let mut record = MessageDraft {
        about_run: None,
        premises: crate::store::message::Premise::NONE,
        body: MessageBody::Command,
        gate: prompt.gate,
        sender: MessageSender::System,
        automated: true,
        force: prompt.force,
        auto_compact: None,
        not_before: None,
        after: Vec::new(),
        when: Vec::new(),
        reply_wanted: false,
    }
    .record(
        prompt.workspace_id.clone(),
        Recipient::Pane {
            pane: target,
            bound,
        },
        prompt.channel.as_ref(),
        &command,
        prompt.address.as_deref(),
    );
    record.compacted_context_tokens = occupied;
    Some((record, threshold, agent))
}

pub fn already_compacted_at(store: &Store, agent: &AgentState, used: u64) -> bool {
    let live = store
        .list_messages()
        .map(|messages| {
            messages.iter().any(|message| {
                message.body == MessageBody::Command
                    && message.compacted_context_tokens == Some(used)
                    && message.same_agent_card(agent)
            })
        })
        .unwrap_or(false);
    if live {
        return true;
    }
    agent.last_compact_command_tokens == Some(used)
}

#[cfg(test)]
mod tests;
