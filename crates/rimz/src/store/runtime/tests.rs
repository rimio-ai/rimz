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
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn straggler_liveness_matrix_and_same_pid_clear_exclusion() {
    let pid = std::process::id();
    let current_owner = current_process_owner(RuntimeOwnerKind::Agent, "straggler");
    let current_start = current_owner
        .process_start
        .clone()
        .expect("current process start token");
    #[cfg(target_os = "linux")]
    let bare_ticks = current_start
        .strip_prefix("ns:")
        .and_then(|rest| rest.split_once(':'))
        .map_or(current_start.as_str(), |(_, ticks)| ticks)
        .to_owned();
    #[cfg(not(target_os = "linux"))]
    let bare_ticks = current_start.clone();

    let mut ended_live = agent(Some(current_owner.clone()));
    ended_live.agent_id = AgentSessionId::from("sess-ended-live");
    ended_live.ended_at = Some(Timestamp::UNIX_EPOCH);

    let mut unended_live = agent(Some(current_owner.clone()));
    unended_live.agent_id = AgentSessionId::from("sess-unended");

    let mut daemon_ended = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Daemon,
        "daemon",
        pid,
        Some(current_start.clone()),
    )));
    daemon_ended.agent_id = AgentSessionId::from("sess-daemon");
    daemon_ended.ended_at = Some(Timestamp::UNIX_EPOCH);

    let mut script_ended = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Script,
        "script",
        pid,
        Some(current_start.clone()),
    )));
    script_ended.agent_id = AgentSessionId::from("sess-script");
    script_ended.ended_at = Some(Timestamp::UNIX_EPOCH);

    let mut dead_ended = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "dead",
        u32::MAX,
        Some("1".to_owned()),
    )));
    dead_ended.agent_id = AgentSessionId::from("sess-dead");
    dead_ended.ended_at = Some(Timestamp::UNIX_EPOCH);

    let single = [ended_live.clone()];
    let holders = LaunchHolders::new(&single);
    assert_eq!(
        straggler_liveness(&single, &holders, &single[0]),
        StragglerLiveness::Live { pid }
    );
    assert!(is_live_straggler(&single, &holders, &single[0]));

    let non_stragglers = [unended_live.clone(), daemon_ended, script_ended, dead_ended];
    let holders = LaunchHolders::new(&non_stragglers);
    for row in &non_stragglers {
        assert_eq!(
            straggler_liveness(&non_stragglers, &holders, row),
            StragglerLiveness::None,
            "{}",
            row.agent_id
        );
        assert!(!is_live_straggler(&non_stragglers, &holders, row));
    }

    let mut old_epoch = ended_live.clone();
    old_epoch.launch_id = Some("launch-swap".into());
    let mut new_epoch = agent(None);
    new_epoch.agent_id = AgentSessionId::from("sess-new-epoch");
    new_epoch.launch_id = Some("launch-swap".into());
    new_epoch.epoch = 1;
    new_epoch.launch_bound = true;
    let swapped = [old_epoch, new_epoch];
    let holders = LaunchHolders::new(&swapped);
    assert_eq!(
        straggler_liveness(&swapped, &holders, &swapped[0]),
        StragglerLiveness::None
    );

    let clear_same = [ended_live.clone(), unended_live.clone()];
    let holders = LaunchHolders::new(&clear_same);
    assert_eq!(
        straggler_liveness(&clear_same, &holders, &clear_same[0]),
        StragglerLiveness::None
    );

    let mut bare_ended = ended_live.clone();
    bare_ended.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "bare",
        pid,
        Some(bare_ticks.clone()),
    ));
    let clear_reload = [bare_ended, unended_live.clone()];
    let holders = LaunchHolders::new(&clear_reload);
    assert_eq!(
        straggler_liveness(&clear_reload, &holders, &clear_reload[0]),
        StragglerLiveness::None,
        "bare legacy start token matches tagged successor in same process"
    );

    let mut no_start_unended = unended_live.clone();
    no_start_unended.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "none-start",
        pid,
        None,
    ));
    let clear_none = [ended_live.clone(), no_start_unended];
    let holders = LaunchHolders::new(&clear_none);
    assert_eq!(
        straggler_liveness(&clear_none, &holders, &clear_none[0]),
        StragglerLiveness::None
    );

    let mut other_start_unended = unended_live;
    other_start_unended.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "other-start",
        pid,
        Some(format!("{bare_ticks}999")),
    ));
    let mismatched = [ended_live, other_start_unended];
    let holders = LaunchHolders::new(&mismatched);
    assert_eq!(
        straggler_liveness(&mismatched, &holders, &mismatched[0]),
        StragglerLiveness::Live { pid }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn straggler_liveness_reports_foreign_namespace_unless_superseded_or_replaced() {
    let ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let foreign_ns = ns.parse::<u64>().unwrap().wrapping_add(1);
    let token = format!("ns:{foreign_ns}:12345");
    let pid = std::process::id();

    let mut foreign_ended = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "foreign-ended",
        pid,
        Some(token.clone()),
    )));
    foreign_ended.agent_id = AgentSessionId::from("sess-foreign-ended");
    foreign_ended.ended_at = Some(Timestamp::UNIX_EPOCH);

    let solo = [foreign_ended.clone()];
    let holders = LaunchHolders::new(&solo);
    assert_eq!(
        straggler_liveness(&solo, &holders, &solo[0]),
        StragglerLiveness::ForeignNamespace
    );
    assert!(!is_live_straggler(&solo, &holders, &solo[0]));

    let mut foreign_unended = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "foreign-unended",
        pid,
        Some(token),
    )));
    foreign_unended.agent_id = AgentSessionId::from("sess-foreign-unended");
    let superseded = [foreign_ended.clone(), foreign_unended];
    let holders = LaunchHolders::new(&superseded);
    assert_eq!(
        straggler_liveness(&superseded, &holders, &superseded[0]),
        StragglerLiveness::None
    );

    let mut old = foreign_ended;
    old.launch_id = Some("launch-foreign".into());
    let mut replacement = agent(None);
    replacement.agent_id = AgentSessionId::from("sess-replacement");
    replacement.launch_id = Some("launch-foreign".into());
    replacement.epoch = 1;
    replacement.launch_bound = true;
    let swapped = [old, replacement];
    let holders = LaunchHolders::new(&swapped);
    assert_eq!(
        straggler_liveness(&swapped, &holders, &swapped[0]),
        StragglerLiveness::None
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn straggler_liveness_ignores_provider_subagents_replaced_rows_and_missing_start_tokens() {
    let pid = std::process::id();
    let current_owner = current_process_owner(RuntimeOwnerKind::Agent, "parent-proc");

    let mut ended_parent = agent(Some(current_owner.clone()));
    ended_parent.agent_id = AgentSessionId::from("sess-parent");
    ended_parent.ended_at = Some(Timestamp::UNIX_EPOCH);

    let mut active_subagent = agent(Some(current_owner.clone()));
    active_subagent.agent_id = AgentSessionId::from("subagent-active");
    active_subagent.parent_agent_id = Some(ended_parent.agent_id.clone());
    active_subagent.launch_depth = None;
    active_subagent.status = AgentStatus::Running;
    assert!(active_subagent.is_provider_subagent());

    let with_active = [ended_parent.clone(), active_subagent.clone()];
    let holders = LaunchHolders::new(&with_active);
    assert_eq!(
        straggler_liveness(&with_active, &holders, &with_active[0]),
        StragglerLiveness::Live { pid },
        "active provider subagent must not mask its ended parent straggler"
    );

    let mut stopped_subagent = active_subagent.clone();
    stopped_subagent.agent_id = AgentSessionId::from("subagent-stopped");
    stopped_subagent.status = AgentStatus::Success;
    stopped_subagent.ended_at = None;
    let with_stopped = [ended_parent.clone(), stopped_subagent];
    let holders = LaunchHolders::new(&with_stopped);
    assert_eq!(
        straggler_liveness(&with_stopped, &holders, &with_stopped[0]),
        StragglerLiveness::Live { pid },
        "SubagentStopped provider subagent with ended_at: None must not mask parent straggler"
    );

    let mut ended_subagent = active_subagent;
    ended_subagent.ended_at = Some(Timestamp::UNIX_EPOCH);
    let subagent_only = [ended_subagent];
    let holders = LaunchHolders::new(&subagent_only);
    assert_eq!(
        straggler_liveness(&subagent_only, &holders, &subagent_only[0]),
        StragglerLiveness::None,
        "provider-native subagent is never itself a straggler"
    );

    let mut replaced_unended = agent(Some(current_owner));
    replaced_unended.agent_id = AgentSessionId::from("sess-replaced-unended");
    replaced_unended.launch_id = Some("launch-other".into());
    let mut replacement_holder = agent(None);
    replacement_holder.agent_id = AgentSessionId::from("sess-replacement-holder");
    replacement_holder.launch_id = Some("launch-other".into());
    replacement_holder.epoch = 1;
    replacement_holder.launch_bound = true;
    let with_replaced = [ended_parent.clone(), replaced_unended, replacement_holder];
    let holders = LaunchHolders::new(&with_replaced);
    assert!(holders.replaced(&with_replaced[1]));
    assert_eq!(
        straggler_liveness(&with_replaced, &holders, &with_replaced[0]),
        StragglerLiveness::Live { pid },
        "a replaced unended row must not suppress an unreplaced straggler"
    );

    let mut no_start_straggler = ended_parent;
    no_start_straggler.agent_id = AgentSessionId::from("sess-no-start");
    no_start_straggler.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "no-start",
        pid,
        None,
    ));
    let single = [no_start_straggler];
    let holders = LaunchHolders::new(&single);
    assert_eq!(
        straggler_liveness(&single, &holders, &single[0]),
        StragglerLiveness::None,
        "PID-only owner without process_start must not classify as a straggler"
    );
}

#[cfg(unix)]
#[test]
fn project_runtime_row_matches_full_runtime_projection_and_reap() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let fresh = Timestamp::from_second(1_699_999_900).unwrap();
    let stale_old = Timestamp::from_second(1_699_900_000).unwrap();
    let stale_newer = Timestamp::from_second(1_699_900_100).unwrap();
    let dead = |subject: &str| {
        let mut owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, subject, u32::MAX, None);
        owner.ancestors = vec![10, 20];
        Some(owner)
    };

    let mut failed_holder = agent(dead("holder"));
    failed_holder.agent_id = "launch_holder".into();
    failed_holder.launch_id = Some("launch-swap".into());
    failed_holder.epoch = 1;
    failed_holder.launch_bound = true;
    failed_holder.status = AgentStatus::Failed;
    failed_holder.last_activity = fresh;

    let mut replaced_prev = agent(None);
    replaced_prev.agent_id = "sess-replaced".into();
    replaced_prev.launch_id = Some("launch-swap".into());
    replaced_prev.last_activity = fresh;

    let mut parent = agent(None);
    parent.kind = AgentKind::new_unchecked("codex");
    parent.agent_id = "sess-parent".into();
    parent.launch_id = Some("launch-parent".into());
    parent.prior_launch_ids = vec!["prior-parent".into()];
    parent.last_activity = fresh;

    let mut cross_kind_child = agent(dead("child-cross"));
    cross_kind_child.kind = AgentKind::new_unchecked("claude");
    cross_kind_child.agent_id = "sess-child-cross".into();
    cross_kind_child.parent_agent_id = Some("launch-parent".into());
    cross_kind_child.launch_depth = Some(1);
    cross_kind_child.ended_at = Some(fresh);
    cross_kind_child.last_activity = fresh;

    let mut prior_same_kind_child = agent(dead("child-prior-same"));
    prior_same_kind_child.kind = AgentKind::new_unchecked("codex");
    prior_same_kind_child.agent_id = "sess-child-prior-same".into();
    prior_same_kind_child.parent_agent_id = Some("prior-parent".into());
    prior_same_kind_child.launch_depth = Some(1);
    prior_same_kind_child.ended_at = Some(fresh);
    prior_same_kind_child.last_activity = fresh;

    let mut prior_other_kind_child = agent(dead("child-prior-other"));
    prior_other_kind_child.kind = AgentKind::new_unchecked("claude");
    prior_other_kind_child.agent_id = "sess-child-prior-other".into();
    prior_other_kind_child.parent_agent_id = Some("prior-parent".into());
    prior_other_kind_child.launch_depth = Some(1);
    prior_other_kind_child.ended_at = Some(fresh);
    prior_other_kind_child.last_activity = fresh;

    let mut grandchild = agent(dead("grandchild"));
    grandchild.kind = AgentKind::new_unchecked("codex");
    grandchild.agent_id = "sess-grandchild".into();
    grandchild.parent_agent_id = Some("sess-child-prior-same".into());
    grandchild.launch_depth = Some(2);
    grandchild.ended_at = Some(fresh);
    grandchild.last_activity = fresh;

    let mut ghost_superseded_older = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "live-older",
        std::process::id(),
        None,
    )));
    ghost_superseded_older.agent_id = "sess-superseded-by-ghost".into();
    ghost_superseded_older.last_activity = stale_old;
    ghost_superseded_older.origin = Some(crate::agents::SessionOrigin::Fresh);
    ghost_superseded_older.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
    ));

    let mut ghost_newer = agent(None);
    ghost_newer.agent_id = "sess-ghost-newer".into();
    ghost_newer.last_activity = stale_newer;
    ghost_newer.origin = Some(crate::agents::SessionOrigin::Fresh);
    ghost_newer.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
    ));

    let mut survivor_over_replaced = agent(Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "survivor",
        std::process::id(),
        None,
    )));
    survivor_over_replaced.agent_id = "sess-survivor".into();
    survivor_over_replaced.last_activity = stale_old;
    survivor_over_replaced.origin = Some(crate::agents::SessionOrigin::Fresh);
    survivor_over_replaced.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%2"),
    ));

    let mut replaced_newer = agent(None);
    replaced_newer.agent_id = "sess-replaced-newer".into();
    replaced_newer.launch_id = Some("launch-swap".into());
    replaced_newer.last_activity = fresh;
    replaced_newer.origin = Some(crate::agents::SessionOrigin::Fresh);
    replaced_newer.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%2"),
    ));

    let rows = vec![
        failed_holder,
        replaced_prev,
        parent,
        cross_kind_child,
        prior_same_kind_child,
        prior_other_kind_child,
        grandchild,
        ghost_superseded_older,
        ghost_newer,
        survivor_over_replaced,
        replaced_newer,
    ];
    let rollup = AgentRollup::from(rows.clone());

    let projection = RuntimeProjection::from_parts(&rollup, RuntimeScope::Runtime, Vec::new());
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/ws-parity")),
        projection.agents,
        now,
    );
    snapshot.reap_stale_sessions();

    for row in &rows {
        let single = project_runtime_row(&rollup, &row.kind, &row.agent_id, now);
        let full =
            crate::store::snapshot::find_agent(&snapshot.agents, &row.kind, &row.agent_id).cloned();
        assert_eq!(
            single, full,
            "parity mismatch for {}:{}",
            row.kind, row.agent_id
        );
    }

    assert!(
        project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("launch_holder"),
            now,
        )
        .is_some_and(|row| row
            .runtime_owner
            .as_ref()
            .is_some_and(|owner| owner.ancestors.is_empty())),
        "failed swap holder stays visible with owner ancestry cleared"
    );
    assert!(
        project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("sess-child-cross"),
            now,
        )
        .is_some(),
        "cross-kind launched child stays visible via parent launch_id"
    );
    assert!(
        project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("codex"),
            &AgentSessionId::from("sess-child-prior-same"),
            now,
        )
        .is_some(),
        "same-kind launched child stays visible via parent prior_launch_ids"
    );
    assert!(
        project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("sess-child-prior-other"),
            now,
        )
        .is_none(),
        "prior_launch_ids match stays kind-scoped"
    );
    assert!(
        project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("sess-superseded-by-ghost"),
            now,
        )
        .is_none(),
        "older row superseded by a ghost newer row still drops"
    );
    assert!(
        project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("sess-survivor"),
            now,
        )
        .is_some(),
        "replaced newer row never supersedes an unreplaced row"
    );
    assert!(
        project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("missing"),
            now,
        )
        .is_none(),
        "missing id returns None"
    );
}

#[cfg(unix)]
#[test]
fn audit_with_fenced_matches_runtime_from_refs_ended_and_expelled_sets() {
    let dead = |subject: &str| {
        Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            subject,
            u32::MAX,
            None,
        ))
    };

    let mut active = agent(None);
    active.agent_id = "sess-active".into();

    let mut ended_root = agent(None);
    ended_root.agent_id = "sess-ended".into();
    ended_root.ended_at = Some(Timestamp::UNIX_EPOCH);

    let mut dead_root = agent(dead("dead-root"));
    dead_root.agent_id = "sess-dead".into();

    let mut replaced_prev = agent(None);
    replaced_prev.agent_id = "sess-replaced".into();
    replaced_prev.launch_id = Some("launch-swap".into());

    let mut swap_holder = agent(None);
    swap_holder.agent_id = "sess-holder".into();
    swap_holder.launch_id = Some("launch-swap".into());
    swap_holder.epoch = 1;
    swap_holder.launch_bound = true;

    let mut failed_holder = agent(dead("failed-holder"));
    failed_holder.agent_id = "launch_failed".into();
    failed_holder.launch_id = Some("launch-failed".into());
    failed_holder.epoch = 1;
    failed_holder.launch_bound = true;
    failed_holder.status = AgentStatus::Failed;

    let mut kept_child = agent(dead("kept-child"));
    kept_child.agent_id = "sess-kept-child".into();
    kept_child.parent_agent_id = Some(active.agent_id.clone());
    kept_child.launch_depth = Some(1);
    kept_child.ended_at = Some(Timestamp::UNIX_EPOCH);

    let mut dropped_child = agent(dead("dropped-child"));
    dropped_child.agent_id = "sess-dropped-child".into();
    dropped_child.parent_agent_id = Some(dead_root.agent_id.clone());
    dropped_child.launch_depth = Some(1);

    let rows = vec![
        active,
        ended_root,
        dead_root,
        replaced_prev,
        swap_holder,
        failed_holder,
        kept_child,
        dropped_child,
    ];
    let audit = RuntimeProjection::audit_with_fenced(&rows, Vec::new());
    let runtime = RuntimeProjection::runtime_from_refs(&rows, Vec::new());

    let key = |id: &str| (AgentKind::new_unchecked("claude"), AgentSessionId::from(id));
    let expected_ended: BTreeSet<_> = [key("sess-ended"), key("sess-kept-child")].into();
    let expected_expelled: BTreeSet<_> = [
        key("sess-dead"),
        key("sess-replaced"),
        key("sess-dropped-child"),
    ]
    .into();

    assert_eq!(audit.ended, expected_ended);
    assert_eq!(runtime.ended, expected_ended);
    assert_eq!(audit.expelled, expected_expelled);
    assert_eq!(runtime.expelled, expected_expelled);
    assert_eq!(audit.agents.len(), rows.len());
    assert!(
        audit
            .agents
            .iter()
            .find(|row| row.agent_id.as_str() == "sess-replaced")
            .unwrap()
            .replaced
    );
    assert!(
        !runtime
            .agents
            .iter()
            .any(|row| row.agent_id.as_str() == "sess-replaced")
    );
}

#[cfg(unix)]
#[test]
fn launched_child_kept_after_owner_died_clears_owner_ancestry() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let parent = agent(None);

    let mut dead_owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, "child", u32::MAX, None);
    dead_owner.ancestors = vec![10, 20];
    let mut unended_child = agent(Some(dead_owner.clone()));
    unended_child.agent_id = "sess-dead-child".into();
    unended_child.parent_agent_id = Some(parent.agent_id.clone());
    unended_child.launch_depth = Some(1);
    unended_child.last_activity = now;

    let mut ended_child = agent(Some(dead_owner));
    ended_child.agent_id = "sess-ended-child".into();
    ended_child.parent_agent_id = Some(parent.agent_id.clone());
    ended_child.launch_depth = Some(1);
    ended_child.ended_at = Some(now);
    ended_child.last_activity = now;

    let rows = vec![parent, unended_child.clone(), ended_child.clone()];
    let projection = RuntimeProjection::runtime_from_refs(&rows, Vec::new());
    let rollup = AgentRollup::from(rows);

    for id in ["sess-dead-child", "sess-ended-child"] {
        let projected = projection
            .agents
            .iter()
            .find(|row| row.agent_id.as_str() == id)
            .expect("launched child stays visible under visible parent");
        assert!(
            projected
                .runtime_owner
                .as_ref()
                .expect("owner retained")
                .ancestors
                .is_empty(),
            "runtime_from_refs must clear ancestry for {id}"
        );
        let single = project_runtime_row(
            &rollup,
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from(id),
            now,
        )
        .expect("project_runtime_row keeps launched child");
        assert!(
            single
                .runtime_owner
                .as_ref()
                .expect("owner retained")
                .ancestors
                .is_empty(),
            "project_runtime_row must clear ancestry for {id}"
        );
    }
}

#[cfg(unix)]
#[test]
fn runtime_drop_reason_ignores_dead_owned_and_replaced_newer_peers() {
    use crate::agents::SessionOrigin;
    use crate::ids::{MuxName, PaneId};
    use crate::pane::PaneRef;

    let t1 = Timestamp::from_second(1_700_000_001).unwrap();
    let t2 = Timestamp::from_second(1_700_000_002).unwrap();
    let shared_pane = PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, "%1"));
    let other_pane = PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, "%9"));
    let live_owner = current_process_owner(RuntimeOwnerKind::Agent, "live");
    let dead_owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, "dead", u32::MAX, None);

    let mut older = agent(Some(live_owner.clone()));
    older.agent_id = "sess-older".into();
    older.status = AgentStatus::Success;
    older.origin = Some(SessionOrigin::Fresh);
    older.pane = Some(shared_pane.clone());
    older.last_activity = t1;

    let mut dead_newer = agent(Some(dead_owner));
    dead_newer.agent_id = "sess-dead-newer".into();
    dead_newer.status = AgentStatus::Success;
    dead_newer.origin = Some(SessionOrigin::Fresh);
    dead_newer.pane = Some(shared_pane.clone());
    dead_newer.last_activity = t2;

    let dead_rows = vec![older.clone(), dead_newer];
    let dead_rollup = AgentRollup::from(dead_rows.clone());
    assert!(
        project_runtime_row(&dead_rollup, &older.kind, &older.agent_id, t2).is_some(),
        "project_runtime_row keeps older when newer peer has a dead owner"
    );
    assert_eq!(
        AuditRows::from(dead_rows).runtime_drop_reason(&older, t2),
        None,
        "runtime_drop_reason must ignore dead-owned newer peers"
    );

    let mut replaced_newer = agent(Some(live_owner.clone()));
    replaced_newer.agent_id = "sess-replaced-newer".into();
    replaced_newer.status = AgentStatus::Success;
    replaced_newer.origin = Some(SessionOrigin::Fresh);
    replaced_newer.pane = Some(shared_pane.clone());
    replaced_newer.last_activity = t2;
    replaced_newer.launch_id = Some("launch-swap".into());
    replaced_newer.epoch = 0;

    let mut swap_holder = agent(Some(live_owner.clone()));
    swap_holder.agent_id = "sess-swap-holder".into();
    swap_holder.status = AgentStatus::Running;
    swap_holder.pane = Some(other_pane);
    swap_holder.last_activity = t2;
    swap_holder.launch_id = Some("launch-swap".into());
    swap_holder.epoch = 1;
    swap_holder.launch_bound = true;

    let replaced_rows = vec![older.clone(), replaced_newer, swap_holder];
    let replaced_rollup = AgentRollup::from(replaced_rows.clone());
    assert!(
        project_runtime_row(&replaced_rollup, &older.kind, &older.agent_id, t2).is_some(),
        "project_runtime_row keeps older when newer peer was replaced by a swap"
    );
    assert_eq!(
        AuditRows::from(replaced_rows).runtime_drop_reason(&older, t2),
        None,
        "runtime_drop_reason must ignore replaced newer peers"
    );

    let mut visible_newer = agent(Some(live_owner));
    visible_newer.agent_id = "sess-visible-newer".into();
    visible_newer.status = AgentStatus::Success;
    visible_newer.origin = Some(SessionOrigin::Fresh);
    visible_newer.pane = Some(shared_pane);
    visible_newer.last_activity = t2;

    assert_eq!(
        AuditRows::from(vec![older.clone(), visible_newer]).runtime_drop_reason(&older, t2),
        Some(RuntimeDropReason::Superseded)
    );
}
