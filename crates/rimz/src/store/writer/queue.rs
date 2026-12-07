//! Queue truth commits before terminal-history audit and event frames.
//! History append and retention failures never fail a queue commit.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;

use crate::agents::{AgentCardRef, AgentState, AgentStatus};
use crate::ids::{AgentKind, AgentSessionId, LaneName, MessageId};
use crate::store::event::{EventEnvelope, MessageEventMethod};
use crate::store::message::{
    AutoCompact, DeliveryGate, HarnessNotice, MAX_DELIVERY_ATTEMPTS, MessageBody, MessageRecord,
    MessageSender, MessageStatus, SoftCompactStep, TypingHold, TypingHoldReplay, claim_expired,
    delivery_batch_indices, fresh_boundary_blocker, sender_notice, steer_batch_indices,
};

use super::super::{Result, Store, ingress, message};
use super::Txn;
use super::UnresolvedMessage;

const PROVIDER_START_HOLD_WINDOWS: u32 = 10;

impl MessageRecord {
    fn requeue(&mut self, now: Timestamp, error: impl Into<String>) {
        self.status = MessageStatus::Queued;
        self.pane_id = None;
        self.batch_id = None;
        self.last_error = Some(error.into());
        self.updated_at = now;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub held_on_ingress: usize,
    pub requeued: usize,
    pub timed_out: usize,
    pub abandoned: usize,
    pub expired: usize,
}

/// What a deferred delivery does to the message's recorded blocker. The store applies the
/// instruction without reading the sentence: the caller owns what its own blocker says, so
/// `ClearOwn` only drops a value its recognizer claims and leaves another writer's diagnostic.
pub enum BlockerUpdate<'a> {
    Set(&'a str),
    ClearOwn(fn(&str) -> bool),
}

pub enum DeliveryAck<'a> {
    /// A turn started. `None` means the adapter reported no usable prompt text.
    TurnStarted {
        prompt: Option<&'a str>,
    },
    Compaction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryAckMatch {
    PromptCorrelated,
    OldestSentBatch,
}

/// One acknowledged batch inside a delivery confirmation commit.
///
/// For a prompt-correlated `TurnStarted` ack, `prompt_range` is the byte range in the submitted
/// prompt covered by this batch (from its leading residue through the end of the batch). For an
/// uncorrelated ack (`TurnStarted { prompt: None }` or `Compaction`), `prompt_range` is `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfirmedBatch {
    pub prompt_range: Option<std::ops::Range<usize>>,
    pub records: Vec<MessageRecord>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BoundaryClaim {
    Claimed(MessageRecord),
    Parked {
        message: MessageRecord,
        blocker: MessageId,
    },
}

/// Whether a queued follow-up starts a resume or joins its registration wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAttempt {
    Started,
    Joined,
}

fn same_submitted_batch(first: &MessageRecord, candidate: &MessageRecord) -> bool {
    if first.message_id == candidate.message_id {
        return true;
    }
    if let Some(batch_id) = first.batch_id.as_ref() {
        return candidate.batch_id.as_ref() == Some(batch_id);
    }
    first.last_sent_at.is_some()
        && candidate.batch_id.is_none()
        && candidate.last_sent_at == first.last_sent_at
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageEdit {
    pub text: Option<String>,
    pub gate: Option<DeliveryGate>,
    pub not_before: Option<Option<Timestamp>>,
    pub force: Option<bool>,
    pub auto_compact: Option<Option<AutoCompact>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliverySweepUpdate {
    pub message_id: MessageId,
    pub after_indices: Vec<usize>,
    pub when_indices: Vec<usize>,
    pub retry_after: Option<Timestamp>,
    pub archive_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeliveryFailureResult {
    pub head_sent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryFailureDisposition {
    Retry,
    Terminal,
}

impl MessageEdit {
    /// Apply requested deltas to a record. Setting `auto_compact` resets the
    /// compaction baseline so the new threshold is re-evaluated at delivery.
    pub fn apply(self, record: &mut MessageRecord) {
        if let Some(text) = self.text {
            record.text = text;
        }
        if let Some(gate) = self.gate {
            record.gate = gate;
        }
        if let Some(not_before) = self.not_before {
            record.not_before = not_before;
            if not_before.is_some() {
                record.typing_hold = None;
            }
        }
        if let Some(force) = self.force {
            record.force = force;
        }
        if let Some(auto_compact) = self.auto_compact {
            record.auto_compact = auto_compact;
            record.compacted_context_tokens = None;
        }
    }

    pub fn changed_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.text.is_some() {
            fields.push("text");
        }
        if self.gate.is_some() {
            fields.push("gate");
        }
        if self.not_before.is_some() {
            fields.push("schedule");
        }
        if self.force.is_some() {
            fields.push("force");
        }
        if self.auto_compact.is_some() {
            fields.push("smart_compact");
        }
        fields
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditOutcome {
    Edited(Box<MessageRecord>),
    NotOpen(MessageStatus),
    NotFound,
}

enum MessageUpdate {
    Keep,
    SilentRewrite,
    Rewrite {
        method: MessageEventMethod,
        reason: Option<String>,
    },
    Finalize {
        status: MessageStatus,
        reason: Option<String>,
    },
}

struct QueueTxn<'txn, 'paths> {
    txn: &'txn mut Txn<'paths>,
    /// Message-id order comes from `message::read_queue` and is restored by
    /// `message::write_queue` at the transaction boundary.
    live: Vec<MessageRecord>,
    history: Vec<MessageRecord>,
    undelivered: Vec<(MessageRecord, Option<String>, String)>,
    events: Vec<EventEnvelope>,
    live_changed: bool,
    /// The room session the commit's status changes were staged under.
    session_name: Option<String>,
}

impl<'txn, 'paths> QueueTxn<'txn, 'paths> {
    fn new(txn: &'txn mut Txn<'paths>) -> Result<Self> {
        let live = message::read_queue(&txn.paths.messages_dir)?;
        debug_assert!(
            live.windows(2)
                .all(|pair| pair[0].message_id.as_str() <= pair[1].message_id.as_str())
        );
        Ok(Self {
            txn,
            live,
            history: Vec::new(),
            undelivered: Vec::new(),
            events: Vec::new(),
            live_changed: false,
            session_name: None,
        })
    }

    fn live(&self) -> &[MessageRecord] {
        &self.live
    }

    fn get(&self, message_id: &MessageId) -> Option<MessageRecord> {
        self.live
            .iter()
            .find(|message| message.message_id == *message_id)
            .cloned()
    }

    fn upsert(&mut self, message: MessageRecord) {
        match self
            .live
            .iter_mut()
            .find(|existing| existing.message_id == message.message_id)
        {
            Some(existing) => *existing = message,
            None => self.live.push(message),
        }
        self.live_changed = true;
    }

    fn upsert_claimed(&mut self, message: &MessageRecord, now: Timestamp) -> MessageRecord {
        self.upsert(message.clone());
        // Upsert guarantees the id exists, and one index produces one claim.
        let index = self
            .live
            .iter()
            .position(|live| live.message_id == message.message_id)
            .expect("upserted record has a claim index");
        self.claim_indices(std::slice::from_ref(&index), now)
            .pop()
            .expect("one claim index returns one message")
    }

    fn at_tail(&self, message: &MessageRecord) -> MessageRecord {
        let mut queued = message.clone();
        queued.message_id = MessageId::new();
        if let Some(last) = self
            .live()
            .iter()
            .filter(|live| live.same_card(message.card_ref()))
            .max_by_key(|live| live.message_id.as_str())
            && queued.message_id.as_str() <= last.message_id.as_str()
        {
            queued.message_id = last.message_id.successor();
        }
        queued
    }

    fn stage_event(&mut self, event: EventEnvelope) {
        if self.session_name.is_none() {
            self.session_name = Some(event.session_name.clone());
        }
        self.events.push(event);
    }

    fn force_publish(&mut self) {
        self.txn.force_publish();
    }

    fn terminalize(
        &mut self,
        message: MessageRecord,
        status: MessageStatus,
        session_name: &str,
        reason: Option<&str>,
        now: Timestamp,
    ) -> MessageRecord {
        if let Some(index) = self
            .live
            .iter()
            .position(|live| live.message_id == message.message_id)
        {
            self.live.remove(index);
            self.live_changed = true;
        }
        self.close(message, status, session_name, reason, now)
    }

    fn close(
        &mut self,
        message: MessageRecord,
        status: MessageStatus,
        session_name: &str,
        reason: Option<&str>,
        now: Timestamp,
    ) -> MessageRecord {
        self.session_name = Some(session_name.to_owned());
        let message = normalize_terminal(message, status, now, reason);
        if message.wants_undelivered_notice() {
            self.undelivered.push((
                message.clone(),
                reason.map(ToOwned::to_owned),
                session_name.to_owned(),
            ));
        }
        let method = MessageEventMethod::for_terminal_status(status)
            .expect("terminal message statuses have an event method");
        self.history.push(message.clone());
        self.events.push(EventEnvelope::message_event(
            &message,
            session_name,
            method,
            reason,
        ));
        message
    }

    fn apply_all(
        &mut self,
        session_name: &str,
        now: Timestamp,
        mut update: impl FnMut(&mut MessageRecord) -> MessageUpdate,
    ) -> Vec<MessageRecord> {
        self.session_name = Some(session_name.to_owned());
        let mut updated = Vec::new();
        let mut live = Vec::with_capacity(self.live.len());
        for mut message in std::mem::take(&mut self.live) {
            match update(&mut message) {
                MessageUpdate::Keep => live.push(message),
                MessageUpdate::SilentRewrite => {
                    self.live_changed = true;
                    updated.push(message.clone());
                    live.push(message);
                }
                MessageUpdate::Rewrite { method, reason } => {
                    self.live_changed = true;
                    self.events.push(EventEnvelope::message_event(
                        &message,
                        session_name,
                        method,
                        reason.as_deref(),
                    ));
                    updated.push(message.clone());
                    live.push(message);
                }
                MessageUpdate::Finalize { status, reason } => {
                    self.live_changed = true;
                    updated.push(self.close(message, status, session_name, reason.as_deref(), now));
                }
            }
        }
        self.live = live;
        updated
    }

    fn finalize_matching(
        &mut self,
        status: MessageStatus,
        session_name: &str,
        reason: &str,
        mut select: impl FnMut(&MessageRecord) -> bool,
    ) -> Vec<MessageRecord> {
        debug_assert!(status.is_terminal());
        self.apply_all(session_name, Timestamp::now(), |message| {
            if !select(message) {
                return MessageUpdate::Keep;
            }
            MessageUpdate::Finalize {
                status,
                reason: Some(reason.to_owned()),
            }
        })
    }

    /// Withdraw every open "still queued" warning whose original is no longer waiting to be
    /// typed, closed or sent in this commit or before it: the original still waiting is the
    /// warning's subject.
    fn withdraw_outlived_warnings(&mut self, now: Timestamp) {
        let Some(session_name) = self.session_name.clone() else {
            return;
        };
        let waiting: BTreeSet<MessageId> = self
            .live
            .iter()
            .filter(|message| {
                matches!(
                    message.status,
                    MessageStatus::Queued | MessageStatus::Claimed
                )
            })
            .map(|message| message.message_id.clone())
            .collect();
        self.apply_all(&session_name, now, |message| {
            let eligible = message.status.is_open();
            let reason = message.outlived_original(|original| waiting.contains(original));
            withdraw_if(message, eligible, reason)
        });
    }

    /// Withdraw each continue owed past the stop whose compaction command timed out unconfirmed in
    /// this commit: the turn it was typed to end may never have stopped, so no later stop is
    /// RimZ's.
    fn withdraw_timed_out_debts(&mut self, now: Timestamp) {
        let timed_out: BTreeSet<MessageId> = self
            .history
            .iter()
            .filter(|message| {
                message.status == MessageStatus::TimedOut && message.body == MessageBody::Command
            })
            .map(|message| message.message_id.clone())
            .collect();
        let Some(session_name) = self.session_name.clone().filter(|_| !timed_out.is_empty()) else {
            return;
        };
        self.apply_all(&session_name, now, |message| {
            let reason = message
                .follows_command
                .as_ref()
                .filter(|command| message.past_stop && timed_out.contains(*command))
                .map(|command| format!("compaction {command} timed out unconfirmed"));
            withdraw_if(message, message.status.is_open(), reason)
        });
    }

    fn claim_indices(&mut self, indices: &[usize], now: Timestamp) -> Vec<MessageRecord> {
        let mut claimed = Vec::with_capacity(indices.len());
        for index in indices {
            let message = &mut self.live[*index];
            message.status = MessageStatus::Claimed;
            message.attempts = message.attempts.saturating_add(1);
            message.last_attempt_at = Some(now);
            message.last_error = None;
            message.retry_after = None;
            message.updated_at = now;
            claimed.push(message.clone());
        }
        self.live_changed |= !claimed.is_empty();
        claimed
    }

    fn finish(mut self, store: &Store) -> Result<()> {
        if self.live_changed {
            self.withdraw_timed_out_debts(Timestamp::now());
            self.withdraw_outlived_warnings(Timestamp::now());
        }
        if self.live_changed {
            message::write_queue(&self.txn.paths.messages_dir, &self.live)?;
            store.refresh_message_wake(&self.live, Timestamp::now());
        }
        if let Err(error) =
            message::append_history_many(&self.txn.paths.message_history_dir, &self.history)
        {
            tracing::warn!(%error, "cannot append terminal message history");
        }
        for event in &self.events {
            self.txn.append(event)?;
        }
        Ok(())
    }
}

fn normalize_terminal(
    mut message: MessageRecord,
    status: MessageStatus,
    now: Timestamp,
    reason: Option<&str>,
) -> MessageRecord {
    debug_assert!(status.is_terminal());
    message.status = status;
    message.updated_at = now;
    if (matches!(status, MessageStatus::Archived | MessageStatus::Expired)
        || (status == MessageStatus::Canceled && message.idle_since.is_some()))
        && let Some(reason) = reason
    {
        message.last_error = Some(reason.to_owned());
    }
    if status == MessageStatus::Delivered {
        message.delivered_at = Some(now);
        message.last_error = None;
    }
    message
}

/// Withdraw `message` when `eligible` and a premise broke, as `Canceled` with the broken premise
/// kept as its reason.
fn withdraw_if(
    message: &mut MessageRecord,
    eligible: bool,
    broken: Option<String>,
) -> MessageUpdate {
    let Some(reason) = broken.filter(|_| eligible) else {
        return MessageUpdate::Keep;
    };
    message.last_error = Some(reason.clone());
    message.withdrawn = true;
    MessageUpdate::Finalize {
        status: MessageStatus::Canceled,
        reason: Some(reason),
    }
}

/// The record a sender was handed holds the live record when the ids match, the live record is
/// `Claimed`, and the claim stamp (`attempts`, `last_attempt_at`) is equal. Every attempt holds a
/// claim, including a fresh send. Retry and release clear the stamp, so an unclaimed record is held
/// by nobody.
///
/// Giving up (retry, error, release) needs the hold, so one sender cannot end another's attempt.
/// Recording a landed write needs none, because the text is already in the pane. A terminal record
/// stays terminal: a write that lands after a cancel, clear, or archive finds no live record and
/// creates none.
fn holds(held: &MessageRecord, live: &MessageRecord) -> bool {
    held.message_id == live.message_id
        && live.status == MessageStatus::Claimed
        && held.attempts == live.attempts
        && held.last_attempt_at == live.last_attempt_at
}

fn fail_delivery(
    message: &mut MessageRecord,
    disposition: DeliveryFailureDisposition,
    error: &str,
    now: Timestamp,
) -> MessageUpdate {
    message.requeue(now, error);
    if disposition == DeliveryFailureDisposition::Retry {
        message.last_attempt_at = None;
    }
    if disposition == DeliveryFailureDisposition::Terminal {
        MessageUpdate::Finalize {
            status: MessageStatus::Errored,
            reason: Some(error.to_owned()),
        }
    } else if message.attempts >= MAX_DELIVERY_ATTEMPTS {
        MessageUpdate::Finalize {
            status: MessageStatus::Abandoned,
            reason: Some(error.to_owned()),
        }
    } else {
        MessageUpdate::SilentRewrite
    }
}

fn apply_sweep_update(
    message: &mut MessageRecord,
    update: &DeliverySweepUpdate,
    now: Timestamp,
) -> MessageUpdate {
    if let Some(reason) = update.archive_reason.as_ref() {
        return MessageUpdate::Finalize {
            status: MessageStatus::Archived,
            reason: Some(reason.clone()),
        };
    }
    let after = stamp_after_conditions(message, &update.after_indices, now);
    let when = stamp_when_conditions(message, &update.when_indices, now);
    let retry_changed = update.retry_after.is_some() && message.retry_after != update.retry_after;
    if retry_changed {
        message.retry_after = update.retry_after;
    }
    if after.is_empty() && when.is_empty() {
        return if retry_changed {
            MessageUpdate::SilentRewrite
        } else {
            MessageUpdate::Keep
        };
    }
    message.updated_at = now;
    MessageUpdate::Rewrite {
        method: if when.is_empty() {
            MessageEventMethod::AfterMet
        } else {
            MessageEventMethod::WhenMet
        },
        reason: Some(condition_stamp_reason(&after, &when)),
    }
}

fn stamp_after_conditions(
    message: &mut MessageRecord,
    indices: &[usize],
    now: Timestamp,
) -> Vec<String> {
    indices
        .iter()
        .filter_map(|index| {
            let condition = message.after.get_mut(*index)?;
            if condition.met_at.is_some() {
                return None;
            }
            condition.met_at = Some(now);
            Some(condition.address.clone())
        })
        .collect()
}

fn stamp_when_conditions(
    message: &mut MessageRecord,
    indices: &[usize],
    now: Timestamp,
) -> Vec<String> {
    indices
        .iter()
        .filter_map(|index| {
            let condition = message.when.get_mut(*index)?;
            if condition.met_at.is_some() {
                return None;
            }
            condition.met_at = Some(now);
            Some(format!(
                "{} {} {}",
                condition.address,
                condition.status.as_str(),
                crate::store::message::format_dwell(condition.dwell_secs)
            ))
        })
        .collect()
}

fn condition_stamp_reason(after: &[String], when: &[String]) -> String {
    [
        (!after.is_empty()).then(|| format!("{} finished", after.join(", "))),
        (!when.is_empty()).then(|| format!("{} reached", when.join(", "))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("; ")
}

impl Store {
    /// Rearm the delivery sweep after the clock passes a queued record's schedule floor.
    ///
    /// Only the sweep needs this clock-only refresh; queue commits refresh their own writes. Reads
    /// and refreshes hold the workspace lock (or the open hook transaction's lock). Failures warn
    /// without changing queue truth.
    pub fn rearm_message_wake(&self, now: Timestamp) {
        if let Err(error) = self.commit(|txn| {
            let messages = message::read_queue(&txn.paths.messages_dir)?;
            self.refresh_message_wake(&messages, now);
            Ok(())
        }) {
            tracing::warn!(
                %error,
                "cannot refresh the message wake stamp; the elder sweep may run late"
            );
        }
    }

    fn commit_queue<T>(&self, f: impl FnOnce(&mut QueueTxn<'_, '_>) -> Result<T>) -> Result<T> {
        self.commit(|txn| {
            let mut queue = QueueTxn::new(txn)?;
            let result = f(&mut queue)?;
            if !queue.undelivered.is_empty() {
                let agents = self.snapshot()?.agents;
                for (record, reason, session_name) in std::mem::take(&mut queue.undelivered) {
                    let Some(sender) = sender_notice::resolve_sender(&record.sender, &agents)
                    else {
                        continue;
                    };
                    let notice = sender_notice::compose(
                        self.inner.paths.workspace_id.clone(),
                        sender,
                        HarnessNotice::MessageUndelivered,
                        sender_notice::undelivered(&record, reason.as_deref()),
                        crate::store::message::Premise::NONE,
                    );
                    queue.stage_event(EventEnvelope::message_event(
                        &notice,
                        session_name,
                        MessageEventMethod::Queued,
                        None,
                    ));
                    queue.upsert(notice);
                }
            }
            queue.finish(self)?;
            Ok(result)
        })
    }

    pub fn list_messages(&self) -> Result<Vec<MessageRecord>> {
        Ok(message::read_queue(&self.inner.paths.messages_dir)?)
    }

    pub fn message_claims_held(&self, held: &[MessageRecord]) -> Result<bool> {
        let live = self.list_messages()?;
        Ok(held
            .iter()
            .all(|claim| live.iter().any(|message| holds(claim, message))))
    }

    /// The newest 500 history rows. Whether one message is on record is asked of
    /// [`message::read_status`], which reads the queue and every retained history bucket.
    pub fn list_message_history(&self) -> Result<Vec<MessageRecord>> {
        Ok(message::list_history(
            &self.inner.paths.message_history_dir,
        )?)
    }

    /// The live queue and the terminal history as one view: every terminal transition moves a
    /// record from the first to the second under the workspace lock, so reading both under it
    /// finds such a record in exactly one (unless its best-effort history append failed).
    pub fn list_messages_and_history(&self) -> Result<(Vec<MessageRecord>, Vec<MessageRecord>)> {
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&self.inner.paths.workspace_lock)?;
        Ok((self.list_messages()?, self.list_message_history()?))
    }

    pub fn list_pending_messages(&self) -> Result<Vec<MessageRecord>> {
        Ok(message::list_pending(&self.inner.paths.messages_dir)?)
    }

    #[must_use = "durability barrier; check the result"]
    pub fn queue_message(&self, message: &MessageRecord, session_name: &str) -> Result<()> {
        let event =
            EventEnvelope::message_event(message, session_name, MessageEventMethod::Queued, None);
        self.commit_queue(|queue| {
            queue.upsert(message.clone());
            queue.stage_event(event);
            Ok(())
        })
    }

    /// Record `message` as `Sent` with no pane write, for a prompt its provider takes on its own
    /// command line: written before the provider spawns, it is in flight when the provider
    /// submits it, so that submit confirms it. Left unconfirmed, reconciliation times it out
    /// rather than typing it (`MessageRecord::on_argv`). The record skips the ordered check, so a
    /// caller first rules on each verdict the queued path would reach for the text (the model hold,
    /// the command keys a slash-led text is typed with), queueing the message where one would hold
    /// it or change its keys (`cli/agents_cmd/exec.rs::record_resume_continue`).
    #[must_use = "durability barrier; check the result"]
    pub fn record_argv_prompt(&self, message: &MessageRecord, session_name: &str) -> Result<()> {
        let now = Timestamp::now();
        let mut message = message.clone();
        message.status = MessageStatus::Sent;
        message.on_argv = true;
        message.attempts = 1;
        message.last_attempt_at = Some(now);
        message.last_sent_at = Some(now);
        message.updated_at = now;
        let queued = EventEnvelope::message_event(
            &MessageRecord {
                status: MessageStatus::Queued,
                ..message.clone()
            },
            session_name,
            MessageEventMethod::Queued,
            None,
        );
        let sent =
            EventEnvelope::message_event(&message, session_name, MessageEventMethod::Sent, None);
        self.commit_queue(|queue| {
            queue.upsert(message);
            queue.stage_event(queued);
            queue.stage_event(sent);
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn queue_message_once(&self, message: &MessageRecord, session_name: &str) -> Result<()> {
        self.commit_queue(|queue| {
            if message::retained_status(
                &self.inner.paths.messages_dir,
                &self.inner.paths.message_history_dir,
                &message.message_id,
            )?
            .is_some()
            {
                return Ok(());
            }
            queue.upsert(message.clone());
            queue.stage_event(EventEnvelope::message_event(
                message,
                session_name,
                MessageEventMethod::Queued,
                None,
            ));
            Ok(())
        })
    }

    /// Carry the queued FIFO across a provider's explicit compaction edge under
    /// the lifecycle writer's existing workspace lock.
    pub(super) fn rebind_queued_messages(
        &self,
        txn: &mut Txn<'_>,
        predecessor: &AgentState,
        successor: &AgentSessionId,
        session_name: &str,
    ) -> Result<()> {
        let mut queue = QueueTxn::new(txn)?;
        let now = Timestamp::now();
        queue.apply_all(session_name, now, |message| {
            if message.status != MessageStatus::Queued || !message.same_agent_card(predecessor) {
                return MessageUpdate::Keep;
            }
            message.agent_id = successor.clone();
            message.agent_name = None;
            message.updated_at = now;
            MessageUpdate::Rewrite {
                method: MessageEventMethod::Edited,
                reason: Some("compaction continuation changed session".to_owned()),
            }
        });
        queue.finish(self)
    }

    /// Queue a resume follow-up and return its stored record and attempt outcome; a live card
    /// returns `None` without writing.
    #[must_use = "durability barrier; check the result"]
    pub fn queue_resuming_message(
        &self,
        message: &MessageRecord,
        session_name: &str,
    ) -> Result<Option<(MessageRecord, ResumeAttempt)>> {
        self.queue_resuming_message_with(message, session_name, Timestamp::now)
    }

    fn queue_resuming_message_with(
        &self,
        message: &MessageRecord,
        session_name: &str,
        clock: impl FnOnce() -> Timestamp,
    ) -> Result<Option<(MessageRecord, ResumeAttempt)>> {
        self.commit_queue(|queue| {
            let agents = self.snapshot()?.agents;
            if agents
                .iter()
                .any(|agent| agent.ended_at.is_none() && message.same_agent_card(agent))
            {
                return Ok(None);
            }
            let now = clock();
            let deadline = queue
                .live()
                .iter()
                .filter(|waiting| {
                    waiting.same_card(message.card_ref()) && waiting.awaiting_registration(&agents)
                })
                .filter_map(|waiting| waiting.register_by.filter(|deadline| now < *deadline))
                .min();
            let mut stored = message.clone();
            let attempt = if let Some(deadline) = deadline {
                stored.register_by = Some(deadline);
                ResumeAttempt::Joined
            } else {
                ResumeAttempt::Started
            };
            queue.upsert(stored.clone());
            queue.stage_event(EventEnvelope::message_event(
                &stored,
                session_name,
                MessageEventMethod::Queued,
                None,
            ));
            Ok(Some((stored, attempt)))
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn queue_still_queued_notice(
        &self,
        stalled: &MessageId,
        notice: &MessageRecord,
        session_name: &str,
    ) -> Result<bool> {
        self.commit_queue(|queue| {
            let now = Timestamp::now();
            let stamped = queue.apply_all(session_name, now, |record| {
                if &record.message_id != stalled
                    || record.status != MessageStatus::Queued
                    || record.queued_notice_at.is_some()
                {
                    return MessageUpdate::Keep;
                }
                record.queued_notice_at = Some(now);
                MessageUpdate::SilentRewrite
            });
            if stamped.is_empty() {
                return Ok(false);
            }
            queue.upsert(notice.clone());
            queue.stage_event(EventEnvelope::message_event(
                notice,
                session_name,
                MessageEventMethod::Queued,
                None,
            ));
            Ok(true)
        })
    }

    /// Stamps `announced_at` on each record that announces to `card` at the
    /// commit's instant (`MessageRecord::announces_to`) and was never
    /// announced, and returns every such record announced at or after
    /// `since`. A second wait of the same caller finds them stamped and
    /// rewrites nothing; the stamp changes no `updated_at` and logs no event.
    #[must_use = "durability barrier; check the result"]
    pub fn queue_announced(
        &self,
        card: &crate::agents::AgentState,
        since: Timestamp,
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        self.commit_queue(|queue| {
            let now = Timestamp::now();
            let mut announced = Vec::new();
            queue.apply_all(session_name, now, |record| {
                if !record.announces_to(card, now) {
                    return MessageUpdate::Keep;
                }
                let update = if record.announced_at.is_none() {
                    record.announced_at = Some(now);
                    MessageUpdate::SilentRewrite
                } else {
                    MessageUpdate::Keep
                };
                if record.announced_at.is_some_and(|at| at >= since) {
                    announced.push(record.clone());
                }
                update
            });
            Ok(announced)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn queue_claimed_message(
        &self,
        message: &MessageRecord,
        session_name: &str,
        now: Timestamp,
    ) -> Result<MessageRecord> {
        let event =
            EventEnvelope::message_event(message, session_name, MessageEventMethod::Queued, None);
        self.commit_queue(|queue| {
            let claimed = queue.upsert_claimed(message, now);
            queue.stage_event(event);
            Ok(claimed)
        })
    }

    /// Queue `message` and `tail` in one commit, `tail` at its card's FIFO tail behind
    /// `message` with its ID assigned there; the queued `tail`.
    #[must_use = "durability barrier; check the result"]
    pub fn queue_message_with_tail(
        &self,
        message: &MessageRecord,
        tail: &MessageRecord,
        session_name: &str,
    ) -> Result<MessageRecord> {
        self.commit_queue(|queue| {
            queue.upsert(message.clone());
            queue.stage_event(EventEnvelope::message_event(
                message,
                session_name,
                MessageEventMethod::Queued,
                None,
            ));
            let queued = queue.at_tail(tail);
            queue.upsert(queued.clone());
            queue.stage_event(EventEnvelope::message_event(
                &queued,
                session_name,
                MessageEventMethod::Queued,
                None,
            ));
            Ok(queued)
        })
    }

    /// Join the compaction command `command_id` in one commit that confirms it is still
    /// `Queued`: queue `tail` at its card's FIFO tail behind it, with its ID assigned there,
    /// unless a live record already follows the command. A `tail` owed past the stop
    /// (`MessageRecord::past_stop`) replaces a follower that is not, which ends `Canceled`.
    /// `None` when the command is no longer `Queued`, else whether a record follows it and the
    /// follower the tail replaced.
    #[must_use = "durability barrier; check the result"]
    pub fn join_queued_command(
        &self,
        command_id: &MessageId,
        tail: Option<&MessageRecord>,
        session_name: &str,
    ) -> Result<Option<(bool, Option<MessageRecord>)>> {
        self.commit_queue(|queue| {
            if !queue
                .live()
                .iter()
                .any(|live| live.message_id == *command_id && live.status == MessageStatus::Queued)
            {
                return Ok(None);
            }
            let mut replaced = None;
            if let Some(follower) = queue
                .live()
                .iter()
                .find(|live| live.follows_command.as_ref() == Some(command_id))
            {
                if follower.past_stop || !tail.is_some_and(|tail| tail.past_stop) {
                    return Ok(Some((true, None)));
                }
                replaced = Some(queue.terminalize(
                    follower.clone(),
                    MessageStatus::Canceled,
                    session_name,
                    Some("replaced by a continue owed past the stop that ends the turn now"),
                    Timestamp::now(),
                ));
            }
            let Some(tail) = tail else {
                return Ok(Some((false, None)));
            };
            let queued = queue.at_tail(tail);
            queue.stage_event(EventEnvelope::message_event(
                &queued,
                session_name,
                MessageEventMethod::Queued,
                None,
            ));
            queue.upsert(queued);
            Ok(Some((true, replaced)))
        })
    }

    /// Leave the compaction command `command_id`, still `Queued` after a hard attempt that did
    /// not type it, to wait for the turn boundary, in one commit: no live replay; unless
    /// `stopped` (the attempt pressed the kind's stop key, so that stop is RimZ's and the
    /// command types at the boundary it made), each continue behind it owed past the stop
    /// withdrawn, so no stop is read as RimZ's; and `restore`, the continue owed before the
    /// request, queued behind it again. `false` when the command no longer waits to be typed.
    #[must_use = "durability barrier; check the result"]
    pub fn soften_untyped_command(
        &self,
        command_id: &MessageId,
        stopped: bool,
        restore: Option<&MessageRecord>,
        session_name: &str,
    ) -> Result<bool> {
        self.commit_queue(|queue| {
            let Some(mut command) = queue.get(command_id).filter(|command| {
                matches!(
                    command.status,
                    MessageStatus::Queued | MessageStatus::Claimed
                )
            }) else {
                return Ok(false);
            };
            let now = Timestamp::now();
            if let Some(hold) = command.typing_hold.filter(|hold| hold.replay.is_some()) {
                command.typing_hold = Some(TypingHold {
                    replay: None,
                    force: false,
                    ..hold
                });
                command.updated_at = now;
                let event = EventEnvelope::message_event(
                    &command,
                    session_name,
                    MessageEventMethod::Queued,
                    Some("not typed at once; waits for the turn boundary"),
                );
                queue.upsert(command);
                queue.stage_event(event);
            }
            let reason = format!("compaction {command_id} was not typed at once");
            queue.apply_all(session_name, now, |live| {
                let owed_past_stop =
                    !stopped && live.past_stop && live.follows_command.as_ref() == Some(command_id);
                withdraw_if(
                    live,
                    live.status.is_open() && owed_past_stop,
                    Some(reason.clone()),
                )
            });
            if let Some(restore) = restore {
                let queued = queue.at_tail(restore);
                queue.stage_event(EventEnvelope::message_event(
                    &queued,
                    session_name,
                    MessageEventMethod::Queued,
                    None,
                ));
                queue.upsert(queued);
            }
            Ok(true)
        })
    }

    /// Record that RimZ pressed the receiver's interrupt key for the open record `message_id`
    /// (`MessageRecord::key_pressed`) and retire any premises that end at that key
    /// (`MessageRecord::retire_premises_at_key`).
    #[must_use = "durability barrier; check the result"]
    pub(crate) fn retire_premises_at_key(&self, message_id: &MessageId) -> Result<()> {
        self.commit_queue(|queue| {
            let Some(mut message) = queue
                .get(message_id)
                .filter(|message| message.status.is_open())
            else {
                return Ok(());
            };
            let retired = message.retire_premises_at_key();
            if retired || !message.key_pressed {
                message.key_pressed = true;
                message.updated_at = Timestamp::now();
                queue.upsert(message);
            }
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn queue_boundary_message(
        &self,
        message: &MessageRecord,
        session_name: &str,
        now: Timestamp,
    ) -> Result<BoundaryClaim> {
        self.commit_queue(|queue| {
            let blocker = fresh_boundary_blocker(
                queue
                    .live()
                    .iter()
                    .filter(|live| live.message_id != message.message_id),
                message.card_ref(),
                now,
            )
            .map(|blocker| blocker.message_id.clone());
            let mut queued = queue.at_tail(message);
            if blocker.is_some() {
                // The pane was read for this claim; parked, the record waits for the card.
                queued.pane_id = None;
            }
            let event = EventEnvelope::message_event(
                &queued,
                session_name,
                MessageEventMethod::Queued,
                None,
            );
            queue
                .live
                .retain(|live| live.message_id != message.message_id);
            let outcome = match blocker {
                Some(blocker) => {
                    queue.upsert(queued.clone());
                    BoundaryClaim::Parked {
                        message: queued,
                        blocker,
                    }
                }
                None => BoundaryClaim::Claimed(queue.upsert_claimed(&queued, now)),
            };
            queue.stage_event(event);
            Ok(outcome)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn apply_delivery_sweep(
        &self,
        updates: &[DeliverySweepUpdate],
        now: Timestamp,
        session_name: &str,
    ) -> Result<()> {
        self.commit_queue(|queue| {
            let updates = updates
                .iter()
                .map(|update| (update.message_id.as_str(), update))
                .collect::<std::collections::BTreeMap<_, _>>();
            queue.apply_all(session_name, now, |message| {
                if message.status != MessageStatus::Queued {
                    return MessageUpdate::Keep;
                }
                let Some(update) = updates.get(message.message_id.as_str()) else {
                    return MessageUpdate::Keep;
                };
                apply_sweep_update(message, update, now)
            });
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn edit_message(
        &self,
        message_id: &MessageId,
        edit: MessageEdit,
        session_name: &str,
    ) -> Result<EditOutcome> {
        self.commit_queue(|queue| {
            let mut message = match queue.get(message_id) {
                Some(message) => message,
                None => {
                    return Ok(message::list_history(&queue.txn.paths.message_history_dir)?
                        .into_iter()
                        .find(|message| message.message_id == *message_id)
                        .map_or(EditOutcome::NotFound, |message| {
                            EditOutcome::NotOpen(message.status)
                        }));
                }
            };
            if message.status != MessageStatus::Queued {
                return Ok(EditOutcome::NotOpen(message.status));
            }
            let fields = edit.changed_fields();
            edit.apply(&mut message);
            message.retry_after = None;
            message.updated_at = Timestamp::now();
            queue.upsert(message.clone());
            let reason = fields.join(", ");
            let event = EventEnvelope::message_event(
                &message,
                session_name,
                MessageEventMethod::Edited,
                Some(&reason),
            );
            queue.stage_event(event);
            Ok(EditOutcome::Edited(Box::new(message)))
        })
    }

    /// Marks live `Queued`, `Claimed`, or `Sent` records `Sent`. A record that is not live is
    /// skipped and absent from the result. A command keeps the text the supplied copy says was
    /// typed.
    #[must_use = "durability barrier; check the result"]
    pub fn record_sent_batch(
        &self,
        messages: &[MessageRecord],
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        self.commit_queue(|queue| {
            let now = Timestamp::now();
            let mut sent = Vec::with_capacity(messages.len());
            for supplied in messages {
                let Some(mut message) = queue.get(&supplied.message_id).filter(|existing| {
                    matches!(
                        existing.status,
                        MessageStatus::Queued | MessageStatus::Claimed | MessageStatus::Sent
                    )
                }) else {
                    continue;
                };
                message.pane_id = supplied.pane_id.clone();
                message.batch_id = supplied.batch_id.clone();
                if message.body == MessageBody::Command || message.follows_command.is_some() {
                    message.text.clone_from(&supplied.text);
                }
                message.sent_epoch = supplied.sent_epoch;
                message.status = MessageStatus::Sent;
                message.last_sent_at = Some(now);
                message.updated_at = now;
                message.last_error = None;
                message.typing_hold = None;
                queue.upsert(message.clone());
                queue.stage_event(EventEnvelope::message_event(
                    &message,
                    session_name,
                    MessageEventMethod::Sent,
                    None,
                ));
                sent.push(message);
            }
            Ok(sent)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn claim_delivery_batch(
        &self,
        message_id: &MessageId,
        status: AgentStatus,
        now: Timestamp,
    ) -> Result<Option<Vec<MessageRecord>>> {
        let Some(mut claimed) = self.commit_queue(|queue| {
            let Some(indices) = delivery_batch_indices(queue.live(), message_id, status, now)
            else {
                return Ok(None);
            };
            Ok(Some(queue.claim_indices(&indices, now)))
        })?
        else {
            return Ok(None);
        };
        if claimed.len() > 1 && claimed[0].body == MessageBody::Prompt {
            let batch_id = claimed[0].message_id.clone();
            for message in &mut claimed {
                message.batch_id = Some(batch_id.clone());
            }
        }
        Ok(Some(claimed))
    }

    /// Claims as [`Self::claim_message_for_steer`], pairing a compaction command with its
    /// queued continue tail on [`crate::agents::CompactContinuation::InlineNextPrompt`] kinds.
    /// When `spend_force` is set, clears the stored records' `force` so only this attempt has it
    /// while the returned copies keep it.
    #[must_use = "durability barrier; check the result"]
    pub(crate) fn claim_steer_batch(
        &self,
        message_id: &MessageId,
        now: Timestamp,
        spend_force: bool,
    ) -> Result<Option<Vec<MessageRecord>>> {
        self.claim_message(message_id, now, spend_force, true)
    }

    #[must_use = "durability barrier; check the result"]
    pub fn claim_message_for_steer(
        &self,
        message_id: &MessageId,
        now: Timestamp,
    ) -> Result<Option<MessageRecord>> {
        Ok(self
            .claim_message(message_id, now, false, false)?
            .and_then(|mut claimed| claimed.pop()))
    }

    fn claim_message(
        &self,
        message_id: &MessageId,
        now: Timestamp,
        spend_force: bool,
        pair_tail: bool,
    ) -> Result<Option<Vec<MessageRecord>>> {
        self.commit_queue(|queue| {
            let indices = if pair_tail {
                steer_batch_indices(queue.live(), message_id, now)
            } else {
                queue
                    .live()
                    .iter()
                    .position(|message| {
                        message.message_id == *message_id && message.status == MessageStatus::Queued
                    })
                    .filter(|&index| claim_expired(queue.live()[index].last_attempt_at, now))
                    .map(|index| vec![index])
            };
            let Some(indices) = indices else {
                return Ok(None);
            };
            let claimed = queue.claim_indices(&indices, now);
            if spend_force {
                for &index in &indices {
                    queue.live[index].force = false;
                }
            }
            Ok(Some(claimed))
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn release_message_claims(
        &self,
        held: &[MessageRecord],
        note: &str,
        compacted: bool,
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        self.commit_queue(|queue| {
            let now = Timestamp::now();
            let updated = queue.apply_all(session_name, now, |message| {
                if !held.iter().any(|claim| holds(claim, message)) {
                    return MessageUpdate::Keep;
                }
                message.attempts = message.attempts.saturating_sub(1);
                message.last_attempt_at = None;
                message.retry_after = None;
                // A compact command that already fired must not fire again in
                // the fresh window; one that never fired keeps its intent.
                if compacted {
                    message.auto_compact = None;
                }
                message.requeue(now, note);
                MessageUpdate::Rewrite {
                    method: MessageEventMethod::Queued,
                    reason: Some(note.to_owned()),
                }
            });
            Ok(updated)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub(crate) fn hold_message_claims(
        &self,
        held: &[MessageRecord],
        typing_hold: TypingHold,
        compacted: bool,
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        self.commit_queue(|queue| {
            let now = Timestamp::now();
            let note = format!(
                "someone is using the receiver's pane; retry at {}",
                typing_hold.until
            );
            Ok(queue.apply_all(session_name, now, |message| {
                if !held.iter().any(|claim| holds(claim, message)) {
                    return MessageUpdate::Keep;
                }
                message.requeue(now, &note);
                message.attempts = message.attempts.saturating_sub(1);
                message.last_attempt_at = None;
                message.retry_after = Some(typing_hold.until);
                message.typing_hold = Some(message.typing_hold.map_or(typing_hold, |previous| {
                    typing_hold.with_replay(previous.replay, previous.force)
                }));
                if compacted {
                    message.auto_compact = None;
                }
                MessageUpdate::Rewrite {
                    method: MessageEventMethod::Queued,
                    reason: Some(note.clone()),
                }
            }))
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub(crate) fn record_typing_hold_replay(
        &self,
        message_id: &MessageId,
        replay: TypingHoldReplay,
        force: bool,
        session_name: &str,
    ) -> Result<()> {
        self.commit_queue(|queue| {
            let Some(mut message) = queue
                .get(message_id)
                .filter(|message| message.status == MessageStatus::Queued)
            else {
                return Ok(());
            };
            let Some(hold) = message.typing_hold else {
                return Ok(());
            };
            let replayed = hold.with_replay(Some(replay), force);
            if replayed == hold {
                return Ok(());
            }
            message.typing_hold = Some(replayed);
            message.updated_at = Timestamp::now();
            let event = EventEnvelope::message_event(
                &message,
                session_name,
                MessageEventMethod::Queued,
                Some("live delivery requested while someone is using the receiver's pane"),
            );
            queue.upsert(message);
            queue.stage_event(event);
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub(crate) fn defer_message_wake(
        &self,
        message_id: &MessageId,
        until: Timestamp,
        blocker: BlockerUpdate<'_>,
    ) -> Result<()> {
        self.commit_queue(|queue| {
            let mut message = match queue.get(message_id) {
                Some(message) if message.status == MessageStatus::Queued => message,
                Some(_) | None => return Ok(()),
            };
            message.retry_after = Some(until);
            match blocker {
                BlockerUpdate::Set(blocker) => message.last_error = Some(blocker.to_owned()),
                BlockerUpdate::ClearOwn(recognizes) => {
                    if message.last_error.as_deref().is_some_and(recognizes) {
                        message.last_error = None;
                    }
                }
            }
            queue.upsert(message);
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn confirm_delivered_for_card(
        &self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        agent_name: Option<&str>,
        ack: DeliveryAck<'_>,
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        let card = AgentCardRef::new(kind, agent_id, agent_name);
        Ok(self
            .confirm_delivered_for_card_with(card, ack, None, 0, session_name, |_, _| {})?
            .into_iter()
            .flat_map(|batch| batch.records)
            .collect())
    }

    /// Observe the exact selection under the workspace lock, before the queue write. The callback
    /// must not acquire that lock again; enrichment errors belong to the caller and must not fail
    /// acknowledgment.
    ///
    /// A prompt-carrying `TurnStarted` ack walks the prompt from the front and selects every
    /// aligned in-flight prompt batch in one transaction before premise withdrawal runs, returning
    /// each batch paired with the byte slice of `prompt` it covered as [`ConfirmedBatch`] so
    /// callers can classify submitted text per batch without re-running queue commits. `row` is
    /// the card's row as folded after the observation this acknowledges. In the same transaction,
    /// after acknowledgement selection, every queued record of the card that selection left whose
    /// row premise `row` shows broken is withdrawn.
    /// `acked_epoch` is the epoch of the row the ack came from. The uncorrelated selection
    /// skips a record written into a lower epoch's session, which a swap replaced.
    #[must_use = "durability barrier; check the result"]
    pub fn confirm_delivered_for_card_with(
        &self,
        card: AgentCardRef<'_>,
        ack: DeliveryAck<'_>,
        row: Option<&AgentState>,
        acked_epoch: u32,
        session_name: &str,
        before_commit: impl FnOnce(&[MessageRecord], DeliveryAckMatch),
    ) -> Result<Vec<ConfirmedBatch>> {
        self.commit_queue(|queue| {
            let now = Timestamp::now();
            let oldest_sent_batch = |body| {
                let pool = queue.live().iter().filter(|message| {
                    message.status == MessageStatus::Sent
                        && message.body == body
                        && message.same_card(card)
                        && message.sent_epoch.is_none_or(|epoch| epoch >= acked_epoch)
                });
                let Some(oldest) = pool
                    .clone()
                    .find(|first| {
                        body != MessageBody::Prompt
                            || pool.clone().any(|message| {
                                !message.sent_hold_expired(now)
                                    && (message.message_id == first.message_id
                                        || (first.batch_id.is_some()
                                            && message.batch_id == first.batch_id))
                            })
                    })
                    .or_else(|| pool.clone().next())
                else {
                    return Vec::new();
                };
                pool.filter(|message| {
                    message.message_id == oldest.message_id
                        || (oldest.batch_id.is_some() && message.batch_id == oldest.batch_id)
                })
                .map(|message| message.message_id.as_str().to_owned())
                .collect::<Vec<_>>()
            };
            let mut selected_reasons: BTreeMap<String, Option<String>> = BTreeMap::new();
            let mut selected_batches: Vec<(Option<std::ops::Range<usize>>, Vec<String>)> =
                Vec::new();
            let selection_match = match ack {
                DeliveryAck::TurnStarted {
                    prompt: Some(prompt),
                } if !prompt.trim().is_empty() => {
                    let confirmable = queue
                        .live()
                        .iter()
                        .filter(|message| {
                            message.body == MessageBody::Prompt
                                && message.same_card(card)
                                && message.in_flight()
                        })
                        .collect::<Vec<_>>();
                    let mut cursor = prompt.len() - prompt.trim_start().len();
                    let trimmed_end = prompt.trim_end().len();
                    while cursor < trimmed_end {
                        let rest = &prompt[cursor..trimmed_end];
                        let mut matched_end = None;
                        for first in &confirmable {
                            if selected_reasons.contains_key(first.message_id.as_str()) {
                                continue;
                            }
                            let batch = confirmable
                                .iter()
                                .copied()
                                .filter(|message| {
                                    !selected_reasons.contains_key(message.message_id.as_str())
                                        && same_submitted_batch(first, message)
                                })
                                .collect::<Vec<_>>();
                            if let Some((leading, _, trailing)) =
                                crate::store::message::align_submitted_prompt(rest, &batch)
                            {
                                let parts = [(leading, "before"), (trailing, "after")]
                                    .into_iter()
                                    .filter_map(|(text, side)| {
                                        text.filter(|text| !text.is_empty()).map(|text| {
                                            format!("{} stray bytes {side}", text.len())
                                        })
                                    })
                                    .collect::<Vec<_>>();
                                let reason = (!parts.is_empty()).then(|| {
                                    format!("confirmed inside a mixed submit; {}", parts.join(", "))
                                });
                                let rel_end = trailing
                                    .map_or(rest.len(), |trailing| rest.len() - trailing.len());
                                let end = cursor + rel_end;
                                let mut ids = Vec::with_capacity(batch.len());
                                for message in &batch {
                                    let id = message.message_id.as_str().to_owned();
                                    selected_reasons.insert(id.clone(), reason.clone());
                                    ids.push(id);
                                }
                                selected_batches.push((Some(cursor..end), ids));
                                matched_end = Some(end);
                                break;
                            }
                        }
                        let Some(end) = matched_end else {
                            break;
                        };
                        let next_slice = &prompt[end..trimmed_end];
                        cursor = trimmed_end - next_slice.trim_start().len();
                    }
                    DeliveryAckMatch::PromptCorrelated
                }
                DeliveryAck::TurnStarted { .. } => {
                    let ids = oldest_sent_batch(MessageBody::Prompt);
                    for id in &ids {
                        selected_reasons.insert(id.clone(), None);
                    }
                    if !ids.is_empty() {
                        selected_batches.push((None, ids));
                    }
                    DeliveryAckMatch::OldestSentBatch
                }
                DeliveryAck::Compaction => {
                    let ids = oldest_sent_batch(MessageBody::Command);
                    for id in &ids {
                        selected_reasons.insert(id.clone(), None);
                    }
                    if !ids.is_empty() {
                        selected_batches.push((None, ids));
                    }
                    DeliveryAckMatch::OldestSentBatch
                }
            };
            if let Some(row) = row {
                queue.apply_all(session_name, now, |message| {
                    let eligible = message.status == MessageStatus::Queued
                        && message.same_card(card)
                        && !selected_reasons.contains_key(message.message_id.as_str());
                    let reason = message.broken_row_premise(Some(row), now);
                    withdraw_if(message, eligible, reason)
                });
            }
            if selected_batches.is_empty() {
                return Ok(Vec::new());
            }
            let live_by_id = queue
                .live()
                .iter()
                .filter(|message| selected_reasons.contains_key(message.message_id.as_str()))
                .map(|message| (message.message_id.as_str(), message))
                .collect::<BTreeMap<_, _>>();
            let records = selected_batches
                .iter()
                .flat_map(|(_, ids)| ids.iter())
                .filter_map(|id| live_by_id.get(id.as_str()).copied().cloned())
                .collect::<Vec<_>>();
            before_commit(&records, selection_match);
            let delivered = queue.apply_all(session_name, now, |message| {
                let Some(reason) = selected_reasons.get(message.message_id.as_str()) else {
                    return MessageUpdate::Keep;
                };
                MessageUpdate::Finalize {
                    status: MessageStatus::Delivered,
                    reason: reason.clone(),
                }
            });
            let mut delivered_by_id = delivered
                .into_iter()
                .map(|record| (record.message_id.as_str().to_owned(), record))
                .collect::<BTreeMap<_, _>>();
            Ok(selected_batches
                .into_iter()
                .map(|(prompt_range, ids)| ConfirmedBatch {
                    prompt_range,
                    records: ids
                        .into_iter()
                        .filter_map(|id| delivered_by_id.remove(&id))
                        .collect(),
                })
                .collect())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn mark_message_timed_out(
        &self,
        message_id: &MessageId,
        session_name: &str,
        reason: Option<&str>,
    ) -> Result<Option<MessageRecord>> {
        self.commit_queue(|queue| {
            let mut message = match queue.get(message_id) {
                Some(message) if message.status == MessageStatus::Sent => message,
                Some(_) | None => return Ok(None),
            };
            let now = Timestamp::now();
            let reason = reason.unwrap_or("delivery window elapsed");
            message.last_error = Some(reason.to_owned());
            let message = queue.terminalize(
                message,
                MessageStatus::TimedOut,
                session_name,
                Some(reason),
                now,
            );
            Ok(Some(message))
        })
    }

    /// Requeue expired claims, abandoning them at the attempt cap, and requeue
    /// or time out stale pane writes at their shared acknowledgement deadline,
    /// including any prior deferral. An open receiver compaction bracket holds
    /// a `Sent` record without a time limit because the composer queues the
    /// original write and submits it when compaction ends; resending would
    /// duplicate the turn. Wake-in-flight readers honour the same bracket
    /// independently of the deadline; FIFO and acknowledgement selection still
    /// use the deadline alone. Pending same-kind ingress stamped within one body
    /// window of the write also holds it until applied. A prompt written since its
    /// receiver's resume stays held until the next lifecycle observation or ten
    /// delivery windows from the resume, whichever comes first.
    /// Steer-only reminders instead cancel after their claim or unclaimed queue
    /// time reaches the claim TTL, hold during an open turn once sent, and settle
    /// from the receiver's turn end without ever requeueing.
    #[must_use = "durability barrier; check the result"]
    pub fn reconcile_stale_messages(
        &self,
        session_name: &str,
        now: Timestamp,
        max_attempts: u32,
    ) -> Result<ReconcileReport> {
        self.commit_queue(|queue| {
            let stale_sent = queue.live().iter().any(|message| {
                message.status == MessageStatus::Sent
                    && message
                        .sent_reconcile_deadline()
                        .is_some_and(|deadline| now >= deadline)
            });
            let registration_due = queue.live().iter().any(|message| {
                message.status == MessageStatus::Queued
                    && message.register_by.is_some_and(|deadline| now >= deadline)
            });
            let agents = if stale_sent || registration_due {
                self.snapshot()?.agents.clone()
            } else {
                Default::default()
            };
            let pending_ingress = if stale_sent {
                ingress::read_cursor(&self.inner.paths)
                    .and_then(|cursor| {
                        ingress::read_from_offset(&self.inner.paths, cursor.applied)
                    })
                    .map(|(frames, _)| frames)
                    .unwrap_or_else(|error| {
                        tracing::warn!(%error, "cannot read pending ingress for message reconciliation");
                        Vec::new()
                    })
            } else {
                Vec::new()
            };
            // A resume follow-up whose provider never started a session fails at its deadline, and
            // so does every record queued on that card (ahead of or behind the follow-up), which
            // the same silent provider would otherwise be typed into once the follow-up stopped
            // holding the lane.
            let failed_resumes: Vec<(MessageRecord, String, String)> = queue
                .live()
                .iter()
                .filter_map(|message| {
                    let register_by = message.register_by.filter(|deadline| now >= *deadline)?;
                    let unstarted = agents.iter().find(|agent| {
                        message.same_agent_card(agent) && agent.resumed_provider_unreported()
                    })?;
                    message.awaiting_registration(&agents).then(|| {
                        (
                            message.clone(),
                            unstarted.kind.as_str().to_owned(),
                            format!("did not start a session by {register_by}"),
                        )
                    })
                })
                .collect();
            let mut report = ReconcileReport::default();
            let updated = queue.apply_all(session_name, now, |message| {
                if message.status == MessageStatus::Queued
                    && let Some((_, kind, what)) = failed_resumes
                        .iter()
                        .find(|(follow_up, ..)| message.same_card(follow_up.card_ref()))
                {
                    report.expired += 1;
                    return MessageUpdate::Finalize {
                        status: MessageStatus::Expired,
                        reason: Some(message.failed_resume_reason(kind, what)),
                    };
                }
                if message.soft_compact == Some(SoftCompactStep::WrapUp)
                    && message.status.is_open()
                {
                    let lease_start = if message.status == MessageStatus::Claimed {
                        message.last_attempt_at
                    } else {
                        Some(message.updated_at)
                    };
                    if !claim_expired(lease_start, now) {
                        return MessageUpdate::Keep;
                    }
                    return MessageUpdate::Finalize {
                        status: MessageStatus::Canceled,
                        reason: Some("smart-compaction reminder was not sent; not retried".to_owned()),
                    };
                }
                if message.expired(now) {
                    report.expired += 1;
                    return MessageUpdate::Finalize {
                        status: MessageStatus::Expired,
                        reason: Some(format!(
                            "expired: automatic command not delivered within {} of queueing",
                            message::format_dwell(message::command_validity().as_secs())
                        )),
                    };
                }
                if message.status == MessageStatus::Queued && message.lifespan_over(now) {
                    let reason = message.broken_row_premise(None, now);
                    return withdraw_if(message, true, reason);
                }
                if message.awaiting_registration(&agents)
                    && let Some(register_by) = message.register_by.filter(|deadline| now >= *deadline)
                {
                    report.expired += 1;
                    return MessageUpdate::Finalize {
                        status: MessageStatus::Expired,
                        reason: Some(format!(
                            "expired: {} did not register by {register_by}",
                            message.receiver_address()
                        )),
                    };
                }
                if message.status == MessageStatus::Claimed
                    && claim_expired(message.last_attempt_at, now)
                {
                    const REASON: &str = "claim expired; sender gone";
                    let update =
                        fail_delivery(message, DeliveryFailureDisposition::Retry, REASON, now);
                    if matches!(update, MessageUpdate::Finalize { .. }) {
                        report.abandoned += 1;
                        return update;
                    }
                    report.requeued += 1;
                    return MessageUpdate::Rewrite {
                        method: MessageEventMethod::Queued,
                        reason: Some(REASON.to_owned()),
                    };
                }
                if message.status != MessageStatus::Sent {
                    return MessageUpdate::Keep;
                }
                let Some(deadline) = message.sent_reconcile_deadline() else {
                    return MessageUpdate::Keep;
                };
                if now < deadline {
                    return MessageUpdate::Keep;
                }
                if message.soft_compact == Some(SoftCompactStep::WrapUp) {
                    return settle_wrap_up(message, &agents, now, &mut report);
                }
                if agents
                    .iter()
                    .any(|agent| message.held_by_compaction(agent))
                {
                    message.retry_after = Some(now + message.body.delivery_window());
                    return MessageUpdate::SilentRewrite;
                }
                let last_sent_at = message.last_sent_at.unwrap_or(message.updated_at);
                let window = message.body.delivery_window();
                if pending_ingress.iter().any(|(frame, _)| {
                    frame.source == message.kind
                        && (last_sent_at..last_sent_at + window).contains(&frame.ts)
                }) {
                    message.retry_after = Some(now + window);
                    message.last_error = Some(
                        "delivery held: hook drain is lagging behind the acknowledgement window"
                            .to_owned(),
                    );
                    report.held_on_ingress += 1;
                    return MessageUpdate::SilentRewrite;
                }
                if message.resends_unconfirmed()
                    && agents.iter().any(|agent| {
                        message.same_agent_card(agent)
                            && agent.resumed_at.is_some_and(|resumed_at| {
                                last_sent_at >= resumed_at
                                    && now < resumed_at + window * PROVIDER_START_HOLD_WINDOWS
                            })
                    })
                {
                    message.retry_after = Some(now + window);
                    return MessageUpdate::SilentRewrite;
                }
                if message.on_argv || !message.resends_unconfirmed() {
                    message.last_error = Some(if message.on_argv {
                        "the provider took this prompt on its command line and did not confirm it; not typed".to_owned()
                    } else if matches!(
                        message.sender,
                        MessageSender::Harness {
                            notice: HarnessNotice::StallInterrupt
                        }
                    ) {
                        "delivery unconfirmed; stall interrupt not resent".to_owned()
                    } else {
                        "delivery unconfirmed; command not resent".to_owned()
                    });
                    report.timed_out += 1;
                    MessageUpdate::Finalize {
                        status: MessageStatus::TimedOut,
                        reason: Some("reconcile".to_owned()),
                    }
                } else if message.unconfirmed_sends < max_attempts {
                    message.unconfirmed_sends = message.unconfirmed_sends.saturating_add(1);
                    message.last_attempt_at = None;
                    message.retry_after = None;
                    message.requeue(now, "delivery unconfirmed; re-queued");
                    report.requeued += 1;
                    MessageUpdate::Rewrite {
                        method: MessageEventMethod::Queued,
                        reason: Some("reconcile".to_owned()),
                    }
                } else {
                    message.last_error = Some(format!(
                        "delivery unconfirmed after {max_attempts} unconfirmed sends"
                    ));
                    report.timed_out += 1;
                    MessageUpdate::Finalize {
                        status: MessageStatus::TimedOut,
                        reason: Some("reconcile".to_owned()),
                    }
                }
            });
            if !updated.is_empty() {
                queue.force_publish();
            }
            Ok(report)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn record_send_error(
        &self,
        held: &MessageRecord,
        error: &str,
        session_name: &str,
    ) -> Result<Option<MessageRecord>> {
        self.commit_queue(|queue| {
            let mut message = match queue.get(&held.message_id) {
                Some(existing) if holds(held, &existing) => {
                    let mut existing = existing;
                    existing.pane_id = held.pane_id.clone();
                    existing
                }
                Some(_) | None => return Ok(None),
            };
            message.last_error = Some(error.to_owned());
            let errored = queue.terminalize(
                message,
                MessageStatus::Errored,
                session_name,
                Some(error),
                Timestamp::now(),
            );
            Ok(Some(errored))
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn record_message_delivery_failures(
        &self,
        held: &[MessageRecord],
        disposition: DeliveryFailureDisposition,
        error: &str,
        session_name: &str,
    ) -> Result<DeliveryFailureResult> {
        self.commit_queue(|queue| {
            let Some(head_id) = held.first().map(|message| &message.message_id) else {
                return Ok(DeliveryFailureResult::default());
            };
            let now = Timestamp::now();
            let mut result = DeliveryFailureResult::default();
            queue.apply_all(session_name, now, |message| {
                if message.message_id == *head_id {
                    result.head_sent = message.status == MessageStatus::Sent;
                }
                if !held.iter().any(|claim| holds(claim, message)) {
                    return MessageUpdate::Keep;
                }
                fail_delivery(message, disposition, error, now)
            });
            Ok(result)
        })
    }

    /// A miss for a sender that holds no record, so it settles a `Queued` record only and leaves a
    /// `Claimed` one to the sender that claimed it. `head_sent` reports a live `Sent` record.
    #[must_use = "durability barrier; check the result"]
    pub fn record_unheld_delivery_miss(
        &self,
        message_id: &MessageId,
        disposition: DeliveryFailureDisposition,
        error: &str,
        session_name: &str,
    ) -> Result<DeliveryFailureResult> {
        self.commit_queue(|queue| {
            let now = Timestamp::now();
            let mut result = DeliveryFailureResult::default();
            queue.apply_all(session_name, now, |message| {
                if message.message_id != *message_id {
                    return MessageUpdate::Keep;
                }
                result.head_sent = message.status == MessageStatus::Sent;
                if message.status != MessageStatus::Queued {
                    return MessageUpdate::Keep;
                }
                if message.soft_compact == Some(SoftCompactStep::WrapUp)
                    && disposition == DeliveryFailureDisposition::Terminal
                {
                    message.last_error = Some(error.to_owned());
                    return MessageUpdate::Finalize {
                        status: MessageStatus::Canceled,
                        reason: Some(error.to_owned()),
                    };
                }
                fail_delivery(message, disposition, error, now)
            });
            Ok(result)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn record_unresolved_message(&self, bounce: UnresolvedMessage<'_>) -> Result<()> {
        let event = EventEnvelope::unresolved_message_event(
            bounce.workspace_id,
            bounce.session_name,
            bounce.address.to_owned(),
            bounce.channel.cloned(),
            bounce.sender.clone(),
            bounce.text_len,
            bounce.reason.to_owned(),
        );
        self.commit(|txn| txn.append(&event))
    }

    #[must_use = "durability barrier; check the result"]
    pub fn cancel_message(
        &self,
        message_id: &MessageId,
        session_name: &str,
        reason: &str,
    ) -> Result<bool> {
        self.commit_queue(|queue| {
            let message = match queue.get(message_id) {
                Some(message) if message.status.is_open() => message,
                Some(_) | None => return Ok(false),
            };
            let now = Timestamp::now();
            queue.terminalize(
                message,
                MessageStatus::Canceled,
                session_name,
                Some(reason),
                now,
            );
            Ok(true)
        })
    }

    /// Withdraw every open record `broken` names a reason for, as `Canceled` with that reason
    /// kept on the record: the entry a premise's subject owner calls where the subject closes,
    /// and the write check calls for a batch member. A withdrawal never notifies its sender.
    #[must_use = "durability barrier; check the result"]
    pub fn withdraw_messages(
        &self,
        session_name: &str,
        mut broken: impl FnMut(&MessageRecord) -> Option<String>,
    ) -> Result<Vec<MessageRecord>> {
        self.commit_queue(|queue| {
            Ok(queue.apply_all(session_name, Timestamp::now(), |message| {
                let reason = broken(message);
                withdraw_if(message, message.status.is_open(), reason)
            }))
        })
    }

    /// Cancel an obsolete message even after its pane write, without changing terminal history.
    #[must_use = "durability barrier; check the result"]
    pub fn retire_message(
        &self,
        message_id: &MessageId,
        session_name: &str,
        reason: &str,
    ) -> Result<bool> {
        self.commit_queue(|queue| {
            let message = match queue.get(message_id) {
                Some(message) if !message.status.is_terminal() => message,
                Some(_) | None => return Ok(false),
            };
            queue.terminalize(
                message,
                MessageStatus::Canceled,
                session_name,
                Some(reason),
                Timestamp::now(),
            );
            Ok(true)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn clear_messages_for(
        &self,
        card: AgentCardRef<'_>,
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        self.commit_queue(|queue| {
            let cleared = queue.finalize_matching(
                MessageStatus::Canceled,
                session_name,
                "clear",
                |message| message.status.is_open() && message.same_card(card),
            );
            Ok(cleared)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn clear_channel_messages(
        &self,
        channel: &LaneName,
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        self.clear_messages_matching(
            |message| message.channel.as_ref() == Some(channel),
            session_name,
        )
    }

    /// Cancel selected open messages under the workspace lock, preserving terminal history and
    /// audit events.
    #[must_use = "durability barrier; check the result"]
    pub fn clear_messages_matching(
        &self,
        mut select: impl FnMut(&MessageRecord) -> bool,
        session_name: &str,
    ) -> Result<Vec<MessageRecord>> {
        self.commit_queue(|queue| {
            let cleared = queue.finalize_matching(
                MessageStatus::Canceled,
                session_name,
                "clear",
                |message| message.status.is_open() && select(message),
            );
            Ok(cleared)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn archive_orphan_messages(&self, session_name: &str) -> Result<usize> {
        let snapshot = self.snapshot()?;
        let live_agents = snapshot.agents;
        let archived = self.commit_queue(|queue| {
            let archived = queue.apply_all(session_name, Timestamp::now(), |message| {
                if !message.status.is_open() {
                    return MessageUpdate::Keep;
                }
                let reason =
                    if !live_agents
                        .iter()
                        .any(|agent| message.same_agent_card(agent))
                    {
                        Some("receiver ended".to_owned())
                    } else if message.status == MessageStatus::Queued {
                        let gone = |card: AgentCardRef<'_>| {
                            !live_agents
                                .iter()
                                .any(|agent| card.matches(agent.card_ref()))
                        };
                        let unmet_when = message.when.iter().find(|condition| {
                            condition.met_at.is_none() && gone(condition.card_ref())
                        });
                        let unmet_after = message.after.iter().find(|condition| {
                            condition.met_at.is_none() && gone(condition.card_ref())
                        });
                        unmet_when
                            .map(message::WhenCondition::expiry_reason)
                            .or_else(|| unmet_after.map(message::AfterCondition::expiry_reason))
                    } else {
                        None
                    };
                let Some(reason) = reason else {
                    return MessageUpdate::Keep;
                };
                MessageUpdate::Finalize {
                    status: MessageStatus::Archived,
                    reason: Some(reason),
                }
            });
            if !archived.is_empty() {
                queue.force_publish();
            }
            Ok(archived)
        })?;
        Ok(archived.len())
    }

    #[must_use = "durability barrier; check the result"]
    pub fn archive_messages_for_card(
        &self,
        card: AgentCardRef<'_>,
        enqueued_through: Option<Timestamp>,
        reason: &str,
        session_name: &str,
    ) -> Result<usize> {
        let archived = self.commit_queue(|queue| {
            let archived =
                queue.finalize_matching(MessageStatus::Archived, session_name, reason, |message| {
                    message.status.is_open()
                        && message.same_card(card)
                        && enqueued_through.is_none_or(|end| message.enqueued_at <= end)
                });
            Ok(archived)
        })?;
        Ok(archived.len())
    }

    /// Archive what a resumed child was owed once its provider exited, unless the provider took
    /// `follow_up` first: every queued, claimed or sent record on `card`, each with the
    /// failed-resume reason for its `kind` saying `what` happened. The commit decides on the
    /// follow-up's status, so one an acknowledgement settled before it archives nothing.
    #[must_use = "durability barrier; check the result"]
    pub fn archive_failed_resume(
        &self,
        card: AgentCardRef<'_>,
        kind: &str,
        follow_up: &MessageId,
        what: &str,
        session_name: &str,
    ) -> Result<usize> {
        let archived = self.commit_queue(|queue| {
            let pending = |message: &MessageRecord| {
                matches!(
                    message.status,
                    MessageStatus::Queued | MessageStatus::Claimed | MessageStatus::Sent
                )
            };
            if !queue
                .live()
                .iter()
                .any(|message| &message.message_id == follow_up && pending(message))
            {
                return Ok(Vec::new());
            }
            Ok(queue.apply_all(session_name, Timestamp::now(), |message| {
                if !pending(message) || !message.same_card(card) {
                    return MessageUpdate::Keep;
                }
                MessageUpdate::Finalize {
                    status: MessageStatus::Archived,
                    reason: Some(message.failed_resume_reason(kind, what)),
                }
            }))
        })?;
        Ok(archived.len())
    }

    #[must_use = "durability barrier; check the result"]
    pub fn archive_messages_watching_card(
        &self,
        card: AgentCardRef<'_>,
        enqueued_through: Option<Timestamp>,
        session_name: &str,
    ) -> Result<usize> {
        let archived = self.commit_queue(|queue| {
            let archived = queue.apply_all(session_name, Timestamp::now(), |message| {
                if message.status != MessageStatus::Queued
                    || enqueued_through.is_some_and(|end| message.enqueued_at > end)
                {
                    return MessageUpdate::Keep;
                }
                let unmet_when = message.when.iter().find(|condition| {
                    condition.met_at.is_none() && condition.card_ref().matches(card)
                });
                let unmet_after = message.after.iter().find(|condition| {
                    condition.met_at.is_none() && condition.card_ref().matches(card)
                });
                let Some(reason) = unmet_when
                    .map(message::WhenCondition::expiry_reason)
                    .or_else(|| unmet_after.map(message::AfterCondition::expiry_reason))
                else {
                    return MessageUpdate::Keep;
                };
                MessageUpdate::Finalize {
                    status: MessageStatus::Archived,
                    reason: Some(reason),
                }
            });
            Ok(archived)
        })?;
        Ok(archived.len())
    }

    #[must_use = "durability barrier; check the result"]
    pub fn archive_channel_messages(
        &self,
        channel: &LaneName,
        reason: &str,
        session_name: &str,
    ) -> Result<usize> {
        let archived = self.commit_queue(|queue| {
            let archived =
                queue.finalize_matching(MessageStatus::Archived, session_name, reason, |message| {
                    message.status.is_open() && message.channel.as_ref() == Some(channel)
                });
            Ok(archived)
        })?;
        Ok(archived.len())
    }
}

fn settle_wrap_up(
    message: &mut MessageRecord,
    agents: &[AgentState],
    now: Timestamp,
    report: &mut ReconcileReport,
) -> MessageUpdate {
    if agents
        .iter()
        .any(|agent| message.same_agent_card(agent) && agent.holds_open_turn())
    {
        message.retry_after = Some(now + message.body.delivery_window());
        return MessageUpdate::SilentRewrite;
    }
    let last_sent_at = message.last_sent_at.unwrap_or(message.updated_at);
    let ended = agents.iter().any(|agent| {
        message.same_agent_card(agent)
            && agent
                .turn_ended_at
                .is_some_and(|ended_at| ended_at >= last_sent_at)
    });
    let (status, reason) = if ended {
        (
            MessageStatus::Delivered,
            "smart-compaction reminder settled after turn end",
        )
    } else {
        report.timed_out += 1;
        (
            MessageStatus::TimedOut,
            "smart-compaction reminder unconfirmed; not resent",
        )
    };
    MessageUpdate::Finalize {
        status,
        reason: Some(reason.to_owned()),
    }
}

#[cfg(test)]
mod tests;
