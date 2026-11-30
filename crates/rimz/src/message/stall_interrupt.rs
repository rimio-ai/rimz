//! Once-per-turn stall interrupt delivery through the durable message queue.
//!
//! Queues a `STALL_INTERRUPT` note under `StillStalled` and a 30-second
//! `Lifespan`, attempts one unforced interrupt against the live pane, and
//! withdraws the note immediately whenever no interrupt key was pressed so no
//! stall note sits parked for a later sweep or keeps the row's mark spent. An
//! attempt that pressed the interrupt key without typing the note leaves the
//! record under its lifespan (whose `key_pressed` flag keeps the row's mark
//! spent across expiry) and reports [`StallInterruptOutcome::StoppedNotTyped`].

use std::time::Duration;

use jiff::Timestamp;

use crate::Store;
use crate::agents::AgentState;
use crate::harness::assist_log::StallInterruptOutcome;
use crate::ids::{MessageId, PaneId};
use crate::store::message::{DeliveryGate, HarnessNotice, MessageSender, Premise};
use crate::store::writer::DeliveryFailureDisposition;
use crate::workspace::ResolvedWorkspace;

use super::InterruptConfirmation;
use super::deliver::{self, DeliveryPolicy};
use super::synthetic::{self, Attempted, SyntheticMessage};

/// Upper bound for a stall-interrupt note if its helper exits before withdrawing
/// or if a note waits past an interrupt key press.
const STALL_INTERRUPT_LIFESPAN: Duration = Duration::from_secs(30);

/// Inputs for sending one automated stall interrupt to an agent's live pane.
pub struct StallInterruptSend<'a> {
    pub message_id: MessageId,
    pub agent: &'a AgentState,
    pub pane_id: &'a PaneId,
    pub quiet_since: Timestamp,
    pub text: String,
    pub now: Timestamp,
}

/// Queue and attempt one unforced automated stall interrupt for `send.agent`.
///
/// An attempt that pressed no interrupt key withdraws the record immediately so
/// the fold drops the row's mark and the next host pass can try again. An
/// attempt that pressed the interrupt key without typing the note leaves the
/// record on its lifespan and returns [`StallInterruptOutcome::StoppedNotTyped`].
pub fn send_stall_interrupt(
    workspace: &ResolvedWorkspace,
    store: &Store,
    send: StallInterruptSend<'_>,
) -> deliver::Result<StallInterruptOutcome> {
    let mut message = SyntheticMessage {
        agent: send.agent,
        text: send.text,
        sender: MessageSender::Harness {
            notice: HarnessNotice::StallInterrupt,
        },
        gate: DeliveryGate::Done,
        premises: vec![
            Premise::StillStalled {
                quiet_since: send.quiet_since,
            },
            Premise::Lifespan {
                until: send.now + STALL_INTERRUPT_LIFESPAN,
            },
        ],
    }
    .record(workspace)
    .with_automated(true);
    message.message_id = send.message_id;
    store.queue_message(&message, &workspace.session_name)?;

    let attempted = synthetic::attempt_now_report(
        workspace,
        store,
        &message.message_id,
        Some(send.pane_id),
        DeliveryPolicy::Interrupt { force: false },
        DeliveryFailureDisposition::Retry,
        "stall interrupt delivery gate closed",
    );
    match attempted {
        Ok(Attempted::Typed {
            interrupt: InterruptConfirmation::Confirmed,
        }) => Ok(StallInterruptOutcome::StopConfirmed),
        Ok(Attempted::Typed {
            interrupt:
                InterruptConfirmation::NotConfirmed { .. } | InterruptConfirmation::NotChecked,
        }) => Ok(StallInterruptOutcome::StopNotConfirmed),
        Ok(Attempted::Untyped { pressed, reason }) => {
            let reason = untyped_reason(store, &message.message_id, reason);
            if pressed {
                Ok(StallInterruptOutcome::StoppedNotTyped { reason })
            } else {
                store.withdraw_messages(&workspace.session_name, |live| {
                    (live.message_id == message.message_id).then(|| reason.clone())
                })?;
                Ok(StallInterruptOutcome::NotSent { reason })
            }
        }
        Err(err) => {
            let reason = err.to_string();
            let _ = store.withdraw_messages(&workspace.session_name, |live| {
                (live.message_id == message.message_id).then(|| reason.clone())
            });
            Err(err)
        }
    }
}

fn untyped_reason(store: &Store, message_id: &MessageId, report_reason: Option<String>) -> String {
    if let Some(reason) = report_reason {
        return reason;
    }
    if let Ok(live) = store.list_messages()
        && let Some(reason) = live
            .into_iter()
            .find(|record| record.message_id == *message_id)
            .and_then(|record| record.last_error)
    {
        return reason;
    }
    if let Ok(history) = store.list_message_history()
        && let Some(reason) = history
            .into_iter()
            .find(|record| record.message_id == *message_id)
            .and_then(|record| record.last_error)
    {
        return reason;
    }
    "stall interrupt was not typed at once".to_owned()
}
