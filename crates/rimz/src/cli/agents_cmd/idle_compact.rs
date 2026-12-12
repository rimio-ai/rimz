//! `rimz agents idle-compact` — the hidden helper the sidebar producer spawns
//! to compact an eligible idle agent through the durable message path.

use anyhow::{Context, Result, bail};
use jiff::Timestamp;

use rimz::agents::ProviderCapacity;
use rimz::config::MachineConfig;
use rimz::harness::assist_log::{Assist, AssistRecord};
use rimz::harness::cache_keepalive::SeatPolicy;
use rimz::harness::idle_compact::{IdleCompactRequest, due_compaction};
use rimz::ids::MessageId;
use rimz::message::compact::{
    CompactErr, CompactOutcome, CompactRequest, refuse_repeat, send_compact,
};
use rimz::message::send::already_compacted_at;
use rimz::store::message::MessageSender;
use rimz::store::snapshot::find_agent;

use super::Ctx;

pub fn run_idle_compact(request: IdleCompactRequest) -> Result<()> {
    let config = MachineConfig::load_lenient();
    let ctx = Ctx::for_workspace(request.workspace_id.clone(), Some(request.pane_id.mux()))?;
    let snapshot = ctx
        .published_snapshot()
        .context("reading idle-compaction delivery snapshot")?;
    let workspace = &ctx.workspace;
    let store = &ctx.store;
    let agent = find_agent(&snapshot.agents, &request.kind, &request.agent_id)
        .context("idle-compaction target agent is no longer in the rollup")?;
    let policy = SeatPolicy::load(&config, Some(&workspace.project_root));
    let now = Timestamp::now();
    let Some((_, expected_command)) = due_compaction(
        agent,
        &snapshot.agents,
        &policy,
        &config.harness,
        now,
        || ProviderCapacity::login_compaction_blocked(ctx.runtime(), agent, now),
    ) else {
        return Ok(());
    };
    if request.command != expected_command {
        bail!(
            "idle-compaction command `{}` does not match {} adapter command `{expected_command}`",
            request.command,
            request.kind
        );
    }
    let Some(occupied_tokens) = agent
        .context_fill()
        .and_then(rimz::agents::context::reading::ContextFill::tokens)
    else {
        return Ok(());
    };
    if request.occupied_tokens != occupied_tokens {
        tracing::debug!(
            producer_occupied = request.occupied_tokens,
            current_occupied = occupied_tokens,
            "idle-compaction context reading changed before helper validation",
        );
    }
    if already_compacted_at(store, agent, occupied_tokens) {
        return Ok(());
    }
    match refuse_repeat(store, agent, Timestamp::now()) {
        Ok(()) => {}
        Err(CompactErr::Compacting | CompactErr::Pending { .. } | CompactErr::Repeated { .. }) => {
            return Ok(());
        }
        Err(err) => return Err(err).context("checking idle-compaction eligibility"),
    }
    // A freeze or unload can race the snapshot; waking may also outlast the cache window.
    // An unloaded seat stays untouched (skip without waking), while a swap-frozen seat thaws.
    // The decision is the session's, so a pane holding another session of its launch is no
    // target either.
    let mut notices = Vec::new();
    let found = rimz::launcher::agent_pane::find_loaded(
        workspace,
        store,
        ctx.mux(),
        &agent.kind,
        agent.launch_key(),
        &mut notices,
    );
    crate::cli::render::room::print_notices(notices)?;
    let pane = match found {
        Ok(Some(pane)) if rimz::launcher::swap::held_by(&pane, agent) => pane,
        Ok(None) => return Ok(()),
        _ => bail!("idle-compaction target pane is no longer bound to the agent"),
    };
    let snapshot = ctx
        .published_snapshot()
        .context("rereading idle-compaction delivery snapshot after wake")?;
    let agent = find_agent(&snapshot.agents, &request.kind, &request.agent_id)
        .context("idle-compaction target agent is no longer in the rollup")?;
    let (Some(occupied_tokens), Some(last_request_at)) = (
        agent
            .context_fill()
            .and_then(rimz::agents::context::reading::ContextFill::tokens),
        agent.last_request_at(),
    ) else {
        return Ok(());
    };
    let now = Timestamp::now();
    let Some((window, expected_command)) = due_compaction(
        agent,
        &snapshot.agents,
        &policy,
        &config.harness,
        now,
        || ProviderCapacity::login_compaction_blocked(ctx.runtime(), agent, now),
    ) else {
        return Ok(());
    };
    let idle_secs = now.as_second() - last_request_at.as_second();
    let message_id = MessageId::new();
    let outcome = send_compact(
        workspace,
        store,
        CompactRequest {
            premises: rimz::store::message::Premise::NONE,
            idle: true,
            message_id: message_id.clone(),
            agent,
            pane_id: pane.pane_id,
            command: expected_command,
            sender: MessageSender::System,
            automated: true,
            continue_text: None,
            hard: false,
        },
    );
    let delivery_error = match &outcome {
        Ok(CompactOutcome::Sent { .. }) => None,
        Ok(CompactOutcome::Queued { .. }) => Some("compaction delivery gate closed".to_owned()),
        Err(err) => Some(err.to_string()),
    };
    append_assist(
        &request.label,
        request.kind,
        request.agent_id,
        idle_secs,
        Some(window.fire_after.as_secs()),
        occupied_tokens,
        &message_id,
        matches!(outcome, Ok(CompactOutcome::Sent { .. })),
        delivery_error,
    );
    outcome.context("sending idle-compaction command")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_assist(
    label: &str,
    kind: rimz::ids::AgentKind,
    agent_id: rimz::ids::AgentSessionId,
    idle_secs: i64,
    idle_after_secs: Option<u64>,
    occupied_tokens: u64,
    message_id: &rimz::ids::MessageId,
    delivered: bool,
    error: Option<String>,
) {
    rimz::harness::assist_log::append(&AssistRecord {
        at: Timestamp::now(),
        assist: Assist::IdleCompact {
            kind,
            agent_id,
            label: Some(label.to_owned()),
            idle_secs: idle_secs.max(0) as u64,
            idle_after_secs,
            occupied_tokens,
            message_id: message_id.to_string(),
            delivered,
            error,
        },
    });
}
