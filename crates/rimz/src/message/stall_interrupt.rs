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

const STALL_INTERRUPT_LIFESPAN: Duration = Duration::from_secs(30);

pub struct StallInterruptSend<'a> {
    pub message_id: MessageId,
    pub agent: &'a AgentState,
    pub pane_id: &'a PaneId,
    pub quiet_since: Timestamp,
    pub text: String,
    pub now: Timestamp,
}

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
        send.pane_id,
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
                super::premise::withdraw(workspace, store, &message.message_id, &reason)?;
                Ok(StallInterruptOutcome::NotSent { reason })
            }
        }
        Err(err) => {
            let reason = err.to_string();
            let _ = super::premise::withdraw(workspace, store, &message.message_id, &reason);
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
