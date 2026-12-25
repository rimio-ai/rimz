//! A blocking wait's check for prompts queued for the agent running it.
//!
//! An agent blocked in a wait is idle, so a person's or an agent's prompt
//! queued for it would sit until the wait returns. [`WaitCaller::queued`]
//! lets each wait loop stop instead: it finds those prompts, stamps each one
//! `announced_at` once, and leaves the text to the turn-end paste.

use jiff::Timestamp;

use crate::Store;
use crate::agents::AgentState;
use crate::harness::ancestry::CallerIdentity;
use crate::store::message::{MessageRecord, MessageSender};

/// The caller of a blocking wait, and the instant that wait started.
pub struct WaitCaller {
    since: Timestamp,
    caller: Caller,
}

/// Who runs the wait, as far as a snapshot has told.
enum Caller {
    /// No snapshot has been read yet; the next poll tries again.
    Unresolved,
    /// A person's shell, which has no identity: its wait reads nothing it
    /// did not read before.
    Person,
    Agent(CallerIdentity),
}

/// Prompts queued for a wait's caller: how many, and their distinct senders
/// in queue order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announcement {
    pub count: usize,
    pub senders: Vec<MessageSender>,
}

impl WaitCaller {
    /// Stamp the wait's start; call it at the wait's entry, before any target
    /// or queue read, so a prompt queued during those reads still counts. The
    /// caller itself resolves at the first poll whose snapshot read succeeds.
    pub fn starting_now() -> Self {
        Self {
            since: Timestamp::now(),
            caller: Caller::Unresolved,
        }
    }

    /// The prompts a person or an agent queued for the caller's live card that
    /// this wait announces: those `MessageRecord::announces_to` the card,
    /// not announced before this wait started. Stamps the unannounced ones
    /// under the queue lock; writes nothing when there are none or all are
    /// already stamped. A read or write error skips this poll's check, since
    /// the prompts still arrive at the caller's turn end.
    pub fn queued(&mut self, store: &Store, session_name: &str) -> Option<Announcement> {
        let skip = |error: &dyn std::fmt::Display| {
            tracing::debug!(%error, "skipped the wait's queued-message check");
        };
        if matches!(self.caller, Caller::Person) {
            return None;
        }
        let snapshot = store.snapshot_cached().inspect_err(|e| skip(e)).ok()?;
        if matches!(self.caller, Caller::Unresolved) {
            self.caller = crate::harness::ancestry::resolve_caller(&snapshot.agents)
                .map_or(Caller::Person, Caller::Agent);
        }
        let Caller::Agent(caller) = &self.caller else {
            return None;
        };
        let card = crate::harness::ancestry::resolve_launch_caller(&snapshot.agents, caller)
            .ok()
            .filter(|card| card.ended_at.is_none())?;
        let now = Timestamp::now();
        let candidates = store
            .list_messages()
            .inspect_err(|e| skip(e))
            .ok()?
            .into_iter()
            .filter(|message| self.announces(message, card, now))
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return None;
        }
        let announced = if candidates
            .iter()
            .any(|message| message.announced_at.is_none())
        {
            store
                .queue_announced(card, self.since, session_name)
                .inspect_err(|e| skip(e))
                .ok()?
        } else {
            candidates
        };
        Announcement::of(&announced)
    }

    fn announces(&self, message: &MessageRecord, card: &AgentState, now: Timestamp) -> bool {
        message.announces_to(card, now) && message.announced_at.is_none_or(|at| at >= self.since)
    }
}

impl Announcement {
    fn of(messages: &[MessageRecord]) -> Option<Self> {
        let mut senders = Vec::new();
        for message in messages {
            if !senders.contains(&message.sender) {
                senders.push(message.sender.clone());
            }
        }
        (!messages.is_empty()).then_some(Self {
            count: messages.len(),
            senders,
        })
    }
}

/// One clause naming how many messages wait, from whom, and when they arrive:
/// `"1 message from @coder arrives when you end your turn"`.
impl std::fmt::Display for Announcement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let senders = self
            .senders
            .iter()
            .map(MessageSender::render)
            .collect::<Vec<_>>()
            .join(", ");
        let (noun, verb) = if self.count == 1 {
            ("message", "arrives")
        } else {
            ("messages", "arrive")
        };
        write!(
            f,
            "{} {noun} from {senders} {verb} when you end your turn",
            self.count,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::AgentKind;

    #[test]
    fn display_formats_single_and_multiple_senders() {
        let coder = MessageSender::Agent {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: None,
            name: Some("swift-oak".into()),
            profile: None,
            role: Some("coder".into()),
            channel: None,
        };
        let one = Announcement {
            count: 1,
            senders: vec![coder.clone()],
        };
        assert_eq!(
            one.to_string(),
            "1 message from @coder arrives when you end your turn"
        );
        let two = Announcement {
            count: 2,
            senders: vec![coder, MessageSender::Human],
        };
        assert_eq!(
            two.to_string(),
            "2 messages from @coder, user arrive when you end your turn"
        );
    }

    #[test]
    fn announcement_keeps_distinct_senders_in_queue_order() {
        let workspace_id = crate::ids::WorkspaceId::parse("ws_000000000000000000000000").unwrap();
        let receiver = AgentState::stub("claude", "receiver", crate::agents::AgentStatus::Idle);
        let coder = MessageSender::Agent {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: None,
            name: Some("swift-oak".into()),
            profile: None,
            role: Some("coder".into()),
            channel: None,
        };
        let make = |text: &str, sender: MessageSender| {
            MessageRecord::new(
                workspace_id.clone(),
                &receiver,
                text.to_owned(),
                crate::store::message::DeliveryGate::Done,
            )
            .with_sender(sender)
        };
        let messages = [
            make("first", coder.clone()),
            make("second", MessageSender::Human),
            make("third", coder.clone()),
        ];

        assert_eq!(
            Announcement::of(&messages),
            Some(Announcement {
                count: 3,
                senders: vec![coder, MessageSender::Human],
            })
        );
    }
}
