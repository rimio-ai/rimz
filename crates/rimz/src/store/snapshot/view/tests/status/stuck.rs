use super::*;
use crate::store::snapshot::{SidebarPipeline, SidebarUnitKey, WorktreeTrunkSync};

fn staged(owner: AgentStatus, other: AgentStatus, age: i64) -> SidebarSnapshot {
    let members = [("coder", owner), ("reviewer", other)].map(|(role, status)| {
        let mut member = agent("claude", role, status, 0)
            .worktree("/repo/main")
            .active_ago(age);
        member.team = Some("crew".into());
        member.role = Some(role.into());
        member
    });
    let mut snapshot = room_with_agent_panes(members.into());
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.pipeline = Some(SidebarPipeline {
        stages: vec!["Implement".into()],
        stage: "Implement".into(),
        owner: Some("coder".into()),
        started_at: Some(ago(age)),
        stage_started_at: Some(ago(age)),
        stage_prior_secs: 0,
        visited: Default::default(),
        done_at: None,
    });
    snapshot
}

#[test]
fn stuck_stage_fails_only_the_owner_and_refreshes_group_facts() {
    let mut snapshot = staged(
        AgentStatus::Success,
        AgentStatus::Idle,
        default_stage_stall_secs(),
    );
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    group.trunk_sync = Some(WorktreeTrunkSync::Merged);
    group.inactive = Some(crate::store::snapshot::SidebarInactive::Landed);
    snapshot.project_stuck_stages();
    assert_eq!(row(&snapshot, "coder").status(), Some(AgentStatus::Failed));
    assert!(!row(&snapshot, "coder").as_agent().unwrap().stalled);
    assert_eq!(
        row(&snapshot, "coder").turn_error_label(),
        Some("stage Implement: nothing running 20m")
    );
    assert_eq!(row(&snapshot, "reviewer").status(), Some(AgentStatus::Idle));
    let group = &snapshot.worktree_groups[0];
    assert!(group.inactive.is_none());
    assert_eq!(group.rows[0].id, row(&snapshot, "coder").id);
    assert!(
        group
            .status_counts
            .iter()
            .any(|count| count.status == AgentStatus::Failed && count.count == 1)
    );
    let units = group.unit_statuses();
    let unit = &units[&SidebarUnitKey::Team("crew")];
    assert_eq!(unit.buckets(), &[AgentStatus::Failed]);
    assert!(unit.carries(row(&snapshot, "coder"), AgentStatus::Failed));
    assert!(!unit.carries(row(&snapshot, "reviewer"), AgentStatus::Failed));
}

#[test]
fn stuck_stage_preserves_a_waiting_childs_attention_and_jump() {
    let mut snapshot = staged(
        AgentStatus::Idle,
        AgentStatus::Success,
        default_stage_stall_secs() + 60,
    );
    let child_pane = row(&snapshot, "reviewer")
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
    let card = std::sync::Arc::make_mut(&mut group.rows)
        .iter_mut()
        .find(|row| row.id.contains("coder"))
        .unwrap()
        .as_agent_mut()
        .unwrap();
    card.status = AgentStatus::Waiting;
    card.delegated_wait = Some(crate::agents::DelegatedWait {
        child_id: "asking-child".to_owned(),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        handle: "asking-child".to_owned(),
        pane: Some(child_pane.clone()),
        start: crate::agents::DelegatedWaitStart::Unknown,
        detail: None,
        own_turn_running: false,
    });
    card.sub_agents.push(
        serde_json::from_value(serde_json::json!({
            "id": "asking-child", "kind": "claude", "name": "claude", "status": "waiting",
            "pane": child_pane, "last_activity": ago(default_stage_stall_secs() + 60),
        }))
        .unwrap(),
    );

    snapshot.project_stuck_stages();

    let owner = row(&snapshot, "coder");
    assert_eq!(owner.attention_status(), Some(AgentStatus::Waiting));
    assert_eq!(owner.status(), Some(AgentStatus::Waiting));
    assert_eq!(owner.turn_error_label(), None);
    assert_eq!(owner.attention_pane(), Some(&child_pane));
    let units = snapshot.worktree_groups[0].unit_statuses();
    assert_eq!(
        units[&SidebarUnitKey::Team("crew")].buckets(),
        &[AgentStatus::Waiting]
    );
}

#[test]
fn stuck_stage_window_uses_the_latest_member_or_stage_activity() {
    for source in ["window", "member", "stage"] {
        let mut snapshot = staged(
            AgentStatus::Success,
            AgentStatus::Idle,
            default_stage_stall_secs() + 60,
        );
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        match source {
            "window" => snapshot.now = ago(61),
            "member" => {
                std::sync::Arc::make_mut(&mut group.rows)
                    .iter_mut()
                    .find(|row| row.id.contains("reviewer"))
                    .unwrap()
                    .last_activity = ago(1)
            }
            "stage" => group.pipeline.as_mut().unwrap().stage_started_at = Some(ago(1)),
            _ => unreachable!(),
        }
        snapshot.project_stuck_stages();
        assert_eq!(
            row(&snapshot, "coder").status(),
            Some(AgentStatus::Success),
            "{source}"
        );
        assert_eq!(row(&snapshot, "coder").turn_error_label(), None);
        let units = snapshot.worktree_groups[0].unit_statuses();
        assert_eq!(
            units[&SidebarUnitKey::Team("crew")].buckets(),
            &[AgentStatus::Idle]
        );
    }
}

#[test]
fn stuck_stage_requires_resting_members_and_an_unfinished_owned_board() {
    for status in [
        AgentStatus::Running,
        AgentStatus::Sleeping,
        AgentStatus::Waiting,
        AgentStatus::Paused,
        AgentStatus::Failed,
    ] {
        for owner in [false, true] {
            let mut snapshot = staged(
                AgentStatus::Idle,
                AgentStatus::Success,
                default_stage_stall_secs() + 60,
            );
            let name = if owner { "coder" } else { "reviewer" };
            let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
            std::sync::Arc::make_mut(&mut group.rows)
                .iter_mut()
                .find(|row| row.id.contains(name))
                .unwrap()
                .as_agent_mut()
                .unwrap()
                .status = status;
            snapshot.project_stuck_stages();
            assert_eq!(
                row(&snapshot, "coder").status(),
                Some(if owner { status } else { AgentStatus::Idle })
            );
            assert_eq!(row(&snapshot, "coder").turn_error_label(), None);
        }
    }
    for missing in ["done", "owner", "pipeline", "ambiguous"] {
        let mut snapshot = staged(
            AgentStatus::Idle,
            AgentStatus::Success,
            default_stage_stall_secs() + 60,
        );
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        match missing {
            "done" => group.pipeline.as_mut().unwrap().stage = "Done".into(),
            "owner" => group.pipeline.as_mut().unwrap().owner = Some("absent".into()),
            "pipeline" => group.pipeline = None,
            "ambiguous" => group.team = None,
            _ => unreachable!(),
        }
        snapshot.project_stuck_stages();
        assert_eq!(
            row(&snapshot, "coder").status(),
            Some(AgentStatus::Idle),
            "{missing}"
        );
    }
}

#[test]
fn stuck_stage_stamps_the_latest_work_clock_and_clears_ineligible_groups() {
    let results = ["member", "stage", "window", "done"].map(|source| {
        let mut snapshot = staged(AgentStatus::Idle, AgentStatus::Success, 4_000);
        let group = &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0];
        group.stalled_since = Some(ago(5_000));
        match source {
            "member" => std::sync::Arc::make_mut(&mut group.rows)[1].last_activity = ago(3_600),
            "stage" => group.pipeline.as_mut().unwrap().stage_started_at = Some(ago(3_600)),
            "window" => group.pipeline.as_mut().unwrap().stage_started_at = Some(ago(1)),
            "done" => group.pipeline.as_mut().unwrap().stage = "Done".into(),
            _ => unreachable!(),
        }
        snapshot.project_stuck_stages();
        snapshot.worktree_groups[0].stalled_since
    });
    assert_eq!(results, [Some(ago(3_600)), Some(ago(3_600)), None, None]);
}

#[test]
fn stuck_stage_uses_stage_window_independent_of_agent_stall_window() {
    let cases = [
        (
            "default at agent window (15m)",
            900_u32,
            1_200_u32,
            900_i64,
            AgentStatus::Success,
            false,
        ),
        (
            "default at stage window (20m)",
            900,
            1_200,
            1_200,
            AgentStatus::Failed,
            true,
        ),
        (
            "large agent window does not delay stage mark",
            3_600,
            1_200,
            1_200,
            AgentStatus::Failed,
            true,
        ),
        (
            "short agent window does not advance stage mark",
            60,
            1_800,
            1_200,
            AgentStatus::Success,
            false,
        ),
        (
            "custom stage window marks at its threshold",
            60,
            1_800,
            1_800,
            AgentStatus::Failed,
            true,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|&(name, agent_window, stage_window, age, _, _)| {
            let mut snapshot = staged(AgentStatus::Success, AgentStatus::Idle, age);
            snapshot.attention.stalled_after_secs = agent_window.try_into().unwrap();
            snapshot.attention.stage_stalled_after_secs = stage_window.try_into().unwrap();
            snapshot.project_stuck_stages();
            let card = row(&snapshot, "coder").as_agent().unwrap();
            (
                name,
                card.status,
                card.stalled,
                snapshot.worktree_groups[0].stalled_since.is_some(),
            )
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|&(name, _, _, _, status, has_since)| (name, status, false, has_since))
        .collect();
    assert_eq!(actual, expected);
}
