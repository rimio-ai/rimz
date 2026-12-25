use jiff::Timestamp;

use crate::Store;
use crate::agents::AgentState;
use crate::store::message::{HarnessNotice, MessageRecord, MessageSender, MessageStatus, Premise};
use crate::store::run::RunStoreErr;
use crate::workspace::ResolvedWorkspace;

pub(super) fn withdraw(
    workspace: &ResolvedWorkspace,
    store: &Store,
    message_id: &crate::ids::MessageId,
    reason: &str,
) -> crate::store::Result<bool> {
    let withdrawn = store.withdraw_messages(&workspace.session_name, |live| {
        (live.message_id == *message_id).then(|| reason.to_owned())
    })?;
    Ok(!withdrawn.is_empty())
}

pub(super) fn withdraw_before_candidacy(
    workspace: &ResolvedWorkspace,
    store: &Store,
    message: &MessageRecord,
) -> crate::store::Result<bool> {
    if !message.carries_premise() {
        return Ok(false);
    }
    let rows = store.audit_rows()?;
    let now = Timestamp::now();
    let row = super::live_holder_row(store, message, rows.iter()).map(|mut row| {
        super::attach_delivery_judgments(workspace, store, &mut row, now);
        row
    });
    let Some(reason) = broken(store, message, row.as_ref(), now)? else {
        return Ok(false);
    };
    withdraw(workspace, store, &message.message_id, &reason)
}

pub(super) fn broken(
    store: &Store,
    message: &MessageRecord,
    row: Option<&AgentState>,
    now: Timestamp,
) -> crate::store::Result<Option<String>> {
    if let Some(reason) = message.broken_row_premise(row, now) {
        return Ok(Some(reason));
    }
    let cache_lifetime = |row: &AgentState| {
        crate::config::MachineConfig::load_lenient()
            .harness
            .prompt_cache_lifetime(row)
    };
    if let Some(reason) = row.and_then(|row| message.lapsed_hand_off(row, cache_lifetime, now)) {
        return Ok(Some(reason));
    }
    if matches!(&message.sender, MessageSender::Harness { notice } if notice.awaits_join())
        && crate::harness::run::report::digest_fully_joined(store.paths(), &message.message_id)?
    {
        return Ok(Some("joined before delivery".to_owned()));
    }
    if message
        .premises
        .iter()
        .any(|premise| matches!(premise, Premise::StillQueued { .. }))
    {
        let live = store.list_messages()?;
        let waiting = |original: &crate::ids::MessageId| {
            live.iter().any(|record| {
                record.message_id == *original
                    && matches!(
                        record.status,
                        MessageStatus::Queued | MessageStatus::Claimed
                    )
            })
        };
        if let Some(reason) = message.outlived_original(waiting) {
            return Ok(Some(reason));
        }
    }
    if let Some(reason) = unsent_command(store, message)? {
        return Ok(Some(reason));
    }
    if let Some(reason) = ended_park(store, message, row) {
        return Ok(Some(reason));
    }
    if let Some(reason) = ended_run(store, message) {
        return Ok(Some(reason));
    }
    Ok(message.premises.iter().find_map(|premise| {
        let Premise::StageVisit { checkout, .. } = premise else {
            return None;
        };
        let zone = crate::config::MachineConfig::load_time_zone_lenient();
        let run = crate::harness::scratch::board_run(checkout, &zone)?;
        message.ended_stage_visit(checkout, &run.stage.name, run.stage_started_at)
    }))
}

pub(super) fn unsent_command(
    store: &Store,
    message: &MessageRecord,
) -> crate::store::Result<Option<String>> {
    let Some(command_id) = &message.follows_command else {
        return Ok(None);
    };
    Ok(
        crate::store::message::read_record(store.paths(), command_id)?
            .filter(|command| command.status.is_terminal())
            .filter(|command| command.last_sent_at.is_none() && command.delivered_at.is_none())
            .map(|command| {
                format!(
                    "compaction {command_id} {} before it was typed",
                    command.status
                )
            }),
    )
}

fn ended_park(store: &Store, message: &MessageRecord, row: Option<&AgentState>) -> Option<String> {
    let parked_since = message.premises.iter().find_map(|premise| match premise {
        Premise::ProviderPark { parked_since } => Some(*parked_since),
        _ => None,
    })?;
    let (kind, agent_id) = row.map_or((&message.kind, &message.agent_id), |row| {
        (&row.kind, &row.agent_id)
    });
    let open = crate::harness::auto_continue::park_episode_open(
        store.runtime_paths(),
        kind,
        agent_id,
        parked_since,
    );
    (!open).then(|| "provider-limit park closed before delivery".to_owned())
}

fn ended_run(store: &Store, message: &MessageRecord) -> Option<String> {
    let run_id = message.about_run.as_ref()?;
    match crate::harness::run::load(store.paths(), run_id) {
        Ok(run) if run.status.is_terminal() => {
            Some(format!("child run {} before delivery", run.status.as_str()))
        }
        Ok(run)
            if matches!(
                message.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::Deadline
                }
            ) && !crate::harness::deadline::stop_claimed(&run) =>
        {
            Some("deadline stop superseded before delivery".to_owned())
        }
        Ok(run)
            if run.result_file.is_some()
                && message.sender == MessageSender::System
                && run.pending_result_reminder() != Some(&message.message_id) =>
        {
            Some("result reminder spent before delivery".to_owned())
        }
        Ok(_) => None,
        Err(RunStoreErr::NotFound(_)) => Some("child run gone before delivery".to_owned()),
        Err(error) => {
            tracing::warn!(
                message_id = %message.message_id,
                %run_id,
                %error,
                "delivering notice: cannot read linked run"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests;
