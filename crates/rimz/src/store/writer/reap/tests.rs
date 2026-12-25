use std::time::SystemTime;

use super::*;
use crate::agents::ToolEffect;
use crate::agents::{
    AgentContext, AgentTurnError, LaunchParams, SessionOrigin, TurnErrorClass, TurnSettle,
    TurnSettleOutcome,
};
use crate::disk::paths::RuntimePaths;
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
use crate::store::event::EventKind;
use crate::store::event_log;
use serde_json::json;

fn store() -> (tempfile::TempDir, Store, WorkspaceId) {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    (dir, store, workspace_id)
}

fn lifecycle(
    workspace_id: &WorkspaceId,
    agent_id: &str,
    pid: Option<u32>,
    parent: Option<&str>,
) -> EventEnvelope {
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(agent_id)),
        LifecycleSignal::Registered,
    );
    observation.launch = LaunchParams::default();
    observation.agent_pid = pid;
    observation.parent_agent_id = parent.map(AgentSessionId::from);
    observation.worktree_path = Some(format!("/repo/{agent_id}"));
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "codex",
        if parent.is_some() {
            "SubagentStart"
        } else {
            "SessionStart"
        },
        &observation,
    )
}

fn worktree_lifecycle(
    workspace_id: &WorkspaceId,
    agent_id: &str,
    pid: Option<u32>,
    parent: Option<&str>,
    path: &str,
    branch: &str,
    signal: LifecycleSignal,
) -> EventEnvelope {
    let event_name = if matches!(&signal, LifecycleSignal::Ended) {
        "SessionEnd"
    } else if parent.is_some() {
        "SubagentStart"
    } else {
        "SessionStart"
    };
    let mut observation =
        AgentLifecycleObservation::new(Some(AgentSessionId::from(agent_id)), signal);
    observation.agent_pid = pid;
    observation.parent_agent_id = parent.map(AgentSessionId::from);
    observation.worktree_path = Some(path.to_owned());
    observation.worktree_branch = Some(branch.to_owned());
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "codex",
        event_name,
        &observation,
    )
}

fn fresh_pane_lifecycle(
    workspace_id: &WorkspaceId,
    agent_id: &str,
    pane_id: &str,
) -> EventEnvelope {
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(agent_id)),
        LifecycleSignal::Registered,
    );
    observation.agent_pid = Some(std::process::id());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, pane_id));
    observation.origin = Some(SessionOrigin::Fresh);
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "codex",
        "SessionStart",
        &observation,
    )
}

fn forked_pane_lifecycle(
    workspace_id: &WorkspaceId,
    agent_id: &str,
    pane_id: &str,
) -> EventEnvelope {
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(agent_id)),
        LifecycleSignal::Registered,
    );
    observation.agent_pid = Some(std::process::id());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, pane_id));
    observation.origin = Some(SessionOrigin::Forked);
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "codex",
        "SessionStart",
        &observation,
    )
}

fn turn_started_lifecycle(workspace_id: &WorkspaceId, agent_id: &str) -> EventEnvelope {
    let observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(agent_id)),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "codex",
        "UserPromptSubmit",
        &observation,
    )
}

fn turn_lifecycle(
    workspace_id: &WorkspaceId,
    agent_id: &str,
    event_name: &str,
    signal: LifecycleSignal,
) -> EventEnvelope {
    let observation = AgentLifecycleObservation::new(Some(AgentSessionId::from(agent_id)), signal);
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "codex",
        event_name,
        &observation,
    )
}

fn amp_focus_lifecycle(workspace_id: &WorkspaceId, agent_id: &str, pane_id: &str) -> EventEnvelope {
    let mut observation = crate::agents::definition_by_kind("amp")
        .expect("Amp definition")
        .decode_hook(
            "session_start",
            &json!({ "session_id": agent_id, "cwd": "/repo" }),
            &std::collections::BTreeMap::new(),
        )
        .expect("Amp session start decodes")
        .lifecycle()
        .cloned()
        .expect("Amp session start observation");
    observation.agent_pid = Some(std::process::id());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, pane_id));
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "amp",
        "session_start",
        &observation,
    )
}

fn daemon_lifecycle(workspace_id: &WorkspaceId, agent_id: &str) -> EventEnvelope {
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(agent_id)),
        LifecycleSignal::Registered,
    );
    observation.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Daemon,
        agent_id,
        std::process::id(),
        None,
    ));
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "rimz-test",
        "codex",
        "SessionStart",
        &observation,
    )
}

#[cfg(unix)]
#[test]
fn reap_dead_sessions_stamps_store_provable_roots_once() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut stale_ownerless = lifecycle(&workspace_id, "stale-ownerless", None, None);
    stale_ownerless.timestamp =
        now - Duration::from_secs((session_death::GHOST_SESSION_TTL_SECS + 60) as u64);
    let mut stale_daemon = daemon_lifecycle(&workspace_id, "stale-daemon");
    stale_daemon.timestamp =
        now - Duration::from_secs((session_death::GHOST_SESSION_TTL_SECS + 60) as u64);
    let mut cleared = fresh_pane_lifecycle(&workspace_id, "cleared", "%1");
    cleared.timestamp = now - Duration::from_secs(2);
    let mut replacement = fresh_pane_lifecycle(&workspace_id, "replacement", "%1");
    replacement.timestamp = now - Duration::from_secs(1);
    for event in [
        lifecycle(&workspace_id, "dead-root", Some(u32::MAX), None),
        stale_ownerless,
        stale_daemon,
        lifecycle(&workspace_id, "fresh-ownerless", None, None),
        lifecycle(&workspace_id, "live-root", Some(std::process::id()), None),
        cleared,
        replacement,
        lifecycle(
            &workspace_id,
            "dead-child",
            Some(u32::MAX),
            Some("dead-root"),
        ),
    ] {
        event_log::append(&store.paths().events_log, &event).expect("append event");
    }

    let reaped = store.reap_dead_sessions().expect("reap dead sessions");

    assert_eq!(reaped, 4);
    let projection = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("audit projection");
    let ids = projection
        .agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect::<Vec<_>>();
    assert!(
        ids.contains(&"fresh-ownerless")
            && ids.contains(&"live-root")
            && ids.contains(&"replacement")
            && ids.contains(&"dead-root")
            && ids.contains(&"stale-ownerless")
            && ids.contains(&"stale-daemon")
            && ids.contains(&"cleared"),
        "audit retains active and ended roots: {ids:?}"
    );
    for agent_id in ["dead-root", "stale-ownerless", "stale-daemon", "cleared"] {
        assert!(
            projection
                .agents
                .iter()
                .any(|agent| agent.agent_id == agent_id && agent.ended_at.is_some()),
            "missing end stamp for {agent_id}"
        );
    }
    let events = store.read_events().expect("read reap events");
    for (agent_id, event_name) in [
        ("dead-root", "ReapedDead"),
        ("stale-ownerless", "ReapedStale"),
        ("stale-daemon", "ReapedStale"),
        ("cleared", "ReapedSuperseded"),
    ] {
        assert!(
            events.iter().any(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLifecycle(payload)
                        if payload.event_name.as_deref() == Some(event_name)
                            && payload.observation.agent_id.as_deref() == Some(agent_id)
                )
            }),
            "missing {event_name} end stamp event for {agent_id}"
        );
    }
    assert_eq!(
        store.reap_dead_sessions().expect("reap again"),
        0,
        "second pass is idempotent and subagents are not reaped independently"
    );
}

#[cfg(unix)]
#[test]
fn amp_focus_switch_retires_then_revives_threads_in_one_pane() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut thread_a = amp_focus_lifecycle(&workspace_id, "T-a", "%1");
    thread_a.timestamp = now - Duration::from_secs(2);
    let mut thread_b = amp_focus_lifecycle(&workspace_id, "T-b", "%1");
    thread_b.timestamp = now - Duration::from_secs(1);
    for event in [thread_a, thread_b] {
        event_log::append(&store.paths().events_log, &event).expect("append focus event");
    }

    assert_eq!(store.reap_dead_sessions().expect("reap thread A"), 1);
    let after_a_to_b = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("projection after A to B");
    assert!(
        after_a_to_b
            .agents
            .iter()
            .any(|agent| { agent.agent_id == "T-a" && agent.ended_at.is_some() }),
        "expected T-a ended in {:#?}",
        after_a_to_b.agents
    );
    assert!(
        after_a_to_b
            .agents
            .iter()
            .any(|agent| { agent.agent_id == "T-b" && agent.ended_at.is_none() }),
        "expected T-b active in {:#?}",
        after_a_to_b.agents
    );

    let mut thread_a = amp_focus_lifecycle(&workspace_id, "T-a", "%1");
    thread_a.timestamp = Timestamp::now() + Duration::from_secs(1);
    event_log::append(&store.paths().events_log, &thread_a).expect("append switch-back event");

    assert_eq!(store.reap_dead_sessions().expect("reap thread B"), 1);
    let after_b_to_a = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("projection after B to A");
    assert!(
        after_b_to_a
            .agents
            .iter()
            .any(|agent| { agent.agent_id == "T-a" && agent.ended_at.is_none() })
    );
    assert!(
        after_b_to_a
            .agents
            .iter()
            .any(|agent| { agent.agent_id == "T-b" && agent.ended_at.is_some() })
    );
}

#[cfg(unix)]
#[test]
fn on_screen_switches_and_background_asks_survive_durable_reap_and_rotation() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let emit = |id: &str, offset: i64, signal: LifecycleSignal, stamped: bool, snapshot: bool| {
        let mut observation = AgentLifecycleObservation::new(Some(id.into()), signal);
        observation.agent_pid = Some(std::process::id());
        observation.pane_id = Some(PaneId::parse("tmux:%1").unwrap());
        observation.worktree_path = Some("/repo/main".into());
        observation.on_screen = stamped.then_some(true);
        observation.state_snapshot = snapshot.then_some(true);
        let mut event = EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "rimz-test",
            "opencode",
            "fixture",
            &observation,
        );
        event.timestamp = now + jiff::SignedDuration::from_secs(offset);
        event_log::append(&store.paths().events_log, &event).unwrap();
    };
    let owner = |store: &Store| {
        let audit = store.runtime_projection(RuntimeScope::Audit).unwrap();
        let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            workspace_id.clone(),
            audit.agents.to_vec(),
            now,
        );
        snapshot.reap_stale_sessions();
        let mut pane = crate::pane::PaneRef::from_id(PaneId::parse("tmux:%1").unwrap());
        pane.command = Some("opencode".into());
        pane.cwd = Some("/repo/main".into());
        let bound = snapshot.with_live_panes(vec![pane]);
        bound
            .worktree_groups
            .iter()
            .flat_map(|group| group.rows.iter())
            .find(|row| row.is_agent())
            .unwrap()
            .id
            .clone()
    };
    emit(
        "a",
        0,
        LifecycleSignal::TurnStarted { turn_id: None },
        true,
        true,
    );
    let mut actual = Vec::new();
    for phase in 0..4 {
        match phase {
            0 => emit("b", 1, LifecycleSignal::Registered, true, true),
            1 => {
                emit(
                    "b",
                    2,
                    LifecycleSignal::TurnStarted { turn_id: None },
                    true,
                    false,
                );
                emit(
                    "a",
                    3,
                    LifecycleSignal::AwaitingInput {
                        extra_questions: 0,
                        kind: crate::agents::AskKind::Permission,
                        ask_id: None,
                        detail: None,
                        native_key: None,
                        granted_mode: None,
                        permission_tool: None,
                        plan_excerpt: None,
                    },
                    false,
                    false,
                );
            }
            2 => emit(
                "a",
                4,
                LifecycleSignal::ToolUsed {
                    effect: ToolEffect::Observed,
                    name: None,
                    native_key: None,
                    turn_id: None,
                },
                false,
                false,
            ),
            _ => emit(
                "a",
                5,
                LifecycleSignal::TurnStarted { turn_id: None },
                true,
                true,
            ),
        }
        let before = owner(&store);
        let reaped = store.reap_dead_sessions().unwrap();
        let after = owner(&store);
        let audit = store.runtime_projection(RuntimeScope::Audit).unwrap();
        let states = ["a", "b"].map(|id| {
            let row = audit.agents.iter().find(|row| row.agent_id == id).unwrap();
            (row.status, row.ended_at.is_some(), row.on_screen_at)
        });
        actual.push((before, after, reaped, states));
    }
    use crate::agents::AgentStatus::{Idle, Running, Waiting};
    let stamp = |offset| Some(now + jiff::SignedDuration::from_secs(offset));
    assert_eq!(
        actual,
        vec![
            (
                "b".into(),
                "b".into(),
                1,
                [(Idle, true, stamp(0)), (Idle, false, stamp(1))]
            ),
            (
                "a".into(),
                "a".into(),
                0,
                [(Waiting, false, stamp(0)), (Running, false, stamp(2))]
            ),
            (
                "b".into(),
                "b".into(),
                1,
                [(Idle, true, stamp(0)), (Running, false, stamp(2))]
            ),
            (
                "a".into(),
                "a".into(),
                1,
                [(Running, false, stamp(5)), (Idle, true, stamp(2))]
            ),
        ]
    );
    for rotate in [false, true] {
        if rotate {
            let _ = store.rotate_event_log(0, None).unwrap();
        }
        std::fs::remove_file(store.paths().rollup_cache().unwrap()).ok();
        let cold = Store::open(store.paths().clone(), store.runtime_paths().clone()).unwrap();
        assert_eq!(owner(&cold), "a");
        let audit = cold.runtime_projection(RuntimeScope::Audit).unwrap();
        let stamps = audit
            .agents
            .iter()
            .map(|row| (row.agent_id.to_string(), row.on_screen_at))
            .collect::<Vec<_>>();
        assert_eq!(stamps, vec![("a".into(), stamp(5)), ("b".into(), stamp(2))]);
    }
}

#[test]
fn unstamped_managed_resume_does_not_reap_its_new_conversation() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let emit = |id: &str, offset: i64, pane_id: &str, pid: u32, stamped: bool| {
        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        observation.agent_pid = Some(pid);
        observation.pane_id = Some(PaneId::parse(pane_id).unwrap());
        observation.worktree_path = Some("/repo/main".into());
        observation.on_screen = stamped.then_some(true);
        observation.state_snapshot = stamped.then_some(true);
        let mut event = EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "rimz-test",
            "opencode",
            "fixture",
            &observation,
        );
        event.timestamp = now + jiff::SignedDuration::from_secs(offset);
        event_log::append(&store.paths().events_log, &event).unwrap();
    };
    emit("a", 0, "tmux:%1", 42, true);
    emit("a", 1, "tmux:%2", std::process::id(), false);
    emit("b", 2, "tmux:%2", std::process::id(), false);
    let owner = |store: &Store| {
        let audit = store.runtime_projection(RuntimeScope::Audit).unwrap();
        let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            workspace_id.clone(),
            audit.agents.to_vec(),
            now,
        );
        snapshot.reap_stale_sessions();
        let mut pane = crate::pane::PaneRef::from_id(PaneId::parse("tmux:%2").unwrap());
        pane.command = Some("opencode".into());
        pane.cwd = Some("/repo/main".into());
        snapshot
            .with_live_panes(vec![pane])
            .worktree_groups
            .iter()
            .flat_map(|group| group.rows.iter())
            .find(|row| row.is_agent())
            .unwrap()
            .id
            .clone()
    };
    let before = owner(&store);
    assert_eq!(store.reap_dead_sessions().unwrap(), 1);
    let after = owner(&store);
    let audit = store.runtime_projection(RuntimeScope::Audit).unwrap();
    let b_ended = audit
        .agents
        .iter()
        .find(|row| row.agent_id == "b")
        .unwrap()
        .ended_at;
    assert_eq!(
        (before, after, b_ended),
        ("b".into(), "b".into(), None),
        "the new managed conversation owns the pane through both reaps"
    );
    for rotate in [false, true] {
        if rotate {
            store.rotate_event_log(0, None).unwrap();
        }
        std::fs::remove_file(store.paths().rollup_cache().unwrap()).ok();
        let cold = Store::open(store.paths().clone(), store.runtime_paths().clone()).unwrap();
        assert_eq!(owner(&cold), "b");
    }
}

#[cfg(unix)]
#[test]
fn certificate_dead_replacement_bypasses_roster_and_replays_durably() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut older = fresh_pane_lifecycle(&workspace_id, "interrupted", "%1");
    older.timestamp = now - Duration::from_secs(4);
    let mut turn_started = turn_started_lifecycle(&workspace_id, "interrupted");
    turn_started.timestamp = now - Duration::from_secs(3);
    let interrupted_at = now - Duration::from_secs(2);
    let mut replacement = fresh_pane_lifecycle(&workspace_id, "replacement", "%1");
    replacement.timestamp = now - Duration::from_secs(1);
    for event in [older, turn_started, replacement] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }
    live_roster::publish(
        &store.paths().live_roster,
        [(
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("interrupted"),
        )]
        .into_iter()
        .collect(),
    )
    .expect("publish roster");

    assert_eq!(
        store.reap_dead_sessions().expect("reap without evidence"),
        0,
        "structural conflict alone keeps the running owner"
    );

    let context = AgentContext {
        settle: Some(TurnSettle::new(
            interrupted_at,
            TurnSettleOutcome::Interrupted,
        )),
        ..AgentContext::new("codex", interrupted_at)
    };
    crate::store::agent_context::write(
        store.runtime_paths(),
        "codex",
        "interrupted",
        &context,
        None,
        false,
    )
    .expect("write interruption certificate");

    assert_eq!(
        store.reap_dead_sessions().expect("reap interrupted owner"),
        1
    );
    assert_eq!(store.reap_dead_sessions().expect("idempotent reap"), 0);

    let audit = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("replay audit projection");
    assert!(
        audit
            .agents
            .iter()
            .any(|agent| { agent.agent_id == "interrupted" && agent.ended_at.is_some() })
    );
    assert!(
        audit
            .agents
            .iter()
            .any(|agent| { agent.agent_id == "replacement" && agent.ended_at.is_none() })
    );
    assert!(
        store
            .read_events()
            .expect("read events")
            .iter()
            .any(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLifecycle(payload)
                        if payload.event_name.as_deref() == Some("ReapedSuperseded")
                            && payload.observation.agent_id.as_deref() == Some("interrupted")
                )
            })
    );
}

#[cfg(unix)]
#[test]
fn provider_error_certificate_reaps_the_replaced_owner() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut older = fresh_pane_lifecycle(&workspace_id, "overloaded", "%1");
    older.timestamp = now - Duration::from_secs(4);
    let mut turn_started = turn_started_lifecycle(&workspace_id, "overloaded");
    turn_started.timestamp = now - Duration::from_secs(3);
    let error_at = now - Duration::from_secs(2);
    let mut replacement = forked_pane_lifecycle(&workspace_id, "replacement", "%1");
    replacement.timestamp = now - Duration::from_secs(1);
    for event in [older, turn_started, replacement] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }

    let context = AgentContext {
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::PausedOverloaded,
            at: error_at,
            label: Some("server_overloaded".to_owned()),
            refill_at: None,
        }),
        ..AgentContext::new("codex", error_at)
    };
    crate::store::agent_context::write(
        store.runtime_paths(),
        "codex",
        "overloaded",
        &context,
        None,
        false,
    )
    .expect("write overload certificate");

    assert_eq!(
        store.reap_dead_sessions().expect("reap overloaded owner"),
        1
    );
}

#[cfg(unix)]
#[test]
fn cleanly_rested_primary_is_not_reaped_by_a_fork() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut primary = fresh_pane_lifecycle(&workspace_id, "primary", "%1");
    primary.timestamp = now - Duration::from_secs(3);
    let mut completed = turn_lifecycle(
        &workspace_id,
        "primary",
        "Stop",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    completed.timestamp = now - Duration::from_secs(2);
    let mut fork = forked_pane_lifecycle(&workspace_id, "fork", "%1");
    fork.timestamp = now - Duration::from_secs(1);
    for event in [primary, completed, fork] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }

    assert_eq!(store.reap_dead_sessions().expect("keep clean primary"), 0);
}

#[cfg(unix)]
#[test]
fn failed_primary_is_reaped_by_a_fork() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut primary = fresh_pane_lifecycle(&workspace_id, "primary", "%1");
    primary.timestamp = now - Duration::from_secs(4);
    let mut started = turn_started_lifecycle(&workspace_id, "primary");
    started.timestamp = now - Duration::from_secs(3);
    let mut failed = turn_lifecycle(
        &workspace_id,
        "primary",
        "Stop",
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
    );
    failed.timestamp = now - Duration::from_secs(2);
    let mut fork = forked_pane_lifecycle(&workspace_id, "fork", "%1");
    fork.timestamp = now - Duration::from_secs(1);
    for event in [primary, started, failed, fork] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }

    assert_eq!(store.reap_dead_sessions().expect("reap failed primary"), 1);
}

#[cfg(unix)]
#[test]
fn stale_provider_certificate_does_not_reap_the_owner() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut older = fresh_pane_lifecycle(&workspace_id, "stale", "%1");
    older.timestamp = now - Duration::from_secs(4);
    let mut turn_started = turn_started_lifecycle(&workspace_id, "stale");
    turn_started.timestamp = now - Duration::from_secs(2);
    let mut replacement = fresh_pane_lifecycle(&workspace_id, "replacement", "%1");
    replacement.timestamp = now - Duration::from_secs(1);
    for event in [older, turn_started, replacement] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }

    let context = AgentContext {
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::PausedOverloaded,
            at: now - Duration::from_secs(3),
            label: Some("server_overloaded".to_owned()),
            refill_at: None,
        }),
        ..AgentContext::new("codex", now - Duration::from_secs(3))
    };
    crate::store::agent_context::write(
        store.runtime_paths(),
        "codex",
        "stale",
        &context,
        None,
        false,
    )
    .expect("write stale certificate");

    assert_eq!(store.reap_dead_sessions().expect("keep active owner"), 0);
}

#[cfg(unix)]
#[test]
fn late_tool_of_interrupted_turn_rests_and_is_superseded() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut older = fresh_pane_lifecycle(&workspace_id, "interrupted", "%1");
    older.timestamp = now - Duration::from_secs(5);
    let mut turn_started = turn_started_lifecycle(&workspace_id, "interrupted");
    turn_started.timestamp = now - Duration::from_secs(4);
    let mut interrupted = turn_lifecycle(
        &workspace_id,
        "interrupted",
        "Interrupt",
        LifecycleSignal::TurnInterrupted {
            turn_id: Some("turn-1".to_owned()),
        },
    );
    interrupted.timestamp = now - Duration::from_secs(3);
    let mut late_tool = turn_lifecycle(
        &workspace_id,
        "interrupted",
        "PostToolUse",
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Mutating,
            name: Some("Bash".to_owned()),
            native_key: None,
            turn_id: Some("turn-1".to_owned()),
        },
    );
    late_tool.timestamp = now - Duration::from_secs(2);
    let mut replacement = fresh_pane_lifecycle(&workspace_id, "replacement", "%1");
    replacement.timestamp = now - Duration::from_secs(1);
    for event in [older, turn_started, interrupted, late_tool, replacement] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }
    live_roster::publish(
        &store.paths().live_roster,
        [(
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("interrupted"),
        )]
        .into_iter()
        .collect(),
    )
    .expect("publish roster");

    assert_eq!(
        store.reap_dead_sessions().expect("reap superseded owner"),
        1
    );
    assert!(
        store
            .read_events()
            .expect("read events")
            .iter()
            .any(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLifecycle(payload)
                        if payload.event_name.as_deref() == Some("ReapedSuperseded")
                            && payload.observation.agent_id.as_deref() == Some("interrupted")
                )
            })
    );
}

#[cfg(unix)]
#[test]
fn parking_protects_superseded_owner_but_roster_does_not() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    let mut older = fresh_pane_lifecycle(&workspace_id, "older", "%1");
    older.timestamp = now - Duration::from_secs(2);
    let mut replacement = fresh_pane_lifecycle(&workspace_id, "replacement", "%1");
    replacement.timestamp = now - Duration::from_secs(1);
    for event in [older, replacement] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }
    let older_key = (
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("older"),
    );
    live_roster::publish(
        &store.paths().live_roster,
        [older_key.clone()].into_iter().collect(),
    )
    .expect("publish roster");
    pending_recovery::park(store.paths(), &[older_key.clone()].into()).expect("park");

    assert_eq!(store.reap_dead_sessions().expect("parked reap"), 0);
    pending_recovery::settle(store.paths(), &[older_key.clone()].into()).expect("settle");
    assert_eq!(store.reap_dead_sessions().expect("reap superseded"), 1);
    let audit = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("audit projection");
    assert!(audit.ended.contains(&older_key));
}

#[test]
fn parked_paneless_teammate_cannot_supersede_an_unparked_owner() {
    let (_dir, store, workspace_id) = store();
    let now = Timestamp::now();
    for (id, age) in [("older", 2), ("parked", 1)] {
        let mut event = worktree_lifecycle(
            &workspace_id,
            id,
            None,
            None,
            "/repo/team",
            "team",
            LifecycleSignal::Registered,
        );
        event.timestamp = now - Duration::from_secs(age);
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }
    let parked = [(
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("parked"),
    )]
    .into();
    pending_recovery::park(store.paths(), &parked).expect("park");
    assert_eq!(store.reap_dead_sessions().expect("parked reap"), 0);
    pending_recovery::settle(store.paths(), &parked).expect("settle");
    assert_eq!(store.reap_dead_sessions().expect("settled reap"), 1);
}

#[cfg(unix)]
#[test]
fn pending_children_are_reaped_only_when_their_owner_is_dead() {
    let (_dir, store, workspace_id) = store();
    for (id, pid, child) in [
        ("root", Some(u32::MAX), false),
        ("dead-child", Some(u32::MAX), true),
        ("young-child", None, true),
    ] {
        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        observation.agent_pid = pid;
        observation.worktree_path = Some(format!("/repo/{id}"));
        if child {
            observation.parent_agent_id = Some("root".into());
            observation.launch.parent_agent_id = Some("root".into());
            observation.launch.launch_depth = Some(1);
        }
        event_log::append(
            &store.paths().events_log,
            &EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "rimz-test",
                "codex",
                "SessionStart",
                &observation,
            ),
        )
        .unwrap();
    }
    let key = |id: &str| (AgentKind::new_unchecked("codex"), AgentSessionId::from(id));
    let pending = ["root", "dead-child", "young-child"].map(key).into();
    pending_recovery::park(store.paths(), &pending).unwrap();

    assert_eq!(store.reap_dead_sessions().unwrap(), 1);
    let audit = store.runtime_projection(RuntimeScope::Audit).unwrap();
    assert_eq!(audit.ended, [key("dead-child")].into());
    assert!(store.read_events().unwrap().iter().any(|event| {
        matches!(event.kind(), EventKind::AgentLifecycle(payload)
            if payload.event_name.as_deref() == Some("ReapedDead")
                && payload.observation.agent_id.as_deref() == Some("dead-child"))
    }));
}

#[cfg(unix)]
#[test]
fn parked_recovery_candidates_survive_the_roster_until_settled() {
    let (_dir, store, workspace_id) = store();
    let mut stale = lifecycle(&workspace_id, "stale", None, None);
    stale.timestamp =
        Timestamp::now() - Duration::from_secs((session_death::GHOST_SESSION_TTL_SECS + 60) as u64);
    for event in [
        lifecycle(&workspace_id, "recoverable", Some(u32::MAX), None),
        stale,
    ] {
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }
    let keys = ["recoverable", "stale"]
        .map(|id| (AgentKind::new_unchecked("codex"), AgentSessionId::from(id)))
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    live_roster::publish(&store.paths().live_roster, keys.clone()).expect("publish roster");

    assert_eq!(store.reap_dead_sessions().expect("rostered reap"), 0);

    pending_recovery::park(store.paths(), &keys).expect("park roster");
    std::fs::remove_file(&store.paths().live_roster).expect("remove roster");
    assert_eq!(store.reap_dead_sessions().expect("parked reap"), 0);
    let parked = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("parked projection");
    assert!(parked.ended.is_disjoint(&keys));

    pending_recovery::settle(store.paths(), &keys).expect("settle");
    assert_eq!(store.reap_dead_sessions().expect("settled reap"), 2);
    let reaped = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("reaped projection");
    assert!(reaped.ended.is_superset(&keys));
}

#[cfg(unix)]
#[test]
fn retire_worktree_sessions_ends_matching_dead_and_unknown_roots() {
    let (_dir, store, workspace_id) = store();
    let removed_path = Path::new("/r/a");
    for (agent_id, pid, parent, path, branch) in [
        ("dead-root", Some(u32::MAX), None, "/r/a/./", "b"),
        ("pidless-root", None, None, "/r/b", "a"),
        ("live-root", Some(std::process::id()), None, "/r/a", "a"),
        ("other-root", None, None, "/r/b", "b"),
        ("already-ended", None, None, "/r/a", "a"),
        ("child", None, Some("dead-root"), "/r/a", "a"),
    ] {
        let event = worktree_lifecycle(
            &workspace_id,
            agent_id,
            pid,
            parent,
            path,
            branch,
            LifecycleSignal::Registered,
        );
        event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    }
    let ended = worktree_lifecycle(
        &workspace_id,
        "already-ended",
        None,
        None,
        "/r/a",
        "a",
        LifecycleSignal::Ended,
    );
    event_log::append(&store.paths().events_log, &ended).expect("append end lifecycle");

    assert_eq!(
        store
            .retire_worktree_sessions(removed_path, Some("a"))
            .expect("retire worktree sessions"),
        2
    );

    let audit = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("audit projection");
    for agent_id in ["dead-root", "pidless-root"] {
        assert!(
            audit
                .agents
                .iter()
                .any(|agent| agent.agent_id == agent_id && agent.ended_at.is_some()),
            "expected {agent_id} to be retired"
        );
    }
    for agent_id in ["live-root", "other-root", "child"] {
        assert!(
            audit
                .agents
                .iter()
                .any(|agent| agent.agent_id == agent_id && agent.ended_at.is_none()),
            "expected {agent_id} to stay active"
        );
    }
    let runtime = store
        .runtime_projection(RuntimeScope::Runtime)
        .expect("runtime projection");
    assert!(
        runtime
            .agents
            .iter()
            .all(|agent| agent.agent_id != "dead-root" && agent.agent_id != "pidless-root")
    );
    let mut retired_ids = store
        .read_events()
        .expect("read lifecycle events")
        .iter()
        .filter_map(|event| match event.kind() {
            EventKind::AgentLifecycle(payload)
                if payload.event_name.as_deref() == Some("WorktreeRemoved") =>
            {
                payload
                    .observation
                    .agent_id
                    .as_ref()
                    .map(|agent_id| agent_id.as_str().to_owned())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    retired_ids.sort();
    assert_eq!(retired_ids, ["dead-root", "pidless-root"]);
}

#[cfg(unix)]
#[test]
fn retire_worktree_sessions_bypasses_live_roster_protection() {
    let (_dir, store, workspace_id) = store();
    let event = lifecycle(&workspace_id, "recoverable", Some(u32::MAX), None);
    event_log::append(&store.paths().events_log, &event).expect("append lifecycle");
    let key = (
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("recoverable"),
    );
    live_roster::publish(
        &store.paths().live_roster,
        [key.clone()].into_iter().collect(),
    )
    .expect("publish roster");

    assert_eq!(
        store
            .retire_worktree_sessions(Path::new("/repo/recoverable"), None)
            .expect("retire protected session"),
        1
    );
    let audit = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("audit projection");
    assert!(audit.ended.contains(&key));
}

#[test]
fn retired_session_revives_on_next_lifecycle_event() {
    let (_dir, store, workspace_id) = store();
    let registered = lifecycle(&workspace_id, "resumed", None, None);
    event_log::append(&store.paths().events_log, &registered).expect("append lifecycle");
    assert_eq!(
        store
            .retire_worktree_sessions(Path::new("/repo/resumed"), None)
            .expect("retire session"),
        1
    );

    let resumed = lifecycle(&workspace_id, "resumed", None, None);
    store
        .append_event(&resumed)
        .expect("append resume lifecycle");
    let audit = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("audit projection");
    assert!(
        audit
            .agents
            .iter()
            .any(|agent| agent.agent_id == "resumed" && agent.ended_at.is_none())
    );
}

#[test]
fn reap_claim_tracks_missing_fresh_and_aged_stamp() {
    let (_dir, store, _workspace_id) = store();
    let stamp = store.paths().cache_dir.join(DEAD_REAP_STAMP);

    assert!(
        debounce::claim(&stamp, REAP_INTERVAL),
        "missing stamp claims"
    );
    assert!(stamp.exists());
    assert!(
        !debounce::claim(&stamp, REAP_INTERVAL),
        "fresh stamp does not claim"
    );

    std::fs::File::options()
        .write(true)
        .open(&stamp)
        .expect("stamp exists")
        .set_modified(SystemTime::now() - REAP_INTERVAL - Duration::from_secs(1))
        .expect("age stamp");
    assert!(debounce::claim(&stamp, REAP_INTERVAL), "aged stamp claims");
}

#[test]
fn a_derived_end_carries_the_launch_and_epoch_observed_on_its_row() {
    let (_dir, store, workspace_id) = store();
    let reservation = EventEnvelope::agent_launched(
        workspace_id.clone(),
        "rimz-test",
        &AgentKind::new_unchecked("codex"),
        crate::store::event::AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: "launch_b".into(),
            launch_id: Some("launch_a".into()),
            agent_name: "coder".to_owned(),
            agent_name_explicit: false,
            launch: LaunchParams {
                epoch: Some(2),
                ..LaunchParams::default()
            },
            state: crate::store::event::AgentLaunchState::Bound,
            run_id: None,
            pane_id: None,
            runtime_owner: None,
            worktree_path: None,
            worktree_branch: None,
            prompt: None,
            description: None,
        },
    );
    let mut registered = lifecycle(&workspace_id, "s2", Some(u32::MAX), None);
    let mut params = registered.params_value();
    params["launch_id"] = json!("launch_a");
    params["epoch"] = json!(2);
    registered.params = serde_json::value::to_raw_value(&params).unwrap();
    for event in [reservation, registered] {
        event_log::append(&store.paths().events_log, &event).expect("append event");
    }

    assert_eq!(store.reap_dead_sessions().expect("reap dead sessions"), 1);

    let events = store.read_events().expect("read events");
    let end = events
        .iter()
        .rev()
        .find_map(|event| match event.kind() {
            EventKind::AgentLifecycle(payload)
                if payload.event_name.as_deref() == Some("ReapedDead") =>
            {
                Some(payload)
            }
            _ => None,
        })
        .expect("derived end");
    assert_eq!(end.observation.launch_id.as_deref(), Some("launch_a"));
    assert_eq!(end.observation.launch.epoch, Some(2));
}

#[test]
fn a_row_ends_once_a_fresh_session_registers_in_its_pane_at_a_later_epoch() {
    let ends = |epoch: u32, pane: &str, session: Option<&str>| {
        let (_dir, store, workspace_id) = store();
        for (reservation, session, epoch, pane) in [
            ("launch_a", Some("old"), 0, "%3"),
            ("launch_b", session, epoch, pane),
        ] {
            let pane = PaneId::from_parts(MuxName::Tmux, pane);
            let launch = LaunchParams {
                epoch: Some(epoch),
                ..LaunchParams::default()
            };
            let reserved = EventEnvelope::agent_launched(
                workspace_id.clone(),
                "rimz-test",
                &AgentKind::new_unchecked("claude"),
                crate::store::event::AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: reservation.into(),
                    launch_id: Some("launch_a".into()),
                    agent_name: "coder".to_owned(),
                    agent_name_explicit: false,
                    launch: launch.clone(),
                    state: crate::store::event::AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(pane.clone()),
                    runtime_owner: None,
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            );
            event_log::append(&store.paths().events_log, &reserved).expect("append reservation");
            let Some(session) = session else { continue };
            let mut observation = AgentLifecycleObservation::new(
                Some(AgentSessionId::from(session)),
                LifecycleSignal::Registered,
            );
            observation.launch_id = Some("launch_a".into());
            observation.launch = launch;
            observation.pane_id = Some(pane);
            let registered = EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            );
            event_log::append(&store.paths().events_log, &registered).expect("append lifecycle");
        }
        store.reap_dead_sessions().expect("reap dead sessions");
        store
            .audit_rows()
            .expect("audit rows")
            .iter()
            .filter(|row| row.ended_at.is_some())
            .map(|row| row.agent_id.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(ends(1, "%3", Some("fresh")), ["old"]);
    assert_eq!(ends(1, "%4", Some("fresh")), [] as [String; 0]);
    assert_eq!(ends(1, "%3", None), [] as [String; 0]);
}

#[test]
fn reap_keeps_open_row_when_higher_epoch_in_same_pane_already_ended() {
    let (_dir, store, workspace_id) = store();
    let pane = PaneId::from_parts(MuxName::Tmux, "%3");
    let live_owner =
        crate::store::runtime::current_process_owner(RuntimeOwnerKind::Agent, "coder-live");

    for (reservation, session, epoch, owner) in [
        ("launch_a", "old", 0, Some(live_owner)),
        ("launch_b", "fresh", 1, None),
    ] {
        let launch = LaunchParams {
            epoch: Some(epoch),
            ..LaunchParams::default()
        };
        let reserved = EventEnvelope::agent_launched(
            workspace_id.clone(),
            "rimz-test",
            &AgentKind::new_unchecked("claude"),
            crate::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: reservation.into(),
                launch_id: Some("launch_a".into()),
                agent_name: "coder".to_owned(),
                agent_name_explicit: false,
                launch: launch.clone(),
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(pane.clone()),
                runtime_owner: owner.clone(),
                worktree_path: None,
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        );
        event_log::append(&store.paths().events_log, &reserved).expect("append reservation");

        let mut observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(session)),
            LifecycleSignal::Registered,
        );
        observation.launch_id = Some("launch_a".into());
        observation.launch = launch;
        observation.pane_id = Some(pane.clone());
        observation.runtime_owner = owner;
        let registered = EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &observation,
        );
        event_log::append(&store.paths().events_log, &registered).expect("append lifecycle");
    }

    let ended = EventEnvelope::agent_lifecycle(
        workspace_id,
        "rimz-test",
        "claude",
        "SessionEnd",
        &AgentLifecycleObservation::new(
            Some(AgentSessionId::from("fresh")),
            LifecycleSignal::Ended,
        ),
    );
    event_log::append(&store.paths().events_log, &ended).expect("append session end");

    assert_eq!(store.reap_dead_sessions().expect("reap dead sessions"), 0);
    let audit = store.audit_rows().expect("audit rows");
    let old = audit
        .find("claude", &AgentSessionId::from("old"))
        .expect("old row");
    assert!(
        old.ended_at.is_none(),
        "an ended higher-epoch row must not reap an open older row"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn retire_worktree_sessions_preserves_foreign_namespace_agent() {
    let (_dir, store, workspace_id) = store();
    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let mut event = worktree_lifecycle(
        &workspace_id,
        "foreign-root",
        Some(999_999),
        None,
        "/r/a",
        "a",
        LifecycleSignal::Registered,
    );
    let mut params = event.params_value();
    params["runtime_owner"] = serde_json::to_value(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "foreign-root",
        999_999,
        Some(format!("ns:{current_ns}9:42")),
    ))
    .unwrap();
    event.params = serde_json::value::to_raw_value(&params).unwrap();
    event_log::append(&store.paths().events_log, &event).expect("append lifecycle");

    assert_eq!(
        store
            .retire_worktree_sessions(Path::new("/r/a"), Some("a"))
            .expect("retire worktree sessions"),
        0
    );
    let audit = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("audit projection");
    assert!(
        audit
            .agents
            .iter()
            .any(|agent| agent.agent_id == "foreign-root" && agent.ended_at.is_none())
    );
}
