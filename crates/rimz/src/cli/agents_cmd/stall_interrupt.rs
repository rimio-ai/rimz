//! Detached helper for a stalled agent's once-per-turn interrupt and assist.

use anyhow::{Context, Result};
use jiff::Timestamp;
use rimz::harness::assist_log::{Assist, AssistRecord, StallInterruptOutcome};
use rimz::harness::stall_interrupt::{StallInterruptRequest, note_text, still_due};
use rimz::ids::MessageId;
use rimz::message::stall_interrupt::{StallInterruptSend, send_stall_interrupt};
use rimz::store::snapshot::find_agent;

use super::Ctx;

/// Interrupts the requested agent when fresh heartbeat state still shows the
/// same open quiet turn with no interrupt mark, then appends one assist record.
pub(super) fn run(request: StallInterruptRequest) -> Result<()> {
    let ctx = Ctx::for_workspace(request.workspace_id.clone(), Some(request.pane_id.mux()))
        .context("resolving stall-interrupt workspace")?;
    let (agents, now) = super::read_heartbeat_agents(&ctx).context("reading agent history")?;
    let Some(agent) = find_agent(&agents, request.kind.as_str(), &request.agent_id) else {
        return Ok(());
    };
    if !still_due(agent, request.quiet_since, now) {
        return Ok(());
    }
    let message_id = MessageId::new();
    let result = send_stall_interrupt(
        &ctx.workspace,
        &ctx.store,
        StallInterruptSend {
            message_id: message_id.clone(),
            agent,
            pane_id: &request.pane_id,
            quiet_since: request.quiet_since,
            text: note_text(request.stalled_after_secs),
            now,
        },
    );
    let silent_secs = now.duration_since(request.quiet_since).as_secs().max(0) as u64;
    let (outcome, error) = match &result {
        Ok(outcome) => (outcome.clone(), None),
        Err(err) => {
            let reason = err.to_string();
            (
                StallInterruptOutcome::NotSent {
                    reason: reason.clone(),
                },
                Some(reason),
            )
        }
    };
    rimz::harness::assist_log::append(&AssistRecord {
        at: Timestamp::now(),
        assist: Assist::StallInterrupt {
            kind: request.kind,
            agent_id: request.agent_id,
            label: Some(request.label),
            silent_secs,
            message_id: message_id.to_string(),
            outcome,
            error,
        },
    });
    result.context("sending stall interrupt")?;
    Ok(())
}
