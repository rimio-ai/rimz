use std::thread::sleep;
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::Store;
use crate::agents::{AgentState, AgentStatus, CompactRequest, DeliverRequest};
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
    InterruptWithheld {
        compacted: bool,
        cause: &'static str,
        pressed: bool,
    },
    Deferred(Deferral),
    CacheCold,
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

pub(super) struct LiveSend {
    pub(super) force: bool,
    pub(super) kind: DeliveryKind,
    pub(super) past_typing_hold: bool,
    pub(super) key_pressed: bool,
    pacer: Pacer,
    command_submit_delay: Duration,
}

impl LiveSend {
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
        if let Some(cause) = self.interrupt_withheld(&running.agent_id) {
            return Ok(Interrupted::Withheld {
                cause,
                pressed: false,
            });
        }
        let follow_up = submit_request(
            head.body,
            DeliveryKind::Interrupt,
            false,
            false,
            false,
            Some(running),
        );
        let interrupt_keys = preflight_requests(
            &running.kind,
            DeliverRequest::Interrupt,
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
        let (command_request, prompt_request) = compact_first_requests(
            send.kind,
            super::steers_compact_command(receiver_kind),
            receiver,
        );
        preflight_requests(
            receiver_kind,
            command_request,
            prompt_request,
            crate::agents::plan_deliver,
        )?;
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

    pub(super) fn lookup_miss(&self) -> Option<LookupMiss> {
        match self.locate_receiver()? {
            Ok(Some(found)) if found.pane_id == self.pane.pane_id => None,
            Ok(Some(found)) => Some(LookupMiss::Elsewhere(found.pane_id)),
            Ok(None) => Some(LookupMiss::Nowhere),
            Err(err) => Some(LookupMiss::Unread(err.to_string())),
        }
    }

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
        if let Err(error) = self
            .store
            .withdraw_messages(&self.workspace.session_name, |message| {
                broken
                    .iter()
                    .find(|(id, _)| *id == message.message_id)
                    .map(|(_, reason)| reason.clone())
            })
        {
            tracing::warn!(
                %error,
                "deferring message: cannot withdraw messages with broken premises"
            );
            if let Err(release_error) = self.store.release_message_claims(
                batch,
                "deferred: cannot withdraw messages with broken premises",
                compacted,
                &self.workspace.session_name,
            ) {
                tracing::warn!(
                    error = %release_error,
                    "cannot release claimed messages after premise withdrawal failed"
                );
            }
            return Ok(Some(Vec::new()));
        }
        let batch_id = (held.len() > 1 && held[0].body == MessageBody::Prompt)
            .then(|| held[0].message_id.clone());
        for message in &mut held {
            message.batch_id = batch_id.clone();
        }
        Ok(Some(held))
    }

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
                let declared = crate::agents::plan_compact(kind, CompactRequest::Plain)
                    .recipe()
                    .map(|recipe| recipe.token);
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
                let request = submit_request(
                    head.body,
                    send.kind,
                    folded,
                    super::steers_compact_command(kind),
                    false,
                    receiver,
                );
                let submit_keys = super::resolve_submit_keys(kind, request, send.kind, receiver)?;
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
                let request =
                    submit_request(head.body, send.kind, false, false, slash_led, receiver);
                let submit_keys = super::resolve_submit_keys(kind, request, send.kind, receiver)?;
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
        send.pause_raw_typing(head.body);
        writer.press_keys(submit_keys)?;
        Ok(())
    }
}

enum Interrupted {
    NoKey,
    Pressed(InterruptConfirmation),
    Withheld { cause: &'static str, pressed: bool },
}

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

fn stop_took_hold(before: &AgentState, after: &AgentState) -> bool {
    (before.holds_open_turn() && !after.holds_open_turn())
        || after.turn_started_at != before.turn_started_at
}

fn row_under_lock(store: &Store, head: &MessageRecord) -> Result<Option<AgentState>> {
    let current = store.snapshot_with_context(|_, _| false)?;
    Ok(super::live_holder_row(store, head, current.agents.iter()))
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LookupMiss {
    Nowhere,
    Elsewhere(crate::ids::PaneId),
    Unread(String),
}

impl LookupMiss {
    fn release_reason(&self) -> &'static str {
        match self {
            Self::Nowhere | Self::Elsewhere(_) => {
                "pane write stopped: the receiver is not in the claim's pane"
            }
            Self::Unread(_) => "pane write stopped: the receiver's pane could not be read",
        }
    }
}

pub(crate) struct Pacer {
    interval: Duration,
    started: bool,
}

impl Pacer {
    pub(crate) fn from_env() -> Self {
        Self::new(message_interval_from_env())
    }

    fn new(interval: Duration) -> Self {
        Self {
            interval,
            started: false,
        }
    }

    pub(crate) fn tick(&mut self) {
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

fn compact_first_requests(
    delivery: DeliveryKind,
    steers_command: bool,
    receiver: Option<&AgentState>,
) -> (DeliverRequest, Option<DeliverRequest>) {
    let command = submit_request(
        MessageBody::Command,
        delivery,
        false,
        steers_command,
        false,
        receiver,
    );
    let prompts = (delivery != DeliveryKind::Boundary)
        .then(|| submit_request(MessageBody::Prompt, delivery, false, false, false, receiver));
    (command, prompts)
}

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
) -> DeliverRequest {
    match (body, delivery) {
        (MessageBody::Command, DeliveryKind::Steer)
            if (folded || steers_command) && receiver.is_some_and(AgentState::holds_open_turn) =>
        {
            DeliverRequest::SendNow
        }
        (MessageBody::Command, _) => DeliverRequest::SlashCommand,
        (MessageBody::Prompt, DeliveryKind::Boundary) if slash_led => DeliverRequest::SlashCommand,
        (MessageBody::Prompt, DeliveryKind::Boundary) => DeliverRequest::Queue,
        (MessageBody::Prompt, DeliveryKind::Steer | DeliveryKind::Interrupt) => {
            DeliverRequest::SendNow
        }
    }
}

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

pub(super) fn already_compacted_at(store: &Store, agent: &AgentState, used: u64) -> bool {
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
