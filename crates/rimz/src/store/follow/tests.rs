use std::fs;

use super::*;
use crate::agents::ToolEffect;
use crate::disk::paths::RuntimePaths;
use crate::ids::WorkspaceId;
use crate::store::{Store, writer::AgentLifecycleIntent};

fn fixture() -> (tempfile::TempDir, Store, StatePaths) {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace_id, dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let paths = store.paths().clone();
    (dir, store, paths)
}

fn append(store: &Store, signal: LifecycleSignal) {
    append_for(store, "session-1", signal);
}

fn append_for(store: &Store, id: &str, signal: LifecycleSignal) {
    let observation =
        crate::agents::AgentLifecycleObservation::new(Some(AgentSessionId::from(id)), signal);
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "test",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
}

#[test]
fn side_registration_emits_no_lifecycle_or_follow_state() {
    let (_dir, _store, paths) = fixture();
    let mut follower = EventFollower::open(paths.clone(), true).unwrap();
    let mut observation = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("side")),
        LifecycleSignal::Registered,
    );
    observation.origin = Some(SessionOrigin::SideConversation);
    let event = crate::store::event::EventEnvelope::agent_lifecycle(
        paths.workspace_id.clone(),
        "room",
        "codex",
        "SessionStart",
        &observation,
    );
    assert!(follower.agents.fold(&event).is_none());
    assert!(follower.agents.states.is_empty());
}

fn observe(follower: &mut EventFollower, id: &str, signal: LifecycleSignal) -> LifecycleEvent {
    let observation =
        crate::agents::AgentLifecycleObservation::new(Some(AgentSessionId::from(id)), signal);
    let envelope = crate::store::event::EventEnvelope::agent_lifecycle(
        follower.tail.paths.workspace_id.clone(),
        "room",
        "claude",
        "test",
        &observation,
    );
    let Some(FollowEvent::Lifecycle(event)) = follower.agents.fold(&envelope) else {
        panic!("lifecycle")
    };
    *event
}

#[test]
fn replay_retains_only_the_latest_256_ended_states_and_all_live_states() {
    let (_dir, _store, paths) = fixture();
    let mut follower = EventFollower::open(paths, true).unwrap();
    for index in 0..300 {
        let id = format!("ended-{index}");
        observe(&mut follower, &id, LifecycleSignal::Registered);
        observe(&mut follower, &id, LifecycleSignal::Ended);
    }
    assert_eq!(follower.agents.states.len(), 256);
    observe(&mut follower, "live", LifecycleSignal::Registered);
    for index in 300..600 {
        let id = format!("ended-{index}");
        observe(&mut follower, &id, LifecycleSignal::Registered);
        observe(&mut follower, &id, LifecycleSignal::Ended);
    }
    assert_eq!(follower.agents.states.len(), 257);
    assert!(
        observe(&mut follower, "live", LifecycleSignal::Registered)
            .prior_status
            .is_some()
    );
}

#[test]
fn a_recently_ended_agent_keeps_its_prior_status_on_return() {
    use crate::agents::AgentStatus;

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (event_name, active_status) in [
        ("ReapedSuperseded", AgentStatus::Idle),
        ("ReapedDead", AgentStatus::Idle),
        ("WorktreeRemoved", AgentStatus::Idle),
        ("SessionEnd", AgentStatus::Failed),
    ] {
        for (signal, prior_status, status) in [
            (
                LifecycleSignal::Registered,
                AgentStatus::Idle,
                AgentStatus::Idle,
            ),
            (
                LifecycleSignal::TurnStarted { turn_id: None },
                AgentStatus::Running,
                active_status,
            ),
            (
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
                AgentStatus::Waiting,
                active_status,
            ),
        ] {
            let (_dir, store, paths) = fixture();
            append(&store, signal);
            let live = EventFollower::open(paths.clone(), false).unwrap();
            let observation = crate::agents::AgentLifecycleObservation::new(
                Some("session-1".into()),
                LifecycleSignal::Ended,
            );
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "room",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name,
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
            let replay = EventFollower::open(paths, true).unwrap();
            for (replay, mut follower) in [(false, live), (true, replay)] {
                let FollowEvent::Lifecycle(ended) = follower.poll().unwrap().events.pop().unwrap()
                else {
                    panic!("lifecycle")
                };
                let retained = follower.agents.ended.len();
                let resumed = observe(&mut follower, "session-1", LifecycleSignal::Registered);
                actual.push((
                    event_name,
                    replay,
                    ended.prior_status,
                    ended.status,
                    retained,
                    resumed.prior_status,
                ));
                expected.push((
                    event_name,
                    replay,
                    Some(prior_status),
                    status,
                    1,
                    Some(status),
                ));
            }
        }
    }
    assert_eq!(
        actual, expected,
        "reaper ends rest at idle; only observed active ends fail"
    );
}

#[test]
fn an_agent_evicted_after_256_later_endings_returns_without_prior_status() {
    let (_dir, _store, paths) = fixture();
    let mut follower = EventFollower::open(paths, true).unwrap();
    observe(&mut follower, "returning", LifecycleSignal::Registered);
    observe(&mut follower, "returning", LifecycleSignal::Ended);
    for index in 0..256 {
        let id = format!("ended-{index}");
        observe(&mut follower, &id, LifecycleSignal::Registered);
        observe(&mut follower, &id, LifecycleSignal::Ended);
    }
    let resumed = observe(&mut follower, "returning", LifecycleSignal::Registered);
    assert_eq!(resumed.prior_status, None);
}

#[test]
fn live_seed_evicts_the_earliest_endings_not_the_lowest_keys() {
    let (_dir, store, paths) = fixture();
    for index in 0..ENDED_STATES_RETAINED {
        let id = format!("b-{index:03}");
        append_for(&store, &id, LifecycleSignal::Registered);
        append_for(&store, &id, LifecycleSignal::Ended);
    }
    std::thread::sleep(std::time::Duration::from_millis(5));
    append_for(&store, "a-latest", LifecycleSignal::Registered);
    append_for(&store, "a-latest", LifecycleSignal::Ended);
    let follower = EventFollower::open(paths, false).unwrap();
    let claude = AgentKind::new_unchecked("claude");
    assert_eq!(follower.agents.states.len(), ENDED_STATES_RETAINED);
    assert!(
        follower
            .agents
            .states
            .contains_key(&(claude.clone(), AgentSessionId::from("a-latest")))
    );
    assert!(
        !follower
            .agents
            .states
            .contains_key(&(claude, AgentSessionId::from("b-000")))
    );
}

#[test]
fn replay_folds_the_active_generation_and_live_mode_starts_at_the_edge() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    let mut live = EventFollower::open(paths.clone(), false).unwrap();
    assert!(live.poll().unwrap().events.is_empty());

    let mut replay = EventFollower::open(paths, true).unwrap();
    let batch = replay.poll().unwrap();
    assert_eq!(batch.events.len(), 1);
    let FollowEvent::Lifecycle(event) = &batch.events[0] else {
        panic!("lifecycle")
    };
    assert_eq!(event.status, crate::agents::AgentStatus::Idle);
}

#[test]
fn snapshots_update_live_and_replayed_state_without_emitting_edges_or_changing_turn_ids() {
    use crate::agents::AgentStatus;

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for replay in [false, true] {
        for (status, idle_status) in [
            (None, AgentStatus::Idle),
            (Some(AgentStatus::Idle), AgentStatus::Idle),
            (Some(AgentStatus::Success), AgentStatus::Success),
            (Some(AgentStatus::Failed), AgentStatus::Failed),
            (Some(AgentStatus::Running), AgentStatus::Idle),
            (Some(AgentStatus::Waiting), AgentStatus::Idle),
        ] {
            for (running, next_status) in [(false, idle_status), (true, AgentStatus::Running)] {
                let (_dir, store, paths) = fixture();
                if let Some(status) = status {
                    for id in ["previous", "current"] {
                        append(
                            &store,
                            LifecycleSignal::TurnStarted {
                                turn_id: Some(id.into()),
                            },
                        );
                    }
                    let signal = match status {
                        AgentStatus::Idle => LifecycleSignal::Registered,
                        AgentStatus::Success | AgentStatus::Failed => LifecycleSignal::TurnEnded {
                            errored: status == AgentStatus::Failed,
                            parked_on_background: false,
                            turn_id: Some("current".into()),
                        },
                        AgentStatus::Running => LifecycleSignal::Compacting,
                        AgentStatus::Waiting => LifecycleSignal::AwaitingInput {
                            extra_questions: 0,
                            kind: crate::agents::AskKind::Permission,
                            ask_id: Some(crate::ids::AskId::new()),
                            detail: None,
                            native_key: Some("call".into()),
                            granted_mode: None,
                            permission_tool: None,
                            plan_excerpt: None,
                        },
                        AgentStatus::Paused | AgentStatus::Sleeping => {
                            unreachable!("fixture uses durable lifecycle statuses")
                        }
                    };
                    append(&store, signal);
                }
                let mut follower = EventFollower::open(paths, replay).unwrap();
                follower.poll().unwrap();
                let key = (AgentKind::new_unchecked("claude"), "session-1".into());
                let prior = follower.agents.states.get(&key).cloned();
                let ids = prior
                    .as_ref()
                    .map(|state| {
                        (
                            state.started_turn_id.clone(),
                            state.superseded_turn_id.clone(),
                            state.closed_turn_id.clone(),
                        )
                    })
                    .unwrap_or_default();
                let mut observation = crate::agents::AgentLifecycleObservation::new(
                    Some("session-1".into()),
                    if running {
                        LifecycleSignal::TurnStarted { turn_id: None }
                    } else {
                        LifecycleSignal::Registered
                    },
                );
                observation.state_snapshot = Some(true);
                store
                    .append_agent_lifecycle(AgentLifecycleIntent {
                        session_name: "room",
                        agent_kind: key.0.clone(),
                        event_name: "snapshot",
                        observation: &observation,
                        spawned_subagents: &[],
                    })
                    .unwrap();
                let batch = follower.poll().unwrap();
                let state = follower.agents.states[&key].clone();
                append(
                    &store,
                    LifecycleSignal::ToolUsed {
                        effect: ToolEffect::Mutating,
                        name: Some("bash".into()),
                        native_key: None,
                        turn_id: Some("current".into()),
                    },
                );
                let edges = follower.poll().unwrap().events;
                let FollowEvent::Lifecycle(edge) = &edges[0] else {
                    panic!("lifecycle")
                };
                actual.push((
                    replay,
                    status,
                    running,
                    batch.events.len(),
                    state.lifecycle.status,
                    state.lifecycle.compacting,
                    (
                        state.started_turn_id,
                        state.superseded_turn_id,
                        state.closed_turn_id,
                    ),
                    state.open_ask_key,
                    edge.prior_status,
                ));
                expected.push((
                    replay,
                    status,
                    running,
                    0,
                    next_status,
                    prior.is_some_and(|state| state.lifecycle.compacting),
                    ids,
                    None,
                    Some(next_status),
                ));
            }
        }
    }
    assert_eq!(
        actual, expected,
        "snapshots update private state, never lifecycle edges"
    );
}

#[test]
fn follower_drains_the_rotated_tail_before_the_new_active_log() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    let mut follower = EventFollower::open(paths, false).unwrap();
    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    assert_eq!(follower.poll().unwrap().events.len(), 1);

    store.rotate_event_log(1, None).unwrap();
    append(
        &store,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let batch = follower.poll().unwrap();
    assert!(batch.warnings.is_empty());
    assert_eq!(batch.events.len(), 1);
    let FollowEvent::Lifecycle(event) = &batch.events[0] else {
        panic!("lifecycle")
    };
    assert_eq!(
        event.prior_status,
        Some(crate::agents::AgentStatus::Running)
    );
    assert_eq!(event.status, crate::agents::AgentStatus::Success);
}

#[test]
fn launch_tail_preserves_seed_through_rotation_before_first_poll() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    let cursor = event_log::LogExtent {
        generation: snapshot::lifecycle_log_generation(&paths),
        offset: fs::metadata(&paths.events_log).unwrap().len(),
    };
    append(&store, LifecycleSignal::Ended);
    store.rotate_event_log(1, None).unwrap();
    append(&store, LifecycleSignal::Registered);
    let before = snapshot::fold_testkit::carryover_bytes_parsed();
    let mut tail = LaunchTail::from_cursor(paths, cursor);
    let mut signals = Vec::new();
    let mut visit = |event: crate::store::event::EventEnvelope| {
        if let EventKind::AgentLifecycle(payload) = event.kind() {
            signals.push(payload.observation.signal);
        }
    };
    assert!(tail.poll(&mut visit).unwrap().is_empty());
    tail.poll(&mut visit).unwrap();
    assert_eq!(
        signals,
        vec![LifecycleSignal::Ended, LifecycleSignal::Registered]
    );
    assert_eq!(snapshot::fold_testkit::carryover_bytes_parsed(), before);
}

#[test]
fn removing_the_checkpoint_does_not_move_followers_backward() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    store.rotate_event_log(1, None).unwrap();
    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    let mut follower = EventFollower::open(paths.clone(), false).unwrap();
    let mut tail = LaunchTail::from_cursor(paths.clone(), follower.tail.cursor);
    fs::remove_dir_all(paths.snapshots_dir().unwrap()).unwrap();
    let batch = follower.poll().unwrap();
    assert!(batch.warnings.is_empty(), "{:?}", batch.warnings);
    assert!(batch.events.is_empty());
    let mut events = Vec::new();
    let warnings = tail.poll(|event| events.push(event)).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(events.is_empty());
    assert_eq!(
        [follower.tail.cursor.generation, tail.cursor.generation],
        [1, 1]
    );
}

#[test]
fn poll_before_the_generation_bump_waits_then_drains_the_tail_once() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    let mut follower = EventFollower::open(paths.clone(), false).unwrap();
    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    let cursor = follower.tail.cursor.offset;

    let old_generation =
        fs::read(&paths.log_generation).unwrap_or_else(|_| br#"{"generation":0}"#.to_vec());
    store.rotate_event_log(1, None).unwrap();
    let new_generation = fs::read(&paths.log_generation).unwrap();
    fs::write(&paths.log_generation, &old_generation).unwrap();
    assert!(!paths.events_log.exists());
    assert!(follower.poll().unwrap().events.is_empty());
    assert_eq!(follower.tail.cursor.offset, cursor);

    fs::write(&paths.log_generation, &new_generation).unwrap();
    let batch = follower.poll().unwrap();
    assert!(batch.warnings.is_empty());
    assert_eq!(batch.events.len(), 1);
    let FollowEvent::Lifecycle(event) = &batch.events[0] else {
        panic!("lifecycle")
    };
    assert_eq!(event.status, crate::agents::AgentStatus::Running);
}

#[test]
fn late_report_for_a_superseded_turn_is_ignored_from_the_seed_and_the_log() {
    let (_dir, store, paths) = fixture();
    let start = |id: &str| LifecycleSignal::TurnStarted {
        turn_id: Some(id.to_owned()),
    };
    append(&store, start("prompt-1"));
    append(&store, start("prompt-2"));
    let mut seeded = EventFollower::open(paths.clone(), false).unwrap();
    let late = LifecycleSignal::TurnInterrupted {
        turn_id: Some("prompt-1".to_owned()),
    };
    append(&store, late);

    let seeded_events = seeded.poll().unwrap().events;
    let replayed_events = EventFollower::open(paths, true)
        .unwrap()
        .poll()
        .unwrap()
        .events;
    for events in [seeded_events, replayed_events] {
        let FollowEvent::Lifecycle(late) = events.last().unwrap() else {
            panic!("lifecycle")
        };
        assert!(
            matches!(
                late.transition,
                crate::agents::LifecycleTransition::Ignored { .. }
            ),
            "{late:?}"
        );
        assert_eq!(late.status, crate::agents::AgentStatus::Running);
    }
}

#[test]
fn trailing_tool_for_a_closed_turn_is_ignored_from_the_seed_and_the_log() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    append(
        &store,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("closed".into()),
        },
    );
    let mut seeded = EventFollower::open(paths.clone(), false).unwrap();
    append(
        &store,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Mutating,
            name: Some("Bash".into()),
            native_key: None,
            turn_id: Some("closed".into()),
        },
    );
    let mut replayed = EventFollower::open(paths, true).unwrap();
    let actual = [&mut seeded, &mut replayed].map(|follower| {
        let events = follower.poll().unwrap().events;
        let FollowEvent::Lifecycle(tool) = events.last().unwrap() else {
            panic!("lifecycle")
        };
        (
            tool.status,
            matches!(
                tool.transition,
                crate::agents::LifecycleTransition::Ignored { .. }
            ),
            tool.phase,
        )
    });
    assert_eq!(
        actual,
        [(AgentStatus::Success, true, crate::agents::TurnPhase::Idle); 2]
    );
}

#[test]
fn adapter_ask_without_id_does_not_hold_a_sibling_tool_waiting() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    append(
        &store,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: crate::agents::AskKind::Permission,
            ask_id: None,
            detail: None,
            native_key: Some("ask-call".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    append(
        &store,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: Some("sibling-call".to_owned()),
            turn_id: None,
        },
    );

    let mut follower = EventFollower::open(paths, true).unwrap();
    let events = follower.poll().unwrap().events;
    let FollowEvent::Lifecycle(tool) = events.last().unwrap() else {
        panic!("lifecycle")
    };
    assert_eq!(tool.prior_status, Some(crate::agents::AgentStatus::Waiting));
    assert_eq!(tool.status, crate::agents::AgentStatus::Running);
    assert_eq!(tool.transition, crate::agents::LifecycleTransition::Normal);
    assert!(tool.waiting_cleared);
}

fn stamped(
    follower: &EventFollower,
    epoch: u32,
    signal: LifecycleSignal,
) -> crate::store::event::EventEnvelope {
    let mut observation =
        crate::agents::AgentLifecycleObservation::new(Some(AgentSessionId::from("s1")), signal);
    observation.launch_id = Some(AgentSessionId::from("launch_a"));
    observation.launch.epoch = (epoch > 0).then_some(epoch);
    crate::store::event::EventEnvelope::agent_lifecycle(
        follower.tail.paths.workspace_id.clone(),
        "room",
        "claude",
        "test",
        &observation,
    )
}

fn resume_attach(follower: &EventFollower, epoch: u32) -> crate::store::event::EventEnvelope {
    crate::store::event::EventEnvelope::agent_attached(
        follower.tail.paths.workspace_id.clone(),
        "room",
        &AgentKind::new_unchecked("claude"),
        crate::store::event::AgentAttachPayload {
            epoch: Some(epoch),
            login: None,
            record: None,
            tier: None,
            middleware: None,
            labels: Default::default(),
            mode: None,
            effective_isolation: None,
            agent_id: AgentSessionId::from("s1"),
            isolation: None,
            launch_id: Some(AgentSessionId::from("launch_a")),
            pane_id: crate::ids::PaneId::parse("tmux:%2").unwrap(),
            pane_pid: None,
            runtime_owner: crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                "s1",
                9,
                Some("start-9".into()),
            ),
        },
    )
}

#[test]
fn a_replaced_process_late_interrupt_is_not_followed_from_the_log_or_the_seed() {
    let interrupt = || LifecycleSignal::TurnInterrupted { turn_id: None };
    let (_dir, _store, paths) = fixture();
    let mut follower = EventFollower::open(paths.clone(), true).unwrap();
    let opening = vec![
        stamped(&follower, 0, LifecycleSignal::Registered),
        stamped(&follower, 0, LifecycleSignal::TurnStarted { turn_id: None }),
        resume_attach(&follower, 1),
    ];
    let followed = opening
        .iter()
        .filter_map(|event| follower.agents.fold(event));
    assert_eq!(followed.count(), 2);
    assert!(
        follower
            .agents
            .fold(&stamped(&follower, 0, interrupt()))
            .is_none(),
        "an interrupt of the process the resume replaced is stale"
    );
    let current = follower.agents.fold(&stamped(&follower, 1, interrupt()));
    assert!(
        current.is_some(),
        "the resumed process's own interrupt is followed"
    );

    for event in &opening {
        event_log::append(&paths.events_log, event).unwrap();
    }
    let mut seeded = EventFollower::open(paths, false).unwrap();
    assert!(
        seeded
            .agents
            .fold(&stamped(&seeded, 0, interrupt()))
            .is_none(),
        "the live seed carries the row's epoch"
    );
}

#[test]
fn subagent_adoption_clears_launch_and_epoch_so_old_launch_events_are_folded() {
    let (_dir, _store, paths) = fixture();
    let mut follower = EventFollower::open(paths.clone(), true).unwrap();
    let mut adopted = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("s1")),
        LifecycleSignal::Registered,
    );
    adopted.parent_agent_id = Some(AgentSessionId::from("parent-1"));
    let adoption = crate::store::event::EventEnvelope::agent_lifecycle(
        paths.workspace_id.clone(),
        "room",
        "claude",
        "SubagentAdopted",
        &adopted,
    );
    for event in [
        stamped(&follower, 0, LifecycleSignal::Registered),
        resume_attach(&follower, 1),
        adoption,
        stamped(&follower, 0, LifecycleSignal::TurnStarted { turn_id: None }),
    ] {
        event_log::append(&paths.events_log, &event).unwrap();
    }

    let batch = follower.poll().unwrap();
    assert_eq!(batch.events.len(), 3, "{:?}", batch.events);
    let FollowEvent::Lifecycle(last) = batch.events.last().unwrap() else {
        panic!("lifecycle")
    };
    assert_eq!(last.status, AgentStatus::Running);
    let key = (
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("s1"),
    );
    let state = &follower.agents.states[&key];
    assert_eq!(state.launch, None);
    assert_eq!(state.epoch, 0);
    assert_eq!(
        state.parent_agent_id,
        Some(AgentSessionId::from("parent-1"))
    );
}

#[test]
fn unterminated_rotated_archive_warns_launch_tail_only_and_delivers_prior_frames() {
    use std::io::Write as _;

    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    let mut follower = EventFollower::open(paths.clone(), false).unwrap();
    let mut tail = LaunchTail::from_cursor(paths.clone(), follower.tail.cursor);

    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    let rotated = store.rotate_event_log(1, None).unwrap();
    let event_log::RotationOutcome::Rotated { archive_path, .. } = rotated.rotation else {
        panic!("expected rotated archive");
    };
    let mut archive = fs::OpenOptions::new()
        .append(true)
        .open(&archive_path)
        .unwrap();
    archive.write_all(b"99 {\"partial\"").unwrap();
    append(
        &store,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );

    let mut tail_signals = Vec::new();
    let tail_warnings = tail
        .poll(|event| {
            if let EventKind::AgentLifecycle(payload) = event.kind() {
                tail_signals.push(payload.observation.signal);
            }
        })
        .unwrap();
    assert_eq!(
        tail_warnings,
        vec![format!(
            "lifecycle event-log archive tail could not be read: {}",
            archive_path.display()
        )]
    );
    assert_eq!(
        tail_signals,
        vec![
            LifecycleSignal::TurnStarted { turn_id: None },
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ]
    );

    let batch = follower.poll().unwrap();
    assert!(batch.warnings.is_empty(), "{:?}", batch.warnings);
    let statuses: Vec<_> = batch
        .events
        .iter()
        .map(|event| match event {
            FollowEvent::Lifecycle(event) => event.status,
            FollowEvent::Signal(_) => panic!("expected lifecycle event"),
        })
        .collect();
    assert_eq!(statuses, vec![AgentStatus::Running, AgentStatus::Success]);
}

#[test]
fn archive_deleted_during_and_before_read_is_handled_without_failing_poll() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    let follower = EventFollower::open(paths.clone(), false).unwrap();
    let mut tail = LaunchTail::from_cursor(paths, follower.tail.cursor);

    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    let event_log::RotationOutcome::Rotated {
        archive_path: first_archive,
        ..
    } = store.rotate_event_log(1, None).unwrap().rotation
    else {
        panic!("expected first archive");
    };
    append(
        &store,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let event_log::RotationOutcome::Rotated {
        archive_path: second_archive,
        ..
    } = store.rotate_event_log(1, None).unwrap().rotation
    else {
        panic!("expected second archive");
    };
    append(&store, LifecycleSignal::Ended);

    let mut removed = false;
    let mut signals = Vec::new();
    let warnings = tail
        .poll(|event| {
            if !removed {
                fs::remove_file(&first_archive).unwrap();
                fs::remove_file(&second_archive).unwrap();
                removed = true;
            }
            if let EventKind::AgentLifecycle(payload) = event.kind() {
                signals.push(payload.observation.signal);
            }
        })
        .unwrap();
    assert_eq!(
        warnings,
        vec![format!(
            "lifecycle event-log archive disappeared before it could be read: {}",
            second_archive.display()
        )]
    );
    assert_eq!(
        signals,
        vec![
            LifecycleSignal::TurnStarted { turn_id: None },
            LifecycleSignal::Ended,
        ]
    );
}

#[test]
fn rotation_during_archive_scan_drains_all_generations_without_duplication_or_loss() {
    let (_dir, store, paths) = fixture();
    append(&store, LifecycleSignal::Registered);
    let follower = EventFollower::open(paths.clone(), false).unwrap();
    let mut tail = LaunchTail::from_cursor(paths, follower.tail.cursor);

    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
    store.rotate_event_log(1, None).unwrap();
    append(
        &store,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );

    let mut rotated_mid_poll = false;
    let mut signals = Vec::new();
    let warnings_first = tail
        .poll(|event| {
            if !rotated_mid_poll {
                rotated_mid_poll = true;
                store.rotate_event_log(1, None).unwrap();
                append(&store, LifecycleSignal::Ended);
                append(&store, LifecycleSignal::Registered);
            }
            if let EventKind::AgentLifecycle(payload) = event.kind() {
                signals.push(payload.observation.signal);
            }
        })
        .unwrap();
    let warnings_second = tail
        .poll(|event| {
            if let EventKind::AgentLifecycle(payload) = event.kind() {
                signals.push(payload.observation.signal);
            }
        })
        .unwrap();
    assert!(warnings_first.is_empty(), "{warnings_first:?}");
    assert!(warnings_second.is_empty(), "{warnings_second:?}");
    assert_eq!(
        signals,
        vec![
            LifecycleSignal::TurnStarted { turn_id: None },
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            LifecycleSignal::Ended,
            LifecycleSignal::Registered,
        ]
    );
}

#[test]
fn rotation_before_active_read_retries_after_boundary_and_mid_record_regrowth() {
    let (_dir, store, paths) = fixture();
    let boundary_seed = crate::store::event::EventEnvelope::agent_lifecycle(
        paths.workspace_id.clone(),
        "room",
        "claude",
        "test",
        &crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from("session-1")),
            LifecycleSignal::Registered,
        ),
    );
    event_log::append(&paths.events_log, &boundary_seed).unwrap();
    let offset0 = event_log::log_len(&paths.events_log).unwrap();
    let mut tail = LaunchTail::from_cursor(
        paths.clone(),
        event_log::LogExtent {
            generation: 0,
            offset: offset0,
        },
    );

    let mut boundary_rotated = false;
    let mut boundary_signals = Vec::new();
    let warnings = tail
        .poll_with(
            |event| {
                if let EventKind::AgentLifecycle(payload) = event.kind() {
                    boundary_signals.push(payload.observation.signal);
                }
            },
            |_, _, _| None,
            || {
                if !boundary_rotated {
                    boundary_rotated = true;
                    append(&store, LifecycleSignal::TurnStarted { turn_id: None });
                    store.rotate_event_log(1, None).unwrap();
                    event_log::append(&paths.events_log, &boundary_seed).unwrap();
                    assert_eq!(event_log::log_len(&paths.events_log).unwrap(), offset0);
                    append(&store, LifecycleSignal::Ended);
                    assert!(
                        event_log::visit_from_offset(&paths.events_log, offset0, |_| {}).is_ok()
                    );
                }
            },
        )
        .unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        boundary_signals,
        vec![
            LifecycleSignal::TurnStarted { turn_id: None },
            LifecycleSignal::Registered,
            LifecycleSignal::Ended,
        ]
    );
    let mut extra = Vec::new();
    let second_warnings = tail.poll(|event| extra.push(event)).unwrap();
    assert!(second_warnings.is_empty(), "{second_warnings:?}");
    assert!(extra.is_empty());

    let (_dir2, store2, paths2) = fixture();
    append(&store2, LifecycleSignal::Registered);
    let offset_mid = event_log::log_len(&paths2.events_log).unwrap();
    let mut tail2 = LaunchTail::from_cursor(
        paths2.clone(),
        event_log::LogExtent {
            generation: 0,
            offset: offset_mid,
        },
    );
    let long_turn = "t".repeat(offset_mid as usize);
    let long_signal = LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: Some(long_turn),
    };
    let mut mid_rotated = false;
    let mut mid_signals = Vec::new();
    let mid_warnings = tail2
        .poll_with(
            |event| {
                if let EventKind::AgentLifecycle(payload) = event.kind() {
                    mid_signals.push(payload.observation.signal);
                }
            },
            |_, _, _| None,
            || {
                if !mid_rotated {
                    mid_rotated = true;
                    append(&store2, LifecycleSignal::TurnStarted { turn_id: None });
                    store2.rotate_event_log(1, None).unwrap();
                    append(&store2, long_signal.clone());
                    append(&store2, LifecycleSignal::Ended);
                    assert!(event_log::log_len(&paths2.events_log).unwrap() > offset_mid);
                    assert!(
                        event_log::visit_from_offset(&paths2.events_log, offset_mid, |_| {})
                            .unwrap_err()
                            .is_corruption()
                    );
                }
            },
        )
        .unwrap();
    assert!(mid_warnings.is_empty(), "{mid_warnings:?}");
    assert_eq!(
        mid_signals,
        vec![
            LifecycleSignal::TurnStarted { turn_id: None },
            long_signal,
            LifecycleSignal::Ended,
        ]
    );
    let mut extra2 = Vec::new();
    let mid_second_warnings = tail2.poll(|event| extra2.push(event)).unwrap();
    assert!(mid_second_warnings.is_empty(), "{mid_second_warnings:?}");
    assert!(extra2.is_empty());
}

#[test]
fn unwrapped_pane_late_end_after_swap_is_not_followed_from_log_or_seed() {
    let unstamped_on = |follower: &EventFollower, pane: &str, signal: LifecycleSignal| {
        let mut observation =
            crate::agents::AgentLifecycleObservation::new(Some(AgentSessionId::from("s1")), signal);
        observation.pane_id = Some(crate::ids::PaneId::parse(pane).unwrap());
        crate::store::event::EventEnvelope::agent_lifecycle(
            follower.tail.paths.workspace_id.clone(),
            "room",
            "claude",
            "test",
            &observation,
        )
    };
    let (_dir, _store, paths) = fixture();
    let mut follower = EventFollower::open(paths.clone(), true).unwrap();
    let opening = vec![
        unstamped_on(&follower, "tmux:%1", LifecycleSignal::Registered),
        resume_attach(&follower, 1),
    ];
    for event in &opening {
        let _ = follower.agents.fold(event);
    }
    assert!(
        follower
            .agents
            .fold(&unstamped_on(&follower, "tmux:%1", LifecycleSignal::Ended))
            .is_none(),
        "late unstamped end from replaced pane must be ignored"
    );
    assert!(
        follower
            .agents
            .fold(&unstamped_on(&follower, "tmux:%2", LifecycleSignal::Ended))
            .is_some(),
        "unstamped end from current swapped pane must still be followed"
    );

    for event in &opening {
        event_log::append(&paths.events_log, event).unwrap();
    }
    let mut seeded = EventFollower::open(paths, false).unwrap();
    assert!(
        seeded
            .agents
            .fold(&unstamped_on(&seeded, "tmux:%1", LifecycleSignal::Ended))
            .is_none(),
        "seeded follower must also ignore late unstamped end from replaced pane"
    );
}

#[test]
fn follower_allows_hand_resume_and_clears_pane_across_session_rebirth() {
    let unstamped_on = |follower: &EventFollower, pane: &str, signal: LifecycleSignal| {
        let mut observation =
            crate::agents::AgentLifecycleObservation::new(Some(AgentSessionId::from("s1")), signal);
        observation.pane_id = Some(crate::ids::PaneId::parse(pane).unwrap());
        crate::store::event::EventEnvelope::agent_lifecycle(
            follower.tail.paths.workspace_id.clone(),
            "room",
            "claude",
            "test",
            &observation,
        )
    };
    let (_dir, _store, paths) = fixture();
    let mut follower = EventFollower::open(paths.clone(), true).unwrap();
    for event in [
        unstamped_on(&follower, "tmux:%1", LifecycleSignal::Registered),
        resume_attach(&follower, 1),
    ] {
        let _ = follower.agents.fold(&event);
    }

    assert!(
        follower
            .agents
            .fold(&unstamped_on(
                &follower,
                "tmux:%3",
                LifecycleSignal::Registered,
            ))
            .is_some(),
        "hand resume Registered from another pane must be followed"
    );
    assert!(
        follower
            .agents
            .fold(&unstamped_on(&follower, "tmux:%2", LifecycleSignal::Ended))
            .is_none(),
        "late unstamped end from prior swapped pane must still be ignored after hand resume"
    );
    assert!(
        follower
            .agents
            .fold(&unstamped_on(
                &follower,
                "tmux:%4",
                LifecycleSignal::TurnStarted { turn_id: None },
            ))
            .is_some(),
        "lazy hand resume TurnStarted from another pane must be followed"
    );

    let rebirth =
        crate::store::event::EventEnvelope::session_rebirth(paths.workspace_id.clone(), "room");
    assert!(follower.agents.fold(&rebirth).is_none());
    assert!(
        follower
            .agents
            .fold(&unstamped_on(&follower, "tmux:%9", LifecycleSignal::Ended))
            .is_some(),
        "unstamped hook from a new pane after SessionRebirth must be followed"
    );
}
