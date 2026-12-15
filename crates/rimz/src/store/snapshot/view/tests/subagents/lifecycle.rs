use super::*;
use crate::agents::AgentLifecycleObservation;
use crate::store::event::EventEnvelope;
use crate::store::snapshot::SidebarSubAgent;

#[test]
fn launched_child_ended_mid_turn_projects_failed_and_frees_its_parent() {
    let at = |seconds| epoch() + std::time::Duration::from_secs(seconds);
    let event = |seconds, event_type, params| {
        let mut event = EventEnvelope::new(
            workspace(),
            "session",
            "codex",
            "agent-hook",
            event_type,
            params,
        );
        event.timestamp = at(seconds);
        event
    };
    let events = [
        event(
            0,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "parent-session",
                "pane_id": "tmux:%1",
                "worktree_path": "/repo/main",
                "signal": { "signal": "registered" },
            }),
        ),
        event(
            10,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "parent-session",
                "signal": { "signal": "turn_started" },
            }),
        ),
        event(
            20,
            "agent.launched",
            serde_json::json!({
                "agent_id": "child-session",
                "agent_name": "deft-dock",
                "state": "bound",
                "pane_id": "tmux:%2",
                "worktree_path": "/repo/main",
                "parent_agent_id": "parent-session",
                "parent_agent_kind": "codex",
                "launch_depth": 1,
            }),
        ),
        event(
            21,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "child-session",
                "signal": { "signal": "registered" },
            }),
        ),
        event(
            25,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "child-session",
                "signal": { "signal": "tool_used", "mutates": false, "edits": false },
            }),
        ),
        event(
            30,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "parent-session",
                "signal": {
                    "signal": "turn_ended",
                    "errored": false,
                    "parked_on_background": false,
                },
            }),
        ),
        event(
            40,
            "agent.lifecycle",
            serde_json::json!({
                "event_name": "rimz.agent-ended",
                "agent_id": "child-session",
                "signal": { "signal": "ended" },
            }),
        ),
    ];

    let before_child_ended = reduce_agent_states(&events[..events.len() - 1]);
    let snapshot = SidebarSnapshot::build_with_agents(workspace(), before_child_ended, at(35))
        .with_live_panes(
            vec![
                pane("%1", "codex", "/repo/main"),
                pane("%2", "codex", "/repo/main"),
            ],
            None,
        );
    let parent = row(&snapshot, "parent-session").as_agent().unwrap();
    assert_eq!(parent.status, AgentStatus::Running);
    assert_eq!(parent.phase, TurnPhase::Idle);
    assert!(
        parent
            .current_sub_agents()
            .any(SidebarSubAgent::holds_parent_turn)
    );

    let agents = reduce_agent_states(&events);
    let child = agents
        .iter()
        .find(|agent| agent.agent_id == "child-session")
        .expect("launched child remains in the rollup");
    assert!(child.is_launched_child());
    assert_eq!(child.ended_at, Some(at(40)));
    assert_eq!(child.registered_at, Some(at(20)));

    for now in [at(40), at(40 + 3600)] {
        let snapshot = SidebarSnapshot::build_with_agents(workspace(), agents.clone(), now)
            .with_live_panes(vec![pane("%1", "codex", "/repo/main")], None);
        assert_eq!(rows(&snapshot).len(), 1, "now={now}");
        let parent = row(&snapshot, "parent-session");
        let children = parent.sub_agents();
        assert_eq!(children.len(), 1, "ended child stays visible at {now}");
        assert_eq!(children[0].id, "child-session");
        assert_eq!(children[0].status, AgentStatus::Failed, "now={now}");
        assert_eq!(children[0].elapsed_secs, Some(20), "now={now}");
        assert_eq!(parent.status(), Some(AgentStatus::Success), "now={now}");
    }
}

#[test]
fn pi_session_envelopes_and_bridge_events_converge_on_one_rich_child() {
    for bridge_first in [true, false] {
        let mut parent = AgentLifecycleObservation::new(
            Some("parent-session".into()),
            LifecycleSignal::Registered,
        );
        parent.worktree_path = Some("/repo/main".to_owned());

        let mut child_start = AgentLifecycleObservation::new(
            Some("child-session".into()),
            LifecycleSignal::Registered,
        );
        child_start.launch.model = Some("gpt-5.6-sol".to_owned());
        child_start.launch.effort = Some("xhigh".to_owned());
        child_start
            .usage
            .set_call_split(Some(12_345), None, None, None);

        let mut child_settled = AgentLifecycleObservation::new(
            Some("child-session".into()),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        );
        child_settled.launch.model = Some("gpt-5.6-sol".to_owned());
        child_settled.launch.effort = Some("xhigh".to_owned());
        child_settled
            .usage
            .set_call_split(Some(12_345), None, None, None);

        let mut bridge = AgentLifecycleObservation::new(
            Some("child-session".into()),
            LifecycleSignal::SubagentStarted,
        );
        bridge.parent_agent_id = Some("parent-session".into());
        bridge.task = Some("general-purpose: inspect the bridge".to_owned());

        let event = |event_name, observation| {
            let mut event = EventEnvelope::agent_lifecycle(
                workspace(),
                "session",
                "pi",
                event_name,
                &observation,
            );
            event.timestamp = epoch();
            event
        };
        let parent = event("session_start", parent);
        let child_start = event("session_start", child_start);
        let child_settled = event("agent_settled", child_settled);
        let adoption = event("SubagentAdopted", bridge.clone());
        let bridge = event("subagent_started", bridge);
        let events = if bridge_first {
            vec![parent, bridge, child_start, child_settled]
        } else {
            vec![parent, child_start, bridge, adoption, child_settled]
        };

        let agents = reduce_agent_states(&events);
        assert_eq!(
            agents
                .iter()
                .filter(|agent| agent.agent_id == "child-session")
                .count(),
            1,
            "bridge_first={bridge_first}",
        );
        let snapshot = room_with_agent_panes(agents);
        assert_eq!(rows(&snapshot).len(), 1, "bridge_first={bridge_first}");
        let children = row(&snapshot, "parent-session").sub_agents();
        assert_eq!(children.len(), 1, "bridge_first={bridge_first}");
        assert_eq!(children[0].id, "child-session");
        assert_eq!(children[0].model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(children[0].effort.as_deref(), Some("xhigh"));
        assert_eq!(
            children[0].tokens,
            Some(crate::store::snapshot::SubAgentTokens::Window(12_345))
        );
    }
}

#[test]
fn sub_agent_nests_under_parent_and_orphans_drop() {
    let parent = agent("claude", "sess-root", AgentStatus::Running, 100);
    let child = child_state("sess-root", "child-1", AgentStatus::Running, 5);
    // Only the parent built a row; the paneless child attaches onto it.
    let mut rows = vec![row_from_agent(&parent, epoch())];
    attach_sub_agents(&mut rows, &[parent.clone(), child], epoch());
    assert_eq!(rows.len(), 1, "the child is never its own top-level row");
    assert_eq!(rows[0].sub_agents().len(), 1);
    assert_eq!(rows[0].sub_agents()[0].id, "child-1");
    assert_eq!(rows[0].sub_agents()[0].name, "Explore");

    let child = child_state("missing-parent", "child-1", AgentStatus::Running, 5);
    let mut rows: Vec<SidebarRow> = Vec::new();
    attach_sub_agents(&mut rows, &[child], epoch());
    assert!(rows.is_empty(), "a child with no parent row never renders");
}

#[test]
fn prior_children_do_not_lift_parent_attention() {
    for status in [AgentStatus::Failed, AgentStatus::Waiting] {
        let mut parent = agent("claude", "sess-root", AgentStatus::Idle, 100);
        parent.user_turn_started_at = Some(ago(30));
        let child = child_state("sess-root", "child-1", status, 60);
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent_row = row(&snapshot, "sess-root");
        assert_eq!(parent_row.attention_status(), Some(AgentStatus::Idle));
        let card = parent_row.as_agent().unwrap();
        assert_eq!(card.current_sub_agents().count(), 0);
        if status == AgentStatus::Failed {
            assert_eq!(card.sub_agents.len(), 1);
            assert!(card.sub_agents[0].prior_turn);
        } else {
            assert!(
                card.sub_agents.is_empty(),
                "old waiting children are not finished history"
            );
        }
        assert!(
            !snapshot.worktree_groups[0]
                .status_counts
                .iter()
                .any(|count| {
                    matches!(count.status, AgentStatus::Waiting | AgentStatus::Failed)
                })
        );
        let published: SidebarSnapshot =
            serde_json::from_value(serde_json::to_value(&snapshot).unwrap()).unwrap();
        assert_eq!(
            row(&published, "sess-root").attention_status(),
            Some(AgentStatus::Idle)
        );
    }
}

#[test]
fn reopened_child_whose_turn_had_started_is_not_reported_silent() {
    let at = |secs: u64| epoch() + std::time::Duration::from_secs(secs);
    let event = |secs: u64, event_type: &str, params: serde_json::Value| {
        let mut envelope = EventEnvelope::new(
            workspace(),
            "session",
            "codex",
            "agent-hook",
            event_type,
            params,
        );
        envelope.timestamp = at(secs);
        envelope
    };
    let parent_events = [
        event(
            0,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "pane_id": "tmux:%1",
                "worktree_path": "/repo/main",
                "signal": { "signal": "registered" },
            }),
        ),
        event(
            5,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "root",
                "signal": { "signal": "turn_started" },
            }),
        ),
    ];
    let launch_and_register = |child_id: &str| {
        vec![
            event(
                10,
                "agent.launched",
                serde_json::json!({
                    "agent_id": child_id,
                    "agent_name": child_id,
                    "state": "bound",
                    "pane_id": "tmux:%2",
                    "worktree_path": "/repo/main",
                    "parent_agent_id": "root",
                    "parent_agent_kind": "codex",
                    "launch_depth": 1,
                    "prompt": "investigate",
                }),
            ),
            event(
                11,
                "agent.lifecycle",
                serde_json::json!({
                    "agent_id": child_id,
                    "signal": { "signal": "registered" },
                }),
            ),
        ]
    };
    let project_child = |events: &[EventEnvelope], child_id: &str, now: jiff::Timestamp| {
        let states = reduce_agent_states(events);
        let parent = states
            .iter()
            .find(|agent| agent.agent_id == "root")
            .expect("parent state")
            .clone();
        let child = states
            .iter()
            .find(|agent| agent.agent_id == child_id)
            .expect("child state")
            .clone();
        let mut rows = vec![row_from_agent(&parent, now)];
        attach_sub_agents(&mut rows, &states, now);
        let entry = rows[0]
            .sub_agents()
            .iter()
            .find(|entry| entry.id == child_id)
            .expect("projected child")
            .clone();
        (child, entry)
    };

    // A prompted child that only launched and registered has `turn_started_at`
    // stamped by launch/registration, `last_prompt_at` unset, and still stalls
    // as never started.
    let mut never_started_events = parent_events.to_vec();
    never_started_events.extend(launch_and_register("never-started"));
    let (never_started, never_started_entry) =
        project_child(&never_started_events, "never-started", at(3_611));
    assert_eq!(never_started.status, AgentStatus::Idle);
    assert_eq!(never_started.turn_started_at, Some(at(11)));
    assert_eq!(never_started.last_prompt_at, None);
    assert_eq!(
        never_started.silent_child_for(
            &[],
            &crate::agents::ParkDemotion::default(),
            at(3_611),
            1_800,
            60,
        ),
        Some(crate::agents::state::ChildSilence::Stalled(
            3_600,
            crate::agents::state::ChildStall::NeverStarted
        )),
        "a prompted child resting before its first turn must report never-started silent"
    );
    assert!(never_started_entry.stalled);

    // Once a prompt opened a turn, reopening after a mid-turn stop, mid-turn
    // reap, or finished idle close leaves `last_prompt_at` set, so the child is
    // never reported as silent however long it rests.
    for (child_id, finish_events) in [
        (
            "reopened-stopped",
            vec![event(
                20,
                "agent.lifecycle",
                serde_json::json!({
                    "event_name": "rimz.agent-ended",
                    "agent_id": "reopened-stopped",
                    "signal": { "signal": "ended" },
                }),
            )],
        ),
        (
            "reopened-reaped",
            vec![event(
                20,
                "agent.lifecycle",
                serde_json::json!({
                    "event_name": "ReapedDead",
                    "agent_id": "reopened-reaped",
                    "signal": { "signal": "ended" },
                }),
            )],
        ),
        (
            "reopened-finished",
            vec![
                event(
                    20,
                    "agent.lifecycle",
                    serde_json::json!({
                        "agent_id": "reopened-finished",
                        "signal": {
                            "signal": "turn_ended",
                            "errored": false,
                            "parked_on_background": false,
                        },
                    }),
                ),
                event(
                    30,
                    "agent.lifecycle",
                    serde_json::json!({
                        "event_name": "rimz.agent-ended",
                        "agent_id": "reopened-finished",
                        "signal": { "signal": "ended" },
                    }),
                ),
            ],
        ),
    ] {
        let mut events = parent_events.to_vec();
        events.extend(launch_and_register(child_id));
        events.push(event(
            12,
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": child_id,
                "signal": { "signal": "turn_started" },
            }),
        ));
        events.extend(finish_events);
        events.push(event(
            50,
            "agent.lifecycle",
            serde_json::json!({
                "event_name": "rimz.agent-resumed",
                "agent_id": child_id,
                "pane_id": "tmux:%3",
                "signal": { "signal": "registered" },
            }),
        ));
        let (child, entry) = project_child(&events, child_id, at(5_050));
        assert_eq!(child.status, AgentStatus::Idle, "{child_id}");
        assert_eq!(child.last_prompt_at, Some(at(12)), "{child_id}");
        assert_eq!(
            child.silent_child_for(
                &[],
                &crate::agents::ParkDemotion::default(),
                at(5_050),
                1_800,
                60,
            ),
            None,
            "{child_id}: reopened child whose turn had started must not report silent"
        );
        assert!(!entry.stalled, "{child_id}");
    }
}

#[test]
fn silent_launched_child_frees_parent_without_lifting_attention() {
    for status in [AgentStatus::Idle, AgentStatus::Running] {
        let parent = agent("claude", "root", status, 0)
            .worktree("/repo/main")
            .active_ago(3_600);
        let mut child = child_state("root", "child", AgentStatus::Running, 1_800);
        child.launch_depth = Some(1);
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent = row(&snapshot, "root");
        let expected = if status == AgentStatus::Running {
            AgentStatus::Failed
        } else {
            AgentStatus::Idle
        };
        assert_eq!(parent.status(), Some(expected));
        assert_eq!(parent.attention_status(), Some(expected));
        assert_eq!(parent.sub_agents()[0].status, AgentStatus::Failed);
    }
}

#[test]
fn answered_launched_child_releases_parent_card_attention() {
    let parent = agent("claude", "sess-root", AgentStatus::Idle, 100);
    let mut child = child_state("sess-root", "child-1", AgentStatus::Waiting, 5);
    child.launch_depth = Some(1);
    child.waiting_since = Some(ago(60));
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "sess-root");
    let parent_pane = &parent_row.pane.as_ref().unwrap().pane_id;

    assert_eq!(parent_row.sub_agents()[0].status, AgentStatus::Running);
    assert_eq!(parent_row.sub_agents()[0].phase, TurnPhase::Reasoning);
    assert_eq!(parent_row.attention_status(), Some(AgentStatus::Running));
    assert_eq!(parent_row.attention_pane(), Some(parent_pane));
    assert_eq!(parent_row.status(), Some(AgentStatus::Running));
    assert!(
        !snapshot.worktree_groups[0]
            .status_counts
            .iter()
            .any(|count| count.status == AgentStatus::Waiting)
    );
}

#[test]
fn keyed_launched_child_keeps_parent_card_attention_after_activity() {
    let parent = agent("claude", "sess-root", AgentStatus::Idle, 100);
    let mut child = child_state("sess-root", "child-1", AgentStatus::Waiting, 5);
    child.launch_depth = Some(1);
    child.waiting_since = Some(ago(60));
    child.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: None,
        native_key: Some("ask-call".to_owned()),
        since: child.waiting_since.unwrap(),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "sess-root");

    assert_eq!(parent_row.sub_agents()[0].status, AgentStatus::Waiting);
    assert_eq!(parent_row.attention_status(), Some(AgentStatus::Waiting));
    assert_eq!(
        parent_row.attention_pane(),
        parent_row.sub_agents()[0].pane.as_ref()
    );
    assert_eq!(parent_row.status(), Some(AgentStatus::Waiting));
    assert!(parent_row.delegated_wait().is_some());
}

#[test]
fn waiting_launched_child_lifts_parent_card_attention() {
    let parent = agent("claude", "sess-root", AgentStatus::Idle, 100);
    let mut child = child_state("sess-root", "child-1", AgentStatus::Waiting, 5);
    child.launch_depth = Some(1);
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "sess-root");

    assert_eq!(parent_row.status(), Some(AgentStatus::Waiting));
    assert_eq!(parent_row.attention_status(), Some(AgentStatus::Waiting));
    assert!(parent_row.delegated_wait().is_some());
    assert!(parent_row.attention_score >= 600);
    assert!(!parent_row.sub_agents()[0].provider_native);
    assert!(!parent_row.sub_agents()[0].stalled);
    assert!(
        snapshot.worktree_groups[0]
            .status_counts
            .iter()
            .any(|count| count.status == AgentStatus::Waiting && count.count == 1)
    );

    let encoded = serde_json::to_vec(&snapshot).expect("snapshot serializes");
    let published: SidebarSnapshot =
        serde_json::from_slice(&encoded).expect("snapshot deserializes");
    assert_eq!(
        row(&published, "sess-root").status(),
        Some(AgentStatus::Waiting)
    );
    assert_eq!(
        row(&published, "sess-root").attention_status(),
        Some(AgentStatus::Waiting)
    );
    assert!(row(&published, "sess-root").delegated_wait().is_some());
    assert!(!row(&published, "sess-root").sub_agents()[0].provider_native);
    assert!(
        published.worktree_groups[0]
            .status_counts
            .iter()
            .any(|count| count.status == AgentStatus::Waiting && count.count == 1)
    );
}

#[test]
fn failed_launched_child_does_not_lift_parent_card_attention() {
    let parent = agent("claude", "sess-root", AgentStatus::Idle, 100);
    let mut child =
        child_state("sess-root", "child-1", AgentStatus::Running, 5).turn_error(0, "API error");
    child.launch_depth = Some(1);
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "sess-root");

    assert_eq!(parent_row.status(), Some(AgentStatus::Idle));
    assert_eq!(parent_row.attention_status(), Some(AgentStatus::Idle));
    let child = &parent_row.sub_agents()[0];
    assert_eq!(child.status, AgentStatus::Failed);
    assert!(!child.provider_native);
    assert!(!child.stalled);
}

#[test]
fn waiting_provider_child_lifts_parent_card_attention() {
    let parent = agent("claude", "sess-root", AgentStatus::Idle, 100);
    let child = child_state("sess-root", "child-1", AgentStatus::Waiting, 5);
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "sess-root");

    assert_eq!(parent_row.status(), Some(AgentStatus::Waiting));
    assert_eq!(parent_row.attention_status(), Some(AgentStatus::Waiting));
    assert!(parent_row.delegated_wait().is_some());
    assert!(parent_row.attention_score >= 600);
    assert!(
        snapshot.worktree_groups[0]
            .status_counts
            .iter()
            .any(|count| count.status == AgentStatus::Waiting && count.count == 1)
    );

    let encoded = serde_json::to_vec(&snapshot).expect("snapshot serializes");
    assert!(String::from_utf8_lossy(&encoded).contains("\"provider_native\":true"));
    let published: SidebarSnapshot =
        serde_json::from_slice(&encoded).expect("snapshot deserializes");
    assert_eq!(
        row(&published, "sess-root").status(),
        Some(AgentStatus::Waiting)
    );
    assert_eq!(
        row(&published, "sess-root").attention_status(),
        Some(AgentStatus::Waiting)
    );
    assert!(
        published.worktree_groups[0]
            .status_counts
            .iter()
            .any(|count| count.status == AgentStatus::Waiting && count.count == 1)
    );
}

#[test]
fn silent_native_child_frees_parent_and_lifts_attention() {
    for status in [AgentStatus::Idle, AgentStatus::Running] {
        let parent = agent("claude", "root", status, 0)
            .worktree("/repo/main")
            .active_ago(3_600);
        let child = child_state("root", "child", AgentStatus::Running, 1_800);
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent = row(&snapshot, "root");
        let expected = if status == AgentStatus::Running {
            AgentStatus::Failed
        } else {
            AgentStatus::Idle
        };
        assert_eq!(parent.status(), Some(expected));
        assert_eq!(parent.attention_status(), Some(AgentStatus::Failed));
        assert!(parent.sub_agents()[0].stalled);
    }
}

// ── Child activity folds onto the parent's displayed clock ───────────────────

#[test]
fn recently_finished_child_holds_off_the_stall() {
    // The fold runs before the displayed-status projection, so the stall
    // check reads the folded clock: a parent silent past the stall window
    // whose child finished four minutes ago is alive, not wedged.
    let parent = agent("claude", "sess-root", AgentStatus::Running, 100).active_ago(660);
    let child = child_state("sess-root", "child-1", AgentStatus::Success, 240);
    let snapshot = room_with_agent_panes(vec![parent, child]);

    let parent_row = row(&snapshot, "sess-root");
    assert_eq!(
        parent_row.status(),
        Some(AgentStatus::Running),
        "not a stall"
    );
    assert_eq!(parent_row.last_activity, ago(240));
    let rollup = rollup_agent(&snapshot, "sess-root");
    assert_eq!(
        rollup.last_activity,
        ago(660),
        "the fold is display-only; the rollup keeps the parent's own clock"
    );

    let parent = agent("claude", "sess-root", AgentStatus::Idle, 100)
        .active_ago(GHOST_SESSION_TTL_SECS + 600);
    let child = child_state(
        "sess-root",
        "child-1",
        AgentStatus::Success,
        GHOST_SESSION_TTL_SECS + 60,
    );
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent = row(&snapshot, "sess-root");
    assert!(parent.sub_agents()[0].prior_turn);
    assert_eq!(
        parent.last_activity,
        ago(GHOST_SESSION_TTL_SECS + 600),
        "retained history does not refresh the parent's clock"
    );
}

#[test]
fn finished_child_keeps_a_parent_silent_past_the_stall_window_running() {
    let parent = agent("claude", "sess-root", AgentStatus::Running, 100)
        .active_ago(default_stall_secs() + 600);
    let child = child_state("sess-root", "child-1", AgentStatus::Success, 60);
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "sess-root");
    assert_eq!(parent_row.last_activity, ago(60));
    assert_eq!(parent_row.status(), Some(AgentStatus::Running));
}

#[test]
fn settle_marker_folded_under_a_finished_child_settles_on_the_parent_clock() {
    // The child's clock folds the row past the parent's marker, so the row's
    // own marker rungs miss and the parent's own clock decides.
    for (outcome, expected) in [
        (TurnSettleOutcome::Complete, AgentStatus::Success),
        (TurnSettleOutcome::Interrupted, AgentStatus::Idle),
    ] {
        let parent = agent("claude", "sess-root", AgentStatus::Running, 100)
            .active_ago(600)
            .settle(300, outcome);
        let child = child_state("sess-root", "child-1", AgentStatus::Success, 100);
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent_row = row(&snapshot, "sess-root");
        assert_eq!(parent_row.last_activity, ago(100), "{outcome:?}");
        assert_eq!(parent_row.status(), Some(expected), "{outcome:?}");
    }

    // A permission under automatic review seeds the card `running`, so the
    // child's clock can fold past a native-wait marker the parent left after it.
    let mut parent = agent("codex", "review", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(50)
        .settle(30, TurnSettleOutcome::NativeWait);
    parent.mode = Some(crate::agents::PermissionMode::Auto);
    parent.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: Some("shell: cargo test".to_owned()),
        native_key: None,
        since: ago(50),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let mut child = child_state("review", "child", AgentStatus::Success, 10);
    child.kind = AgentKind::new_unchecked("codex");
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent_row = row(&snapshot, "review");
    assert_eq!(parent_row.last_activity, ago(10));
    assert_eq!(parent_row.status(), Some(AgentStatus::Waiting));
}

#[test]
fn live_child_over_a_resting_parent_resets_the_phase() {
    for status in [AgentStatus::Idle, AgentStatus::Success] {
        let mut parent = agent("claude", "sess-root", status, 100).active_ago(600);
        parent.phase = TurnPhase::Reasoning;
        let child = child_state("sess-root", "child-1", AgentStatus::Running, 5);
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent_row = row(&snapshot, "sess-root");
        assert_eq!(
            parent_row.status(),
            Some(AgentStatus::Running),
            "{status:?}"
        );
        assert_eq!(parent_row.phase(), TurnPhase::Idle, "{status:?}");
    }
}

#[test]
fn child_activity_does_not_reclock_parent_attention_or_dead_turns() {
    for (label, parent, child_status, expected_status, expected_error) in [
        (
            "waiting parent keeps ask clock",
            agent("claude", "sess-root", AgentStatus::Waiting, 100).active_ago(120),
            AgentStatus::Running,
            AgentStatus::Waiting,
            None,
        ),
        (
            "turn-dead parent keeps death certificate",
            agent("claude", "sess-root", AgentStatus::Running, 100)
                .active_ago(120)
                .turn_error(60, "API Error: Bad Request"),
            AgentStatus::Success,
            AgentStatus::Failed,
            Some("API Error: Bad Request"),
        ),
    ] {
        let child = child_state("sess-root", "child-1", child_status, 5);
        let snapshot = room_with_agent_panes(vec![parent, child]);

        let row = row(&snapshot, "sess-root");
        assert_eq!(row.status(), Some(expected_status), "{label}");
        assert_eq!(row.last_activity, ago(120), "{label}");
        assert_eq!(row.turn_error_label(), expected_error, "{label}");
        assert_eq!(
            row.as_agent().and_then(|card| card.own_last_activity),
            None,
            "a row the fold skips records no own clock: {label}"
        );
        assert_eq!(row.own_last_activity(), ago(120), "{label}");
    }
}

#[test]
fn waiting_on_children_keeps_the_parent_cache_clock_on_its_own_session() {
    // A parent blocked on its children's reports makes no model call for the
    // whole wait, so its prompt cache ages even while their clocks tick. The
    // row clock stays folded for the stall check; the card's cache-age pin
    // reads the parent's own clock through the accessor.
    let parent = agent("claude", "sess-root", AgentStatus::Running, 100).active_ago(720);
    let child = child_state("sess-root", "child-1", AgentStatus::Running, 10);
    let snapshot = room_with_agent_panes(vec![parent, child]);

    let parent_row = row(&snapshot, "sess-root");
    assert_eq!(
        parent_row.status(),
        Some(AgentStatus::Running),
        "delegated work is still work: not a stall"
    );
    assert_eq!(parent_row.last_activity, ago(10), "the row clock is folded");
    assert_eq!(
        parent_row.own_last_activity(),
        ago(720),
        "the cache clock is the parent's own quiet time"
    );
    assert_eq!(
        rollup_agent(&snapshot, "sess-root").last_activity,
        ago(720),
        "the fold is still display-only"
    );
}

#[test]
fn delegating_launched_child_is_not_stalled_and_keeps_parent_running() {
    let stale = default_stall_secs() + 120;
    let cases = [
        (
            "working native grandchild",
            false,
            15,
            None,
            AgentStatus::Running,
            false,
            AgentStatus::Running,
            false,
        ),
        (
            "working launched grandchild",
            true,
            15,
            None,
            AgentStatus::Running,
            false,
            AgentStatus::Running,
            false,
        ),
        (
            "silent native grandchild",
            false,
            stale,
            None,
            AgentStatus::Failed,
            true,
            AgentStatus::Failed,
            true,
        ),
        (
            "silent launched grandchild",
            true,
            stale,
            None,
            AgentStatus::Failed,
            true,
            AgentStatus::Failed,
            true,
        ),
        (
            "ended launched grandchild",
            true,
            15,
            Some(ago(15)),
            AgentStatus::Failed,
            true,
            AgentStatus::Failed,
            true,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|&(name, launched, gc_age, gc_ended, ..)| {
            let parent = agent("claude", "root", AgentStatus::Running, 0)
                .worktree("/repo/main")
                .in_pane("%1")
                .active_ago(stale);
            let mut child = child_state("root", "child", AgentStatus::Running, stale);
            child.launch_depth = Some(1);
            child = child.in_pane("%2");
            let mut grandchild = child_state("child", "grandchild", AgentStatus::Running, gc_age);
            grandchild.launch_depth = launched.then_some(2);
            grandchild.ended_at = gc_ended;
            if launched && gc_ended.is_none() {
                grandchild = grandchild.in_pane("%3");
            }
            let mut panes = vec![
                pane("%1", "claude", "/repo/main"),
                pane("%2", "claude", "/repo/main"),
            ];
            if launched && gc_ended.is_none() {
                panes.push(pane("%3", "claude", "/repo/main"));
            }
            let snapshot = room(vec![parent, child, grandchild]).with_live_panes(panes, None);
            let parent_row = row(&snapshot, "root");
            let nested = parent_row
                .sub_agents()
                .iter()
                .find(|entry| entry.id == "child")
                .expect("nested launched child");
            (
                name,
                nested.status,
                nested.stalled,
                parent_row.status().unwrap(),
                parent_row.as_agent().unwrap().stalled,
            )
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(
            |&(name, _, _, _, child_status, child_stalled, parent_status, parent_stalled)| {
                (
                    name,
                    child_status,
                    child_stalled,
                    parent_status,
                    parent_stalled,
                )
            },
        )
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn no_request_grandchild_keeps_delegating_child_and_parent_running() {
    let stale = default_stall_secs() + 120;
    let parent = agent("claude", "root", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(stale);
    let mut child = child_state("root", "child", AgentStatus::Running, stale);
    child.launch_depth = Some(1);
    child = child.in_pane("%2");
    let mut grandchild =
        child_state("child", "grandchild", AgentStatus::Running, stale).turn_started_ago(stale);
    grandchild
        .context
        .get_or_insert_with(bare_context)
        .agent_version = Some("2.1.300".to_owned());
    grandchild.launch_depth = Some(2);
    grandchild = grandchild.in_pane("%3");

    let agents = vec![parent, child, grandchild];
    let snapshot = room(agents.clone()).with_live_panes(
        vec![
            pane("%1", "claude", "/repo/main"),
            pane("%2", "claude", "/repo/main"),
            pane("%3", "claude", "/repo/main"),
        ],
        None,
    );
    let parent_row = row(&snapshot, "root");
    let nested = parent_row
        .sub_agents()
        .iter()
        .find(|entry| entry.id == "child")
        .expect("nested launched child");
    let grandchild_row = row(&snapshot, "grandchild");

    assert_eq!(
        (
            grandchild_row.status().unwrap(),
            grandchild_row.as_agent().unwrap().stalled
        ),
        (AgentStatus::Waiting, false),
        "grandchild with no model request reads Waiting, not stalled"
    );
    assert_eq!(
        (nested.status, nested.stalled),
        (AgentStatus::Running, false),
        "delegating middle child waits on its no-request grandchild and is not stalled"
    );
    assert_eq!(
        (
            parent_row.status().unwrap(),
            parent_row.as_agent().unwrap().stalled
        ),
        (AgentStatus::Running, false),
        "parent row stays Running behind the delegating child"
    );

    let mut run = crate::store::run::RunRecord::new(
        snapshot.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "delegate".into(),
        "/repo/main".into(),
    );
    run.subagent = true;
    run.report_to = crate::store::run::ReportTo::Launcher;
    run.status = crate::store::run::RunStatus::Running;
    run.agent_id = Some(crate::ids::AgentSessionId::from("child"));
    assert!(
        crate::harness::stall_notice::unnoticed_stall(
            &run,
            &agents,
            &crate::agents::ParkDemotion::default(),
            epoch(),
            default_stall_secs() as u32,
            60,
            |_| crate::harness::park_notice::Continuation::Off,
        )
        .is_none(),
        "parent stall notice must not fire while middle child delegates to a no-request grandchild"
    );
}

#[test]
fn nested_child_on_spent_login_window_paints_paused_not_stalled() {
    let stale = default_stall_secs() + 120;
    let mut parent = agent("claude", "root", AgentStatus::Idle, 0)
        .worktree("/repo/main")
        .in_pane("%1")
        .active_ago(stale);
    parent.login = Some("work".parse().unwrap());
    let mut spent_launched = child_state("root", "spent-launched", AgentStatus::Running, stale);
    spent_launched.launch_depth = Some(1);
    spent_launched = spent_launched.in_pane("%2");
    let spent_native = child_state("root", "spent-native", AgentStatus::Running, stale);
    let mut unspent_launched = child_state("root", "unspent-launched", AgentStatus::Running, stale);
    unspent_launched.launch_depth = Some(1);
    unspent_launched.login = Some("work".parse().unwrap());
    unspent_launched = unspent_launched.in_pane("%3");

    let snapshot = room(vec![parent, spent_launched, spent_native, unspent_launched])
        .with_live_panes_and_provider_capacities(
            vec![
                pane("%1", "claude", "/repo/main"),
                pane("%2", "claude", "/repo/main"),
                pane("%3", "claude", "/repo/main"),
            ],
            None,
            &provider_capacity(
                "claude",
                vec![RateLimitWindow {
                    used_percentage: Some(100),
                    duration_mins: Some(300),
                    resets_at: Some(epoch() + jiff::SignedDuration::from_secs(3_600)),
                    ..Default::default()
                }],
            ),
        );
    let parent_row = row(&snapshot, "root");
    let reading = |id: &str| {
        let entry = parent_row
            .sub_agents()
            .iter()
            .find(|entry| entry.id == id)
            .expect(id);
        (
            entry.status,
            entry.stalled,
            entry.turn_error_label.is_some(),
        )
    };
    assert_eq!(
        [
            reading("spent-launched"),
            reading("spent-native"),
            reading("unspent-launched"),
        ],
        [
            (AgentStatus::Paused, false, false),
            (AgentStatus::Paused, false, false),
            (AgentStatus::Failed, true, true),
        ]
    );
}
