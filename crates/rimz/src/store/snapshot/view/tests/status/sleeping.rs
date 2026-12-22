use super::*;
use crate::agents::{PendingWait, PendingWaitTrigger};

fn pending_wait() -> PendingWait {
    PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "wait-soon".to_owned(),
        trigger: PendingWaitTrigger::Timer {
            due: ago(-60),
            delay: None,
        },
        armed_at: Some(ago(60)),
    }
}

#[test]
fn hibernation_preserves_sleeping_in_consumer_tallies_and_ranking() {
    let mut resting = agent("claude", "hibernated", AgentStatus::Success, 0).worktree("/repo/main");
    resting.hibernation = Some(crate::agents::state::Hibernation {
        since: ago(30),
        reclaimed_bytes: 200,
        wake_error: None,
        next_wake_at: None,
    });
    resting.pending_waits = vec![pending_wait()];
    let idle = agent("claude", "idle", AgentStatus::Idle, 1).worktree("/repo/main");
    let snapshot = room_with_agent_panes(vec![resting, idle]);
    let hibernated = row(&snapshot, "hibernated");
    assert_eq!(hibernated.status(), Some(AgentStatus::Sleeping));
    assert!(!hibernated.status().unwrap().is_attention());
    assert_eq!(
        hibernated.attention_score,
        crate::store::snapshot::view::score::status_weight(AgentStatus::Sleeping)
    );
    assert!(
        snapshot.worktree_groups[0]
            .status_counts
            .iter()
            .any(|count| count.status == AgentStatus::Sleeping && count.count == 1)
    );
    assert_eq!(
        serde_json::to_value(hibernated).unwrap()["status"],
        "sleeping"
    );
}

#[test]
fn a_refused_wake_changes_only_the_flag_on_its_card() {
    let build = |wake_error: Option<&str>| {
        let agents = [
            ("resting", AgentStatus::Idle),
            ("done", AgentStatus::Success),
            ("waiting", AgentStatus::Waiting),
            ("broken", AgentStatus::Failed),
        ]
        .into_iter()
        .enumerate()
        .map(|(ordinal, (id, status))| {
            let mut state = agent("claude", id, status, ordinal as i64).worktree("/repo/main");
            if matches!(status, AgentStatus::Idle | AgentStatus::Success) {
                state.hibernation = Some(crate::agents::state::Hibernation {
                    since: ago(30),
                    reclaimed_bytes: 200,
                    wake_error: wake_error.map(str::to_owned),
                    next_wake_at: None,
                });
            }
            state
        })
        .collect();
        room_with_agent_panes(agents)
    };
    let refused = build(Some("login expired"));
    for id in ["resting", "done"] {
        assert_eq!(
            row(&refused, id).as_agent().unwrap().wake_error.as_deref(),
            Some("login expired")
        );
    }
    let mut stripped = refused;
    for card in stripped
        .rows_mut()
        .filter_map(crate::store::snapshot::SidebarRow::as_agent_mut)
    {
        card.wake_error = None;
    }
    let calm = build(None);
    assert_eq!(
        serde_json::to_value(&stripped.worktree_groups).unwrap(),
        serde_json::to_value(&calm.worktree_groups).unwrap(),
        "order, attention scores, status counts, and rows are those of the resting agent"
    );
}

#[test]
fn parked_working_wait_projects_running_and_keeps_phase() {
    for age_secs in [60, default_stall_secs() + 60] {
        let mut session = agent("claude", "sleeper", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .parked()
            .active_ago(age_secs);
        session.pending_waits = vec![
            pending_wait(),
            PendingWait {
                class: crate::agents::PendingWaitClass::Working,
                name: "wait-later".to_owned(),
                trigger: PendingWaitTrigger::Command {
                    command: "cargo test".to_owned(),
                    label: None,
                },
                armed_at: Some(ago(60)),
            },
        ];

        let expected_waits = session.pending_waits.clone();
        let snapshot = room_with_agent_panes(vec![session]);
        let projected = row(&snapshot, "sleeper");
        assert_eq!(projected.status(), Some(AgentStatus::Running));
        assert_eq!(projected.phase(), TurnPhase::Parked);
        assert_eq!(projected.as_agent().unwrap().pending_waits, expected_waits);
        assert_eq!(
            rollup_agent(&snapshot, "sleeper").status,
            AgentStatus::Running
        );

        let json = serde_json::to_value(projected).unwrap();
        assert_eq!(json["status"], "running");
        assert_eq!(json["pending_waits"][0]["name"], "wait-soon");
        assert_eq!(json["pending_waits"][1]["name"], "wait-later");
        assert_eq!(
            serde_json::from_value::<SidebarRow>(json).unwrap(),
            *projected
        );
    }
}

#[test]
fn completed_turn_working_wait_keeps_its_wait_description() {
    let mut session = agent("codex", "review", AgentStatus::Running, 0)
        .worktree("/repo/main")
        .turn_started_ago(120)
        .active_ago(60)
        .settle(10, TurnSettleOutcome::Complete);
    session.phase = TurnPhase::Reasoning;
    let mut wait = pending_wait();
    wait.class = crate::agents::PendingWaitClass::Working;
    wait.trigger = PendingWaitTrigger::Command {
        command: "cargo test".into(),
        label: None,
    };
    session.pending_waits.push(wait);

    let snapshot = room_with_agent_panes(vec![session.clone()]);
    let card = row(&snapshot, "review").as_agent().unwrap();
    assert_eq!(card.status, AgentStatus::Running);
    assert_eq!(
        card.description(snapshot.now),
        crate::store::snapshot::CardDescription::Wait("wakes after cargo test".into())
    );
    let (status, phase) = session.rowless_status(&Default::default(), snapshot.now);
    let fallback = crate::store::snapshot::AgentCard {
        status,
        phase,
        ..crate::store::snapshot::AgentCard::from_agent(&session, snapshot.now)
    };
    assert_eq!(
        fallback.description(snapshot.now),
        card.description(snapshot.now)
    );
}

#[test]
fn resting_script_displays_running_without_changing_delivery_status() {
    let mut session = agent("claude", "script", AgentStatus::Success, 0).worktree("/repo/main");
    session
        .background_scripts
        .push(crate::agents::BackgroundScript {
            id: "toolu_script".into(),
            description: Some("Run the suite".into()),
            started_at: ago(60),
            held_by: None,
        });
    let snapshot = room_with_agent_panes(vec![session]);
    assert_eq!(
        row(&snapshot, "script").status(),
        Some(AgentStatus::Running)
    );
    assert_eq!(
        rollup_agent(&snapshot, "script").effective_status(snapshot.now),
        AgentStatus::Success
    );
}

#[test]
fn resting_shell_displays_running_without_changing_delivery_status() {
    let mut session = agent("claude", "shell", AgentStatus::Success, 0).worktree("/repo/main");
    session
        .background_shells
        .push(crate::agents::BackgroundShell {
            id: "gate".into(),
            command: Some("cargo xtask gate".into()),
            description: None,
            started_at: ago(60),
        });
    let snapshot = room_with_agent_panes(vec![session]);
    assert_eq!(row(&snapshot, "shell").status(), Some(AgentStatus::Running));
    assert_eq!(
        rollup_agent(&snapshot, "shell").effective_status(snapshot.now),
        AgentStatus::Success
    );
}

#[test]
fn launched_child_resting_on_shell_holds_parent_turn() {
    let parent = agent("claude", "root", AgentStatus::Success, 0).worktree("/repo/main");
    let mut child = child_state("root", "child", AgentStatus::Success, 60);
    child.launch_depth = Some(1);
    child
        .background_shells
        .push(crate::agents::BackgroundShell {
            id: "gate".into(),
            command: Some("cargo xtask gate".into()),
            description: None,
            started_at: ago(60),
        });
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let parent = row(&snapshot, "root");
    assert_eq!(parent.status(), Some(AgentStatus::Running));
    assert!(parent.sub_agents()[0].holds_parent_turn());
}

#[test]
fn launched_child_owed_a_compaction_continue_holds_parent_turn() {
    use crate::agents::state::SoftCompactMark;
    for (label, child_status, compacting, owed, holds) in [
        ("child mid-turn", AgentStatus::Running, false, None, true),
        (
            "turn ended, continue owed",
            AgentStatus::Success,
            false,
            Some(true),
            true,
        ),
        (
            "compacting, continue owed",
            AgentStatus::Success,
            true,
            Some(true),
            true,
        ),
        (
            "compacting at rest",
            AgentStatus::Success,
            true,
            None,
            false,
        ),
        (
            "continue settled",
            AgentStatus::Success,
            false,
            Some(false),
            false,
        ),
        (
            "compacting, continue settled",
            AgentStatus::Success,
            true,
            Some(false),
            false,
        ),
    ] {
        let parent = agent("claude", "root", AgentStatus::Success, 0).worktree("/repo/main");
        let mut child = child_state("root", "child", child_status, 5);
        child.launch_depth = Some(1);
        child.name = Some("child".to_owned());
        if compacting {
            child.compacting_since = Some(ago(5));
        }
        child.soft_compact = owed.map(|owed| SoftCompactMark {
            compactions: Some(0),
            continue_owed: owed.then(|| crate::agents::state::OwedContinue {
                message_id: crate::ids::MessageId::new(),
                queued_at: ago(5),
                past_stop: false,
            }),
            ..SoftCompactMark::default()
        });
        let snapshot = room_with_agent_panes(vec![parent, child]);
        let parent = row(&snapshot, "root");
        let expected = if holds {
            AgentStatus::Running
        } else {
            AgentStatus::Success
        };
        assert_eq!(parent.status(), Some(expected), "{label}");
        assert_eq!(parent.sub_agents()[0].status, expected, "{label}");
        assert_eq!(parent.sub_agents()[0].holds_parent_turn(), holds, "{label}");
    }
}

#[test]
fn settled_wait_does_not_hide_the_rested_verdict() {
    let mut session = agent("claude", "rest", AgentStatus::Success, 0).worktree("/repo/main");
    session.pending_waits.push(PendingWait {
        name: "@child".into(),
        trigger: PendingWaitTrigger::Subagent {
            active_at: ago(30),
            target: None,
            deadline_at: None,
            settled: Some("completed".into()),
        },
        armed_at: Some(ago(60)),
        class: crate::agents::PendingWaitClass::Inert,
    });
    let snapshot = room_with_agent_panes(vec![session]);
    assert_eq!(row(&snapshot, "rest").status(), Some(AgentStatus::Success));
}

#[test]
fn watch_displays_sleeping() {
    let mut session = agent("claude", "rest", AgentStatus::Success, 0).worktree("/repo/main");
    session.pending_waits.push(PendingWait {
        name: "watch".into(),
        trigger: PendingWaitTrigger::Condition {
            when: "pr=merged".into(),
            hold: None,
        },
        armed_at: Some(ago(60)),
        class: crate::agents::PendingWaitClass::Sleeping,
    });
    let snapshot = room_with_agent_panes(vec![session]);
    assert_eq!(row(&snapshot, "rest").status(), Some(AgentStatus::Sleeping));
}

#[test]
fn pending_wait_only_overlays_resting_display_statuses() {
    for (status, expected) in [
        (AgentStatus::Idle, AgentStatus::Sleeping),
        (AgentStatus::Success, AgentStatus::Sleeping),
        (AgentStatus::Running, AgentStatus::Running),
        (AgentStatus::Waiting, AgentStatus::Waiting),
        (AgentStatus::Failed, AgentStatus::Failed),
        (AgentStatus::Paused, AgentStatus::Paused),
    ] {
        let mut session = agent("claude", "sleeper", status, 0).worktree("/repo/main");
        session.pending_waits = vec![pending_wait()];
        let snapshot = room_with_agent_panes(vec![session]);
        assert_eq!(
            row(&snapshot, "sleeper").status(),
            Some(expected),
            "{status:?}"
        );
    }

    for (label, class, expected) in [
        (
            "API Error: Bad Request",
            crate::agents::TurnErrorClass::Failed,
            AgentStatus::Failed,
        ),
        (
            "You've hit your usage limit",
            crate::agents::TurnErrorClass::PausedRateLimit,
            AgentStatus::Paused,
        ),
    ] {
        let mut session = agent("claude", "sleeper", AgentStatus::Running, 0)
            .worktree("/repo/main")
            .parked()
            .active_ago(60)
            .turn_error_class(10, label, class);
        session.pending_waits = vec![pending_wait()];
        let snapshot = room_with_agent_panes(vec![session]);
        assert_eq!(
            row(&snapshot, "sleeper").status(),
            Some(expected),
            "{label}"
        );
    }
}

#[test]
fn live_child_outranks_pending_wait_until_it_settles() {
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Running,
    ] {
        for child_status in [AgentStatus::Running, AgentStatus::Success] {
            let mut parent = agent("claude", "sleeper", status, 100)
                .worktree("/repo/main")
                .parked();
            parent.pending_waits = vec![pending_wait()];
            let child = child_state("sleeper", "child", child_status, 5);
            let snapshot = room_with_agent_panes(vec![parent, child]);
            let expected = if child_status == AgentStatus::Running {
                AgentStatus::Running
            } else {
                AgentStatus::Sleeping
            };
            assert_eq!(
                row(&snapshot, "sleeper").status(),
                Some(expected),
                "{status:?}"
            );
        }
    }
}
