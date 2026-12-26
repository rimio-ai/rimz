use super::*;
use crate::agents::{AgentStatus, PermissionMode};
use crate::ids::{AgentKind, WorkspaceId};
use jiff::Timestamp;

fn fleet_runs<'a>(
    agents: &'a [AgentState],
    runs: &'a [RunRecord],
    launcher: &AgentState,
) -> FleetRuns<'a> {
    let fleet = FleetRuns::of(agents, runs, launcher);
    let Some(launcher) = agents.iter().position(|agent| agent == launcher) else {
        return fleet;
    };
    let indexed = FleetRunIndex::new(agents, runs);
    assert_eq!(
        indexed
            .of(launcher)
            .0
            .iter()
            .map(|(agent, run)| (&agent.agent_id, &run.run_id))
            .collect::<Vec<_>>(),
        fleet
            .0
            .iter()
            .map(|(agent, run)| (&agent.agent_id, &run.run_id))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        indexed
            .owed_team_runs(launcher)
            .iter()
            .map(|run| &run.run_id)
            .collect::<Vec<_>>(),
        owed_team_runs(agents, runs, &agents[launcher])
            .iter()
            .map(|run| &run.run_id)
            .collect::<Vec<_>>()
    );
    fleet
}

fn owed_runs<'a>(
    agents: &'a [AgentState],
    runs: &'a [RunRecord],
    launcher: &AgentState,
) -> Vec<&'a RunRecord> {
    fleet_runs(agents, runs, launcher);
    owed_team_runs(agents, runs, launcher)
}

#[test]
fn peer_fleet_keeps_each_unclaimed_turn_and_rejects_reused_names() {
    let parent = AgentState::stub("codex", "parent", AgentStatus::Idle);
    let mut child = AgentState::stub("codex", "session", AgentStatus::Idle);
    child.name = Some("peer".into());
    child.launch_id = Some("launch".into());
    child.launched_by = Some(crate::agents::LaunchedBy {
        kind: parent.kind.clone(),
        agent_id: parent.agent_id.clone(),
    });
    let mut record = RunRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        child.kind.clone(),
        PermissionMode::Auto,
        "task".into(),
        "/repo".into(),
    );
    record.agent_name = child.name.clone();
    record.status = crate::store::run::RunStatus::Completed;
    let mut value = serde_json::to_value(record).unwrap();
    value["peer"] = serde_json::json!({"launch_id": "launch"});
    let first: RunRecord = serde_json::from_value(value.clone()).unwrap();
    let mut second = first.clone();
    second.run_id = crate::ids::RunId::new();
    let mut runs = vec![first, second];
    let agents = [parent.clone(), child.clone()];
    assert_eq!(fleet_runs(&agents, &runs, &parent).unreported().len(), 2);
    assert_eq!(fleet_runs(&agents, &runs, &parent).unsettled().len(), 2);
    runs[0].joined_at = Some(Timestamp::UNIX_EPOCH);
    runs[1].report_message_id = Some(crate::MessageId::new());
    assert!(fleet_runs(&agents, &runs, &parent).settled().is_empty());
    runs[0].status = crate::store::run::RunStatus::Running;
    assert!(fleet_runs(&agents, &runs, &parent).any_running());
    value["peer"]["launch_id"] = serde_json::json!("old-launch");
    let old: RunRecord = serde_json::from_value(value).unwrap();
    assert!(newest_run(&child, std::slice::from_ref(&old)).is_none());
    assert!(fleet_runs(&agents, &[old], &parent).is_empty());
    child.launch_id = None;
    child.agent_id = "launch".into();
    assert!(newest_run(&child, &runs).is_some());
    child.kind = AgentKind::new_unchecked("claude");
    assert!(newest_run(&child, &runs).is_some());
}

#[test]
fn a_fired_launch_reports_to_its_booker_and_never_holds_it() {
    let booker = AgentState::stub("codex", "booker", AgentStatus::Idle);
    let link = crate::agents::LaunchedBy {
        kind: booker.kind.clone(),
        agent_id: booker.agent_id.clone(),
    };
    let booked = |id: &str| {
        let mut row = AgentState::stub("claude", id, AgentStatus::Running);
        row.launch_id = Some(format!("{id}-launch").as_str().into());
        row.loop_booked_by = vec![link.clone()];
        row
    };
    let mut fired = booked("fired");
    fired.loop_fire = Some(crate::ids::FireId::new(&crate::ids::TaskId::new()));
    let step = booked("step");
    let mut runs = [&fired, &step].map(|row| {
        let mut record = RunRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/repo")),
            row.kind.clone(),
            PermissionMode::Auto,
            "task".into(),
            "/repo".into(),
        );
        record.status = crate::store::run::RunStatus::Running;
        let mut value = serde_json::to_value(record).unwrap();
        value["peer"] = serde_json::json!({"launch_id": row.launch_id});
        serde_json::from_value::<RunRecord>(value).unwrap()
    });
    let agents = [booker.clone(), fired.clone(), step];
    assert_eq!(
        report_recipient(&fired),
        Some((&booker.kind, &booker.agent_id))
    );
    let fleet = fleet_runs(&agents, &runs, &booker);
    assert_eq!(
        fleet
            .0
            .iter()
            .map(|(agent, _)| &agent.agent_id)
            .collect::<Vec<_>>(),
        [&fired.agent_id],
        "a workflow step's booking chain reports nothing"
    );
    assert!(
        fleet.unsettled().is_empty() && !fleet.any_working(),
        "a fire's work never holds its booker"
    );
    runs[0].status = crate::store::run::RunStatus::Completed;
    assert_eq!(fleet_runs(&agents, &runs, &booker).unreported().len(), 1);

    fired.loop_on = Some(crate::config::CheckOn::Success);
    assert!(
        report_recipient(&fired).is_some(),
        "`on: success` keeps the report"
    );
    fired.loop_on = Some(crate::config::CheckOn::Fail);
    assert_eq!(
        report_recipient(&fired),
        Some((&booker.kind, &booker.agent_id)),
        "`on` narrows the outcomes reported, never who they reach"
    );
    let agents = [booker.clone(), fired];
    assert_eq!(fleet_runs(&agents, &runs, &booker).unreported().len(), 1);
}

#[test]
fn a_held_run_is_open_but_not_working() {
    let at = Timestamp::from_second(1_000).unwrap();
    let parent = AgentState::stub("codex", "parent", AgentStatus::Idle);
    let children = ["held", "sibling"].map(|name| {
        let mut child = AgentState::stub("codex", name, AgentStatus::Running);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child
    });
    let mut runs = children.each_ref().map(|child| {
        let mut run = RunRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/repo")),
            child.kind.clone(),
            PermissionMode::Auto,
            "task".into(),
            "/repo".into(),
        );
        run.agent_id = Some(child.agent_id.clone());
        run.subagent = true;
        run.status = crate::store::run::RunStatus::Running;
        run
    });
    runs[0].limit_hold = Some(crate::store::run::LimitHold {
        activity: at,
        since: at,
        until: at,
    });
    let agents = [std::slice::from_ref(&parent), &children].concat();
    let fleet = fleet_runs(&agents, &runs, &parent);
    assert!(fleet.any_working(), "the sibling still works");
    assert_eq!(fleet.held().len(), 1);
    assert_eq!(fleet.held()[0].1.run_id, runs[0].run_id);

    runs[1].status = crate::store::run::RunStatus::Completed;
    let fleet = fleet_runs(&agents, &runs, &parent);
    assert!(!fleet.any_working(), "only the held run is open");
    assert!(fleet.any_running(), "the held run stays open");
    assert_eq!(fleet.unsettled().len(), 2);
    assert_eq!(fleet.held().len(), 1);

    runs[0].status = crate::store::run::RunStatus::Failed;
    let fleet = fleet_runs(&agents, &runs, &parent);
    assert!(
        fleet.held().is_empty(),
        "a terminal run keeps its hold but is not held"
    );
}

#[test]
fn open_team_runs_belong_only_to_the_agent_launcher_until_settled() {
    let parent = AgentState::stub("codex", "parent", AgentStatus::Idle);
    let mut leader = AgentState::stub("codex", "leader", AgentStatus::Idle);
    leader.team = Some("forge".into());
    crate::testkit::set_lane(&mut leader, "feat-x");
    leader.launch_id = Some("leader-launch".into());
    leader.launched_by = Some(crate::agents::LaunchedBy {
        kind: parent.kind.clone(),
        agent_id: parent.agent_id.clone(),
    });
    let mut run = RunRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        leader.kind.clone(),
        PermissionMode::Auto,
        "work".into(),
        "/repo".into(),
    );
    run.team = Some(crate::store::run::TeamRun {
        launch_id: "leader-launch".into(),
        instance: "forge#feat-x".parse().unwrap(),
    });
    let mut runs = vec![run];
    let mut agents = vec![parent.clone(), leader];
    let open = open_team_runs(&agents, &runs, &parent, AgentState::launcher_is);
    assert_eq!(open.len(), 1, "an open team run belongs to its launcher");
    assert_eq!(
        open[0].team.as_ref().unwrap().instance.to_string(),
        "forge#feat-x"
    );
    assert!(!team_cohort_gone(&agents, &"forge#feat-x".parse().unwrap()));
    assert!(ended_team_runs(&agents, &runs, &parent).is_empty());
    agents[1].ended_at = Some(Timestamp::now());
    assert!(team_cohort_gone(&agents, &"forge#feat-x".parse().unwrap()));
    assert_eq!(ended_team_runs(&agents, &runs, &parent).len(), 1);
    agents[1].ended_at = None;
    agents[1].runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "dead",
        u32::MAX,
        None,
    ));
    assert!(team_cohort_gone(&agents, &"forge#feat-x".parse().unwrap()));
    let mut member = agents[1].clone();
    member.agent_id = "member".into();
    member.launch_id = Some("member-launch".into());
    member.runtime_owner = None;
    agents.push(member);
    assert!(!team_cohort_gone(&agents, &"forge#feat-x".parse().unwrap()));
    agents.pop();
    assert!(team_cohort_gone(&[], &"forge#feat-x".parse().unwrap()));
    runs[0].report_to = crate::store::run::ReportTo::Nobody;
    assert!(
        owed_runs(&agents, &runs, &parent).is_empty(),
        "a detached team owes its launcher no Done"
    );
    assert_eq!(
        ended_team_runs(&agents, &runs, &parent).len(),
        1,
        "a dead detached cohort still settles its run"
    );
    runs[0].report_to = crate::store::run::ReportTo::Launcher;
    assert_eq!(owed_runs(&agents, &runs, &parent).len(), 1);
    runs[0].status = crate::store::run::RunStatus::Completed;
    assert!(open_team_runs(&agents, &runs, &parent, AgentState::launcher_is).is_empty());
    assert!(ended_team_runs(&agents, &runs, &parent).is_empty());
    runs[0].status = crate::store::run::RunStatus::Running;
    let mut molted = agents.clone();
    molted[0].launch_id = Some("parent-launch".into());
    molted[0].kind = AgentKind::new_unchecked("claude");
    molted[0].agent_id = "molted".into();
    molted[1].launched_by.as_mut().unwrap().agent_id = "parent-launch".into();
    assert_eq!(owed_runs(&molted, &runs, &molted[0]).len(), 1);
    agents[1].launched_by.as_mut().unwrap().agent_id = "someone-else".into();
    assert!(open_team_runs(&agents, &runs, &parent, AgentState::launcher_is).is_empty());
    assert!(ended_team_runs(&agents, &runs, &parent).is_empty());
    agents[1].launched_by = None;
    assert!(open_team_runs(&agents, &runs, &parent, AgentState::launcher_is).is_empty());
    agents[1].loop_booked_by = vec![crate::agents::LaunchedBy {
        kind: parent.kind.clone(),
        agent_id: parent.agent_id.clone(),
    }];
    agents[1].loop_fire = Some(crate::ids::FireId::new(&crate::ids::TaskId::new()));
    assert!(open_team_runs(&agents, &runs, &parent, AgentState::launcher_is).is_empty());
    assert_eq!(
        ended_team_runs(&agents, &runs, &parent).len(),
        1,
        "a booked fire's ended team settles through its booker"
    );
}

#[test]
fn newest_run_requires_kind_and_positive_identity_and_uses_latest() {
    let mut child = AgentState::stub("codex", "child", AgentStatus::Idle);
    let mut run = RunRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        child.kind.clone(),
        PermissionMode::Auto,
        "work".to_owned(),
        "/repo".into(),
    );
    assert!(
        newest_run(&child, &[run.clone()]).is_none(),
        "absent names cannot match"
    );
    run.agent_id = Some(child.agent_id.clone());
    run.kind = AgentKind::new_unchecked("claude");
    assert!(
        newest_run(&child, &[run.clone()]).is_none(),
        "session ids are kind-scoped"
    );
    run.kind = child.kind.clone();
    run.started_at = Timestamp::UNIX_EPOCH;
    let mut latest = run.clone();
    latest.run_id = crate::ids::RunId::new();
    latest.started_at = Timestamp::from_second(1).unwrap();
    latest.agent_id = None;
    child.name = Some("named".to_owned());
    latest.agent_name = child.name.clone();
    let runs = [latest, run];
    assert_eq!(newest_run(&child, &runs).unwrap().run_id, runs[0].run_id);
}

#[test]
fn a_stamped_run_follows_its_launch_and_skips_a_namesake() {
    let parent = AgentState::stub("codex", "parent", AgentStatus::Idle);
    let child_of = |id: &str, launch: &str| {
        let mut child = AgentState::stub("codex", id, AgentStatus::Idle);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child.name = Some("otter".to_owned());
        child.launch_id = Some(launch.into());
        child
    };
    let namesake = child_of("namesake", "launch_other");
    let mut child = child_of("session", "launch_otter");
    let mut run = RunRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        child.kind.clone(),
        PermissionMode::Auto,
        "work".to_owned(),
        "/repo".into(),
    );
    run.agent_name = child.name.clone();
    run.launch_id = Some("launch_otter".into());
    let runs = [run];
    let fleet_child = |agents: &[AgentState]| {
        fleet_runs(agents, &runs, &parent)
            .0
            .iter()
            .map(|(agent, run)| (agent.agent_id.clone(), run.run_id.clone()))
            .collect::<Vec<_>>()
    };
    let agents = [parent.clone(), namesake.clone(), child.clone()];
    assert!(
        newest_run(&namesake, &runs).is_none(),
        "a namesake is another launch"
    );
    assert_eq!(
        fleet_child(&agents),
        [(child.agent_id.clone(), runs[0].run_id.clone())]
    );
    child.kind = AgentKind::new_unchecked("claude");
    child.agent_id = "molted".into();
    assert!(newest_run(&child, &runs).is_some());
    let agents = [parent.clone(), namesake, child.clone()];
    assert_eq!(
        fleet_child(&agents),
        [(child.agent_id.clone(), runs[0].run_id.clone())]
    );
}

#[test]
fn fleet_deduplicates_runs_in_member_order_and_reports_only_settled_rows() {
    let parent = AgentState::stub("codex", "parent", AgentStatus::Idle);
    let children = ["first", "second", "alias"].map(|name| {
        let mut child = AgentState::stub("codex", name, AgentStatus::Idle);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.parent_agent_kind = Some(parent.kind.clone());
        child.launch_depth = Some(1);
        child.name = Some(if name == "alias" { "first" } else { name }.to_owned());
        child
    });
    let mut runs = children[..2]
        .iter()
        .map(|child| {
            let mut run = RunRecord::new(
                WorkspaceId::from_project_root(std::path::Path::new("/repo")),
                child.kind.clone(),
                PermissionMode::Auto,
                "work".to_owned(),
                "/repo".into(),
            );
            run.agent_name = child.name.clone();
            run
        })
        .collect::<Vec<_>>();
    let agents = [vec![parent.clone()], children.to_vec()].concat();
    let fleet = fleet_runs(&agents, &runs, &parent);
    assert!(fleet.any_running());
    assert!(fleet.unreported().is_empty());
    runs[1].status = crate::store::run::RunStatus::Completed;
    let fleet = fleet_runs(&agents, &runs, &parent);
    let unsettled = fleet.unsettled();
    assert_eq!(unsettled.len(), 2);
    let ordered = reporting_fleet(&agents, &parent);
    assert_eq!(unsettled[0].0.agent_id, ordered[0].agent_id);
    assert_eq!(unsettled[1].0.agent_id, ordered[1].agent_id);
    for run in &mut runs {
        run.status = crate::store::run::RunStatus::Completed;
    }
    let fleet = fleet_runs(&agents, &runs, &parent);
    assert!(!fleet.any_running());
    let settled = fleet.unreported();
    assert_eq!(settled.len(), 2, "the alias shares its run with `first`");
    let ordered = reporting_fleet(&agents, &parent);
    assert_eq!(settled[0].0.agent_id, ordered[0].agent_id);
    runs[0].joined_at = Some(Timestamp::UNIX_EPOCH);
    runs[1].report_message_id = Some(crate::MessageId::new());
    assert!(fleet_runs(&agents, &runs, &parent).unsettled().is_empty());
    assert!(fleet_runs(&agents, &runs, &parent).unreported().is_empty());
    assert!(fleet_runs(&agents, &[], &parent).is_empty());
    runs[0].joined_at = None;
    runs[0].report_to = crate::store::run::ReportTo::Nobody;
    runs[0].status = crate::store::run::RunStatus::Running;
    runs[1].report_message_id = None;
    let mut attached_before = runs[0].clone();
    attached_before.run_id = crate::ids::RunId::new();
    attached_before.report_to = crate::store::run::ReportTo::Launcher;
    attached_before.status = crate::store::run::RunStatus::Completed;
    attached_before.started_at = runs[0].started_at - std::time::Duration::from_secs(60);
    runs.push(attached_before);
    let fleet = fleet_runs(&agents, &runs, &parent);
    assert!(
        !fleet.any_running(),
        "a running detached member holds nobody"
    );
    let unreported = fleet.unreported();
    assert_eq!(unreported.len(), 1, "only the attached member reports");
    assert_eq!(unreported[0].1.run_id, runs[1].run_id);
    assert_eq!(fleet.unsettled().len(), 1);
    runs[0].status = crate::store::run::RunStatus::Completed;
    let fleet = fleet_runs(&agents, &runs, &parent);
    assert_eq!(
        fleet.unreported().len(),
        1,
        "settled, it still owes nothing"
    );
    assert_eq!(fleet.settled().len(), 1);
    assert!(
        !reporting_fleet(&agents, &parent).is_empty(),
        "runs are not membership"
    );
    assert!(
        reporting_fleet(&agents, &children[0]).is_empty(),
        "a child launched none"
    );
}

#[test]
fn launch_rows_members_matches_launch_members_for_session_id_launches() {
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let root = AgentState::stub("claude", "sess-1", AgentStatus::Idle);
    let mut clear = AgentState::stub("claude", "sess-2", AgentStatus::Idle);
    clear.launch_id = Some("sess-1".into());
    let mut second_clear = AgentState::stub("claude", "sess-3", AgentStatus::Idle);
    second_clear.launch_id = Some("sess-1".into());
    let mut molt = AgentState::stub("codex", "codex-1", AgentStatus::Idle);
    molt.launch_id = Some("sess-1".into());
    let mut rebound = AgentState::stub("claude", "sess-rebound", AgentStatus::Idle);
    rebound.launch_id = Some("launch_new".into());
    rebound.prior_launch_ids = vec!["sess-1".into()];
    let mut subagent = AgentState::stub("claude", "sub-1", AgentStatus::Idle);
    subagent.parent_agent_id = Some("sess-1".into());
    subagent.launch_id = Some("sess-1".into());
    let other_kind_root = AgentState::stub("codex", "sess-1", AgentStatus::Idle);
    let unrelated = AgentState::stub("claude", "other", AgentStatus::Idle);

    let agents = [
        root,
        clear,
        second_clear,
        molt,
        rebound,
        subagent,
        other_kind_root,
        unrelated,
    ];
    let rows = LaunchRows::new(&agents);
    let probes = [
        (&claude, "sess-1"),
        (&claude, "sess-2"),
        (&claude, "sess-3"),
        (&claude, "sess-rebound"),
        (&claude, "launch_new"),
        (&claude, "sub-1"),
        (&claude, "other"),
        (&codex, "sess-1"),
        (&codex, "codex-1"),
    ];
    for (kind, id) in probes {
        let id = AgentSessionId::from(id);
        let mut from_rows: Vec<_> = crate::agents::state::launch_members(rows.near(&id), kind, &id)
            .into_iter()
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str()))
            .collect();
        from_rows.sort_unstable();
        let mut from_state: Vec<_> = crate::agents::state::launch_members(&agents, kind, &id)
            .into_iter()
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str()))
            .collect();
        from_state.sort_unstable();
        assert_eq!(from_rows, from_state, "probe ({kind}, {id})");
    }
    let clear_id: AgentSessionId = "sess-2".into();
    let mut by_clear: Vec<_> =
        crate::agents::state::launch_members(rows.near(&clear_id), &claude, &clear_id)
            .into_iter()
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str()))
            .collect();
    by_clear.sort_unstable();
    assert_eq!(
        by_clear,
        vec![
            ("claude", "sess-1"),
            ("claude", "sess-2"),
            ("claude", "sess-3"),
            ("codex", "codex-1"),
        ]
    );
}

#[test]
fn reporting_fleet_joins_children_and_own_peers_once() {
    let mut launcher = AgentState::stub("codex", "provider-launcher", AgentStatus::Idle);
    launcher.launch_id = Some("launch-launcher".into());
    let mut child = AgentState::stub("claude", "child", AgentStatus::Idle);
    child.parent_agent_id = Some("launch-launcher".into());
    child.parent_agent_kind = Some(launcher.kind.clone());
    child.launch_depth = Some(1);
    let mut peer = AgentState::stub("claude", "peer", AgentStatus::Idle);
    peer.launch_depth = Some(1);
    peer.launched_by = Some(crate::agents::LaunchedBy {
        kind: launcher.kind.clone(),
        agent_id: "launch-launcher".into(),
    });
    let mut foreign = peer.clone();
    foreign.agent_id = "foreign-peer".into();
    foreign.launched_by = Some(crate::agents::LaunchedBy {
        kind: launcher.kind.clone(),
        agent_id: "someone-else".into(),
    });
    let mut seat = peer.clone();
    seat.agent_id = "team-seat".into();
    seat.team = Some("forge".into());
    let agents = [launcher.clone(), child, peer, foreign, seat];

    let fleet = reporting_fleet(&agents, &launcher)
        .into_iter()
        .map(|agent| agent.agent_id.as_str())
        .collect::<Vec<_>>();

    assert_eq!(fleet, ["child", "peer"]);
}

#[test]
fn fleet_runs_picks_the_later_run_when_started_at_ties() {
    let at = Timestamp::from_second(1_000).unwrap();
    let parent = AgentState::stub("codex", "parent", AgentStatus::Idle);
    let mut same_key_child = AgentState::stub("codex", "same-key", AgentStatus::Idle);
    same_key_child.registered_at = Some(at);
    same_key_child.parent_agent_id = Some(parent.agent_id.clone());
    same_key_child.parent_agent_kind = Some(parent.kind.clone());
    same_key_child.launch_depth = Some(1);
    let mut split_key_child = AgentState::stub("codex", "split-key", AgentStatus::Idle);
    split_key_child.registered_at = Some(at);
    split_key_child.parent_agent_id = Some(parent.agent_id.clone());
    split_key_child.parent_agent_kind = Some(parent.kind.clone());
    split_key_child.launch_depth = Some(1);
    split_key_child.name = Some("split-name".to_owned());

    let make_run = |kind: &AgentKind| {
        let mut run = RunRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/repo")),
            kind.clone(),
            PermissionMode::Auto,
            "work".to_owned(),
            "/repo".into(),
        );
        run.started_at = at;
        run
    };
    let mut same_first = make_run(&same_key_child.kind);
    same_first.agent_id = Some(same_key_child.agent_id.clone());
    let mut same_second = make_run(&same_key_child.kind);
    same_second.agent_id = Some(same_key_child.agent_id.clone());

    let mut split_first = make_run(&split_key_child.kind);
    split_first.agent_id = Some(split_key_child.agent_id.clone());
    let mut split_second = make_run(&split_key_child.kind);
    split_second.agent_name = split_key_child.name.clone();

    let agents = [
        parent.clone(),
        same_key_child.clone(),
        split_key_child.clone(),
    ];
    let runs = [
        same_first,
        same_second.clone(),
        split_first,
        split_second.clone(),
    ];
    let selected: Vec<_> = fleet_runs(&agents, &runs, &parent)
        .0
        .into_iter()
        .map(|(agent, run)| (agent.agent_id.clone(), run.run_id.clone()))
        .collect();
    assert_eq!(
        selected,
        vec![
            (same_key_child.agent_id, same_second.run_id),
            (split_key_child.agent_id, split_second.run_id),
        ]
    );
}

#[test]
fn fleet_and_owed_team_runs_pin_rebound_cross_kind_sibling_seat_fire_and_run_kinds() {
    let ended = Timestamp::from_second(500).unwrap();
    let mut reb_root = AgentState::stub("claude", "reb-old", AgentStatus::Idle);
    reb_root.ended_at = Some(ended);
    let mut rebound = AgentState::stub("claude", "reb-sess", AgentStatus::Idle);
    rebound.launch_id = Some("reb-new".into());
    rebound.prior_launch_ids = vec!["reb-old".into()];

    let mut molt_root = AgentState::stub("claude", "molt-old", AgentStatus::Idle);
    molt_root.launch_id = Some("molt-launch".into());
    molt_root.ended_at = Some(ended);
    let mut molt_succ = AgentState::stub("codex", "molt-new", AgentStatus::Idle);
    molt_succ.launch_id = Some("molt-launch".into());

    let mut solo_molt = AgentState::stub("codex", "solo-molt-new", AgentStatus::Idle);
    solo_molt.launch_id = Some("solo-molt-launch".into());

    let mut sib_a = AgentState::stub("claude", "sib-1", AgentStatus::Idle);
    sib_a.launch_id = Some("sib-launch".into());
    let mut sib_b = AgentState::stub("claude", "sib-2", AgentStatus::Idle);
    sib_b.launch_id = Some("sib-launch".into());

    let mut child_by_name = AgentState::stub("claude", "c-named", AgentStatus::Idle);
    child_by_name.registered_at = Some(ended);
    child_by_name.name = Some("named-worker".to_owned());
    child_by_name.parent_agent_id = Some("reb-new".into());
    child_by_name.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child_by_name.launch_depth = Some(1);

    let mut fired_child = AgentState::stub("claude", "c-fired", AgentStatus::Idle);
    fired_child.registered_at = Some(ended);
    fired_child.launch_id = Some("fired-launch".into());
    fired_child.loop_fire = Some(crate::ids::FireId::new(&crate::ids::TaskId::new()));
    fired_child.loop_booked_by = vec![crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "reb-old".into(),
    }];

    let mut child_by_launch = AgentState::stub("claude", "c-launch", AgentStatus::Idle);
    child_by_launch.launch_id = Some("c-launch-id".into());
    child_by_launch.launched_by = Some(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "molt-old".into(),
    });

    let mut child_cross_kind = AgentState::stub("claude", "c-xkind", AgentStatus::Idle);
    child_cross_kind.launch_id = Some("c-xkind-launch".into());
    child_cross_kind.launched_by = Some(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "solo-molt-launch".into(),
    });

    let mut child_by_session = AgentState::stub("claude", "c-sess", AgentStatus::Idle);
    child_by_session.parent_agent_id = Some("sib-1".into());
    child_by_session.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child_by_session.launch_depth = Some(1);

    let mut team_leader_old = AgentState::stub("codex", "lead-sess-1", AgentStatus::Idle);
    team_leader_old.team = Some("forge".into());
    team_leader_old.launch_id = Some("lead-launch".into());
    team_leader_old.ended_at = Some(ended);

    let mut team_leader_live = AgentState::stub("codex", "lead-sess-2", AgentStatus::Idle);
    team_leader_live.team = Some("forge".into());
    team_leader_live.launch_id = Some("lead-launch".into());
    team_leader_live.launched_by = Some(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "molt-launch".into(),
    });

    let mut team_leader_reb = AgentState::stub("claude", "reb-lead", AgentStatus::Idle);
    team_leader_reb.team = Some("forge".into());
    team_leader_reb.launch_id = Some("reb-lead-new".into());
    team_leader_reb.prior_launch_ids = vec!["reb-lead-old".into()];
    team_leader_reb.launched_by = Some(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "reb-old".into(),
    });

    let make_run = |kind: &str| {
        let mut run = RunRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/repo")),
            AgentKind::new_unchecked(kind),
            PermissionMode::Auto,
            "work".to_owned(),
            "/repo".into(),
        );
        run.status = crate::store::run::RunStatus::Running;
        run
    };

    let mut run_launch = make_run("codex");
    run_launch.launch_id = Some("c-launch-id".into());

    let mut run_cross_kind = make_run("claude");
    run_cross_kind.launch_id = Some("c-xkind-launch".into());

    let mut run_peer = make_run("claude");
    run_peer.peer = Some(crate::store::run::PeerRun {
        launch_id: "fired-launch".into(),
        opened_by: Vec::new(),
    });

    let mut run_team_molt = make_run("codex");
    run_team_molt.team = Some(crate::store::run::TeamRun {
        launch_id: "lead-sess-1".into(),
        instance: "forge#molt".parse().unwrap(),
    });

    let mut run_team_reb = make_run("claude");
    run_team_reb.team = Some(crate::store::run::TeamRun {
        launch_id: "reb-lead-old".into(),
        instance: "forge#reb".parse().unwrap(),
    });

    let mut run_session = make_run("claude");
    run_session.agent_id = Some("c-sess".into());

    let mut run_name = make_run("claude");
    run_name.agent_name = Some("named-worker".to_owned());

    let agents = [
        reb_root,
        rebound,
        molt_root,
        molt_succ,
        solo_molt,
        sib_a,
        sib_b,
        child_by_name,
        fired_child,
        child_by_launch,
        child_cross_kind,
        child_by_session,
        team_leader_old,
        team_leader_live,
        team_leader_reb,
    ];
    let runs = [
        run_launch.clone(),
        run_cross_kind.clone(),
        run_peer.clone(),
        run_team_molt.clone(),
        run_team_reb.clone(),
        run_session.clone(),
        run_name.clone(),
    ];

    let expected_fleet = vec![
        (
            "reb-old",
            vec![
                ("c-fired", run_peer.run_id.clone()),
                ("c-named", run_name.run_id.clone()),
            ],
        ),
        (
            "reb-sess",
            vec![
                ("c-fired", run_peer.run_id.clone()),
                ("c-named", run_name.run_id.clone()),
            ],
        ),
        ("molt-old", vec![("c-launch", run_launch.run_id.clone())]),
        ("molt-new", vec![("c-launch", run_launch.run_id.clone())]),
        (
            "solo-molt-new",
            vec![("c-xkind", run_cross_kind.run_id.clone())],
        ),
        ("sib-1", vec![("c-sess", run_session.run_id.clone())]),
        ("sib-2", vec![("c-sess", run_session.run_id.clone())]),
    ];
    let expected_owed = vec![
        ("reb-old", vec![run_team_reb.run_id.clone()]),
        ("reb-sess", vec![run_team_reb.run_id.clone()]),
        ("molt-old", vec![run_team_molt.run_id.clone()]),
        ("molt-new", vec![run_team_molt.run_id.clone()]),
    ];

    let fleet: Vec<_> = agents
        .iter()
        .map(|launcher| {
            let rows: Vec<_> = fleet_runs(&agents, &runs, launcher)
                .0
                .into_iter()
                .map(|(agent, run)| (agent.agent_id.as_str(), run.run_id.clone()))
                .collect();
            (launcher.agent_id.as_str(), rows)
        })
        .filter(|(_, rows)| !rows.is_empty())
        .collect();
    let owed: Vec<_> = agents
        .iter()
        .map(|launcher| {
            let rows: Vec<_> = owed_runs(&agents, &runs, launcher)
                .into_iter()
                .map(|run| run.run_id.clone())
                .collect();
            (launcher.agent_id.as_str(), rows)
        })
        .filter(|(_, rows)| !rows.is_empty())
        .collect();
    assert_eq!((fleet, owed), (expected_fleet, expected_owed));
}
