use jiff::Timestamp;

use crate::Store;
use crate::agents::{AgentState, AgentStatus, TurnCompletion};
use crate::harness::auto_continue::CardStatus;
use crate::store::message::{
    HarnessNotice, MessageBody, MessageRecord, MessageSender, SoftCompactStep,
};
use crate::store::snapshot::SidebarSnapshot;

pub struct TurnWaitView {
    pub snapshot: SidebarSnapshot,
    messages: Vec<MessageRecord>,
    pub(crate) unattached_waits: crate::harness::schedule::pending::SessionWaits,
    now: Timestamp,
    card_status: CardStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnWaitReason {
    WaitingOnPerson(Option<crate::agents::OpenAsk>),
    Sleeping(Vec<crate::agents::PendingWait>),
    WakeInFlight,
    MessageQueued,
    Paused,
    NoTurnStarted,
    Running,
}

impl TurnWaitView {
    pub fn reason(&self, agent: &AgentState) -> Option<TurnWaitReason> {
        if self.completion(agent) != TurnCompletion::Open {
            return None;
        }
        Some(match self.status(agent) {
            AgentStatus::Waiting => {
                TurnWaitReason::WaitingOnPerson(agent.actionable_asks().next().map(|(ask, _)| ask))
            }
            AgentStatus::Sleeping if self.wake_in_flight(agent, false) => {
                TurnWaitReason::WakeInFlight
            }
            AgentStatus::Sleeping if self.rest_held_by_message(agent) => {
                TurnWaitReason::MessageQueued
            }
            AgentStatus::Sleeping => TurnWaitReason::Sleeping(agent.pending_waits.clone()),
            AgentStatus::Paused => TurnWaitReason::Paused,
            AgentStatus::Idle | AgentStatus::Success => TurnWaitReason::NoTurnStarted,
            _ => TurnWaitReason::Running,
        })
    }

    pub fn load(store: &Store) -> Result<Self, crate::store::StoreErr> {
        let waits = crate::harness::schedule::pending::SessionWaits::load(store.paths());
        let messages = store.list_messages()?;
        let now = Timestamp::now();
        let mut snapshot = store.snapshot_cached()?;
        let unattached_waits = waits.attach(&mut snapshot);
        Ok(Self {
            snapshot,
            messages,
            unattached_waits,
            now,
            card_status: CardStatus::new(store),
        })
    }

    fn status(&self, agent: &AgentState) -> AgentStatus {
        let status = self
            .card_status
            .status(&self.snapshot, agent, self.snapshot.now);
        let held = self.wake_in_flight(agent, false) || self.message_in_flight(agent);
        if held && Self::rested(status) {
            return AgentStatus::Sleeping;
        }
        status
    }

    fn rested(status: AgentStatus) -> bool {
        matches!(status, AgentStatus::Idle | AgentStatus::Success)
    }

    fn rest_held_by_message(&self, agent: &AgentState) -> bool {
        Self::rested(
            self.card_status
                .status(&self.snapshot, agent, self.snapshot.now),
        ) && self.message_in_flight(agent)
    }

    pub fn completion(&self, agent: &AgentState) -> TurnCompletion {
        TurnCompletion::of(self.status(agent), agent.turn_started_at)
    }

    pub(crate) fn wake_in_flight(&self, agent: &AgentState, digest: bool) -> bool {
        self.messages.iter().any(|message| {
            let wake = match &message.sender {
                MessageSender::Harness {
                    notice:
                        HarnessNotice::Wait | HarnessNotice::Signal | HarnessNotice::StallInterrupt,
                } => true,
                MessageSender::Harness { notice } => {
                    digest
                        && (notice.is_fleet_digest()
                            || matches!(
                                notice,
                                HarnessNotice::TeamReport | HarnessNotice::WorkflowReport
                            ))
                }
                _ => false,
            };
            wake && !message.status.is_terminal()
                && (!message.sent_hold_expired(self.now) || message.held_by_compaction(agent))
                && message.same_agent_card(agent)
        })
    }

    pub(crate) fn message_in_flight(&self, agent: &AgentState) -> bool {
        self.messages.iter().any(|message| {
            message.sender.is_conversation()
                && message.body == MessageBody::Prompt
                && !message.status.is_terminal()
                && message.is_deliverable(self.now)
                && (!message.sent_hold_expired(self.now) || message.held_by_compaction(agent))
                && message.same_agent_card(agent)
        })
    }

    pub(crate) fn soft_compact_in_flight(&self, agent: &AgentState) -> bool {
        agent.soft_compact_in_flight()
            && self.messages.iter().any(|message| {
                message.soft_compact == Some(SoftCompactStep::Continue)
                    && !message.status.is_terminal()
                    && message.same_agent_card(agent)
            })
    }
}

#[cfg(test)]
mod tests;
