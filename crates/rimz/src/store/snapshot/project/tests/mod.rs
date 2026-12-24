use std::collections::{BTreeMap, BTreeSet};

use super::*;

use super::super::view::{attach_sub_agents, row_from_agent, sub_agent_from_state};
use crate::agents::lifecycle::TurnPhase;
use crate::agents::{AgentStatus, LaunchParams, PermissionMode, SessionOrigin};
use crate::config::effective::ProfileScope;
use crate::ids::{AgentKind, AgentSessionId, PaneId, WorkspaceId};
use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
use crate::store::event::{
    AgentAttachPayload, AgentLaunchPayload, AgentLaunchState, EventEnvelope,
};
use crate::store::snapshot::SidebarSnapshot;
use crate::store::snapshot::testkit::*;
use jiff::Timestamp;
use serde_json::json;

fn reduce_agent_states_seeded_with_identity(
    seed: BTreeMap<(AgentKind, AgentSessionId), Arc<AgentState>>,
    identity_state: AgentIdentityState,
    events: &[FoldEvent<'_>],
) -> (
    BTreeMap<(AgentKind, AgentSessionId), Arc<AgentState>>,
    AgentIdentityState,
) {
    super::reduce_agent_states_seeded_with_identity(
        seed,
        identity_state,
        events,
        false,
        &FoldCarryover::default(),
    )
}

fn raw_lifecycle(source: &str, params: serde_json::Value) -> EventEnvelope {
    raw_lifecycle_in(&workspace(), source, params)
}

fn raw_lifecycle_in(
    workspace: &WorkspaceId,
    source: &str,
    params: serde_json::Value,
) -> EventEnvelope {
    EventEnvelope::new(
        workspace.clone(),
        "session",
        source,
        "agent-hook",
        "agent.lifecycle",
        params,
    )
}

fn raw_lifecycle_at(
    source: &str,
    secs_after_epoch: i64,
    params: serde_json::Value,
) -> EventEnvelope {
    let mut event = raw_lifecycle(source, params);
    event.timestamp = Timestamp::from_second(epoch().as_second() + secs_after_epoch).unwrap();
    event
}

fn same_process_registration(
    id: &str,
    name: &str,
    secs_after_epoch: i64,
    pane_id: &str,
    owner_pid: u32,
) -> EventEnvelope {
    raw_lifecycle_at(
        "codex",
        secs_after_epoch,
        json!({
            "agent_id": id,
            "agent_name": name,
            "origin": "fresh",
            "signal": { "signal": "registered" },
            "pane_id": pane_id,
            "pane_process_start": "pane-start",
            "runtime_owner": {
                "kind": "agent",
                "subject_id": id,
                "pid": owner_pid,
                "process_start": "agent-start",
            },
        }),
    )
}

fn indexed_launch_agent(
    id: &str,
    pane_id: &str,
    owner_pid: u32,
    launch_id: Option<&str>,
) -> AgentState {
    let mut agent = crate::testkit::agent_state("codex", id, epoch());
    agent.launch_id = launch_id.map(AgentSessionId::from);
    agent.registered_at = Some(epoch());
    agent.pane = Some(crate::pane::PaneRef {
        pane_process_start: Some(epoch()),
        ..crate::pane::PaneRef::from_id(PaneId::parse(pane_id).expect("pane id"))
    });
    agent.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        id,
        owner_pid,
        Some("agent-start".to_owned()),
    ));
    agent
}

fn launch_payload(agent_id: &str, agent_name: &str) -> AgentLaunchPayload {
    AgentLaunchPayload {
        system_prompt_digest: None,
        agent_id: agent_id.into(),
        launch_id: None,
        agent_name: agent_name.to_owned(),
        agent_name_explicit: false,
        launch: LaunchParams::default(),
        state: AgentLaunchState::Bound,
        run_id: None,
        pane_id: None,
        runtime_owner: None,
        worktree_path: Some("/tmp/x".to_owned()),
        worktree_branch: Some("main".to_owned()),
        prompt: Some("boot".to_owned()),
        description: None,
    }
}

fn launch_event(kind: &str, payload: AgentLaunchPayload) -> EventEnvelope {
    EventEnvelope::agent_launched(
        workspace(),
        "session",
        &AgentKind::new_unchecked(kind),
        payload,
    )
}

#[test]
fn molt_link_survives_launch_registration_rotation_and_sparse_observations() {
    let mut payload = launch_payload("launch_new", "coder");
    payload.launch_id = Some("launch_new".into());
    payload.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "launch_new",
        100,
        Some("agent-start".into()),
    ));
    payload.launch.molted_from = Some("launch_old".into());
    payload.pane_id = Some(PaneId::parse("tmux:%1").unwrap());
    let events = [
        launch_event("codex", payload),
        same_process_registration("registered", "coder", 1, "tmux:%1", 100),
        same_process_registration("rotated", "coder", 2, "tmux:%1", 100),
        raw_lifecycle_at(
            "codex",
            3,
            json!({
                "agent_id": "rotated", "signal": { "signal": "turn_started" }
            }),
        ),
    ];
    for end in 1..=events.len() {
        let agents = reduce_agent_states(&events[..end]);
        let agent = agents
            .iter()
            .find(|agent| {
                agent.agent_id == events[end - 1].params_value()["agent_id"].as_str().unwrap()
            })
            .unwrap();
        assert_eq!(
            agent.molted_from.as_deref(),
            Some("launch_old"),
            "prefix {end}"
        );
    }
}

#[test]
fn system_prompt_digest_survives_attach_and_absent_launch_values() {
    let digest = "a".repeat(64);
    let launch = |digest: Option<&str>| {
        let mut event = launch_event("claude", launch_payload("launch_session", "coder"));
        let mut params: serde_json::Value = serde_json::from_str(event.params.get()).unwrap();
        if let Some(digest) = digest {
            params["system_prompt_digest"] = json!(digest);
        }
        event.params = serde_json::value::to_raw_value(&params).unwrap();
        event
    };
    let folded_digest = |events: &[EventEnvelope]| {
        serde_json::to_value(&reduce_agent_states(events)[0]).unwrap()["system_prompt_digest"]
            .clone()
    };
    let mut events = vec![launch(Some(&digest))];
    assert_eq!(folded_digest(&events), json!(digest));
    events.push(attach_event(
        "claude",
        "launch_session",
        None,
        "tmux:%4",
        None,
        7,
    ));
    assert_eq!(folded_digest(&events), json!(digest));
    events.push(launch(None));
    assert_eq!(folded_digest(&events), json!(digest));
    let replacement = "b".repeat(64);
    events.push(launch(Some(&replacement)));
    assert_eq!(folded_digest(&events), json!(replacement));
    assert_eq!(folded_digest(&[launch(None)]), serde_json::Value::Null);
}

#[test]
fn launch_warnings_replace_carry_and_ignore_unknown_rows() {
    let warning = |id: &str, warnings: Vec<&str>| {
        EventEnvelope::new(
            workspace(),
            "session",
            "codex",
            "agent",
            "agent.launch_warnings",
            json!({"agent_id": id, "launch_id": "launch-1", "warnings": warnings}),
        )
    };
    let mut events = vec![
        launch_event(
            "codex",
            AgentLaunchPayload {
                state: AgentLaunchState::Starting,
                ..launch_payload("launch-1", "coder")
            },
        ),
        warning("launch-1", vec!["degraded launch"]),
    ];
    let states = reduce_agent_states(&events);
    assert_eq!(
        serde_json::to_value(&states[0]).unwrap()["launch_warnings"],
        json!(["degraded launch"])
    );
    events.push(warning("unknown", vec!["ignored"]));
    assert_eq!(reduce_agent_states(&events).len(), 1);
    events.push(warning("launch-1", vec![]));
    let states = reduce_agent_states(&events);
    assert!(
        serde_json::to_value(&states[0])
            .unwrap()
            .get("launch_warnings")
            .is_none()
    );
}

#[test]
fn launch_warnings_survive_adoption_turns_and_successor_conversations() {
    let pane_id = "tmux:%4";
    let owner_pid = 168;
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some("launch-1".into()),
            pane_id: Some(PaneId::parse(pane_id).unwrap()),
            runtime_owner: Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "launch-1",
                owner_pid,
                Some("agent-start".into()),
            )),
            ..launch_payload("launch-1", "coder-card")
        },
    );
    let warning = |id: &str, text: &str| {
        EventEnvelope::new(
            workspace(),
            "session",
            "codex",
            "agent",
            "agent.launch_warnings",
            json!({"agent_id": id, "launch_id": "launch-1", "warnings": [text]}),
        )
    };
    let mut events = vec![
        launch,
        warning("launch-1", "original warning"),
        same_process_registration("primary", "coder-card", 2, pane_id, owner_pid),
        raw_lifecycle_at(
            "codex",
            3,
            json!({"agent_id": "primary", "signal": {"signal": "turn_started"}}),
        ),
        same_process_registration("successor", "successor-card", 4, pane_id, owner_pid),
    ];
    let agents = reduce_agent_states(&events);
    for id in ["primary", "successor"] {
        let agent = agents.iter().find(|agent| agent.agent_id == id).unwrap();
        assert_eq!(
            serde_json::to_value(agent).unwrap()["launch_warnings"],
            json!(["original warning"])
        );
    }
    events.push(warning("successor", "resume warning"));
    let agents = reduce_agent_states(&events);
    let agent = agents
        .iter()
        .find(|agent| agent.agent_id == "successor")
        .unwrap();
    assert_eq!(
        serde_json::to_value(agent).unwrap()["launch_warnings"],
        json!(["resume warning"])
    );
}

fn attach_event(
    kind: &str,
    agent_id: &str,
    launch_id: Option<&str>,
    pane_id: &str,
    pane_pid: Option<u32>,
    owner_pid: u32,
) -> EventEnvelope {
    EventEnvelope::agent_attached(
        workspace(),
        "session",
        &AgentKind::new_unchecked(kind),
        AgentAttachPayload {
            epoch: None,
            login: None,
            record: None,
            tier: None,
            middleware: None,
            labels: Default::default(),
            mode: None,
            effective_isolation: None,
            agent_id: AgentSessionId::from(agent_id),
            isolation: None,
            launch_id: launch_id.map(AgentSessionId::from),
            pane_id: PaneId::parse(pane_id).expect("pane id"),
            pane_pid,
            runtime_owner: RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                agent_id,
                owner_pid,
                Some(format!("start-{owner_pid}")),
            ),
        },
    )
}

#[test]
fn attach_login_moves_the_stamp_and_an_absent_one_keeps_it() {
    let attach = |login: Option<&str>| {
        let EventKind::AgentAttach(payload) =
            attach_event("codex", "sess-1", Some("launch-1"), "tmux:%4", None, 7).kind()
        else {
            panic!("agent attach event")
        };
        EventEnvelope::agent_attached(
            workspace(),
            "session",
            &AgentKind::new_unchecked("codex"),
            AgentAttachPayload {
                login: login.map(|name| name.parse().expect("login name")),
                ..payload
            },
        )
    };
    let stamp = |events: &[EventEnvelope]| reduce_agent_states(events)[0].login_key().to_string();

    let born = attach(Some("work"));
    assert_eq!(stamp(std::slice::from_ref(&born)), "codex@work");
    // An event written before the field replays to the previous stamp.
    assert_eq!(stamp(&[born.clone(), attach(None)]), "codex@work");
    assert_eq!(
        stamp(&[born.clone(), attach(Some("personal"))]),
        "codex@personal"
    );
    let cleared = reduce_agent_states(&[born, attach(Some("default"))]);
    assert_eq!(cleared[0].login, None);
}

fn raw_launch(
    state: AgentLaunchState,
    agent_id: &str,
    agent_name: &str,
    pane_id: Option<&str>,
) -> EventEnvelope {
    raw_launch_with_description(state, agent_id, agent_name, pane_id, None)
}

fn raw_launch_with_description(
    state: AgentLaunchState,
    agent_id: &str,
    agent_name: &str,
    pane_id: Option<&str>,
    description: Option<&str>,
) -> EventEnvelope {
    launch_event(
        "claude",
        AgentLaunchPayload {
            state,
            pane_id: pane_id.map(|raw| PaneId::parse(raw).expect("pane id")),
            description: description.map(ToOwned::to_owned),
            ..launch_payload(agent_id, agent_name)
        },
    )
}

mod background_shells;
mod capability;
mod compaction;
mod lane;
mod pane_binding;
mod phase_status;
mod prompt_task;
mod soft_compact;
mod subagents;
mod swap;
mod timestamps;
mod tool_stats;
mod tune;

#[test]
fn attach_moves_only_pane_and_runtime_owner() {
    let prior = reduce_agent_states(&[raw_lifecycle_at(
        "codex",
        1,
        json!({
            "agent_id": "sess-resumed",
            "agent_name": "steady-coder",
            "kind_ordinal": 4,
            "signal": { "signal": "turn_started" },
            "pane_id": "tmux:%1",
            "runtime_owner": {
                "kind": "agent",
                "subject_id": "sess-resumed",
                "pid": 40,
                "process_start": "start-40",
            },
            "prompt": "keep the lifecycle intact",
        }),
    )])
    .pop()
    .expect("prior card");
    let attached = reduce_agent_states_seeded(
        BTreeMap::from([((prior.kind.clone(), prior.agent_id.clone()), prior.clone())]),
        &[attach_event(
            "codex",
            "sess-resumed",
            Some("launch-resumed"),
            "tmux:%4",
            Some(84),
            84,
        )],
    )
    .into_values()
    .next()
    .expect("attached card");

    assert_eq!(attached.registered_at, prior.registered_at);
    assert_eq!(attached.status, prior.status);
    assert_eq!(attached.phase, prior.phase);
    assert_eq!(attached.last_activity, prior.last_activity);
    assert_eq!(attached.turn_started_at, prior.turn_started_at);
    assert_eq!(attached.kind_ordinal, prior.kind_ordinal);
    assert_eq!(attached.name, prior.name);
    let mut expected = prior;
    expected.launch_id = Some(AgentSessionId::from("launch-resumed"));
    expected.pane = Some(PaneRef {
        pane_pid: Some(84),
        ..PaneRef::from_id(PaneId::parse("tmux:%4").expect("pane id"))
    });
    expected.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "sess-resumed",
        84,
        Some("start-84".to_owned()),
    ));
    assert_eq!(attached, expected);
}

#[test]
fn resumed_registration_revives_the_attached_card() {
    for kind in ["codex", "claude"] {
        let prior = reduce_agent_states(&[
            raw_lifecycle_at(
                kind,
                1,
                json!({
                    "agent_id": "child", "agent_name": "otter",
                    "signal": { "signal": "registered" },
                    "parent_agent_id": "parent", "parent_agent_kind": kind,
                    "launch_depth": 1,
                }),
            ),
            raw_lifecycle_at(
                kind,
                2,
                json!({
                    "agent_id": "child", "signal": { "signal": "ended" },
                }),
            ),
        ])
        .pop()
        .unwrap();
        assert!(prior.ended_at.is_some());
        assert_eq!(prior.parent_agent_id.as_deref(), Some("parent"));
        assert_eq!(prior.launch_depth, Some(1));
        let mut events = vec![
            attach_event(
                kind,
                "child",
                Some("launch-resumed"),
                "tmux:%4",
                Some(84),
                84,
            ),
            EventEnvelope::agent_lifecycle(
                workspace(),
                "session",
                kind,
                "rimz.agent-resumed",
                &crate::agents::AgentLifecycleObservation::new(
                    Some("child".into()),
                    crate::agents::LifecycleSignal::Registered,
                ),
            ),
        ];
        for provider_hook in [false, true] {
            if provider_hook {
                events.push(EventEnvelope::agent_lifecycle(
                    workspace(),
                    "session",
                    kind,
                    "SessionStart",
                    &crate::agents::AgentLifecycleObservation::new(
                        Some("child".into()),
                        crate::agents::LifecycleSignal::Registered,
                    ),
                ));
            }
            let resumed = reduce_agent_states_seeded(
                BTreeMap::from([((prior.kind.clone(), prior.agent_id.clone()), prior.clone())]),
                &events,
            )
            .into_values()
            .next()
            .unwrap();
            assert_eq!(resumed.ended_at, None);
            assert_eq!(resumed.status, AgentStatus::Idle);
            assert_eq!(resumed.launch_id.as_deref(), Some("launch-resumed"));
            assert_eq!(resumed.pane.as_ref().unwrap().pane_id.as_str(), "tmux:%4");
            assert_eq!(resumed.runtime_owner.as_ref().unwrap().pid, 84);
            assert_eq!(resumed.parent_agent_id, prior.parent_agent_id);
            assert_eq!(resumed.parent_agent_kind, prior.parent_agent_kind);
            assert_eq!(resumed.launch_depth, prior.launch_depth);
            assert_eq!(resumed.name, prior.name);
            assert_eq!(resumed.registered_at, prior.registered_at);
        }
    }
}

#[test]
fn legacy_attach_for_unknown_session_mints_no_card() {
    assert!(
        reduce_agent_states(&[attach_event(
            "codex",
            "unknown",
            None,
            "tmux:%4",
            Some(84),
            84,
        )])
        .is_empty()
    );
}

#[test]
fn checkout_survives_hooks_that_report_the_process_cwd() {
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch: LaunchParams {
                checkout: Some("/repo".into()),
                ..LaunchParams::default()
            },
            ..launch_payload("sess-empty", "searcher")
        },
    );
    let hook = raw_lifecycle(
        "codex",
        json!({"agent_id": "sess-empty", "signal": {"signal": "registered"}, "worktree_path": "/rimz/empty/room/searcher"}),
    );
    let states = reduce_agent_states(&[launch, hook]);
    assert_eq!(states[0].checkout.as_deref(), Some("/repo"));
    assert_eq!(
        states[0].worktree_path.as_deref(),
        Some("/rimz/empty/room/searcher")
    );
}

#[test]
fn attach_without_isolation_preserves_the_launch_setting() {
    for isolation in [None, Some(crate::config::Isolation::Host)] {
        let launch = launch_event(
            "codex",
            AgentLaunchPayload {
                launch: LaunchParams {
                    isolation,
                    ..LaunchParams::default()
                },
                ..launch_payload("sess-resumed", "coder")
            },
        );
        let attached = reduce_agent_states(&[
            launch,
            attach_event("codex", "sess-resumed", None, "tmux:%4", Some(84), 84),
        ]);
        assert_eq!(attached.len(), 1);
        assert_eq!(attached[0].isolation, isolation);
    }
}

#[test]
fn identified_attach_seeds_a_discovered_resume() {
    let states = reduce_agent_states(&[attach_event(
        "codex",
        "sess-discovered",
        Some("sess-discovered"),
        "tmux:%4",
        Some(84),
        84,
    )]);
    let state = states
        .iter()
        .find(|state| state.kind == "codex" && state.agent_id == "sess-discovered")
        .expect("identified attach seeds session");
    assert_eq!(state.isolation, None);
    assert_eq!(
        state.launch_id.as_deref(),
        Some("sess-discovered"),
        "the exported resume identity is durable before the provider starts"
    );
    assert_eq!(
        state.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&PaneId::parse("tmux:%4").expect("pane id"))
    );
}

#[test]
fn attach_effective_isolation_roundtrips_without_stamping_an_override() {
    let mut event = serde_json::to_value(attach_event(
        "codex",
        "profile-launch",
        Some("profile-launch"),
        "tmux:%4",
        Some(84),
        84,
    ))
    .unwrap();
    event["params"]["effective_isolation"] = json!("host");
    let event = serde_json::from_value(event).unwrap();
    let states = reduce_agent_states(&[event]);
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].isolation, None);
    let value = serde_json::to_value(&states[0]).unwrap();
    assert_eq!(value["effective_isolation"], "host");
    let state: AgentState = serde_json::from_value(value).unwrap();
    assert_eq!(
        state.runs_in(crate::config::Isolation::Scoped),
        crate::config::Isolation::Host
    );
    assert_eq!(
        serde_json::to_value(state).unwrap()["effective_isolation"],
        "host"
    );
}

#[test]
fn later_registration_in_attached_pane_supersedes_resumed_card() {
    let events = vec![
        raw_lifecycle_at(
            "codex",
            1,
            json!({
                "agent_id": "sess-resumed",
                "agent_name": "steady-coder",
                "signal": { "signal": "registered" },
                "runtime_owner": {
                    "kind": "agent",
                    "subject_id": "sess-resumed",
                    "pid": 40,
                    "process_start": "start-40",
                },
            }),
        ),
        attach_event(
            "codex",
            "sess-resumed",
            Some("launch-resumed"),
            "tmux:%4",
            Some(84),
            84,
        ),
        raw_lifecycle_at(
            "codex",
            2,
            json!({
                "agent_id": "sess-new",
                "agent_name": "new-coder",
                "signal": { "signal": "registered" },
                "pane_id": "tmux:%4",
                "runtime_owner": {
                    "kind": "agent",
                    "subject_id": "sess-new",
                    "pid": 85,
                    "process_start": "start-85",
                },
            }),
        ),
    ];
    let mut snapshot = room(reduce_agent_states(&events));
    snapshot.reap_stale_sessions();

    assert_eq!(snapshot.agents.len(), 1);
    assert_eq!(snapshot.agents[0].agent_id.as_str(), "sess-new");
}

#[test]
fn serialized_lifecycle_event_folds_like_constructed_event() {
    let event = raw_lifecycle_at(
        "claude",
        1,
        json!({
            "event_name": "SessionStart",
            "agent_id": "session-a",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
            "pane_id": "tmux:%1",
            "context_pct": 42,
            "context_window": 200_000,
            "total_tokens": 84_000,
        }),
    );
    let encoded = serde_json::to_vec(&event).expect("encode event");
    let decoded: EventEnvelope = serde_json::from_slice(&encoded).expect("decode event");

    assert_eq!(
        reduce_agent_states(&[decoded]),
        reduce_agent_states(&[event]),
        "RawValue envelope params must fold identically after event-log round trip"
    );
}

/// A duplicated key reads its last row as prior, and each assigned row
/// becomes the prior for that key's later rows: both copies land on the
/// last row's name and share one ordinal.
#[test]
fn backfill_duplicate_keys_read_the_last_row_then_the_assigned_one() {
    let first = agent("claude", "dup", AgentStatus::Idle, 1);
    let mut last = agent("claude", "dup", AgentStatus::Idle, 2);
    last.name = Some("otter".to_owned());
    let mut rows = vec![
        first.into(),
        last.into(),
        agent("claude", "other", AgentStatus::Idle, 3).into(),
    ];

    let state = backfill_agent_identities(&mut rows, AgentIdentityState::default());

    let identities: Vec<_> = rows
        .iter()
        .map(|row| (row.agent_id.as_str(), row.name.as_deref(), row.kind_ordinal))
        .collect();
    assert_eq!(identities[0], ("dup", Some("otter"), Some(1)));
    assert_eq!(identities[1], ("dup", Some("otter"), Some(1)));
    assert_eq!(identities[2].2, Some(2));
    assert_eq!(
        state.names.get("otter"),
        Some(&(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("dup")
        ))
    );
    assert_eq!(
        state.next_ordinal.get(&AgentKind::new_unchecked("claude")),
        Some(&3)
    );
}

#[test]
fn assigns_and_carries_card_identity() {
    let events = vec![
        raw_lifecycle_at(
            "claude",
            1,
            json!({
                "agent_id": "session-a",
                "agent_name": "lucid-atlas",
                "signal": { "signal": "registered" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "session-a",
                "signal": { "signal": "turn_started" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            3,
            json!({
                "agent_id": "session-b",
                "signal": { "signal": "registered" },
            }),
        ),
    ];

    let agents = reduce_agent_states(&events);
    let first = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "session-a")
        .expect("session-a");
    assert_eq!(first.name.as_deref(), Some("lucid-atlas"));
    assert_eq!(first.kind_ordinal, Some(1));
    let second = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "session-b")
        .expect("session-b");
    assert!(
        second
            .name
            .as_deref()
            .is_some_and(|name| name.contains('-'))
    );
    assert_ne!(second.name, first.name);
    assert_eq!(second.kind_ordinal, Some(2));
}

#[test]
fn rebirth_resets_ordinals_and_keeps_names() {
    let events = vec![
        raw_lifecycle_at(
            "claude",
            1,
            json!({
                "agent_id": "session-a",
                "agent_name": "lucid-atlas",
                "signal": { "signal": "registered" },
            }),
        ),
        EventEnvelope::session_rebirth(workspace(), "session"),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "session-a",
                "signal": { "signal": "registered" },
            }),
        ),
    ];

    let agents = reduce_agent_states(&events);
    let agent = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "session-a")
        .expect("session-a");
    assert_eq!(agent.name.as_deref(), Some("lucid-atlas"));
    assert_eq!(agent.kind_ordinal, Some(1));
}

#[test]
fn carries_codex_origin_forward() {
    let events = vec![
        raw_lifecycle_at(
            "codex",
            1,
            json!({
                "agent_id": "root",
                "signal": { "signal": "registered" },
                "origin": "fresh",
            }),
        ),
        raw_lifecycle_at(
            "codex",
            2,
            json!({
                "agent_id": "root",
                "signal": { "signal": "turn_started" },
            }),
        ),
    ];

    let agents = reduce_agent_states(&events);

    assert_eq!(agents[0].origin, Some(SessionOrigin::Fresh));
}

#[test]
fn bound_launch_creates_a_running_card_and_keeps_the_starting_ordinal() {
    // A Bound launch with a prompt mints one Running/Reasoning card pinned to
    // the bound pane at ordinal 1 — and a prior Starting launch that already
    // claimed that ordinal must not bump it.
    for (label, launches) in [
        (
            "bound only",
            vec![raw_launch(
                AgentLaunchState::Bound,
                "launch_a",
                "lucid-atlas",
                Some("zellij:terminal_1"),
            )],
        ),
        (
            "starting then bound",
            vec![
                raw_launch(AgentLaunchState::Starting, "launch_a", "lucid-atlas", None),
                raw_launch(
                    AgentLaunchState::Bound,
                    "launch_a",
                    "lucid-atlas",
                    Some("zellij:terminal_1"),
                ),
            ],
        ),
    ] {
        let agents = reduce_agent_states(&launches);
        assert_eq!(agents.len(), 1, "{label}");
        let agent = &agents[0];
        assert_eq!(agent.agent_id.as_str(), "launch_a", "{label}");
        assert_eq!(agent.name.as_deref(), Some("lucid-atlas"), "{label}");
        assert_eq!(agent.kind_ordinal, Some(1), "{label}");
        assert_eq!(agent.status, AgentStatus::Running, "{label}");
        assert_eq!(agent.phase, TurnPhase::Reasoning, "{label}");
        assert_eq!(
            agent.pane.as_ref().map(|pane| pane.pane_id.to_string()),
            Some("zellij:terminal_1".to_owned()),
            "{label}"
        );
    }
}

#[test]
fn launch_description_reduces_and_survives_provisional_adoption() {
    let launch = raw_launch_with_description(
        AgentLaunchState::Bound,
        "launch_a",
        "lucid-atlas",
        Some("zellij:terminal_1"),
        Some("port auth"),
    );
    let launched = reduce_agent_states(std::slice::from_ref(&launch));
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].description.as_deref(), Some("port auth"));

    let lifecycle = raw_lifecycle_at(
        "claude",
        2,
        json!({
            "agent_id": "real-session",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
        }),
    );
    let adopted = reduce_agent_states(&[launch, lifecycle]);

    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].agent_id.as_str(), "real-session");
    assert_eq!(adopted[0].description.as_deref(), Some("port auth"));
}

#[test]
fn launched_child_identity_and_ancestry_survive_provider_adoption() {
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_child")),
            launch: LaunchParams {
                parent_agent_id: Some(AgentSessionId::from("root-session")),
                parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                launch_depth: Some(2),
                role: Some("reviewer".to_owned()),
                ..Default::default()
            },
            pane_id: Some(PaneId::parse("tmux:%2").expect("pane id")),
            ..launch_payload("launch_child", "reviewer")
        },
    );
    let lifecycle = raw_lifecycle_at(
        "codex",
        2,
        json!({
            "agent_id": "provider-session",
            "agent_name": "reviewer",
            "signal": { "signal": "registered" },
            "pane_id": "tmux:%2",
        }),
    );

    let agents = reduce_agent_states(&[launch, lifecycle]);

    assert_eq!(agents.len(), 1);
    let child = &agents[0];
    assert_eq!(child.agent_id.as_str(), "provider-session");
    assert_eq!(child.launch_id.as_deref(), Some("launch_child"));
    assert_eq!(child.parent_agent_id.as_deref(), Some("root-session"));
    assert_eq!(
        child.parent_agent_kind.as_ref(),
        Some(&AgentKind::new_unchecked("claude"))
    );
    assert_eq!(child.launch_depth, Some(2));
    assert_eq!(child.role.as_deref(), Some("reviewer"));
    assert!(child.is_launched_child());
}

#[test]
fn launched_peer_generation_survives_provider_adoption_without_parenting() {
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_peer")),
            launch: LaunchParams {
                launch_depth: Some(2),
                launched_by: Some(Box::new(crate::agents::LaunchedBy {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: AgentSessionId::from("launch_root"),
                })),
                ..Default::default()
            },
            pane_id: Some(PaneId::parse("tmux:%2").expect("pane id")),
            ..launch_payload("launch_peer", "reviewer")
        },
    );
    let lifecycle = raw_lifecycle_at(
        "codex",
        2,
        json!({
            "agent_id": "provider-session",
            "agent_name": "reviewer",
            "signal": { "signal": "registered" },
            "pane_id": "tmux:%2",
        }),
    );

    let agents = reduce_agent_states(&[launch, lifecycle]);

    assert_eq!(agents.len(), 1);
    let peer = &agents[0];
    assert_eq!(peer.agent_id.as_str(), "provider-session");
    assert_eq!(peer.launch_id.as_deref(), Some("launch_peer"));
    assert_eq!(peer.parent_agent_id, None);
    assert_eq!(peer.parent_agent_kind, None);
    assert_eq!(peer.launch_depth, Some(2));
    assert_eq!(
        peer.launcher(),
        Some((
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("launch_root")
        ))
    );
    assert!(!peer.is_launched_child());
    assert!(!peer.is_provider_subagent());
}

#[test]
fn fork_profile_scope_survives_sparse_events_and_session_rotation() {
    let mut payload = launch_payload("launch_fork", "coder");
    payload.launch_id = Some("launch_fork".into());
    payload.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "launch_fork",
        100,
        Some("agent-start".into()),
    ));
    payload.launch = LaunchParams {
        profile_scope: Some(ProfileScope::Subagents),
        ..Default::default()
    };
    payload.pane_id = Some(PaneId::parse("tmux:%1").unwrap());
    let events = [
        launch_event("codex", payload),
        same_process_registration("registered", "coder", 1, "tmux:%1", 100),
        raw_lifecycle_at(
            "codex",
            2,
            json!({"agent_id": "registered", "signal": {"signal": "turn_started"}}),
        ),
        same_process_registration("rotated", "coder", 3, "tmux:%1", 100),
        attach_event("codex", "rotated", None, "tmux:%1", None, 100),
        launch_event("codex", launch_payload("rotated", "coder")),
    ];
    let scopes: Vec<_> = (1..=events.len())
        .map(|end| {
            let agents = reduce_agent_states(&events[..end]);
            let params = events[end - 1].params_value();
            let id = params["agent_id"].as_str().unwrap();
            let agent = agents
                .iter()
                .find(|agent| agent.agent_id == id)
                .unwrap_or_else(|| panic!("prefix {end}: {agents:?}"));
            agent.profile_scope
        })
        .collect();
    assert_eq!(scopes, vec![Some(ProfileScope::Subagents); events.len()]);
}

#[test]
fn explicit_launch_name_survives_session_adoption() {
    let launch = launch_event(
        "claude",
        AgentLaunchPayload {
            agent_name_explicit: true,
            ..launch_payload("launch_a", "writer")
        },
    );
    let lifecycle = raw_lifecycle_at(
        "claude",
        2,
        json!({
            "agent_id": "real-session",
            "agent_name": "writer",
            "signal": { "signal": "registered" },
        }),
    );

    let agents = reduce_agent_states(&[launch, lifecycle]);

    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_id.as_str(), "real-session");
    assert_eq!(agents[0].name.as_deref(), Some("writer"));
    assert!(agents[0].name_explicit);
}

#[test]
fn durable_envelope_handle_survives_projection_fold() {
    let agents = reduce_agent_states(&[launch_event(
        "claude",
        AgentLaunchPayload {
            agent_name_explicit: true,
            ..launch_payload("launch_a", "rimz")
        },
    )]);

    assert_eq!(agents[0].name.as_deref(), Some("rimz"));
}

#[test]
fn explicit_name_collision_remint_clears_explicit_bit() {
    let first = launch_event(
        "claude",
        AgentLaunchPayload {
            agent_name_explicit: true,
            ..launch_payload("launch_a", "writer")
        },
    );
    let second = launch_event(
        "claude",
        AgentLaunchPayload {
            agent_name_explicit: true,
            ..launch_payload("session-b", "writer")
        },
    );

    let agents = reduce_agent_states(&[first, second]);

    let original = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "launch_a")
        .expect("original");
    let reminted = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "session-b")
        .expect("reminted");
    assert_eq!(original.name.as_deref(), Some("writer"));
    assert!(original.name_explicit);
    assert_ne!(reminted.name.as_deref(), Some("writer"));
    assert!(!reminted.name_explicit);
}

#[test]
fn launch_description_without_prompt_creates_idle_card() {
    // Interactive launch (no prompt) must be Idle so a card-only description
    // does not make the agent look busy.
    let agents = reduce_agent_states(&[launch_event(
        "codex",
        AgentLaunchPayload {
            prompt: None,
            description: Some("port auth".to_owned()),
            ..launch_payload("launch_a", "lucid-atlas")
        },
    )]);

    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].status, AgentStatus::Idle);
    assert_eq!(agents[0].phase, TurnPhase::Idle);
    assert_eq!(agents[0].description.as_deref(), Some("port auth"));
}

#[test]
fn launch_cohort_identity_reduces_and_survives_bound_event_without_fields() {
    let launch = launch_event(
        "claude",
        AgentLaunchPayload {
            launch: LaunchParams {
                launch_group: Some("launch_group_1".to_owned()),
                launch_ordinal: Some(1),
                ..LaunchParams::default()
            },
            state: AgentLaunchState::Starting,
            prompt: None,
            ..launch_payload("launch_a", "lucid-atlas")
        },
    );
    let bound = raw_launch(
        AgentLaunchState::Bound,
        "launch_a",
        "lucid-atlas",
        Some("tmux:%1"),
    );

    let agents = reduce_agent_states(&[launch, bound]);

    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].launch_group.as_deref(), Some("launch_group_1"));
    assert_eq!(agents[0].launch_ordinal, Some(1));
}

#[test]
fn launch_seeds_model_and_effort_until_lifecycle_observes_them() {
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch: LaunchParams {
                model: Some("gpt-5.5-codex".to_owned()),
                effort: Some("xhigh".to_owned()),
                ..LaunchParams::default()
            },
            prompt: None,
            ..launch_payload("launch_a", "lucid-atlas")
        },
    );

    let launched = reduce_agent_states(std::slice::from_ref(&launch));
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].model.as_deref(), Some("gpt-5.5-codex"));
    assert_eq!(launched[0].effort.as_deref(), Some("xhigh"));

    let lifecycle = raw_lifecycle(
        "codex",
        json!({
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
            "model": "gpt-6-codex",
            "effort": "medium",
        }),
    );
    let observed = reduce_agent_states(&[launch, lifecycle]);

    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].agent_id.as_str(), "sess-1");
    assert_eq!(observed[0].model.as_deref(), Some("gpt-6-codex"));
    assert_eq!(observed[0].effort.as_deref(), Some("medium"));
}

#[test]
fn launch_role_and_profile_survive_roleless_lifecycle() {
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch: LaunchParams {
                profile: Some("codex-coder".to_owned()),
                login: Some("work".parse().expect("login name")),
                role: Some("coder".to_owned()),
                team: Some("forge".to_owned()),
                launch_group: Some("launch_group_1".to_owned()),
                launch_ordinal: Some(2),
                ..LaunchParams::default()
            },
            state: AgentLaunchState::Starting,
            prompt: None,
            ..launch_payload("launch_a", "lucid-atlas")
        },
    );
    let lifecycle = raw_lifecycle(
        "codex",
        json!({
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
        }),
    );

    let agents = reduce_agent_states(&[launch, lifecycle]);

    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_id.as_str(), "sess-1");
    assert_eq!(agents[0].profile.as_deref(), Some("codex-coder"));
    assert_eq!(agents[0].login, Some("work".parse().expect("login name")));
    assert_eq!(agents[0].role.as_deref(), Some("coder"));
    assert_eq!(agents[0].team.as_deref(), Some("forge"));
    assert_eq!(agents[0].launch_group.as_deref(), Some("launch_group_1"));
    assert_eq!(agents[0].launch_ordinal, Some(2));
}

#[test]
fn tier_stamp_survives_observed_model_and_hot_events() {
    let stamp = json!({"tier": "senior", "model": "gpt-6-astra", "skipped": [{"model": "opus", "reason": "exhausted", "until": "2033-05-18T04:33:20Z"}]});
    let mut payload = serde_json::to_value(launch_payload("launch_a", "lucid-atlas")).unwrap();
    payload["tier"] = stamp.clone();
    let record = json!({"model": "gpt-6-astra", "effort": "high", "agent": null});
    let expected_record = json!({"model": "gpt-6-astra", "effort": "high"});
    payload["record"] = record;
    let launch = launch_event("codex", serde_json::from_value(payload).unwrap());
    let mut events = vec![launch];
    for (offset, signal) in [(1, "registered"), (2, "turn_started")] {
        events.push(raw_lifecycle_at(
            "codex",
            offset,
            json!({
                "agent_id": "sess-1", "agent_name": "lucid-atlas",
                "signal": {"signal": signal}, "model": "observed-model"
            }),
        ));
        let agents = reduce_agent_states(&events);
        assert_eq!(agents[0].model.as_deref(), Some("observed-model"));
        let wire = serde_json::to_value(&agents[0]).unwrap();
        assert_eq!(wire["tier"], stamp);
        assert_eq!(wire["record"], expected_record);
        let decoded: crate::agents::AgentState = serde_json::from_value(wire).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap()["tier"], stamp);
    }
}

#[test]
fn launch_record_is_verbatim_and_optional() {
    let mut payload = serde_json::to_value(launch_payload("launch_a", "lucid-atlas")).unwrap();
    let legacy = launch_event("claude", serde_json::from_value(payload.clone()).unwrap());
    assert!(serde_json::to_value(&reduce_agent_states(&[legacy])[0]).unwrap()["record"].is_null());
    let record = json!({"model": "opus[1m]", "effort": "high", "agent": "reviewer"});
    payload["record"] = record.clone();
    payload["model"] = json!("opus[1m]");
    let launch = launch_event("claude", serde_json::from_value(payload).unwrap());
    let agents = reduce_agent_states(&[launch]);
    assert_eq!(agents[0].model.as_deref(), Some("opus"));
    assert_eq!(serde_json::to_value(&agents[0]).unwrap()["record"], record);
}

#[test]
fn launch_events_replace_unknown_modes_while_sparse_hooks_preserve_them() {
    let launch = |mode| {
        let mut payload = launch_payload("launch_a1", "worker");
        payload.launch.mode = mode;
        launch_event("codex", payload)
    };
    let hook = raw_lifecycle_at(
        "codex",
        2,
        json!({
            "agent_id": "launch_a1", "signal": {"signal": "registered"}
        }),
    );
    let mut events = vec![launch(Some(PermissionMode::Auto)), hook.clone()];
    assert_eq!(
        reduce_agent_states(&events)[0].mode,
        Some(PermissionMode::Auto)
    );
    events.push(launch(None));
    events.push(hook);
    assert_eq!(reduce_agent_states(&events)[0].mode, None);
}

#[test]
fn resume_attach_replaces_unknown_modes_and_recordless_defaults_but_fresh_attach_does_not() {
    for (before, mode, record) in [
        (
            Some(PermissionMode::Auto),
            None,
            Some(crate::agents::LaunchRecord::default()),
        ),
        (None, Some(PermissionMode::Auto), None),
    ] {
        let mut payload = launch_payload("a1", "worker");
        payload.launch.mode = before;
        let launch = launch_event("codex", payload);
        let fresh = attach_event("codex", "a1", Some("a1"), "tmux:%1", Some(42), 42);
        assert_eq!(
            reduce_agent_states(&[launch.clone(), fresh.clone()])[0].mode,
            before
        );
        let EventKind::AgentAttach(payload) = fresh.kind() else {
            panic!("attach event")
        };
        let resumed = EventEnvelope::agent_attached(
            workspace(),
            "session",
            &AgentKind::new_unchecked("codex"),
            AgentAttachPayload {
                record,
                mode,
                ..payload
            },
        );
        assert_eq!(reduce_agent_states(&[launch, resumed])[0].mode, mode);
    }
}

#[test]
fn resume_attach_replaces_launch_record_and_can_clear_tier() {
    let mut payload = serde_json::to_value(launch_payload("launch_a", "lucid-atlas")).unwrap();
    payload["record"] = json!({"model": "opus", "effort": null, "agent": null});
    payload["tier"] = json!({"tier": "senior", "model": "opus"});
    payload["mode"] = json!("ask");
    let launch = launch_event("claude", serde_json::from_value(payload).unwrap());
    let mut attach = attach_event(
        "claude",
        "launch_a",
        Some("launch_a"),
        "tmux:%1",
        Some(42),
        42,
    );
    let mut params = attach.params_value();
    let record = json!({"model": "sonnet", "effort": "high", "agent": "reviewer"});
    params["record"] = record.clone();
    params["mode"] = json!("yolo");
    attach.params = serde_json::value::to_raw_value(&params).unwrap();
    let mut legacy = attach_event(
        "claude",
        "launch_a",
        Some("launch_a"),
        "tmux:%2",
        Some(43),
        43,
    );
    let mut legacy_params = legacy.params_value();
    legacy_params["tier"] = json!({"tier": "senior", "model": "opus"});
    legacy_params["mode"] = json!("ask");
    legacy.params = serde_json::value::to_raw_value(&legacy_params).unwrap();
    for tier in [
        serde_json::Value::Null,
        json!({"tier": "junior", "model": "sonnet"}),
    ] {
        params["tier"] = tier.clone();
        attach.params = serde_json::value::to_raw_value(&params).unwrap();
        for events in [
            vec![launch.clone(), attach.clone()],
            vec![launch.clone(), attach.clone(), legacy.clone()],
        ] {
            let agents = reduce_agent_states(&events);
            let wire = serde_json::to_value(&agents[0]).unwrap();
            assert_eq!(wire["record"], record);
            assert_eq!(wire["tier"], tier);
            assert_eq!(wire["mode"], if events.len() == 3 { "ask" } else { "yolo" });
        }
    }
}

#[test]
fn middleware_stamp_survives_hooks_and_attach_can_replace_or_clear_it() {
    let initial = json!({
        "changes": [{"field": "model", "before": null, "after": "sonnet"}],
        "notes": ["pinned sonnet"]
    });
    let mut payload = serde_json::to_value(launch_payload("launch_a", "lucid-atlas")).unwrap();
    payload["record"] = json!({"model": "sonnet", "effort": null, "agent": null});
    payload["middleware"] = initial.clone();
    let launch = launch_event("claude", serde_json::from_value(payload).unwrap());
    let hook = raw_lifecycle_at(
        "claude",
        1,
        json!({
            "agent_id": "sess-1", "agent_name": "lucid-atlas",
            "signal": {"signal": "registered"}, "model": "observed-model"
        }),
    );
    let agents = reduce_agent_states(&[launch.clone(), hook.clone()]);
    let wire = serde_json::to_value(&agents[0]).unwrap();
    assert_eq!(wire["middleware"], initial);
    let decoded: crate::agents::AgentState = serde_json::from_value(wire).unwrap();
    assert_eq!(
        serde_json::to_value(decoded).unwrap()["middleware"],
        initial
    );

    let mut attach = attach_event(
        "claude",
        "sess-1",
        Some("launch_a"),
        "tmux:%1",
        Some(42),
        42,
    );
    let mut params = attach.params_value();
    params["record"] = json!({"model": "haiku", "effort": null, "agent": null});
    let legacy_attach = attach_event(
        "claude",
        "sess-1",
        Some("launch_a"),
        "tmux:%2",
        Some(43),
        43,
    );
    for replacement in [
        serde_json::Value::Null,
        json!({"notes": ["kept on replay"]}),
    ] {
        params["middleware"] = replacement.clone();
        attach.params = serde_json::value::to_raw_value(&params).unwrap();
        for events in [
            vec![launch.clone(), hook.clone(), attach.clone()],
            vec![
                launch.clone(),
                hook.clone(),
                attach.clone(),
                legacy_attach.clone(),
            ],
        ] {
            let agents = reduce_agent_states(&events);
            let wire = serde_json::to_value(&agents[0]).unwrap();
            assert_eq!(wire["middleware"], replacement);
        }
    }
}

#[test]
fn labels_survive_hooks_and_attach_replaces_or_clears_only_with_record() {
    let initial = json!(["acct:work", "heavy"]);
    let mut payload = serde_json::to_value(launch_payload("launch_a", "lucid-atlas")).unwrap();
    payload["record"] = json!({"model": "sonnet", "effort": null, "agent": null});
    payload["labels"] = json!(["heavy", "acct:work"]);
    let launch = launch_event("claude", serde_json::from_value(payload).unwrap());
    let hook = raw_lifecycle_at(
        "claude",
        1,
        json!({
            "agent_id": "sess-1", "agent_name": "lucid-atlas",
            "signal": {"signal": "registered"}, "model": "observed-model"
        }),
    );
    let agents = reduce_agent_states(&[launch.clone(), hook.clone()]);
    let wire = serde_json::to_value(&agents[0]).unwrap();
    assert_eq!(wire["labels"], initial);
    assert!(wire.get("middleware").is_none());
    let decoded: crate::agents::AgentState = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&decoded).unwrap()["labels"], initial);
    let mut legacy_wire = wire;
    legacy_wire.as_object_mut().unwrap().remove("labels");
    let legacy_decoded: crate::agents::AgentState = serde_json::from_value(legacy_wire).unwrap();
    assert!(legacy_decoded.labels.is_empty());

    let sparse_attach = attach_event(
        "claude",
        "sess-1",
        Some("launch_a"),
        "tmux:%2",
        Some(43),
        43,
    );
    let mut sparse_with_labels = sparse_attach.clone();
    let mut sparse_params = sparse_with_labels.params_value();
    sparse_params["labels"] = json!(["ignored-without-record"]);
    sparse_with_labels.params = serde_json::value::to_raw_value(&sparse_params).unwrap();
    for extra in [sparse_attach.clone(), sparse_with_labels] {
        let agents = reduce_agent_states(&[launch.clone(), hook.clone(), extra]);
        assert_eq!(serde_json::to_value(&agents[0]).unwrap()["labels"], initial);
    }

    let mut attach = attach_event(
        "claude",
        "sess-1",
        Some("launch_a"),
        "tmux:%1",
        Some(42),
        42,
    );
    let mut params = attach.params_value();
    params["record"] = json!({"model": "haiku", "effort": null, "agent": null});
    for (incoming, expected) in [
        (None, None),
        (Some(json!([])), None),
        (Some(json!(["solo"])), Some(json!(["solo"]))),
    ] {
        let map = params.as_object_mut().unwrap();
        match incoming {
            Some(value) => {
                map.insert("labels".to_owned(), value);
            }
            None => {
                map.remove("labels");
            }
        }
        attach.params = serde_json::value::to_raw_value(&params).unwrap();
        for events in [
            vec![launch.clone(), hook.clone(), attach.clone()],
            vec![
                launch.clone(),
                hook.clone(),
                attach.clone(),
                sparse_attach.clone(),
            ],
        ] {
            let agents = reduce_agent_states(&events);
            let wire = serde_json::to_value(&agents[0]).unwrap();
            assert_eq!(wire.get("labels").cloned(), expected);
        }
    }
}

#[test]
fn automation_stamps_round_trip_and_survive_launch_identity_changes() {
    let stamps = [
        json!({"by": "loop"}),
        json!({"by": "workflow", "workflow": "land", "step": "triage"}),
    ];
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for stamp in stamps {
        let params: LaunchParams = serde_json::from_value(json!({"automation": stamp})).unwrap();
        actual.push(serde_json::to_value(&params).unwrap()["automation"].clone());
        expected.push(stamp.clone());
        let launch = launch_event(
            "codex",
            AgentLaunchPayload {
                launch_id: Some("launch_coder".into()),
                launch: params,
                pane_id: Some(PaneId::parse("tmux:%1").unwrap()),
                runtime_owner: Some(RuntimeOwner::new(
                    RuntimeOwnerKind::Agent,
                    "launch_coder",
                    42,
                    Some("agent-start".into()),
                )),
                ..launch_payload("launch_coder", "coder-card")
            },
        );
        let mut events = vec![launch];
        for event in [
            None,
            Some(same_process_registration(
                "first",
                "coder-card",
                2,
                "tmux:%1",
                42,
            )),
            Some(same_process_registration(
                "first",
                "coder-card",
                3,
                "tmux:%1",
                42,
            )),
            Some(same_process_registration(
                "next",
                "next-card",
                4,
                "tmux:%1",
                42,
            )),
        ] {
            if let Some(event) = event {
                events.push(event);
            }
            for row in reduce_agent_states(&events) {
                actual.push(serde_json::to_value(row).unwrap()["automation"].clone());
                expected.push(stamp.clone());
            }
        }
    }
    assert_eq!(actual, expected);
    assert!(
        serde_json::to_value(LaunchParams::default())
            .unwrap()
            .get("automation")
            .is_none()
    );
    assert!(
        serde_json::to_value(indexed_launch_agent("user", "tmux:%1", 42, None))
            .unwrap()
            .get("automation")
            .is_none()
    );
}

#[test]
fn launch_role_and_profile_survive_nameless_pane_lifecycle() {
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch: LaunchParams {
                profile: Some("codex-coder".to_owned()),
                role: Some("coder".to_owned()),
                team: Some("forge".to_owned()),
                lane: Some(
                    crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
                        .named("auth".parse().unwrap()),
                ),
                ..LaunchParams::default()
            },
            pane_id: Some(PaneId::parse("zellij:terminal_1").expect("pane id")),
            prompt: None,
            ..launch_payload("launch_a", "lucid-atlas")
        },
    );
    let lifecycle = raw_lifecycle(
        "codex",
        json!({
            "agent_id": "sess-1",
            "pane_id": "zellij:terminal_1",
            "signal": { "signal": "registered" },
        }),
    );

    let agents = reduce_agent_states(&[launch, lifecycle]);

    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_id.as_str(), "sess-1");
    assert_eq!(agents[0].name.as_deref(), Some("lucid-atlas"));
    assert_eq!(agents[0].profile.as_deref(), Some("codex-coder"));
    assert_eq!(agents[0].role.as_deref(), Some("coder"));
    assert_eq!(agents[0].team.as_deref(), Some("forge"));
    assert_eq!(agents[0].channel.as_deref(), Some("auth"));
    assert_eq!(
        agents[0].pane.as_ref().map(|pane| pane.pane_id.to_string()),
        Some("zellij:terminal_1".to_owned())
    );
}

#[test]
fn same_process_successor_inherits_launch_identity_without_card_primacy() {
    let pane_id = "tmux:%1";
    let owner_pid = 42;
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_coder")),
            agent_name_explicit: true,
            launch: LaunchParams {
                profile: Some("codex-coder".to_owned()),
                login: Some("work".parse().expect("login name")),
                mode: Some(PermissionMode::Auto),
                role: Some("coder".to_owned()),
                team: Some("forge".to_owned()),
                launch_group: Some("launch_group_1".to_owned()),
                launch_ordinal: Some(1),
                lane: Some(
                    crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
                        .named("card-state".parse().unwrap()),
                ),
                launch_depth: Some(0),
                ..LaunchParams::default()
            },
            pane_id: Some(PaneId::parse(pane_id).expect("pane id")),
            runtime_owner: Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "launch_coder",
                owner_pid,
                Some("agent-start".to_owned()),
            )),
            prompt: None,
            ..launch_payload("launch_coder", "coder-card")
        },
    );
    let first = same_process_registration("conversation-a", "coder-card", 2, pane_id, owner_pid);
    let successor =
        same_process_registration("conversation-b", "successor-card", 3, pane_id, owner_pid);

    let agents = reduce_agent_states(&[launch, first, successor]);
    let first = agents
        .iter()
        .find(|agent| agent.agent_id == "conversation-a")
        .expect("first conversation");
    let successor = agents
        .iter()
        .find(|agent| agent.agent_id == "conversation-b")
        .expect("successor conversation");

    assert_eq!(successor.launch_id.as_deref(), Some("launch_coder"));
    assert_eq!(successor.profile.as_deref(), Some("codex-coder"));
    assert_eq!(first.login, Some("work".parse().expect("login name")));
    assert_eq!(successor.login, first.login);
    assert_eq!(successor.mode, Some(PermissionMode::Auto));
    assert_eq!(successor.role.as_deref(), Some("coder"));
    assert_eq!(successor.team.as_deref(), Some("forge"));
    assert_eq!(successor.launch_group.as_deref(), Some("launch_group_1"));
    assert_eq!(successor.launch_ordinal, Some(1));
    assert_eq!(successor.channel.as_deref(), Some("card-state"));
    assert_eq!(successor.launch_depth, Some(0));
    assert_eq!(successor.name.as_deref(), Some("successor-card"));
    assert!(!successor.name_explicit);
    assert_eq!(
        successor.registered_at,
        Some(Timestamp::from_second(epoch().as_second() + 3).unwrap())
    );
    assert_ne!(successor.registered_at, first.registered_at);
}

#[test]
fn launched_child_successor_stays_nested_under_its_parent() {
    let pane_id = "tmux:%2";
    let owner_pid = 84;
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_child")),
            launch: LaunchParams {
                parent_agent_id: Some(AgentSessionId::from("root-session")),
                parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                launch_depth: Some(2),
                role: Some("reviewer".to_owned()),
                ..LaunchParams::default()
            },
            pane_id: Some(PaneId::parse(pane_id).expect("pane id")),
            runtime_owner: Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "launch_child",
                owner_pid,
                Some("agent-start".to_owned()),
            )),
            ..launch_payload("launch_child", "reviewer")
        },
    );
    let first = same_process_registration("child-a", "reviewer", 2, pane_id, owner_pid);
    let successor = same_process_registration("child-b", "child-b", 3, pane_id, owner_pid);

    let agents = reduce_agent_states(&[launch, first, successor]);
    let successor = agents
        .iter()
        .find(|agent| agent.agent_id == "child-b")
        .expect("child successor");

    assert_eq!(successor.launch_id.as_deref(), Some("launch_child"));
    assert_eq!(successor.parent_agent_id.as_deref(), Some("root-session"));
    assert_eq!(
        successor.parent_agent_kind.as_ref(),
        Some(&AgentKind::new_unchecked("claude"))
    );
    assert_eq!(successor.launch_depth, Some(2));
    assert!(successor.is_launched_child());
}

#[test]
fn side_conversations_never_become_launched_children() {
    let mut events = Vec::new();
    for (id, name, pane, pid) in [
        ("child-a", "reviewer", "tmux:%2", 84),
        ("child-b", "coder", "tmux:%3", 85),
        ("child-c", "tester", "tmux:%4", 86),
    ] {
        let launch_id = format!("launch_{id}");
        events.push(launch_event(
            "codex",
            AgentLaunchPayload {
                launch_id: Some(AgentSessionId::from(launch_id.as_str())),
                launch: LaunchParams {
                    parent_agent_id: Some(AgentSessionId::from("root-session")),
                    parent_agent_kind: Some(AgentKind::new_unchecked("codex")),
                    launch_depth: Some(1),
                    profile: Some("implementer".to_owned()),
                    ..LaunchParams::default()
                },
                pane_id: Some(PaneId::parse(pane).unwrap()),
                runtime_owner: Some(RuntimeOwner::new(
                    RuntimeOwnerKind::Agent,
                    launch_id.as_str(),
                    pid,
                    Some("agent-start".to_owned()),
                )),
                ..launch_payload(&launch_id, name)
            },
        ));
        events.push(same_process_registration(id, name, 2, pane, pid));
    }
    let mut side = same_process_registration("side", "reviewer", 3, "tmux:%2", 84);
    let mut params = side.params_value();
    params["origin"] = json!("side_conversation");
    side.params = serde_json::value::to_raw_value(&params).unwrap();
    let side_events = [
        side,
        raw_lifecycle_at(
            "codex",
            4,
            json!({
                "agent_id": "side", "task": "side question",
                "signal": { "signal": "turn_started" },
            }),
        ),
        raw_lifecycle_at(
            "codex",
            5,
            json!({
                "agent_id": "side",
                "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false },
            }),
        ),
    ];

    let child_events = [&events[..2], &side_events].concat();
    let (agents, identity) = reduce_agent_states_seeded_with_identity(
        BTreeMap::new(),
        AgentIdentityState::default(),
        &decode_events(&child_events),
    );
    assert_eq!(agents.len(), 1);
    assert_eq!(
        agents.values().next().unwrap().as_ref(),
        &reduce_agent_states(&events[..2])[0]
    );
    assert!(identity.is_side_session(&AgentSessionId::from("side")));
    let identity: AgentIdentityState =
        serde_json::from_value(serde_json::to_value(identity.without_consumed_launches()).unwrap())
            .unwrap();
    let (agents, identity) = reduce_agent_states_seeded_with_identity(
        BTreeMap::new(),
        identity,
        &decode_events(&side_events[1..2]),
    );
    assert!(agents.is_empty());
    assert!(identity.is_side_session(&AgentSessionId::from("side")));

    events.insert(
        0,
        same_process_registration("root-session", "parent", 1, "tmux:%1", 83),
    );
    let baseline = SidebarSnapshot::build(workspace(), events.clone(), epoch())
        .with_live_panes(vec![pane("%1", "codex", "/tmp/x")]);
    events.extend(side_events);
    let snapshot = SidebarSnapshot::build(workspace(), events, epoch())
        .with_live_panes(vec![pane("%1", "codex", "/tmp/x")]);
    assert_eq!(snapshot.agents, baseline.agents);
    let parent = row(&snapshot, "root-session").as_agent().unwrap();
    assert_eq!(
        parent
            .sub_agents
            .iter()
            .map(|child| child.id.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["child-a", "child-b", "child-c"]),
    );
}

#[test]
fn side_registration_removes_preexisting_state_and_launch_index() {
    let mut side = same_process_registration("side", "reviewer", 3, "tmux:%2", 84);
    let mut params = side.params_value();
    params["origin"] = json!("side_conversation");
    side.params = serde_json::value::to_raw_value(&params).unwrap();
    let key = (
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("side"),
    );
    let mut reducer = ReducerState {
        map: BTreeMap::from([(
            key.clone(),
            indexed_launch_agent("side", "tmux:%2", 84, Some("launch_side")).into(),
        )]),
        identity: CardIdentityAllocator::default(),
        launch_identity: LaunchIdentityIndex::default(),
        ended_by_pane: EndedByPaneIndex::default(),
        saw_session_rebirth: false,
    };
    reducer.launch_identity = LaunchIdentityIndex::from_map(&reducer.map);
    assert!(reducer.launch_identity.by_agent.contains_key(&key));
    let EventKind::AgentLifecycle(payload) = side.kind() else {
        panic!("lifecycle")
    };
    reducer.reduce_lifecycle_event(&side, &payload, &FoldCarryover::default());
    assert!(reducer.map.is_empty());
    assert!(reducer.launch_identity.by_agent.is_empty());
    assert!(reducer.launch_identity.by_instance.is_empty());
}

#[test]
fn same_process_fork_inherits_launch_identity_and_owns_the_role() {
    let pane_id = "tmux:%3";
    let owner_pid = 126;
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_coder")),
            launch: LaunchParams {
                role: Some("coder".to_owned()),
                team: Some("forge".to_owned()),
                ..LaunchParams::default()
            },
            pane_id: Some(PaneId::parse(pane_id).expect("pane id")),
            runtime_owner: Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "launch_coder",
                owner_pid,
                Some("agent-start".to_owned()),
            )),
            ..launch_payload("launch_coder", "coder-card")
        },
    );
    let primary = same_process_registration("primary", "coder-card", 2, pane_id, owner_pid);
    let fork = raw_lifecycle_at(
        "codex",
        3,
        json!({
            "agent_id": "side-thread",
            "agent_name": "side-card",
            "origin": "forked",
            "signal": { "signal": "registered" },
            "pane_id": pane_id,
            "pane_process_start": "pane-start",
            "runtime_owner": {
                "kind": "agent",
                "subject_id": "side-thread",
                "pid": owner_pid,
                "process_start": "agent-start",
            },
        }),
    );

    let agents = reduce_agent_states(&[launch, primary, fork]);
    let fork = agents
        .iter()
        .find(|agent| agent.agent_id == "side-thread")
        .expect("side thread");

    assert_eq!(fork.launch_id.as_deref(), Some("launch_coder"));
    assert_eq!(fork.role.as_deref(), Some("coder"));
    assert_eq!(fork.team.as_deref(), Some("forge"));
    let snapshot = SidebarSnapshot::build_with_agents(workspace(), agents, epoch());
    let resolved = crate::address::resolve_one(
        &snapshot,
        "@coder",
        None,
        &crate::address::AddressContext {
            channel: None,
            origin: crate::address::ChannelOrigin::Stamped,
        },
    )
    .expect("the launch role has one occupant without pane context");
    assert_eq!(resolved.agent_id.as_str(), "side-thread");
}

fn resumed_fork_events(provider_pane: &str) -> Vec<EventEnvelope> {
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_coder")),
            launch: LaunchParams {
                role: Some("coder".to_owned()),
                team: Some("forge".to_owned()),
                launch_depth: Some(2),
                ..LaunchParams::default()
            },
            ..launch_payload("primary", "coder-card")
        },
    );
    let primary = same_process_registration("primary", "coder-card", 1, "tmux:%1", 41);
    let ended = raw_lifecycle_at(
        "codex",
        2,
        json!({ "agent_id": "primary", "signal": { "signal": "ended" } }),
    );
    let attach = |pane_id: &str, owner_pid| {
        EventEnvelope::agent_attached(
            workspace(),
            "session",
            &AgentKind::new_unchecked("codex"),
            AgentAttachPayload {
                epoch: None,
                login: None,
                record: None,
                tier: None,
                middleware: None,
                labels: Default::default(),
                mode: None,
                effective_isolation: None,
                agent_id: AgentSessionId::from("primary"),
                isolation: None,
                launch_id: Some(AgentSessionId::from("launch_coder")),
                pane_id: PaneId::parse(pane_id).expect("pane id"),
                pane_pid: Some(42),
                runtime_owner: RuntimeOwner::new(
                    RuntimeOwnerKind::Agent,
                    "primary",
                    owner_pid,
                    Some("agent-start".to_owned()),
                ),
            },
        )
    };
    let fork = raw_lifecycle_at(
        "codex",
        5,
        json!({
            "agent_id": "side-thread",
            "agent_name": "side-card",
            "origin": "forked",
            "signal": { "signal": "registered" },
            "pane_id": "tmux:%1",
            "runtime_owner": {
                "kind": "agent",
                "subject_id": "side-thread",
                "pid": 43,
                "process_start": "agent-start",
            },
        }),
    );
    let mut events = vec![
        launch,
        primary,
        ended,
        attach("tmux:%1", 42),
        attach(provider_pane, 43),
        fork,
    ];
    for (index, event) in events.iter_mut().enumerate() {
        event.timestamp = Timestamp::from_second(epoch().as_second() + index as i64).unwrap();
    }
    events
}

#[test]
fn resumed_fork_inherits_launch_identity_after_provider_reattach() {
    let events = resumed_fork_events("tmux:%1");
    let agents = reduce_agent_states(&events);
    let primary = agents
        .iter()
        .find(|agent| agent.agent_id == "primary")
        .expect("primary");
    let fork = agents
        .iter()
        .find(|agent| agent.agent_id == "side-thread")
        .expect("fork");

    assert_eq!(primary.ended_at, Some(events[2].timestamp));
    assert_eq!(primary.runtime_owner.as_ref().unwrap().pid, 43);
    assert_eq!(fork.launch_id.as_deref(), Some("launch_coder"));
    assert_eq!(fork.role.as_deref(), Some("coder"));
    assert_eq!(fork.team.as_deref(), Some("forge"));
    assert_eq!(fork.launch_depth, Some(2));
    assert_eq!(fork.origin, Some(SessionOrigin::Forked));
    assert_eq!(fork.name.as_deref(), Some("side-card"));
    assert_eq!(fork.registered_at, Some(events[5].timestamp));
}

#[test]
fn late_provider_reattach_repairs_the_successor_on_its_next_event() {
    let mut events = resumed_fork_events("tmux:%1");
    events.swap(4, 5);
    events[4].timestamp = Timestamp::from_second(epoch().as_second() + 4).unwrap();
    events[5].timestamp = Timestamp::from_second(epoch().as_second() + 5).unwrap();
    let agents = reduce_agent_states(&events);
    let fork = agents
        .iter()
        .find(|agent| agent.agent_id == "side-thread")
        .expect("fork");
    assert_eq!(fork.launch_id, None);
    assert_eq!(fork.role, None);

    events.push(raw_lifecycle_at(
        "codex",
        6,
        json!({ "agent_id": "side-thread", "signal": { "signal": "turn_started" } }),
    ));
    let agents = reduce_agent_states(&events);
    let primary = agents
        .iter()
        .find(|agent| agent.agent_id == "primary")
        .expect("primary");
    let fork = agents
        .iter()
        .find(|agent| agent.agent_id == "side-thread")
        .expect("fork");
    assert_eq!(primary.ended_at, Some(events[2].timestamp));
    assert_eq!(fork.launch_id.as_deref(), Some("launch_coder"));
    assert_eq!(fork.role.as_deref(), Some("coder"));
    assert_eq!(fork.team.as_deref(), Some("forge"));
    assert_eq!(fork.launch_depth, Some(2));
    assert_eq!(fork.name.as_deref(), Some("side-card"));
    assert_eq!(fork.registered_at, Some(events[4].timestamp));
}

#[test]
fn provider_reattach_on_another_pane_does_not_transfer_launch_identity() {
    let mut events = resumed_fork_events("tmux:%2");
    events.push(raw_lifecycle_at(
        "codex",
        6,
        json!({ "agent_id": "side-thread", "signal": { "signal": "turn_started" } }),
    ));
    let agents = reduce_agent_states(&events);
    let primary = agents
        .iter()
        .find(|agent| agent.agent_id == "primary")
        .expect("primary");
    let fork = agents
        .iter()
        .find(|agent| agent.agent_id == "side-thread")
        .expect("fork");
    assert_eq!(primary.runtime_owner.as_ref().unwrap().pid, 43);
    assert_eq!(fork.runtime_owner.as_ref().unwrap().pid, 43);
    assert_eq!(fork.launch_id, None);
    assert_eq!(fork.role, None);
    assert_eq!(fork.team, None);
    assert_eq!(fork.launch_depth, None);
}

#[test]
fn launch_identity_does_not_wait_for_successor_origin() {
    let pane_id = "tmux:%4";
    let owner_pid = 168;
    let launch = launch_event(
        "codex",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_coder")),
            launch: LaunchParams {
                role: Some("coder".to_owned()),
                ..LaunchParams::default()
            },
            pane_id: Some(PaneId::parse(pane_id).expect("pane id")),
            runtime_owner: Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "launch_coder",
                owner_pid,
                Some("agent-start".to_owned()),
            )),
            ..launch_payload("launch_coder", "coder-card")
        },
    );
    let primary = same_process_registration("primary", "coder-card", 2, pane_id, owner_pid);
    let successor_without_origin = raw_lifecycle_at(
        "codex",
        3,
        json!({
            "agent_id": "successor",
            "agent_name": "successor-card",
            "signal": { "signal": "registered" },
            "pane_id": pane_id,
            "pane_process_start": "pane-start",
            "runtime_owner": {
                "kind": "agent",
                "subject_id": "successor",
                "pid": owner_pid,
                "process_start": "agent-start",
            },
        }),
    );
    let agents = reduce_agent_states(&[launch, primary, successor_without_origin]);
    let successor = agents
        .iter()
        .find(|agent| agent.agent_id == "successor")
        .expect("successor before origin");
    assert_eq!(successor.launch_id.as_deref(), Some("launch_coder"));
    assert_eq!(successor.role.as_deref(), Some("coder"));
}

#[test]
fn follow_latest_successor_inherits_launch_identity_without_origin() {
    let pane_id = "tmux:%5";
    let owner_pid = 210;
    let launch = launch_event(
        "antigravity",
        AgentLaunchPayload {
            launch_id: Some(AgentSessionId::from("launch_coder")),
            launch: LaunchParams {
                role: Some("coder".to_owned()),
                ..LaunchParams::default()
            },
            pane_id: Some(PaneId::parse(pane_id).expect("pane id")),
            runtime_owner: Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "launch_coder",
                owner_pid,
                Some("agent-start".to_owned()),
            )),
            ..launch_payload("launch_coder", "coder-card")
        },
    );
    let registration = |id: &str, name: &str, at: i64| {
        raw_lifecycle_at(
            "antigravity",
            at,
            json!({
                "agent_id": id,
                "agent_name": name,
                "signal": { "signal": "registered" },
                "pane_id": pane_id,
                "pane_process_start": "pane-start",
                "runtime_owner": {
                    "kind": "agent",
                    "subject_id": id,
                    "pid": owner_pid,
                    "process_start": "agent-start",
                },
            }),
        )
    };

    let agents = reduce_agent_states(&[
        launch,
        registration("conversation-a", "coder-card", 2),
        registration("conversation-b", "successor-card", 3),
    ]);
    let successor = agents
        .iter()
        .find(|agent| agent.agent_id == "conversation-b")
        .expect("successor");

    assert_eq!(successor.launch_id.as_deref(), Some("launch_coder"));
    assert_eq!(successor.role.as_deref(), Some("coder"));
}

#[test]
fn launch_identity_retry_inspects_only_same_instance_candidates() {
    let pane_id = "tmux:%5";
    let owner_pid = 210;
    let mut seed = BTreeMap::new();
    let mut predecessor = indexed_launch_agent("conversation-a", pane_id, owner_pid, None);
    predecessor.role = Some("coder".to_owned());
    let successor = indexed_launch_agent("conversation-b", pane_id, owner_pid, None);
    seed.insert(
        (predecessor.kind.clone(), predecessor.agent_id.clone()),
        predecessor,
    );
    seed.insert(
        (successor.kind.clone(), successor.agent_id.clone()),
        successor,
    );
    for index in 0..128 {
        let candidate = indexed_launch_agent(
            &format!("unrelated-{index}"),
            &format!("tmux:%{}", index + 10),
            owner_pid + index + 1,
            Some(&format!("launch-unrelated-{index}")),
        );
        seed.insert(
            (candidate.kind.clone(), candidate.agent_id.clone()),
            candidate,
        );
    }

    let attach = EventEnvelope::agent_attached(
        workspace(),
        "session",
        &AgentKind::new_unchecked("codex"),
        AgentAttachPayload {
            epoch: None,
            login: None,
            record: None,
            tier: None,
            middleware: None,
            labels: Default::default(),
            mode: None,
            effective_isolation: None,
            agent_id: AgentSessionId::from("conversation-a"),
            isolation: None,
            launch_id: Some(AgentSessionId::from("launch-coder")),
            pane_id: PaneId::parse(pane_id).expect("pane id"),
            pane_pid: None,
            runtime_owner: RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "conversation-a",
                owner_pid,
                Some("agent-start".to_owned()),
            ),
        },
    );
    let heartbeat = raw_lifecycle_at(
        "codex",
        3,
        json!({
            "agent_id": "conversation-b",
            "signal": { "signal": "turn_started" },
        }),
    );

    launch_identity_testkit::reset_candidate_inspections();
    let agents = reduce_agent_states_seeded(seed, &[attach, heartbeat]);
    let successor = agents
        .get(&(
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("conversation-b"),
        ))
        .expect("successor");

    assert_eq!(successor.launch_id.as_deref(), Some("launch-coder"));
    assert_eq!(successor.role.as_deref(), Some("coder"));
    assert_eq!(
        launch_identity_testkit::candidate_inspections(),
        1,
        "unrelated launch identities stay outside the same-instance bucket"
    );
}

#[test]
fn stamped_turn_releases_provisional_from_pre_binding_split() {
    let pane_id = "zellij:terminal_1";
    let record = Box::new(crate::agents::LaunchRecord {
        model: Some("gpt-6-astra".into()),
        ..crate::agents::LaunchRecord::default()
    });
    let events = [
        launch_event(
            "codex",
            AgentLaunchPayload {
                launch: LaunchParams {
                    record: Some(record.clone()),
                    ..LaunchParams::default()
                },
                pane_id: Some(PaneId::parse(pane_id).expect("pane id")),
                prompt: None,
                ..launch_payload("launch_a", "lucid-atlas")
            },
        ),
        raw_lifecycle_at(
            "codex",
            2,
            json!({
                "agent_id": "sess-1",
                "signal": { "signal": "registered" },
            }),
        ),
        raw_lifecycle_at(
            "codex",
            3,
            json!({
                "agent_id": "sess-1",
                "pane_id": pane_id,
                "signal": { "signal": "turn_started" },
            }),
        ),
    ];

    let agents = reduce_agent_states(&events);

    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_id.as_str(), "sess-1");
    assert_eq!(agents[0].record.as_ref(), Some(&record));
    assert_eq!(
        agents[0].pane.as_ref().map(|pane| pane.pane_id.as_str()),
        Some(pane_id)
    );
}

#[test]
fn stamped_turn_keeps_provisional_when_existing_session_already_has_pane() {
    let launch_pane = "zellij:terminal_1";
    let events = [
        launch_event(
            "codex",
            AgentLaunchPayload {
                pane_id: Some(PaneId::parse(launch_pane).expect("pane id")),
                prompt: None,
                ..launch_payload("launch_a", "lucid-atlas")
            },
        ),
        raw_lifecycle_at(
            "codex",
            2,
            json!({
                "agent_id": "sess-1",
                "pane_id": "zellij:terminal_2",
                "signal": { "signal": "registered" },
            }),
        ),
        raw_lifecycle_at(
            "codex",
            3,
            json!({
                "agent_id": "sess-1",
                "pane_id": launch_pane,
                "signal": { "signal": "turn_started" },
            }),
        ),
    ];

    let agents = reduce_agent_states(&events);

    assert_eq!(agents.len(), 2);
    assert!(
        agents
            .iter()
            .any(|agent| agent.agent_id.as_str() == "launch_a")
    );
}

#[test]
fn lifecycle_role_and_profile_project_without_launch_placeholder() {
    let lifecycle = raw_lifecycle(
        "claude",
        json!({
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "role": "reviewer",
            "channel": "design",
            "profile": "claude-reviewer",
            "signal": { "signal": "registered" },
        }),
    );

    let agents = reduce_agent_states(&[lifecycle]);

    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_id.as_str(), "sess-1");
    assert_eq!(agents[0].profile.as_deref(), Some("claude-reviewer"));
    assert_eq!(agents[0].role.as_deref(), Some("reviewer"));
    assert_eq!(agents[0].channel.as_deref(), Some("design"));
}

#[test]
fn lifecycle_registration_merges_provisional_card_by_name() {
    let events = vec![
        raw_launch(
            AgentLaunchState::Bound,
            "launch_a",
            "lucid-atlas",
            Some("zellij:terminal_1"),
        ),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "real-session",
                "agent_name": "lucid-atlas",
                "signal": { "signal": "registered" },
            }),
        ),
    ];

    let agents = reduce_agent_states(&events);
    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert_eq!(agent.agent_id.as_str(), "real-session");
    assert_eq!(agent.name.as_deref(), Some("lucid-atlas"));
    assert_eq!(agent.kind_ordinal, Some(1));
    assert_eq!(agent.worktree_path.as_deref(), Some("/tmp/x"));
    assert_eq!(
        agent.pane.as_ref().map(|pane| pane.pane_id.to_string()),
        Some("zellij:terminal_1".to_owned())
    );
}

#[test]
fn failed_launch_event_does_not_resurrect_a_consumed_provisional() {
    let events = vec![
        raw_launch(AgentLaunchState::Starting, "launch_a", "lucid-atlas", None),
        raw_launch(
            AgentLaunchState::Bound,
            "launch_a",
            "lucid-atlas",
            Some("zellij:terminal_1"),
        ),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "real-session",
                "agent_name": "lucid-atlas",
                "signal": { "signal": "registered" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            3,
            json!({
                "event_name": "SessionEnd",
                "agent_id": "real-session",
                "signal": { "signal": "ended" },
            }),
        ),
        raw_launch(AgentLaunchState::Failed, "launch_a", "lucid-atlas", None),
    ];

    let agents = reduce_agent_states(&events);
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_id.as_str(), "real-session");
    assert!(agents[0].ended_at.is_some());
    assert!(
        agents.iter().all(|agent| agent.agent_id != "launch_a"),
        "late wrapper failure must not recreate a failed provisional card: {agents:#?}"
    );
}

#[test]
fn late_launch_event_does_not_recreate_provisional_when_name_is_owned() {
    let real = reduce_agent_states(&[raw_lifecycle_at(
        "claude",
        1,
        json!({
            "agent_id": "real-session",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
        }),
    )])
    .pop()
    .expect("registered card");
    let kind = AgentKind::new_unchecked("claude");
    let real_id = AgentSessionId::from("real-session");
    let seed = BTreeMap::from([((kind.clone(), real_id.clone()), real.into())]);
    let identity = AgentIdentityState {
        names: BTreeMap::from([("lucid-atlas".to_owned(), (kind.clone(), real_id))]),
        next_ordinal: BTreeMap::from([(kind, 2)]),
        consumed_launches: BTreeSet::new(),
        side_sessions: BTreeSet::new(),
    };

    let events = [raw_launch(
        AgentLaunchState::Failed,
        "launch_a",
        "lucid-atlas",
        None,
    )];
    let events = decode_events(&events);
    let (agents, _) = reduce_agent_states_seeded_with_identity(seed, identity, &events);

    assert_eq!(agents.len(), 1);
    assert!(
        agents
            .values()
            .any(|agent| agent.agent_id == "real-session")
    );
    assert!(
        agents.values().all(|agent| agent.agent_id != "launch_a"),
        "a late wrapper failure must not create a second provisional card"
    );
}

#[test]
fn failed_launch_without_prior_or_owner_is_ignored() {
    let agents = reduce_agent_states(&[raw_launch(
        AgentLaunchState::Failed,
        "launch_a",
        "lucid-atlas",
        None,
    )]);

    assert!(
        agents.is_empty(),
        "a lone failed launch has no live provisional card to update"
    );
}

#[test]
fn duplicate_or_stale_bound_for_bound_session_is_ignored() {
    let unseen_pane = PaneId::parse("tmux:%1").unwrap();
    let existing_pane = PaneId::parse("tmux:%2").unwrap();
    let higher_pane = PaneId::parse("tmux:%4").unwrap();
    let other_launch_pane = PaneId::parse("tmux:%5").unwrap();
    let stale_pane = PaneId::parse("tmux:%9").unwrap();
    let prov_pane = PaneId::parse("tmux:%3").unwrap();

    // 1. An unseen non-provisional session still takes its row and minted handle from Bound.
    let unseen_bound = launch_event(
        "claude",
        AgentLaunchPayload {
            state: AgentLaunchState::Bound,
            pane_id: Some(unseen_pane.clone()),
            ..launch_payload("unseen-sess", "minted-otter")
        },
    );
    let seeded = reduce_agent_states(&[unseen_bound]);
    assert_eq!(seeded.len(), 1);
    assert_eq!(seeded[0].agent_id.as_str(), "unseen-sess");
    assert!(seeded[0].launch_bound);
    assert_eq!(seeded[0].name.as_deref(), Some("minted-otter"));
    assert!(!seeded[0].name_explicit);
    assert_eq!(
        seeded[0].pane.as_ref().map(|pane| &pane.pane_id),
        Some(&unseen_pane)
    );

    // 2. A hook-registered (unbound) non-provisional session still folds Starting and its first
    //    Bound.
    let unbound_setup = vec![
        raw_lifecycle_at(
            "claude",
            1,
            json!({
                "agent_id": "real-sess",
                "agent_name": "soft-otter",
                "signal": { "signal": "registered" },
            }),
        ),
        launch_event(
            "claude",
            AgentLaunchPayload {
                state: AgentLaunchState::Starting,
                launch: LaunchParams {
                    isolation: Some(crate::config::Isolation::Host),
                    ..LaunchParams::default()
                },
                ..launch_payload("real-sess", "soft-otter")
            },
        ),
    ];
    let started = reduce_agent_states(&unbound_setup)
        .into_iter()
        .find(|agent| agent.agent_id == "real-sess")
        .expect("real-sess row after Starting");
    assert_eq!(started.isolation, Some(crate::config::Isolation::Host));
    assert!(!started.launch_bound);

    let mut setup = unbound_setup;
    setup.extend([
        launch_event(
            "claude",
            AgentLaunchPayload {
                state: AgentLaunchState::Bound,
                launch_id: Some("launch_a".into()),
                agent_name_explicit: true,
                pane_id: Some(existing_pane.clone()),
                launch: LaunchParams {
                    epoch: Some(2),
                    ..LaunchParams::default()
                },
                ..launch_payload("real-sess", "otter")
            },
        ),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "real-sess",
                "pane_id": existing_pane.as_str(),
                "signal": { "signal": "turn_started", "turn_id": "t1" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            3,
            json!({
                "agent_id": "real-sess",
                "pane_id": existing_pane.as_str(),
                "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false, "turn_id": "t1" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            4,
            json!({
                "agent_id": "real-sess",
                "pane_id": existing_pane.as_str(),
                "signal": { "signal": "turn_started", "turn_id": "t2" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            5,
            json!({
                "agent_id": "real-sess",
                "pane_id": existing_pane.as_str(),
                "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false, "turn_id": "t2" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            6,
            json!({
                "agent_id": "real-sess",
                "pane_id": existing_pane.as_str(),
                "signal": { "signal": "ended" },
            }),
        ),
    ]);
    let before = reduce_agent_states(&setup)
        .into_iter()
        .find(|agent| agent.agent_id == "real-sess")
        .expect("real-sess row before duplicate Bound");
    assert!(before.launch_bound);
    assert_eq!(before.launch_id.as_deref(), Some("launch_a"));
    assert_eq!(before.name.as_deref(), Some("otter"));
    assert_eq!(before.epoch, 2);
    assert_eq!(
        before.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&existing_pane)
    );
    let ended_at = before.ended_at.expect("ended timestamp");

    // 3. Duplicate (same epoch) and stale (lower / omitted epoch) Bounds for the same launch are
    //    ignored.
    let mut replay = setup.clone();
    for (offset, epoch_val) in [(10, Some(2)), (11, Some(1)), (12, None)] {
        let mut bound = launch_event(
            "claude",
            AgentLaunchPayload {
                state: AgentLaunchState::Bound,
                launch_id: Some("launch_a".into()),
                pane_id: Some(stale_pane.clone()),
                prompt: Some("stale prompt".to_owned()),
                launch: LaunchParams {
                    epoch: epoch_val,
                    ..LaunchParams::default()
                },
                ..launch_payload("real-sess", "other-handle")
            },
        );
        bound.timestamp = ended_at + jiff::SignedDuration::from_secs(offset);
        replay.push(bound);
    }
    let after_same_launch = reduce_agent_states(&replay)
        .into_iter()
        .find(|agent| agent.agent_id == "real-sess")
        .expect("real-sess row after duplicate/stale Bound");
    assert_eq!(after_same_launch, before);

    // 4. A higher-epoch Bound, a Bound for another launch, and a non-Bound Failed event still fold.
    let mut higher_epoch = setup.clone();
    higher_epoch.push(launch_event(
        "claude",
        AgentLaunchPayload {
            state: AgentLaunchState::Bound,
            launch_id: Some("launch_a".into()),
            pane_id: Some(higher_pane.clone()),
            launch: LaunchParams {
                epoch: Some(3),
                ..LaunchParams::default()
            },
            ..launch_payload("real-sess", "otter")
        },
    ));
    let raised = reduce_agent_states(&higher_epoch)
        .into_iter()
        .find(|agent| agent.agent_id == "real-sess")
        .expect("real-sess row after higher-epoch Bound");
    assert_eq!(raised.epoch, 3);
    assert_eq!(
        raised.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&higher_pane)
    );

    let mut other_launch = setup.clone();
    other_launch.push(launch_event(
        "claude",
        AgentLaunchPayload {
            state: AgentLaunchState::Bound,
            launch_id: Some("launch_b".into()),
            pane_id: Some(other_launch_pane.clone()),
            launch: LaunchParams {
                epoch: Some(1),
                ..LaunchParams::default()
            },
            ..launch_payload("real-sess", "otter")
        },
    ));
    let rebound = reduce_agent_states(&other_launch)
        .into_iter()
        .find(|agent| agent.agent_id == "real-sess")
        .expect("real-sess row after other-launch Bound");
    assert_eq!(rebound.launch_id.as_deref(), Some("launch_b"));
    assert_eq!(
        rebound.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&other_launch_pane)
    );

    let mut failed_replay = setup;
    let mut failed = launch_event(
        "claude",
        AgentLaunchPayload {
            state: AgentLaunchState::Failed,
            launch_id: Some("launch_a".into()),
            pane_id: Some(stale_pane),
            ..launch_payload("real-sess", "otter")
        },
    );
    failed.timestamp = ended_at + jiff::SignedDuration::from_secs(13);
    failed_replay.push(failed);
    let after_failed = reduce_agent_states(&failed_replay)
        .into_iter()
        .find(|agent| agent.agent_id == "real-sess")
        .expect("real-sess row after Failed");
    assert_eq!(after_failed.status, AgentStatus::Failed);

    // 5. A provisional launch row still updates from Starting to Bound.
    let prov = reduce_agent_states(&[
        raw_launch(AgentLaunchState::Starting, "launch_p", "lucid-atlas", None),
        launch_event(
            "claude",
            AgentLaunchPayload {
                state: AgentLaunchState::Bound,
                pane_id: Some(prov_pane.clone()),
                ..launch_payload("launch_p", "lucid-atlas")
            },
        ),
    ]);
    assert_eq!(prov.len(), 1);
    assert!(prov[0].launch_bound);
    assert_eq!(
        prov[0].pane.as_ref().map(|pane| &pane.pane_id),
        Some(&prov_pane)
    );
}

#[test]
fn absorbed_and_inherited_sessions_ignore_duplicate_bound() {
    let pane_1 = PaneId::parse("tmux:%1").unwrap();
    let pane_2 = PaneId::parse("tmux:%2").unwrap();
    let stale_pane = PaneId::parse("tmux:%9").unwrap();

    // 1. A hand-started session absorbing a bound swap reservation takes `launch_bound`, so a
    // later reservationless resume `Bound` at that epoch or lower preserves turn state and epoch.
    let absorb_setup = vec![
        raw_lifecycle_at(
            "claude",
            1,
            json!({
                "agent_id": "hand-sess",
                "agent_name": "otter",
                "pane_id": pane_1.as_str(),
                "signal": { "signal": "registered" },
            }),
        ),
        launch_event(
            "claude",
            AgentLaunchPayload {
                state: AgentLaunchState::Bound,
                launch_id: Some("hand-sess".into()),
                pane_id: Some(pane_2.clone()),
                launch: LaunchParams {
                    epoch: Some(1),
                    ..LaunchParams::default()
                },
                ..launch_payload("launch_swap_1", "otter")
            },
        ),
        EventEnvelope::agent_attached(
            workspace(),
            "session",
            &AgentKind::new_unchecked("claude"),
            AgentAttachPayload {
                epoch: Some(1),
                login: None,
                record: None,
                tier: None,
                middleware: None,
                labels: Default::default(),
                mode: None,
                effective_isolation: None,
                agent_id: "hand-sess".into(),
                isolation: None,
                launch_id: Some("hand-sess".into()),
                pane_id: pane_2.clone(),
                pane_pid: Some(42),
                runtime_owner: RuntimeOwner::new(RuntimeOwnerKind::Agent, "hand-sess", 42, None),
            },
        ),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "hand-sess",
                "pane_id": pane_2.as_str(),
                "signal": { "signal": "turn_started", "turn_id": "ht1" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            3,
            json!({
                "agent_id": "hand-sess",
                "pane_id": pane_2.as_str(),
                "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false, "turn_id": "ht1" },
            }),
        ),
    ];
    let hand_before = reduce_agent_states(&absorb_setup)
        .into_iter()
        .find(|agent| agent.agent_id == "hand-sess")
        .expect("hand-sess after swap attach");
    assert!(hand_before.launch_bound);
    assert_eq!(hand_before.epoch, 1);
    assert!(hand_before.turn_ended_at.is_some());

    let mut absorb_replay = absorb_setup;
    absorb_replay.push(launch_event(
        "claude",
        AgentLaunchPayload {
            state: AgentLaunchState::Bound,
            launch_id: None,
            pane_id: Some(stale_pane.clone()),
            launch: LaunchParams {
                epoch: Some(1),
                ..LaunchParams::default()
            },
            ..launch_payload("hand-sess", "other-handle")
        },
    ));
    let hand_after = reduce_agent_states(&absorb_replay)
        .into_iter()
        .find(|agent| agent.agent_id == "hand-sess")
        .expect("hand-sess after duplicate Bound");
    assert_eq!(hand_after, hand_before);

    // 2. A `/clear` successor in the same process inherits `launch_bound` from its bound
    // predecessor, so a reservationless resume `Bound` preserves its completed turn.
    let mut initial = launch_payload("launch_root", "coder");
    initial.launch_id = Some("launch_root".into());
    initial.pane_id = Some(pane_1.clone());
    initial.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "launch_root",
        100,
        Some("agent-start".into()),
    ));
    let inherit_setup = vec![
        launch_event("codex", initial),
        same_process_registration("sess-1", "coder", 1, pane_1.as_str(), 100),
        same_process_registration("sess-2", "coder", 2, pane_1.as_str(), 100),
        raw_lifecycle_at(
            "codex",
            3,
            json!({
                "agent_id": "sess-2",
                "pane_id": pane_1.as_str(),
                "signal": { "signal": "turn_started", "turn_id": "ct1" },
            }),
        ),
        raw_lifecycle_at(
            "codex",
            4,
            json!({
                "agent_id": "sess-2",
                "pane_id": pane_1.as_str(),
                "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false, "turn_id": "ct1" },
            }),
        ),
    ];
    let clear_before = reduce_agent_states(&inherit_setup)
        .into_iter()
        .find(|agent| agent.agent_id == "sess-2")
        .expect("sess-2 after /clear");
    assert_eq!(clear_before.launch_id.as_deref(), Some("launch_root"));
    assert!(clear_before.launch_bound);
    assert!(clear_before.turn_ended_at.is_some());

    let mut inherit_replay = inherit_setup;
    inherit_replay.push(launch_event(
        "codex",
        AgentLaunchPayload {
            state: AgentLaunchState::Bound,
            launch_id: Some("launch_root".into()),
            pane_id: Some(stale_pane),
            ..launch_payload("sess-2", "other-handle")
        },
    ));
    let clear_after = reduce_agent_states(&inherit_replay)
        .into_iter()
        .find(|agent| agent.agent_id == "sess-2")
        .expect("sess-2 after duplicate Bound");
    assert_eq!(clear_after, clear_before);
}

#[test]
fn rebirth_registration_with_new_session_id_adopts_prior_named_card() {
    let events = vec![
        raw_lifecycle_at(
            "claude",
            1,
            json!({
                "agent_id": "old-session",
                "agent_name": "lucid-atlas",
                "worktree_path": "/tmp/x",
                "signal": { "signal": "registered" },
            }),
        ),
        EventEnvelope::session_rebirth(workspace(), "session"),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "new-session",
                "agent_name": "lucid-atlas",
                "signal": { "signal": "registered" },
            }),
        ),
    ];

    let agents = reduce_agent_states(&events);

    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert_eq!(agent.agent_id.as_str(), "new-session");
    assert_eq!(agent.name.as_deref(), Some("lucid-atlas"));
    assert_eq!(agent.kind_ordinal, Some(1));
    assert_eq!(agent.worktree_path.as_deref(), Some("/tmp/x"));
}

#[test]
fn ended_session_keeps_card_name_bound_and_blocks_colliding_provisional() {
    let events = vec![
        raw_launch(
            AgentLaunchState::Bound,
            "launch_a",
            "lucid-atlas",
            Some("zellij:terminal_1"),
        ),
        raw_lifecycle_at(
            "claude",
            2,
            json!({
                "agent_id": "real-session",
                "agent_name": "lucid-atlas",
                "signal": { "signal": "registered" },
            }),
        ),
        raw_lifecycle_at(
            "claude",
            3,
            json!({
                "event_name": "SessionEnd",
                "agent_id": "real-session",
                "signal": { "signal": "ended" },
            }),
        ),
        raw_launch(
            AgentLaunchState::Bound,
            "launch_b",
            "lucid-atlas",
            Some("zellij:terminal_2"),
        ),
    ];

    let agents = reduce_agent_states(&events);
    assert_eq!(agents.len(), 1);
    let ended = agents
        .iter()
        .find(|agent| agent.agent_id == "real-session")
        .expect("retained ended session");
    assert_eq!(ended.name.as_deref(), Some("lucid-atlas"));
    assert!(ended.ended_at.is_some());
    assert!(
        agents.iter().all(|agent| agent.agent_id != "launch_b"),
        "the retained name cannot ambiguously bind a second provisional card"
    );
}

#[test]
fn stale_identity_state_does_not_block_reused_launch_name() {
    let stale = AgentIdentityState {
        names: BTreeMap::from([(
            "lucid-atlas".to_owned(),
            (
                AgentKind::new_unchecked("claude"),
                AgentSessionId::from("gone-session"),
            ),
        )]),
        next_ordinal: BTreeMap::new(),
        consumed_launches: BTreeSet::new(),
        side_sessions: BTreeSet::new(),
    };
    let events = [raw_launch(
        AgentLaunchState::Bound,
        "launch_a",
        "lucid-atlas",
        Some("zellij:terminal_1"),
    )];
    let events = decode_events(&events);
    let (agents, _) = reduce_agent_states_seeded_with_identity(BTreeMap::new(), stale, &events);

    let agent = agents
        .values()
        .next()
        .expect("launch with reused name should survive");
    assert_eq!(agent.agent_id.as_str(), "launch_a");
    assert_eq!(agent.name.as_deref(), Some("lucid-atlas"));
}

#[test]
fn hand_started_clear_links_successor_chains_and_guards_process_and_subagent() {
    let tune_event = |secs: i64, id: &str, value: &str| {
        let mut event = EventEnvelope::new(
            workspace(),
            "session",
            "codex",
            "agent",
            "agent.tune",
            serde_json::to_value(crate::store::event::AgentTunePayload {
                agent_id: AgentSessionId::from(id),
                setting: crate::agents::state::TuneSetting::SmartCompact,
                value: Some(value.to_owned()),
                by: None,
            })
            .expect("tune payload"),
        );
        event.timestamp = Timestamp::from_second(epoch().as_second() + secs).unwrap();
        event
    };
    let ended = |secs: i64, id: &str| {
        raw_lifecycle_at(
            "codex",
            secs,
            json!({ "agent_id": id, "signal": { "signal": "ended" } }),
        )
    };
    let subagent = raw_lifecycle_at(
        "codex",
        6,
        json!({
            "agent_id": "sub-1",
            "parent_agent_id": "hand-1",
            "signal": { "signal": "registered" },
            "pane_id": "tmux:%1",
            "pane_process_start": "pane-start",
            "runtime_owner": {
                "kind": "agent",
                "subject_id": "sub-1",
                "pid": 41,
                "process_start": "agent-start",
            },
        }),
    );

    let events = [
        same_process_registration("hand-1", "hand-card-1", 1, "tmux:%1", 41),
        tune_event(2, "hand-1", "120k"),
        ended(3, "hand-1"),
        same_process_registration("hand-2", "hand-card-2", 4, "tmux:%1", 41),
        tune_event(5, "hand-2", "180k"),
        subagent,
        ended(7, "hand-2"),
        same_process_registration("hand-3", "hand-card-3", 8, "tmux:%1", 41),
        same_process_registration("other-proc", "other-card", 9, "tmux:%1", 42),
    ];

    let agents = reduce_agent_states(&events);
    let row = |id: &str| {
        agents
            .iter()
            .find(|agent| agent.agent_id == id)
            .unwrap_or_else(|| panic!("row {id} missing from {agents:#?}"))
    };

    assert_eq!(row("hand-1").launch_id, None, "root stays unstamped");
    assert_eq!(
        row("hand-1")
            .tune
            .smart_compact
            .as_ref()
            .map(|entry| entry.value),
        Some(crate::config::FlipCompact::Threshold(
            crate::store::message::AutoCompact::Tokens(120_000)
        ))
    );
    assert_eq!(row("hand-2").launch_id.as_deref(), Some("hand-1"));
    assert_eq!(
        row("hand-2")
            .tune
            .smart_compact
            .as_ref()
            .map(|entry| entry.value),
        Some(crate::config::FlipCompact::Threshold(
            crate::store::message::AutoCompact::Tokens(180_000)
        ))
    );
    assert_eq!(
        row("hand-3").launch_id.as_deref(),
        Some("hand-1"),
        "a chain of clears keeps the first root's session id"
    );
    assert_eq!(
        row("hand-3")
            .tune
            .smart_compact
            .as_ref()
            .map(|entry| entry.value),
        Some(crate::config::FlipCompact::Threshold(
            crate::store::message::AutoCompact::Tokens(180_000)
        )),
        "a chained clear inherits the latest predecessor's tune"
    );
    assert_eq!(
        row("sub-1").launch_id,
        None,
        "provider subagents never inherit a root launch id"
    );
    assert_eq!(
        row("other-proc").launch_id,
        None,
        "a later process in the same pane stays unlinked"
    );
    let members: Vec<_> = crate::agents::state::launch_members(
        &agents,
        &AgentKind::new_unchecked("codex"),
        &AgentSessionId::from("hand-1"),
    )
    .into_iter()
    .map(|agent| agent.agent_id.as_str())
    .collect();
    assert_eq!(members, vec!["hand-1", "hand-2", "hand-3"]);

    // A root that ends after its successor registered (a provider with no end
    // hook at /clear) is not handed its own session id back by that successor.
    let late_end = [
        same_process_registration("hand-1", "hand-card-1", 1, "tmux:%1", 41),
        same_process_registration("hand-2", "hand-card-2", 2, "tmux:%1", 41),
        ended(3, "hand-1"),
    ];
    let agents = reduce_agent_states(&late_end);
    let launch_of = |id: &str| {
        agents
            .iter()
            .find(|agent| agent.agent_id == id)
            .unwrap_or_else(|| panic!("row {id} missing from {agents:#?}"))
            .launch_id
            .as_deref()
    };
    assert_eq!(launch_of("hand-2"), Some("hand-1"));
    assert_eq!(launch_of("hand-1"), None, "root stays unstamped");
}

#[test]
fn stamped_predecessor_wins_over_earlier_unstamped_root_on_same_instance() {
    let mut seed = BTreeMap::new();
    let mut unstamped = indexed_launch_agent("early-root", "tmux:%1", 50, None);
    unstamped.registered_at = Some(Timestamp::from_second(epoch().as_second() + 1).unwrap());
    let mut stamped = indexed_launch_agent("launched-root", "tmux:%1", 50, Some("launch_real"));
    stamped.registered_at = Some(Timestamp::from_second(epoch().as_second() + 2).unwrap());
    stamped.role = Some("coder".to_owned());
    seed.insert(
        (unstamped.kind.clone(), unstamped.agent_id.clone()),
        unstamped,
    );
    seed.insert((stamped.kind.clone(), stamped.agent_id.clone()), stamped);

    let successor = same_process_registration("next-session", "next-card", 3, "tmux:%1", 50);
    let agents = reduce_agent_states_seeded(seed, &[successor]);
    let next = agents
        .get(&(
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("next-session"),
        ))
        .expect("successor row");

    assert_eq!(next.launch_id.as_deref(), Some("launch_real"));
    assert_eq!(next.role.as_deref(), Some("coder"));
}

#[test]
fn stamped_successor_blocks_mismatched_session_id_link_and_allows_matching_stamp() {
    let mut events = resumed_fork_events("tmux:%1");
    // Drop the provider-owned attach and single fork from `resumed_fork_events`
    // so two forks register on the provider pid before the provider attach lands.
    let provider_attach = events.remove(4);
    let _single_fork = events.pop().expect("fork");
    let stamped_fork = |secs: i64, id: &str, name: &str| {
        raw_lifecycle_at(
            "codex",
            secs,
            json!({
                "agent_id": id,
                "agent_name": name,
                "launch_id": "launch_coder",
                "origin": "forked",
                "signal": { "signal": "registered" },
                "pane_id": "tmux:%1",
                "runtime_owner": {
                    "kind": "agent",
                    "subject_id": id,
                    "pid": 43,
                    "process_start": "agent-start",
                },
            }),
        )
    };
    events.push(stamped_fork(4, "fork-1", "fork-card-1"));
    events.push(stamped_fork(5, "fork-2", "fork-card-2"));

    let before_attach = reduce_agent_states(&events);
    fn row_in<'a>(rows: &'a [AgentState], id: &str) -> &'a AgentState {
        rows.iter()
            .find(|agent| agent.agent_id == id)
            .unwrap_or_else(|| panic!("row {id} missing from {rows:#?}"))
    }
    assert_eq!(row_in(&before_attach, "fork-1").launch_id, None);
    assert_eq!(
        row_in(&before_attach, "fork-2").launch_id,
        None,
        "a fork stamped with another launch must not latch onto fork-1's session id"
    );

    let mut provider_attach = provider_attach;
    provider_attach.timestamp = Timestamp::from_second(epoch().as_second() + 6).unwrap();
    events.push(provider_attach);
    events.push(raw_lifecycle_at(
        "codex",
        7,
        json!({
            "agent_id": "fork-1",
            "launch_id": "launch_coder",
            "signal": { "signal": "turn_started" },
        }),
    ));
    events.push(raw_lifecycle_at(
        "codex",
        8,
        json!({
            "agent_id": "fork-2",
            "launch_id": "launch_coder",
            "signal": { "signal": "turn_started" },
        }),
    ));

    let after_attach = reduce_agent_states(&events);
    for id in ["fork-1", "fork-2"] {
        let fork = row_in(&after_attach, id);
        assert_eq!(fork.launch_id.as_deref(), Some("launch_coder"), "{id}");
        assert_eq!(fork.role.as_deref(), Some("coder"), "{id}");
        assert_eq!(fork.team.as_deref(), Some("forge"), "{id}");
    }

    // A resumed hand-started session whose hooks carry its own session id as
    // the launch stamp still links its /clear successor to that root.
    let hand_events = [
        same_process_registration("hand-root", "hand-card", 1, "tmux:%2", 60),
        raw_lifecycle_at(
            "codex",
            2,
            json!({
                "agent_id": "hand-clear",
                "agent_name": "hand-clear-card",
                "launch_id": "hand-root",
                "signal": { "signal": "registered" },
                "pane_id": "tmux:%2",
                "pane_process_start": "pane-start",
                "runtime_owner": {
                    "kind": "agent",
                    "subject_id": "hand-clear",
                    "pid": 60,
                    "process_start": "agent-start",
                },
            }),
        ),
    ];
    let hand_agents = reduce_agent_states(&hand_events);
    assert_eq!(
        row_in(&hand_agents, "hand-clear").launch_id.as_deref(),
        Some("hand-root")
    );
    assert_eq!(row_in(&hand_agents, "hand-root").launch_id, None);
}

#[test]
fn earlier_unstamped_root_never_inverts_onto_later_unlinked_same_instance_session() {
    let key = |id: &str| (AgentKind::new_unchecked("codex"), AgentSessionId::from(id));
    let mut outcomes = Vec::new();

    for (label, late_event, unplaced_root) in [
        (
            "late_end",
            raw_lifecycle_at(
                "codex",
                3,
                json!({
                    "agent_id": "early-root",
                    "event_name": "SessionEnd",
                    "signal": { "signal": "ended" },
                }),
            ),
            false,
        ),
        (
            "reaped_superseded",
            raw_lifecycle_at(
                "codex",
                3,
                json!({
                    "agent_id": "early-root",
                    "event_name": "ReapedSuperseded",
                    "signal": { "signal": "ended" },
                }),
            ),
            false,
        ),
        (
            "late_placement",
            raw_lifecycle_at(
                "codex",
                3,
                json!({
                    "agent_id": "early-root",
                    "signal": { "signal": "turn_started" },
                    "pane_id": "tmux:%1",
                    "runtime_owner": {
                        "kind": "agent",
                        "subject_id": "early-root",
                        "pid": 50,
                        "process_start": "agent-start",
                    },
                }),
            ),
            true,
        ),
    ] {
        let mut seed = BTreeMap::new();
        let mut early = indexed_launch_agent("early-root", "tmux:%1", 50, None);
        early.registered_at = Some(Timestamp::from_second(epoch().as_second() + 1).unwrap());
        if unplaced_root {
            early.pane = None;
            early.runtime_owner = None;
        }
        let mut later = indexed_launch_agent("later-unlinked", "tmux:%1", 50, None);
        later.registered_at = Some(Timestamp::from_second(epoch().as_second() + 2).unwrap());
        seed.insert(key("early-root"), early);
        seed.insert(key("later-unlinked"), later);

        let agents = reduce_agent_states_seeded(seed, &[late_event]);
        let actual = agents[&key("early-root")]
            .launch_id
            .as_ref()
            .map(|id| id.as_str().to_owned());
        outcomes.push((label, actual));
    }

    assert_eq!(
        outcomes,
        vec![
            ("late_end", None),
            ("reaped_superseded", None),
            ("late_placement", None),
        ],
        "an earlier unstamped root must never invert onto a later unlinked session"
    );

    // Equal timestamps (same-second tests and compaction continuations) still
    // link the successor to its predecessor, and a strictly later successor
    // still links to the earlier root.
    let same_second = [
        same_process_registration("root-eq", "card-1", 1, "tmux:%2", 61),
        same_process_registration("succ-eq", "card-2", 1, "tmux:%2", 61),
    ];
    let eq_agents = reduce_agent_states(&same_second);
    let launch_of = |rows: &[AgentState], id: &str| {
        rows.iter()
            .find(|agent| agent.agent_id == id)
            .unwrap_or_else(|| panic!("row {id} missing from {rows:#?}"))
            .launch_id
            .as_deref()
            .map(str::to_owned)
    };
    assert_eq!(
        launch_of(&eq_agents, "succ-eq").as_deref(),
        Some("root-eq"),
        "equal-timestamp successor must still link to its predecessor"
    );
    assert_eq!(launch_of(&eq_agents, "root-eq"), None);

    let compaction = [
        same_process_registration("comp-1", "comp-card-1", 1, "tmux:%3", 62),
        raw_lifecycle_at(
            "codex",
            5,
            json!({
                "agent_id": "comp-2",
                "agent_name": "comp-card-2",
                "compacted_from": "comp-1",
                "signal": { "signal": "compaction_ended", "auto": true, "failed": false, "echo": false },
                "pane_id": "tmux:%3",
                "runtime_owner": {
                    "kind": "agent",
                    "subject_id": "comp-2",
                    "pid": 62,
                    "process_start": "agent-start",
                },
            }),
        ),
    ];
    let comp_agents = reduce_agent_states(&compaction);
    assert_eq!(
        launch_of(&comp_agents, "comp-2").as_deref(),
        Some("comp-1"),
        "compaction continuation with inherited registered_at must link"
    );
    assert_eq!(launch_of(&comp_agents, "comp-1"), None);
}
