use std::fs::{FileTimes, OpenOptions};
use std::time::SystemTime;

use super::*;
use crate::agents::AgentStatus;
use crate::agents::context::reading::{ContextFill, RetiredReadings};
use crate::agents::lifecycle::{LifecycleState, PingEdge, TurnPhase};
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentSessionId, MuxName, PaneId, WorkspaceId};
use crate::store::event::EventKind;
use crate::store::snapshot::{self, find_agent};

fn transition(kind: TransitionKind, compaction_closed: bool) -> Transition {
    Transition {
        next: LifecycleState {
            status: AgentStatus::Running,
            phase: TurnPhase::Reasoning,
            compacting: false,
        },
        kind,
        compaction_closed,
        waiting_cleared: false,
        opened_turn: false,
        ping: None,
    }
}

pub(super) fn test_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    (dir, store)
}

pub(super) fn observation(signal: LifecycleSignal) -> AgentLifecycleObservation {
    AgentLifecycleObservation::new(Some(AgentSessionId::from("sess-1")), signal)
}

#[test]
fn snapshot_replay_and_cacheless_fold_agree_on_the_transition() {
    let (_dir, store) = test_store();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let mut last_stamp = None;
    for (index, (signal, snapshot, status, opened, cleared)) in [
        (
            LifecycleSignal::TurnStarted { turn_id: None },
            true,
            AgentStatus::Running,
            true,
            false,
        ),
        (
            LifecycleSignal::TurnStarted { turn_id: None },
            true,
            AgentStatus::Running,
            false,
            false,
        ),
        (
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: lifecycle::AskKind::Permission,
                ask_id: None,
                detail: None,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            false,
            AgentStatus::Waiting,
            false,
            false,
        ),
        (
            LifecycleSignal::TurnStarted { turn_id: None },
            true,
            AgentStatus::Running,
            false,
            true,
        ),
        (
            LifecycleSignal::Registered,
            true,
            AgentStatus::Idle,
            false,
            false,
        ),
        (
            LifecycleSignal::Ended,
            false,
            AgentStatus::Idle,
            false,
            false,
        ),
        (
            LifecycleSignal::Registered,
            true,
            AgentStatus::Idle,
            false,
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut observation = observation(signal);
        observation.state_snapshot = snapshot.then_some(true);
        observation.on_screen = snapshot.then_some(true);
        observation.pane_id = Some(PaneId::parse("tmux:%1").unwrap());
        observation.agent_pid = Some(std::process::id());
        let at = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(index as i64);
        let receipt = store
            .for_hook_ingress(EventId::new(), at)
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("opencode"),
                event_name: "fixture",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
        let events = store.read_events().unwrap();
        let replay = store
            .recover_hook_lifecycle(events.last().unwrap())
            .unwrap()
            .unwrap();
        let transition = receipt.transition.unwrap();
        let replay = replay.transition.unwrap();
        assert_eq!(
            (
                transition.next,
                transition.opened_turn,
                transition.waiting_cleared
            ),
            (replay.next, replay.opened_turn, replay.waiting_cleared)
        );
        std::fs::remove_file(store.paths().rollup_cache().unwrap()).ok();
        let cold = Store::open(store.paths().clone(), store.runtime_paths().clone()).unwrap();
        let rows = cold.runtime_projection(crate::RuntimeScope::Audit).unwrap();
        let row = &rows.agents[0];
        actual.push((
            transition.next.status,
            transition.opened_turn,
            transition.waiting_cleared,
            row.status,
            row.ended_at.is_some(),
            row.on_screen_at,
        ));
        if snapshot {
            last_stamp = Some(at);
        }
        expected.push((status, opened, cleared, status, index == 5, last_stamp));
    }
    assert_eq!(actual, expected);
}

#[test]
fn hook_transaction_hides_all_events_until_the_batch_commits() {
    let (_dir, store) = test_store();
    let scoped = store.for_hook_ingress(EventId::new(), jiff::Timestamp::now());
    scoped
        .with_hook_transaction::<_, crate::store::StoreErr>(|scoped| {
            for signal in [
                LifecycleSignal::Registered,
                LifecycleSignal::TurnStarted { turn_id: None },
            ] {
                scoped.append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name: "fixture",
                    observation: &observation(signal),
                    spawned_subagents: &[],
                })?;
                assert!(
                    store.read_events()?.is_empty(),
                    "a reader must not see a partial hook batch"
                );
                assert_eq!(
                    scoped.snapshot_cached()?.agents.len(),
                    1,
                    "the transaction must read its staged lifecycle"
                );
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(store.read_events().unwrap().len(), 2);
    assert_eq!(
        store.snapshot_cached().unwrap().agents[0].status,
        AgentStatus::Running
    );
}

#[test]
fn hook_transaction_error_leaves_none_of_the_frames_events() {
    let (_dir, store) = test_store();
    let scoped = store.for_hook_ingress(EventId::new(), jiff::Timestamp::now());
    let result = scoped.with_hook_transaction::<(), crate::store::StoreErr>(|scoped| {
        scoped.append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "fixture",
            observation: &observation(LifecycleSignal::Registered),
            spawned_subagents: &[],
        })?;
        Err(crate::store::StoreErr::Io {
            path: scoped.paths().events_log.clone(),
            source: std::io::Error::other("second observation failed"),
        })
    });
    assert!(result.is_err());
    assert!(
        store.read_events().unwrap().is_empty(),
        "failure must not commit just the first observation"
    );
}

#[test]
fn hook_transaction_stages_queue_rebind_until_commit() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("claude");
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &observation(LifecycleSignal::Registered),
            spawned_subagents: &[],
        })
        .unwrap();
    let predecessor = store.snapshot().unwrap().agents[0].clone();
    let queued = crate::store::message::MessageRecord::new(
        store.paths().workspace_id.clone(),
        &predecessor,
        "stay on predecessor until commit".to_owned(),
        crate::store::message::DeliveryGate::Any,
    );
    store.queue_message(&queued, "rimz-test").unwrap();
    let events_before = store.read_events().unwrap().len();

    let compaction = |from: &str, to: &str| {
        let mut obs = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(to)),
            LifecycleSignal::CompactionEnded {
                auto: Some(true),
                failed: false,
                echo: false,
            },
        );
        obs.compacted_from = Some(AgentSessionId::from(from));
        obs
    };

    let aborted = store
        .for_hook_ingress(EventId::new(), jiff::Timestamp::now())
        .with_hook_transaction::<(), crate::store::StoreErr>(|scoped| {
            scoped.append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name: "SessionStart",
                observation: &compaction("sess-1", "sess-2"),
                spawned_subagents: &[],
            })?;
            assert_eq!(
                store.list_messages()?[0].agent_id,
                "sess-1",
                "a reader must not see a partial queue rebind before commit"
            );
            assert_eq!(
                scoped.list_messages()?[0].agent_id,
                "sess-2",
                "the transaction must read its staged queue rebind"
            );
            Err(crate::store::StoreErr::Io {
                path: scoped.paths().events_log.clone(),
                source: std::io::Error::other("later step in hook frame failed"),
            })
        });
    assert!(aborted.is_err());
    assert_eq!(
        store.list_messages().unwrap()[0].agent_id,
        "sess-1",
        "failure must not leave a queue rebind on disk"
    );
    assert_eq!(
        store.read_events().unwrap().len(),
        events_before,
        "failure must leave no staged events"
    );

    store
        .for_hook_ingress(EventId::new(), jiff::Timestamp::now())
        .with_hook_transaction::<_, crate::store::StoreErr>(|scoped| {
            for (from, to) in [("sess-1", "sess-2"), ("sess-2", "sess-3")] {
                scoped.append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: kind.clone(),
                    event_name: "SessionStart",
                    observation: &compaction(from, to),
                    spawned_subagents: &[],
                })?;
                assert_eq!(store.list_messages()?[0].agent_id, "sess-1");
                assert_eq!(scoped.list_messages()?[0].agent_id, to);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(store.list_messages().unwrap()[0].agent_id, "sess-3");
    let events = store.read_events().unwrap();
    let methods: Vec<&str> = events[events_before..]
        .iter()
        .map(|event| event.method.as_str())
        .collect();
    assert_eq!(
        methods,
        vec![
            "message.edited",
            "agent.lifecycle",
            "message.edited",
            "agent.lifecycle",
        ]
    );
}

#[test]
fn staged_hook_events_count_toward_rotation() {
    let (_dir, store) = test_store();
    store
        .for_hook_ingress(EventId::new(), jiff::Timestamp::now())
        .with_hook_transaction::<_, crate::store::StoreErr>(|scoped| {
            let receipt = scoped.append_agent_lifecycle_with_threshold(
                AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name: "SessionStart",
                    observation: &observation(LifecycleSignal::Registered),
                    spawned_subagents: &[],
                },
                1,
            )?;
            assert!(
                receipt.rotation_due,
                "staging must not delay a crossed rotation threshold until another hook"
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn hook_replay_metadata_does_not_repeat_the_event_payload() {
    let mut recorded = Vec::new();
    for (name, signal) in [
        (
            "Stop",
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
        (
            "PostToolUse",
            LifecycleSignal::ToolUsed {
                effect: ToolEffect::Editing,
                name: Some("Edit".into()),
                native_key: None,
                turn_id: None,
            },
        ),
    ] {
        let (_dir, store) = test_store();
        let append = |store: &Store, name, signal| {
            let mut observation = observation(signal);
            observation.agent_name = Some("scout".into());
            observation.worktree_path = Some("/project".into());
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name: name,
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap()
        };
        append(&store, "SessionStart", LifecycleSignal::Registered);
        append(
            &store,
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        let scoped =
            store.for_hook_ingress(EventId::new(), "2026-06-01T12:00:00Z".parse().unwrap());
        let receipt = append(&scoped, name, signal);
        let envelope = store.read_events().unwrap().pop().unwrap();
        let with_replay = crate::store::event_log::encode_batch(std::slice::from_ref(&envelope))
            .unwrap()
            .len();
        let mut payload: serde_json::Value = serde_json::from_str(envelope.params.get()).unwrap();
        payload.as_object_mut().unwrap().remove("replay");
        let mut without = envelope.clone();
        without.params = serde_json::value::to_raw_value(&payload).unwrap();
        let without_replay = crate::store::event_log::encode_batch(&[without])
            .unwrap()
            .len();
        recorded.push((
            name,
            envelope,
            receipt,
            with_replay,
            without_replay,
            store,
            _dir,
        ));
    }
    for (name, envelope, receipt, with_replay, without_replay, store, _dir) in recorded {
        assert_eq!(
            store
                .recover_hook_lifecycle(&envelope)
                .unwrap()
                .unwrap()
                .events,
            receipt.events,
            "{name}: with replay {with_replay} bytes, without replay {without_replay} bytes"
        );
        assert!(
            with_replay * 100 <= without_replay * 125,
            "{name}: replay grew the frame from {without_replay} to {with_replay} bytes"
        );
        let payload: serde_json::Value = serde_json::from_str(envelope.params.get()).unwrap();
        assert!(
            payload["replay"].get("event").is_none(),
            "{name}: replay must not duplicate the envelope's lifecycle event"
        );
    }
}

#[test]
fn hook_recovery_preserves_the_keepalive_ping_transition() {
    let (_dir, store) = test_store();
    let append = |store: &Store, observation: &AgentLifecycleObservation| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "fixture",
                observation,
                spawned_subagents: &[],
            })
            .unwrap()
    };
    append(&store, &observation(LifecycleSignal::Registered));
    let scoped = store.for_hook_ingress(EventId::new(), jiff::Timestamp::now());
    let mut prompt = observation(LifecycleSignal::TurnStarted { turn_id: None });
    prompt.prompt = crate::agents::SanitizedPrompt::new(Some(
        "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.",
    ));
    append(&scoped, &prompt);
    let original = append(
        &scoped,
        &observation(LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }),
    );
    let envelope = store.read_events().unwrap().pop().unwrap();
    let recovered = store.recover_hook_lifecycle(&envelope).unwrap().unwrap();
    assert_eq!(
        recovered.transition.map(|transition| transition.ping),
        Some(Some(PingEdge::Close)),
        "replay must not treat a ping close as real work"
    );
    assert_eq!(
        recovered.events, original.events,
        "reactors must get the recorded lifecycle classification"
    );
}

#[test]
fn lifecycle_append_gate_keeps_durable_truth_for_progress_signals() {
    let proof = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    };
    let mutating = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Mutating,
        name: None,
        native_key: None,
        turn_id: None,
    };
    let named = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: Some("Read".to_owned()),
        native_key: None,
        turn_id: None,
    };

    assert!(append_lifecycle_event(&mutating, None, false));
    assert!(append_lifecycle_event(&named, None, false));
    assert!(!append_lifecycle_event(&proof, None, false));
    assert!(append_lifecycle_event(&proof, None, true));
    assert!(!append_lifecycle_event(
        &proof,
        Some(transition(TransitionKind::Normal, false)),
        false,
    ));
    assert!(append_lifecycle_event(
        &proof,
        Some(transition(
            TransitionKind::Reconciled {
                from: AgentStatus::Idle,
                reason: "tool used outside a running turn",
            },
            false,
        )),
        false,
    ));
    assert!(append_lifecycle_event(
        &proof,
        Some(transition(TransitionKind::Normal, true)),
        false,
    ));
    let mut clears_waiting = transition(TransitionKind::Normal, false);
    clears_waiting.waiting_cleared = true;
    assert!(append_lifecycle_event(&proof, Some(clears_waiting), false));
}

#[test]
fn pre_tool_use_with_a_script_report_reaches_the_fold_and_a_plain_one_stays_dropped() {
    let (_dir, store) = test_store();
    let append = |observation: &AgentLifecycleObservation, event_name: &str| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name,
                observation,
                spawned_subagents: &[],
            })
            .expect("append lifecycle event")
    };
    append(
        &observation(LifecycleSignal::TurnStarted { turn_id: None }),
        "UserPromptSubmit",
    );
    let proof = observation(LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    });
    assert_eq!(append(&proof, "PreToolUse").primary_event_id, None);

    let mut starts_script = proof;
    starts_script.background_scripts = Some(crate::agents::BackgroundScriptReport::Started {
        script: crate::agents::BackgroundScript {
            id: "toolu_script".to_owned(),
            description: Some("Run the suite".to_owned()),
            started_at: jiff::Timestamp::now(),
            held_by: None,
        },
    });
    assert!(
        append(&starts_script, "PreToolUse")
            .primary_event_id
            .is_some()
    );

    let agents = snapshot::catch_up_rollup(store.paths())
        .expect("rollup")
        .agents
        .to_vec();
    let agent =
        find_agent(&agents, "claude", &AgentSessionId::from("sess-1")).expect("folded agent");
    assert_eq!(agent.background_scripts.len(), 1);
    assert_eq!(agent.background_scripts[0].id, "toolu_script");
    assert_eq!(agent.background_scripts[0].held_by, None);

    let mut script_asks = observation(LifecycleSignal::AwaitingInput {
        kind: crate::agents::AskKind::Question,
        ask_id: Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap()),
        detail: Some("Ship it?".to_owned()),
        extra_questions: 0,
        native_key: Some("repl_e3d5".to_owned()),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    script_asks.script_ask = true;
    append(&script_asks, "PreToolUse");
    let agents = snapshot::catch_up_rollup(store.paths())
        .expect("rollup")
        .agents
        .to_vec();
    let agent =
        find_agent(&agents, "claude", &AgentSessionId::from("sess-1")).expect("folded agent");
    assert_eq!(
        agent.background_scripts[0].held_by.as_deref(),
        Some("repl_e3d5"),
        "{agent:#?}"
    );
}

#[test]
fn observed_tool_with_a_shell_report_reaches_the_fold() {
    let (_dir, store) = test_store();
    let append = |kind: &str, observation: &AgentLifecycleObservation, event_name: &str| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked(kind),
                event_name,
                observation,
                spawned_subagents: &[],
            })
            .expect("append lifecycle event")
    };
    let at = jiff::Timestamp::from_second(1_000).unwrap();
    append(
        "antigravity",
        &observation(LifecycleSignal::TurnStarted { turn_id: None }),
        "PreInvocation",
    );
    let mut parked = observation(LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: true,
        turn_id: None,
    });
    parked.background_shells = Some(crate::agents::BackgroundShellReport::Snapshot {
        shells: vec![
            crate::agents::BackgroundShell {
                id: "sess-1/task-2".to_owned(),
                command: Some("sleep 240".to_owned()),
                description: None,
                started_at: at,
            },
            crate::agents::BackgroundShell {
                id: "sess-1/task-4".to_owned(),
                command: Some("sleep 900".to_owned()),
                description: None,
                started_at: at,
            },
        ],
    });
    assert!(
        append("antigravity", &parked, "Stop")
            .primary_event_id
            .is_some()
    );

    let mut unnamed_finish = observation(LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    });
    unnamed_finish.background_shells = Some(crate::agents::BackgroundShellReport::Finished {
        ids: vec!["sess-1/task-2".to_owned()],
    });
    assert!(
        append("antigravity", &unnamed_finish, "PostToolUse:observed")
            .primary_event_id
            .is_some(),
        "unnamed observed tool with a background_shells report must append"
    );

    let mut kill = observation(LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: Some("manage_task".to_owned()),
        native_key: None,
        turn_id: None,
    });
    kill.background_shells = Some(crate::agents::BackgroundShellReport::Finished {
        ids: vec!["sess-1/task-4".to_owned()],
    });
    assert!(
        append("antigravity", &kill, "PostToolUse:observed")
            .primary_event_id
            .is_some()
    );

    let agents = snapshot::catch_up_rollup(store.paths())
        .expect("rollup")
        .agents
        .to_vec();
    let agent =
        find_agent(&agents, "antigravity", &AgentSessionId::from("sess-1")).expect("folded agent");
    assert!(
        agent.background_shells.is_empty(),
        "both shell Finished reports must fold into the agent row: {:?}",
        agent.background_shells
    );
}

#[test]
fn lifecycle_receipt_carries_appended_event_and_suppressed_diagnostics() {
    let (_dir, store) = test_store();
    let started = observation(LifecycleSignal::TurnStarted { turn_id: None });
    let appended = store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "UserPromptSubmit",
            observation: &started,
            spawned_subagents: &[],
        })
        .expect("append lifecycle event");
    assert_eq!(
        appended.primary_event_id.as_ref(),
        Some(&appended.events[0].event_id)
    );
    assert_eq!(appended.events.len(), 1);
    assert_eq!(
        appended.events[0].signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );

    let proof = observation(LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    });
    let before = std::fs::metadata(&store.paths().events_log)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let suppressed = store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "PreToolUse",
            observation: &proof,
            spawned_subagents: &[],
        })
        .expect("suppress proof-only event");
    assert!(suppressed.primary_event_id.is_none());
    assert!(suppressed.events.is_empty());
    assert_eq!(suppressed.prior_status, Some(AgentStatus::Running));
    assert!(suppressed.transition.is_some());
    assert_eq!(
        std::fs::metadata(&store.paths().events_log)
            .map(|meta| meta.len())
            .unwrap_or(0),
        before
    );
    assert!(!store.paths().cache_dir.join(AUTO_ROTATE_STAMP).exists());
    let events = store.read_events().expect("read events");
    assert_eq!(events.len(), 1);
    let EventKind::AgentLifecycle(payload) = events[0].kind() else {
        panic!("agent lifecycle event")
    };
    assert_eq!(payload.event_name.as_deref(), Some("UserPromptSubmit"));
    assert_eq!(appended.events[0].event_id, events[0].event_id);
    assert_eq!(appended.events[0].at, events[0].timestamp);
}

#[test]
fn side_conversation_receipts_append_only_the_registration() {
    let (_dir, store) = test_store();
    let append = |event_name, observation: &AgentLifecycleObservation, threshold| {
        store
            .append_agent_lifecycle_with_threshold(
                AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("codex"),
                    event_name,
                    observation,
                    spawned_subagents: &[],
                },
                threshold,
            )
            .expect("append lifecycle")
    };
    let in_root_process = |mut observation: AgentLifecycleObservation| {
        observation.pane_id = Some(PaneId::parse("tmux:%1").unwrap());
        observation.agent_pid = Some(std::process::id());
        observation
    };
    let mut root = in_root_process(observation(LifecycleSignal::Registered));
    assert!(
        append("SessionStart", &root, u64::MAX)
            .side_conversation
            .is_none()
    );
    root.signal = LifecycleSignal::TurnStarted { turn_id: None };
    append("UserPromptSubmit", &root, u64::MAX);
    let agents = || {
        snapshot::catch_up_rollup(store.paths())
            .expect("rollup")
            .agents
            .to_vec()
    };
    let before = agents();
    assert_eq!(before.len(), 1);
    let mut side = in_root_process(AgentLifecycleObservation::new(
        Some(AgentSessionId::from("side")),
        LifecycleSignal::Registered,
    ));
    side.origin = Some(SessionOrigin::SideConversation);
    let receipt = append("SessionStart", &side, 0);
    assert_eq!(
        receipt.side_conversation,
        Some(SideConversation {
            host: Some(AgentSessionId::from("sess-1")),
            host_running: true,
        })
    );
    assert!(receipt.primary_event_id.is_some());
    assert!(receipt.events.is_empty());
    assert!(receipt.prior_status.is_none());
    assert!(receipt.transition.is_none());
    assert!(!receipt.waiting_cleared);
    assert!(receipt.rotation_due);
    assert_eq!(store.read_events().unwrap().len(), 3);

    side.origin = None;
    side.signal = LifecycleSignal::TurnStarted { turn_id: None };
    let receipt = append("UserPromptSubmit", &side, 0);
    assert_eq!(
        receipt,
        AgentLifecycleReceipt {
            prior_status: None,
            transition: None,
            waiting_cleared: false,
            cleared_ask_id: None,
            primary_event_id: None,
            events: Vec::new(),
            rotation_due: false,
            stale: false,
            replaced: false,
            fenced: false,
            side_conversation: Some(SideConversation {
                host: Some(AgentSessionId::from("sess-1")),
                host_running: true,
            }),
        }
    );
    assert_eq!(store.read_events().unwrap().len(), 3);
    assert_eq!(agents(), before);
}

#[test]
fn side_conversation_host_is_the_pane_card_owner_at_each_hook() {
    let (_dir, store) = test_store();
    let append = |event_name, observation: &AgentLifecycleObservation| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("codex"),
                event_name,
                observation,
                spawned_subagents: &[],
            })
            .expect("append lifecycle")
    };
    let in_pane = |id: &str, pid: u32, origin| {
        let mut observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::Registered,
        );
        observation.pane_id = Some(PaneId::parse("tmux:%1").unwrap());
        observation.agent_pid = Some(pid);
        observation.origin = Some(origin);
        observation
    };
    let pid = std::process::id();
    append(
        "SessionStart",
        &in_pane("primary", pid, SessionOrigin::Fresh),
    );
    std::thread::sleep(Duration::from_millis(5));
    append(
        "SessionStart",
        &in_pane("cleared", pid, SessionOrigin::Fresh),
    );
    let rotated = store
        .rotate_event_log(0, None)
        .expect("rotate the event log");
    assert!(rotated.rotation.is_rotated());
    assert_eq!(rotated.carryover_agents, 2);
    let host = |observation: &AgentLifecycleObservation, event_name| {
        append(event_name, observation)
            .side_conversation
            .expect("side receipt")
            .host
    };

    let mut side = in_pane("side", pid, SessionOrigin::SideConversation);
    assert_eq!(
        host(&side, "SessionStart"),
        Some(AgentSessionId::from("cleared")),
        "the carried-over post-/clear root owns the card"
    );
    side.origin = None;
    side.signal = LifecycleSignal::TurnStarted { turn_id: None };
    assert_eq!(
        host(&side, "UserPromptSubmit"),
        Some(AgentSessionId::from("cleared"))
    );
    side.agent_pid = Some(pid.wrapping_add(1));
    assert_eq!(host(&side, "Stop"), None, "another process hosts nothing");
}

#[test]
fn a_fork_on_a_resumed_cards_instance_ends_only_that_card() {
    let kind = AgentKind::new_unchecked("codex");
    let provider = std::process::id();
    let append = |store: &Store, id: &str, signal, pid: u32, parent: Option<&str>| {
        let mut observation =
            AgentLifecycleObservation::new(Some(AgentSessionId::from(id)), signal);
        observation.pane_id = Some(PaneId::parse("tmux:%1").unwrap());
        observation.runtime_owner = Some(crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            id,
            pid,
            None,
        ));
        observation.parent_agent_id = parent.map(AgentSessionId::from);
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name: "SessionStart",
                observation: &observation,
                spawned_subagents: &[],
            })
            .expect("append lifecycle");
    };
    let ended = |store: &Store, id: &str| {
        store
            .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
            .expect("audit")
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == id)
            .unwrap_or_else(|| panic!("{id} has a row"))
            .ended_at
            .is_some()
    };
    let attach = |store: &Store, pid: u32| {
        store
            .attach_agent_pane(
                &kind,
                &AgentSessionId::from("old"),
                None,
                &crate::ids::LoginName::default(),
                "rimz-test",
                &PaneId::parse("tmux:%1").unwrap(),
                crate::pane::RuntimeOwner::new(
                    crate::pane::RuntimeOwnerKind::Agent,
                    "old",
                    pid,
                    None,
                ),
                None,
                None,
                None,
            )
            .expect("attach resumed card");
    };
    let resumed = |owner: u32| {
        let (dir, store) = test_store();
        append(&store, "old", LifecycleSignal::Registered, provider, None);
        append(&store, "old", LifecycleSignal::Ended, provider, None);
        attach(&store, owner);
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                store.paths().workspace_id.clone(),
                "rimz-test",
                kind.as_str(),
                "rimz.agent-resumed",
                &AgentLifecycleObservation::new(
                    Some(AgentSessionId::from("old")),
                    LifecycleSignal::Registered,
                ),
            ))
            .expect("resume stamp");
        assert!(!ended(&store, "old"), "the resume stamp revives the card");
        (dir, store)
    };

    let (_dir, store) = resumed(provider);
    append(&store, "old", LifecycleSignal::Registered, provider, None);
    assert!(!ended(&store, "old"), "an in-place resume keeps its card");

    let (_dir, store) = resumed(provider);
    append(
        &store,
        "elsewhere",
        LifecycleSignal::Registered,
        provider.wrapping_add(1),
        None,
    );
    assert!(
        !ended(&store, "old"),
        "another process behind the same pane id is another instance"
    );
    append(
        &store,
        "child",
        LifecycleSignal::Registered,
        provider,
        Some("old"),
    );
    assert!(!ended(&store, "old"), "a child of the card is no fork");
    let before_fork = store.read_events().unwrap().len();
    append(
        &store,
        "forked",
        LifecycleSignal::Registered,
        provider,
        None,
    );
    let fork_events: Vec<_> = store
        .read_events()
        .unwrap()
        .into_iter()
        .skip(before_fork)
        .map(|event| match event.kind() {
            EventKind::AgentLifecycle(payload) => (
                event.method,
                payload.event_name,
                payload
                    .observation
                    .agent_id
                    .map(|id| id.as_str().to_owned()),
            ),
            _ => (event.method, None, None),
        })
        .collect();
    assert_eq!(
        fork_events,
        vec![
            (
                "agent.lifecycle".to_owned(),
                Some("SessionStart".to_owned()),
                Some("forked".to_owned()),
            ),
            (
                "agent.lifecycle".to_owned(),
                Some("ReapedSuperseded".to_owned()),
                Some("old".to_owned()),
            ),
        ]
    );
    assert!(
        ended(&store, "old"),
        "the provider forked: the stamped card ends"
    );
    assert!(!ended(&store, "forked"));
    assert!(!ended(&store, "elsewhere"));

    let wrapper = provider.wrapping_add(2);
    let (_dir, store) = resumed(wrapper);
    append(
        &store,
        "elsewhere",
        LifecycleSignal::Registered,
        provider.wrapping_add(1),
        None,
    );
    append(
        &store,
        "child",
        LifecycleSignal::Registered,
        provider,
        Some("old"),
    );
    attach(&store, provider);
    assert!(
        !ended(&store, "old"),
        "neither another instance nor a child supersedes the card at attach"
    );
    let (_dir, store) = resumed(wrapper);
    append(&store, "old", LifecycleSignal::Registered, provider, None);
    append(
        &store,
        "forked",
        LifecycleSignal::Registered,
        provider,
        None,
    );
    attach(&store, provider);
    assert!(
        !ended(&store, "old"),
        "a card its provider answered is no longer a pending revival"
    );
    let (_dir, store) = resumed(wrapper);
    append(
        &store,
        "forked",
        LifecycleSignal::Registered,
        provider,
        None,
    );
    assert!(
        !ended(&store, "old"),
        "the card still names the wrapper's process"
    );
    let before_attach = store.read_events().unwrap().len();
    attach(&store, provider);
    let attach_events: Vec<_> = store
        .read_events()
        .unwrap()
        .into_iter()
        .skip(before_attach)
        .map(|event| match event.kind() {
            EventKind::AgentAttach(payload) => (
                event.method,
                None,
                Some(payload.agent_id.as_str().to_owned()),
            ),
            EventKind::AgentLifecycle(payload) => (
                event.method,
                payload.event_name,
                payload
                    .observation
                    .agent_id
                    .map(|id| id.as_str().to_owned()),
            ),
            _ => (event.method, None, None),
        })
        .collect();
    assert_eq!(
        attach_events,
        vec![
            ("agent.attached".to_owned(), None, Some("old".to_owned())),
            (
                "agent.lifecycle".to_owned(),
                Some("ReapedSuperseded".to_owned()),
                Some("old".to_owned()),
            ),
        ]
    );
    assert!(
        ended(&store, "old"),
        "attaching the forked provider's process ends the card"
    );
    assert!(!ended(&store, "forked"));
}

#[test]
fn a_closed_turns_unnamed_tool_proof_is_ignored_without_an_append() {
    let (_dir, store) = test_store();
    let append = |signal| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("codex"),
                event_name: "fixture",
                observation: &observation(signal),
                spawned_subagents: &[],
            })
            .unwrap()
    };
    append(LifecycleSignal::TurnStarted { turn_id: None });
    append(LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: Some("closed".into()),
    });
    let before = store.read_events().unwrap().len();
    let receipt = append(LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: Some("closed".into()),
    });
    assert!(matches!(
        receipt.transition.unwrap().kind,
        TransitionKind::Ignored { .. }
    ));
    assert_eq!(receipt.primary_event_id, None);
    assert_eq!(store.read_events().unwrap().len(), before);
    assert_eq!(
        store.snapshot().unwrap().agents[0].status,
        AgentStatus::Success
    );
}

#[test]
fn late_turn_reports_leave_the_started_turn_on_ingest_and_replay() {
    let (_dir, store) = test_store();
    let append = |event_name, signal| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("grok"),
                event_name,
                observation: &observation(signal),
                spawned_subagents: &[],
            })
            .expect("append lifecycle event")
    };
    let turn_id = |id: &str| Some(id.to_owned());
    let dropped = |receipt: &AgentLifecycleReceipt| {
        receipt
            .transition
            .is_some_and(|transition| matches!(transition.kind, TransitionKind::Ignored { .. }))
    };
    append(
        "UserPromptSubmit",
        LifecycleSignal::TurnStarted {
            turn_id: turn_id("prompt-1"),
        },
    );
    append(
        "UserPromptSubmit",
        LifecycleSignal::TurnStarted {
            turn_id: turn_id("prompt-2"),
        },
    );

    let late = append(
        "StopCancelled",
        LifecycleSignal::TurnInterrupted {
            turn_id: turn_id("prompt-1"),
        },
    );
    assert!(dropped(&late), "{late:?}");
    let agent = &store.snapshot().unwrap().agents[0];
    assert_eq!(agent.status, AgentStatus::Running);
    assert_eq!(agent.started_turn_id.as_deref(), Some("prompt-2"));

    let completed = LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: turn_id("prompt-2"),
    };
    assert!(!dropped(&append("Stop", completed)));
    let killed_stop_hook = append(
        "StopCancelled",
        LifecycleSignal::TurnInterrupted {
            turn_id: turn_id("prompt-2"),
        },
    );
    assert!(dropped(&killed_stop_hook), "{killed_stop_hook:?}");
    assert_eq!(
        store.snapshot().unwrap().agents[0].status,
        AgentStatus::Success
    );

    append(
        "PostToolUse",
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
    );
    let unseen_turn = LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: turn_id("prompt-3"),
    };
    assert!(!dropped(&append("Stop", unseen_turn)));
    assert_eq!(
        store.snapshot().unwrap().agents[0].status,
        AgentStatus::Success
    );
}

#[test]
fn read_only_tool_uses_latest_durable_waiting_state() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("claude");
    for (event_name, signal) in [
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        (
            "PermissionRequest",
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                ask_id: None,
                kind: crate::agents::AskKind::Permission,
                detail: None,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
        ),
    ] {
        let observation = observation(signal);
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name,
                observation: &observation,
                spawned_subagents: &[],
            })
            .expect("seed lifecycle state");
    }

    let proof = observation(LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    });
    let receipt = store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind,
            event_name: "PostToolUse",
            observation: &proof,
            spawned_subagents: &[],
        })
        .expect("record waiting-clearing proof");

    assert_eq!(receipt.prior_status, Some(AgentStatus::Waiting));
    assert!(receipt.waiting_cleared);
    assert!(receipt.primary_event_id.is_some());
    assert_eq!(
        store.snapshot_cached().unwrap().agents[0].status,
        AgentStatus::Running
    );
}

#[test]
fn observed_child_adoption_is_guarded_flattened_and_ordered() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("pi");
    let pane = PaneId::from_parts(MuxName::Tmux, "%1");
    let foreign_pane = PaneId::from_parts(MuxName::Tmux, "%2");
    let append = |event_name: &str, observation: &AgentLifecycleObservation| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name,
                observation,
                spawned_subagents: &[],
            })
            .expect("append lifecycle")
    };

    let mut root = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("root")),
        LifecycleSignal::Registered,
    );
    root.pane_id = Some(pane.clone());
    append("SessionStart", &root);
    let mut nested = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("nested")),
        LifecycleSignal::SubagentStarted,
    );
    nested.parent_agent_id = Some(AgentSessionId::from("root"));
    nested.task = Some("nested parent".to_owned());
    nested.pane_id = Some(pane.clone());
    append("SubagentStart", &nested);

    let mut child = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child")),
        LifecycleSignal::Registered,
    );
    child.pane_id = Some(pane.clone());
    append("SessionStart", &child);
    let mut observed = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child")),
        LifecycleSignal::SubagentStarted,
    );
    observed.parent_agent_id = Some(AgentSessionId::from("nested"));
    observed.task = Some("adopt me".to_owned());
    observed.pane_id = Some(pane.clone());
    let receipt = append("SubagentStart", &observed);
    assert_eq!(receipt.events.len(), 2);
    assert_eq!(receipt.events[0].prior_status, Some(AgentStatus::Idle));
    assert_eq!(receipt.events[1].prior_status, Some(AgentStatus::Running));
    assert_eq!(receipt.events[1].parent_agent_id.as_deref(), Some("root"));
    let events = store.read_events().unwrap();
    let appended = &events[events.len() - 2..];
    let names = appended
        .iter()
        .map(|event| match event.kind() {
            EventKind::AgentLifecycle(payload) => payload.event_name.unwrap_or_default(),
            _ => String::new(),
        })
        .collect::<Vec<_>>();
    assert_eq!(names, ["SubagentStart", "SubagentAdopted"]);
    for (event, envelope) in receipt.events.iter().zip(appended) {
        assert_eq!(event.event_id, envelope.event_id);
        assert_eq!(event.at, envelope.timestamp);
    }
    assert_eq!(
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|state| state.agent_id == "child")
            .and_then(|state| state.parent_agent_id.as_deref()),
        Some("root")
    );
    assert_eq!(append("SubagentStart", &observed).events.len(), 1);

    let mut foreign = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("foreign")),
        LifecycleSignal::Registered,
    );
    foreign.pane_id = Some(foreign_pane);
    append("SessionStart", &foreign);
    foreign.signal = LifecycleSignal::SubagentStarted;
    foreign.parent_agent_id = Some(AgentSessionId::from("nested"));
    foreign.task = Some("wrong pane".to_owned());
    foreign.pane_id = Some(pane);
    assert_eq!(append("SubagentStart", &foreign).events.len(), 1);
    assert_eq!(
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|state| state.agent_id == "foreign")
            .and_then(|state| state.parent_agent_id.as_ref()),
        None
    );
}

#[test]
fn ingress_keeps_the_launch_and_parent_stamp_after_the_room_switches() {
    use crate::store::writer::{
        AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin,
    };
    for by_name in [true, false] {
        let (dir, store) = test_store();
        let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
        let kind = AgentKind::new_unchecked("claude");
        let work: LoginName = "work".parse().unwrap();
        let batch = store
            .begin_agent_launch_batch(
                &[AgentLaunchRequest {
                    kind: kind.clone(),
                    login: LaunchLogin::Pinned(work.clone()),
                    agent_id: "launch_parent".into(),
                    name: AgentLaunchName::Explicit("parent".into()),
                    launch: Default::default(),
                    run_id: None,
                    prompt: None,
                }],
                AgentLaunchScope {
                    session_name: "rimz-test".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    description: None,
                },
            )
            .unwrap();
        let pane = PaneId::from_parts(MuxName::Tmux, "%7");
        store
            .bind_agent_launch(
                batch.single_identity().unwrap(),
                "rimz-test",
                dir.path(),
                &pane,
                None,
            )
            .unwrap();
        store
            .switch_room_login(&workspace, &kind, &"personal".parse().unwrap())
            .unwrap();
        let mut parent = AgentLifecycleObservation::new(
            Some("parent-session".into()),
            LifecycleSignal::Registered,
        );
        if by_name {
            parent.agent_name = Some("parent".into());
        } else {
            parent.pane_id = Some(pane);
        }
        let append = |observation: &AgentLifecycleObservation| {
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: kind.clone(),
                    event_name: "SessionStart",
                    observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        };
        append(&parent);
        let agents = store.snapshot_cached().unwrap().agents;
        assert_eq!(
            find_agent(&agents, &kind, &"parent-session".into())
                .unwrap()
                .login,
            Some(work.clone())
        );
        let mut child = AgentLifecycleObservation::new(
            Some("native-child".into()),
            LifecycleSignal::SubagentStarted,
        );
        child.parent_agent_id = Some("parent-session".into());
        append(&child);
        let agents = store.snapshot_cached().unwrap().agents;
        assert_eq!(
            find_agent(&agents, &kind, &"native-child".into())
                .unwrap()
                .login,
            Some(work)
        );
    }
}

#[test]
fn cross_kind_native_child_uses_its_own_room_default() {
    let mut parent = AgentState::stub("claude", "parent", AgentStatus::Running);
    parent.login = Some("work".parse().unwrap());
    let mut child = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child")),
        LifecycleSignal::SubagentStarted,
    );
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.launch.parent_agent_kind = Some(parent.kind.clone());
    let default = "personal".parse().unwrap();
    assert_eq!(
        ingress_login(
            &vec![parent].into(),
            &AgentKind::new_unchecked("codex"),
            &child,
            Some(&default)
        ),
        Some(default)
    );
}

#[test]
fn adoption_inherits_immediate_parent_before_flattening_cross_kind_lineage() {
    let root = AgentState::stub("codex", "root", AgentStatus::Running);
    let mut parent = AgentState::stub("claude", "parent", AgentStatus::Running);
    parent.login = Some("work".parse().unwrap());
    parent.parent_agent_id = Some(root.agent_id.clone());
    parent.parent_agent_kind = Some(root.kind.clone());
    let child =
        AgentLifecycleObservation::new(Some("child".into()), LifecycleSignal::SubagentStarted);
    let intent = AgentLifecycleIntent {
        session_name: "room",
        agent_kind: parent.kind.clone(),
        event_name: "SubagentStart",
        observation: &child,
        spawned_subagents: &[],
    };
    let workspace_id = WorkspaceId::from_project_root(std::path::Path::new("/repo"));
    let agents = vec![root, parent.clone()].into();
    let mut staging = LifecycleStaging::new(&workspace_id, &intent, &agents);
    staging.login = Some("personal".parse().unwrap());
    staging.append_adoption(
        &parent.agent_id,
        child.clone(),
        LifecycleSignal::SubagentStarted,
        None,
    );
    let EventKind::AgentLifecycle(payload) = staging.staged[0].envelope.kind() else {
        panic!("lifecycle")
    };
    assert_eq!(payload.observation.launch.login, parent.login);
}

#[test]
fn ingress_stamps_the_rooms_account_only_on_rows_it_creates() {
    if crate::store::writer::tests::account_test_home(
        "store::writer::lifecycle::tests::ingress_stamps_the_rooms_account_only_on_rows_it_creates",
    ) {
        return;
    }
    std::fs::write(crate::config::MachineConfig::config_path(), "[accounts.claude.work]\nhome = \"/srv/claude-work\"\n[accounts.codex.work]\nhome = \"/srv/codex-work\"\n[accounts.use]\ncodex = \"work\"\n").unwrap();
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace =
        crate::workspace::WorkspaceResolver::resolve(dir.path(), None).expect("workspace");
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let append = |kind: &str, id: &str, signal: LifecycleSignal| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked(kind),
                event_name: "SessionStart",
                observation: &AgentLifecycleObservation::new(
                    Some(AgentSessionId::from(id)),
                    signal,
                ),
                spawned_subagents: &[],
            })
            .expect("append lifecycle")
    };
    let login = |id: &str| {
        snapshot::catch_up_rollup(&paths)
            .expect("rollup")
            .agents
            .iter()
            .find(|state| state.agent_id == id)
            .map(|state| state.login.clone())
    };

    append("claude", "before", LifecycleSignal::Registered);
    let work = "work".parse::<LoginName>().expect("login name");
    store
        .pin_room_logins(
            &workspace,
            &crate::ids::RoomLogins::from([(AgentKind::new_unchecked("claude"), work.clone())]),
        )
        .expect("freeze accounts");
    append("claude", "before", LifecycleSignal::Registered);
    append("claude", "resumed", LifecycleSignal::Registered);
    append(
        "claude",
        "unseen",
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    append("codex", "other", LifecycleSignal::Registered);

    assert_eq!(login("before"), Some(None));
    assert_eq!(login("resumed"), Some(Some(work.clone())));
    assert_eq!(login("unseen"), Some(Some(work)));
    assert_eq!(login("other"), Some(Some("work".parse().unwrap())));
}

#[test]
fn spawned_child_reconciliation_closes_running_then_dedupes_by_metadata() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("copilot");
    let pane = PaneId::from_parts(MuxName::Tmux, "%1");
    let mut parent = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind.clone(),
            event_name: "TurnStart",
            observation: &parent,
            spawned_subagents: &[],
        })
        .unwrap();
    let mut child = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child")),
        LifecycleSignal::SubagentStarted,
    );
    child.parent_agent_id = Some(AgentSessionId::from("parent"));
    child.task = Some("child task".to_owned());
    child.launch.model = Some("old-model".to_owned());
    child.usage.run_total_tokens = Some(10);
    child.pane_id = Some(pane);
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind.clone(),
            event_name: "SubagentStart",
            observation: &child,
            spawned_subagents: &[],
        })
        .unwrap();

    parent.signal = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    };
    let spawned = |model: &str, total_tokens| SpawnedSubagent {
        child_agent_id: AgentSessionId::from("child"),
        agent_name: Some("child".to_owned()),
        role: Some("coder".to_owned()),
        prompt: Some("child task".to_owned()),
        model: Some(model.to_owned()),
        usage: crate::agents::AgentUsageSummary::default()
            .with_run_total_tokens(Some(total_tokens)),
        finished: true,
        interrupted: false,
    };
    for (facts, expected) in [
        (spawned("old-model", 10), 1),
        (spawned("old-model", 10), 0),
        (spawned("old-model", 15), 1),
        (spawned("old-model", 15), 0),
        (spawned("new-model", 20), 1),
        (spawned("new-model", 20), 0),
    ] {
        let receipt = store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name: "PostToolUse",
                observation: &parent,
                spawned_subagents: std::slice::from_ref(&facts),
            })
            .unwrap();
        assert_eq!(receipt.events.len(), expected);
        if let Some(event) = receipt.events.first() {
            assert!(matches!(
                event.transition,
                crate::agents::LifecycleTransition::Normal
            ));
            assert!(event.prior_status.is_some());
            assert_eq!(event.status, AgentStatus::Success);
        }
    }
    let state = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == "child")
        .cloned()
        .unwrap();
    assert_eq!(state.model.as_deref(), Some("new-model"));
    assert_eq!(state.usage.run_total_tokens, Some(20));
    assert_eq!(state.usage.reading(), None);
    assert_eq!(state.status, AgentStatus::Success);

    child.signal = LifecycleSignal::SubagentStopped { errored: false };
    child.launch.model = Some("new-model".to_owned());
    child.usage.run_total_tokens = Some(20);
    child.usage.context_window = Some(100_000);
    child.usage.set_call_split(Some(1_000), None, None, None);
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind.clone(),
            event_name: "SubagentStop",
            observation: &child,
            spawned_subagents: &[],
        })
        .unwrap();
    let mut facts = spawned("new-model", 20);
    facts.usage = child.usage.clone();
    for _ in 0..2 {
        let receipt = store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name: "PostToolUse",
                observation: &parent,
                spawned_subagents: std::slice::from_ref(&facts),
            })
            .unwrap();
        assert!(receipt.events.is_empty(), "unchanged tokens must dedupe");
    }
}

#[test]
fn missing_unreadable_and_future_stamps_are_due() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing.stamp");
    assert!(debounce::stamp_due(&missing, AUTO_ROTATE_DEBOUNCE));

    #[cfg(unix)]
    {
        let unreadable = dir.path().join("unreadable.stamp");
        std::os::unix::fs::symlink("unreadable.stamp", &unreadable).expect("create symlink loop");
        assert!(debounce::stamp_due(&unreadable, AUTO_ROTATE_DEBOUNCE));
    }

    let future = dir.path().join("future.stamp");
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&future)
        .expect("create future stamp");
    file.set_times(FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(60)))
        .expect("set future stamp time");
    assert!(debounce::stamp_due(&future, AUTO_ROTATE_DEBOUNCE));
}

#[test]
fn failed_lifecycle_append_does_not_touch_rotation_stamp() {
    let (_dir, store) = test_store();
    let stamp = store.paths().cache_dir.join(AUTO_ROTATE_STAMP);
    std::fs::create_dir_all(&store.paths().events_log).expect("block event log with directory");
    let registered = observation(LifecycleSignal::Registered);

    assert!(
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "SessionStart",
                observation: &registered,
                spawned_subagents: &[],
            })
            .is_err()
    );
    assert!(!stamp.exists());
}

#[test]
fn a_ping_only_turn_is_audited_as_a_no_op_and_moves_only_the_cache_clock() {
    let (_dir, store) = test_store();
    let append = |signal: LifecycleSignal, prompt: Option<&str>| {
        let mut observed = observation(signal);
        observed.prompt = crate::agents::SanitizedPrompt::new(prompt);
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "test",
                observation: &observed,
                spawned_subagents: &[],
            })
            .expect("append lifecycle event")
    };
    let started = |id: &str| LifecycleSignal::TurnStarted {
        turn_id: Some(id.to_owned()),
    };
    let end = |id: &str| LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: Some(id.to_owned()),
    };
    append(started("r1"), Some("do X"));
    append(end("r1"), None);
    let rested = store.snapshot().unwrap().agents[0].clone();
    assert_eq!(rested.status, AgentStatus::Success);

    let ping = "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    let cancel = LifecycleSignal::TurnInterrupted {
        turn_id: Some("r1".into()),
    };
    for (signal, prompt, edge) in [
        (started("p1"), Some(ping), PingEdge::Open),
        (end("r1"), None, PingEdge::Report),
        (cancel, None, PingEdge::Report),
        (end("p1"), None, PingEdge::Close),
    ] {
        let receipt = append(signal, prompt);
        assert_eq!(receipt.transition.unwrap().ping, Some(edge));
        let event = &receipt.events[0];
        assert_eq!(event.prior_status, Some(AgentStatus::Success));
        assert_eq!(event.status, AgentStatus::Success);
        assert!(matches!(
            event.transition,
            crate::agents::LifecycleTransition::Ignored { .. }
        ));
        let state = store.snapshot().unwrap().agents[0].clone();
        assert_eq!(state.ping_turn, edge != PingEdge::Close, "{edge:?}");
        assert_eq!(
            state.pinged_at.is_some(),
            edge == PingEdge::Close,
            "{edge:?}"
        );
    }
    let pinged = store.snapshot().unwrap().agents[0].clone();
    assert_eq!(pinged.status, rested.status);
    assert_eq!(pinged.last_activity, rested.last_activity);
    assert_eq!(pinged.turn_ended_at, rested.turn_ended_at);
    assert_eq!(pinged.started_turn_id.as_deref(), Some("r1"));
    assert!(pinged.pinged_at > rested.turn_ended_at);
    assert!(pinged.ping_opened_at > rested.turn_ended_at);
    assert!(pinged.ping_opened_at < pinged.pinged_at);
    assert_eq!(pinged.last_request_at(), pinged.ping_opened_at);
    assert_eq!(pinged.request_key(), pinged.pinged_at);
}

#[test]
fn a_state_snapshot_folds_as_a_snapshot_before_its_keepalive_prompt() {
    let ping = "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    for (state_snapshot, ping_edge, kind) in [
        (Some(true), None, TransitionKind::Normal),
        (
            Some(false),
            Some(PingEdge::Open),
            TransitionKind::Ignored {
                reason: "cache keepalive turn",
            },
        ),
        (
            None,
            Some(PingEdge::Open),
            TransitionKind::Ignored {
                reason: "cache keepalive turn",
            },
        ),
    ] {
        let (_dir, store) = test_store();
        let append = |signal: LifecycleSignal, prompt: Option<&str>, state_snapshot| {
            let mut observed = observation(signal);
            observed.prompt = crate::agents::SanitizedPrompt::new(prompt);
            observed.state_snapshot = state_snapshot;
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name: "test",
                    observation: &observed,
                    spawned_subagents: &[],
                })
                .expect("append lifecycle event")
        };
        append(LifecycleSignal::Registered, None, None);
        let transition = append(
            LifecycleSignal::TurnStarted { turn_id: None },
            Some(ping),
            state_snapshot,
        )
        .transition
        .unwrap();
        assert_eq!(
            (transition.ping, transition.kind),
            (ping_edge, kind),
            "{state_snapshot:?}"
        );
    }
}

#[test]
fn a_ping_to_a_row_parked_on_background_work_is_audited_as_a_no_op() {
    let (_dir, store) = test_store();
    let append = |signal: LifecycleSignal, prompt: Option<&str>| {
        let mut observed = observation(signal);
        observed.prompt = crate::agents::SanitizedPrompt::new(prompt);
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "test",
                observation: &observed,
                spawned_subagents: &[],
            })
            .expect("append lifecycle event")
    };
    let parked_end = || LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: true,
        turn_id: None,
    };
    append(
        LifecycleSignal::TurnStarted { turn_id: None },
        Some("start the dev server"),
    );
    append(parked_end(), None);
    let rested = store.snapshot().unwrap().agents[0].clone();
    assert_eq!(
        (rested.status, rested.phase),
        (AgentStatus::Running, TurnPhase::Parked)
    );

    let ping = "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    for (signal, prompt, edge) in [
        (
            LifecycleSignal::TurnStarted { turn_id: None },
            Some(ping),
            PingEdge::Open,
        ),
        (parked_end(), None, PingEdge::Close),
    ] {
        let receipt = append(signal, prompt);
        assert_eq!(receipt.transition.unwrap().ping, Some(edge));
        let event = &receipt.events[0];
        assert_eq!(event.prior_status, Some(AgentStatus::Running));
        assert_eq!(event.status, AgentStatus::Running);
        assert!(matches!(
            event.transition,
            crate::agents::LifecycleTransition::Ignored { .. }
        ));
    }
    let pinged = store.snapshot().unwrap().agents[0].clone();
    assert_eq!((pinged.status, pinged.phase), (rested.status, rested.phase));
    assert_eq!(pinged.last_activity, rested.last_activity);
    assert_eq!(pinged.turn_ended_at, rested.turn_ended_at);
    assert!(pinged.pinged_at > rested.turn_ended_at);
}

#[test]
fn a_native_child_row_takes_its_parents_lane_on_either_creating_path() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("claude");
    let lane = crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
        .named("design".parse().unwrap());
    let append = |observation: &AgentLifecycleObservation, spawned: &[SpawnedSubagent]| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name: "fixture",
                observation,
                spawned_subagents: spawned,
            })
            .unwrap();
    };
    let mut parent = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::Registered,
    );
    parent.launch.lane = Some(lane.clone());
    append(&parent, &[]);
    let mut started = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("started")),
        LifecycleSignal::SubagentStarted,
    );
    started.parent_agent_id = Some(AgentSessionId::from("parent"));
    append(&started, &[]);
    parent.launch.lane = None;
    parent.signal = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    };
    let spawned = SpawnedSubagent {
        child_agent_id: AgentSessionId::from("spawned"),
        agent_name: Some("spawned".to_owned()),
        role: None,
        prompt: Some("child task".to_owned()),
        model: None,
        usage: Default::default(),
        finished: true,
        interrupted: false,
    };
    append(&parent, std::slice::from_ref(&spawned));

    let snapshot = store.snapshot_cached().unwrap();
    for id in ["started", "spawned"] {
        let child = snapshot
            .agents
            .iter()
            .find(|state| state.agent_id == id)
            .unwrap_or_else(|| panic!("{id} row"));
        assert_eq!(child.lane.as_ref(), Some(&lane), "{id}");
    }
}

#[test]
fn a_root_row_created_by_turn_start_keeps_its_observed_lane() {
    let (_dir, store) = test_store();
    let lane = crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
        .named("design".parse().unwrap());
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("root")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    observation.launch.lane = Some(lane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "UserPromptSubmit",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();

    let snapshot = store.snapshot().unwrap();
    let root = snapshot
        .agents
        .iter()
        .find(|state| state.agent_id == "root")
        .expect("root row");
    assert_eq!(root.lane.as_ref(), Some(&lane));
}

#[test]
fn receipts_mark_a_replaced_sessions_events_and_drop_a_stale_ones_effects() {
    use crate::store::writer::{
        AgentLaunchIdentity, AgentLaunchName, AgentLaunchRequest, AgentLaunchScope,
    };
    let (dir, store) = test_store();
    let scope = AgentLaunchScope {
        session_name: "rimz-test".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let request = |id: &str, name| AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from(id),
        name,
        launch: Default::default(),
        run_id: None,
        prompt: None,
    };
    let bind = |identity: &AgentLaunchIdentity, pane: &str| {
        store
            .bind_agent_launch(
                identity,
                "rimz-test",
                dir.path(),
                &PaneId::parse(pane).unwrap(),
                None,
            )
            .unwrap();
    };
    let audit_row = |key: &str| {
        store
            .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.agent_id == key)
            .unwrap_or_else(|| panic!("row {key}"))
    };
    let append_with = |observation: &mut AgentLifecycleObservation,
                       epoch: u32,
                       pane: &str,
                       children: &[SpawnedSubagent],
                       rotation_threshold: u64| {
        observation.pane_id = Some(PaneId::parse(pane).unwrap());
        observation.agent_name = Some("coder".into());
        observation.launch_id = Some(AgentSessionId::from("launch_a"));
        observation.launch.epoch = (epoch > 0).then_some(epoch);
        store
            .append_agent_lifecycle_with_threshold(
                AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name: "hook",
                    observation,
                    spawned_subagents: children,
                },
                rotation_threshold,
            )
            .expect("append lifecycle")
    };
    let append = |session: &str, epoch: u32, pane: &str, signal| {
        let mut observation =
            AgentLifecycleObservation::new(Some(AgentSessionId::from(session)), signal);
        append_with(&mut observation, epoch, pane, &[], u64::MAX)
    };
    let turn = || LifecycleSignal::TurnStarted { turn_id: None };

    let first = store
        .begin_agent_launch_batch(
            &[request(
                "launch_a",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    bind(first.single_identity().unwrap(), "tmux:%1");
    let receipt = append("s1", 0, "tmux:%1", LifecycleSignal::Registered);
    assert!(!receipt.stale && !receipt.replaced, "{receipt:?}");

    let swap = store
        .begin_agent_swap(
            &audit_row("s1"),
            &request("launch_b", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    bind(swap.single_identity().unwrap(), "tmux:%2");
    let receipt = append("s2", 1, "tmux:%2", LifecycleSignal::Registered);
    assert!(!receipt.stale && !receipt.replaced, "{receipt:?}");
    let receipt = append("s1", 0, "tmux:%1", turn());
    assert!(receipt.replaced && !receipt.stale, "{receipt:?}");
    assert!(receipt.transition.is_some(), "{receipt:?}");
    let recover_last = || {
        store
            .recover_hook_lifecycle(store.read_events().unwrap().last().unwrap())
            .unwrap()
            .unwrap()
    };
    let recovered = recover_last();
    assert!(recovered.replaced && !recovered.stale, "{recovered:?}");

    let swap = store
        .begin_agent_swap(
            &audit_row("s2"),
            &request("launch_c", AgentLaunchName::Mint),
            scope,
        )
        .unwrap();
    bind(swap.single_identity().unwrap(), "tmux:%3");
    let receipt = append("s2", 2, "tmux:%3", LifecycleSignal::Registered);
    assert!(!receipt.stale && !receipt.replaced, "{receipt:?}");
    let receipt = append("s2", 1, "tmux:%2", turn());
    assert!(receipt.stale, "{receipt:?}");
    assert!(
        receipt.transition.is_none() && receipt.events.is_empty(),
        "{receipt:?}"
    );
    assert!(!receipt.waiting_cleared);
    let recovered = recover_last();
    assert!(recovered.stale, "{recovered:?}");
    assert!(
        recovered.transition.is_none() && recovered.events.is_empty(),
        "{recovered:?}"
    );

    let queued = crate::store::message::MessageRecord::new(
        store.paths().workspace_id.clone(),
        &audit_row("s1"),
        "for the old session".to_owned(),
        crate::store::message::DeliveryGate::Any,
    );
    store.queue_message(&queued, "rimz-test").unwrap();
    let logged = || store.read_events().unwrap().len();
    let before = logged();
    let child = SpawnedSubagent {
        child_agent_id: AgentSessionId::from("child-1"),
        agent_name: None,
        role: Some("reviewer".into()),
        prompt: None,
        model: None,
        usage: Default::default(),
        finished: true,
        interrupted: false,
    };
    let mut stop = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("s2")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let receipt = append_with(&mut stop, 1, "tmux:%2", std::slice::from_ref(&child), 0);
    assert!(receipt.stale && !receipt.rotation_due, "{receipt:?}");
    let mut compacted = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("s2")),
        LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: false,
            echo: false,
        },
    );
    compacted.compacted_from = Some(AgentSessionId::from("s1"));
    let receipt = append_with(&mut compacted, 1, "tmux:%2", &[], 0);
    assert!(receipt.stale && !receipt.rotation_due, "{receipt:?}");
    assert_eq!(logged(), before + 2, "only the two primary records land");
    assert!(
        store
            .snapshot()
            .unwrap()
            .agents
            .iter()
            .all(|agent| agent.agent_id != "child-1"),
        "a stale stop adopts no child"
    );
    let kept = store
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|message| message.message_id == queued.message_id)
        .expect("queued message");
    assert_eq!(kept.agent_id, "s1", "a stale compaction rebinds nothing");
    let receipt = append_with(
        &mut AgentLifecycleObservation::new(
            Some(AgentSessionId::from("s2")),
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        2,
        "tmux:%3",
        &[],
        0,
    );
    assert!(
        receipt.rotation_due,
        "the holder's own frame claims rotation"
    );

    let ask_id = crate::ids::AskId::new();
    let waiting_receipt = append(
        "s2",
        2,
        "tmux:%3",
        LifecycleSignal::AwaitingInput {
            kind: lifecycle::AskKind::Permission,
            ask_id: Some(ask_id.clone()),
            detail: Some("approve?".into()),
            extra_questions: 0,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    assert!(!waiting_receipt.stale, "{waiting_receipt:?}");
    assert_eq!(audit_row("s2").status, AgentStatus::Waiting);
    assert_eq!(
        audit_row("s2").open_ask.as_ref().map(|ask| &ask.id),
        Some(&ask_id)
    );
    let mut stale_clear = AgentLifecycleObservation::new(Some(AgentSessionId::from("s2")), turn());
    stale_clear.pane_id = Some(PaneId::parse("tmux:%2").unwrap());
    stale_clear.agent_name = Some("coder".into());
    stale_clear.launch_id = Some(AgentSessionId::from("launch_a"));
    stale_clear.launch.epoch = Some(1);
    let stale_receipt = store
        .for_hook_ingress(EventId::new(), jiff::Timestamp::now())
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "hook",
            observation: &stale_clear,
            spawned_subagents: &[],
        })
        .expect("append stale wait-clearing frame");
    assert!(stale_receipt.stale, "{stale_receipt:?}");
    assert!(
        stale_receipt.transition.is_none() && stale_receipt.events.is_empty(),
        "{stale_receipt:?}"
    );
    assert!(!stale_receipt.waiting_cleared, "{stale_receipt:?}");
    assert_eq!(stale_receipt.cleared_ask_id, None, "{stale_receipt:?}");

    let stale_envelope = store.read_events().unwrap().pop().expect("stale envelope");
    let EventKind::AgentLifecycle(payload) = stale_envelope.kind() else {
        panic!("expected lifecycle envelope");
    };
    let replay = payload.replay.expect("ingress replay stamped");
    assert!(replay.waiting_cleared, "{replay:?}");
    assert_eq!(replay.cleared_ask_id, Some(ask_id), "{replay:?}");

    let recovered = store
        .recover_hook_lifecycle(&stale_envelope)
        .unwrap()
        .expect("recovered stale receipt");
    assert!(recovered.stale, "{recovered:?}");
    assert!(
        recovered.transition.is_none() && recovered.events.is_empty(),
        "{recovered:?}"
    );
    assert!(!recovered.waiting_cleared, "{recovered:?}");
    assert_eq!(recovered.cleared_ask_id, None, "{recovered:?}");
}

#[test]
fn lagging_kind_compaction_close_stamps_sidecar_occupancy_and_non_declaring_kinds_omit_it() {
    use crate::agents::context::{AgentContext, AgentTokenUsage};
    use crate::store::agent_context;

    let write_sidecar = |store: &Store, kind: &str, agent_id: &str, used: Option<u64>| {
        let mut ctx = AgentContext::new(kind, jiff::Timestamp::now());
        ctx.tokens = used.map(|tokens| {
            AgentTokenUsage::from_tokens(tokens).with_context_window(Some(1_000_000))
        });
        agent_context::write(store.runtime_paths(), kind, agent_id, &ctx, None, false).unwrap();
    };
    let append =
        |store: &Store, kind: &str, agent_id: &str, event: &str, signal: LifecycleSignal| {
            let obs = AgentLifecycleObservation::new(Some(AgentSessionId::from(agent_id)), signal);
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked(kind),
                    event_name: event,
                    observation: &obs,
                    spawned_subagents: &[],
                })
                .unwrap()
        };
    let sess = AgentSessionId::from("sess-1");
    let last_params = |store: &Store| {
        store
            .read_events()
            .unwrap()
            .last()
            .expect("last event")
            .params_value()
    };

    {
        let (_dir, store) = test_store();
        write_sidecar(&store, "antigravity", "sess-1", Some(26_700));
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::Compacting,
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "Stop",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            },
        );
        let params = last_params(&store);
        assert_eq!(
            params.get("retired_context_tokens"),
            Some(&serde_json::json!(26_700))
        );

        let snap = store.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, "antigravity", &sess).expect("row");
        assert_eq!(row.retired_context_tokens, Some(26_700));
        assert_eq!(row.context_fill(), None);
        assert_eq!(row.context_window(), Some(1_000_000));

        write_sidecar(&store, "antigravity", "sess-1", Some(14_038));
        let snap = store.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, "antigravity", &sess).expect("row");
        let fill = row.context_fill().expect("measured fill");
        assert!(fill.is_measured());
        assert_eq!(fill.tokens(), Some(14_038));
        assert!(fill.exact_percent().is_some());
    }

    {
        let (_dir, store) = test_store();
        write_sidecar(&store, "antigravity", "sess-1", Some(26_700));
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "Stop",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            },
        );
        assert_eq!(
            last_params(&store).get("retired_context_tokens"),
            Some(&serde_json::json!(26_700))
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "Stop",
            LifecycleSignal::CompactionEnded {
                auto: None,
                failed: false,
                echo: false,
            },
        );
        assert_eq!(last_params(&store).get("retired_context_tokens"), None);
    }

    {
        let (_dir, store) = test_store();
        write_sidecar(&store, "antigravity", "sess-1", Some(26_700));
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::Compacting,
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        assert_eq!(last_params(&store).get("retired_context_tokens"), None);
        let snap = store.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, "antigravity", &sess).expect("row");
        assert_eq!(row.retired_context_tokens, None);
        assert_eq!(row.compaction_count, 0);
        assert_eq!(row.compacted_at, None);
        assert!(row.compacting_since.is_none());
        assert_eq!(
            row.context_fill()
                .filter(|fill| fill.is_measured())
                .and_then(ContextFill::tokens),
            Some(26_700)
        );
    }

    {
        let (_dir, store) = test_store();
        write_sidecar(&store, "antigravity", "sess-1", Some(26_700));
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::Compacting,
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "Stop",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: true,
                echo: false,
            },
        );
        assert_eq!(last_params(&store).get("retired_context_tokens"), None);
        let snap = store.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, "antigravity", &sess).expect("row");
        assert_eq!(row.retired_context_tokens, None);
        assert_eq!(
            row.context_fill()
                .filter(|fill| fill.is_measured())
                .and_then(ContextFill::tokens),
            Some(26_700)
        );
    }

    for case in ["missing", "corrupt", "tokenless", "zero"] {
        let (_dir, store) = test_store();
        match case {
            "missing" => {}
            "corrupt" => {
                let path = agent_context::path_for(store.runtime_paths(), "antigravity", "sess-1");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"{not valid json").unwrap();
            }
            "tokenless" => write_sidecar(&store, "antigravity", "sess-1", None),
            "zero" => write_sidecar(&store, "antigravity", "sess-1", Some(0)),
            _ => unreachable!(),
        }
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::Compacting,
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "Stop",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            },
        );
        assert_eq!(
            last_params(&store).get("retired_context_tokens"),
            None,
            "{case}"
        );
    }

    {
        let (_dir, store) = test_store();
        write_sidecar(&store, "antigravity", "sess-1", Some(10_539));
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "PostInvocation",
            LifecycleSignal::CompactionEnded {
                auto: Some(true),
                failed: false,
                echo: false,
            },
        );
        assert_eq!(last_params(&store).get("retired_context_tokens"), None);
        let snap = store.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, "antigravity", &sess).expect("row");
        assert_eq!(row.retired_context_tokens, None);
        let fill = row.context_fill().expect("measured fill");
        assert!(fill.is_measured());
        assert_eq!(fill.tokens(), Some(10_539));
    }

    for kind in ["claude", "kimi", "copilot"] {
        let (_dir, store) = test_store();
        write_sidecar(&store, kind, "sess-1", Some(26_700));
        append(
            &store,
            kind,
            "sess-1",
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            kind,
            "sess-1",
            "PostCompact",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            },
        );
        let raw = store
            .read_events()
            .unwrap()
            .last()
            .unwrap()
            .params
            .get()
            .to_owned();
        assert!(
            !raw.contains("retired_context_tokens"),
            "{kind} unbracketed close must omit retired_context_tokens from event bytes: {raw}"
        );
        assert!(
            !raw.contains("compaction_evidence"),
            "{kind} unbracketed close must omit compaction_evidence from event bytes: {raw}"
        );
        let snap = store.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, kind, &sess).expect("row");
        assert_eq!(row.retired_context_tokens, None, "{kind}");
        assert_eq!(row.retired_reading, RetiredReadings::default(), "{kind}");
        assert_eq!(
            row.context_fill()
                .filter(|fill| fill.is_measured())
                .and_then(ContextFill::tokens),
            Some(26_700),
            "{kind}"
        );
    }

    {
        let (_dir, store) = test_store();
        write_sidecar(&store, "antigravity", "sess-1", Some(26_700));
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append(
            &store,
            "antigravity",
            "sess-1",
            "PreInvocation",
            LifecycleSignal::Compacting,
        );
        let close_obs = observation(LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        });
        let at = jiff::Timestamp::now();
        let receipt = store
            .for_hook_ingress(EventId::new(), at)
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("antigravity"),
                event_name: "Stop",
                observation: &close_obs,
                spawned_subagents: &[],
            })
            .unwrap();
        let close_event = store.read_events().unwrap().last().unwrap().clone();
        assert_eq!(
            close_event.params_value().get("retired_context_tokens"),
            Some(&serde_json::json!(26_700))
        );

        write_sidecar(&store, "antigravity", "sess-1", Some(99_000));
        let replayed = store
            .recover_hook_lifecycle(&close_event)
            .unwrap()
            .expect("recovered replay");
        assert_eq!(replayed.transition, receipt.transition);
        assert_eq!(
            store.read_events().unwrap().last().unwrap().params_value(),
            close_event.params_value()
        );
        std::fs::remove_file(store.paths().rollup_cache().unwrap()).ok();
        let cold = Store::open(store.paths().clone(), store.runtime_paths().clone()).unwrap();
        let snap = cold.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, "antigravity", &sess).expect("row");
        assert_eq!(row.retired_context_tokens, Some(26_700));
        assert_eq!(
            row.context_fill()
                .filter(|fill| fill.is_measured())
                .and_then(ContextFill::tokens),
            Some(99_000)
        );
    }
}

#[test]
fn unfinished_spawned_child_adopts_preserving_status_and_leaves_already_adopted_open() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("antigravity");
    let pane = PaneId::parse("tmux:%1").unwrap();

    let append =
        |id: &str, event_name: &str, signal: LifecycleSignal, spawned: &[SpawnedSubagent]| {
            let mut obs = AgentLifecycleObservation::new(Some(AgentSessionId::from(id)), signal);
            obs.pane_id = Some(pane.clone());
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: kind.clone(),
                    event_name,
                    observation: &obs,
                    spawned_subagents: spawned,
                })
                .unwrap()
        };

    append(
        "parent",
        "PreInvocation",
        LifecycleSignal::TurnStarted { turn_id: None },
        &[],
    );

    for id in [
        "child-open",
        "child-acting",
        "child-parked",
        "child-waiting",
        "child-idle",
        "child-done",
        "child-failed",
        "child-reaped",
    ] {
        append(
            id,
            "PreInvocation",
            LifecycleSignal::TurnStarted { turn_id: None },
            &[],
        );
    }
    append(
        "child-acting",
        "PostToolUse",
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Editing,
            name: Some("edit_file".into()),
            native_key: None,
            turn_id: None,
        },
        &[],
    );
    append(
        "child-parked",
        "Stop",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
        &[],
    );
    let waiting_ask_id = crate::ids::AskId::new();
    let waiting_tool = crate::agent_activity::ToolUse {
        name: "Bash".into(),
        target: Some("cargo test".into()),
    };
    append(
        "child-waiting",
        "PermissionRequest",
        LifecycleSignal::AwaitingInput {
            kind: lifecycle::AskKind::Permission,
            ask_id: Some(waiting_ask_id.clone()),
            detail: Some("approve shell".into()),
            extra_questions: 1,
            native_key: Some("tool_1".into()),
            granted_mode: None,
            permission_tool: Some(waiting_tool.clone()),
            plan_excerpt: None,
        },
        &[],
    );
    let plan_ask_id = crate::ids::AskId::new();
    append(
        "child-plan-waiting",
        "PreToolUse",
        LifecycleSignal::AwaitingInput {
            kind: lifecycle::AskKind::PlanApproval,
            ask_id: Some(plan_ask_id.clone()),
            detail: Some("Requesting plan approval:".into()),
            extra_questions: 0,
            native_key: Some("toolu_plan".into()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: Some("# Plan Step 1".into()),
        },
        &[],
    );
    append(
        "child-idle",
        "Stop",
        LifecycleSignal::TurnInterrupted { turn_id: None },
        &[],
    );
    append(
        "child-done",
        "Stop",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
        &[],
    );
    append(
        "child-failed",
        "Stop",
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
        &[],
    );
    append(
        "child-reaped",
        "Stop",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
        &[],
    );
    append(
        "child-reaped",
        "ReapedSuperseded",
        LifecycleSignal::Ended,
        &[],
    );

    let unfinished = |id: &str| SpawnedSubagent {
        child_agent_id: AgentSessionId::from(id),
        agent_name: Some("self".to_owned()),
        role: Some(format!("role-{id}")),
        prompt: Some(format!("prompt-{id}")),
        model: None,
        usage: Default::default(),
        finished: false,
        interrupted: false,
    };
    let batch = [
        unfinished("child-open"),
        unfinished("child-acting"),
        unfinished("child-parked"),
        unfinished("child-waiting"),
        unfinished("child-plan-waiting"),
        unfinished("child-idle"),
        unfinished("child-done"),
        unfinished("child-failed"),
        unfinished("child-reaped"),
        unfinished("child-unseen"),
    ];

    append(
        "parent",
        "Stop",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
        &batch,
    );

    let snap = store.snapshot_cached().unwrap();
    let row = |id: &str| {
        find_agent(&snap.agents, "antigravity", &AgentSessionId::from(id))
            .unwrap_or_else(|| panic!("missing {id}"))
    };

    assert_eq!(row("child-open").parent_agent_id.as_deref(), Some("parent"));
    assert_eq!(row("child-open").status, AgentStatus::Running);
    assert_eq!(row("child-open").phase, TurnPhase::Reasoning);

    assert_eq!(
        row("child-acting").parent_agent_id.as_deref(),
        Some("parent")
    );
    assert_eq!(row("child-acting").status, AgentStatus::Running);
    assert_eq!(row("child-acting").phase, TurnPhase::Acting);

    assert_eq!(
        row("child-parked").parent_agent_id.as_deref(),
        Some("parent")
    );
    assert_eq!(row("child-parked").status, AgentStatus::Running);
    assert_eq!(row("child-parked").phase, TurnPhase::Parked);

    assert_eq!(
        row("child-waiting").parent_agent_id.as_deref(),
        Some("parent")
    );
    assert_eq!(row("child-waiting").status, AgentStatus::Waiting);
    let open_ask = row("child-waiting")
        .open_ask
        .as_ref()
        .expect("waiting child keeps its open ask across adoption");
    assert_eq!(open_ask.id, waiting_ask_id);
    assert_eq!(open_ask.kind, lifecycle::AskKind::Permission);
    assert_eq!(open_ask.detail.as_deref(), Some("approve shell"));
    assert_eq!(open_ask.extra_questions, 1);
    assert_eq!(open_ask.native_key.as_deref(), Some("tool_1"));
    assert_eq!(open_ask.permission_tool, Some(waiting_tool));

    let plan_ask = row("child-plan-waiting")
        .open_ask
        .as_ref()
        .expect("waiting child keeps its plan excerpt across adoption");
    assert_eq!(plan_ask.id, plan_ask_id);
    assert_eq!(plan_ask.kind, lifecycle::AskKind::PlanApproval);
    assert_eq!(plan_ask.plan_excerpt.as_deref(), Some("# Plan Step 1"));

    assert_eq!(row("child-idle").parent_agent_id.as_deref(), Some("parent"));
    assert_eq!(row("child-idle").status, AgentStatus::Idle);

    assert_eq!(row("child-done").parent_agent_id.as_deref(), Some("parent"));
    assert_eq!(row("child-done").status, AgentStatus::Success);

    assert_eq!(
        row("child-failed").parent_agent_id.as_deref(),
        Some("parent")
    );
    assert_eq!(row("child-failed").status, AgentStatus::Failed);

    assert_eq!(
        row("child-reaped").parent_agent_id.as_deref(),
        Some("parent")
    );
    assert_eq!(row("child-reaped").status, AgentStatus::Success);
    assert!(row("child-reaped").ended_at.is_none());

    assert_eq!(
        row("child-unseen").parent_agent_id.as_deref(),
        Some("parent")
    );
    assert_eq!(row("child-unseen").status, AgentStatus::Running);

    for (event_name, signal) in [
        (
            "PostToolUse",
            LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: Some("run_command".into()),
                native_key: None,
                turn_id: None,
            },
        ),
        (
            "Stop",
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: true,
                turn_id: None,
            },
        ),
    ] {
        let receipt = append("parent", event_name, signal, &batch);
        let child_events: Vec<_> = receipt
            .events
            .iter()
            .filter(|event| event.agent_id.as_str() != "parent")
            .collect();
        assert!(
            child_events.is_empty(),
            "{event_name} with finished:false should not re-adopt or reconcile already-adopted children: {child_events:?}"
        );
    }
    let snap = store.snapshot_cached().unwrap();
    for id in ["child-open", "child-acting", "child-parked", "child-unseen"] {
        assert_eq!(
            find_agent(&snap.agents, "antigravity", &AgentSessionId::from(id))
                .unwrap()
                .status,
            AgentStatus::Running,
            "{id} stays Running across repeated unfinished parent events"
        );
    }
    assert_eq!(
        find_agent(
            &snap.agents,
            "antigravity",
            &AgentSessionId::from("child-waiting")
        )
        .unwrap()
        .status,
        AgentStatus::Waiting,
        "child-waiting stays Waiting across repeated unfinished parent events"
    );

    let mut finished_open = unfinished("child-open");
    finished_open.finished = true;
    let receipt = append(
        "parent",
        "PostToolUse",
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
        std::slice::from_ref(&finished_open),
    );
    assert_eq!(receipt.events.len(), 1);
    let snap = store.snapshot_cached().unwrap();
    assert_eq!(
        find_agent(
            &snap.agents,
            "antigravity",
            &AgentSessionId::from("child-open")
        )
        .unwrap()
        .status,
        AgentStatus::Success
    );
}

#[test]
fn parent_unparked_turn_end_closes_returned_children_and_leaves_unreturned_open() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("antigravity");
    let pane = PaneId::parse("tmux:%2").unwrap();

    let append_obs =
        |obs: &AgentLifecycleObservation, event_name: &str, spawned: &[SpawnedSubagent]| {
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: kind.clone(),
                    event_name,
                    observation: obs,
                    spawned_subagents: spawned,
                })
                .unwrap()
        };

    let mut parent_start = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent_start.pane_id = Some(pane.clone());
    append_obs(&parent_start, "PreInvocation", &[]);

    let start_provider_child = |id: &str, role: Option<&str>| {
        let mut obs = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::SubagentStarted,
        );
        obs.parent_agent_id = Some(AgentSessionId::from("parent"));
        obs.launch.role = role.map(ToOwned::to_owned);
        obs.pane_id = Some(pane.clone());
        append_obs(&obs, "PreInvocation", &[]);
    };
    for id in [
        "child-running",
        "child-parked",
        "child-waiting",
        "child-settled",
        "child-unreturned",
    ] {
        start_provider_child(id, Some("Runner"));
    }
    start_provider_child("child-pane-joined", None);
    let mut pane_joined_parked = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-pane-joined")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
    );
    pane_joined_parked.parent_agent_id = Some(AgentSessionId::from("parent"));
    pane_joined_parked.background_shells = Some(crate::agents::BackgroundShellReport::Snapshot {
        shells: vec![crate::agents::BackgroundShell {
            id: "shell-1".to_owned(),
            command: Some("sleep 30".to_owned()),
            description: None,
            started_at: jiff::Timestamp::now(),
        }],
    });
    append_obs(&pane_joined_parked, "Stop", &[]);

    let mut parked = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-parked")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
    );
    parked.parent_agent_id = Some(AgentSessionId::from("parent"));
    append_obs(&parked, "Stop", &[]);

    let mut waiting = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-waiting")),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: lifecycle::AskKind::Permission,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    waiting.parent_agent_id = Some(AgentSessionId::from("parent"));
    append_obs(&waiting, "PermissionRequest", &[]);

    let mut settled = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-settled")),
        LifecycleSignal::SubagentStopped { errored: false },
    );
    settled.parent_agent_id = Some(AgentSessionId::from("parent"));
    append_obs(&settled, "Stop", &[]);

    let mut launched = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-launched")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    launched.parent_agent_id = Some(AgentSessionId::from("parent"));
    launched.launch_id = Some(AgentSessionId::from("launch_child"));
    launched.launch.launch_depth = Some(1);
    launched.pane_id = Some(PaneId::parse("tmux:%9").unwrap());
    append_obs(&launched, "PreInvocation", &[]);

    let unfinished = |id: &str| SpawnedSubagent {
        child_agent_id: AgentSessionId::from(id),
        agent_name: Some("self".to_owned()),
        role: Some("Runner".to_owned()),
        prompt: Some("run".to_owned()),
        model: None,
        usage: Default::default(),
        finished: false,
        interrupted: false,
    };
    let returned = [
        unfinished("child-running"),
        unfinished("child-parked"),
        unfinished("child-waiting"),
        unfinished("child-settled"),
        unfinished("child-via-spawn"),
        unfinished("child-pane-joined"),
    ];
    let parent_rest = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let receipt = append_obs(&parent_rest, "RimzProviderRest", &returned);
    let child_events: Vec<_> = receipt
        .events
        .iter()
        .filter(|event| event.agent_id.as_str() != "parent")
        .collect();
    assert_eq!(
        child_events.len(),
        5,
        "expected 2 adoptions (via-spawn, pane-joined) + 3 reconciliations (running, parked, waiting; settled skipped): {child_events:?}"
    );

    let snap = store.snapshot_cached().unwrap();
    let row = |id: &str| {
        find_agent(&snap.agents, "antigravity", &AgentSessionId::from(id))
            .unwrap_or_else(|| panic!("missing {id}"))
    };
    for id in [
        "child-running",
        "child-parked",
        "child-waiting",
        "child-settled",
        "child-via-spawn",
        "child-pane-joined",
    ] {
        assert_eq!(row(id).status, AgentStatus::Success, "{id}");
        assert_eq!(
            row(id).pane.as_ref().map(|p| &p.pane_id),
            Some(&pane),
            "{id} inherits parent pane even when rest report is pane-less"
        );
    }
    let pane_joined = row("child-pane-joined");
    assert_eq!(
        (
            pane_joined.role.as_deref(),
            pane_joined.task.as_deref(),
            pane_joined.prompt.as_deref(),
            pane_joined.background_shells.len(),
        ),
        (Some("Runner"), Some("Runner"), Some("run"), 0),
        "a pane-joined child closed by its parent's turn end takes its spawn metadata"
    );
    assert_eq!(
        row("child-unreturned").status,
        AgentStatus::Running,
        "provider child absent from spawned_subagents stays open on unparked parent turn end"
    );
    assert_eq!(
        row("child-launched").status,
        AgentStatus::Running,
        "RimZ-launched child stays open on parent unparked turn end"
    );

    let repeat = append_obs(&parent_rest, "RimzProviderRest", &returned);
    let repeat_child_events: Vec<_> = repeat
        .events
        .iter()
        .filter(|event| event.agent_id.as_str() != "parent")
        .collect();
    assert!(
        repeat_child_events.is_empty(),
        "repeated unparked parent turn end must emit no duplicate reconciliations: {repeat_child_events:?}"
    );
}

#[test]
fn spawn_metadata_fill_keeps_a_running_childs_turn_clocks() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("antigravity");
    let pane = PaneId::parse("tmux:%3").unwrap();
    let append_obs = |obs: &AgentLifecycleObservation, spawned: &[SpawnedSubagent]| {
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name: "PostToolUse",
                observation: obs,
                spawned_subagents: spawned,
            })
            .unwrap();
    };
    let mut parent = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent.pane_id = Some(pane.clone());
    append_obs(&parent, &[]);
    let mut child = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child")),
        LifecycleSignal::SubagentStarted,
    );
    child.parent_agent_id = Some(AgentSessionId::from("parent"));
    child.pane_id = Some(pane);
    append_obs(&child, &[]);
    let row = || {
        let snap = store.snapshot_cached().unwrap();
        find_agent(&snap.agents, "antigravity", &AgentSessionId::from("child"))
            .unwrap()
            .clone()
    };
    let opened = row();
    std::thread::sleep(std::time::Duration::from_millis(5));

    parent.signal = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    };
    let spawned = SpawnedSubagent {
        child_agent_id: AgentSessionId::from("child"),
        agent_name: Some("worker".to_owned()),
        role: Some("Runner".to_owned()),
        prompt: Some("run".to_owned()),
        model: None,
        usage: Default::default(),
        finished: false,
        interrupted: false,
    };
    append_obs(&parent, std::slice::from_ref(&spawned));
    let filled = row();
    assert_eq!(
        (
            filled.role.as_deref(),
            filled.status,
            filled.phase,
            filled.turn_started_at,
            filled.user_turn_started_at,
        ),
        (
            Some("Runner"),
            opened.status,
            opened.phase,
            opened.turn_started_at,
            opened.user_turn_started_at,
        ),
        "the metadata fill opens no turn"
    );
}

#[test]
fn parent_unparked_turn_end_clears_reconciled_child_background_shell_and_rests_parent() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("antigravity");
    let pane = PaneId::parse("tmux:%12").unwrap();
    let started_at = jiff::Timestamp::now();

    let append_obs =
        |obs: &AgentLifecycleObservation, event_name: &str, spawned: &[SpawnedSubagent]| {
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: kind.clone(),
                    event_name,
                    observation: obs,
                    spawned_subagents: spawned,
                })
                .unwrap()
        };

    let mut parent_start = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent_start.pane_id = Some(pane.clone());
    append_obs(&parent_start, "PreInvocation", &[]);

    for id in ["child-parked-shell", "child-settled-shell"] {
        let mut start = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::SubagentStarted,
        );
        start.parent_agent_id = Some(AgentSessionId::from("parent"));
        start.pane_id = Some(pane.clone());
        append_obs(&start, "PreInvocation", &[]);
    }

    let mut parked_shell = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-parked-shell")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
    );
    parked_shell.parent_agent_id = Some(AgentSessionId::from("parent"));
    parked_shell.background_shells = Some(crate::agents::BackgroundShellReport::Snapshot {
        shells: vec![crate::agents::BackgroundShell {
            id: "child-parked-shell/task-2".to_owned(),
            command: Some("sleep 90".to_owned()),
            description: None,
            started_at,
        }],
    });
    append_obs(&parked_shell, "Stop", &[]);

    let mut settled_shell = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-settled-shell")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    settled_shell.parent_agent_id = Some(AgentSessionId::from("parent"));
    settled_shell.background_shells = Some(crate::agents::BackgroundShellReport::Started {
        shell: crate::agents::BackgroundShell {
            id: "child-settled-shell/task-3".to_owned(),
            command: Some("sleep 90".to_owned()),
            description: None,
            started_at,
        },
    });
    append_obs(&settled_shell, "Stop", &[]);

    let unfinished = |id: &str| SpawnedSubagent {
        child_agent_id: AgentSessionId::from(id),
        agent_name: Some("rimz-control".to_owned()),
        role: Some("worker".to_owned()),
        prompt: Some("run".to_owned()),
        model: None,
        usage: Default::default(),
        finished: false,
        interrupted: false,
    };
    let returned = [
        unfinished("child-parked-shell"),
        unfinished("child-settled-shell"),
    ];
    let parent_rest = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let receipt = append_obs(&parent_rest, "RimzProviderRest", &returned);
    let reconciled: Vec<_> = receipt
        .events
        .iter()
        .filter(|event| event.agent_id.as_str() != "parent")
        .collect();
    assert_eq!(
        reconciled.len(),
        2,
        "both parked and shell-holding children must reconcile: {reconciled:?}"
    );

    let snap = store.snapshot_cached().unwrap();
    for id in ["child-parked-shell", "child-settled-shell"] {
        let child = find_agent(&snap.agents, "antigravity", &AgentSessionId::from(id)).unwrap();
        assert_eq!(child.status, AgentStatus::Success, "{id}");
        assert_eq!(child.phase, TurnPhase::Idle, "{id}");
        assert!(
            child.background_shells.is_empty(),
            "{id} must clear background_shells on reconciliation: {:?}",
            child.background_shells
        );
    }

    let repeat = append_obs(&parent_rest, "RimzProviderRest", &returned);
    let repeat_child_events: Vec<_> = repeat
        .events
        .iter()
        .filter(|event| event.agent_id.as_str() != "parent")
        .collect();
    assert!(
        repeat_child_events.is_empty(),
        "repeated rest report after shell clear must be idempotent: {repeat_child_events:?}"
    );
}

#[test]
fn hibernation_entry_fences_provider_end_and_owner_restamp_observations() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("sess-fenced");
    let pane: crate::ids::PaneId = "tmux:%4".parse().unwrap();
    let wrapper_owner = crate::store::runtime::process_owner(
        crate::pane::RuntimeOwnerKind::Agent,
        agent_id.as_str(),
        std::process::id(),
    );

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.pane_id = Some(pane.clone());
    reg.runtime_owner = Some(wrapper_owner.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    for stage in [
        crate::store::hibernate::Stage::Stopping,
        crate::store::hibernate::Stage::Hibernating,
    ] {
        crate::store::hibernate::record(
            store.paths(),
            crate::store::hibernate::Entry {
                kind: kind.clone(),
                agent_id: agent_id.clone(),
                pane_id: pane.clone(),
                since: jiff::Timestamp::UNIX_EPOCH,
                reclaimed_bytes: 0,
                wake_error: None,
                wake_retry: None,
                restart: None,
                stage,
                wrapper_pid: Some(std::process::id()),
                wrapper_start: None,
            },
        )
        .unwrap();

        let mut end_obs =
            AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Ended);
        end_obs.pane_id = Some(pane.clone());
        end_obs.runtime_owner = Some(crate::store::runtime::process_owner(
            crate::pane::RuntimeOwnerKind::Agent,
            agent_id.as_str(),
            999_999,
        ));
        let receipt = store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "room",
                agent_kind: kind.clone(),
                event_name: "SessionEnd",
                observation: &end_obs,
                spawned_subagents: &[],
            })
            .unwrap();
        assert!(
            receipt.fenced && receipt.events.is_empty(),
            "stage {stage:?} must fence provider SessionEnd without emitting events"
        );
        let row = store
            .runtime_projection(crate::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|a| a.agent_id == agent_id)
            .unwrap();
        assert_eq!(row.ended_at, None, "stage {stage:?} must not stamp ended");
        assert_eq!(
            row.runtime_owner,
            Some(wrapper_owner.clone()),
            "stage {stage:?} must not restamp runtime_owner"
        );
    }

    crate::store::hibernate::withdraw(store.paths(), &kind, &agent_id).unwrap();
    let end_obs = AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Ended);
    let receipt = store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionEnd",
            observation: &end_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(!receipt.fenced && !receipt.events.is_empty());
    let row = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|a| a.agent_id == agent_id)
        .unwrap();
    assert!(row.ended_at.is_some());
}

#[test]
fn plan_lifecycle_events_matches_store_writer_for_primary_derived_and_side_events() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("claude");
    let pane = PaneId::parse("tmux:%1").unwrap();
    let workspace_id = store.paths().workspace_id.clone();

    let mut parent_start = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent_start.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "UserPromptSubmit",
            observation: &parent_start,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut child_start = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child")),
        LifecycleSignal::SubagentStarted,
    );
    child_start.parent_agent_id = Some(AgentSessionId::from("parent"));
    child_start.launch.role = Some("Explore".to_owned());
    child_start.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SubagentStart",
            observation: &child_start,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut parent_ask = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::AwaitingInput {
            kind: crate::agents::AskKind::Permission,
            ask_id: Some(crate::ids::AskId::new()),
            detail: Some("Bash: ls".to_owned()),
            extra_questions: 0,
            native_key: Some("toolu_key".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    parent_ask.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "PermissionRequest",
            observation: &parent_ask,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut cursor = crate::store::snapshot::RollupCursor::new();
    let rollup = cursor.fold(store.paths()).unwrap();

    let mut wrong_key_tool = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child")),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("Read".to_owned()),
            native_key: Some("toolu_other".to_owned()),
            turn_id: None,
        },
    );
    wrong_key_tool.parent_agent_id = Some(AgentSessionId::from("parent"));
    wrong_key_tool.pane_id = Some(pane.clone());
    let wrong_plan = crate::store::writer::plan_lifecycle_events(
        &workspace_id,
        &AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "PostToolUse",
            observation: &wrong_key_tool,
            spawned_subagents: &[],
        },
        &rollup.agents,
        false,
        |_| None,
    );
    assert_eq!(wrong_plan.events.len(), 1);
    assert_eq!(wrong_plan.events[0].agent_id.as_deref(), Some("child"));

    let mut matching_key_tool = wrong_key_tool;
    matching_key_tool.signal = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: Some("Bash".to_owned()),
        native_key: Some("toolu_key".to_owned()),
        turn_id: None,
    };
    let matching_plan = crate::store::writer::plan_lifecycle_events(
        &workspace_id,
        &AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "PostToolUse",
            observation: &matching_key_tool,
            spawned_subagents: &[],
        },
        &rollup.agents,
        false,
        |_| None,
    );
    assert_eq!(matching_plan.events.len(), 2);
    assert_eq!(matching_plan.events[0].agent_id.as_deref(), Some("child"));
    assert_eq!(matching_plan.events[1].agent_id.as_deref(), Some("parent"));
    assert!(!matching_plan.events[1].is_state_snapshot);
    assert!(matches!(
        matching_plan.events[1].envelope.kind(),
        crate::store::event::EventKind::AgentLifecycle(payload)
            if payload.event_name.as_deref() == Some("SubagentAskAnswered")
    ));
    assert!(matches!(
        matching_plan.events[1].signal,
        LifecycleSignal::ToolUsed {
            native_key: Some(ref key),
            ..
        } if key == "toolu_key"
    ));

    let mut parent_end = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    parent_end.pane_id = Some(pane.clone());
    let spawned = [SpawnedSubagent {
        child_agent_id: AgentSessionId::from("child"),
        agent_name: None,
        role: None,
        prompt: None,
        model: None,
        usage: Default::default(),
        finished: true,
        interrupted: false,
    }];
    let reconcile_plan = crate::store::writer::plan_lifecycle_events(
        &workspace_id,
        &AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "Stop",
            observation: &parent_end,
            spawned_subagents: &spawned,
        },
        &rollup.agents,
        false,
        |_| None,
    );
    assert_eq!(reconcile_plan.events.len(), 2);
    assert_eq!(reconcile_plan.events[0].agent_id.as_deref(), Some("parent"));
    assert_eq!(reconcile_plan.events[1].agent_id.as_deref(), Some("child"));
    assert!(matches!(
        reconcile_plan.events[1].envelope.kind(),
        crate::store::event::EventKind::AgentLifecycle(payload)
            if payload.event_name.as_deref() == Some("SubagentReconciled")
    ));
    assert_eq!(
        reconcile_plan.events[1].signal,
        LifecycleSignal::SubagentStopped { errored: false }
    );
    assert!(!reconcile_plan.events[1].reconciled_interrupted);

    let interrupted_spawned = [SpawnedSubagent {
        interrupted: true,
        ..spawned[0].clone()
    }];
    let interrupted_plan = crate::store::writer::plan_lifecycle_events(
        &workspace_id,
        &AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "Stop",
            observation: &parent_end,
            spawned_subagents: &interrupted_spawned,
        },
        &rollup.agents,
        false,
        |_| None,
    );
    assert_eq!(interrupted_plan.events.len(), 2);
    assert!(!interrupted_plan.events[0].reconciled_interrupted);
    assert!(interrupted_plan.events[1].reconciled_interrupted);

    let mut side = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("side-1")),
        LifecycleSignal::Registered,
    );
    side.origin = Some(SessionOrigin::SideConversation);
    side.pane_id = Some(pane);
    let side_first = crate::store::writer::plan_lifecycle_events(
        &workspace_id,
        &AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &side,
            spawned_subagents: &[],
        },
        &rollup.agents,
        rollup.is_side_session(&AgentSessionId::from("side-1")),
        |_| None,
    );
    assert_eq!(side_first.events.len(), 1);
    assert_eq!(
        side_first.events[0].origin,
        Some(SessionOrigin::SideConversation)
    );
    assert!(side_first.receipt.side_conversation.is_some());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &side,
            spawned_subagents: &[],
        })
        .unwrap();
    let rollup_after_side = cursor.fold(store.paths()).unwrap();
    assert!(rollup_after_side.is_side_session(&AgentSessionId::from("side-1")));
    let side_known = crate::store::writer::plan_lifecycle_events(
        &workspace_id,
        &AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind,
            event_name: "TurnStarted",
            observation: &side,
            spawned_subagents: &[],
        },
        &rollup_after_side.agents,
        rollup_after_side.is_side_session(&AgentSessionId::from("side-1")),
        |_| None,
    );
    assert!(side_known.events.is_empty());
    assert!(side_known.receipt.side_conversation.is_some());
}

#[test]
fn antigravity_child_post_tool_use_at_same_step_does_not_close_parent_ask() {
    let (_dir, store) = test_store();
    let home = tempfile::tempdir().unwrap();
    let workspace_id = store.paths().workspace_id.clone();
    let pane = PaneId::parse("tmux:%1").unwrap();
    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    let kind = adapter.spec().kind_id();

    let parent_id = "11111111-1111-4111-8111-111111111111";
    let child_id = "22222222-2222-4222-8222-222222222222";
    let parent_transcript = home
        .path()
        .join(".gemini/antigravity-cli/brain")
        .join(parent_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(parent_transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &parent_transcript,
        format!(
            "{}\n",
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-12-12T00:00:01Z",
                "tool_calls": [{"name": "run_command", "args": {}}]
            })
        ),
    )
    .unwrap();
    let env =
        std::collections::BTreeMap::from([("HOME".to_owned(), home.path().display().to_string())]);

    let mut parent_start = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(parent_id)),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent_start.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "PreInvocation",
            observation: &parent_start,
            spawned_subagents: &[],
        })
        .unwrap();

    let parent_ask_decoded = adapter
        .decode_hook(
            crate::agents::PROVIDER_PERMISSION_ASK_EVENT,
            &serde_json::json!({
                "conversation_id": parent_id,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
            &env,
        )
        .unwrap();
    let mut parent_ask = parent_ask_decoded.lifecycle().unwrap().clone();
    parent_ask.pane_id = Some(pane.clone());
    if let LifecycleSignal::AwaitingInput { ask_id, .. } = &mut parent_ask.signal {
        *ask_id = Some(crate::ids::AskId::new());
    }
    assert!(matches!(
        parent_ask.signal,
        LifecycleSignal::AwaitingInput {
            ask_id: Some(_),
            native_key: Some(ref key),
            ..
        } if key == "11111111-1111-4111-8111-111111111111:step:2"
    ));
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: crate::agents::PROVIDER_PERMISSION_ASK_EVENT,
            observation: &parent_ask,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut child_start = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(child_id)),
        LifecycleSignal::SubagentStarted,
    );
    child_start.parent_agent_id = Some(AgentSessionId::from(parent_id));
    child_start.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "PreInvocation",
            observation: &child_start,
            spawned_subagents: &[],
        })
        .unwrap();

    let child_post_decoded = adapter
        .decode_hook(
            "PostToolUse:mutating",
            &serde_json::json!({
                "conversationId": child_id,
                "workspacePaths": ["/workspace/project"],
                "stepIdx": 2,
                "toolCall": {"name": "run_command"},
            }),
            &env,
        )
        .unwrap();
    let mut child_post = child_post_decoded.lifecycle().unwrap().clone();
    child_post.parent_agent_id = Some(AgentSessionId::from(parent_id));
    child_post.pane_id = Some(pane);
    assert!(matches!(
        child_post.signal,
        LifecycleSignal::ToolUsed {
            native_key: Some(ref key),
            ..
        } if key == "22222222-2222-4222-8222-222222222222:step:2"
    ));

    let mut cursor = crate::store::snapshot::RollupCursor::new();
    let rollup = cursor.fold(store.paths()).unwrap().agents;
    let plan = crate::store::writer::plan_lifecycle_events(
        &workspace_id,
        &AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "PostToolUse:mutating",
            observation: &child_post,
            spawned_subagents: &[],
        },
        &rollup,
        false,
        |_| None,
    );
    assert_eq!(plan.events.len(), 1);
    assert_eq!(plan.events[0].agent_id.as_deref(), Some(child_id));
    assert!(
        plan.events.iter().all(|event| {
            !matches!(
                event.envelope.kind(),
                EventKind::AgentLifecycle(payload)
                    if payload.event_name.as_deref() == Some("SubagentAskAnswered")
            )
        }),
        "child PostToolUse at same step index must not derive SubagentAskAnswered for parent"
    );

    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind,
            event_name: "PostToolUse:mutating",
            observation: &child_post,
            spawned_subagents: &[],
        })
        .unwrap();
    let snapshot = store.snapshot_cached().unwrap();
    let parent = find_agent(
        &snapshot.agents,
        "antigravity",
        &AgentSessionId::from(parent_id),
    )
    .expect("parent row");
    assert_eq!(parent.status, AgentStatus::Waiting);
    assert_eq!(
        parent
            .open_ask
            .as_ref()
            .and_then(|ask| ask.native_key.as_deref()),
        Some("11111111-1111-4111-8111-111111111111:step:2")
    );
}

#[test]
fn opener_captures_two_fact_evidence_for_all_kinds_and_close_activates_without_resampling() {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy};
    use crate::agents::context::{AgentContext, AgentTokenUsage};
    use crate::store::agent_context;

    let sess = AgentSessionId::from("sess-1");
    let pre_call = CallSplit::new(Some(2_052), Some(0), Some(8_075), Some(14)).unwrap();
    let post_call = CallSplit::new(Some(1_000), Some(0), Some(2_000), Some(50)).unwrap();

    for kind in ["antigravity", "claude", "kimi", "copilot"] {
        let (_dir, store) = test_store();
        let write_reading = |reading: ContextReading, observed_at: jiff::Timestamp| {
            let tokens =
                AgentTokenUsage::from_reading(reading).with_context_window(Some(1_000_000));
            let ctx = AgentContext {
                tokens: Some(tokens),
                ..AgentContext::new(kind, observed_at)
            };
            agent_context::write(store.runtime_paths(), kind, "sess-1", &ctx, None, false).unwrap();
        };
        let append = |event_name: &str, signal: LifecycleSignal| {
            let mut obs = AgentLifecycleObservation::new(Some(sess.clone()), signal);
            obs.worktree_path = Some("/repo".to_owned());
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "room",
                    agent_kind: AgentKind::new_unchecked(kind),
                    event_name,
                    observation: &obs,
                    spawned_subagents: &[],
                })
                .unwrap();
        };

        let t1 = jiff::Timestamp::from_second(1_000).unwrap();
        write_reading(
            ContextReading::provider_and_call(Occupancy::tokens(14_383), pre_call, t1),
            t1,
        );
        append(
            "TurnStarted",
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        append("PreCompact", LifecycleSignal::Compacting);

        let opener_params = store.read_events().unwrap().last().unwrap().params_value();
        assert_eq!(
            opener_params["compaction_evidence"]["occupancy_tokens"],
            serde_json::json!(14_383),
            "{kind}"
        );
        assert_eq!(
            opener_params["compaction_evidence"]["call"]["cache_read_input_tokens"],
            serde_json::json!(8_075),
            "{kind}"
        );
        assert_eq!(opener_params.get("retired_context_tokens"), None, "{kind}");

        let t2 = jiff::Timestamp::from_second(1_010).unwrap();
        write_reading(
            ContextReading::provider_and_call(Occupancy::tokens(4_500), post_call, t2),
            t2,
        );
        append(
            "PostCompact",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            },
        );
        let close_params = store.read_events().unwrap().last().unwrap().params_value();
        assert_eq!(
            close_params.get("retired_context_tokens"),
            Some(&serde_json::json!(14_383)),
            "{kind}: close must write legacy retired_context_tokens from opener evidence"
        );

        let snap = store.snapshot_cached().unwrap();
        let row = find_agent(&snap.agents, kind, &sess).expect("row");
        assert_eq!(row.retired_context_tokens, Some(14_383), "{kind}");
        assert_eq!(
            row.retired_reading,
            RetiredReadings::from_pair(
                RetiredReading::from_reading(ContextReading::provider_and_call(
                    Occupancy::tokens(14_383),
                    pre_call,
                    t1,
                )),
                None,
            ),
            "{kind}"
        );
        assert_eq!(
            row.context_fill()
                .filter(|fill| fill.is_measured())
                .and_then(ContextFill::tokens),
            Some(4_500),
            "{kind}: close must not resample the fresh post-compaction sidecar"
        );
    }
}

#[test]
fn claude_echo_lowering_bracket_still_activates_opener_evidence_at_post_compact() {
    use crate::agents::context::reading::{CallSplit, ContextFill, ContextReading};
    use crate::agents::context::{AgentContext, AgentTokenUsage};
    use crate::store::agent_context;

    let (_dir, store) = test_store();
    let sess = AgentSessionId::from("sess-claude-order");
    let stale_call = CallSplit::new(Some(4_000), Some(0), Some(60_000), Some(90)).unwrap();
    let t1 = jiff::Timestamp::from_second(1_000).unwrap();
    let tokens = AgentTokenUsage::from_reading(ContextReading::from_call(stale_call, t1))
        .with_context_window(Some(200_000));
    let ctx = AgentContext {
        tokens: Some(tokens),
        ..AgentContext::new("claude", t1)
    };
    agent_context::write(
        store.runtime_paths(),
        "claude",
        sess.as_str(),
        &ctx,
        None,
        false,
    )
    .unwrap();

    let append = |event_name: &str, signal: LifecycleSignal| {
        let mut obs = AgentLifecycleObservation::new(Some(sess.clone()), signal);
        obs.worktree_path = Some("/repo".to_owned());
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "room",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name,
                observation: &obs,
                spawned_subagents: &[],
            })
            .unwrap();
    };

    append(
        "UserPromptSubmit",
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    append("PreCompact", LifecycleSignal::Compacting);
    append(
        "SessionStart",
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: true,
        },
    );
    append(
        "PostCompact",
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
    );

    let close_params = store.read_events().unwrap().last().unwrap().params_value();
    assert_eq!(
        close_params.get("retired_context_tokens"),
        Some(&serde_json::json!(64_000))
    );
    let snap = store.snapshot_cached().unwrap();
    let row = find_agent(&snap.agents, "claude", &sess).expect("row");
    assert_eq!(row.retired_context_tokens, Some(64_000));
    assert_eq!(row.context_fill(), None);

    let fresh_call = CallSplit::new(Some(2_000), Some(0), Some(10_000), Some(30)).unwrap();
    let t2 = jiff::Timestamp::from_second(1_010).unwrap();
    let fresh_ctx = AgentContext {
        tokens: Some(
            AgentTokenUsage::from_reading(ContextReading::from_call(fresh_call, t2))
                .with_context_window(Some(200_000)),
        ),
        ..AgentContext::new("claude", t2)
    };
    agent_context::write(
        store.runtime_paths(),
        "claude",
        sess.as_str(),
        &fresh_ctx,
        None,
        false,
    )
    .unwrap();
    let snap = store.snapshot_cached().unwrap();
    let row = find_agent(&snap.agents, "claude", &sess).expect("row");
    assert_eq!(
        row.context_fill()
            .filter(|fill| fill.is_measured())
            .and_then(ContextFill::tokens),
        Some(12_000)
    );
}

#[test]
fn second_compacting_inside_open_bracket_does_not_resample_sidecar() {
    use crate::agents::context::reading::{
        ContextFill, ContextReading, Occupancy, OccupancyMeasure,
    };
    use crate::agents::context::{AgentContext, AgentTokenUsage};
    use crate::store::agent_context;

    let (_dir, store) = test_store();
    let sess = AgentSessionId::from("sess-nested-opener");
    let write_tokens = |tokens: u64, secs: i64| {
        let at = jiff::Timestamp::from_second(secs).unwrap();
        let ctx = AgentContext {
            tokens: Some(
                AgentTokenUsage::from_reading(ContextReading::occupancy_only(
                    Occupancy::tokens(tokens),
                    OccupancyMeasure::ProviderFigure,
                    at,
                ))
                .with_context_window(Some(200_000)),
            ),
            ..AgentContext::new("antigravity", at)
        };
        agent_context::write(
            store.runtime_paths(),
            "antigravity",
            sess.as_str(),
            &ctx,
            None,
            false,
        )
        .unwrap();
    };
    let append = |event_name: &str, signal: LifecycleSignal| {
        let mut obs = AgentLifecycleObservation::new(Some(sess.clone()), signal);
        obs.worktree_path = Some("/repo".to_owned());
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "room",
                agent_kind: AgentKind::new_unchecked("antigravity"),
                event_name,
                observation: &obs,
                spawned_subagents: &[],
            })
            .unwrap();
    };

    write_tokens(40_000, 1_000);
    append(
        "PreInvocation",
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    append("PreInvocation", LifecycleSignal::Compacting);

    write_tokens(12_000, 1_005);
    append("PreInvocation", LifecycleSignal::Compacting);
    let second_opener = store.read_events().unwrap().last().unwrap().params_value();
    assert_eq!(second_opener.get("compaction_evidence"), None);

    append(
        "Stop",
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
    );
    let snap = store.snapshot_cached().unwrap();
    let row = find_agent(&snap.agents, "antigravity", &sess).expect("row");
    assert_eq!(row.retired_context_tokens, Some(40_000));
    assert_eq!(
        row.context_fill()
            .filter(|fill| fill.is_measured())
            .and_then(ContextFill::tokens),
        Some(12_000)
    );
}

#[test]
fn call_kind_child_bare_total_on_ingress_never_becomes_window_occupancy() {
    use crate::sidebar::test_support::pane;
    use crate::store::snapshot::SubAgentTokens;

    let (dir, store) = test_store();
    let cwd = dir.path().to_string_lossy().into_owned();
    let pi_stop = crate::agents::definition_by_kind("pi")
        .expect("pi definition")
        .decode_hook(
            "subagent_stopped",
            &serde_json::json!({
                "session_id": "pi-parent",
                "cwd": cwd,
                "subagent_id": "run-1#0",
                "subagent_label": "scout",
                "subagent_source": "pi-session",
                "errored": false,
                "total_tokens": 1_234
            }),
            &std::collections::BTreeMap::new(),
        )
        .expect("pi subagent_stopped decodes")
        .lifecycle()
        .cloned()
        .expect("pi lifecycle observation");
    let mut pi_parent = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("pi-parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    pi_parent.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "p1"));
    pi_parent.worktree_path = Some(cwd.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: AgentKind::new_unchecked("pi"),
            event_name: "before_agent_start",
            observation: &pi_parent,
            spawned_subagents: &[],
        })
        .unwrap();
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: AgentKind::new_unchecked("pi"),
            event_name: "subagent_stopped",
            observation: &pi_stop,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut codex_parent = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("codex-parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    codex_parent.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "p2"));
    codex_parent.worktree_path = Some(cwd.clone());
    let mut codex_child = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("codex-child")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    codex_child.parent_agent_id = Some(AgentSessionId::from("codex-parent"));
    codex_child.usage = serde_json::from_value(serde_json::json!({
        "total_tokens": 12_000,
        "run_total_tokens": 22_116,
    }))
    .unwrap();
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: AgentKind::new_unchecked("codex"),
            event_name: "UserPromptSubmit",
            observation: &codex_parent,
            spawned_subagents: &[],
        })
        .unwrap();
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: AgentKind::new_unchecked("codex"),
            event_name: "Stop",
            observation: &codex_child,
            spawned_subagents: &[],
        })
        .unwrap();

    let snap = store
        .snapshot_cached()
        .unwrap()
        .with_live_panes(vec![pane("p1", "pi", &cwd), pane("p2", "codex", &cwd)]);
    let pi_child = snap
        .rows()
        .find(|row| row.id == "pi-parent")
        .expect("pi parent row")
        .sub_agents()
        .iter()
        .find(|child| child.id == "run-1#0")
        .expect("pi child");
    assert_eq!(pi_child.tokens, None);

    let codex_child = snap
        .rows()
        .find(|row| row.id == "codex-parent")
        .expect("codex parent row")
        .sub_agents()
        .iter()
        .find(|child| child.id == "codex-child")
        .expect("codex child");
    assert_eq!(codex_child.tokens, Some(SubAgentTokens::Total(22_116)));
}

#[test]
fn tool_used_carrying_reading_cleared_is_appended_and_preserved_by_ingress() {
    let (_dir, store) = test_store();
    let sess = AgentSessionId::from("sess-tool-clear");

    let mut start = AgentLifecycleObservation::new(
        Some(sess.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    start.usage = crate::agents::AgentUsageSummary::from_reading(
        crate::agents::context::reading::ContextReading::from_call(
            crate::agents::context::reading::CallSplit::new(
                Some(3_000),
                None,
                Some(7_000),
                Some(50),
            )
            .unwrap(),
            jiff::Timestamp::UNIX_EPOCH,
        ),
    );
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: AgentKind::new_unchecked("qwen"),
            event_name: "BeforeAgent",
            observation: &start,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut clear_tool = AgentLifecycleObservation::new(
        Some(sess.clone()),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
    );
    clear_tool.usage = crate::agents::AgentUsageSummary::cleared();
    let receipt = store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: AgentKind::new_unchecked("qwen"),
            event_name: "AfterTool",
            observation: &clear_tool,
            spawned_subagents: &[],
        })
        .unwrap();

    assert!(receipt.primary_event_id.is_some());
    let events = store.read_events().unwrap();
    let last_params = events.last().expect("cleared event").params_value();
    assert_eq!(
        last_params.get("reading_cleared"),
        Some(&serde_json::json!(true))
    );
    let snap = store.snapshot_cached().unwrap();
    let agent = snap
        .agents
        .iter()
        .find(|agent| agent.kind.as_str() == "qwen" && agent.agent_id == sess)
        .expect("qwen row");
    assert_eq!(agent.usage.reading(), None);
}

#[test]
fn reconciliation_preserves_stored_child_outcome_and_invents_none() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("deepseek");
    let pane = PaneId::from_parts(MuxName::Tmux, "%1");
    let mut parent = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind.clone(),
            event_name: "turn_start",
            observation: &parent,
            spawned_subagents: &[],
        })
        .unwrap();

    for (child_id, stop_outcome) in [
        (
            "child-cancelled",
            Some(crate::agents::SubagentOutcome::Cancelled),
        ),
        ("child-unreported", None),
        ("child-open", None),
    ] {
        let mut start = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(child_id)),
            LifecycleSignal::SubagentStarted,
        );
        start.parent_agent_id = Some(AgentSessionId::from("parent"));
        start.task = Some(child_id.to_owned());
        start.launch.model = Some("old-model".to_owned());
        start.pane_id = Some(pane.clone());
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: kind.clone(),
                event_name: "subagent_start",
                observation: &start,
                spawned_subagents: &[],
            })
            .unwrap();
        if child_id != "child-open" {
            let mut stop = AgentLifecycleObservation::new(
                Some(AgentSessionId::from(child_id)),
                LifecycleSignal::SubagentStopped { errored: false },
            );
            stop.parent_agent_id = Some(AgentSessionId::from("parent"));
            stop.subagent_outcome = stop_outcome;
            stop.pane_id = Some(pane.clone());
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: kind.clone(),
                    event_name: "subagent_end",
                    observation: &stop,
                    spawned_subagents: &[],
                })
                .unwrap();
        }
    }

    parent.signal = LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    };
    let spawned: Vec<SpawnedSubagent> = ["child-cancelled", "child-unreported", "child-open"]
        .into_iter()
        .map(|child_id| SpawnedSubagent {
            child_agent_id: AgentSessionId::from(child_id),
            agent_name: Some(child_id.to_owned()),
            role: Some("coder".to_owned()),
            prompt: Some("task".to_owned()),
            model: Some("new-model".to_owned()),
            usage: crate::agents::AgentUsageSummary::default().with_run_total_tokens(Some(42)),
            finished: true,
            interrupted: false,
        })
        .collect();
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind.clone(),
            event_name: "tool_end",
            observation: &parent,
            spawned_subagents: &spawned,
        })
        .unwrap();

    let snap = store.snapshot_cached().unwrap();
    let outcome_of = |id: &str| {
        snap.agents
            .iter()
            .find(|agent| agent.agent_id == id)
            .expect("child agent")
            .subagent_outcome
    };
    assert_eq!(
        outcome_of("child-cancelled"),
        Some(crate::agents::SubagentOutcome::Cancelled)
    );
    assert_eq!(outcome_of("child-unreported"), None);
    assert_eq!(outcome_of("child-open"), None);
}

#[test]
fn hibernation_fence_bypasses_parse_cache_under_workspace_lock() {
    use std::io::Write as _;

    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("sess-hib-cache");
    let pane = PaneId::parse("tmux:%17").unwrap();

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.pane_id = Some(pane.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    crate::store::hibernate::record(
        store.paths(),
        crate::store::hibernate::Entry {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            pane_id: pane.clone(),
            since: jiff::Timestamp::UNIX_EPOCH,
            reclaimed_bytes: 0,
            wake_error: None,
            wake_retry: None,
            restart: None,
            stage: crate::store::hibernate::Stage::Hibernating,
            wrapper_pid: Some(std::process::id()),
            wrapper_start: None,
        },
    )
    .unwrap();
    let path = &store.paths().hibernation;
    let populated = std::fs::read(path).unwrap();
    let mut empty = br#"{"version":1,"entries":[]}"#.to_vec();
    assert!(empty.len() <= populated.len());
    empty.resize(populated.len(), b' ');
    std::fs::write(path, &empty).unwrap();

    assert!(crate::store::hibernate::read_cached(store.paths()).is_empty());
    let mtime = std::fs::metadata(path).unwrap().modified().unwrap();
    let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.write_all(&populated).unwrap();
    file.set_modified(mtime).unwrap();
    drop(file);
    assert!(
        crate::store::hibernate::read_cached(store.paths()).is_empty(),
        "parse cache must remain warm across same-inode same-len same-mtime rewrite"
    );

    let mut end_obs =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Ended);
    end_obs.pane_id = Some(pane);
    let receipt = store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind,
            event_name: "SessionEnd",
            observation: &end_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        receipt.fenced && receipt.events.is_empty(),
        "writer fence must bypass parse cache and read hibernation record from disk"
    );
}

#[test]
fn restart_hibernation_fence_allows_pre_order_ingress_and_fences_post_order_and_plain_entries() {
    let (_dir, store) = test_store();
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("sess-restart-fence");
    let pane = PaneId::parse("tmux:%21").unwrap();
    let t0 = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let t_prompt = jiff::Timestamp::from_second(1_700_000_010).unwrap();
    let t_order = jiff::Timestamp::from_second(1_700_000_020).unwrap();
    let t_stop = jiff::Timestamp::from_second(1_700_000_015).unwrap();
    let t_end = jiff::Timestamp::from_second(1_700_000_025).unwrap();

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.pane_id = Some(pane.clone());
    store
        .for_hook_ingress(EventId::new(), t0)
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    let restart_entry = |stage, since| crate::store::hibernate::Entry {
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane.clone(),
        since,
        reclaimed_bytes: 0,
        wake_error: None,
        wake_retry: None,
        restart: Some(crate::agents::state::RestartOrder {
            ordered_at: t_order,
            tried: false,
            account: None,
            continue_session: false,
            no_continue: false,
            run: None,
            abandons_run: None,
            unbriefed: false,
        }),
        stage,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: None,
    };

    crate::store::hibernate::record(
        store.paths(),
        restart_entry(crate::store::hibernate::Stage::Stopping, t_order),
    )
    .unwrap();

    let mut start_obs = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    start_obs.pane_id = Some(pane.clone());
    let pre_order_stopping = store
        .for_hook_ingress(EventId::new(), t_prompt)
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "UserPromptSubmit",
            observation: &start_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        !pre_order_stopping.fenced && !pre_order_stopping.events.is_empty(),
        "pre-order hook must not be fenced under Stopping"
    );

    crate::store::hibernate::record(
        store.paths(),
        restart_entry(crate::store::hibernate::Stage::Hibernating, t_end),
    )
    .unwrap();

    let mut stop_obs = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    stop_obs.pane_id = Some(pane.clone());
    let pre_order_hibernating = store
        .for_hook_ingress(EventId::new(), t_stop)
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "Stop",
            observation: &stop_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        !pre_order_hibernating.fenced && !pre_order_hibernating.events.is_empty(),
        "pre-order hook must not be fenced after transition to Hibernating"
    );

    let mut end_obs =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Ended);
    end_obs.pane_id = Some(pane.clone());
    let t_between = jiff::Timestamp::from_second(1_700_000_022).unwrap();
    let between_order_and_hibernating_since = store
        .for_hook_ingress(EventId::new(), t_between)
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionEnd",
            observation: &end_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        between_order_and_hibernating_since.fenced
            && between_order_and_hibernating_since.events.is_empty(),
        "hook captured between ordered_at and a later Hibernating since must remain fenced"
    );
    let post_order = store
        .for_hook_ingress(EventId::new(), t_end)
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionEnd",
            observation: &end_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        post_order.fenced && post_order.events.is_empty(),
        "post-order shutdown hook must remain fenced"
    );

    let direct_no_ingress = store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "SessionEnd",
            observation: &end_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        direct_no_ingress.fenced && direct_no_ingress.events.is_empty(),
        "direct non-ingress lifecycle append must remain fenced"
    );

    let t_earlier_sleep = jiff::Timestamp::from_second(1_700_000_005).unwrap();
    crate::store::hibernate::record(
        store.paths(),
        restart_entry(crate::store::hibernate::Stage::Hibernating, t_earlier_sleep),
    )
    .unwrap();
    let during_prior_sleep = store
        .for_hook_ingress(EventId::new(), t_prompt)
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "UserPromptSubmit",
            observation: &start_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        during_prior_sleep.fenced && during_prior_sleep.events.is_empty(),
        "restarting an already-hibernating entry must keep fencing from entry.since"
    );

    crate::store::hibernate::record(
        store.paths(),
        crate::store::hibernate::Entry {
            restart: None,
            ..restart_entry(crate::store::hibernate::Stage::Hibernating, t_order)
        },
    )
    .unwrap();
    let plain_hibernation = store
        .for_hook_ingress(EventId::new(), t_prompt)
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind,
            event_name: "UserPromptSubmit",
            observation: &start_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        plain_hibernation.fenced && plain_hibernation.events.is_empty(),
        "plain hibernation without restart order must stay unconditionally fenced"
    );
}
