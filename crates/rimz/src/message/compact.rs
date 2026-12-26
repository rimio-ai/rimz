use jiff::Timestamp;

use crate::Store;
use crate::agents::AgentState;
use crate::ids::{MessageId, PaneId};
use crate::store::message::{
    DeliveryGate, MessageBody, MessageRecord, MessageSender, MessageStatus, SoftCompactStep,
    idle_compaction_edge,
};
use crate::store::writer::DeliveryFailureDisposition;
use crate::workspace::ResolvedWorkspace;

use super::deliver::{self, DeliveryPolicy};
use super::synthetic::{self, Attempted, SyntheticMessage};

type Result<T> = std::result::Result<T, CompactErr>;

#[derive(Debug, thiserror::Error)]
pub enum CompactErr {
    #[error("already compacting; wait for compaction to finish and take another turn")]
    Compacting,
    #[error(
        "compaction {} is still {status}; a compaction never follows a compaction",
        .message_id.shown()
    )]
    Pending {
        message_id: MessageId,
        status: MessageStatus,
    },
    #[error(
        "already compacted and has not taken a turn since; a compaction never follows a compaction"
    )]
    Repeated { at: Timestamp },
    #[error("compaction {}: {reason}", .message_id.shown())]
    Settled {
        message_id: MessageId,
        reason: String,
    },
    #[error(transparent)]
    Store(#[from] crate::store::StoreErr),
    #[error(transparent)]
    Deliver(#[from] deliver::DeliverErr),
}

impl CompactErr {
    pub(crate) fn live_message(&self, now: Timestamp) -> String {
        match self {
            Self::Repeated { at } => {
                let elapsed = crate::store::message::format_dwell(
                    now.duration_since(*at).as_secs().max(0) as u64,
                );
                format!(
                    "already compacted {elapsed} ago and has not taken a turn since; a compaction never follows a compaction"
                )
            }
            _ => self.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactOutcome {
    Sent { continues: bool },
    Queued { continues: bool },
}

pub struct CompactRequest<'a> {
    pub message_id: MessageId,
    pub agent: &'a AgentState,
    pub pane_id: PaneId,
    pub command: String,
    pub sender: MessageSender,
    pub automated: bool,
    pub idle: bool,
    pub premises: Vec<crate::store::message::Premise>,
    pub continue_text: Option<String>,
    pub hard: bool,
}

pub fn idle_compaction_spent(
    store: &Store,
    agent: &AgentState,
    occupied_tokens: u64,
) -> Result<bool> {
    if super::send::already_compacted_at(store, agent, occupied_tokens) {
        return Ok(true);
    }
    match refuse_repeat(store, agent, Timestamp::now()) {
        Ok(()) => Ok(false),
        Err(CompactErr::Compacting | CompactErr::Pending { .. } | CompactErr::Repeated { .. }) => {
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

fn refuse_repeat(store: &Store, agent: &AgentState, now: Timestamp) -> Result<()> {
    if agent.is_compacting(now) {
        return Err(CompactErr::Compacting);
    }
    if let Some(message) = store.list_messages()?.into_iter().find(|message| {
        message.body == MessageBody::Command
            && !message.status.is_terminal()
            && message.same_agent_card(agent)
            && !message.expired(now)
            && !(message.status == MessageStatus::Queued && message.idle_compaction_lapsed(agent))
    }) {
        return Err(CompactErr::Pending {
            message_id: message.message_id,
            status: message.status,
        });
    }
    if let Some(at) = agent
        .compacted_awaiting_prompt
        .filter(|_| agent.compaction_unprompted(now))
    {
        return Err(CompactErr::Repeated { at });
    }
    Ok(())
}

#[derive(Debug, serde::Serialize)]
pub struct CompactReceipt {
    #[serde(serialize_with = "serialize_shown")]
    pub message_id: MessageId,
    #[serde(flatten)]
    pub outcome: ReceiptOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soft_because: Option<SoftBecause>,
}

fn serialize_shown<S: serde::Serializer>(
    id: &MessageId,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&id.shown())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CompactAsk {
    pub own: bool,
    pub no_continue: bool,
    pub hard: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SoftBecause {
    OwnRequest,
    AwaitingAnswer,
    NoContinueText,
    PremisedCommand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ReceiptOutcome {
    Sent {
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        continues: bool,
    },
    Queued {
        continues: bool,
    },
    Joined {
        continues: bool,
    },
}

impl From<CompactOutcome> for ReceiptOutcome {
    fn from(outcome: CompactOutcome) -> Self {
        match outcome {
            CompactOutcome::Sent { continues } => Self::Sent { continues },
            CompactOutcome::Queued { continues } => Self::Queued { continues },
        }
    }
}

pub fn compact_agent(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentState,
    handle: &str,
    instruction: Option<&str>,
    ask: CompactAsk,
    sender: MessageSender,
) -> anyhow::Result<CompactReceipt> {
    use anyhow::{Context, bail};

    let pane_id = agent
        .pane
        .as_ref()
        .context("agent has no bound pane; nothing to compact")?
        .pane_id
        .clone();
    let definition = crate::agents::find_definition(agent.kind.as_str())
        .with_context(|| format!("{} has no native compaction command", agent.kind))?;
    let plain = definition
        .plan_compact(crate::agents::CompactRequest::Plain)
        .recipe()
        .with_context(|| format!("{} has no native compaction command", agent.kind))?;
    if !definition.spec().capabilities.native_signals.turn_started {
        bail!(
            "{} reports no durable turn starts, so RimZ cannot guarantee a compaction never follows a compaction; compact it in its own pane",
            agent.kind
        );
    }
    let guided = instruction
        .map(|text| {
            definition
                .plan_compact(crate::agents::CompactRequest::Guided)
                .recipe()
                .map(|recipe| recipe.render(text))
                .with_context(|| {
                    format!(
                        "{} does not accept a compaction instruction; it receives `{}` bare — rerun without the instruction",
                        agent.kind, plain.token,
                    )
                })
        })
        .transpose()?;
    let config = crate::config::MachineConfig::load_lenient();
    let command = match guided {
        Some(command) => command,
        None => crate::agents::compact_command(agent, &config.harness)
            .context("adapter has no native compaction command")?,
    };
    let configured_continue = config.resume.auto_continue_text.trim();
    let pending = refuse_repeat(store, agent, Timestamp::now());
    let joins_premised = match &pending {
        Err(CompactErr::Pending {
            message_id,
            status: MessageStatus::Queued,
        }) => store.list_messages()?.iter().any(|queued| {
            queued.message_id == *message_id
                && (!queued.premises.is_empty() || queued.idle_since.is_some())
        }),
        _ => false,
    };
    let soft_because = if !ask.hard {
        None
    } else if ask.own && agent.holds_open_turn() {
        Some(SoftBecause::OwnRequest)
    } else if agent.is_awaiting_input() {
        Some(SoftBecause::AwaitingAnswer)
    } else if agent.holds_open_turn() && configured_continue.is_empty() {
        Some(SoftBecause::NoContinueText)
    } else if agent.holds_open_turn() && joins_premised {
        Some(SoftBecause::PremisedCommand)
    } else {
        None
    };
    let hard = ask.hard && soft_because.is_none() && agent.holds_open_turn();
    let continue_text = (hard || ask.own && !ask.no_continue)
        .then_some(configured_continue)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    let refused =
        |err: CompactErr| anyhow::anyhow!("{handle}: {}", err.live_message(Timestamp::now()));
    match pending {
        Ok(()) => {}
        Err(CompactErr::Pending {
            message_id,
            status: MessageStatus::Queued,
        }) => {
            if instruction.is_some() {
                bail!(
                    "{handle}: compaction {} is already queued and has not been typed; an instruction cannot change its text — rerun without the instruction to join it",
                    message_id.shown()
                );
            }
            if let Some(outcome) = join(
                workspace,
                store,
                agent,
                &message_id,
                &pane_id,
                continue_text.clone(),
                hard,
            )
            .map_err(refused)?
            {
                return Ok(CompactReceipt {
                    message_id,
                    outcome,
                    soft_because,
                });
            }
        }
        Err(err) => return Err(refused(err)),
    }
    let message_id = MessageId::new();
    let outcome = send_compact(
        workspace,
        store,
        CompactRequest {
            premises: crate::store::message::Premise::NONE,
            idle: false,
            message_id: message_id.clone(),
            agent,
            pane_id,
            command,
            sender,
            automated: false,
            continue_text,
            hard,
        },
    )
    .map_err(refused)?;
    Ok(CompactReceipt {
        message_id,
        outcome: outcome.into(),
        soft_because,
    })
}

fn join(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentState,
    command_id: &MessageId,
    pane_id: &PaneId,
    continue_text: Option<String>,
    hard: bool,
) -> Result<Option<ReceiptOutcome>> {
    let Some((continues, replaced)) =
        join_waiting(workspace, store, agent, command_id, continue_text, hard)?
    else {
        return Ok(None);
    };
    if !hard {
        return Ok(Some(ReceiptOutcome::Joined { continues }));
    }
    let restore =
        replaced.map(|follower| continue_record(workspace, agent, command_id, follower.text));
    let Attempted::Untyped { pressed, .. } =
        attempt(workspace, store, agent, command_id, pane_id, hard)?
    else {
        return Ok(Some(ReceiptOutcome::Sent { continues }));
    };
    Ok(Some(
        match untyped_fate(
            workspace,
            store,
            command_id,
            hard,
            pressed,
            restore.as_ref(),
        )? {
            Untyped::Waiting => ReceiptOutcome::Joined {
                continues: if pressed {
                    continues
                } else {
                    restore.is_some()
                },
            },
            Untyped::Delivered => ReceiptOutcome::Sent { continues },
        },
    ))
}

pub fn compact_at_ceiling(
    workspace: &ResolvedWorkspace,
    store: &Store,
    request: CompactRequest<'_>,
) -> Result<(MessageId, ReceiptOutcome)> {
    let agent = request.agent;
    if let Err(CompactErr::Pending {
        message_id,
        status: MessageStatus::Queued,
    }) = refuse_repeat(store, agent, Timestamp::now())
        && store.list_messages()?.iter().any(|queued| {
            queued.message_id == message_id
                && queued.premises.is_empty()
                && queued.idle_since.is_none()
                && !queued.automated
        })
        && let Some(outcome) = join(
            workspace,
            store,
            agent,
            &message_id,
            &request.pane_id,
            request.continue_text.clone(),
            true,
        )?
    {
        return Ok((message_id, outcome));
    }
    let message_id = request.message_id.clone();
    Ok((message_id, send_compact(workspace, store, request)?.into()))
}

fn join_waiting(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentState,
    command_id: &MessageId,
    continue_text: Option<String>,
    hard: bool,
) -> Result<Option<(bool, Option<MessageRecord>)>> {
    let tail = continue_text
        .filter(|_| agent.holds_open_turn())
        .map(|text| MessageRecord {
            past_stop: hard,
            ..continue_record(workspace, agent, command_id, text)
        });
    Ok(store.join_queued_command(command_id, tail.as_ref(), &workspace.session_name)?)
}

pub fn send_compact(
    workspace: &ResolvedWorkspace,
    store: &Store,
    request: CompactRequest<'_>,
) -> Result<CompactOutcome> {
    refuse_repeat(store, request.agent, Timestamp::now())?;
    let mut message = SyntheticMessage {
        agent: request.agent,
        text: request.command,
        sender: request.sender,
        gate: DeliveryGate::Done,
        premises: request.premises,
    }
    .record(workspace)
    .with_automated(request.automated)
    .with_body(MessageBody::Command);
    message.message_id = request.message_id;
    message.compacted_context_tokens = request
        .agent
        .context_fill()
        .and_then(crate::agents::context::reading::ContextFill::tokens);
    if request.idle {
        message.idle_since = idle_compaction_edge(request.agent);
    }
    let continuation = request
        .continue_text
        .filter(|_| request.agent.holds_open_turn())
        .map(|text| MessageRecord {
            past_stop: request.hard,
            ..continue_record(workspace, request.agent, &message.message_id, text)
        });
    let continuation = match continuation {
        Some(tail) => {
            Some(store.queue_message_with_tail(&message, &tail, &workspace.session_name)?)
        }
        None => {
            store.queue_message(&message, &workspace.session_name)?;
            None
        }
    };
    let sent = || -> Result<CompactOutcome> {
        if !request.hard
            && let Some(tail) = &continuation
        {
            super::premise::withdraw(
                workspace,
                store,
                &tail.message_id,
                &format!("compaction {} was typed at once", message.message_id),
            )?;
        }
        Ok(CompactOutcome::Sent {
            continues: request.hard && continuation.is_some(),
        })
    };
    let Attempted::Untyped { pressed, .. } = attempt(
        workspace,
        store,
        request.agent,
        &message.message_id,
        &request.pane_id,
        request.hard,
    )?
    else {
        return sent();
    };
    if request.hard && request.automated && !pressed {
        let reason = store
            .list_messages()?
            .into_iter()
            .find(|live| live.message_id == message.message_id)
            .and_then(|live| live.last_error)
            .unwrap_or_else(|| format!("compaction {} was not typed at once", message.message_id));
        let tail = continuation.as_ref().map(|tail| &tail.message_id);
        store.withdraw_messages(&workspace.session_name, |live| {
            (live.message_id == message.message_id || Some(&live.message_id) == tail)
                .then(|| reason.clone())
        })?;
    }
    match untyped_fate(
        workspace,
        store,
        &message.message_id,
        request.hard,
        pressed,
        None,
    )? {
        Untyped::Waiting => Ok(CompactOutcome::Queued {
            continues: (!request.hard || pressed) && continuation.is_some(),
        }),
        Untyped::Delivered => sent(),
    }
}

enum Untyped {
    Waiting,
    Delivered,
}

fn untyped_fate(
    workspace: &ResolvedWorkspace,
    store: &Store,
    command_id: &MessageId,
    hard: bool,
    pressed: bool,
    restore: Option<&MessageRecord>,
) -> Result<Untyped> {
    let restore = restore.filter(|_| !pressed);
    if hard
        && store.soften_untyped_command(command_id, pressed, restore, &workspace.session_name)?
    {
        return Ok(Untyped::Waiting);
    }
    let live = store.list_messages()?;
    if live.iter().any(|queued| queued.message_id == *command_id) {
        return Ok(Untyped::Waiting);
    }
    let settled = store
        .list_message_history()?
        .into_iter()
        .find(|record| record.message_id == *command_id);
    if settled
        .as_ref()
        .is_some_and(|record| record.status == MessageStatus::Delivered)
    {
        return Ok(Untyped::Delivered);
    }
    if let Some(tail) = live
        .iter()
        .find(|live| live.follows_command.as_ref() == Some(command_id))
        && let Some(reason) = super::premise::unsent_command(store, tail)?
    {
        super::premise::withdraw(workspace, store, &tail.message_id, &reason)?;
    }
    let reason = settled.map_or_else(
        || "outcome is no longer in the message history".to_owned(),
        |record| {
            record
                .last_error
                .unwrap_or_else(|| format!("settled as {}", record.status))
        },
    );
    Err(CompactErr::Settled {
        message_id: command_id.clone(),
        reason,
    })
}

fn attempt(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentState,
    command_id: &MessageId,
    pane_id: &PaneId,
    hard: bool,
) -> Result<Attempted> {
    let policy = match (hard, super::steers_compact_command(&agent.kind)) {
        (false, _) => DeliveryPolicy::Boundary,
        (true, true) => DeliveryPolicy::Steer { force: false },
        (true, false) => DeliveryPolicy::Interrupt { force: false },
    };
    Ok(synthetic::attempt_now_report(
        workspace,
        store,
        command_id,
        pane_id,
        policy,
        DeliveryFailureDisposition::Retry,
        "compaction delivery gate closed",
    )?)
}

fn continue_record(
    workspace: &ResolvedWorkspace,
    agent: &AgentState,
    command_id: &MessageId,
    text: String,
) -> MessageRecord {
    let mut message = SyntheticMessage {
        agent,
        text,
        sender: MessageSender::System,
        gate: DeliveryGate::Done,
        premises: crate::store::message::Premise::NONE,
    }
    .record(workspace);
    message.soft_compact = Some(SoftCompactStep::Continue);
    message.follows_command = Some(command_id.clone());
    message
}

#[cfg(test)]
mod tests;
