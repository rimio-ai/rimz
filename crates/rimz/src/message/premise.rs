//! Whether a queued message's premises still hold: the record's row premises, then the
//! subjects only the harness or the queue can read (a linked run, a fleet digest's or team
//! result's joins, a team stage visit, a provider-limit park, the original of a "still queued"
//! warning, the compaction command a continue follows). The write check calls it on every
//! batch member under the pane lock; a delivery attempt calls it once on its head before
//! candidacy, since the write path wakes a hibernated receiver before it reaches the write
//! check. The turn-start clear and each subject's owner
//! withdraw through `Store::withdraw_messages` with the row-only half.

use jiff::Timestamp;

use crate::Store;
use crate::agents::AgentState;
use crate::store::message::{HarnessNotice, MessageRecord, MessageSender, MessageStatus, Premise};
use crate::store::run::RunStoreErr;
use crate::workspace::ResolvedWorkspace;

/// Withdraw `message` before a delivery attempt claims it when a premise already broke, judged
/// against its card's live row; whether it was withdrawn. A record without premises reads nothing.
pub(super) fn withdraw_before_candidacy(
    workspace: &ResolvedWorkspace,
    store: &Store,
    message: &MessageRecord,
) -> crate::store::Result<bool> {
    if !message.carries_premise() {
        return Ok(false);
    }
    let rows = store.audit_rows()?;
    let holders = crate::agents::state::LaunchHolders::new(rows.iter());
    // With its context, activity heartbeat, sign-in, and budget park, as the write check reads it:
    // the hand-off premise reads occupancy, rest status, and cache warmth.
    let now = Timestamp::now();
    let row = store
        .rows_with_live_context(rows.iter().find(|agent| {
            message.same_agent_card(agent) && agent.ended_at.is_none() && !holders.replaced(agent)
        }))
        .into_iter()
        .next()
        .map(|row| super::delivery_row(workspace, store, row.into_owned(), now));
    let Some(reason) = broken(store, message, row.as_ref(), now)? else {
        return Ok(false);
    };
    let withdrawn = store.withdraw_messages(&workspace.session_name, |live| {
        (live.message_id == message.message_id).then(|| reason.clone())
    })?;
    Ok(!withdrawn.is_empty())
}

/// The first premise of `message` that no longer holds, as its withdrawal reason. `row` is the
/// receiver's live row as read under the pane lock. A subject that cannot be read holds.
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

/// The withdrawal reason of a continue whose compaction command ended without reaching the
/// pane, looked up in the whole queue and history. A command still in the queue, or one no
/// record holds, keeps it; one that was typed keeps it whether or not a compaction hook confirmed
/// it.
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

/// The withdrawal reason of a continue whose provider-limit park closed or was replaced.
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

/// The withdrawal reason of a notice about a run that ended or is gone, of a deadline stop whose
/// open run no longer holds the claimed stop rung (`harness::deadline::stop_claimed`), or of a
/// result-file run's reminder notice that its run no longer waits on.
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
