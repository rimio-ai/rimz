use super::*;
use crate::agents::AgentStatus;
use crate::store::snapshot::AgentRollup;

use jiff::Timestamp;

impl From<Vec<AgentState>> for AuditRows {
    fn from(agents: Vec<AgentState>) -> Self {
        Self::new(agents.into())
    }
}

fn agent(owner: Option<RuntimeOwner>) -> AgentState {
    AgentState {
        status: AgentStatus::Idle,
        runtime_owner: owner,
        ..crate::testkit::agent_state("claude", "sess-1", Timestamp::UNIX_EPOCH)
    }
}

/// One agent swapped twice: its first session, a reservation that failed
/// before binding, and the bound replacement that holds it now.
fn swap_chain() -> Vec<AgentState> {
    let mut first = agent(None);
    first.launch_id = Some("launch_old".into());
    let mut failed = agent(None);
    failed.agent_id = "launch_middle".into();
    failed.launch_id = first.launch_id.clone();
    failed.epoch = 1;
    failed.status = AgentStatus::Failed;
    let mut holder = agent(None);
    holder.agent_id = "launch_new".into();
    holder.launch_id = first.launch_id.clone();
    holder.epoch = 2;
    holder.launch_bound = true;
    holder.status = AgentStatus::Running;
    vec![first, failed, holder]
}

#[test]
fn runtime_scope_keeps_only_the_holder_across_a_failed_swap() {
    let agents = swap_chain();
    let projection = RuntimeProjection::runtime_from_refs(&agents, Vec::new());
    let kept: Vec<_> = projection
        .agents
        .iter()
        .map(|row| row.agent_id.as_str())
        .collect();
    assert_eq!(kept, ["launch_new"]);
    let from_parts =
        RuntimeProjection::from_parts(&agents.into(), RuntimeScope::Runtime, Vec::new());
    assert_eq!(projection, from_parts);
}

#[cfg(unix)]
#[test]
fn a_bound_replacement_that_failed_stays_under_the_handle_after_its_wrapper_dies() {
    let dead = || {
        Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "w",
            u32::MAX,
            None,
        ))
    };
    let mut agents = swap_chain();
    agents[2].status = AgentStatus::Failed;
    agents[2].runtime_owner = dead();
    let projection = RuntimeProjection::runtime_from_refs(&agents, Vec::new());
    let kept: Vec<_> = projection
        .agents
        .iter()
        .map(|row| row.agent_id.as_str())
        .collect();
    assert_eq!(
        kept,
        ["launch_new"],
        "the failed holder keeps the agent's card"
    );

    let mut lone = agents.pop().unwrap();
    lone.epoch = 0;
    let projection = RuntimeProjection::runtime_from_refs([&lone], Vec::new());
    assert!(
        projection.agents.is_empty(),
        "an ordinary failed launch still drops out"
    );
}

#[test]
fn audit_scope_marks_every_session_the_holder_replaced() {
    let projection =
        RuntimeProjection::from_parts(&swap_chain().into(), RuntimeScope::Audit, Vec::new());
    let marks: Vec<_> = projection.agents.iter().map(|row| row.replaced).collect();
    assert_eq!(marks, [true, true, false]);
}

#[test]
fn team_signal_handles_match_owned_audit_across_a_swap() {
    use crate::agents::{AskKind, LifecycleEvent, LifecycleSignal};
    use crate::harness::schedule::signal::team_lifecycle_signals;
    use crate::ids::{EventId, WorkspaceId};

    let mut rows = swap_chain();
    for row in &mut rows {
        row.team = Some("forge".to_owned());
        row.channel = Some("auth".to_owned());
        row.role = Some("coder".to_owned());
    }
    rows[2].status = AgentStatus::Waiting;
    let signal = LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: AskKind::Question,
        ask_id: None,
        detail: None,
        native_key: None,
    };
    let mut prior = rows[2].lifecycle();
    prior.status = AgentStatus::Running;
    let transition = crate::agents::step(
        Some(&prior),
        None,
        crate::agents::lifecycle::PriorTurnIds::default(),
        &signal,
    );
    let event = LifecycleEvent::new(
        EventId::new(),
        Timestamp::UNIX_EPOCH,
        WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
        rows[2].kind.clone(),
        rows[2].agent_id.clone(),
        None,
        None,
        signal,
        Some(AgentStatus::Running),
        transition,
    );
    let rollup = AgentRollup::from(rows);
    let audit = RuntimeProjection::from_parts(&rollup, RuntimeScope::Audit, Vec::new());
    let rows = AuditRows::new(rollup);
    let member = rows.find(&event.kind, &event.agent_id).unwrap();
    let cohorts = crate::address::team_cohorts(rows.iter());
    assert_eq!(cohorts.len(), 1);
    assert_eq!(cohorts[0].members.len(), 1, "only the holder is the member");
    let actual = team_lifecycle_signals(
        &event,
        member,
        &[],
        &rows,
        || (cohorts[0].members.clone(), BTreeSet::new()),
        Vec::new,
    );
    let expected = crate::address::team_cohorts(&audit.agents);
    let members = &expected[0].members;
    let member = members
        .iter()
        .find(|row| row.agent_id == event.agent_id)
        .unwrap();
    assert_eq!(actual.len(), 1);
    assert_eq!(actual[0].name.as_str(), "team.waiting");
    assert_eq!(
        actual[0].payload["member"],
        crate::address::agent_handle(member, members, true)
    );
    let handles: Vec<_> = actual[0].payload["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["handle"].as_str().unwrap())
        .collect();
    let expected: Vec<_> = members
        .iter()
        .map(|member| crate::address::agent_handle(member, members, true))
        .collect();
    assert_eq!(handles, expected);
}

#[test]
fn a_swap_that_fails_before_binding_leaves_the_first_session_the_agent() {
    let mut agents = swap_chain();
    agents.pop();
    for scope in [RuntimeScope::Runtime, RuntimeScope::Audit] {
        let projection = RuntimeProjection::from_parts(&agents.clone().into(), scope, Vec::new());
        let first = &projection.agents[0];
        assert_eq!((first.agent_id.as_str(), first.replaced), ("sess-1", false));
    }
}

#[test]
fn projections_overwrite_a_cached_replaced_mark() {
    let mut agent = agent(None);
    agent.replaced = true;
    for scope in [RuntimeScope::Runtime, RuntimeScope::Audit] {
        let projection =
            RuntimeProjection::from_parts(&vec![agent.clone()].into(), scope, Vec::new());
        assert!(!projection.agents[0].replaced);
    }
}

#[test]
fn runtime_projection_keeps_unknown_agents_and_drops_known_dead_ones() {
    let agents = vec![agent(None)];
    #[cfg(unix)]
    let agents = {
        let mut agents = agents;
        let mut dead = agent(Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "sess-dead",
            u32::MAX,
            None,
        )));
        dead.agent_id = AgentSessionId::from("sess-dead");
        agents.push(dead);
        agents
    };

    let projection =
        RuntimeProjection::from_parts(&agents.into(), RuntimeScope::Runtime, Vec::new());

    assert_eq!(
        projection.agents.len(),
        1,
        "unknown pid abstains while known-dead owners suppress stale overlays"
    );
    #[cfg(unix)]
    assert_eq!(
        projection.expelled,
        [(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("sess-dead"),
        )]
        .into_iter()
        .collect()
    );
}

#[test]
fn runtime_projection_keeps_ended_launched_child_only_with_visible_parent() {
    let parent = agent(None);
    let mut child = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "sess-child",
        u32::MAX,
        None,
    )));
    child.kind = AgentKind::new_unchecked("codex");
    child.agent_id = AgentSessionId::from("sess-child");
    child.parent_agent_kind = Some(parent.kind.clone());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.launch_depth = Some(1);
    child.ended_at = Some(Timestamp::UNIX_EPOCH);
    child.status = AgentStatus::Success;

    let projection = RuntimeProjection::from_parts(
        &AgentRollup::from(vec![parent.clone(), child.clone()]),
        RuntimeScope::Runtime,
        Vec::new(),
    );
    assert_eq!(projection.agents, vec![parent.clone(), child.clone()]);

    let without_parent = RuntimeProjection::from_parts(
        &AgentRollup::from(vec![child.clone()]),
        RuntimeScope::Runtime,
        Vec::new(),
    );
    assert!(without_parent.agents.is_empty());

    let mut ended_parent = parent;
    ended_parent.ended_at = Some(Timestamp::UNIX_EPOCH);
    let ended_parent_projection = RuntimeProjection::from_parts(
        &AgentRollup::from(vec![ended_parent, child]),
        RuntimeScope::Runtime,
        Vec::new(),
    );
    assert!(ended_parent_projection.agents.is_empty());
}

#[test]
fn runtime_projection_keeps_child_through_parent_launch() {
    for parent_kind in [None, Some(AgentKind::new_unchecked("claude"))] {
        let mut old = agent(None);
        old.launch_id = Some("L".into());
        old.ended_at = Some(Timestamp::UNIX_EPOCH);
        let mut successor = agent(None);
        successor.agent_id = "NEW".into();
        successor.launch_id = old.launch_id.clone();
        let mut child = agent(None);
        child.agent_id = "child".into();
        child.parent_agent_id = Some("L".into());
        child.parent_agent_kind = parent_kind;
        child.launch_depth = Some(1);
        child.ended_at = Some(Timestamp::UNIX_EPOCH);

        let projection = RuntimeProjection::from_parts(
            &AgentRollup::from(vec![old.clone(), successor.clone(), child.clone()]),
            RuntimeScope::Runtime,
            Vec::new(),
        );
        assert_eq!(projection.agents, vec![successor, child.clone()]);
        let without_successor = RuntimeProjection::from_parts(
            &AgentRollup::from(vec![old, child]),
            RuntimeScope::Runtime,
            Vec::new(),
        );
        assert!(without_successor.agents.is_empty());
    }
}

#[test]
fn runtime_projection_parent_session_aliases_are_kind_scoped() {
    let mut parent = agent(None);
    parent.launch_id = Some("launch".into());
    parent.prior_launch_ids = vec!["prior".into()];
    for id in ["sess-1", "launch", "prior"] {
        for kind in ["claude", "codex"] {
            let mut child = agent(None);
            child.agent_id = "child".into();
            child.parent_agent_id = Some(id.into());
            child.parent_agent_kind = Some(AgentKind::new_unchecked(kind));
            child.launch_depth = Some(1);
            child.ended_at = Some(Timestamp::UNIX_EPOCH);
            let projection = RuntimeProjection::runtime_from_refs([&child, &parent], Vec::new());
            let expected = if kind == "claude" || id == "launch" {
                vec![child.clone(), parent.clone()]
            } else {
                vec![parent.clone()]
            };
            assert_eq!(projection.agents, expected, "{id}, {kind}");
            assert_eq!(projection.ended, [(child.kind, child.agent_id)].into());
            assert!(projection.expelled.is_empty());
        }
    }
}

#[test]
fn runtime_projection_dead_parent_does_not_hide_a_visible_child() {
    let mut parent = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "parent",
        u32::MAX,
        None,
    )));
    parent.agent_id = "parent".into();
    let mut child = agent(None);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.launch_depth = Some(1);
    for visible in [true, false] {
        child.runtime_owner = if visible {
            None
        } else {
            parent.runtime_owner.clone()
        };
        let projection = RuntimeProjection::runtime_from_refs([&parent, &child], Vec::new());
        assert_eq!(
            projection.agents,
            if visible { vec![child.clone()] } else { vec![] }
        );
        let mut expelled = BTreeSet::from([(parent.kind.clone(), parent.agent_id.clone())]);
        if !visible {
            expelled.insert((child.kind.clone(), child.agent_id.clone()));
        }
        assert_eq!(projection.expelled, expelled);
    }
}

#[test]
fn runtime_projection_hides_ended_rows_while_audit_retains_them() {
    let active = agent(None);
    let mut ended = agent(None);
    ended.agent_id = AgentSessionId::from("sess-ended");
    ended.ended_at = Some(Timestamp::UNIX_EPOCH);
    let key = (ended.kind.clone(), ended.agent_id.clone());

    let runtime = RuntimeProjection::from_parts(
        &AgentRollup::from(vec![active.clone(), ended.clone()]),
        RuntimeScope::Runtime,
        Vec::new(),
    );
    assert_eq!(runtime.agents, vec![active]);
    assert_eq!(runtime.ended, [key.clone()].into_iter().collect());
    assert!(runtime.expelled.is_empty());

    let audit = RuntimeProjection::from_parts(
        &AgentRollup::from(vec![ended.clone()]),
        RuntimeScope::Audit,
        Vec::new(),
    );
    assert_eq!(audit.agents, vec![ended]);
    assert_eq!(audit.ended, [key].into_iter().collect());
    assert!(audit.expelled.is_empty());
}

#[test]
fn agent_liveness_reports_live_runtime_owner() {
    let owner = current_process_owner(RuntimeOwnerKind::Agent, "sess-live");
    assert_eq!(
        agent_liveness(&agent(Some(owner))),
        AgentLiveness::Live {
            pid: std::process::id()
        }
    );
}

#[test]
fn agent_liveness_daemon_owner_abstains_while_process_lives() {
    let owner = current_process_owner(RuntimeOwnerKind::Daemon, "sess-daemon");
    assert_eq!(agent_liveness(&agent(Some(owner))), AgentLiveness::Unknown);
}

#[test]
fn agent_liveness_reports_unknown_without_process_identity() {
    assert_eq!(agent_liveness(&agent(None)), AgentLiveness::Unknown);
}

#[cfg(unix)]
#[test]
fn agent_liveness_reports_dead_for_missing_or_wrong_process() {
    let missing = RuntimeOwner::new(RuntimeOwnerKind::Agent, "sess-missing", u32::MAX, None);
    assert_eq!(agent_liveness(&agent(Some(missing))), AgentLiveness::Dead);

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let wrong_start = RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "sess-wrong-start",
            std::process::id(),
            Some("definitely-not-this-process".to_owned()),
        );
        assert_eq!(
            agent_liveness(&agent(Some(wrong_start))),
            AgentLiveness::Dead
        );
    }

    let daemon = RuntimeOwner::new(RuntimeOwnerKind::Daemon, "sess-daemon", u32::MAX, None);
    assert_eq!(agent_liveness(&agent(Some(daemon))), AgentLiveness::Dead);
}

#[cfg(target_os = "linux")]
#[test]
fn owners_record_their_whole_parent_chain() {
    let mut child = std::process::Command::new("sleep")
        .arg("617")
        .spawn()
        .unwrap();
    let spawned = process_owner(RuntimeOwnerKind::Agent, "sess-child", child.id());
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(spawned.ancestors.first(), Some(&std::process::id()));
    assert!(!spawned.ancestors.contains(&1));

    let current = current_process_owner(RuntimeOwnerKind::Agent, "sess-current");
    assert_eq!(
        current.ancestors.first(),
        Some(&std::os::unix::process::parent_id())
    );
    assert!(!current.ancestors.contains(&1) && !current.ancestors.contains(&current.pid));

    let gone = process_owner(RuntimeOwnerKind::Agent, "sess-gone", child.id());
    assert!(gone.ancestors.is_empty(), "a gone pid records no chain");
}

#[test]
fn an_owner_chain_is_omitted_when_empty_and_defaults_when_absent() {
    let legacy = RuntimeOwner::new(RuntimeOwnerKind::Agent, "sess", 42, None);
    assert!(legacy.ancestors.is_empty(), "a legacy pid reads no process");
    let encoded = serde_json::to_value(&legacy).unwrap();
    assert!(encoded.get("ancestors").is_none(), "{encoded}");
    let decoded: RuntimeOwner = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, legacy);

    let chained = RuntimeOwner {
        ancestors: vec![41, 40],
        ..legacy
    };
    let encoded = serde_json::to_value(&chained).unwrap();
    assert_eq!(encoded["ancestors"], serde_json::json!([41, 40]));
    assert_eq!(
        serde_json::from_value::<RuntimeOwner>(encoded).unwrap(),
        chained
    );
}

#[cfg(target_os = "linux")]
#[test]
fn foreign_namespace_owners_stay_visible_and_never_report_dead() {
    let ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let foreign_ns = ns.parse::<u64>().unwrap().wrapping_add(1);
    let token = format!("ns:{foreign_ns}:12345");
    // Use our own live PID to prove foreign-ns detection beats a colliding PID.
    let pid = std::process::id();

    let mut agent_row = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "sess-agent",
        pid,
        Some(token.clone()),
    )));
    agent_row.agent_id = AgentSessionId::from("sess-agent");

    let mut script_row = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Script,
        "sess-script",
        pid,
        Some(token.clone()),
    )));
    script_row.agent_id = AgentSessionId::from("sess-script");

    let mut daemon_row = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Daemon,
        "sess-daemon",
        pid,
        Some(token),
    )));
    daemon_row.agent_id = AgentSessionId::from("sess-daemon");

    crate::proc::with_host_pid_ns_authority(false, || {
        assert_eq!(
            owner_liveness(agent_row.runtime_owner.as_ref().unwrap()),
            ProcessLiveness::ForeignNamespace
        );
        assert_eq!(agent_liveness(&agent_row), AgentLiveness::ForeignNamespace);
        assert_eq!(agent_liveness(&script_row), AgentLiveness::ForeignNamespace);
        assert_eq!(
            agent_liveness(&daemon_row),
            AgentLiveness::Unknown,
            "Daemon + ForeignNamespace must never report Dead"
        );
        assert!(agent_is_runtime_visible(&agent_row));
        assert!(agent_is_runtime_visible(&script_row));
        assert!(agent_is_runtime_visible(&daemon_row));

        let projection = RuntimeProjection::runtime_from_refs(
            [&agent_row, &script_row, &daemon_row],
            Vec::new(),
        );
        assert_eq!(projection.agents.len(), 3);
        assert!(projection.expelled.is_empty());
    });
}
