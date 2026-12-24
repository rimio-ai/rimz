use crate::agents::state::project_display;
use crate::store::snapshot::row::SidebarRow;

use super::AgentProjectionIndex;
use super::subagents::DelegatedChildren;

/// Project each agent row's *displayed* status from its seeded card, its
/// child-folded clock, its live subagents, delegated parks, and waiting
/// subagents, and its source agent, through the rung order
/// `agents::state::project_display` holds.
pub(super) fn project_display_status(
    rows: &mut [SidebarRow],
    index: &AgentProjectionIndex<'_>,
    delegated: &DelegatedChildren,
) {
    for row in rows.iter_mut() {
        let last_activity = row.last_activity;
        let key = row.session_key();
        let source_agent = index.root(&key);
        let Some(agent) = row.as_agent_mut() else {
            continue;
        };
        let has_live_child = agent
            .sub_agents
            .iter()
            .any(|child| child.holds_parent_turn());
        let delegated_park = delegated
            .parks
            .get(&key)
            .map(|(status, label)| (*status, label.as_str()));
        let delegated_wait = delegated.waits.get(&key);
        // A launched child rendered as its own row has no root source; only waiting resolution,
        // its turn start, the no-request rung, the stall rung's quiet clock and spent login, the
        // refusal step, and its raised ask read its own state, and every other rung keeps what it
        // sees without one.
        project_display(
            source_agent,
            source_agent.or_else(|| index.launched(&key)),
            &mut agent.status,
            &mut agent.stalled,
            &mut agent.phase,
            &mut agent.turn_error_label,
            &mut agent.overlay_raised_at,
            &mut agent.ask_detail,
            &mut agent.extra_questions,
            &mut agent.permission_tool,
            &mut agent.plan_excerpt,
            &mut agent.delegated_wait,
            agent.context.as_ref(),
            last_activity,
            agent.tool_repeat.as_ref(),
            has_live_child,
            delegated_park,
            delegated_wait,
            index.demotion,
            index.now,
            index.windows.stalled_after_secs,
            index.windows.no_request_after_secs,
            index.windows.tool_repeat_attention_after,
        );
    }
}
