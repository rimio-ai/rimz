use jiff::Timestamp;

use crate::agents::AgentState;
use crate::store::snapshot::row::{AgentCard, RowCard, SidebarRow};

pub(in crate::store::snapshot) fn row_from_agent(agent: &AgentState, now: Timestamp) -> SidebarRow {
    // `SidebarRow.status` is the *displayed* status. The seed hides permission
    // review; `project_display_status` projects it once the row knows its
    // subagents and its account's rate-limit budget (stall → `failed`,
    // spent-budget → `paused`); native prompts already live on the rollup.
    // The rollup in `snapshot.agents` always keeps the true status.
    SidebarRow {
        id: agent.agent_id.to_string(),
        name: agent.kind.to_string(),
        pane: agent.pane.clone(),
        worktree_path: agent.worktree_path.clone(),
        checkout: agent.lane_checkout().map(ToOwned::to_owned),
        worktree_branch: agent.worktree_branch.clone(),
        channel: agent.channel.clone(),
        lane: agent.lane.clone(),
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: agent.effective_last_activity(),
        card: RowCard::Agent(std::sync::Arc::new(AgentCard::from_agent(agent, now))),
    }
}
