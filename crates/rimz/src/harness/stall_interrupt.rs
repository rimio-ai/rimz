//! Once-per-turn interrupt selector for agents painted stalled in the host pass.
//!
//! Read-only on the store: durable queueing, pane writes, and assists belong to
//! the detached `agents stall-interrupt` helper, outside the sidebar import graph.

use std::collections::HashSet;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::RuntimePaths;
use crate::agents::{AgentState, AgentStatus};
use crate::config::MachineConfig;
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::ids::{AgentKind, AgentSessionId, PaneId, WorkspaceId};
use crate::store::snapshot::SidebarSnapshot;

// Matches ceiling compaction: a minute gives one helper run time to settle
// before another spawns, while the durable mark and premise guard the send.
const RESPAWN_THROTTLE: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
struct FireRecord {
    fired_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StallInterruptRequest {
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub pane_id: PaneId,
    pub label: String,
    pub quiet_since: Timestamp,
    pub stalled_after_secs: u64,
}

/// Whether `agent` still holds the same open quiet turn without an interrupt
/// mark when the detached helper rechecks fresh heartbeat state.
pub fn still_due(agent: &AgentState, quiet_since: Timestamp, now: Timestamp) -> bool {
    agent.ended_at.is_none()
        && agent.effective_status(now) == AgentStatus::Running
        && agent.quiet_since() == quiet_since
        && agent.stall_interrupt.is_none()
}

/// The note sent to an agent after RimZ interrupts its stalled turn.
pub fn note_text(stalled_after_secs: u64) -> String {
    let window = crate::store::message::format_dwell(stalled_after_secs);
    format!(
        "Your turn showed no activity for {window}, so RimZ interrupted it. \
         The interrupted call may still be running or may have partly run; check its effects \
         before repeating it. \
         Commands that can run longer than {window} belong under `rimz shell -- <cmd>` \
         (or the `shell` tool if you have one)."
    )
}

fn spawn_stall_interrupt(runtime: &RuntimePaths, request: &StallInterruptRequest) -> bool {
    let args = crate::child_process::agent_helper_argv("stall-interrupt", request);
    if let Err(error) =
        crate::child_process::spawn_detached_rimz(runtime, args, "agent-stall-interrupt")
    {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            tags.operation = "stall_interrupt.spawn",
            %error,
            "sidebar: failed to spawn stall-interrupt helper",
        );
        return false;
    }
    true
}

pub(crate) fn interrupt_stalled_agents(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    config: &MachineConfig,
) {
    interrupt_stalled_agents_with(snapshot, runtime, config, Timestamp::now(), |request| {
        spawn_stall_interrupt(runtime, request)
    });
}

fn interrupt_stalled_agents_with(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    config: &MachineConfig,
    now: Timestamp,
    mut spawn: impl FnMut(&StallInterruptRequest) -> bool,
) {
    if !config.harness.stall_nudge {
        return;
    }
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for group in snapshot.worktree_groups.iter() {
        for row in group.rows.iter() {
            let Some(card) = row.as_agent() else {
                continue;
            };
            if card.stalled && seen.insert((row.name.as_str(), row.id.as_str())) {
                candidates.push((row.name.as_str(), row.id.as_str()));
            }
            for child in &card.sub_agents {
                if !child.provider_native
                    && child.stalled
                    && seen.insert((child.kind.as_str(), child.id.as_str()))
                {
                    candidates.push((child.kind.as_str(), child.id.as_str()));
                }
            }
        }
    }
    if candidates.is_empty() {
        return;
    }
    let stalled_after_secs = u64::from(config.agents.attention.stalled_after_secs.get());
    let mut peers = None;
    for (kind, id) in candidates {
        let agent_id = AgentSessionId::from(id);
        let Some(agent) = crate::store::snapshot::find_agent(&snapshot.agents, kind, &agent_id)
        else {
            continue;
        };
        if agent.ended_at.is_some()
            || agent.effective_status(snapshot.now) != AgentStatus::Running
            || agent.stall_interrupt.is_some()
        {
            continue;
        }
        let Some(pane_id) = snapshot.live_agent_pane(&agent.kind, &agent.agent_id) else {
            continue;
        };
        let path = runtime.live_path("stall-interrupt").join(format!(
            "{}.json",
            crate::store::sidecar::digest(agent.kind.as_str(), agent.agent_id.as_str())
        ));
        let record = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<FireRecord>(&bytes).ok());
        if record.is_some_and(|record| {
            now.duration_since(record.fired_at).as_secs() < RESPAWN_THROTTLE.as_secs() as i64
        }) {
            continue;
        }
        let peers = peers.get_or_insert_with(|| crate::address::addressable_agents(snapshot));
        let request = StallInterruptRequest {
            workspace_id: runtime.workspace_id.clone(),
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id,
            label: crate::address::agent_handle(agent, peers, false),
            quiet_since: agent.quiet_since(),
            stalled_after_secs,
        };
        if !spawn(&request) {
            continue;
        }
        if let Err(error) = write_temp_then_rename_cache(&path, &FireRecord { fired_at: now }) {
            tracing::warn!(
                tags.operation = "stall_interrupt.write_fire_record",
                %error,
                "sidebar: failed to record stall-interrupt pacing",
            );
        }
    }
}

#[cfg(test)]
mod tests;
