//! Message delivery confirmation and queued-delivery wakeups.

use super::*;

#[cfg(test)]
mod tests;

pub(super) fn in_flight_messages_for_lifecycle(
    store: &Store,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
) -> Vec<crate::store::message::MessageRecord> {
    if !matches!(
        recorded.observation.signal,
        LifecycleSignal::TurnStarted { .. }
            | LifecycleSignal::CompactionEnded {
                failed: false,
                echo: false,
                ..
            }
    ) || (matches!(
        recorded.observation.signal,
        LifecycleSignal::CompactionEnded { .. }
    ) && recorded.observation.prompt.is_none())
    {
        return Vec::new();
    }
    let Some(agent_id) = recorded.observation.agent_id.as_ref() else {
        return Vec::new();
    };
    let kind = agent.spec().kind_id();
    let card = crate::agents::AgentCardRef::new(
        &kind,
        agent_id,
        recorded.observation.agent_name.as_deref(),
    )
    .with_launch(recorded.observation.launch_id.as_ref());
    match store.list_messages() {
        Ok(messages) => messages
            .into_iter()
            .filter(|record| record.in_flight() && record.same_card(card))
            .collect(),
        Err(err) => {
            warn!(error = %err, "lifecycle: failed to read in-flight messages");
            Vec::new()
        }
    }
}

pub(super) struct ConfirmedPromptBatches<'a> {
    pub(super) delivered: Vec<crate::store::message::MessageRecord>,
    batches: Vec<(&'a str, std::ops::Range<usize>)>,
    rest: &'a str,
}

impl<'a> ConfirmedPromptBatches<'a> {
    pub(super) fn unconfirmed(prompt: &'a str) -> Self {
        Self {
            delivered: Vec::new(),
            batches: Vec::new(),
            rest: prompt,
        }
    }

    fn single(prompt: &'a str, delivered: Vec<crate::store::message::MessageRecord>) -> Self {
        let batches = (!prompt.is_empty())
            .then_some((prompt, 0..delivered.len()))
            .into_iter()
            .collect();
        Self {
            delivered,
            batches,
            rest: "",
        }
    }

    pub(super) fn classify<'b>(
        &'b self,
        in_flight: &[&'b crate::store::message::MessageRecord],
    ) -> Vec<crate::store::message::PromptSection<'b>> {
        // Share one in-flight pool across every batch and `rest`, excluding every record already
        // confirmed in `delivered`, so one record can answer for at most one section across a
        // multi-batch report.
        let mut unmatched: Vec<_> = in_flight
            .iter()
            .copied()
            .filter(|record| {
                !self
                    .delivered
                    .iter()
                    .any(|delivered| delivered.message_id == record.message_id)
            })
            .collect();
        let mut sections = Vec::new();
        for (text, range) in &self.batches {
            let batch = self.delivered[range.clone()].iter().collect::<Vec<_>>();
            sections.extend(crate::store::message::classify_submitted_prompt_with_pool(
                text,
                &batch,
                &mut unmatched,
            ));
        }
        if !self.rest.is_empty() {
            sections.extend(crate::store::message::classify_submitted_prompt_with_pool(
                self.rest,
                &[],
                &mut unmatched,
            ));
        }
        sections
    }
}

/// Confirm every submitted prompt batch carried in `prompt` from the front in one store commit,
/// before premise withdrawal runs, so an earlier batch cannot withdraw a later batch carried by
/// the same report and every opener reaches `record_run_delivery` together.
pub(super) fn confirm_prompt_batches<'a>(
    store: &Store,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
    workspace: &ResolvedWorkspace,
    prompt: &'a str,
) -> ConfirmedPromptBatches<'a> {
    if prompt.trim().is_empty() {
        return ConfirmedPromptBatches::unconfirmed("");
    }
    let ack = crate::store::writer::DeliveryAck::TurnStarted {
        prompt: Some(prompt),
    };
    let confirmed = confirm_sent_batches_with_ack(store, agent, recorded, workspace, ack);
    let mut delivered = Vec::new();
    let mut batches = Vec::with_capacity(confirmed.len());
    let mut last_end = 0;
    for batch in confirmed {
        let start = delivered.len();
        delivered.extend(batch.records);
        if let Some(range) = batch.prompt_range {
            last_end = range.end;
            batches.push((&prompt[range], start..delivered.len()));
        }
    }
    let rest = prompt[last_end..].trim();
    ConfirmedPromptBatches {
        delivered,
        batches,
        rest,
    }
}

pub(super) fn confirm_sent_message_for_lifecycle<'a>(
    store: &Store,
    agent: &AgentDefinition,
    recorded: &'a RecordedLifecycle,
    workspace: &ResolvedWorkspace,
) -> ConfirmedPromptBatches<'a> {
    let prompt = recorded.observation.prompt.as_deref().unwrap_or_default();
    let ack = match recorded.observation.signal {
        LifecycleSignal::TurnStarted { .. } => {
            if !prompt.trim().is_empty() {
                return confirm_prompt_batches(store, agent, recorded, workspace, prompt);
            }
            crate::store::writer::DeliveryAck::TurnStarted { prompt: None }
        }
        LifecycleSignal::Compacting
        | LifecycleSignal::CompactionEnded {
            auto: Some(_),
            failed: false,
            echo: false,
        } => crate::store::writer::DeliveryAck::Compaction,
        _ => return ConfirmedPromptBatches::unconfirmed(prompt),
    };
    let delivered = confirm_sent_batches_with_ack(store, agent, recorded, workspace, ack)
        .into_iter()
        .flat_map(|batch| batch.records)
        .collect();
    ConfirmedPromptBatches::single(prompt, delivered)
}

fn confirm_sent_batches_with_ack(
    store: &Store,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
    workspace: &ResolvedWorkspace,
    ack: crate::store::writer::DeliveryAck<'_>,
) -> Vec<crate::store::writer::ConfirmedBatch> {
    let Some(agent_id) = recorded.observation.agent_id.as_ref() else {
        return Vec::new();
    };
    let kind = agent.spec().kind_id();
    let peer = agent_state(store, agent, agent_id);
    match store.confirm_delivered_for_card_with(
        crate::agents::AgentCardRef::new(
            &kind,
            agent_id,
            recorded.observation.agent_name.as_deref(),
        )
        .with_launch(recorded.observation.launch_id.as_ref()),
        ack,
        peer.as_ref(),
        recorded.observation.launch.epoch.unwrap_or(0),
        &workspace.session_name,
        |records, selection| {
            if let Some(peer) = peer.as_ref()
                && let Err(error) = crate::harness::run::record_run_delivery(
                    store.paths(),
                    peer,
                    agent,
                    records,
                    selection,
                    &workspace.worktree_root,
                    env_run_id().as_ref(),
                )
            {
                warn!(%error, "lifecycle: failed to record run delivery");
            }
        },
    ) {
        Ok(delivered) => delivered,
        Err(err) => {
            warn!(
                agent = agent.spec().kind,
                agent_id = %agent_id,
                error = %err,
                "lifecycle: failed to confirm sent message delivery",
            );
            Vec::new()
        }
    }
}

pub(super) fn record_user_input_for_lifecycle(
    workspace: &ResolvedWorkspace,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
    opened_by_human: bool,
    state_root: Option<&std::path::Path>,
) {
    if !opened_by_human {
        return;
    }
    let record = crate::agents::spending::user_input::UserInputRecord {
        at: jiff::Timestamp::now(),
        kind: agent.spec().kind_id(),
        origin: Some(
            recorded
                .observation
                .worktree_path
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| workspace.project_root.clone()),
        ),
    };
    if let Some(state_root) = state_root {
        crate::agents::spending::user_input::append_in(state_root, &record);
    } else {
        crate::agents::spending::user_input::append(&record);
    }
}

/// `launch` is the observation's launch: it reaches the records of every session of the agent.
pub(super) fn spawn_queue_delivery_if_checkpoint(
    workspace: &ResolvedWorkspace,
    store: &Store,
    event: &crate::agents::LifecycleEvent,
    launch: Option<&crate::ids::AgentSessionId>,
) {
    spawn_queue_delivery_with(workspace, store, event, launch, spawn_refresh_detached);
}

fn spawn_queue_delivery_with(
    workspace: &ResolvedWorkspace,
    store: &Store,
    event: &crate::agents::LifecycleEvent,
    launch: Option<&crate::ids::AgentSessionId>,
    mut spawn: impl FnMut(&crate::agents::RefreshSpawn),
) {
    let delivery_checkpoint = crate::agents::DELIVERY_CHECKPOINT.contains(&event.signal);
    let condition_checkpoint = crate::agents::CONDITION_CHECKPOINT.contains(&event.signal);
    if !delivery_checkpoint && !condition_checkpoint {
        return;
    }
    let agent_id = &event.agent_id;
    let pending = match store.list_pending_messages() {
        Ok(messages) => messages,
        Err(err) => {
            debug!(
                agent = %event.kind,
                agent_id = %agent_id,
                error = %err,
                "message delivery skipped; queued messages unreadable",
            );
            return;
        }
    };
    let kind = &event.kind;
    let agent_name = event.agent_name.as_deref();
    let card = crate::agents::AgentCardRef::new(kind, agent_id, agent_name).with_launch(launch);
    if pending.iter().any(|message| {
        message.status == crate::store::message::MessageStatus::Queued
            && delivery_checkpoint
            && message
                .after
                .iter()
                .any(|condition| condition.met_at.is_none() && condition.card_ref().matches(card))
            || message.status == crate::store::message::MessageStatus::Queued
                && condition_checkpoint
                && message.when.iter().any(|condition| {
                    condition.met_at.is_none() && condition.card_ref().matches(card)
                })
    }) {
        spawn(&crate::agents::RefreshSpawn {
            args: vec![
                "--root".to_owned(),
                workspace.project_root.display().to_string(),
                "message".to_owned(),
                "sweep".to_owned(),
            ],
        });
    }
    if !delivery_checkpoint {
        return;
    }
    crate::message::spawn_queued_head(workspace, &pending, card, spawn);
}
