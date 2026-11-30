use std::sync::Arc;

use super::*;
use crate::agents::state::StallInterruptMark;
use crate::agents::{AgentState, AgentStatus};
use crate::ids::MessageId;
use crate::store::snapshot::SidebarSubAgent;

fn ts(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).unwrap()
}

fn running_agent(kind: &str, id: &str, name: &str, pane: &str, quiet_secs: i64) -> AgentState {
    let mut agent = crate::testkit::agent_state(kind, id, ts(quiet_secs));
    agent.name = Some(name.to_owned());
    agent.status = AgentStatus::Running;
    agent.turn_started_at = Some(ts(quiet_secs));
    agent.worktree_path = Some("/repo".to_owned());
    let command = if kind == "antigravity" { "agy" } else { kind };
    agent.pane = Some(
        serde_json::from_value(serde_json::json!({
            "pane_id": format!("tmux:{pane}"),
            "session_name": "test",
            "command": command,
            "cwd": "/repo",
        }))
        .unwrap(),
    );
    agent
}

fn mark_card_stalled(snapshot: &mut SidebarSnapshot, id: &str) {
    let mut matched = false;
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        for row in Arc::make_mut(&mut group.rows) {
            if row.id == id
                && let Some(card) = row.as_agent_mut()
            {
                card.stalled = true;
                matched = true;
            }
        }
    }
    assert!(matched, "expected sidebar row for {id}");
}

fn make_snapshot(agents: Vec<AgentState>, now: i64) -> SidebarSnapshot {
    let panes = agents
        .iter()
        .filter_map(|agent| agent.pane.clone())
        .collect();
    let workspace = WorkspaceId::from_project_root(std::path::Path::new("/repo"));
    SidebarSnapshot::build_with_agents(workspace, agents, ts(now)).with_live_panes(panes, None)
}

fn nested_stalled(agent: &AgentState, provider_native: bool) -> SidebarSubAgent {
    serde_json::from_value(serde_json::json!({
        "id": agent.agent_id,
        "kind": agent.kind,
        "name": agent.name.as_deref().unwrap_or(agent.kind.as_str()),
        "provider_native": provider_native,
        "status": "failed",
        "stalled": true,
        "last_activity": agent.last_activity,
        "quiet_since": agent.quiet_since(),
    }))
    .unwrap()
}

fn evaluate(
    snapshot: &SidebarSnapshot,
    config: &MachineConfig,
    now: i64,
) -> Vec<StallInterruptRequest> {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(snapshot.workspace_id.clone(), dir.path()).unwrap();
    let mut requests = Vec::new();
    interrupt_stalled_agents_with(snapshot, &runtime, config, ts(now), |request| {
        requests.push(request.clone());
        true
    });
    requests
}

#[test]
fn selects_stalled_cards_and_nested_launched_children_with_default_flag() {
    let root = running_agent("antigravity", "sess-root", "bold-pillar", "%1", 1_000);
    let mut child = running_agent("codex", "sess-child", "calm-fox", "%2", 1_050);
    child.parent_agent_id = Some(root.agent_id.clone());
    child.launch_depth = Some(1);

    let mut snapshot = make_snapshot(vec![root.clone(), child.clone()], 2_000);
    mark_card_stalled(&mut snapshot, "sess-root");

    // Put the launched child as a nested stalled entry under root (not its own top-level row).
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        Arc::make_mut(&mut group.rows).retain(|row| row.id != "sess-child");
        for row in Arc::make_mut(&mut group.rows) {
            if row.id == "sess-root"
                && let Some(card) = row.as_agent_mut()
            {
                card.sub_agents.retain(|sub| sub.id != "sess-child");
                card.sub_agents.push(nested_stalled(&child, false));
            }
        }
    }

    let config = MachineConfig::default();
    let requests = evaluate(&snapshot, &config, 2_000);
    assert_eq!(
        requests
            .iter()
            .map(|r| (
                r.kind.as_str(),
                r.agent_id.as_str(),
                r.pane_id.as_str(),
                r.quiet_since,
                r.stalled_after_secs,
            ))
            .collect::<Vec<_>>(),
        vec![
            ("antigravity", "sess-root", "tmux:%1", ts(1_000), 900),
            ("codex", "sess-child", "tmux:%2", ts(1_050), 900),
        ]
    );
}

#[test]
fn skips_flag_off_non_stalled_provider_native_non_running_marked_and_paneless() {
    let ok = running_agent("codex", "sess-ok", "alpha", "%1", 1_000);
    let not_stalled = running_agent("codex", "sess-fresh", "beta", "%2", 1_900);
    let mut resting = running_agent("codex", "sess-rest", "gamma", "%3", 1_000);
    resting.status = AgentStatus::Success;
    let mut marked = running_agent("codex", "sess-marked", "delta", "%4", 1_000);
    marked.stall_interrupt = Some(StallInterruptMark {
        message_id: MessageId::new(),
        queued_at: ts(1_950),
        typed_at: None,
        settled_at: None,
    });
    let paneless = running_agent("codex", "sess-nopane", "epsilon", "%6", 1_000);
    let mut native = running_agent("claude", "sess-native", "zeta", "%5", 1_000);
    native.parent_agent_id = Some(ok.agent_id.clone());

    let mut snapshot = make_snapshot(
        vec![
            ok.clone(),
            not_stalled.clone(),
            resting.clone(),
            marked.clone(),
            paneless.clone(),
            native.clone(),
        ],
        2_000,
    );
    // Drop `sess-nopane` from live panes while keeping its stalled row so the live-pane guard runs.
    Arc::make_mut(&mut snapshot.agent_panes)
        .retain(|pane| pane.agent_id.as_deref() != Some("sess-nopane"));

    for id in ["sess-ok", "sess-rest", "sess-marked", "sess-nopane"] {
        mark_card_stalled(&mut snapshot, id);
    }
    // Native child is stalled as a nested entry under `ok`.
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        Arc::make_mut(&mut group.rows).retain(|row| row.id != "sess-native");
        for row in Arc::make_mut(&mut group.rows) {
            if row.id == "sess-ok"
                && let Some(card) = row.as_agent_mut()
            {
                card.sub_agents.retain(|sub| sub.id != "sess-native");
                card.sub_agents.push(nested_stalled(&native, true));
            }
        }
    }

    let enabled = evaluate(&snapshot, &MachineConfig::default(), 2_000);
    assert_eq!(
        enabled
            .iter()
            .map(|r| r.agent_id.as_str())
            .collect::<Vec<_>>(),
        vec!["sess-ok"],
        "only the stalled, running, unmarked, pane-backed non-native agent is selected"
    );

    let mut off = MachineConfig::default();
    off.harness.stall_nudge = false;
    assert!(
        evaluate(&snapshot, &off, 2_000).is_empty(),
        "stall_nudge = false spawns nothing"
    );
}

#[test]
fn deduplicates_agent_appearing_as_both_row_and_nested_entry() {
    let parent = running_agent("claude", "sess-parent", "lead", "%1", 1_900);
    let mut child = running_agent("codex", "sess-both", "worker", "%2", 1_000);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.launch_depth = Some(1);

    let mut snapshot = make_snapshot(vec![parent.clone(), child.clone()], 2_000);
    // Ensure `sess-both` appears both as its own stalled card row and as a nested stalled entry.
    let mut row_present = false;
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        if group.rows.iter().any(|row| row.id == "sess-both") {
            row_present = true;
        }
    }
    if !row_present {
        let mut child_only = make_snapshot(vec![child.clone()], 2_000);
        mark_card_stalled(&mut child_only, "sess-both");
        let child_row = child_only.worktree_groups[0].rows[0].clone();
        Arc::make_mut(&mut Arc::make_mut(&mut snapshot.worktree_groups)[0].rows).push(child_row);
    } else {
        mark_card_stalled(&mut snapshot, "sess-both");
    }
    for group in Arc::make_mut(&mut snapshot.worktree_groups) {
        for row in Arc::make_mut(&mut group.rows) {
            if row.id == "sess-parent"
                && let Some(card) = row.as_agent_mut()
            {
                card.sub_agents.retain(|sub| sub.id != "sess-both");
                card.sub_agents.push(nested_stalled(&child, false));
            }
        }
    }

    let requests = evaluate(&snapshot, &MachineConfig::default(), 2_000);
    assert_eq!(
        requests
            .iter()
            .map(|r| r.agent_id.as_str())
            .collect::<Vec<_>>(),
        vec!["sess-both"],
        "an agent present both as a card row and a nested entry gets one request per pass"
    );
}

#[test]
fn paces_same_agent_for_sixty_seconds_and_retries_failed_spawn() {
    let agent = running_agent("codex", "sess-paced", "worker", "%1", 1_000);
    let mut snapshot = make_snapshot(vec![agent.clone()], 2_000);
    mark_card_stalled(&mut snapshot, "sess-paced");

    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(snapshot.workspace_id.clone(), dir.path()).unwrap();
    let config = MachineConfig::default();

    let mut attempts = 0;
    interrupt_stalled_agents_with(&snapshot, &runtime, &config, ts(2_000), |_| {
        attempts += 1;
        false
    });
    assert_eq!(attempts, 1);
    assert!(
        !runtime.live_path("stall-interrupt").exists(),
        "a failed spawn writes no pacing file"
    );

    let mut fired = Vec::new();
    for now in [2_000, 2_030, 2_059, 2_060] {
        let mut count = 0;
        interrupt_stalled_agents_with(&snapshot, &runtime, &config, ts(now), |_| {
            count += 1;
            true
        });
        fired.push(count);
    }
    assert_eq!(
        fired,
        vec![1, 0, 0, 1],
        "paced for 60s after a successful spawn"
    );
}

#[test]
fn note_text_names_configured_window_and_required_facts() {
    let text = note_text(900);
    assert!(text.contains("15m"), "{text}");
    assert!(text.contains("interrupted"), "{text}");
    assert!(text.contains("rimz shell -- <cmd>"), "{text}");
    assert!(text.contains("shell"), "{text}");
    assert!(
        text.contains("check") && text.contains("still be running"),
        "{text}"
    );
    let custom = note_text(300);
    assert!(custom.contains("5m"), "{custom}");
}
