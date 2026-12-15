use super::*;
use std::path::Path;
use std::time::Duration;

use crate::agents::{AgentState, LifecycleSignal, PermissionMode, ToolEffect};
use crate::ids::{AgentKind, MuxName, WorkspaceId};
use crate::pane::PaneRef;
use crate::store::run::CancelReason;
use tempfile::tempdir;

fn setup() -> (tempfile::TempDir, StatePaths, RunRecord) {
    setup_for("claude")
}

fn setup_for(kind: &str) -> (tempfile::TempDir, StatePaths, RunRecord) {
    let dir = tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let record = RunRecord::new(
        workspace_id,
        AgentKind::new_unchecked(kind),
        PermissionMode::Auto,
        "go".to_owned(),
        Path::new("/tmp/rimz-run").to_path_buf(),
    );
    create(&paths, &record).unwrap();
    (dir, paths, record)
}

/// Runtime paths beside a `setup` run's state, for a transition that reads spend.
fn runtime_for(paths: &StatePaths) -> RuntimePaths {
    RuntimePaths::for_state_under(paths, &paths.root.join("rt"))
}

#[test]
fn session_lifecycle_keeps_hooks_open_and_follows_conversation_rows() {
    use crate::store::run::RunLifecycle;

    let (_dir, paths, mut record) = setup();
    record.lifecycle = RunLifecycle::Session;
    create(&paths, &record).unwrap();
    let mut outcomes = Vec::new();
    for (index, signal) in [
        LifecycleSignal::Registered,
        turn_end("unused").signal,
        LifecycleSignal::TurnInterrupted { turn_id: None },
        LifecycleSignal::Ended,
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
    ]
    .into_iter()
    .enumerate()
    {
        let id = AgentSessionId::from(format!("session-{index}"));
        let mut observation = AgentLifecycleObservation::new(Some(id.clone()), signal);
        observation.transcript_path = Some(format!("/tmp/transcript-{index}"));
        let terminal = record_lifecycle(
            &paths,
            &record.run_id,
            "claude",
            &observation,
            Some(format!("answer-{index}")),
            || Some(OwedWake::Wait),
        )
        .unwrap();
        let stored = load(&paths, &record.run_id).unwrap();
        outcomes.push((
            terminal.is_none(),
            stored.status,
            stored.agent_id == Some(id),
            stored.transcript_path == observation.transcript_path,
            stored.parked_at,
        ));
    }
    assert_eq!(
        outcomes,
        vec![(true, RunStatus::Running, true, true, None); 5]
    );
    record_assistant_message(
        &paths,
        &record.run_id,
        "claude",
        &"new-row".into(),
        "latest".into(),
    )
    .unwrap();
    let stored = load(&paths, &record.run_id).unwrap();
    assert_eq!(stored.last_message.as_deref(), Some("latest"));
    assert_eq!(stored.agent_id, Some("new-row".into()));
}

#[test]
fn session_terminal_hooks_never_reopen_a_finished_run() {
    let (_dir, paths, mut record) = setup();
    record.lifecycle = crate::store::run::RunLifecycle::Session;
    record.subagent = true;
    let mut outcomes = Vec::new();
    for status in [RunStatus::Completed, RunStatus::Canceled, RunStatus::Failed] {
        record.status = status;
        create(&paths, &record).unwrap();
        let observation = AgentLifecycleObservation::new(Some("later".into()), turn_started());
        record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
            None
        })
        .unwrap();
        outcomes.push(load(&paths, &record.run_id).unwrap().status);
    }
    assert_eq!(
        outcomes,
        [RunStatus::Completed, RunStatus::Canceled, RunStatus::Failed]
    );
}

#[test]
fn run_lifecycle_defaults_to_turn_without_changing_legacy_bytes() {
    use crate::store::run::RunLifecycle;

    let (_dir, _paths, record) = setup();
    let legacy = serde_json::to_string(&record).unwrap();
    assert!(!legacy.contains("lifecycle"));
    let loaded: RunRecord = serde_json::from_str(&legacy).unwrap();
    assert_eq!(loaded.lifecycle, RunLifecycle::Turn);
    assert_eq!(serde_json::to_string(&loaded).unwrap(), legacy);
    let mut session = record;
    session.lifecycle = RunLifecycle::Session;
    let encoded = serde_json::to_value(session).unwrap();
    assert_eq!(encoded["lifecycle"], "session");
}

#[test]
fn session_exit_settles_once_without_capturing_a_registered_run() {
    use crate::store::run::RunLifecycle;

    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    record.lifecycle = RunLifecycle::Session;
    let mut outcomes = Vec::new();
    for status in [
        RunStatus::Pending,
        RunStatus::Running,
        RunStatus::Canceled,
        RunStatus::Completed,
    ] {
        record.status = status;
        create(&paths, &record).unwrap();
        let mut captures = 0;
        let settled = settle_session_exit(&store, &record.run_id, None, || {
            captures += 1;
            Some("never registered".into())
        })
        .unwrap();
        let stored = load(&paths, &record.run_id).unwrap();
        outcomes.push((
            settled.is_some(),
            stored.status,
            captures,
            stored.failure_tail,
        ));
    }
    assert_eq!(
        outcomes,
        vec![
            (true, RunStatus::Failed, 1, Some("never registered".into())),
            (true, RunStatus::Completed, 0, None),
            (false, RunStatus::Canceled, 0, None),
            (false, RunStatus::Completed, 0, None),
        ]
    );
}

#[test]
fn session_exit_fails_a_registered_session_that_was_not_at_rest() {
    use crate::store::run::RunLifecycle;

    let ended = |parked_on_background| LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background,
        turn_id: None,
    };
    let rested = || vec![LifecycleSignal::Registered, turn_started(), ended(false)];
    let then = |mut signals: Vec<LifecycleSignal>, more: Vec<LifecycleSignal>| {
        signals.extend(more);
        signals
    };
    let mut actual = Vec::new();
    for (case, signals) in [
        ("before its first turn", vec![LifecycleSignal::Registered]),
        (
            "turn open",
            vec![LifecycleSignal::Registered, turn_started()],
        ),
        (
            "asking",
            vec![
                LifecycleSignal::Registered,
                turn_started(),
                LifecycleSignal::AwaitingInput {
                    kind: crate::agents::AskKind::Question,
                    ask_id: None,
                    detail: None,
                    extra_questions: 0,
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                },
            ],
        ),
        ("clean rest", rested()),
        (
            "re-registered at rest",
            then(rested(), vec![LifecycleSignal::Registered]),
        ),
        (
            "compaction closed at rest",
            then(
                rested(),
                vec![
                    LifecycleSignal::Compacting,
                    LifecycleSignal::CompactionEnded {
                        auto: Some(false),
                        failed: false,
                        echo: false,
                    },
                ],
            ),
        ),
        (
            "compaction close with no open bracket",
            then(
                rested(),
                vec![LifecycleSignal::CompactionEnded {
                    auto: None,
                    failed: false,
                    echo: false,
                }],
            ),
        ),
        (
            "parked on background work",
            vec![LifecycleSignal::Registered, turn_started(), ended(true)],
        ),
        (
            "prompt into a parked row",
            vec![
                LifecycleSignal::Registered,
                turn_started(),
                ended(true),
                turn_started(),
            ],
        ),
    ] {
        let (dir, paths, mut record) = setup();
        let runtime =
            RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths.clone(), runtime).unwrap();
        record.lifecycle = RunLifecycle::Session;
        record.status = RunStatus::Running;
        record.agent_id = Some("leader".into());
        create(&paths, &record).unwrap();
        for signal in signals {
            let observation = AgentLifecycleObservation::new(Some("leader".into()), signal);
            store
                .append_event(&crate::EventEnvelope::agent_lifecycle(
                    paths.workspace_id.clone(),
                    "exit-test",
                    "claude",
                    "test",
                    &observation,
                ))
                .unwrap();
        }
        let settled = settle_session_exit_with_spend(
            &store,
            &record.run_id,
            None,
            || panic!("registered run capture"),
            |_| RunSpend::default(),
        )
        .unwrap()
        .unwrap();
        actual.push((case, settled.status));
    }
    use RunStatus::{Completed, Failed};
    assert_eq!(
        actual,
        vec![
            ("before its first turn", Failed),
            ("turn open", Failed),
            ("asking", Failed),
            ("clean rest", Completed),
            ("re-registered at rest", Completed),
            ("compaction closed at rest", Completed),
            ("compaction close with no open bracket", Completed),
            ("parked on background work", Failed),
            ("prompt into a parked row", Failed),
        ]
    );
}

/// A workflow leader `old` registered on `%1` at epoch 0, mid-turn when `old_busy`, and a
/// restart or molt's reservation at epoch 1, whose replacement `new` binds on `%2` when
/// `bound` and then rests or stays mid-turn by `new_rests`.
fn swapped_leader(store: &Store, old_busy: bool, bound: bool, new_rests: bool) {
    let launch = |key: &str, state: &str, epoch: u32, pane: Option<&str>| {
        let payload: crate::store::event::AgentLaunchPayload =
            serde_json::from_value(serde_json::json!({
                "agent_id": key, "agent_name": "lead", "launch_id": "launch_lead",
                "state": state, "epoch": (epoch > 0).then_some(epoch), "pane_id": pane,
            }))
            .unwrap();
        crate::EventEnvelope::agent_launched(
            store.paths().workspace_id.clone(),
            "exit-test",
            &AgentKind::new_unchecked("claude"),
            payload,
        )
    };
    let hooks = |session: &str, epoch: u32, pane: &str, rests: bool| {
        let mut signals = vec![LifecycleSignal::Registered, turn_started()];
        if rests {
            signals.push(LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            });
        }
        signals
            .into_iter()
            .map(|signal| {
                let mut observation = AgentLifecycleObservation::new(Some(session.into()), signal);
                observation.agent_name = Some("lead".into());
                observation.launch_id = Some("launch_lead".into());
                observation.launch.epoch = (epoch > 0).then_some(epoch);
                observation.pane_id = Some(PaneId::parse(pane).unwrap());
                crate::EventEnvelope::agent_lifecycle(
                    store.paths().workspace_id.clone(),
                    "exit-test",
                    "claude",
                    "test",
                    &observation,
                )
            })
            .collect::<Vec<_>>()
    };
    let mut events = vec![launch("launch_lead", "bound", 0, Some("tmux:%1"))];
    events.extend(hooks("old", 0, "tmux:%1", !old_busy));
    events.push(launch("launch_new", "starting", 1, None));
    if bound {
        events.push(launch("launch_new", "bound", 1, Some("tmux:%2")));
        events.extend(hooks("new", 1, "tmux:%2", new_rests));
    }
    for event in events {
        store.append_event(&event).unwrap();
    }
}

#[test]
fn a_swapped_leaders_replaced_session_exit_leaves_the_run_to_its_holder() {
    use crate::store::run::RunLifecycle;

    let old_pane = PaneId::parse("tmux:%1").unwrap();
    let new_pane = PaneId::parse("tmux:%2").unwrap();
    let mut actual = Vec::new();
    for old_busy in [false, true] {
        for bound in [false, true] {
            let (dir, paths, mut record) = setup();
            let runtime =
                RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
            let store = Store::open(paths.clone(), runtime).unwrap();
            record.lifecycle = RunLifecycle::Session;
            record.status = RunStatus::Running;
            record.agent_id = Some("old".into());
            record.agent_name = Some("lead".into());
            record.pane_id = Some(old_pane.clone());
            create(&paths, &record).unwrap();
            swapped_leader(&store, old_busy, bound, true);
            assert!(hand_over(&paths, &record.run_id, Some(old_pane.clone())).unwrap());
            if bound {
                record_pane(&paths, &record.run_id, new_pane.clone()).unwrap();
            }
            let old_exit = settle_session_exit_with_spend(
                &store,
                &record.run_id,
                Some(&old_pane),
                || panic!("registered run capture"),
                |_| RunSpend::default(),
            )
            .unwrap();
            actual.push((
                old_busy,
                bound,
                old_exit.is_some(),
                load(&paths, &record.run_id).unwrap().status,
            ));
        }
    }
    let open = |old_busy, bound| (old_busy, bound, false, RunStatus::Running);
    assert_eq!(
        actual,
        vec![
            open(false, false),
            open(false, true),
            open(true, false),
            open(true, true),
        ],
        "the replaced session's exit, before or after the bind, settles nothing"
    );
}

#[test]
fn a_swapped_leaders_exit_reads_its_rest_from_the_holder_row() {
    use crate::store::run::RunLifecycle;

    let mut actual = Vec::new();
    for (old_busy, new_rests) in [(true, true), (false, false)] {
        let (dir, paths, mut record) = setup();
        let runtime =
            RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths.clone(), runtime).unwrap();
        record.lifecycle = RunLifecycle::Session;
        record.status = RunStatus::Running;
        // The replacement's hooks have not reached the run, which still names the old session.
        record.agent_id = Some("old".into());
        record.agent_name = Some("lead".into());
        record.pane_id = Some(PaneId::parse("tmux:%2").unwrap());
        record.handed_over_from = Some(PaneId::parse("tmux:%1").unwrap());
        create(&paths, &record).unwrap();
        swapped_leader(&store, old_busy, true, new_rests);
        let settled = settle_session_exit_with_spend(
            &store,
            &record.run_id,
            Some(&PaneId::parse("tmux:%2").unwrap()),
            || panic!("registered run capture"),
            |_| RunSpend::default(),
        )
        .unwrap()
        .expect("the holder's exit settles the run");
        actual.push((new_rests, settled.status));
    }
    assert_eq!(
        actual,
        vec![(true, RunStatus::Completed), (false, RunStatus::Failed)]
    );
}

#[test]
fn session_exit_at_a_clean_rest_ends_cleanly_while_it_owes_a_message() {
    use crate::store::message::{DeliveryGate, MessageRecord};
    use crate::store::run::RunLifecycle;

    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    record.lifecycle = RunLifecycle::Session;
    record.status = RunStatus::Running;
    record.agent_id = Some("leader".into());
    create(&paths, &record).unwrap();
    let ended = LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    };
    for signal in [LifecycleSignal::Registered, turn_started(), ended] {
        let observation = AgentLifecycleObservation::new(Some("leader".into()), signal);
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                paths.workspace_id.clone(),
                "exit-test",
                "claude",
                "test",
                &observation,
            ))
            .unwrap();
    }
    let snapshot = store.snapshot_cached().unwrap();
    let leader = crate::address::launch_row(
        snapshot.agents.iter(),
        &record.kind,
        record.agent_id.as_ref().unwrap(),
    )
    .unwrap()
    .clone();
    let message = MessageRecord::new(
        paths.workspace_id.clone(),
        &leader,
        "rebase first".to_owned(),
        DeliveryGate::Done,
    );
    store.queue_message(&message, "exit-test").unwrap();
    // The rest check's debt gate would hold this leader; the exit reading leaves it out.
    let messages = store.list_messages().unwrap();
    assert!(
        crate::harness::idle_stop::debt(&store, &messages, &[], &leader)
            .unwrap()
            .is_some()
    );
    let settled = settle_session_exit_with_spend(
        &store,
        &record.run_id,
        None,
        || panic!("registered run capture"),
        |_| RunSpend::default(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(settled.status, RunStatus::Completed);
}

#[test]
fn session_exit_at_a_clean_rest_ends_cleanly_while_it_owes_a_child_result() {
    use crate::harness::owed::OwedWake;
    use crate::store::run::{ReportTo, RunLifecycle};

    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    record.lifecycle = RunLifecycle::Session;
    record.status = RunStatus::Running;
    record.agent_id = Some("leader".into());
    create(&paths, &record).unwrap();
    let ended = LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    };
    let mut observations: Vec<_> = [LifecycleSignal::Registered, turn_started(), ended]
        .into_iter()
        .map(|signal| AgentLifecycleObservation::new(Some("leader".into()), signal))
        .collect();
    // A child the leader launched, still running and owing its result to the leader.
    let mut child =
        AgentLifecycleObservation::new(Some("child".into()), LifecycleSignal::Registered);
    child.agent_name = Some("child".to_owned());
    child.pane_id = Some(crate::ids::PaneId::parse("tmux:%2").unwrap());
    child.launch.parent_agent_id = Some("leader".into());
    child.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child.launch.launch_depth = Some(1);
    observations.push(child);
    for observation in &observations {
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                paths.workspace_id.clone(),
                "exit-test",
                "claude",
                "test",
                observation,
            ))
            .unwrap();
    }
    let mut child_run = RunRecord::new(
        paths.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "work".to_owned(),
        dir.path().to_owned(),
    );
    child_run.agent_id = Some("child".into());
    child_run.status = RunStatus::Running;
    child_run.report_to = ReportTo::Launcher;
    create(&paths, &child_run).unwrap();
    // The rest check's debt gate would hold this leader; the exit reading leaves it out.
    let snapshot = store.snapshot_cached().unwrap();
    let leader = crate::address::launch_row(
        snapshot.agents.iter(),
        &record.kind,
        record.agent_id.as_ref().unwrap(),
    )
    .unwrap()
    .clone();
    assert_eq!(
        crate::harness::owed::owed_wake(&store, &leader.kind, &leader.agent_id).unwrap(),
        Some(OwedWake::Subagents)
    );
    let messages = store.list_messages().unwrap();
    assert!(
        crate::harness::idle_stop::debt(&store, &messages, &[], &leader)
            .unwrap()
            .is_some()
    );
    let settled = settle_session_exit_with_spend(
        &store,
        &record.run_id,
        None,
        || panic!("registered run capture"),
        |_| RunSpend::default(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(settled.status, RunStatus::Completed);
}

#[test]
fn session_exit_sums_every_binding_and_falls_back_to_transcript_cost() {
    for keep_context in [true, false] {
        let (dir, paths, mut record) = setup();
        let runtime =
            RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths.clone(), runtime).unwrap();
        record.lifecycle = RunLifecycle::Session;
        create(&paths, &record).unwrap();
        for (id, input, output, transcript_cost, context_cost) in [
            ("first", 100, 10, 1.0, 1.25),
            ("cleared", 200, 20, 2.0, 2.5),
        ] {
            let transcript = dir.path().join(format!("{id}.jsonl"));
            std::fs::write(
                &transcript,
                format!(
                    "{}\n",
                    serde_json::json!({
                        "timestamp":Timestamp::now().to_string(), "sessionId":id,
                        "costUSD":transcript_cost, "requestId":format!("req-{id}"),
                        "message":{"id":format!("msg-{id}"), "model":"claude-sonnet-4-6",
                            "usage":{"input_tokens":input,"output_tokens":output}}
                    })
                ),
            )
            .unwrap();
            if keep_context || id == "cleared" {
                let mut context = crate::agents::AgentContext::new("claude", Timestamp::now());
                context.cost = Some(crate::agents::AgentCost {
                    total_cost_usd: Some(context_cost),
                    ..Default::default()
                });
                crate::store::agent_context::write(
                    store.runtime_paths(),
                    "claude",
                    id,
                    &context,
                    None,
                    false,
                )
                .unwrap();
            }
            let mut observation =
                AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
            observation.transcript_path = Some(transcript.display().to_string());
            for _ in 0..2 {
                record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
                    None
                })
                .unwrap();
            }
        }
        let settled = settle_session_exit(&store, &record.run_id, None, || {
            panic!("registered run capture")
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            settled.input_tokens,
            Some(300),
            "every session's fresh tokens count once"
        );
        assert_eq!(settled.output_tokens, Some(30));
        assert_eq!(
            settled.cost_usd,
            Some(if keep_context { 3.75 } else { 3.5 })
        );
        assert_eq!(load(&paths, &record.run_id).unwrap(), settled);
    }
}

#[test]
fn session_exit_publishes_spend_in_the_first_terminal_record() {
    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    record.lifecycle = RunLifecycle::Session;
    record.status = RunStatus::Running;
    create(&paths, &record).unwrap();
    let mut during_read = None;
    let ended = settle_session_exit_with_spend(
        &store,
        &record.run_id,
        None,
        || panic!("registered run capture"),
        |_| {
            during_read = Some(load(&paths, &record.run_id).unwrap());
            RunSpend {
                cost_usd: Some(1.25),
                input_tokens: Some(100),
                output_tokens: Some(10),
            }
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        during_read.unwrap().status,
        RunStatus::Running,
        "an advance must not see a terminal run while spend is still being read"
    );
    assert_eq!(ended.status, RunStatus::Completed);
    assert_eq!(ended.cost_usd, Some(1.25));
    assert_eq!(ended.input_tokens, Some(100));
    assert_eq!(ended.output_tokens, Some(10));
    assert_eq!(load(&paths, &record.run_id).unwrap(), ended);
}

#[test]
fn session_exit_rechecks_binding_and_cancellation_after_reading_spend() {
    for cancel_during_read in [false, true] {
        let (dir, paths, mut record) = setup();
        let runtime =
            RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths.clone(), runtime).unwrap();
        record.lifecycle = RunLifecycle::Session;
        record.status = RunStatus::Running;
        record.agent_id = Some("first".into());
        create(&paths, &record).unwrap();
        let mut reads = 0;
        let ended = settle_session_exit_with_spend(
            &store,
            &record.run_id,
            None,
            || None,
            |_| {
                reads += 1;
                if reads == 1 {
                    if cancel_during_read {
                        cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
                    } else {
                        let observation = AgentLifecycleObservation::new(
                            Some("cleared".into()),
                            LifecycleSignal::Registered,
                        );
                        record_lifecycle(
                            &paths,
                            &record.run_id,
                            "claude",
                            &observation,
                            None,
                            || None,
                        )
                        .unwrap();
                    }
                }
                RunSpend {
                    cost_usd: Some(f64::from(reads)),
                    ..Default::default()
                }
            },
        )
        .unwrap();
        let stored = load(&paths, &record.run_id).unwrap();
        if cancel_during_read {
            assert!(
                ended.is_none(),
                "cancellation during the spend read must win"
            );
            assert_eq!(stored.status, RunStatus::Canceled);
        } else {
            assert_eq!(
                reads, 2,
                "a changed conversation binding requires fresh spend"
            );
            assert_eq!(stored.agent_id.as_deref(), Some("cleared"));
            assert_eq!(stored.cost_usd, Some(2.0));
            assert_eq!(ended, Some(stored));
        }
    }
}

#[test]
fn delivery_stamps_subagent_answer_from_confirmed_conversation() {
    use crate::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};
    use crate::store::writer::DeliveryAckMatch;

    for selection in [
        DeliveryAckMatch::PromptCorrelated,
        DeliveryAckMatch::OldestSentBatch,
    ] {
        let (_dir, paths, mut record) = setup();
        let card = AgentState::stub("claude", "child", AgentStatus::Idle);
        record.subagent = true;
        record.agent_id = Some(card.agent_id.clone());
        record.status = RunStatus::Running;
        record.follow_up = Some(FollowUpTurn {
            started_at: Timestamp::now(),
            prompt: None,
        });
        create(&paths, &record).unwrap();
        let message = |text: &str| {
            MessageRecord::new(
                record.workspace_id.clone(),
                &card,
                text.into(),
                DeliveryGate::Done,
            )
        };
        let first = message("follow-up task\nsecond line");
        let second = message("additional instruction").with_sender(MessageSender::Agent {
            kind: card.kind.clone(),
            agent_id: Some("parent".into()),
            name: None,
            profile: None,
            role: None,
            channel: None,
        });
        let notice = message("notice").with_sender(MessageSender::Harness {
            notice: HarnessNotice::Stage,
        });
        let adapter = crate::agents::definition_by_kind("claude").unwrap();
        let _guard = WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
        record_run_delivery(
            &paths,
            &card,
            adapter,
            std::slice::from_ref(&notice),
            selection,
            Path::new("/repo"),
            Some(&record.run_id),
        )
        .unwrap();
        let unstamped = load(&paths, &record.run_id).unwrap();
        assert!(unstamped.opened_by.is_empty());
        assert!(unstamped.follow_up.unwrap().prompt.is_none());
        record_run_delivery(
            &paths,
            &card,
            adapter,
            &[first.clone(), notice, second.clone()],
            selection,
            Path::new("/repo"),
            Some(&record.run_id),
        )
        .unwrap();
        let stamped = load(&paths, &record.run_id).unwrap();
        assert_eq!(
            stamped.opened_by,
            vec![first.message_id.clone(), second.message_id]
        );
        assert_eq!(
            stamped.follow_up.unwrap().prompt.as_deref(),
            Some("follow-up task\nsecond line\n\nadditional instruction")
        );
        let later = message("later parked delivery");
        record_run_delivery(
            &paths,
            &card,
            adapter,
            &[first, later.clone()],
            selection,
            Path::new("/repo"),
            Some(&record.run_id),
        )
        .unwrap();
        let appended = load(&paths, &record.run_id).unwrap();
        assert_eq!(appended.opened_by.len(), 3);
        assert_eq!(appended.opened_by.last(), Some(&later.message_id));
        assert_eq!(
            appended.follow_up.unwrap().prompt.as_deref(),
            Some("follow-up task\nsecond line\n\nadditional instruction")
        );
        for excluded in [
            "terminal",
            "peer",
            "team",
            "other-card",
            "unbound",
            "not-subagent",
        ] {
            let mut excluded_record = record.clone();
            match excluded {
                "terminal" => excluded_record.status = RunStatus::Completed,
                "peer" => {
                    excluded_record.peer = Some(crate::store::run::PeerRun {
                        launch_id: "peer-launch".into(),
                        opened_by: Vec::new(),
                    })
                }
                "team" => {
                    excluded_record.team = Some(crate::store::run::TeamRun {
                        launch_id: "team-launch".into(),
                        instance: "forge#x".parse().unwrap(),
                    })
                }
                "other-card" => excluded_record.agent_id = Some("other".into()),
                "unbound" => excluded_record.agent_id = None,
                "not-subagent" => excluded_record.subagent = false,
                _ => unreachable!(),
            }
            crate::store::run::write(&paths.runs_dir, &excluded_record).unwrap();
            record_run_delivery(
                &paths,
                &card,
                adapter,
                std::slice::from_ref(&later),
                selection,
                Path::new("/repo"),
                Some(&record.run_id),
            )
            .unwrap();
            assert_eq!(
                load(&paths, &record.run_id).unwrap(),
                excluded_record,
                "{excluded}"
            );
        }
        record.follow_up = None;
        crate::store::run::write(&paths.runs_dir, &record).unwrap();
        record_run_delivery(
            &paths,
            &card,
            adapter,
            std::slice::from_ref(&later),
            selection,
            Path::new("/repo"),
            Some(&record.run_id),
        )
        .unwrap();
        let launch = load(&paths, &record.run_id).unwrap();
        assert_eq!(launch.opened_by, vec![later.message_id]);
        assert!(launch.follow_up.is_none());
    }
}

#[test]
fn peer_responses_preserve_each_turn() {
    let (_dir, paths, mut first) = setup();
    first.agent_name = Some("peer".into());
    first.reader = Some("launcher".into());
    first.last_message = Some("first answer".into());
    let mut value = serde_json::to_value(&first).unwrap();
    value["peer"] = serde_json::json!({"launch_id": "peer-launch"});
    let first: RunRecord = serde_json::from_value(value).unwrap();
    let mut second = first.clone();
    second.run_id = RunId::new();
    second.last_message = Some("second answer".into());
    for record in [&first, &second] {
        create(&paths, record).unwrap();
        cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
        let path = paths
            .out_reader_dir(Some("launcher"))
            .join(format!("peer.{}.output", record.run_id));
        assert!(
            path.exists(),
            "terminal peer run publishes its own response"
        );
        assert_eq!(publish_response(&paths, record).unwrap(), Some(path));
    }
    for record in [&first, &second] {
        let path = paths
            .out_reader_dir(Some("launcher"))
            .join(format!("peer.{}.output", record.run_id));
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            format!("{}\n", record.last_message.as_ref().unwrap())
        );
    }
    assert!(
        !paths
            .out_reader_dir(Some("child"))
            .join("peer.output")
            .exists()
    );

    // Records that store their turn name their files by it, each turn its own file.
    let mut peer = AgentState::stub("claude", "session", AgentStatus::Idle);
    peer.launch_id = Some("peer-launch".into());
    peer.name = Some("peer".into());
    peer.launched_by = Some(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("codex"),
        agent_id: "launcher".into(),
    });
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    let turn = |answer: &str| {
        let mut record = create_peer_prompt(
            &paths,
            &peer,
            Some("launcher"),
            adapter,
            "task",
            Path::new("/repo"),
            crate::store::run::ReportTo::Launcher,
        )
        .unwrap()
        .unwrap();
        record.last_message = Some(answer.into());
        crate::store::run::write(&paths.runs_dir, &record).unwrap();
        cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
        record
    };
    let turns = [turn("turn one"), turn("turn two")];
    // A collected first turn leaves the second the highest, so the count goes on past it.
    std::fs::remove_file(paths.runs_dir.join(format!("{}.json", turns[0].run_id))).unwrap();
    let third = turn("turn three");
    for (record, file, answer) in [
        (&turns[0], "peer.output", "turn one"),
        (&turns[1], "peer.2.output", "turn two"),
        (&third, "peer.3.output", "turn three"),
    ] {
        let path = paths.out_reader_dir(Some("launcher")).join(file);
        assert_eq!(response_path(&paths, record), Some(path.clone()));
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            format!("{answer}\n")
        );
    }

    // An agent's own run under that reader holds its first answers: a peer turn follows them.
    let mut own = RunRecord::new(
        paths.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "go".to_owned(),
        Path::new("/repo").to_path_buf(),
    );
    own.agent_name = Some("solo".into());
    own.reader = Some("launcher".into());
    own.follow_ups = 1;
    create(&paths, &own).unwrap();
    let mut next = own.clone();
    next.follow_ups = 0;
    next.peer = first.peer.clone();
    assert_eq!(next_turn(&paths, &next).unwrap(), 3);
    #[cfg(unix)]
    for dir in [
        paths.out_dir.clone(),
        paths.out_reader_dir(Some("launcher")),
    ] {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} is private", dir.display());
    }
}

#[test]
fn responses_follow_each_terminal_transition() {
    for subagent in [true, false] {
        for ending in ["lifecycle", "cancel", "timeout"] {
            let (_dir, paths, mut record) = setup();
            record.subagent = subagent;
            record.agent_name = Some("child".into());
            create(&paths, &record).unwrap();
            record_assistant_message(
                &paths,
                &record.run_id,
                "claude",
                &"child".into(),
                "answer".into(),
            )
            .unwrap();
            match ending {
                "cancel" => {
                    cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
                }
                "timeout" => {
                    timeout(&paths, &runtime_for(&paths), &record.run_id).unwrap();
                }
                _ => {
                    let observation = AgentLifecycleObservation::new(
                        Some("child".into()),
                        LifecycleSignal::TurnEnded {
                            errored: false,
                            parked_on_background: false,
                            turn_id: None,
                        },
                    );
                    record_lifecycle(
                        &paths,
                        &record.run_id,
                        "claude",
                        &observation,
                        Some("answer".into()),
                        || None,
                    )
                    .unwrap();
                }
            }
            let path = paths.out_reader_dir(Some("child")).join("child.output");
            assert_eq!(path.exists(), subagent, "{ending}");
            if subagent {
                assert_eq!(std::fs::read_to_string(path).unwrap(), "answer\n");
            }
        }
    }
}

#[test]
fn response_lands_before_the_terminal_record() {
    let (_dir, paths, mut record) = setup();
    record.subagent = true;
    record.agent_name = Some("child".into());
    record.reader = Some("parent".into());
    record.last_message = Some("answer".into());
    create(&paths, &record).unwrap();
    let record_path = paths.runs_dir.join(format!("{}.json", record.run_id));

    let result = update_record(&paths, &record.run_id, |record, now| {
        // A non-empty directory where the record renames to fails the write, even as root.
        std::fs::remove_file(&record_path).unwrap();
        std::fs::create_dir_all(record_path.join("squat")).unwrap();
        record.mark_terminal(RunStatus::Canceled, now);
        Ok(RecordMutation::Write(()))
    });

    assert!(result.is_err(), "the record write must fail");
    assert_eq!(
        std::fs::read_to_string(paths.out_reader_dir(Some("parent")).join("child.output")).unwrap(),
        "answer\n"
    );
}

#[test]
fn reopened_response_preserves_previous_answers() {
    for message in [Some("second answer"), Some(""), None] {
        let (_dir, paths, mut record) = setup();
        record.subagent = true;
        record.agent_name = Some("child".into());
        create(&paths, &record).unwrap();
        let mut observation = AgentLifecycleObservation::new(
            Some("child".into()),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        );
        record_lifecycle(
            &paths,
            &record.run_id,
            "claude",
            &observation,
            Some("first answer".into()),
            || None,
        )
        .unwrap();
        let path = paths.out_reader_dir(Some("child")).join("child.output");
        assert!(
            path.exists(),
            "terminal lifecycle must publish before returning"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first answer\n");
        observation.signal = LifecycleSignal::TurnStarted { turn_id: None };
        record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
            None
        })
        .unwrap();
        observation.signal = LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        };
        record_lifecycle(
            &paths,
            &record.run_id,
            "claude",
            &observation,
            message.map(str::to_owned),
            || None,
        )
        .unwrap();
        for ordinal in [2, 3] {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "first answer\n");
            let second = paths.out_reader_dir(Some("child")).join("child.2.output");
            if message.is_some_and(|message| !message.is_empty()) {
                assert_eq!(std::fs::read_to_string(second).unwrap(), "second answer\n");
            } else {
                assert!(!second.exists());
            }
            if ordinal == 3 {
                assert_eq!(
                    std::fs::read_to_string(
                        paths.out_reader_dir(Some("child")).join("child.3.output")
                    )
                    .unwrap(),
                    "third answer\n"
                );
                break;
            }
            observation.signal = LifecycleSignal::TurnStarted { turn_id: None };
            record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
                None
            })
            .unwrap();
            observation.signal = LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            };
            record_lifecycle(
                &paths,
                &record.run_id,
                "claude",
                &observation,
                Some("third answer".into()),
                || None,
            )
            .unwrap();
        }
    }
}

#[test]
fn terminal_subagent_reopens_for_its_next_turn() {
    for (subagent, joined) in [(false, true), (true, true), (true, false)] {
        let (_dir, paths, mut record) = setup();
        record.subagent = subagent;
        record.agent_id = Some("child".into());
        record.status = RunStatus::Completed;
        record.completed_at = Some(record.started_at);
        record.joined_at = joined.then_some(record.started_at);
        record.report_message_id = Some(crate::ids::MessageId::new());
        record.last_message = Some("first answer".into());
        record.failure_tail = Some("first failure".into());
        record.limit_failure = Some(crate::store::run::LimitFailure {
            cause: crate::store::run::LimitFailureCause::RefillUnknown,
            refill_at: None,
            label: Some("Usage limit reached".into()),
            refill_stated: false,
        });
        record.deadline_at = Some(record.started_at + std::time::Duration::from_secs(30));
        create(&paths, &record).unwrap();
        let mut observation = AgentLifecycleObservation::new(
            Some("stranger".into()),
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
            None
        })
        .unwrap();
        assert_eq!(load(&paths, &record.run_id).unwrap(), record);
        observation.agent_id = Some("child".into());
        let before = Timestamp::now();
        record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
            None
        })
        .unwrap();
        let reopened = load(&paths, &record.run_id).unwrap();
        assert_eq!(reopened.follow_ups, u32::from(subagent));
        if !subagent {
            assert_eq!(reopened, record);
            continue;
        }
        assert_eq!(reopened.status, RunStatus::Running);
        assert_eq!(reopened.completed_at, None);
        assert_eq!(reopened.parked_at, None);
        assert_eq!(reopened.joined_at, None);
        assert_eq!(reopened.report_message_id, None);
        assert_eq!(reopened.last_message, None);
        assert_eq!(reopened.failure_tail, None);
        assert_eq!(reopened.limit_failure, None);
        let value = serde_json::to_value(&reopened).unwrap();
        assert_eq!(
            value["follow_up"]["started_at"],
            serde_json::to_value(reopened.updated_at).unwrap()
        );
        assert!(value["follow_up"]["prompt"].is_null());
        if joined {
            assert!(value.get("earlier_answers").is_none());
        } else {
            let answers = value["earlier_answers"]
                .as_array()
                .expect("unjoined answer carried");
            assert_eq!(answers.len(), 1);
            assert_eq!(answers[0]["ordinal"], 1);
            assert_eq!(answers[0]["failure_tail"], "first failure");
            assert_eq!(
                answers[0]["limit_failure"],
                serde_json::json!({
                    "cause": "refill_unknown",
                    "label": "Usage limit reached",
                })
            );
            assert_eq!(
                answers[0]["report_message_id"],
                serde_json::to_value(&record.report_message_id).unwrap()
            );
            assert_eq!(
                answers[0]["started_at"],
                serde_json::to_value(record.started_at).unwrap()
            );
            assert_eq!(
                answers[0]["completed_at"],
                serde_json::to_value(record.completed_at).unwrap()
            );
            assert!(answers[0]["prompt"].is_null());
            assert!(answers[0]["joined_at"].is_null());
            assert!(answers[0].get("last_message").is_none());
        }
        assert!(reopened.deadline_at.unwrap() >= before + std::time::Duration::from_secs(30));
        observation.signal = LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        };
        assert!(
            record_lifecycle(
                &paths,
                &record.run_id,
                "claude",
                &observation,
                Some("second answer".into()),
                || None
            )
            .unwrap()
            .is_some()
        );
        observation.signal = LifecycleSignal::TurnStarted { turn_id: None };
        record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
            None
        })
        .unwrap();
        let third = load(&paths, &record.run_id).unwrap();
        assert_eq!(
            third.deadline_at.unwrap(),
            third.updated_at + std::time::Duration::from_secs(30)
        );
    }
}

#[test]
fn durable_deadline_defaults_for_old_records_and_times_out_once_due() {
    let (_dir, paths, record) = setup();
    let mut old_json = serde_json::to_value(&record).expect("serialize run");
    old_json
        .as_object_mut()
        .expect("run object")
        .remove("deadline_at");
    let old: RunRecord = serde_json::from_value(old_json).expect("deserialize old run");
    assert_eq!(old.deadline_at, None);

    let deadline = record.started_at + std::time::Duration::from_secs(30);
    let mut timed = record.clone();
    timed.deadline_at = Some(deadline);
    create(&paths, &timed).expect("write deadline");

    let (_, wrote) = timeout_if_due(
        &paths,
        &runtime_for(&paths),
        &record.run_id,
        deadline - std::time::Duration::from_secs(1),
        None,
    )
    .expect("check early deadline");
    assert!(!wrote);

    let (settled, wrote) =
        timeout_if_due(&paths, &runtime_for(&paths), &record.run_id, deadline, None)
            .expect("settle due deadline");
    assert!(wrote);
    assert_eq!(settled.status, RunStatus::TimedOut);
    assert_eq!(settled.completed_at, Some(deadline));

    let (_, wrote) = timeout_if_due(&paths, &runtime_for(&paths), &record.run_id, deadline, None)
        .expect("repeat due deadline");
    assert!(!wrote);
}

#[test]
fn a_released_stop_is_due_again_unless_the_claim_moved_on() {
    let (_dir, paths, mut record) = setup();
    let now: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
    record.subagent = true;
    record.grace = Some(std::time::Duration::from_secs(180));
    record.deadline_at = Some(now - std::time::Duration::from_secs(11));
    record.deadline_notice_at = Some(now - std::time::Duration::from_secs(600));
    create(&paths, &record).unwrap();
    let claim = || claim_rung(&paths, &record.run_id, now, |_| None, |_, _, _| true).unwrap();
    let Some(crate::harness::deadline::Rung::Stop { at }) = claim() else {
        panic!("the stop is due");
    };
    assert!(release_rung(&paths, &record.run_id, at, record.deadline_notice_at).unwrap());
    assert_eq!(
        load(&paths, &record.run_id).unwrap().deadline_notice_at,
        record.deadline_notice_at,
        "the release restores the stamp the claim replaced"
    );

    assert!(claim().is_some(), "a released stop is due again");
    let mut moved = load(&paths, &record.run_id).unwrap();
    moved.deadline_notice_at = Some(at + std::time::Duration::from_secs(60));
    create(&paths, &moved).unwrap();
    assert!(!release_rung(&paths, &record.run_id, at, record.deadline_notice_at).unwrap());
    assert_eq!(
        load(&paths, &record.run_id).unwrap().deadline_notice_at,
        moved.deadline_notice_at,
        "a claim that moved on is left alone"
    );
}

#[test]
fn stop_is_claimed_once_and_reopen_rearms_the_original_timeout() {
    let (_dir, paths, mut record) = setup();
    let now: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
    record.subagent = true;
    record.timeout = Some(std::time::Duration::from_secs(1800));
    record.grace = Some(std::time::Duration::from_secs(180));
    record.started_at = now - std::time::Duration::from_secs(7200);
    record.deadline_at = Some(now - std::time::Duration::from_secs(1));
    create(&paths, &record).unwrap();
    assert_eq!(
        claim_rung(&paths, &record.run_id, now, |_| None, |_, _, _| false).unwrap(),
        None
    );
    assert_eq!(
        load(&paths, &record.run_id).unwrap().deadline_notice_at,
        None
    );
    assert_eq!(
        claim_rung(&paths, &record.run_id, now, |_| None, |_, _, _| true).unwrap(),
        Some(crate::harness::deadline::Rung::Stop {
            at: record.deadline_at.unwrap()
        })
    );
    for _ in 0..3 {
        assert_eq!(
            claim_rung(
                &paths,
                &record.run_id,
                now,
                |_| None,
                |_, _, _| panic!("already claimed")
            )
            .unwrap(),
            None
        );
    }
    let mut record = load(&paths, &record.run_id).unwrap();
    assert_eq!(record.deadline_notice_at, record.deadline_at);
    let observation = AgentLifecycleObservation::new(
        Some("child".into()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    for elapsed in [0, 3600] {
        record.status = RunStatus::Completed;
        let reopen_at = now + std::time::Duration::from_secs(elapsed);
        fold_lifecycle(
            &mut record,
            "claude",
            &observation,
            None,
            None,
            reopen_at,
            reopen_at,
            None,
            false,
        );
        assert_eq!(
            record.deadline_at,
            Some(reopen_at + std::time::Duration::from_secs(1800))
        );
        assert_eq!(record.deadline_notice_at, None);
    }
}

#[test]
fn kill_harvest_is_write_once_and_published_only_after_grace() {
    for existing in [None, Some("existing answer")] {
        let (_dir, paths, mut record) = setup();
        record.subagent = true;
        record.agent_name = Some("child".into());
        record.status = RunStatus::Running;
        record.last_message = existing.map(str::to_owned);
        record.deadline_at = Some(record.started_at);
        record.grace = Some(std::time::Duration::from_secs(180));
        create(&paths, &record).unwrap();
        let (_, wrote) = timeout_if_due(
            &paths,
            &runtime_for(&paths),
            &record.run_id,
            record.started_at,
            Some("partial answer".into()),
        )
        .unwrap();
        assert!(!wrote);
        assert_eq!(load(&paths, &record.run_id).unwrap(), record);
        let (settled, wrote) = timeout_if_due(
            &paths,
            &runtime_for(&paths),
            &record.run_id,
            record.started_at + std::time::Duration::from_secs(180),
            Some("partial answer".into()),
        )
        .unwrap();
        assert!(wrote);
        assert_eq!(settled.status, RunStatus::TimedOut);
        let expected = existing.unwrap_or("partial answer");
        assert_eq!(settled.last_message.as_deref(), Some(expected));
        assert_eq!(
            std::fs::read_to_string(paths.out_reader_dir(Some("child")).join("child.output"))
                .unwrap(),
            format!("{expected}\n")
        );
    }
}

#[test]
fn stranded_park_requires_two_checks_and_preserves_racing_turns() {
    let (dir, paths, mut record) = setup();
    let runtime =
        crate::RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let socket = std::os::unix::net::UnixDatagram::bind(crate::store::run::run_socket_path(
        store.runtime_paths(),
        &record.run_id,
    ))
    .unwrap();
    socket.set_nonblocking(true).unwrap();
    let mut frame = [0; 1024];
    record.status = RunStatus::Running;
    record.agent_id = Some("session".into());
    create(store.paths(), &record).unwrap();
    assert_eq!(
        settle_stranded_park(&store, &record, None).unwrap(),
        ParkCheck::Live
    );
    assert_eq!(load(store.paths(), &record.run_id).unwrap(), record);

    let at = Timestamp::now();
    record.parked_at = Some(at);
    create(store.paths(), &record).unwrap();
    assert_eq!(
        settle_stranded_park(&store, &record, None).unwrap(),
        ParkCheck::Stranded(at)
    );
    assert_eq!(load(store.paths(), &record.run_id).unwrap(), record);

    for parked_at in [None, Some(at + std::time::Duration::from_secs(1))] {
        let mut revived = record.clone();
        revived.parked_at = parked_at;
        create(store.paths(), &revived).unwrap();
        assert_eq!(
            settle_stranded_park(&store, &record, Some(at)).unwrap(),
            ParkCheck::Live
        );
        assert_eq!(load(store.paths(), &record.run_id).unwrap(), revived);
    }
    assert_eq!(
        socket.recv(&mut frame).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    for tail in [None, Some("earlier evidence".to_owned())] {
        record.failure_tail = tail.clone();
        create(store.paths(), &record).unwrap();
        assert_eq!(
            settle_stranded_park(&store, &record, Some(at)).unwrap(),
            ParkCheck::Settled
        );
        let failed = load(store.paths(), &record.run_id).unwrap();
        assert_eq!(failed.status, RunStatus::Failed);
        assert_eq!(failed.parked_at, None);
        let count = socket.recv(&mut frame).unwrap();
        let crate::store::run::WakeupFrame::RunCompleted {
            workspace_id,
            run_id,
            status,
        } = serde_json::from_slice(&frame[..count]).unwrap();
        assert_eq!(workspace_id, record.workspace_id);
        assert_eq!(run_id, record.run_id);
        assert_eq!(status, RunStatus::Failed);
        assert_eq!(
            failed.failure_tail.as_deref(),
            Some(tail.as_deref().unwrap_or(STRANDED_PARK_REASON))
        );
        assert_eq!(
            settle_stranded_park(&store, &failed, Some(at)).unwrap(),
            ParkCheck::Live
        );
        assert_eq!(
            settle_stranded_park(&store, &record, Some(at)).unwrap(),
            ParkCheck::Live
        );
    }

    // The arm that stops the wrapper failing a run that is legitimately
    // waiting: with a wake owed, no number of checks settles the park.
    record.status = RunStatus::Running;
    record.failure_tail = None;
    create(store.paths(), &record).unwrap();
    let mut registered =
        AgentLifecycleObservation::new(record.agent_id.clone(), LifecycleSignal::Registered);
    registered.pane_id = Some(crate::ids::PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "test",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();
    let agent = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| Some(&agent.agent_id) == record.agent_id.as_ref())
        .cloned()
        .expect("the parked run's card");
    let wake = crate::store::message::MessageRecord::new(
        record.workspace_id.clone(),
        &agent,
        "wake".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_sender(crate::store::message::MessageSender::Harness {
        notice: crate::store::message::HarnessNotice::Wait,
    });
    store.queue_message(&wake, "park-test").unwrap();
    for previous in [None, Some(at)] {
        assert_eq!(
            settle_stranded_park(&store, &record, previous).unwrap(),
            ParkCheck::Live
        );
    }
    assert_eq!(load(store.paths(), &record.run_id).unwrap(), record);
    assert_eq!(
        socket.recv(&mut frame).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn stranded_park_holds_when_runtime_row_is_missing_for_queued_wait_and_unparks_on_turn_start() {
    use crate::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};
    use crate::store::run::ParkCause;

    let (dir, paths, mut record) = setup_for("antigravity");
    let runtime =
        crate::RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let pane = crate::ids::PaneId::from_parts(MuxName::Tmux, "%1");
    let launch_id = AgentSessionId::from("launch_child");
    let session_id = AgentSessionId::from("child-session");

    let identity = crate::store::writer::AgentLaunchIdentity {
        kind: record.kind.clone(),
        agent_id: launch_id.clone(),
        launch_id: None,
        name: "child".to_owned(),
        name_explicit: false,
        launch: crate::agents::LaunchParams::default(),
        run_id: Some(record.run_id.clone()),
        prompt: None,
    };
    store
        .bind_agent_launch(&identity, "park-test", dir.path(), &pane, None)
        .unwrap();

    // Dead owner drops the row from runtime snapshots while retaining it in audit rows.
    let mut registered =
        AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Registered);
    registered.agent_name = Some("child".to_owned());
    registered.launch_id = Some(launch_id.clone());
    registered.pane_id = Some(pane);
    registered.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        session_id.as_str(),
        u32::MAX,
        None,
    ));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "SessionStart",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();

    assert!(
        crate::store::snapshot::find_agent(
            &store.snapshot_cached().unwrap().agents,
            record.kind.as_str(),
            &session_id,
        )
        .is_none(),
        "precondition: runtime snapshot omits the row"
    );
    let audit_row = store
        .audit_rows()
        .unwrap()
        .find(record.kind.as_str(), &session_id)
        .cloned()
        .expect("precondition: audit rows retain the session");

    let at = Timestamp::now();
    record.status = RunStatus::Running;
    record.subagent = true;
    record.agent_id = Some(session_id.clone());
    record.launch_id = Some(launch_id);
    record.last_message = Some("first answer".to_owned());
    record.parked_at = Some(at);
    record.parked_on = Some(ParkCause::WakeInFlight);
    create(store.paths(), &record).unwrap();

    let wake = MessageRecord::new(
        record.workspace_id.clone(),
        &audit_row,
        "waited on shell".to_owned(),
        DeliveryGate::Any,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Wait,
    });
    store.queue_message(&wake, "park-test").unwrap();

    let claimed = store
        .claim_message_for_steer(&wake.message_id, Timestamp::now())
        .unwrap()
        .expect("claim queued wait");
    store
        .release_message_claims(
            &[claimed],
            "parked: waiting for compaction to finish",
            false,
            "park-test",
        )
        .unwrap();

    for previous in [None, Some(at)] {
        assert_eq!(
            settle_stranded_park(&store, &record, previous).unwrap(),
            ParkCheck::Live,
            "compaction-released wait must hold parked run even without a runtime row"
        );
    }
    let still_parked = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(still_parked.status, RunStatus::Running);
    assert_eq!(still_parked.parked_at, Some(at));
    assert_eq!(still_parked.failure_tail, None);

    let antigravity = crate::agents::definition_by_kind("antigravity").unwrap();
    let started = AgentLifecycleObservation::new(
        Some(session_id.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    assert!(
        settle_lifecycle(&store, &record.run_id, antigravity, &started, None, None)
            .unwrap()
            .is_none()
    );
    let unparked = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(unparked.status, RunStatus::Running);
    assert_eq!(unparked.parked_at, None);
    assert_eq!(unparked.parked_on, None);
    assert_eq!(unparked.parked_answer.as_deref(), Some("first answer"));

    store
        .cancel_message(&wake.message_id, "park-test", "delivered in turn")
        .unwrap();
    let ended = AgentLifecycleObservation::new(
        Some(session_id),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let completed = settle_lifecycle(
        &store,
        &record.run_id,
        antigravity,
        &ended,
        Some("second answer".to_owned()),
        None,
    )
    .unwrap()
    .expect("clean turn end settles unparked run");
    assert_eq!(completed.status, RunStatus::Completed);
    assert_eq!(completed.failure_tail, None);
    assert_eq!(
        completed.last_message.as_deref(),
        Some("first answer\n\n---\n\nsecond answer")
    );
}

#[test]
fn overdue_sent_wake_releases_a_clean_park_without_reconciliation_once_compaction_closes() {
    use crate::store::message::{
        DeliveryGate, HarnessNotice, MessageRecord, MessageSender, MessageStatus,
    };
    let (dir, paths, mut record) = setup();
    let runtime =
        crate::RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    record.status = RunStatus::Running;
    record.agent_id = Some("session".into());
    create(store.paths(), &record).unwrap();
    let mut registered =
        AgentLifecycleObservation::new(record.agent_id.clone(), LifecycleSignal::Registered);
    registered.pane_id = Some(crate::ids::PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "test",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();
    let agent = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| Some(&agent.agent_id) == record.agent_id.as_ref())
        .cloned()
        .unwrap();
    let mut wake = MessageRecord::new(
        record.workspace_id.clone(),
        &agent,
        "wake".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Wait,
    });
    wake.status = MessageStatus::Sent;
    wake.last_sent_at = Some(wake.updated_at);
    store.queue_message(&wake, "park-test").unwrap();
    let ended = AgentLifecycleObservation::new(
        record.agent_id.clone(),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    assert!(
        settle_lifecycle(
            &store,
            &record.run_id,
            crate::agents::definition_by_kind("claude").unwrap(),
            &ended,
            Some("answer".into()),
            None,
        )
        .unwrap()
        .is_none()
    );
    let parked = load(store.paths(), &record.run_id).unwrap();
    let at = parked.parked_at.unwrap();
    let compacting =
        AgentLifecycleObservation::new(record.agent_id.clone(), LifecycleSignal::Compacting);
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "PreCompact",
            observation: &compacting,
            spawned_subagents: &[],
        })
        .unwrap();
    wake.updated_at = Timestamp::now() - wake.body.delivery_window() - Duration::from_secs(60);
    wake.last_sent_at = Some(wake.updated_at);
    store.queue_message(&wake, "park-test").unwrap();
    for previous in [None, Some(at)] {
        assert_eq!(
            settle_stranded_park(&store, &parked, previous).unwrap(),
            ParkCheck::Live
        );
    }
    assert_eq!(load(store.paths(), &record.run_id).unwrap(), parked);
    assert_eq!(store.list_messages().unwrap(), vec![wake]);

    let closed = AgentLifecycleObservation::new(
        record.agent_id.clone(),
        LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: false,
            echo: false,
        },
    );
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "PostCompact",
            observation: &closed,
            spawned_subagents: &[],
        })
        .unwrap();
    assert_eq!(
        settle_stranded_park(&store, &parked, None).unwrap(),
        ParkCheck::Stranded(at)
    );
    assert_eq!(
        settle_stranded_park(&store, &parked, Some(at)).unwrap(),
        ParkCheck::Settled
    );
    let settled = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(settled.status, RunStatus::Failed);
    assert_eq!(settled.failure_tail.as_deref(), Some(STRANDED_PARK_REASON));
    assert_eq!(settled.last_message.as_deref(), Some("answer"));
    assert_eq!(settled.parked_at, None);
}

fn parked_run_fixture(
    with_overdue_sent_wake: bool,
) -> (tempfile::TempDir, Store, RunRecord, Timestamp, Timestamp) {
    use crate::store::message::{
        DeliveryGate, HarnessNotice, MessageRecord, MessageSender, MessageStatus,
    };

    let (dir, paths, mut record) = setup();
    let runtime =
        crate::RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    record.status = RunStatus::Running;
    record.agent_id = Some("session".into());
    create(store.paths(), &record).unwrap();
    let mut registered =
        AgentLifecycleObservation::new(record.agent_id.clone(), LifecycleSignal::Registered);
    registered.pane_id = Some(crate::ids::PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "test",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();
    let agent = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| Some(&agent.agent_id) == record.agent_id.as_ref())
        .cloned()
        .unwrap();
    if !with_overdue_sent_wake {
        let at = Timestamp::now();
        record.parked_at = Some(at);
        record.last_message = Some("answer".to_owned());
        create(store.paths(), &record).unwrap();
        return (dir, store, record, at, at);
    }
    let mut wake = MessageRecord::new(
        record.workspace_id.clone(),
        &agent,
        "wake".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Wait,
    });
    wake.status = MessageStatus::Sent;
    wake.last_sent_at = Some(wake.updated_at);
    store.queue_message(&wake, "park-test").unwrap();
    let ended = AgentLifecycleObservation::new(
        record.agent_id.clone(),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    assert!(
        settle_lifecycle(
            &store,
            &record.run_id,
            crate::agents::definition_by_kind("claude").unwrap(),
            &ended,
            Some("answer".into()),
            None,
        )
        .unwrap()
        .is_none()
    );
    let parked = load(store.paths(), &record.run_id).unwrap();
    let at = parked.parked_at.unwrap();
    let sent_at = Timestamp::now() - wake.body.delivery_window() - Duration::from_secs(60);
    wake.updated_at = sent_at;
    wake.last_sent_at = Some(sent_at);
    store.queue_message(&wake, "park-test").unwrap();
    (dir, store, parked, at, sent_at)
}

#[test]
fn pending_ingress_holds_stranded_park_for_same_kind_or_read_error_until_drained() {
    use crate::disk::lock::SharedAppendLock;
    use crate::store::ingress::{self, HookDrainCursor, HookIngress};

    enum IngressCase {
        Frame {
            kind: &'static str,
            event: &'static str,
            before_wake: bool,
            with_overdue_wake: bool,
        },
        UnreadableCursor,
        UnreadableIngress,
    }

    let make_frame = |dir: &Path, kind: &str, event: &str, ts: Timestamp| HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::ids::EventId::new(),
        ts,
        source: AgentKind::new_unchecked(kind),
        event: Some(event.to_owned()),
        payload: "{}".into(),
        cwd: dir.to_path_buf(),
        hook_pid: std::process::id(),
        env: Default::default(),
    };

    let cases = [
        (
            "same_kind_compaction_start_before_wake",
            IngressCase::Frame {
                kind: "claude",
                event: "PreCompact",
                before_wake: true,
                with_overdue_wake: true,
            },
            true,
        ),
        (
            "same_kind_turn_start",
            IngressCase::Frame {
                kind: "claude",
                event: "UserPromptSubmit",
                before_wake: false,
                with_overdue_wake: true,
            },
            true,
        ),
        (
            "same_kind_tool_use",
            IngressCase::Frame {
                kind: "claude",
                event: "PreToolUse",
                before_wake: false,
                with_overdue_wake: true,
            },
            true,
        ),
        (
            "same_kind_without_wake",
            IngressCase::Frame {
                kind: "claude",
                event: "UserPromptSubmit",
                before_wake: false,
                with_overdue_wake: false,
            },
            true,
        ),
        (
            "other_kind_frame",
            IngressCase::Frame {
                kind: "codex",
                event: "UserPromptSubmit",
                before_wake: false,
                with_overdue_wake: true,
            },
            false,
        ),
        ("unreadable_cursor", IngressCase::UnreadableCursor, true),
        ("unreadable_ingress", IngressCase::UnreadableIngress, true),
    ];

    let mut actual_pending = Vec::new();
    let mut expected_pending = Vec::new();
    let mut actual_drained = Vec::new();
    let mut expected_drained = Vec::new();

    for (name, case, should_hold) in cases {
        let with_overdue_wake = match &case {
            IngressCase::Frame {
                with_overdue_wake, ..
            } => *with_overdue_wake,
            IngressCase::UnreadableCursor | IngressCase::UnreadableIngress => true,
        };
        let (dir, store, parked, at, sent_at) = parked_run_fixture(with_overdue_wake);
        let appended = match case {
            IngressCase::Frame {
                kind,
                event,
                before_wake,
                ..
            } => {
                let ts = if before_wake {
                    sent_at - Duration::from_secs(1)
                } else {
                    Timestamp::now()
                };
                let frame = make_frame(dir.path(), kind, event, ts);
                let lock = SharedAppendLock::acquire(&store.paths().hook_ingress_lock).unwrap();
                let end = ingress::append(store.paths(), &frame, &lock).unwrap();
                drop(lock);
                Some((end, frame.event_id))
            }
            IngressCase::UnreadableCursor => {
                std::fs::create_dir_all(store.paths().hook_drain_cursor.parent().unwrap()).unwrap();
                std::fs::write(&store.paths().hook_drain_cursor, b"not json").unwrap();
                assert!(
                    ingress::peek_pending(store.paths()).is_err(),
                    "{name}: fixture must make peek_pending fail"
                );
                None
            }
            IngressCase::UnreadableIngress => {
                std::fs::create_dir_all(store.paths().hook_ingress_log.parent().unwrap()).unwrap();
                crate::disk::atomic::append_record_bytes(
                    &store.paths().hook_ingress_log,
                    b"2 deadbeef {}\n",
                )
                .unwrap();
                // Follow the corrupt row with another provider's frame so only a read error holds.
                let trailing =
                    make_frame(dir.path(), "codex", "UserPromptSubmit", Timestamp::now());
                let lock = SharedAppendLock::acquire(&store.paths().hook_ingress_lock).unwrap();
                let _ = ingress::append(store.paths(), &trailing, &lock).unwrap();
                drop(lock);
                assert!(
                    ingress::peek_pending(store.paths()).is_err(),
                    "{name}: fixture must make peek_pending fail"
                );
                None
            }
        };

        let first = settle_stranded_park(&store, &parked, None).unwrap();
        let second = settle_stranded_park(&store, &parked, Some(at)).unwrap();
        let after_pending = load(store.paths(), &parked.run_id).unwrap();
        actual_pending.push((
            name,
            first,
            second,
            after_pending.status,
            after_pending.parked_at,
            after_pending.failure_tail,
            after_pending.last_message,
        ));
        expected_pending.push(if should_hold {
            (
                name,
                ParkCheck::Live,
                ParkCheck::Live,
                RunStatus::Running,
                Some(at),
                None,
                Some("answer".to_owned()),
            )
        } else {
            (
                name,
                ParkCheck::Stranded(at),
                ParkCheck::Settled,
                RunStatus::Failed,
                None,
                Some(STRANDED_PARK_REASON.to_owned()),
                Some("answer".to_owned()),
            )
        });

        if should_hold && let Some((end, event_id)) = appended {
            let lock = WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
            ingress::write_cursor(
                store.paths(),
                &HookDrainCursor {
                    applied: end,
                    claimed: end,
                    applied_event_id: Some(event_id.clone()),
                    claimed_event_id: Some(event_id),
                    ..Default::default()
                },
                &lock,
            )
            .unwrap();
            drop(lock);
            let after_first = settle_stranded_park(&store, &parked, None).unwrap();
            let after_second = settle_stranded_park(&store, &parked, Some(at)).unwrap();
            let settled = load(store.paths(), &parked.run_id).unwrap();
            actual_drained.push((
                name,
                after_first,
                after_second,
                settled.status,
                settled.parked_at,
                settled.failure_tail,
                settled.last_message,
            ));
            expected_drained.push((
                name,
                ParkCheck::Stranded(at),
                ParkCheck::Settled,
                RunStatus::Failed,
                None,
                Some(STRANDED_PARK_REASON.to_owned()),
                Some("answer".to_owned()),
            ));
        }
    }

    assert_eq!(actual_pending, expected_pending);
    assert_eq!(actual_drained, expected_drained);
}

#[test]
fn compaction_without_a_wake_does_not_hold_a_stranded_park() {
    let (dir, paths, mut record) = setup();
    let runtime =
        crate::RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    record.status = RunStatus::Running;
    record.agent_id = Some("session".into());
    let at = Timestamp::now();
    record.parked_at = Some(at);
    create(store.paths(), &record).unwrap();
    for signal in [LifecycleSignal::Registered, LifecycleSignal::Compacting] {
        let observation = AgentLifecycleObservation::new(record.agent_id.clone(), signal);
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: "park-test",
                agent_kind: record.kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let snapshot = store.snapshot_cached().unwrap();
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| Some(&agent.agent_id) == record.agent_id.as_ref())
        .unwrap();
    assert!(agent.compacting_since.is_some());
    assert!(store.list_messages().unwrap().is_empty());
    assert_eq!(
        settle_stranded_park(&store, &record, None).unwrap(),
        ParkCheck::Stranded(at)
    );
    assert_eq!(
        settle_stranded_park(&store, &record, Some(at)).unwrap(),
        ParkCheck::Settled
    );
    let settled = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(settled.status, RunStatus::Failed);
    assert_eq!(settled.failure_tail.as_deref(), Some(STRANDED_PARK_REASON));
}

/// A park whose turn end carried no transcript path is woken by a turn start
/// that does: clearing the park cannot swallow the late-path fold the
/// non-Claude adapters depend on.
#[test]
fn parked_wake_turn_folds_its_first_transcript_path() {
    let (_dir, paths, record) = setup();
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    assert!(
        record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
            Some(OwedWake::Wait)
        })
        .unwrap()
        .is_none()
    );
    let parked = load(&paths, &record.run_id).unwrap();
    assert!(parked.parked_at.is_some());
    assert_eq!(parked.transcript_path, None);

    observation.signal = LifecycleSignal::TurnStarted { turn_id: None };
    observation.transcript_path = Some("/tmp/late.jsonl".to_owned());
    record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
        panic!("turn start must not read owed")
    })
    .unwrap();
    let woken = load(&paths, &record.run_id).unwrap();
    assert_eq!(woken.parked_at, None);
    assert_eq!(woken.status, RunStatus::Running);
    assert_eq!(woken.transcript_path, observation.transcript_path);
}

#[test]
fn fold_lifecycle_maps_each_disposition_to_its_run_status() {
    for (signal, expected) in [
        (
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            RunStatus::Completed,
        ),
        (
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
            RunStatus::Failed,
        ),
        (
            LifecycleSignal::TurnInterrupted { turn_id: None },
            RunStatus::Canceled,
        ),
        (LifecycleSignal::Ended, RunStatus::Failed),
    ] {
        for owed in [None, Some(OwedWake::Wait)] {
            let (_dir, paths, record) = setup();
            let observation = AgentLifecycleObservation::new(
                Some(AgentSessionId::from("sess-1")),
                signal.clone(),
            );
            let mut consulted = false;
            let completed =
                record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
                    let _guard = WorkspaceLock::try_acquire(&paths.workspace_lock)
                        .unwrap()
                        .expect("owed reads must precede the workspace lock");
                    consulted = true;
                    owed
                })
                .unwrap();
            assert_eq!(consulted, expected == RunStatus::Completed);
            let parked = expected == RunStatus::Completed && owed.is_some();
            assert_eq!(completed.is_none(), parked);
            let persisted = load(&paths, &record.run_id).unwrap();
            assert_eq!(
                persisted.status,
                if parked { RunStatus::Running } else { expected },
                "{:?}",
                observation.signal
            );
            assert_eq!(persisted.parked_at.is_some(), parked);
            assert_eq!(persisted.completed_at.is_none(), parked);
        }
    }
}

#[test]
fn parked_run_resumes_and_completes_once() {
    assert_parked_run_resumes(LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: None,
        native_key: None,
        turn_id: None,
    });
}

#[test]
fn parked_run_resumes_at_a_blocking_prompt() {
    assert_parked_run_resumes(LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: crate::agents::AskKind::Permission,
        ask_id: None,
        detail: None,
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
}

fn assert_parked_run_resumes(signal: LifecycleSignal) {
    let (_dir, paths, record) = setup();
    let mut ended = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    ended.transcript_path = Some("/tmp/parked.jsonl".to_owned());
    assert!(
        record_lifecycle(
            &paths,
            &record.run_id,
            "claude",
            &ended,
            Some("waiting".to_owned()),
            || Some(OwedWake::Wait)
        )
        .unwrap()
        .is_none()
    );
    let parked = load(&paths, &record.run_id).unwrap();
    assert_eq!(parked.status, RunStatus::Running);
    assert!(parked.parked_at.is_some());
    assert_eq!(parked.completed_at, None);
    assert_eq!(parked.transcript_path, ended.transcript_path);
    assert_eq!(parked.last_message.as_deref(), Some("waiting"));

    let mut observation = ended.clone();
    observation.signal = signal;
    record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
        panic!("non-completion must not read owed")
    })
    .unwrap();
    let running = load(&paths, &record.run_id).unwrap();
    assert_eq!(running.parked_at, None);
    assert_eq!(running.parked_answer.as_deref(), Some("waiting"));
    assert_eq!(running.status, RunStatus::Running);
    observation.signal = LifecycleSignal::TurnStarted { turn_id: None };
    record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
        panic!("turn start must not read owed")
    })
    .unwrap();
    let running = load(&paths, &record.run_id).unwrap();
    assert_eq!(running.parked_at, None);
    assert_eq!(running.parked_answer.as_deref(), Some("waiting"));
    assert_eq!(running.follow_ups, record.follow_ups);
    assert_eq!(running.status, RunStatus::Running);

    let completed = record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &ended,
        Some("done".to_owned()),
        || None,
    )
    .unwrap()
    .expect("terminal update");
    assert_eq!(completed.status, RunStatus::Completed);
    assert_eq!(completed.parked_at, None);
    assert_eq!(
        completed.last_message.as_deref(),
        Some("waiting\n\n---\n\ndone")
    );
    assert!(
        record_lifecycle(&paths, &record.run_id, "claude", &ended, None, || None)
            .unwrap()
            .is_none()
    );
    assert_eq!(load(&paths, &record.run_id).unwrap(), completed);
}

#[test]
fn out_of_turn_signals_leave_the_run_parked() {
    let (_dir, paths, record) = setup();
    let parked = fold_turn(&paths, &record.run_id, turn_ended(), Some("waiting"), true);
    for signal in [
        LifecycleSignal::Registered,
        LifecycleSignal::Compacting,
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: false,
        },
    ] {
        let unchanged = fold_turn(&paths, &record.run_id, signal, None, false);
        assert_eq!(unchanged.parked_at, parked.parked_at);
        assert_eq!(unchanged.parked_answer, None);
    }
}

#[test]
fn tool_use_prevents_settlement_by_a_stale_strand_check() {
    let (dir, paths, record) = setup();
    let runtime =
        crate::RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let parked = fold_turn(
        store.paths(),
        &record.run_id,
        turn_ended(),
        Some("waiting"),
        true,
    );
    fold_turn(
        store.paths(),
        &record.run_id,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
        None,
        false,
    );
    assert_eq!(
        settle_stranded_park(&store, &parked, parked.parked_at).unwrap(),
        ParkCheck::Live
    );
    let running = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(running.status, RunStatus::Running);
    assert_eq!(running.parked_at, None);
}

/// Folds one root observation of `child`; a turn end parks when `owed`.
fn fold_turn(
    paths: &StatePaths,
    run_id: &RunId,
    signal: LifecycleSignal,
    message: Option<&str>,
    owed: bool,
) -> RunRecord {
    let observation = AgentLifecycleObservation::new(Some("child".into()), signal);
    record_lifecycle(
        paths,
        run_id,
        "claude",
        &observation,
        message.map(str::to_owned),
        || owed.then_some(OwedWake::Wait),
    )
    .unwrap();
    load(paths, run_id).unwrap()
}

fn turn_ended() -> LifecycleSignal {
    LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    }
}

fn turn_started() -> LifecycleSignal {
    LifecycleSignal::TurnStarted { turn_id: None }
}

#[test]
fn a_parked_answer_keeps_every_turn_in_order() {
    for (last, expected) in [
        (Some("three"), "one\n\n---\n\ntwo\n\n---\n\nthree"),
        (Some(""), "one\n\n---\n\ntwo"),
        (None, "one\n\n---\n\ntwo"),
    ] {
        let (_dir, paths, record) = setup();
        let id = &record.run_id;
        // A replayed Stop of the parked turn replaces that turn's text.
        for _ in 0..2 {
            let parked = fold_turn(&paths, id, turn_ended(), Some("one"), true);
            assert!(parked.parked_at.is_some());
            assert_eq!(parked.last_message.as_deref(), Some("one"));
            assert_eq!(parked.parked_answer, None);
        }
        let woke = fold_turn(&paths, id, turn_started(), None, false);
        assert_eq!(woke.parked_answer.as_deref(), Some("one"));
        let parked = fold_turn(&paths, id, turn_ended(), Some("two"), true);
        assert_eq!(parked.last_message.as_deref(), Some("one\n\n---\n\ntwo"));
        fold_turn(&paths, id, turn_started(), None, false);
        let settled = fold_turn(&paths, id, turn_ended(), last, false);
        assert_eq!(settled.status, RunStatus::Completed, "{last:?}");
        assert_eq!(settled.last_message.as_deref(), Some(expected), "{last:?}");
        assert_eq!(settled.parked_answer.as_deref(), Some("one\n\n---\n\ntwo"));
    }
}

#[test]
fn assistant_messages_compose_after_the_parked_answer() {
    let (_dir, paths, record) = setup();
    let id = &record.run_id;
    fold_turn(&paths, id, turn_ended(), Some("waiting"), true);
    fold_turn(&paths, id, turn_started(), None, false);
    for draft in ["draft", "final"] {
        record_assistant_message(&paths, id, "claude", &"child".into(), draft.into()).unwrap();
        assert_eq!(
            load(&paths, id).unwrap().last_message,
            Some(format!("waiting\n\n---\n\n{draft}"))
        );
    }
    // A duplicate turn start after the unpark seals nothing new.
    let replayed = fold_turn(&paths, id, turn_started(), None, false);
    assert_eq!(replayed.parked_answer.as_deref(), Some("waiting"));
    let settled = fold_turn(&paths, id, turn_ended(), None, false);
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(
        settled.last_message.as_deref(),
        Some("waiting\n\n---\n\nfinal")
    );
}

#[test]
fn a_reopen_after_a_parked_answer_starts_a_fresh_one() {
    let (_dir, paths, mut record) = setup();
    record.subagent = true;
    record.agent_name = Some("child".into());
    create(&paths, &record).unwrap();
    let id = &record.run_id;
    fold_turn(&paths, id, turn_ended(), Some("report"), true);
    fold_turn(&paths, id, turn_started(), None, false);
    fold_turn(&paths, id, turn_ended(), Some("woke"), false);
    let out = paths.out_reader_dir(Some("child"));
    assert_eq!(
        std::fs::read_to_string(out.join("child.output")).unwrap(),
        "report\n\n---\n\nwoke\n"
    );
    let reopened = fold_turn(&paths, id, turn_started(), None, false);
    assert_eq!(reopened.follow_ups, 1);
    assert_eq!(reopened.parked_answer, None);
    fold_turn(&paths, id, turn_ended(), Some("follow-up"), false);
    assert_eq!(
        std::fs::read_to_string(out.join("child.output")).unwrap(),
        "report\n\n---\n\nwoke\n"
    );
    assert_eq!(
        std::fs::read_to_string(out.join("child.2.output")).unwrap(),
        "follow-up\n"
    );
}

#[test]
fn terminal_writes_clear_parked_runs() {
    for status in [RunStatus::Canceled, RunStatus::TimedOut, RunStatus::Failed] {
        let (_dir, paths, record) = setup();
        let mut observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-1")),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        );
        record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
            Some(OwedWake::Subagents)
        })
        .unwrap();
        assert!(load(&paths, &record.run_id).unwrap().parked_at.is_some());
        match status {
            RunStatus::Canceled => {
                cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
            }
            RunStatus::TimedOut => {
                timeout(&paths, &runtime_for(&paths), &record.run_id).unwrap();
            }
            _ => {
                observation.signal = LifecycleSignal::Ended;
                record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
                    panic!("failure must not read owed")
                })
                .unwrap()
                .expect("terminal update");
            }
        }
        let terminal = load(&paths, &record.run_id).unwrap();
        assert_eq!(terminal.status, status);
        assert_eq!(terminal.parked_at, None);
    }
}

#[test]
fn lifecycle_completion_writes_terminal_record_once() {
    let (_dir, paths, record) = setup();
    let observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let completed = record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &observation,
        Some("done".to_owned()),
        || None,
    )
    .unwrap()
    .expect("terminal update");
    assert_eq!(completed.status, RunStatus::Completed);
    assert_eq!(completed.last_message.as_deref(), Some("done"));
    assert_eq!(completed.agent_id.as_deref(), Some("sess-1"));

    let repeated = record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &observation,
        Some("done".to_owned()),
        || None,
    )
    .unwrap();
    assert!(repeated.is_none());
}

#[test]
fn subagent_observation_does_not_complete_parent_run() {
    let (_dir, paths, record) = setup();
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    observation.parent_agent_id = Some(AgentSessionId::from("sess-parent"));

    let update = record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &observation,
        Some("child done".to_owned()),
        || panic!("subagent observation must not read owed"),
    )
    .unwrap();
    assert!(update.is_none());
    let after = load(&paths, &record.run_id).unwrap();
    assert_eq!(after.status, RunStatus::Pending);
    assert_eq!(after.last_message, None);
}

#[test]
fn same_kind_child_process_does_not_complete_bound_parent_run() {
    let (_dir, paths, record) = setup();
    let parent = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    record_lifecycle(&paths, &record.run_id, "claude", &parent, None, || None).unwrap();

    let child = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-child")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let update = record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &child,
        Some("child done".to_owned()),
        || None,
    )
    .unwrap();

    assert!(update.is_none());
    let after = load(&paths, &record.run_id).unwrap();
    assert_eq!(after.status, RunStatus::Running);
    assert_eq!(after.agent_id.as_deref(), Some("sess-parent"));
    assert_eq!(after.last_message, None);
}

#[test]
fn terminal_transitions_are_once_only_and_map_exit_codes() {
    let (_dir, paths, record) = setup();
    let timed_out = timeout(&paths, &runtime_for(&paths), &record.run_id).unwrap();
    assert_eq!(timed_out.status, RunStatus::TimedOut);
    assert!(timed_out.completed_at.is_some());
    assert_eq!(timed_out.status.exit_code(), 124);

    assert!(
        fail_if_nonterminal(&paths, &runtime_for(&paths), &record.run_id, "late")
            .unwrap()
            .is_none()
    );
    let still_timed_out = load(&paths, &record.run_id).unwrap();
    assert_eq!(still_timed_out.status, RunStatus::TimedOut);
    assert_eq!(still_timed_out.failure_tail, None);

    let (_dir, paths, record) = setup();
    let (canceled, wrote) = cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
    assert!(wrote);
    assert_eq!(canceled.status, RunStatus::Canceled);
    assert!(canceled.completed_at.is_some());
    assert_eq!(canceled.status.exit_code(), 130);

    let (still_canceled, wrote) = cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
    assert!(!wrote);
    assert_eq!(still_canceled.status, RunStatus::Canceled);

    let (_dir, paths, record) = setup();
    let (budgeted, wrote) =
        budget_exceeded(&paths, &runtime_for(&paths), &record.run_id, Some(5.25)).unwrap();
    assert!(wrote);
    assert_eq!(budgeted.status, RunStatus::BudgetExceeded);
    assert_eq!(budgeted.cost_usd, Some(5.25));
    assert_eq!(budgeted.status.exit_code(), 125);

    assert_eq!(RunStatus::Completed.exit_code(), 0);
    assert_eq!(RunStatus::Failed.exit_code(), 1);
    assert_eq!(RunStatus::VerifyFailed.exit_code(), 123);
    assert_eq!(RunStatus::BudgetExceeded.exit_code(), 125);
    assert!(RunStatus::Failed.is_retryable());
    assert!(RunStatus::VerifyFailed.is_terminal());
    assert!(!RunStatus::VerifyFailed.is_retryable());
    assert!(!RunStatus::Completed.is_retryable());
    assert!(!RunStatus::TimedOut.is_retryable());
    assert!(!RunStatus::BudgetExceeded.is_retryable());
    assert!(!RunStatus::Canceled.is_retryable());
    assert!(RunStatus::BudgetExceeded.is_terminal());
    assert!(RunStatus::Canceled.is_terminal());
}

#[test]
fn paths_cancellation_wakes_only_the_first_terminal_transition() {
    let (dir, paths, record) = setup();
    let runtime = crate::RuntimePaths::under(record.workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let socket = std::os::unix::net::UnixDatagram::bind(crate::store::run::run_socket_path(
        &runtime,
        &record.run_id,
    ))
    .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let canceled = cancel_and_wake_paths(
        &paths,
        &runtime,
        &record.run_id,
        Some(CancelReason::ParentEnded),
    )
    .unwrap();
    assert_eq!(canceled.status, RunStatus::Canceled);
    assert_eq!(canceled.cancel_reason, Some(CancelReason::ParentEnded));
    assert_eq!(
        load(&paths, &record.run_id).unwrap().cancel_reason,
        Some(CancelReason::ParentEnded),
        "the reason is written with the Canceled status"
    );
    let mut frame = [0; 1024];
    assert!(
        socket.recv(&mut frame).is_ok(),
        "new cancellation wakes waiter"
    );
    let unchanged = cancel_and_wake_paths(
        &paths,
        &runtime,
        &record.run_id,
        Some(CancelReason::ParentEnded),
    )
    .unwrap();
    assert_eq!(unchanged.updated_at, canceled.updated_at);
    assert!(
        socket.recv(&mut frame).is_err(),
        "idempotent cancellation sends no wake"
    );
}

#[test]
fn verify_transitions_reopen_completed_runs_and_finish_once() {
    let (_dir, paths, record) = setup();
    let completed = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    record_lifecycle(&paths, &record.run_id, "claude", &completed, None, || None)
        .unwrap()
        .expect("completed run");
    let first = RunVerify {
        cmd: "cargo xtask test run".to_owned(),
        attempts: 1,
        passed: false,
        code: Some(1),
        timed_out: false,
        output: "red".to_owned(),
    };

    let reopened = reopen_for_verify(&paths, &record.run_id, first.clone()).unwrap();
    assert_eq!(reopened.follow_ups, record.follow_ups);
    assert_eq!(reopened.status, RunStatus::Running);
    assert_eq!(reopened.completed_at, None);
    assert_eq!(reopened.verify.as_ref(), Some(&first));
    assert!(reopen_for_verify(&paths, &record.run_id, first.clone()).is_err());

    record_lifecycle(&paths, &record.run_id, "claude", &completed, None, || None)
        .unwrap()
        .expect("second completed turn");
    let second = RunVerify {
        attempts: 2,
        output: "still red".to_owned(),
        ..first
    };
    let failed = verify_failed(&paths, &record.run_id, second.clone()).unwrap();
    assert_eq!(failed.status, RunStatus::VerifyFailed);
    assert_eq!(failed.verify.as_ref(), Some(&second));
    let updated_at = failed.updated_at;

    let repeated = verify_failed(&paths, &record.run_id, second).unwrap();
    assert_eq!(repeated.updated_at, updated_at);
}

fn completed_for_verify() -> (tempfile::TempDir, StatePaths, RunRecord) {
    let (dir, paths, record) = setup();
    let completed = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let record = record_lifecycle(&paths, &record.run_id, "claude", &completed, None, || None)
        .unwrap()
        .expect("completed run");
    assert_eq!(record.status, RunStatus::Completed);
    (dir, paths, record)
}

fn red_verify(attempts: u32) -> RunVerify {
    RunVerify {
        cmd: "cargo xtask test run".to_owned(),
        attempts,
        passed: false,
        code: Some(1),
        timed_out: false,
        output: "red".to_owned(),
    }
}

#[test]
fn settle_verify_cancels_after_storing_the_verify() {
    let (_dir, paths, record) = completed_for_verify();
    let verify = RunVerify {
        passed: true,
        ..red_verify(3)
    };
    let VerifyStep::Settled(settled) =
        settle_verify(&paths, &record.run_id, verify.clone(), true, false, 3).unwrap()
    else {
        panic!("a requested cancellation settles the run");
    };
    assert_eq!(settled.status, RunStatus::Canceled);
    assert_eq!(settled.verify.as_ref(), Some(&verify));
}

#[test]
fn settle_verify_keeps_a_passed_run_completed() {
    let (_dir, paths, record) = completed_for_verify();
    let verify = RunVerify {
        passed: true,
        code: Some(0),
        ..red_verify(3)
    };
    let VerifyStep::Settled(settled) =
        settle_verify(&paths, &record.run_id, verify.clone(), false, false, 3).unwrap()
    else {
        panic!("a pass settles the run");
    };
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.verify.as_ref(), Some(&verify));
}

#[test]
fn settle_verify_fails_a_red_run_at_the_attempt_cap() {
    let (_dir, paths, record) = completed_for_verify();
    let VerifyStep::Settled(settled) =
        settle_verify(&paths, &record.run_id, red_verify(3), false, false, 3).unwrap()
    else {
        panic!("the attempt cap settles the run");
    };
    assert_eq!(settled.status, RunStatus::VerifyFailed);
    assert_eq!(settled.verify.as_ref(), Some(&red_verify(3)));
}

#[test]
fn settle_verify_reopens_a_red_run_under_the_cap() {
    let (_dir, paths, record) = completed_for_verify();
    let VerifyStep::Reprompt(reopened) =
        settle_verify(&paths, &record.run_id, red_verify(1), false, false, 3).unwrap()
    else {
        panic!("a red verify under the cap re-prompts");
    };
    assert_eq!(reopened.status, RunStatus::Running);
    assert_eq!(reopened.completed_at, None);
    assert_eq!(reopened.verify.as_ref(), Some(&red_verify(1)));
}

#[test]
fn lifecycle_spend_is_stamped_before_the_workflow_wake() {
    assert_spend_before_workflow_wake(SpendWake::Hook);
}

#[test]
fn session_exit_spend_is_stamped_before_the_workflow_wake() {
    assert_spend_before_workflow_wake(SpendWake::SessionExit);
}

#[test]
fn an_expired_hold_wakes_its_workflow_once_with_spend() {
    assert_spend_before_workflow_wake(SpendWake::ExpiredHold);
}

#[test]
fn a_cancel_wakes_its_workflow_once_with_spend() {
    assert_spend_before_workflow_wake(SpendWake::Cancel);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpendWake {
    Hook,
    SessionExit,
    ExpiredHold,
    Cancel,
}

fn assert_spend_before_workflow_wake(end: SpendWake) {
    use std::sync::Mutex;
    use tracing_subscriber::prelude::*;

    struct WakeCost {
        paths: StatePaths,
        run_id: RunId,
        costs: Arc<Mutex<Vec<Option<f64>>>>,
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WakeCost {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    if field.name() == "message"
                        && format!("{value:?}").contains("could not wake the workflow run")
                    {
                        self.costs
                            .lock()
                            .unwrap()
                            .push(load(&self.paths, &self.run_id).unwrap().cost_usd);
                    }
                },
            );
        }
    }

    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    record.agent_id = Some("priced-session".into());
    match end {
        SpendWake::SessionExit => {
            record.lifecycle = crate::store::run::RunLifecycle::Session;
            record.status = RunStatus::Running;
        }
        SpendWake::ExpiredHold => {
            record.status = RunStatus::Running;
            record.interrupted_at = Some(Timestamp::now() - Duration::from_secs(61));
        }
        SpendWake::Hook | SpendWake::Cancel => {}
    }
    // A workflow record that cannot be read makes the wake observable synchronously without
    // spawning a child: a run that is simply gone is skipped without a warning.
    let workflow = crate::ids::WorkflowRunId::new();
    std::fs::create_dir_all(paths.workflow_run(&workflow).record).unwrap();
    record.workflow_step = Some(crate::store::workflow_run::Pin {
        run: workflow,
        step: 1,
        attempt: 1,
    });
    create(&paths, &record).unwrap();
    let mut context = crate::agents::AgentContext::new("claude", Timestamp::now());
    context.cost = Some(crate::agents::AgentCost {
        total_cost_usd: Some(1.25),
        ..Default::default()
    });
    crate::store::agent_context::write(
        store.runtime_paths(),
        "claude",
        "priced-session",
        &context,
        None,
        false,
    )
    .unwrap();
    let costs = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(WakeCost {
        paths,
        run_id: record.run_id.clone(),
        costs: costs.clone(),
    });
    let ended = AgentLifecycleObservation::new(record.agent_id.clone(), LifecycleSignal::Ended);
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    let settled = tracing::subscriber::with_default(subscriber, || match end {
        SpendWake::SessionExit => {
            let settled = settle_session_exit(&store, &record.run_id, None, || {
                panic!("registered run capture")
            })
            .unwrap();
            assert!(
                settled.is_some(),
                "provider exit must settle a registered session run"
            );
            settled.unwrap()
        }
        SpendWake::Hook => settle_lifecycle(&store, &record.run_id, adapter, &ended, None, None)
            .unwrap()
            .unwrap(),
        SpendWake::ExpiredHold => expire_interrupt(&store, &record.run_id, None)
            .unwrap()
            .expect("an expired hold settles"),
        SpendWake::Cancel => cancel_and_wake(&store, &record.run_id).unwrap(),
    });
    assert_eq!(settled.cost_usd, Some(1.25));
    assert_eq!(
        *costs.lock().unwrap(),
        vec![Some(1.25)],
        "the workflow wake must see the stamped spend exactly once"
    );
}

#[test]
fn record_spend_persists_tokens_and_ignores_non_finite_cost() {
    let (_dir, paths, record) = setup();

    let updated = record_spend(
        &paths,
        &record.run_id,
        Some(f64::NAN),
        Some(1_200),
        Some(340),
    )
    .unwrap();

    assert_eq!(updated.cost_usd, None);
    assert_eq!(updated.input_tokens, Some(1_200));
    assert_eq!(updated.output_tokens, Some(340));
    let unchanged = record_spend(&paths, &record.run_id, None, None, None).unwrap();
    assert_eq!(unchanged, updated);

    for invalid in [f64::INFINITY, -1.0] {
        let unchanged = record_spend(&paths, &record.run_id, Some(invalid), None, None).unwrap();
        assert_eq!(unchanged, updated);
    }
}

#[test]
fn lifecycle_and_assistant_messages_require_matching_live_root_run() {
    let (_dir, paths, record) = setup();
    let started = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );

    assert!(
        record_lifecycle(&paths, &record.run_id, "codex", &started, None, || None)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        load(&paths, &record.run_id).unwrap().status,
        RunStatus::Pending
    );

    record_lifecycle(&paths, &record.run_id, "claude", &started, None, || None).unwrap();
    record_assistant_message(
        &paths,
        &record.run_id,
        "claude",
        &AgentSessionId::from("sess-1"),
        "matching".to_owned(),
    )
    .unwrap();
    for (kind, session) in [("codex", "sess-1"), ("claude", "sess-2")] {
        record_assistant_message(
            &paths,
            &record.run_id,
            kind,
            &AgentSessionId::from(session),
            "ignored".to_owned(),
        )
        .unwrap();
    }
    assert_eq!(
        load(&paths, &record.run_id)
            .unwrap()
            .last_message
            .as_deref(),
        Some("matching")
    );
}

#[test]
fn record_lifecycle_folds_transcript_path_on_run_writes() {
    let (_dir, paths, record) = setup();

    let mut started = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    started.transcript_path = Some("/tmp/first.jsonl".to_owned());
    assert!(
        record_lifecycle(&paths, &record.run_id, "claude", &started, None, || None)
            .unwrap()
            .is_none()
    );
    let running = load(&paths, &record.run_id).unwrap();
    assert_eq!(running.status, RunStatus::Running);
    assert_eq!(running.transcript_path.as_deref(), Some("/tmp/first.jsonl"));

    let mut tool = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Editing,
            name: None,
            native_key: None,
            turn_id: None,
        },
    );
    tool.transcript_path = Some("/tmp/second.jsonl".to_owned());
    record_lifecycle(&paths, &record.run_id, "claude", &tool, None, || None).unwrap();
    assert_eq!(
        load(&paths, &record.run_id)
            .unwrap()
            .transcript_path
            .as_deref(),
        Some("/tmp/first.jsonl"),
        "a non-terminal running observation does not add a run-store write"
    );

    let mut stopped = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    stopped.transcript_path = Some("/tmp/second.jsonl".to_owned());
    record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &stopped,
        Some("done".to_owned()),
        || None,
    )
    .unwrap();
    assert_eq!(
        load(&paths, &record.run_id)
            .unwrap()
            .transcript_path
            .as_deref(),
        Some("/tmp/second.jsonl")
    );
}

#[test]
fn record_lifecycle_folds_first_late_transcript_path() {
    let (_dir, paths, record) = setup_for("codex");

    let started = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    record_lifecycle(&paths, &record.run_id, "codex", &started, None, || None).unwrap();
    let running = load(&paths, &record.run_id).unwrap();
    assert_eq!(running.status, RunStatus::Running);
    assert_eq!(running.transcript_path, None);

    let mut tool = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Editing,
            name: None,
            native_key: None,
            turn_id: None,
        },
    );
    tool.transcript_path = Some("/tmp/late.jsonl".to_owned());
    record_lifecycle(&paths, &record.run_id, "codex", &tool, None, || None).unwrap();
    assert_eq!(
        load(&paths, &record.run_id)
            .unwrap()
            .transcript_path
            .as_deref(),
        Some("/tmp/late.jsonl")
    );
}

#[test]
fn live_status_joins_agent_state() {
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
    let mut record = RunRecord::new(
        workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "go".to_owned(),
        Path::new("/tmp/rimz-run").to_path_buf(),
    );
    record.status = RunStatus::Running;
    record.agent_id = Some(AgentSessionId::from("sess-1"));
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%7");
    let mut pane = PaneRef::from_id(pane_id.clone());
    pane.session_name = "rimz-test".to_owned();
    let mut agent = agent_state("claude", "sess-1", AgentStatus::Waiting);
    agent.phase = TurnPhase::Idle;
    agent.pane = Some(pane);
    agent.usage.set_percent(42);
    agent.waiting_since = Some(Timestamp::UNIX_EPOCH);
    let snapshot =
        SidebarSnapshot::build_with_agents(workspace_id, vec![agent], Timestamp::UNIX_EPOCH);

    let live = live_status(&record, &snapshot).expect("live status");
    assert_eq!(live.agent_status, AgentStatus::Waiting);
    assert_eq!(live.phase, TurnPhase::Idle);
    assert_eq!(live.pane_id.as_ref(), Some(&pane_id));
    assert_eq!(live.context_pct, Some(42));
    assert_eq!(live.parked_at, None);

    record.parked_at = Some(Timestamp::UNIX_EPOCH);
    let parked = live_status(&record, &snapshot).expect("parked live status");
    assert_eq!(parked.parked_at, Some(Timestamp::UNIX_EPOCH));
}

#[test]
fn live_status_keeps_raw_waiting_with_permission_review_evidence() {
    let since = Timestamp::from_second(1_000).unwrap();
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
    let mut record = RunRecord::new(
        workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "go".to_owned(),
        PathBuf::from("/tmp/rimz-run"),
    );
    record.agent_id = Some("review".into());
    let mut agent = agent_state("codex", "review", AgentStatus::Waiting);
    agent.last_activity = since;
    agent.waiting_since = Some(since);
    agent.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: None,
        native_key: None,
        since,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    for mode in [
        Some(PermissionMode::Auto),
        Some(PermissionMode::AutoApprove),
        None,
    ] {
        agent.mode = mode;
        let snapshot = SidebarSnapshot::build_with_agents(
            workspace_id.clone(),
            vec![agent.clone()],
            Timestamp::from_second(1_059).unwrap(),
        );
        let live = live_status(&record, &snapshot).unwrap();
        assert_eq!(live.agent_status, AgentStatus::Waiting);
        let json = serde_json::to_value(live).unwrap();
        if mode.is_some() {
            assert_eq!(
                json["permission_review_until"],
                serde_json::json!(since + Duration::from_secs(60))
            );
        } else {
            assert!(json.get("permission_review_until").is_none());
        }
    }
    for mode in [PermissionMode::Auto, PermissionMode::AutoApprove] {
        let mut settled = agent.clone();
        settled.mode = Some(mode);
        settled.context = Some(crate::agents::AgentContext {
            permission_settle: Some(crate::agents::context::PermissionSettle {
                ask_since: since,
                at: since + Duration::from_secs(2),
            }),
            ..Default::default()
        });
        let snapshot = SidebarSnapshot::build_with_agents(
            workspace_id.clone(),
            vec![settled],
            since + Duration::from_secs(61),
        );
        let live = live_status(&record, &snapshot).unwrap();
        assert_eq!(live.agent_status, AgentStatus::Waiting);
        assert!(
            serde_json::to_value(live)
                .unwrap()
                .get("permission_review_until")
                .is_none()
        );
    }
}

#[test]
fn live_status_is_absent_for_unbound_or_terminal_runs() {
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
    let mut record = RunRecord::new(
        workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "go".to_owned(),
        Path::new("/tmp/rimz-run").to_path_buf(),
    );
    record.status = RunStatus::Running;
    let snapshot = SidebarSnapshot::build_with_agents(
        workspace_id,
        vec![agent_state("claude", "sess-1", AgentStatus::Running)],
        Timestamp::UNIX_EPOCH,
    );
    assert!(live_status(&record, &snapshot).is_none());

    record.agent_id = Some(AgentSessionId::from("sess-1"));
    record.status = RunStatus::Completed;
    assert!(live_status(&record, &snapshot).is_none());
}

#[test]
fn record_pane_persists_launch_pane_id() {
    let (_dir, paths, record) = setup();
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%7");

    let updated = record_pane(&paths, &record.run_id, pane_id.clone()).unwrap();
    assert_eq!(updated.pane_id.as_ref(), Some(&pane_id));
    assert_eq!(
        load(&paths, &record.run_id).unwrap().pane_id.as_ref(),
        Some(&pane_id)
    );
}

#[test]
fn record_provider_process_persists_pid_reuse_guard() {
    let (_dir, paths, record) = setup();

    let updated =
        record_provider_process(&paths, &record.run_id, 42, Some("start-42".to_owned())).unwrap();

    assert_eq!(updated.provider_pid, Some(42));
    assert_eq!(updated.provider_process_start.as_deref(), Some("start-42"));
    let loaded = load(&paths, &record.run_id).unwrap();
    assert_eq!(loaded.provider_pid, Some(42));
    assert_eq!(loaded.provider_process_start.as_deref(), Some("start-42"));
}

#[test]
fn fail_if_nonterminal_writes_the_reason_with_the_failed_status() {
    let (_dir, paths, record) = setup();
    let reason = format!("{}{}\n", "a".repeat(FAILURE_TAIL_CAP), "b".repeat(20));
    let failed = fail_if_nonterminal(&paths, &runtime_for(&paths), &record.run_id, &reason)
        .unwrap()
        .expect("newly failed");
    assert_eq!(failed.status, RunStatus::Failed);
    let stored = load(&paths, &record.run_id).unwrap();
    assert_eq!(stored.status, RunStatus::Failed);
    let tail = stored.failure_tail.expect("reason");
    assert_eq!(tail.len(), FAILURE_TAIL_CAP);
    assert!(tail.ends_with('b'));

    let (_dir, paths, record) = setup();
    record_failure_tail(&paths, &record.run_id, None, "pane tail").unwrap();
    let failed = fail_if_nonterminal(&paths, &runtime_for(&paths), &record.run_id, "launch error")
        .unwrap()
        .expect("newly failed");
    assert_eq!(failed.failure_tail.as_deref(), Some("pane tail"));

    let (_dir, paths, record) = setup();
    let failed = fail_if_nonterminal(&paths, &runtime_for(&paths), &record.run_id, " \n")
        .unwrap()
        .expect("a blank reason still fails the run");
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.failure_tail, None);
}

#[test]
fn fail_step_refusal_fails_turn_and_session_runs_without_waking_workflow() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing_subscriber::prelude::*;

    struct CountWorkflowWakes(Arc<AtomicUsize>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountWorkflowWakes {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    if field.name() == "message"
                        && format!("{value:?}").contains("could not wake the workflow run")
                    {
                        self.0.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );
        }
    }

    let pane = PaneId::parse("tmux:%7").unwrap();
    let other_pane = PaneId::parse("tmux:%9").unwrap();
    let mut results = Vec::new();
    for case in [
        "turn_pending",
        "session_running_at_rest",
        "interrupted",
        "already_terminal",
        "handed_over",
        "keeps_existing_tail",
    ] {
        let (_dir, paths, mut record) = setup();
        let runtime_dir = tempfile::Builder::new()
            .prefix("rr")
            .tempdir_in("/tmp")
            .unwrap();
        let runtime = RuntimePaths::under(record.workspace_id.clone(), runtime_dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let workflow = crate::ids::WorkflowRunId::new();
        std::fs::create_dir_all(paths.workflow_run(&workflow).record).unwrap();
        record.workflow_step = Some(crate::store::workflow_run::Pin {
            run: workflow,
            step: 1,
            attempt: 1,
        });
        match case {
            "turn_pending" => {}
            "session_running_at_rest" => {
                record.lifecycle = crate::store::run::RunLifecycle::Session;
                record.status = RunStatus::Running;
                record.agent_id = Some("ses_registered".into());
            }
            "interrupted" => {
                record.interrupted_at = Some(Timestamp::now());
            }
            "already_terminal" => {
                record.status = RunStatus::Completed;
            }
            "handed_over" => {
                record.handed_over_from = Some(pane.clone());
            }
            "keeps_existing_tail" => {
                record.failure_tail = Some("earlier reason".into());
            }
            _ => unreachable!(),
        }
        create(&paths, &record).unwrap();

        #[cfg(unix)]
        let sock = {
            let sock_path = crate::store::run::run_socket_path(&runtime, &record.run_id);
            let sock = std::os::unix::net::UnixDatagram::bind(&sock_path).unwrap();
            sock.set_nonblocking(true).unwrap();
            sock
        };

        let wakes = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWorkflowWakes(wakes.clone()));
        let caller_pane = if case == "handed_over" {
            &pane
        } else {
            &other_pane
        };
        let wrote = tracing::subscriber::with_default(subscriber, || {
            fail_step_refusal(
                &paths,
                &runtime,
                &record.run_id,
                Some(caller_pane),
                "step refused launch",
            )
            .unwrap()
            .is_some()
        });
        let stored = load(&paths, &record.run_id).unwrap();
        #[cfg(unix)]
        let run_woken = {
            let mut buf = [0u8; 256];
            !matches!(
                sock.recv(&mut buf),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock
            )
        };
        #[cfg(not(unix))]
        let run_woken = false;
        results.push((
            case,
            wrote,
            stored.status,
            stored.failure_tail,
            wakes.load(Ordering::SeqCst),
            run_woken,
        ));
    }
    assert_eq!(
        results,
        vec![
            (
                "turn_pending",
                true,
                RunStatus::Failed,
                Some("step refused launch".to_owned()),
                0,
                false,
            ),
            (
                "session_running_at_rest",
                true,
                RunStatus::Failed,
                Some("step refused launch".to_owned()),
                0,
                false,
            ),
            (
                "interrupted",
                true,
                RunStatus::Canceled,
                Some("step refused launch".to_owned()),
                0,
                false,
            ),
            (
                "already_terminal",
                false,
                RunStatus::Completed,
                None,
                0,
                false
            ),
            ("handed_over", false, RunStatus::Pending, None, 0, false),
            (
                "keeps_existing_tail",
                true,
                RunStatus::Failed,
                Some("earlier reason".to_owned()),
                0,
                false,
            ),
        ]
    );
}

#[test]
fn fail_step_refusal_keeps_the_start_of_a_long_utf8_reason() {
    let (_dir, paths, record) = setup();
    let prefix = "a".repeat(FAILURE_TAIL_CAP - 1);
    let reason = format!("{prefix}é{}", "z".repeat(200));
    let settled = fail_step_refusal(&paths, &runtime_for(&paths), &record.run_id, None, &reason)
        .unwrap()
        .expect("newly failed");
    assert_eq!(settled.status, RunStatus::Failed);
    let stored = load(&paths, &record.run_id).unwrap();
    assert_eq!(stored.failure_tail.as_deref(), Some(prefix.as_str()));

    let (_dir, paths, record) = setup();
    let settled = fail_step_refusal(&paths, &runtime_for(&paths), &record.run_id, None, " \n\t ")
        .unwrap()
        .expect("blank reason still fails the run");
    assert_eq!(settled.status, RunStatus::Failed);
    assert_eq!(settled.failure_tail, None);
}

#[test]
fn record_failure_tail_persists_first_non_empty_tail() {
    let (_dir, paths, record) = setup();

    let stored = record_failure_tail(&paths, &record.run_id, None, "first\n\n").unwrap();
    assert_eq!(stored.failure_tail.as_deref(), Some("first"));

    let unchanged = record_failure_tail(&paths, &record.run_id, None, "second").unwrap();
    assert_eq!(unchanged.failure_tail.as_deref(), Some("first"));
    assert_eq!(
        load(&paths, &record.run_id)
            .unwrap()
            .failure_tail
            .as_deref(),
        Some("first")
    );
}

#[test]
fn record_failure_tail_ignores_empty_tail() {
    let (_dir, paths, record) = setup();

    let stored = record_failure_tail(&paths, &record.run_id, None, " \n\t").unwrap();

    assert_eq!(stored.failure_tail, None);
    assert_eq!(load(&paths, &record.run_id).unwrap().failure_tail, None);
}

#[test]
fn record_failure_tail_caps_stored_tail() {
    let (_dir, paths, record) = setup();
    let tail = format!("{}{}", "a".repeat(FAILURE_TAIL_CAP), "b".repeat(20));

    let stored = record_failure_tail(&paths, &record.run_id, None, &tail).unwrap();

    let stored = stored.failure_tail.expect("tail");
    assert_eq!(stored.len(), FAILURE_TAIL_CAP);
    assert!(stored.starts_with('a'));
    assert!(stored.ends_with('b'));
}

fn agent_state(kind: &str, id: &str, status: AgentStatus) -> AgentState {
    let mut agent = crate::sidebar::test_support::root_agent(kind, id, None);
    agent.name = None;
    agent.kind_ordinal = None;
    agent.status = status;
    agent.last_seen = Timestamp::UNIX_EPOCH;
    agent.last_activity = Timestamp::UNIX_EPOCH;
    agent.registered_at = Some(Timestamp::UNIX_EPOCH);
    agent
}

fn team_record(paths: &StatePaths, instance: &str) -> RunRecord {
    let mut record = RunRecord::new(
        paths.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "ship the feature".to_owned(),
        Path::new("/tmp/rimz-run").to_path_buf(),
    );
    record.agent_name = Some("lead".into());
    record.reader = Some("launcher".into());
    record.team = Some(crate::store::run::TeamRun {
        launch_id: "lead-launch".into(),
        instance: instance.parse().unwrap(),
    });
    record.turn = Some(next_turn(paths, &record).unwrap());
    create(paths, &record).unwrap();
    record
}

fn turn_end(agent: &str) -> AgentLifecycleObservation {
    AgentLifecycleObservation::new(
        Some(agent.into()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    )
}

#[test]
fn a_cross_kind_molt_keeps_the_leader_run_and_its_kind_follows_the_holder() {
    let (_dir, paths, _) = setup();
    let record = team_record(&paths, "forge#x");
    let mut predecessor = AgentState::stub("claude", "old", AgentStatus::Idle);
    predecessor.launch_id = Some("lead-launch".into());
    predecessor.name = Some("lead".into());
    let mut successor = AgentState::stub("codex", "new", AgentStatus::Running);
    successor.launch_id = predecessor.launch_id.clone();
    successor.name = predecessor.name.clone();
    successor.epoch = 1;
    let found = open_team_run(&paths, &successor)
        .unwrap()
        .expect("the replacement's launch finds the open team run");
    assert_eq!(found.run_id, record.run_id);
    assert!(found.matches_agent(&successor));
    record_lifecycle(
        &paths,
        &record.run_id,
        "codex",
        &turn_end("new"),
        None,
        || None,
    )
    .unwrap();
    record_assistant_message(
        &paths,
        &record.run_id,
        "codex",
        &"new".into(),
        "answer".into(),
    )
    .unwrap();
    let moved = load(&paths, &record.run_id).unwrap();
    assert_eq!(moved.kind.as_str(), "codex");
    assert_eq!(moved.agent_id.as_ref().map(|id| id.as_str()), Some("new"));
    assert_eq!(moved.last_message.as_deref(), Some("answer"));
    let mut back = predecessor.clone();
    back.agent_id = "back".into();
    back.epoch = 2;
    assert!(moved.matches_agent(&back));
    record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &turn_end("back"),
        None,
        || None,
    )
    .unwrap();
    let moved = load(&paths, &record.run_id).unwrap();
    assert_eq!(moved.kind.as_str(), "claude");
    assert_eq!(moved.agent_id.as_ref().map(|id| id.as_str()), Some("back"));
}

#[test]
fn team_run_keeps_the_leaders_last_message_across_turns_and_rows() {
    let (_dir, paths, _) = setup();
    let record = team_record(&paths, "forge#x");
    for (agent, answer) in [("lead-1", "first"), ("lead-2", "second")] {
        let terminal = record_lifecycle(
            &paths,
            &record.run_id,
            "claude",
            &turn_end(agent),
            Some(answer.into()),
            || None,
        )
        .unwrap();
        assert!(terminal.is_none(), "a turn end leaves a team run open");
        let stored = load(&paths, &record.run_id).unwrap();
        assert_eq!(stored.status, RunStatus::Running);
        assert_eq!(stored.last_message.as_deref(), Some(answer));
        assert_eq!(stored.agent_id.as_ref().map(|id| id.as_str()), Some(agent));
    }
    // A failed turn end is still one turn of the leader's, not the team's end.
    let errored = AgentLifecycleObservation::new(
        Some("lead-2".into()),
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
    );
    record_lifecycle(&paths, &record.run_id, "claude", &errored, None, || None).unwrap();
    record_assistant_message(
        &paths,
        &record.run_id,
        "claude",
        &"lead-3".into(),
        "third".into(),
    )
    .unwrap();
    let stored = load(&paths, &record.run_id).unwrap();
    assert!(!stored.status.is_terminal());
    assert_eq!(stored.last_message.as_deref(), Some("third"));
}

#[test]
fn team_run_settles_once_per_done_and_reopens_for_the_next() {
    let (_dir, paths, _) = setup();
    let first = team_record(&paths, "forge#x");
    let other = team_record(&paths, "forge#y");
    record_assistant_message(
        &paths,
        &first.run_id,
        "claude",
        &"lead-1".into(),
        "done".into(),
    )
    .unwrap();
    assert_eq!(
        open_team_run_for(
            &paths,
            &"forge#x".parse::<crate::ids::TeamInstanceId>().unwrap()
        )
        .unwrap()
        .map(|run| run.run_id),
        Some(first.run_id.clone())
    );
    assert!(
        reopen_team_run(
            &paths,
            &"forge#x".parse::<crate::ids::TeamInstanceId>().unwrap()
        )
        .unwrap()
        .is_none(),
        "one open run per cohort"
    );

    let report = crate::ids::MessageId::new();
    let settled = settle_team_run(&paths, &first.run_id, Some(&report), None)
        .unwrap()
        .expect("first Done settles the run");
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.report_message_id.as_ref(), Some(&report));
    assert!(
        settle_team_run(&paths, &first.run_id, Some(&report), None)
            .unwrap()
            .is_none()
    );
    let response = paths.out_reader_dir(Some("launcher")).join("lead.output");
    assert_eq!(std::fs::read_to_string(&response).unwrap(), "done\n");
    assert!(
        open_team_run_for(
            &paths,
            &"forge#x".parse::<crate::ids::TeamInstanceId>().unwrap()
        )
        .unwrap()
        .is_none()
    );

    let reopened = reopen_team_run(
        &paths,
        &"forge#x".parse::<crate::ids::TeamInstanceId>().unwrap(),
    )
    .unwrap()
    .expect("leaving Done opens the next stretch");
    assert_ne!(reopened.run_id, first.run_id);
    assert_eq!(reopened.team, first.team);
    assert_eq!(reopened.prompt, first.prompt);
    assert_eq!(reopened.reader.as_deref(), Some("launcher"));
    assert_eq!(reopened.last_message, None);
    // `other` took turn 2 under the same reader and name.
    assert_eq!(reopened.turn, Some(3));
    assert_eq!(
        open_team_run_for(
            &paths,
            &"forge#x".parse::<crate::ids::TeamInstanceId>().unwrap()
        )
        .unwrap()
        .map(|run| run.run_id),
        Some(reopened.run_id.clone())
    );
    record_assistant_message(
        &paths,
        &reopened.run_id,
        "claude",
        &"lead-1".into(),
        "done again".into(),
    )
    .unwrap();
    settle_team_run(&paths, &reopened.run_id, None, None)
        .unwrap()
        .expect("the next Done settles the reopened run");
    assert_eq!(
        std::fs::read_to_string(paths.out_reader_dir(Some("launcher")).join("lead.3.output"))
            .unwrap(),
        "done again\n"
    );
    assert_eq!(
        std::fs::read_to_string(&response).unwrap(),
        "done\n",
        "the queued report's file outlives the next stretch"
    );
    assert_eq!(
        open_team_run_for(
            &paths,
            &"forge#y".parse::<crate::ids::TeamInstanceId>().unwrap()
        )
        .unwrap()
        .map(|run| run.run_id),
        Some(other.run_id),
        "cohorts settle independently"
    );
}

#[test]
fn provider_startup_exit_reports_only_unprovoked_failures_within_the_window() {
    let exit = ProviderExit {
        fresh_launch: false,
        success: false,
        exit_code: Some(1),
        abrupt: false,
        signaled: false,
        relaunches: 3,
        startup: Duration::from_millis(1),
    };
    assert!(provider_startup_exit(exit));
    assert!(!provider_startup_exit(ProviderExit {
        exit_code: Some(crate::agents::capabilities::SESSION_STEP_REFUSED),
        ..exit
    }));
    assert!(!provider_startup_exit(ProviderExit {
        abrupt: true,
        ..exit
    }));
    assert!(!provider_startup_exit(ProviderExit {
        signaled: true,
        ..exit
    }));
    assert!(provider_startup_exit(ProviderExit {
        startup: Duration::from_secs(60),
        ..exit
    }));
    assert!(!provider_startup_exit(ProviderExit {
        success: true,
        exit_code: Some(0),
        ..exit
    }));
    assert!(!provider_startup_exit(ProviderExit {
        startup: Duration::from_secs(61),
        ..exit
    }));
}

#[test]
fn startup_relaunch_is_due_only_for_an_unopened_nonzero_exit_below_the_cap() {
    use StartupRelaunch::{Due, No, Spent};
    let died = ProviderExit {
        fresh_launch: true,
        success: false,
        exit_code: Some(1),
        abrupt: false,
        signaled: false,
        relaunches: 0,
        startup: Duration::from_secs(5),
    };
    let pending = StartupEvidence::Run(RunStatus::Pending);
    let provisional = StartupEvidence::Card { provisional: true };
    let slow = ProviderExit {
        startup: Duration::from_secs(3600),
        ..died
    };
    for relaunches in 0..3 {
        let exit = ProviderExit { relaunches, ..slow };
        assert_eq!(startup_relaunch(exit, pending, 3), Due, "{relaunches}");
    }
    assert_eq!(startup_relaunch(died, provisional, 3), Due);
    let at_window = ProviderExit {
        startup: Duration::from_secs(60),
        ..died
    };
    assert_eq!(startup_relaunch(at_window, provisional, 3), Due);
    let past_window = ProviderExit {
        startup: Duration::from_secs(61),
        ..died
    };
    assert_eq!(
        startup_relaunch(past_window, provisional, 3),
        No,
        "a provisional card is normal for a session nobody prompted"
    );
    assert_eq!(
        startup_relaunch(died, StartupEvidence::Card { provisional: false }, 3),
        No,
        "the card was adopted"
    );

    for evidence in [pending, provisional] {
        for (why, exit, cap) in [
            (
                "a configuration refusal",
                ProviderExit {
                    exit_code: Some(crate::agents::capabilities::SESSION_STEP_REFUSED),
                    ..died
                },
                3,
            ),
            (
                "a resume or fork",
                ProviderExit {
                    fresh_launch: false,
                    ..died
                },
                3,
            ),
            (
                "exit status 0",
                ProviderExit {
                    success: true,
                    exit_code: Some(0),
                    ..died
                },
                3,
            ),
            (
                "the wrapper ended the provider",
                ProviderExit {
                    abrupt: true,
                    ..died
                },
                3,
            ),
            (
                "a stop or interrupt signal",
                ProviderExit {
                    signaled: true,
                    ..died
                },
                3,
            ),
            ("the relaunch is disabled", died, 0),
        ] {
            assert_eq!(startup_relaunch(exit, evidence, cap), No, "{why}");
        }
        let spent = ProviderExit {
            relaunches: 3,
            ..died
        };
        assert_eq!(startup_relaunch(spent, evidence, 3), Spent);
    }
    let opened = ProviderExit {
        relaunches: 3,
        success: true,
        exit_code: Some(0),
        ..died
    };
    assert_eq!(
        startup_relaunch(opened, pending, 3),
        No,
        "the cap is spent only by a startup death"
    );

    for status in [
        RunStatus::Running,
        RunStatus::Completed,
        RunStatus::Failed,
        RunStatus::VerifyFailed,
        RunStatus::Canceled,
        RunStatus::TimedOut,
        RunStatus::BudgetExceeded,
    ] {
        assert_eq!(
            startup_relaunch(died, StartupEvidence::Run(status), 3),
            No,
            "{status:?}"
        );
    }
}

#[test]
fn a_detached_background_run_publishes_its_response_at_the_terminal_write() {
    let (_dir, paths, mut record) = setup();
    record.report_to = ReportTo::Nobody;
    record.agent_name = Some("worker".into());
    record.agent_id = Some("worker".into());
    record.reader = Some("launcher".into());
    create(&paths, &record).unwrap();
    record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &turn_end("worker"),
        Some("detached answer".into()),
        || None,
    )
    .unwrap();
    assert!(load(&paths, &record.run_id).unwrap().status.is_terminal());
    let path = paths.out_reader_dir(Some("launcher")).join("worker.output");
    assert_eq!(
        std::fs::read_to_string(&path).ok().as_deref(),
        Some("detached answer\n"),
        "no fleet reporter publishes a detached run, so its terminal write must"
    );
}

#[test]
fn a_detached_answer_is_dropped_when_its_subagent_reopens_attached() {
    let (_dir, paths, mut record) = setup();
    record.subagent = true;
    record.report_to = ReportTo::Nobody;
    record.agent_id = Some("child".into());
    record.status = RunStatus::Completed;
    record.completed_at = Some(record.started_at);
    record.last_message = Some("detached answer".into());
    create(&paths, &record).unwrap();
    let observation = AgentLifecycleObservation::new(
        Some("child".into()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    record_lifecycle(&paths, &record.run_id, "claude", &observation, None, || {
        None
    })
    .unwrap();
    let reopened = load(&paths, &record.run_id).unwrap();
    assert_eq!(reopened.status, RunStatus::Running);
    assert_eq!(reopened.follow_ups, 1);
    assert_eq!(
        reopened.report_to,
        ReportTo::Launcher,
        "the follow-up is its launcher's again"
    );
    assert!(
        reopened.earlier_answers.is_empty(),
        "the detached answer joins no later digest"
    );
    let settled = record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &turn_end("child"),
        Some("follow-up answer".into()),
        || None,
    )
    .unwrap()
    .expect("the follow-up turn settles the run");
    let owed = settled
        .answer_claims()
        .filter(|claim| claim.owed)
        .map(|claim| claim.ordinal)
        .collect::<Vec<_>>();
    assert_eq!(owed, [2], "only the follow-up answer is reported");
}

#[test]
fn a_detached_team_run_reopens_detached() {
    let (_dir, paths, _) = setup();
    let mut first = team_record(&paths, "forge#x");
    first.report_to = ReportTo::Nobody;
    create(&paths, &first).unwrap();
    settle_team_run(&paths, &first.run_id, None, None)
        .unwrap()
        .expect("Done settles the detached run");
    let reopened = reopen_team_run(
        &paths,
        &"forge#x".parse::<crate::ids::TeamInstanceId>().unwrap(),
    )
    .unwrap()
    .expect("leaving Done opens the next stretch");
    assert_eq!(reopened.report_to, ReportTo::Nobody);
}

fn hold_at(activity: Timestamp, held: Duration) -> crate::store::run::LimitHold {
    crate::store::run::LimitHold {
        activity,
        since: activity + Duration::from_secs(1),
        until: activity + Duration::from_secs(1) + held,
    }
}

/// Clear a run's park claim as an older binary's release did, keeping its hold.
fn unclaim(paths: &StatePaths, run_id: &RunId) {
    let mut record = load(paths, run_id).unwrap();
    record.park_noticed_activity = None;
    create(paths, &record).unwrap();
}

#[test]
fn a_park_is_claimed_once_until_the_child_acts_again() {
    let (_dir, paths, record) = setup();
    let parked: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
    let resumed = parked + std::time::Duration::from_secs(600);
    let stamp = || load(&paths, &record.run_id).unwrap().park_noticed_activity;
    let hour = Duration::from_secs(3600);

    assert!(claim_limit_hold(&paths, &record.run_id, hold_at(parked, hour)).unwrap());
    assert!(!claim_limit_hold(&paths, &record.run_id, hold_at(parked, hour)).unwrap());
    assert_eq!(stamp(), Some(parked));
    assert!(claim_limit_hold(&paths, &record.run_id, hold_at(resumed, hour)).unwrap());
    assert!(!claim_limit_hold(&paths, &record.run_id, hold_at(parked, hour)).unwrap());
    assert_eq!(stamp(), Some(resumed));

    // An older binary gave a claim back when its notice could not be queued.
    unclaim(&paths, &record.run_id);
    assert_eq!(stamp(), None);
    assert!(claim_limit_hold(&paths, &record.run_id, hold_at(resumed, hour)).unwrap());

    cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
    assert!(
        !claim_limit_hold(
            &paths,
            &record.run_id,
            hold_at(resumed + std::time::Duration::from_secs(1), hour)
        )
        .unwrap()
    );
}

/// An open child run on a 30m deadline with a 3m grace, its first warn rung claimed.
fn held_candidate() -> (tempfile::TempDir, StatePaths, RunRecord) {
    let (dir, paths, mut record) = setup();
    record.subagent = true;
    record.status = RunStatus::Running;
    record.agent_id = Some("child".into());
    record.timeout = Some(Duration::from_secs(1800));
    record.grace = Some(Duration::from_secs(180));
    record.warn = vec![Duration::from_secs(360), Duration::from_secs(180)];
    record.deadline_at = Some(record.started_at + Duration::from_secs(1800));
    record.deadline_notice_at = Some(record.started_at + Duration::from_secs(1440));
    create(&paths, &record).unwrap();
    (dir, paths, record)
}

#[test]
fn a_hold_moves_both_deadline_stamps_once_per_park() {
    let (_dir, paths, record) = held_candidate();
    let held = Duration::from_secs(2 * 3600);
    let hold = hold_at(record.started_at + Duration::from_secs(600), held);
    let deadline = record.deadline_at.unwrap();
    let notice = record.deadline_notice_at.unwrap();
    let kill = deadline + Duration::from_secs(180);

    assert!(claim_limit_hold(&paths, &record.run_id, hold).unwrap());
    let loaded = load(&paths, &record.run_id).unwrap();
    assert_eq!(loaded.limit_hold, Some(hold));
    assert_eq!(loaded.park_noticed_activity, Some(hold.activity));
    assert_eq!(loaded.deadline_at, Some(deadline + held));
    assert_eq!(loaded.deadline_notice_at, Some(notice + held));

    // A claim an older binary gave back is claimed again without a second shift.
    unclaim(&paths, &record.run_id);
    assert!(claim_limit_hold(&paths, &record.run_id, hold).unwrap());
    let loaded = load(&paths, &record.run_id).unwrap();
    assert_eq!(loaded.deadline_at, Some(deadline + held));
    assert_eq!(loaded.deadline_notice_at, Some(notice + held));

    // The ladder reads the moved stamps: nothing is due before the remaining time.
    assert_eq!(crate::harness::deadline::due_rung(&loaded, deadline), None);
    assert!(!crate::harness::deadline::kill_due(&loaded, kill));
    assert!(crate::harness::deadline::kill_due(&loaded, kill + held));
    let (_, wrote) =
        timeout_if_due(&paths, &runtime_for(&paths), &record.run_id, kill, None).unwrap();
    assert!(
        !wrote,
        "a held run is not timed out at its old kill instant"
    );
    let (timed, wrote) = timeout_if_due(
        &paths,
        &runtime_for(&paths),
        &record.run_id,
        kill + held,
        None,
    )
    .unwrap();
    assert!(wrote);
    assert_eq!(timed.status, RunStatus::TimedOut);
    assert_eq!(
        timed.limit_hold,
        Some(hold),
        "a terminal write keeps the hold"
    );
}

#[test]
fn a_hold_without_a_warn_claim_moves_only_the_deadline() {
    let (_dir, paths, mut record) = held_candidate();
    record.deadline_notice_at = None;
    create(&paths, &record).unwrap();
    let held = Duration::from_secs(600);
    let hold = hold_at(record.started_at, held);
    assert!(claim_limit_hold(&paths, &record.run_id, hold).unwrap());
    let loaded = load(&paths, &record.run_id).unwrap();
    assert_eq!(loaded.deadline_at, Some(record.deadline_at.unwrap() + held));
    assert_eq!(loaded.deadline_notice_at, None);
}

/// A stored hold's span is in the stamps: a claim for another activity adds only what lies past
/// it, until a resume ends that hold.
#[test]
fn a_claim_over_a_stored_hold_moves_the_deadline_only_past_its_until() {
    const MIN: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(3600);
    let (_dir, paths, record) = held_candidate();
    let first = hold_at(record.started_at + 10 * MIN, 2 * HOUR);
    let later = first.activity + 5 * MIN;
    let deadline = record.deadline_at.unwrap();
    let notice = record.deadline_notice_at.unwrap();
    let claim = |activity, since, until| {
        let hold = crate::store::run::LimitHold {
            activity,
            since,
            until,
        };
        assert!(claim_limit_hold(&paths, &record.run_id, hold).unwrap());
        let loaded = load(&paths, &record.run_id).unwrap();
        assert_eq!(loaded.limit_hold, Some(hold));
        assert_eq!(loaded.park_noticed_activity, Some(activity));
        loaded
    };
    let resume = |at| {
        let mut resumed = load(&paths, &record.run_id).unwrap();
        let observation = AgentLifecycleObservation::new(Some("child".into()), turn_started());
        assert_eq!(
            fold_lifecycle(
                &mut resumed,
                "claude",
                &observation,
                None,
                None,
                at,
                at,
                None,
                false
            ),
            LifecycleFold::Updated
        );
        assert_eq!(resumed.limit_hold, None);
        create(&paths, &resumed).unwrap();
        resumed
    };
    let start = || {
        create(&paths, &record).unwrap();
        assert!(claim_limit_hold(&paths, &record.run_id, first).unwrap());
    };

    let after = first.until + 10 * MIN;
    for (label, since, until, moved) in [
        ("same refill", first.since, first.until, 2 * HOUR),
        (
            "later refill",
            first.since + 6 * MIN,
            first.until + 30 * MIN,
            2 * HOUR + 30 * MIN,
        ),
        (
            "earlier refill",
            first.since,
            first.until - 30 * MIN,
            2 * HOUR - 30 * MIN,
        ),
        ("later stop", after, after + HOUR, 3 * HOUR),
    ] {
        start();
        let loaded = claim(later, since, until);
        assert_eq!(loaded.deadline_at, Some(deadline + moved), "{label}");
        assert_eq!(loaded.deadline_notice_at, Some(notice + moved), "{label}");
    }

    // A resume gives back what the last claim left, so two claims net to the time paused.
    let resumed_at = first.since + 45 * MIN;
    for until in [first.until, first.until + 30 * MIN, first.until - 30 * MIN] {
        start();
        claim(later, first.since, until);
        let resumed = resume(resumed_at);
        assert_eq!(resumed.deadline_at, Some(deadline + 45 * MIN));
        assert_eq!(resumed.deadline_notice_at, Some(notice + 45 * MIN));
    }

    // The resume ended the hold, so a claim after it adds its own span.
    let since = resumed_at + MIN;
    let loaded = claim(since, since, since + HOUR);
    assert_eq!(loaded.deadline_at, Some(deadline + 45 * MIN + HOUR));
    assert_eq!(loaded.deadline_notice_at, Some(notice + 45 * MIN + HOUR));
}

#[test]
fn an_in_turn_signal_ends_a_hold_and_an_early_resume_gives_back_the_rest() {
    let in_turn = [
        turn_started(),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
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
    ];
    for signal in in_turn {
        let (_dir, _paths, mut record) = held_candidate();
        let hold = hold_at(
            record.started_at + Duration::from_secs(600),
            Duration::from_secs(7200),
        );
        record.limit_hold = Some(hold);
        let deadline = record.deadline_at.unwrap();
        let notice = record.deadline_notice_at.unwrap();
        let observation = AgentLifecycleObservation::new(Some("child".into()), signal.clone());

        let early = hold.until - Duration::from_secs(1800);
        let mut resumed = record.clone();
        assert_eq!(
            fold_lifecycle(
                &mut resumed,
                "claude",
                &observation,
                None,
                None,
                early,
                early,
                None,
                false
            ),
            LifecycleFold::Updated,
            "{signal:?}"
        );
        assert_eq!(resumed.limit_hold, None, "{signal:?}");
        assert_eq!(
            resumed.deadline_at,
            Some(deadline - Duration::from_secs(1800))
        );
        assert_eq!(
            resumed.deadline_notice_at,
            Some(notice - Duration::from_secs(1800))
        );

        let late = hold.until + Duration::from_secs(60);
        let mut resumed = record.clone();
        assert_eq!(
            fold_lifecycle(
                &mut resumed,
                "claude",
                &observation,
                None,
                None,
                late,
                late,
                None,
                false
            ),
            LifecycleFold::Updated,
            "{signal:?}"
        );
        assert_eq!(resumed.limit_hold, None);
        assert_eq!(
            resumed.deadline_at,
            Some(deadline),
            "the whole hold was used"
        );
        assert_eq!(resumed.deadline_notice_at, Some(notice));
    }
}

/// A hook received before the park, applied only after the hold was claimed, is the stopped
/// turn's own late signal: it keeps the hold and both moved stamps. Ties keep it too.
#[test]
fn a_delayed_in_turn_hook_from_before_the_park_keeps_the_hold() {
    let (_dir, paths, record) = held_candidate();
    let hold = hold_at(
        record.started_at + Duration::from_secs(600),
        Duration::from_secs(7200),
    );
    assert!(claim_limit_hold(&paths, &record.run_id, hold).unwrap());
    let held = load(&paths, &record.run_id).unwrap();
    let observation = AgentLifecycleObservation::new(
        Some("child".into()),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
    );
    let now = hold.until - Duration::from_secs(1800);
    let between = hold.activity + Duration::from_millis(500);
    for observed_at in [
        hold.activity - Duration::from_secs(1),
        hold.activity,
        between,
        hold.since,
    ] {
        let mut folded = held.clone();
        fold_lifecycle(
            &mut folded,
            "claude",
            &observation,
            None,
            None,
            now,
            observed_at,
            None,
            false,
        );
        assert_eq!(folded.limit_hold, Some(hold), "{observed_at}");
        assert_eq!(folded.deadline_at, held.deadline_at, "{observed_at}");
        assert_eq!(
            folded.deadline_notice_at, held.deadline_notice_at,
            "{observed_at}"
        );
    }

    // Through the locked write, with the frame's ingress time.
    record_lifecycle_at(
        &paths,
        &record.run_id,
        "claude",
        &observation,
        None,
        None,
        Some(between),
        || None,
    )
    .unwrap();
    assert_eq!(load(&paths, &record.run_id).unwrap().limit_hold, Some(hold));

    let mut resumed = held.clone();
    fold_lifecycle(
        &mut resumed,
        "claude",
        &observation,
        None,
        None,
        now,
        hold.since + Duration::from_millis(1),
        None,
        false,
    );
    assert_eq!(resumed.limit_hold, None);
    assert_eq!(
        resumed.deadline_at,
        held.deadline_at.map(|at| at - Duration::from_secs(1800))
    );
}

#[test]
fn a_reopen_clears_a_hold_and_rearms_from_the_timeout() {
    let (_dir, _paths, mut record) = held_candidate();
    record.limit_hold = Some(hold_at(record.started_at, Duration::from_secs(7200)));
    record.status = RunStatus::Failed;
    record.completed_at = Some(record.started_at + Duration::from_secs(60));
    let now = record.started_at + Duration::from_secs(600);
    let observation = AgentLifecycleObservation::new(Some("child".into()), turn_started());
    assert_eq!(
        fold_lifecycle(
            &mut record,
            "claude",
            &observation,
            None,
            None,
            now,
            now,
            None,
            false
        ),
        LifecycleFold::Updated
    );
    assert_eq!(record.status, RunStatus::Running);
    assert_eq!(record.limit_hold, None);
    assert_eq!(record.deadline_at, Some(now + Duration::from_secs(1800)));
    assert_eq!(record.deadline_notice_at, None);
}

#[test]
fn a_limit_park_fails_once_and_never_over_a_settled_or_claimed_run() {
    use crate::store::run::{LimitFailure, LimitFailureCause};

    let activity: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
    let failure = |cause| LimitFailure {
        cause,
        refill_at: None,
        label: Some("Usage limit reached".to_owned()),
        refill_stated: false,
    };
    let sentence = "stopped on a provider limit: \"Usage limit reached\"";

    let (_dir, paths, record) = held_candidate();
    let failed = fail_limit_park(
        &paths,
        &runtime_for(&paths),
        &record.run_id,
        activity,
        failure(LimitFailureCause::RefillUnknown),
    )
    .unwrap()
    .expect("an open, unclaimed park fails");
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.failure_tail.as_deref(), Some(sentence));
    assert_eq!(
        failed.limit_failure,
        Some(failure(LimitFailureCause::RefillUnknown)),
        "the cause and the sentence land in one write"
    );
    assert!(
        fail_limit_park(
            &paths,
            &runtime_for(&paths),
            &record.run_id,
            activity,
            failure(LimitFailureCause::Refilled)
        )
        .unwrap()
        .is_none(),
        "a terminal run is untouched"
    );
    let stored = load(&paths, &record.run_id).unwrap();
    assert_eq!(stored.failure_tail.as_deref(), Some(sentence));
    assert_eq!(
        stored.limit_failure,
        Some(failure(LimitFailureCause::RefillUnknown))
    );

    // A park another helper claimed for a hold stays on its deadline.
    let (_dir, paths, mut record) = held_candidate();
    record.park_noticed_activity = Some(activity);
    create(&paths, &record).unwrap();
    assert!(
        fail_limit_park(
            &paths,
            &runtime_for(&paths),
            &record.run_id,
            activity,
            failure(LimitFailureCause::RefillUnknown)
        )
        .unwrap()
        .is_none()
    );

    // A held park fails only once its refill has passed.
    let (_dir, paths, mut record) = held_candidate();
    let now = Timestamp::now();
    record.park_noticed_activity = Some(activity);
    record.limit_hold = Some(crate::store::run::LimitHold {
        activity,
        since: activity,
        until: now + Duration::from_secs(3600),
    });
    create(&paths, &record).unwrap();
    assert!(
        fail_limit_park(
            &paths,
            &runtime_for(&paths),
            &record.run_id,
            activity,
            failure(LimitFailureCause::ContinueFailed)
        )
        .unwrap()
        .is_none(),
        "the refill is still ahead"
    );
    record.limit_hold = Some(crate::store::run::LimitHold {
        activity,
        since: activity,
        until: now - Duration::from_secs(1),
    });
    create(&paths, &record).unwrap();
    let failed = fail_limit_park(
        &paths,
        &runtime_for(&paths),
        &record.run_id,
        activity,
        failure(LimitFailureCause::ContinueFailed),
    )
    .unwrap()
    .expect("a held park past its refill fails");
    assert_eq!(
        failed.failure_tail.as_deref(),
        Some(format!("{sentence}; continuing it after the refill failed").as_str())
    );
    assert_eq!(
        failed.limit_failure,
        Some(failure(LimitFailureCause::ContinueFailed))
    );
}

#[test]
fn a_stall_is_claimed_once_per_run_and_released_only_by_its_owner() {
    let (_dir, paths, record) = setup();
    let at: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
    let later = at + std::time::Duration::from_secs(600);
    let stamp = || {
        serde_json::to_value(load(&paths, &record.run_id).unwrap()).unwrap()["stall_noticed_at"]
            .clone()
    };
    assert!(claim_stall_notice(&paths, &record.run_id, at).unwrap());
    assert!(!claim_stall_notice(&paths, &record.run_id, later).unwrap());
    assert_eq!(stamp(), serde_json::to_value(at).unwrap());
    release_stall_notice(&paths, &record.run_id, later).unwrap();
    assert_eq!(stamp(), serde_json::to_value(at).unwrap());
    release_stall_notice(&paths, &record.run_id, at).unwrap();
    assert_eq!(stamp(), serde_json::Value::Null);
    assert!(claim_stall_notice(&paths, &record.run_id, later).unwrap());
    release_stall_notice(&paths, &record.run_id, at).unwrap();
    assert_eq!(stamp(), serde_json::to_value(later).unwrap());
    release_stall_notice(&paths, &record.run_id, later).unwrap();
    cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
    assert!(!claim_stall_notice(&paths, &record.run_id, later).unwrap());
}

#[test]
fn a_handover_stamps_an_open_run_clears_on_request_and_skips_a_settled_one() {
    let (_dir, paths, record) = setup();
    let old = PaneId::parse("tmux:%7").unwrap();
    let stamped = || load(&paths, &record.run_id).unwrap().handed_over_from;

    assert!(hand_over(&paths, &record.run_id, Some(old.clone())).unwrap());
    assert_eq!(stamped(), Some(old.clone()));
    assert!(!hand_over(&paths, &record.run_id, None).unwrap());
    assert_eq!(stamped(), None, "a failed split clears the stamp");

    cancel(&paths, &runtime_for(&paths), &record.run_id).unwrap();
    assert!(!hand_over(&paths, &record.run_id, Some(old)).unwrap());
    assert_eq!(stamped(), None, "a settled run is never handed over");
}

/// An open child run in `tmux:%1` that a restart handed over; the replacement will run in
/// `tmux:%2`.
fn handed_over_run() -> (tempfile::TempDir, StatePaths, RunRecord, PaneId, PaneId) {
    let (dir, paths, mut record) = setup();
    record.subagent = true;
    record.status = RunStatus::Running;
    record.agent_id = Some("child".into());
    create(&paths, &record).unwrap();
    let old = PaneId::parse("tmux:%1").unwrap();
    record_pane(&paths, &record.run_id, old.clone()).unwrap();
    assert!(hand_over(&paths, &record.run_id, Some(old.clone())).unwrap());
    (dir, paths, record, old, PaneId::parse("tmux:%2").unwrap())
}

fn from_pane(signal: LifecycleSignal, pane: &PaneId) -> AgentLifecycleObservation {
    let mut observation = AgentLifecycleObservation::new(Some("child".into()), signal);
    observation.pane_id = Some(pane.clone());
    observation
}

#[test]
fn the_replaced_pane_neither_settles_nor_moves_a_handed_over_run() {
    let (_dir, paths, record, old, new) = handed_over_run();
    let fold = |signal: LifecycleSignal, pane: &PaneId| {
        record_lifecycle(
            &paths,
            &record.run_id,
            "claude",
            &from_pane(signal, pane),
            None,
            || None,
        )
        .unwrap()
    };
    let hold = hold_at(record.started_at, Duration::from_secs(3600));
    assert!(claim_limit_hold(&paths, &record.run_id, hold).unwrap());
    for bound in [false, true] {
        if bound {
            record_pane(&paths, &record.run_id, new.clone()).unwrap();
        }
        for signal in [LifecycleSignal::Ended, turn_ended(), turn_started()] {
            assert_eq!(fold(signal.clone(), &old), None, "{signal:?} bound={bound}");
            let kept = load(&paths, &record.run_id).unwrap();
            assert_eq!(kept.status, RunStatus::Running, "{signal:?} bound={bound}");
            assert_eq!(kept.limit_hold, Some(hold), "{signal:?} bound={bound}");
        }
    }
    let settled = fold(turn_ended(), &new).expect("the replacement's turn end settles it");
    assert_eq!(settled.status, RunStatus::Completed);
}

#[test]
fn a_wrapper_fails_only_a_run_its_pane_still_owns() {
    let (_dir, paths, record, first, second) = handed_over_run();
    let third = PaneId::parse("tmux:%3").unwrap();
    let id = &record.run_id;
    let fail =
        |pane: &PaneId| fail_if_owned(&paths, &runtime_for(&paths), id, Some(pane), "").unwrap();

    assert_eq!(
        fail(&first),
        None,
        "a stamp written after the wrapper's first read"
    );
    record_pane(&paths, id, second.clone()).unwrap();
    assert_eq!(fail(&first), None, "after the replacement binds");

    // A second restart, from the replacement to a third pane.
    assert!(hand_over(&paths, id, Some(second.clone())).unwrap());
    for pane in [&first, &second] {
        assert_eq!(fail(pane), None, "{pane} before the third pane binds");
    }
    record_pane(&paths, id, third.clone()).unwrap();
    for pane in [&first, &second] {
        assert_eq!(fail(pane), None, "{pane} after the third pane binds");
        assert_eq!(
            record_lifecycle(
                &paths,
                id,
                "claude",
                &from_pane(LifecycleSignal::Ended, pane),
                None,
                || None
            )
            .unwrap(),
            None
        );
    }
    assert_eq!(load(&paths, id).unwrap().status, RunStatus::Running);
    let settled = fail(&third).expect("the owning pane's exit settles the run");
    assert_eq!(settled.status, RunStatus::Failed);
}

#[test]
fn a_wrapper_records_a_failure_tail_only_on_a_run_its_pane_still_owns() {
    let (_dir, paths, record, old, new) = handed_over_run();
    let id = &record.run_id;
    let kept = record_failure_tail(&paths, id, Some(&old), "old pane screen").unwrap();
    assert_eq!(kept.failure_tail, None);
    assert_eq!(load(&paths, id).unwrap().failure_tail, None);

    record_pane(&paths, id, new.clone()).unwrap();
    let stored = record_failure_tail(&paths, id, Some(&new), "new pane screen").unwrap();
    assert_eq!(stored.failure_tail.as_deref(), Some("new pane screen"));

    let (_dir, paths, record) = setup();
    let owner = PaneId::parse("tmux:%1").unwrap();
    record_pane(&paths, &record.run_id, owner.clone()).unwrap();
    let stored = record_failure_tail(&paths, &record.run_id, Some(&owner), "own screen").unwrap();
    assert_eq!(stored.failure_tail.as_deref(), Some("own screen"));
}

#[test]
fn a_rollback_or_a_rebind_of_the_stamped_pane_gives_the_run_back_to_it() {
    // The restart's split failed after the run settled some other way.
    let (_dir, paths, record, old, _) = handed_over_run();
    let id = &record.run_id;
    timeout_if_due(
        &paths,
        &runtime_for(&paths),
        id,
        record.started_at + Duration::from_secs(1),
        None,
    )
    .unwrap();
    fail_if_nonterminal(&paths, &runtime_for(&paths), id, "settled meanwhile").unwrap();
    assert!(!hand_over(&paths, id, None).unwrap());
    assert_eq!(load(&paths, id).unwrap().handed_over_from, None);
    let reopened = record_lifecycle(
        &paths,
        id,
        "claude",
        &from_pane(turn_started(), &old),
        None,
        || None,
    )
    .unwrap();
    assert_eq!(reopened, None);
    assert_eq!(load(&paths, id).unwrap().status, RunStatus::Running);
    let settled = fail_if_owned(&paths, &runtime_for(&paths), id, Some(&old), "").unwrap();
    assert_eq!(settled.map(|record| record.status), Some(RunStatus::Failed));

    // A new wrapper bound in the stamped pane's id (a reused id) owns the run again.
    let (_dir, paths, record, old, new) = handed_over_run();
    let id = &record.run_id;
    record_pane(&paths, id, new).unwrap();
    record_pane(&paths, id, old.clone()).unwrap();
    assert_eq!(load(&paths, id).unwrap().handed_over_from, None);
    assert!(
        fail_if_owned(&paths, &runtime_for(&paths), id, Some(&old), "")
            .unwrap()
            .is_some()
    );
}

/// A running `rimz subagents` turn run bound to `child`, with a claimed warn rung and an earlier
/// answer, so a fold that must leave them alone can be checked.
fn interruptible() -> (tempfile::TempDir, StatePaths, RunRecord) {
    let (dir, paths, mut record) = setup();
    record.subagent = true;
    record.status = RunStatus::Running;
    record.agent_id = Some("child".into());
    record.deadline_at = Some(Timestamp::now() + Duration::from_secs(1800));
    record.grace = Some(Duration::from_secs(180));
    record.deadline_notice_at = Some(record.deadline_at.unwrap() - Duration::from_secs(360));
    record.follow_ups = 1;
    record.earlier_answers.push(EarlierAnswer {
        ordinal: 1,
        status: RunStatus::Completed,
        started_at: record.started_at,
        completed_at: Some(record.started_at),
        prompt: None,
        failure_tail: None,
        limit_failure: None,
        cancel_reason: None,
        opened_by: Vec::new(),
        report_message_id: None,
        joined_at: None,
    });
    create(&paths, &record).unwrap();
    (dir, paths, record)
}

fn interrupted() -> LifecycleSignal {
    LifecycleSignal::TurnInterrupted { turn_id: None }
}

fn fold_at(record: &mut RunRecord, signal: LifecycleSignal, at: Timestamp) -> LifecycleFold {
    let observation = AgentLifecycleObservation::new(Some("child".into()), signal);
    fold_lifecycle(
        record,
        "claude",
        &observation,
        None,
        None,
        at,
        at,
        None,
        false,
    )
}

#[test]
fn an_interrupt_holds_a_subagent_turn_run_open_without_settling_it() {
    let (_dir, paths, record) = interruptible();
    let observation = AgentLifecycleObservation::new(Some("child".into()), interrupted());
    let settled = record_lifecycle(
        &paths,
        &record.run_id,
        "claude",
        &observation,
        Some("half an answer".into()),
        || None,
    )
    .unwrap();
    assert_eq!(settled, None, "an interrupt wakes nobody");
    let held = load(&paths, &record.run_id).unwrap();
    assert_eq!(held.status, RunStatus::Running);
    assert_eq!(held.completed_at, None);
    assert_eq!(held.interrupted_at, Some(held.updated_at));
    assert_eq!(held.last_message.as_deref(), Some("half an answer"));

    let mut again = held.clone();
    let later = held.interrupted_at.unwrap() + Duration::from_secs(5);
    assert_eq!(
        fold_at(&mut again, interrupted(), later),
        LifecycleFold::Ignored,
        "a hold already open stays as it is"
    );
    assert_eq!(again, held);
}

#[test]
fn a_new_turn_inside_the_window_clears_the_hold_and_nothing_else() {
    let (_dir, paths, record) = interruptible();
    let at = Timestamp::now();
    let mut held = record.clone();
    assert_eq!(
        fold_at(&mut held, interrupted(), at),
        LifecycleFold::Updated
    );
    assert_eq!(held.interrupted_at, Some(at));
    let started = at + Duration::from_secs(20);
    let mut resumed = held.clone();
    assert_eq!(
        fold_at(&mut resumed, turn_started(), started),
        LifecycleFold::Updated
    );
    assert_eq!(resumed.status, RunStatus::Running);
    assert_eq!(resumed.interrupted_at, None);
    assert_eq!(resumed.turn_opened_at, Some(started));
    assert_eq!(resumed.deadline_at, record.deadline_at);
    assert_eq!(resumed.deadline_notice_at, record.deadline_notice_at);
    assert_eq!(resumed.follow_ups, record.follow_ups);
    assert_eq!(resumed.earlier_answers, record.earlier_answers);
    assert_eq!(resumed.follow_up, record.follow_up);

    // Through the production entry, the cleared hold is written.
    create(&paths, &held).unwrap();
    fold_turn(&paths, &record.run_id, turn_started(), None, false);
    let stored = load(&paths, &record.run_id).unwrap();
    assert_eq!(stored.interrupted_at, None);
    assert_eq!(stored.follow_ups, record.follow_ups);
    assert!(stored.turn_opened_at.is_some());
}

#[test]
fn an_interrupt_from_before_the_newest_turn_start_is_ignored() {
    let (_dir, _paths, mut record) = interruptible();
    let opened = Timestamp::now();
    assert_eq!(
        fold_at(&mut record, turn_started(), opened),
        LifecycleFold::Updated
    );
    assert_eq!(record.turn_opened_at, Some(opened));
    for at in [opened - Duration::from_secs(1), opened] {
        let mut stale = record.clone();
        assert_eq!(
            fold_at(&mut stale, interrupted(), at),
            LifecycleFold::Ignored
        );
        assert_eq!(stale, record, "an interrupt at {at} is an earlier turn's");
    }
    let mut late = record.clone();
    assert_eq!(
        fold_at(&mut late, interrupted(), opened + Duration::from_secs(1)),
        LifecycleFold::Updated
    );
    assert_eq!(late.status, RunStatus::Running);
}

#[test]
fn a_turn_end_settles_a_held_run_at_once() {
    for (signal, status) in [
        (turn_ended(), RunStatus::Completed),
        (
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
            RunStatus::Failed,
        ),
    ] {
        let (_dir, paths, record) = interruptible();
        fold_turn(&paths, &record.run_id, interrupted(), None, false);
        let observation = AgentLifecycleObservation::new(Some("child".into()), signal);
        let settled = record_lifecycle(
            &paths,
            &record.run_id,
            "claude",
            &observation,
            Some("done".into()),
            || None,
        )
        .unwrap()
        .expect("a turn end settles a held run");
        assert_eq!(settled.status, status);
    }
}

#[test]
fn runs_outside_the_window_fold_an_interrupt_as_before() {
    type Shape = fn(&mut RunRecord);
    let shapes: [(&str, Shape); 4] = [
        ("print", |record| record.subagent = false),
        ("peer", |record| {
            record.peer = Some(crate::store::run::PeerRun {
                launch_id: "peer-launch".into(),
                opened_by: Vec::new(),
            });
        }),
        ("session", |record| {
            record.lifecycle = RunLifecycle::Session;
        }),
        ("team", |record| {
            record.team = Some(crate::store::run::TeamRun {
                launch_id: "lead-launch".into(),
                instance: "forge#x".parse().unwrap(),
            });
        }),
    ];
    for (shape, apply) in shapes {
        let (_dir, _paths, mut record) = interruptible();
        apply(&mut record);
        let mut folded = record.clone();
        fold_at(&mut folded, interrupted(), Timestamp::now());
        assert_eq!(folded.interrupted_at, None, "{shape}");
        let expected = match shape {
            "print" | "peer" => RunStatus::Canceled,
            _ => RunStatus::Running,
        };
        assert_eq!(folded.status, expected, "{shape}");
    }
}

#[test]
fn a_provider_exit_inside_the_window_reads_canceled() {
    let (_dir, paths, record) = interruptible();
    fold_turn(&paths, &record.run_id, interrupted(), None, false);
    let settled = fail_if_owned(
        &paths,
        &runtime_for(&paths),
        &record.run_id,
        None,
        "provider exited",
    )
    .unwrap()
    .expect("newly settled");
    assert_eq!(settled.status, RunStatus::Canceled);
    assert_eq!(settled.failure_tail.as_deref(), Some("provider exited"));

    let (_dir, paths, record) = interruptible();
    fold_turn(&paths, &record.run_id, interrupted(), None, false);
    let ended = fold_turn(&paths, &record.run_id, LifecycleSignal::Ended, None, false);
    assert_eq!(ended.status, RunStatus::Canceled, "a session end hook too");

    let (_dir, paths, record) = interruptible();
    let settled = fail_if_owned(
        &paths,
        &runtime_for(&paths),
        &record.run_id,
        None,
        "provider exited",
    )
    .unwrap()
    .expect("newly settled");
    assert_eq!(settled.status, RunStatus::Failed);
}

/// A store over `interruptible`'s run, whose hold opened `ago` before now, and the run's wake
/// socket.
fn held_store(
    ago: Duration,
) -> (
    tempfile::TempDir,
    Store,
    RunRecord,
    std::os::unix::net::UnixDatagram,
) {
    let (dir, paths, mut record) = interruptible();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    record.interrupted_at = Some(Timestamp::now() - ago);
    create(store.paths(), &record).unwrap();
    let socket = std::os::unix::net::UnixDatagram::bind(crate::store::run::run_socket_path(
        store.runtime_paths(),
        &record.run_id,
    ))
    .unwrap();
    socket.set_nonblocking(true).unwrap();
    (dir, store, record, socket)
}

#[test]
fn an_expired_hold_settles_canceled_once_with_spend_and_a_wake() {
    let (_dir, store, record, socket) = held_store(Duration::from_secs(30));
    assert_eq!(
        expire_interrupt(&store, &record.run_id, None).unwrap(),
        None
    );
    assert_eq!(load(store.paths(), &record.run_id).unwrap(), record);

    let (_dir, store, record, socket_due) = held_store(Duration::from_secs(61));
    drop(socket);
    let mut context = crate::agents::AgentContext::new("claude", Timestamp::now());
    context.cost = Some(crate::agents::AgentCost {
        total_cost_usd: Some(0.5),
        ..Default::default()
    });
    crate::store::agent_context::write(
        store.runtime_paths(),
        "claude",
        "child",
        &context,
        None,
        false,
    )
    .unwrap();
    let settled = expire_interrupt(&store, &record.run_id, Some("partial".to_owned()))
        .unwrap()
        .expect("an expired hold settles");
    assert_eq!(settled.status, RunStatus::Canceled);
    assert_eq!(settled.cost_usd, Some(0.5));
    assert_eq!(settled.last_message.as_deref(), Some("partial"));
    let mut frame = [0; 1024];
    assert!(socket_due.recv(&mut frame).is_ok(), "the waiter is woken");
    assert_eq!(
        expire_interrupt(&store, &record.run_id, None).unwrap(),
        None
    );
    assert!(socket_due.recv(&mut frame).is_err(), "and woken once");
}

#[test]
fn a_claimed_stop_or_a_due_kill_leaves_a_held_run_to_the_kill() {
    let (_dir, store, mut record, _socket) = held_store(Duration::from_secs(61));
    record.deadline_at = Some(Timestamp::now() - Duration::from_secs(10));
    record.deadline_notice_at = record.deadline_at;
    create(store.paths(), &record).unwrap();
    assert_eq!(
        expire_interrupt(&store, &record.run_id, None).unwrap(),
        None
    );
    let kill = crate::harness::deadline::kill_at(&record).unwrap();
    let (timed, wrote) = timeout_if_due(
        store.paths(),
        store.runtime_paths(),
        &record.run_id,
        kill,
        None,
    )
    .unwrap();
    assert!(wrote);
    assert_eq!(timed.status, RunStatus::TimedOut);

    let (_dir, store, mut record, _socket) = held_store(Duration::from_secs(61));
    record.deadline_at = Some(Timestamp::now() - Duration::from_secs(200));
    create(store.paths(), &record).unwrap();
    assert_eq!(
        expire_interrupt(&store, &record.run_id, None).unwrap(),
        None,
        "past the kill time the hold never writes canceled"
    );
    assert_eq!(
        load(store.paths(), &record.run_id).unwrap().status,
        RunStatus::Running
    );
}

#[test]
fn a_marker_opens_a_hold_only_while_it_is_newer_than_the_turn_start() {
    let (_dir, paths, record) = interruptible();
    let marker = Timestamp::now();
    assert!(hold_interrupted_turn(&paths, &record.run_id, marker).unwrap());
    assert_eq!(
        load(&paths, &record.run_id).unwrap().interrupted_at,
        Some(marker)
    );
    assert!(
        !hold_interrupted_turn(&paths, &record.run_id, marker + Duration::from_secs(1)).unwrap(),
        "a stamped run is not stamped again"
    );

    let (_dir, paths, record) = interruptible();
    fold_turn(&paths, &record.run_id, turn_started(), None, false);
    assert!(
        !hold_interrupted_turn(&paths, &record.run_id, marker).unwrap(),
        "a turn start folded after the host's read refuses its marker"
    );
    assert_eq!(load(&paths, &record.run_id).unwrap().interrupted_at, None);
}

/// A store over `interruptible`'s run, whose transcript prices `child`'s one turn at $1.00 for
/// 100 input and 10 output tokens, with a context sidecar pricing it at `sidecar` when given.
fn priced_store(sidecar: Option<f64>) -> (tempfile::TempDir, Store, RunRecord) {
    let (dir, paths, mut record) = interruptible();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let transcript = dir.path().join("child.jsonl");
    let row = serde_json::json!({
        "timestamp":Timestamp::now().to_string(), "sessionId":"child", "costUSD":1.0,
        "requestId":"req-child", "message":{"id":"msg-child", "model":"claude-sonnet-4-6",
            "usage":{"input_tokens":100,"output_tokens":10}}
    });
    std::fs::write(&transcript, format!("{row}\n")).unwrap();
    record.transcript_path = Some(transcript.display().to_string());
    create(store.paths(), &record).unwrap();
    if let Some(cost) = sidecar {
        let mut context = crate::agents::AgentContext::new("claude", Timestamp::now());
        context.cost = Some(crate::agents::AgentCost {
            total_cost_usd: Some(cost),
            ..Default::default()
        });
        crate::store::agent_context::write(
            store.runtime_paths(),
            "claude",
            "child",
            &context,
            None,
            false,
        )
        .unwrap();
    }
    (dir, store, record)
}

/// Every transition that ends a supervised run outside the lifecycle fold.
#[derive(Clone, Copy, Debug)]
enum End {
    Cancel,
    Fail,
    Kill,
    WaiterTimeout,
    ExpiredHold,
    StrandedPark,
    LimitPark,
    Budget,
}

impl End {
    const ALL: [End; 8] = [
        End::Cancel,
        End::Fail,
        End::Kill,
        End::WaiterTimeout,
        End::ExpiredHold,
        End::StrandedPark,
        End::LimitPark,
        End::Budget,
    ];

    /// Shape the stored `record` so this transition ends it, end it, and return the record the
    /// transition returns for its waiter's wake.
    fn end(self, store: &Store, mut record: RunRecord) -> RunRecord {
        let (paths, runtime) = (store.paths(), store.runtime_paths());
        let id = record.run_id.clone();
        let now = Timestamp::now();
        let ended = match self {
            End::Cancel => cancel(paths, runtime, &id).unwrap().0,
            End::Fail => fail_if_owned(paths, runtime, &id, None, "provider exited")
                .unwrap()
                .expect("an open run fails"),
            End::Kill => {
                let kill = crate::harness::deadline::kill_at(&record).unwrap();
                timeout_if_due(paths, runtime, &id, kill, None).unwrap().0
            }
            End::WaiterTimeout => timeout(paths, runtime, &id).unwrap(),
            End::ExpiredHold => {
                record.interrupted_at = Some(now - Duration::from_secs(61));
                create(paths, &record).unwrap();
                expire_interrupt(store, &id, None)
                    .unwrap()
                    .expect("an expired hold settles")
            }
            End::StrandedPark => {
                record.parked_at = Some(now);
                create(paths, &record).unwrap();
                let check = settle_stranded_park(store, &record, Some(now)).unwrap();
                assert_eq!(check, ParkCheck::Settled);
                load(paths, &id).unwrap()
            }
            End::LimitPark => fail_limit_park(
                paths,
                runtime,
                &id,
                now,
                crate::store::run::LimitFailure {
                    cause: crate::store::run::LimitFailureCause::RefillUnknown,
                    refill_at: None,
                    label: None,
                    refill_stated: false,
                },
            )
            .unwrap()
            .expect("an unclaimed park fails"),
            End::Budget => budget_exceeded(paths, runtime, &id, None).unwrap().0,
        };
        assert!(ended.status.is_terminal(), "{self:?} ends the run");
        assert_eq!(
            load(paths, &id).unwrap(),
            ended,
            "{self:?} returns what it wrote"
        );
        ended
    }
}

/// A result-file subagent run of launcher `lead`, priced and held open like `priced_store`'s.
fn result_file_store() -> (tempfile::TempDir, Store, RunRecord, PathBuf) {
    let (dir, store, mut record) = priced_store(None);
    record.agent_name = Some("child".into());
    record.reader = Some("lead".into());
    let path = store
        .paths()
        .temp_unit_dir(Some("lead"))
        .join("child.output");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    record.result_file = Some(path.clone());
    create(store.paths(), &record).unwrap();
    (dir, store, record, path)
}

fn published(store: &Store, record: &RunRecord) -> Option<String> {
    std::fs::read_to_string(response_path(store.paths(), record).unwrap()).ok()
}

#[test]
fn every_terminal_write_takes_the_result_file_and_never_the_reply() {
    enum Settle {
        End(End),
        TurnEnd,
        HarvestedKill,
        HarvestedHold,
    }
    let settles = End::ALL.into_iter().map(Settle::End).chain([
        Settle::TurnEnd,
        Settle::HarvestedKill,
        Settle::HarvestedHold,
    ]);
    for settle in settles {
        for written in [Some("the written result"), None] {
            let (_dir, store, record, path) = result_file_store();
            let (paths, runtime, id) = (store.paths(), store.runtime_paths(), &record.run_id);
            if let Some(text) = written {
                std::fs::write(&path, text).unwrap();
            }
            record_assistant_message(paths, id, "claude", &"child".into(), "a reply".into())
                .unwrap();
            let record = load(paths, id).unwrap();
            assert_eq!(
                record.last_message, None,
                "an open result-file run holds no reply"
            );
            let ended = match settle {
                Settle::End(end) => end.end(&store, record),
                Settle::TurnEnd => fold_turn(paths, id, turn_ended(), Some("a reply"), false),
                Settle::HarvestedKill => {
                    let kill = crate::harness::deadline::kill_at(&record).unwrap();
                    timeout_if_due(paths, runtime, id, kill, Some("a reply".into()))
                        .unwrap()
                        .0
                }
                Settle::HarvestedHold => {
                    let mut record = record;
                    record.interrupted_at = Some(Timestamp::now() - Duration::from_secs(61));
                    create(paths, &record).unwrap();
                    expire_interrupt(&store, id, Some("a reply".into()))
                        .unwrap()
                        .unwrap()
                }
            };
            assert!(ended.status.is_terminal());
            assert_eq!(ended.last_message.as_deref(), written);
            assert_eq!(
                published(&store, &ended),
                written.map(|text| format!("{text}\n"))
            );
            assert!(!path.exists(), "the terminal write removes the result file");
        }
    }
}

#[test]
fn the_take_reads_only_a_bounded_regular_file_and_never_fails_the_settle() {
    const CAP: usize = 1024 * 1024;
    let long = format!("{}tail", "x".repeat(CAP));
    type Plant = fn(&Path, &Path);
    let cases: [(&str, Plant); 7] = [
        ("blank", |path, _| std::fs::write(path, " \n\t\n").unwrap()),
        ("symlink", |path, secret| {
            std::os::unix::fs::symlink(secret, path).unwrap()
        }),
        ("fifo", |path, _| {
            nix::unistd::mkfifo(path, nix::sys::stat::Mode::S_IRWXU).unwrap()
        }),
        ("directory", |path, _| std::fs::create_dir(path).unwrap()),
        ("long", |path, _| {
            std::fs::write(path, format!("{}tail", "x".repeat(CAP))).unwrap()
        }),
        ("invalid", |path, _| {
            std::fs::write(path, vec![0xFF; CAP + 1]).unwrap()
        }),
        ("invalid under the cap", |path, _| {
            std::fs::write(path, vec![0xFF; CAP / 2]).unwrap()
        }),
    ];
    for (case, place) in cases {
        let (dir, store, record, path) = result_file_store();
        let secret = dir.path().join("secret");
        std::fs::write(&secret, "not the result").unwrap();
        place(&path, &secret);
        let (ended, wrote) = cancel(store.paths(), store.runtime_paths(), &record.run_id).unwrap();
        assert!(wrote && ended.status == RunStatus::Canceled, "{case}");
        match case {
            "long" => {
                let text = ended.last_message.unwrap();
                assert!(text.starts_with(&long[..CAP]), "{case}");
                assert!(!text.contains("tail"), "{case}");
                assert!(text.ends_with("\n\n[result cut at 1 MiB]"), "{case}");
            }
            "invalid" | "invalid under the cap" => {
                let text = ended.last_message.unwrap();
                let kept = text
                    .strip_suffix("\n\n[result cut at 1 MiB]")
                    .unwrap_or_else(|| panic!("{case}: decoded past the cap with no cut line"));
                assert!(kept.len() <= CAP, "{case}: {} bytes kept", kept.len());
                assert_eq!(
                    kept.len(),
                    CAP / 3 * 3,
                    "{case}: a split character is dropped whole"
                );
                assert!(
                    kept.chars().all(|c| c == char::REPLACEMENT_CHARACTER),
                    "{case}"
                );
            }
            _ => assert_eq!(ended.last_message, None, "{case}"),
        }
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "not the result");
        assert_eq!(path.exists(), case == "directory", "{case}");
    }
}

#[test]
fn every_terminal_transition_writes_spend_with_its_status() {
    for end in End::ALL {
        for held in [false, true] {
            if held && !matches!(end, End::Cancel | End::Fail | End::Kill) {
                continue;
            }
            let (_dir, store, mut record) = priced_store(None);
            if held {
                record.interrupted_at = Some(Timestamp::now() - Duration::from_secs(10));
                create(store.paths(), &record).unwrap();
            }
            let ended = end.end(&store, record);
            assert_eq!(
                (ended.cost_usd, ended.input_tokens, ended.output_tokens),
                (Some(1.0), Some(100), Some(10)),
                "{end:?} (held: {held}) carries the transcript's spend in its terminal write"
            );
        }
    }
}

#[test]
fn a_peer_or_team_run_records_no_spend_on_any_ending() {
    for (end, team) in End::ALL
        .into_iter()
        .flat_map(|end| [(end, false), (end, true)])
    {
        let (_dir, store, mut record) = priced_store(Some(0.5));
        if team {
            record.team = Some(crate::store::run::TeamRun {
                launch_id: "leader-launch".into(),
                instance: "forge#lane".parse().unwrap(),
            });
        } else {
            record.peer = Some(crate::store::run::PeerRun {
                launch_id: "peer-launch".into(),
                opened_by: Vec::new(),
            });
        }
        create(store.paths(), &record).unwrap();
        let ended = end.end(&store, record);
        assert_eq!(
            (ended.cost_usd, ended.input_tokens, ended.output_tokens),
            (None, None, None),
            "{end:?} (team: {team}) keeps one session's spend off a run it does not measure"
        );
    }
}

#[test]
fn a_turn_run_prices_from_its_sidecar_then_its_transcript() {
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    for sidecar in [None, Some(0.5)] {
        let (_dir, store, record) = priced_store(sidecar);
        let observation = AgentLifecycleObservation::new(Some("child".into()), turn_ended());
        let settled = settle_lifecycle(&store, &record.run_id, adapter, &observation, None, None)
            .unwrap()
            .expect("a turn end settles");
        assert_eq!(
            (
                settled.cost_usd,
                settled.input_tokens,
                settled.output_tokens
            ),
            (Some(sidecar.unwrap_or(1.0)), Some(100), Some(10)),
            "the hook settle with sidecar {sidecar:?}"
        );

        let (_dir, store, record) = priced_store(sidecar);
        let (budgeted, _) = budget_exceeded(
            store.paths(),
            store.runtime_paths(),
            &record.run_id,
            Some(5.25),
        )
        .unwrap();
        assert_eq!(
            (
                budgeted.cost_usd,
                budgeted.input_tokens,
                budgeted.output_tokens
            ),
            (Some(5.25), Some(100), Some(10)),
            "the budget park's own cost wins over a read with sidecar {sidecar:?}"
        );
    }
}

#[test]
fn a_refused_transition_leaves_a_priced_run_untouched() {
    let (_dir, store, record) = priced_store(Some(0.5));
    let (paths, runtime) = (store.paths(), store.runtime_paths());
    let (_, wrote) =
        timeout_if_due(paths, runtime, &record.run_id, Timestamp::now(), None).unwrap();
    assert!(!wrote, "a kill not due");
    assert_eq!(load(paths, &record.run_id).unwrap(), record);

    let (_dir, store, mut record) = priced_store(Some(0.5));
    let (paths, runtime) = (store.paths(), store.runtime_paths());
    let pane = PaneId::parse("tmux:%1").unwrap();
    record.handed_over_from = Some(pane.clone());
    create(paths, &record).unwrap();
    assert_eq!(
        fail_if_owned(paths, runtime, &record.run_id, Some(&pane), "exited").unwrap(),
        None,
        "a superseded pane"
    );
    assert_eq!(load(paths, &record.run_id).unwrap(), record);

    let (_dir, store, mut record) = priced_store(Some(0.5));
    let (paths, runtime) = (store.paths(), store.runtime_paths());
    record.status = RunStatus::Completed;
    record.cost_usd = Some(2.0);
    create(paths, &record).unwrap();
    for end in [End::Cancel, End::Fail, End::WaiterTimeout, End::Budget] {
        match end {
            End::Cancel => assert!(!cancel(paths, runtime, &record.run_id).unwrap().1),
            End::Fail => assert!(
                fail_if_nonterminal(paths, runtime, &record.run_id, "late")
                    .unwrap()
                    .is_none()
            ),
            End::WaiterTimeout => {
                timeout(paths, runtime, &record.run_id).unwrap();
            }
            _ => assert!(
                !budget_exceeded(paths, runtime, &record.run_id, None)
                    .unwrap()
                    .1
            ),
        }
        assert_eq!(
            load(paths, &record.run_id).unwrap(),
            record,
            "{end:?} over a terminal run"
        );
    }
}

#[test]
fn a_verify_cancel_keeps_the_spend_its_completion_recorded() {
    let (_dir, paths, mut record) = completed_for_verify();
    record.cost_usd = Some(1.25);
    record.input_tokens = Some(100);
    create(&paths, &record).unwrap();
    let VerifyStep::Settled(canceled) =
        settle_verify(&paths, &record.run_id, red_verify(1), true, false, 3).unwrap()
    else {
        panic!("a requested cancel settles");
    };
    assert_eq!(canceled.status, RunStatus::Canceled);
    assert_eq!(
        (canceled.cost_usd, canceled.input_tokens),
        (Some(1.25), Some(100))
    );
}

#[test]
fn a_terminal_write_reads_spend_again_when_the_binding_moves() {
    let settle = |paths: &StatePaths, id: &RunId, spend: &mut dyn FnMut(&RunRecord) -> RunSpend| {
        settle_terminal_with(paths, id, spend, |record, now| {
            record.mark_terminal(RunStatus::Canceled, now)
        })
        .unwrap()
    };

    let (_dir, paths, record) = interruptible();
    let mut reads = 0;
    let (ended, wrote) = settle(&paths, &record.run_id, &mut |_| {
        reads += 1;
        if reads == 1 {
            update_record(&paths, &record.run_id, |record, _| {
                record.transcript_path = Some("/moved.jsonl".to_owned());
                Ok(RecordMutation::Write(()))
            })
            .unwrap();
        }
        RunSpend {
            cost_usd: Some(f64::from(reads)),
            ..Default::default()
        }
    });
    assert!(wrote);
    assert_eq!(reads, 2, "a moved binding is read again");
    assert_eq!(ended.cost_usd, Some(2.0), "never the stale read");
    assert_eq!(load(&paths, &record.run_id).unwrap(), ended);

    let (_dir, paths, record) = interruptible();
    let (ended, wrote) = settle(&paths, &record.run_id, &mut |_| {
        fail_if_nonterminal(&paths, &runtime_for(&paths), &record.run_id, "exited").unwrap();
        RunSpend {
            cost_usd: Some(1.0),
            ..Default::default()
        }
    });
    assert!(!wrote, "a run ended during the read keeps that ending");
    assert_eq!(ended.status, RunStatus::Failed);
    assert_eq!(load(&paths, &record.run_id).unwrap().cost_usd, None);

    let (_dir, paths, record) = interruptible();
    let (stored, _) = mark_terminal(&paths, &record.run_id, RunStatus::Completed).unwrap();
    let (ended, wrote) = settle(&paths, &record.run_id, &mut |_| {
        panic!("a run terminal at the unlocked load costs no read")
    });
    assert!(!wrote);
    assert_eq!(ended, stored);

    let (_dir, paths, record) = interruptible();
    let (ended, wrote) = settle(&paths, &record.run_id, &mut |_| RunSpend::default());
    assert!(wrote, "an empty read never blocks the terminal write");
    assert_eq!(ended.status, RunStatus::Canceled);
}

#[test]
fn a_run_reaching_a_terminal_status_withdraws_the_messages_about_it() {
    let (dir, paths, record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let room = crate::workspace::record::WorkspaceRecord::from_resolved(&workspace);
    crate::workspace::record::write(&paths, &room).unwrap();
    let session_name = room.session_name;
    let agent = AgentState::stub("claude", "sess-parent", crate::agents::AgentStatus::Running);
    let queue = |about_run: Option<RunId>| {
        let message = crate::store::message::MessageRecord::new(
            record.workspace_id.clone(),
            &agent,
            "about the child".to_owned(),
            crate::store::message::DeliveryGate::Done,
        )
        .with_about_run(about_run);
        store.queue_message(&message, &session_name).unwrap();
        message.message_id
    };
    let about = queue(Some(record.run_id.clone()));
    let other = queue(Some(RunId::new()));

    let (canceled, changed) = cancel(&paths, store.runtime_paths(), &record.run_id).unwrap();

    assert!(changed && canceled.status.is_terminal());
    let history = store.list_message_history().unwrap();
    let withdrawn = history
        .iter()
        .find(|message| message.message_id == about)
        .expect("withdrawn into history");
    assert_eq!(
        (withdrawn.status, withdrawn.last_error.as_deref()),
        (
            crate::store::message::MessageStatus::Canceled,
            Some("child run canceled before delivery")
        )
    );
    assert_eq!(
        store
            .list_messages()
            .unwrap()
            .iter()
            .map(|message| &message.message_id)
            .collect::<Vec<_>>(),
        [&other]
    );

    let reopened = RunRecord::new(
        record.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "go".to_owned(),
        Path::new("/tmp/rimz-run").to_path_buf(),
    );
    create(&paths, &reopened).unwrap();
    let fresh = queue(Some(reopened.run_id.clone()));
    let mut stale = reopened;
    stale.status = RunStatus::Canceled;
    withdraw_about_run(&paths, &stale);
    assert!(
        store
            .list_messages()
            .unwrap()
            .iter()
            .any(|message| message.message_id == fresh),
        "a run that reads open again keeps the messages about it"
    );
}

#[test]
fn a_message_park_rearms_the_deadline_at_its_unpark_and_joins_both_turns() {
    for peer in [false, true] {
        for owed in [OwedWake::Message, OwedWake::Wait] {
            let (_dir, _paths, mut record) = setup();
            if peer {
                record.peer = Some(crate::store::run::PeerRun {
                    launch_id: "peer-launch".into(),
                    opened_by: Vec::new(),
                });
            } else {
                record.subagent = true;
            }
            record.status = RunStatus::Running;
            record.agent_id = Some("sess-1".into());
            let start = record.started_at;
            record.timeout = Some(Duration::from_secs(600));
            record.deadline_at = Some(start + Duration::from_secs(600));
            record.deadline_notice_at = Some(start + Duration::from_secs(500));
            let label = format!("peer={peer} {owed:?}");
            let parked = start + Duration::from_secs(300);
            let mut observation = turn_end("sess-1");
            assert_eq!(
                fold_lifecycle(
                    &mut record,
                    "claude",
                    &observation,
                    Some("first".to_owned()),
                    None,
                    parked,
                    parked,
                    Some(owed),
                    false,
                ),
                LifecycleFold::Updated,
                "{label}"
            );
            assert_eq!(record.parked_at, Some(parked), "{label}");
            assert_eq!(record.parked_on, Some(owed.park_cause()), "{label}");
            assert_eq!(record.deadline_at, Some(start + Duration::from_secs(600)));

            let resumed = start + Duration::from_secs(900);
            observation.signal = turn_started();
            fold_lifecycle(
                &mut record,
                "claude",
                &observation,
                None,
                None,
                resumed,
                resumed,
                None,
                false,
            );
            assert_eq!(record.parked_at, None, "{label}");
            assert_eq!(record.parked_on, None, "{label}");
            if owed == OwedWake::Message {
                assert_eq!(
                    record.deadline_at,
                    Some(resumed + Duration::from_secs(600)),
                    "{label}"
                );
                assert_eq!(record.deadline_notice_at, None, "{label}");
            } else {
                assert_eq!(
                    record.deadline_at,
                    Some(start + Duration::from_secs(600)),
                    "{label}"
                );
                assert_eq!(
                    record.deadline_notice_at,
                    Some(start + Duration::from_secs(500)),
                    "{label}"
                );
            }
            observation.signal = turn_end("sess-1").signal;
            let done = resumed + Duration::from_secs(10);
            assert_eq!(
                fold_lifecycle(
                    &mut record,
                    "claude",
                    &observation,
                    Some("second".to_owned()),
                    None,
                    done,
                    done,
                    None,
                    false,
                ),
                LifecycleFold::NewlyTerminal,
                "{label}"
            );
            assert_eq!(record.status, RunStatus::Completed, "{label}");
            assert_eq!(record.follow_ups, 0, "{label}");
            assert_eq!(
                record.last_message.as_deref(),
                Some("first\n\n---\n\nsecond"),
                "{label}"
            );
        }
    }

    // A plain run rearms from its stored launch span at every unpark, never
    // from a span an earlier unpark grew, and a limit hold ending in the same
    // fold leaves that rearm whole.
    let (_dir, _paths, mut record) = setup();
    record.status = RunStatus::Running;
    record.agent_id = Some("sess-1".into());
    let span = Duration::from_secs(600);
    record.timeout = Some(span);
    record.deadline_at = Some(record.started_at + span);
    let mut observation = turn_end("sess-1");
    let mut at = record.started_at;
    for round in 0..2 {
        at += Duration::from_secs(300);
        observation.signal = turn_end("sess-1").signal;
        assert_eq!(
            fold_lifecycle(
                &mut record,
                "claude",
                &observation,
                Some(format!("turn {round}")),
                None,
                at,
                at,
                Some(OwedWake::Message),
                false,
            ),
            LifecycleFold::Updated,
            "round {round}"
        );
        assert_eq!(
            record.parked_on,
            Some(crate::store::run::ParkCause::Message),
            "round {round}"
        );
        if round == 1 {
            record.limit_hold = Some(crate::store::run::LimitHold {
                activity: at,
                since: at,
                until: at + Duration::from_secs(3600),
            });
        }
        at += Duration::from_secs(600);
        observation.signal = turn_started();
        fold_lifecycle(
            &mut record,
            "claude",
            &observation,
            None,
            None,
            at,
            at,
            None,
            false,
        );
        assert_eq!(record.parked_on, None, "round {round}");
        assert_eq!(record.limit_hold, None, "round {round}");
        assert_eq!(record.deadline_at, Some(at + span), "round {round}");
    }
}

#[test]
fn a_withdrawn_message_park_completes_with_the_parked_answer() {
    use crate::store::message::{DeliveryGate, MessageRecord, MessageStatus};

    let (dir, paths, mut record) = setup();
    let runtime =
        crate::RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let socket = std::os::unix::net::UnixDatagram::bind(crate::store::run::run_socket_path(
        store.runtime_paths(),
        &record.run_id,
    ))
    .unwrap();
    socket.set_nonblocking(true).unwrap();
    let mut frame = [0; 1024];
    let mut registered =
        AgentLifecycleObservation::new(Some("session".into()), LifecycleSignal::Registered);
    registered.pane_id = Some(crate::ids::PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "test",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();
    let agent = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "session")
        .cloned()
        .expect("the parked run's card");
    let mut message = MessageRecord::new(
        record.workspace_id.clone(),
        &agent,
        "rebase first".to_owned(),
        DeliveryGate::Done,
    );
    let at = Timestamp::now();
    record.status = RunStatus::Running;
    record.subagent = true;
    record.agent_id = Some("session".into());
    record.agent_name = Some("calm-fox".to_owned());
    record.last_message = Some("parked answer".to_owned());
    record.parked_at = Some(at);
    record.parked_on = Some(crate::store::run::ParkCause::Message);
    for status in [
        MessageStatus::Canceled,
        MessageStatus::Expired,
        MessageStatus::Archived,
    ] {
        create(store.paths(), &record).unwrap();
        message.status = MessageStatus::Queued;
        store.queue_message(&message, "park-test").unwrap();
        for previous in [None, Some(at)] {
            assert_eq!(
                settle_stranded_park(&store, &record, previous).unwrap(),
                ParkCheck::Live,
                "{status:?}"
            );
        }
        message.status = status;
        store.queue_message(&message, "park-test").unwrap();
        assert_eq!(
            settle_stranded_park(&store, &record, None).unwrap(),
            ParkCheck::Stranded(at)
        );
        assert_eq!(
            settle_stranded_park(&store, &record, Some(at)).unwrap(),
            ParkCheck::Settled
        );
        let completed = load(store.paths(), &record.run_id).unwrap();
        assert_eq!(completed.status, RunStatus::Completed, "{status:?}");
        assert_eq!(completed.failure_tail, None);
        assert_eq!((completed.parked_at, completed.parked_on), (None, None));
        assert_eq!(completed.last_message.as_deref(), Some("parked answer"));
        let response = response_path(store.paths(), &completed).unwrap();
        assert_eq!(
            std::fs::read_to_string(&response).unwrap(),
            "parked answer\n"
        );
        std::fs::remove_file(response).unwrap();
        let count = socket.recv(&mut frame).unwrap();
        let crate::store::run::WakeupFrame::RunCompleted { status, .. } =
            serde_json::from_slice(&frame[..count]).unwrap();
        assert_eq!(status, RunStatus::Completed);
    }

    // Any other cause, recorded or not, still fails as a lost wake.
    for cause in [None, Some(crate::store::run::ParkCause::Wait)] {
        record.parked_on = cause;
        create(store.paths(), &record).unwrap();
        assert_eq!(
            settle_stranded_park(&store, &record, Some(at)).unwrap(),
            ParkCheck::Settled
        );
        let failed = load(store.paths(), &record.run_id).unwrap();
        assert_eq!(failed.status, RunStatus::Failed, "{cause:?}");
        assert_eq!(failed.failure_tail.as_deref(), Some(STRANDED_PARK_REASON));
        socket.recv(&mut frame).unwrap();
    }
}

#[test]
fn a_peer_turn_stays_open_for_its_agent_after_a_molt_to_another_kind() {
    let (_dir, paths, mut record) = setup_for("claude");
    record.peer = Some(crate::store::run::PeerRun {
        launch_id: "peer-launch".into(),
        opened_by: Vec::new(),
    });
    crate::store::run::write(&paths.runs_dir, &record).unwrap();
    let mut molted = crate::testkit::agent_state("codex", "peer", Timestamp::now());
    molted.launch_id = Some("peer-launch".into());
    molted.launched_by = Some(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "launcher".into(),
    });
    let open = open_peer_run(&paths, &molted).unwrap();
    assert_eq!(open.map(|open| open.run_id), Some(record.run_id));
}

#[test]
fn a_peer_turn_completes_on_the_stop_of_its_agents_molted_session() {
    let (_dir, paths, mut record) = setup_for("claude");
    record.peer = Some(crate::store::run::PeerRun {
        launch_id: "peer-launch".into(),
        opened_by: Vec::new(),
    });
    record.agent_id = Some("old-session".into());
    record.status = RunStatus::Running;
    crate::store::run::write(&paths.runs_dir, &record).unwrap();
    // The Stop alone reaches the run: nothing rebinds it to the new session
    // first, so the fold's own peer rebind is what completes it.
    let done = record_lifecycle(
        &paths,
        &record.run_id,
        "codex",
        &turn_end("new-session"),
        Some("molted answer".into()),
        || None,
    )
    .unwrap()
    .expect("the holder's Stop completes the peer turn");
    assert_eq!(done.status, RunStatus::Completed);
    assert_eq!(done.kind.as_str(), "codex");
    assert_eq!(
        done.agent_id.as_ref().map(|id| id.as_str()),
        Some("new-session")
    );
    assert_eq!(done.last_message.as_deref(), Some("molted answer"));
    assert!(done.earlier_sessions.is_empty());
}

/// A restart fails only the seat's peer turn: the team run stays open for
/// the session that holds the seat next, while a launch failure still fails it.
#[test]
fn a_restarted_seat_keeps_its_team_run_open() {
    let (dir, paths, _) = setup();
    let runtime = RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let record = team_record(&paths, "forge#x");
    let mut seat = AgentState::stub("claude", "lead-session", AgentStatus::Idle);
    seat.launch_id = Some("lead-launch".into());
    seat.name = Some("lead".into());
    assert!(
        fail_peer_turn(&store, &seat, "peer restarted")
            .unwrap()
            .is_none()
    );
    assert!(!load(&paths, &record.run_id).unwrap().status.is_terminal());
    let failed = fail_peer_run(&store, &seat, "peer launch failed").unwrap();
    assert_eq!(failed.map(|run| run.run_id), Some(record.run_id));
}

#[test]
fn antigravity_parked_turn_compaction_keeps_row_parked_acks_compact_once_and_settles_run() {
    use std::collections::BTreeMap;

    use crate::Store;
    use crate::agents::{AgentCardRef, TurnPhase};
    use crate::store::message::{DeliveryGate, MessageBody, MessageRecord, MessageStatus};
    use crate::store::writer::{AgentLifecycleIntent, DeliveryAck};

    let (dir, paths, mut record) = setup_for("antigravity");
    let runtime = RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let agent_id = crate::ids::AgentSessionId::from("e1457049-618d-4846-83b5-0331adc6ddc5");
    record.agent_id = Some(agent_id.clone());
    record.status = RunStatus::Running;
    crate::store::run::write(&paths.runs_dir, &record).unwrap();

    let agy = crate::agents::definition_by_kind("antigravity").unwrap();
    let payloads_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/agents/adapters/antigravity/tests/fixtures/compaction/parked-payloads.jsonl");
    let transcript_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/agents/adapters/antigravity/tests/fixtures/compaction/parked-transcript.jsonl");
    let payload_lines: Vec<serde_json::Value> = std::fs::read_to_string(&payloads_path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let transcript_lines: Vec<String> = std::fs::read_to_string(&transcript_path)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    let agy_home = dir.path().join("agy-home");
    let live_transcript = agy_home
        .join("brain")
        .join(agent_id.as_str())
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(live_transcript.parent().unwrap()).unwrap();
    let mut login_env = BTreeMap::new();
    login_env.insert(
        "RIMZ_ANTIGRAVITY_HOME".to_owned(),
        agy_home.to_string_lossy().into_owned(),
    );

    let send_compact = |store: &Store| {
        let mut msg = MessageRecord::new_for_card(
            paths.workspace_id.clone(),
            AgentKind::new_unchecked("antigravity"),
            agent_id.clone(),
            None,
            "/compact".to_owned(),
            DeliveryGate::Done,
        );
        msg.body = MessageBody::Command;
        store.queue_message(&msg, "session").unwrap();
        let sent = store.record_sent_batch(&[msg], "session").unwrap();
        assert_eq!(sent.len(), 1);
        sent.into_iter().next().unwrap()
    };

    let mut compact_acks = 0usize;
    let mut second_compact_id = None;
    let current_agent = || {
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|agent| agent.agent_id == agent_id)
            .cloned()
            .expect("agent row")
    };

    const ROUTING_ONLY_INDICES: &[usize] = &[1, 2, 3, 8, 9];
    let expected_task_id = format!("{}/task-2", agent_id.as_str());

    for (index, entry) in payload_lines.iter().enumerate() {
        if let Some(steps) = entry.get("steps").and_then(serde_json::Value::as_u64) {
            let prefix = transcript_lines[..steps as usize].join("\n") + "\n";
            std::fs::write(&live_transcript, prefix).unwrap();
        }
        let mut payload = entry["payload"].clone();
        payload["transcriptPath"] = serde_json::json!(live_transcript.to_str().unwrap());
        let event = crate::agents::testkit::antigravity_catalog_event(
            entry["event"].as_str().unwrap(),
            &payload,
        );

        if index == 5 {
            send_compact(&store);
        } else if index == 8 {
            second_compact_id = Some(send_compact(&store).message_id);
        }

        let mut decoded = agy.decode_hook(event, &payload, &login_env).unwrap();
        let final_message = decoded.final_message().map(ToOwned::to_owned);
        let observation = decoded.take_lifecycle();
        if ROUTING_ONLY_INDICES.contains(&index) {
            assert!(
                observation.is_none(),
                "entry {index} ({event}) should decode to routing only, got {observation:?}"
            );
        } else {
            let observation = observation.unwrap_or_else(|| {
                panic!("entry {index} ({event}) unexpectedly decoded to no lifecycle signal")
            });
            let kind = AgentKind::new_unchecked("antigravity");
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "session",
                    agent_kind: kind.clone(),
                    event_name: event,
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
            let ack = match &observation.signal {
                LifecycleSignal::TurnStarted { .. } => Some(DeliveryAck::TurnStarted {
                    prompt: observation.prompt.as_deref(),
                }),
                LifecycleSignal::Compacting => Some(DeliveryAck::Compaction),
                _ => None,
            };
            if let Some(ack) = ack {
                let card = AgentCardRef::new(&kind, &agent_id, None);
                let delivered = store
                    .confirm_delivered_for_card_with(card, ack, None, 0, "session", |_, _| {})
                    .unwrap();
                compact_acks += delivered
                    .iter()
                    .map(|batch| batch.records.len())
                    .sum::<usize>();
            }
            record_lifecycle(
                &paths,
                &record.run_id,
                "antigravity",
                &observation,
                final_message,
                || None,
            )
            .unwrap();
        }

        match index {
            4 => {
                let agent = current_agent();
                assert_eq!(
                    (agent.status, agent.phase),
                    (AgentStatus::Running, TurnPhase::Parked)
                );
                let shell_ids: Vec<&str> = agent
                    .background_shells
                    .iter()
                    .map(|shell| shell.id.as_str())
                    .collect();
                assert_eq!(
                    shell_ids,
                    vec![expected_task_id.as_str()],
                    "parked Stop snapshots the running background command into background_shells"
                );
                assert_eq!(
                    load(&paths, &record.run_id).unwrap().status,
                    RunStatus::Running
                );
            }
            5 => {
                let agent = current_agent();
                assert_eq!(
                    (agent.status, agent.phase),
                    (AgentStatus::Running, TurnPhase::Parked)
                );
                assert!(agent.compacting_since.is_some());
                assert_eq!(
                    compact_acks, 1,
                    "compaction opener acks the sent compact command once"
                );
            }
            6 => {
                let agent = current_agent();
                assert_eq!(
                    (agent.status, agent.phase),
                    (AgentStatus::Running, TurnPhase::Parked),
                    "manual compaction close keeps parked row parked"
                );
                assert!(agent.compacting_since.is_none());
                assert_eq!(agent.compaction_count, 1);
                let shell_ids: Vec<&str> = agent
                    .background_shells
                    .iter()
                    .map(|shell| shell.id.as_str())
                    .collect();
                assert_eq!(
                    shell_ids,
                    vec![expected_task_id.as_str()],
                    "manual compaction close leaves running background_shells intact"
                );
                assert_eq!(
                    load(&paths, &record.run_id).unwrap().status,
                    RunStatus::Running
                );
            }
            7 => {
                let agent = current_agent();
                assert_eq!(
                    (agent.status, agent.phase),
                    (AgentStatus::Running, TurnPhase::Acting),
                    "PostToolUse:mutating for the finished command wakes the parked row to Acting"
                );
                assert_eq!(agent.compaction_count, 1);
                assert_eq!(
                    compact_acks, 1,
                    "tool-use wake must not ack a sent compact command"
                );
                assert!(
                    agent.background_shells.is_empty(),
                    "PostToolUse:mutating for run_command clears its background shell"
                );
                assert_eq!(
                    load(&paths, &record.run_id).unwrap().status,
                    RunStatus::Running
                );
            }
            8 => {
                assert_eq!(
                    compact_acks, 1,
                    "continuation opener must not ack a sent compact command"
                );
                let second = store
                    .list_messages()
                    .unwrap()
                    .into_iter()
                    .find(|msg| Some(&msg.message_id) == second_compact_id.as_ref())
                    .expect("second compact message");
                assert_eq!(second.status, MessageStatus::Sent);
                assert_eq!(current_agent().compaction_count, 1);
            }
            10 => {
                let agent = current_agent();
                assert_eq!(
                    (agent.status, agent.phase),
                    (AgentStatus::Success, TurnPhase::Idle)
                );
                assert_eq!(agent.compaction_count, 1);
                assert!(agent.background_shells.is_empty());
                let done = load(&paths, &record.run_id).unwrap();
                assert_eq!(done.status, RunStatus::Completed);
                assert_eq!(done.last_message.as_deref(), Some("SLEPT"));
            }
            _ => {}
        }
    }
}

#[test]
fn fold_lifecycle_holds_runs_on_pausing_errored_turn_ends() {
    use crate::agents::{AgentTurnError, TurnErrorClass};
    use crate::store::run::{LimitHold, ParkCause, ReportTo};

    let marker = |class: TurnErrorClass, at: Timestamp, label: &str| AgentTurnError {
        model: None,
        ended_turn: false,
        class,
        at,
        label: Some(label.to_owned()),
        refill_at: None,
    };
    let errored_end = |path: Option<&str>| {
        let mut obs = AgentLifecycleObservation::new(
            Some("child".into()),
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
        );
        obs.transcript_path = path.map(str::to_owned);
        obs
    };

    // Admitted Running & Pending subagent runs stay open on rate or spend limits,
    // keep transcript_path & last_message, and clear interrupt/park stamps.
    for (initial_status, class) in [
        (RunStatus::Running, TurnErrorClass::PausedRateLimit),
        (RunStatus::Running, TurnErrorClass::PausedSpendLimit),
        (RunStatus::Pending, TurnErrorClass::PausedRateLimit),
    ] {
        let (_dir, _paths, mut record) = held_candidate();
        let kind = record.kind.clone();
        record.status = initial_status;
        record.interrupted_at = Some(record.started_at + Duration::from_secs(5));
        record.parked_at = Some(record.started_at + Duration::from_secs(6));
        record.parked_on = Some(ParkCause::Message);
        let at = record.started_at + Duration::from_secs(30);
        let obs = errored_end(Some("/tmp/child.jsonl"));
        let err = marker(class, at, "Individual quota reached");
        assert_eq!(
            fold_lifecycle(
                &mut record,
                kind.as_str(),
                &obs,
                Some("partial".to_owned()),
                Some(&err),
                at,
                at,
                None,
                false,
            ),
            LifecycleFold::Updated,
            "{initial_status:?} {class:?}"
        );
        assert_eq!(record.status, RunStatus::Running);
        assert_eq!(record.completed_at, None);
        assert_eq!(record.interrupted_at, None);
        assert_eq!(record.parked_at, None);
        assert_eq!(record.parked_on, None);
        assert_eq!(record.transcript_path.as_deref(), Some("/tmp/child.jsonl"));
        assert_eq!(record.last_message.as_deref(), Some("partial"));
        assert_eq!(
            (&record.limit_failure, &record.failure_tail),
            (&None, &None)
        );
    }

    // Second limit Stop after an older hold ends the hold and returns unused deadline span;
    // a replayed Stop of the same park (observed_at <= max(since, activity)) keeps the hold.
    {
        let (_dir, _paths, mut record) = held_candidate();
        let kind = record.kind.clone();
        let base_deadline = record.deadline_at.unwrap();
        let park_at = record.started_at + Duration::from_secs(60);
        let hold = LimitHold {
            activity: park_at,
            since: park_at,
            until: park_at + Duration::from_secs(3600),
        };
        record.limit_hold = Some(hold);
        record.deadline_at = Some(base_deadline + Duration::from_secs(3600));
        record.deadline_notice_at = Some(base_deadline + Duration::from_secs(3000));
        let err = marker(
            TurnErrorClass::PausedRateLimit,
            park_at,
            "Individual quota reached",
        );
        let obs = errored_end(None);

        let mut replayed = record.clone();
        assert_eq!(
            fold_lifecycle(
                &mut replayed,
                kind.as_str(),
                &obs,
                None,
                Some(&err),
                park_at + Duration::from_secs(600),
                park_at,
                None,
                false,
            ),
            LifecycleFold::Updated
        );
        assert_eq!(
            replayed.limit_hold,
            Some(hold),
            "replayed Stop of the same park keeps its hold"
        );
        assert_eq!(replayed.deadline_at, record.deadline_at);

        let second_at = park_at + Duration::from_secs(600);
        let unused = hold.until.duration_since(second_at);
        let err2 = marker(
            TurnErrorClass::PausedRateLimit,
            second_at,
            "Individual quota reached",
        );
        assert_eq!(
            fold_lifecycle(
                &mut record,
                kind.as_str(),
                &obs,
                None,
                Some(&err2),
                second_at,
                second_at,
                None,
                false,
            ),
            LifecycleFold::Updated
        );
        assert_eq!(
            record.limit_hold, None,
            "a newer limit Stop ends the older hold"
        );
        assert_eq!(
            record.deadline_at,
            Some(base_deadline + Duration::from_secs(3600) - unused)
        );
        assert_eq!(
            record.deadline_notice_at,
            Some(base_deadline + Duration::from_secs(3000) - unused)
        );
    }

    // A Stop replayed after the child went back to work (observed_at < turn_opened_at) is ignored
    // without touching transcript_path, last_message, or stamps.
    {
        let (_dir, _paths, mut record) = held_candidate();
        let kind = record.kind.clone();
        let old_stop = record.started_at + Duration::from_secs(30);
        let reopened_turn = record.started_at + Duration::from_secs(60);
        record.turn_opened_at = Some(reopened_turn);
        record.last_message = Some("newer".to_owned());
        record.parked_at = Some(reopened_turn + Duration::from_secs(10));
        let obs = errored_end(Some("/tmp/stale.jsonl"));
        let err = marker(
            TurnErrorClass::PausedRateLimit,
            old_stop,
            "Individual quota reached",
        );
        assert_eq!(
            fold_lifecycle(
                &mut record,
                kind.as_str(),
                &obs,
                Some("stale".to_owned()),
                Some(&err),
                reopened_turn + Duration::from_secs(20),
                old_stop,
                None,
                false,
            ),
            LifecycleFold::Ignored,
            "replayed Stop from before turn_opened_at is ignored"
        );
        assert_eq!(record.last_message.as_deref(), Some("newer"));
        assert_eq!(record.transcript_path, None);
        assert!(record.parked_at.is_some());
    }

    // Already-terminal run stays terminal.
    {
        let (_dir, _paths, mut record) = held_candidate();
        let kind = record.kind.clone();
        record.status = RunStatus::Completed;
        let at = record.started_at + Duration::from_secs(30);
        let err = marker(
            TurnErrorClass::PausedRateLimit,
            at,
            "Individual quota reached",
        );
        assert_eq!(
            fold_lifecycle(
                &mut record,
                kind.as_str(),
                &errored_end(None),
                None,
                Some(&err),
                at,
                at,
                None,
                false,
            ),
            LifecycleFold::Ignored
        );
        assert_eq!(record.status, RunStatus::Completed);
    }

    // Cases that still settle Failed: Ended signal, non-pausing marker, and no marker.
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let rate_limit = marker(
        TurnErrorClass::PausedRateLimit,
        at,
        "Individual quota reached",
    );
    let overload = marker(
        TurnErrorClass::PausedOverloaded,
        at,
        "upstream server overloaded",
    );
    let fatal = marker(TurnErrorClass::Failed, at, "invalid tool schema");
    // An adapter's `Failed` verdict is final, whatever limit wording its label carries.
    let worded_fatal = marker(TurnErrorClass::Failed, at, "quota project not configured");
    for (case, signal, err, subagent, report_to) in [
        (
            "Ended even with limit marker",
            LifecycleSignal::Ended,
            Some(&rate_limit),
            true,
            ReportTo::Launcher,
        ),
        (
            "no marker",
            errored_end(None).signal,
            None,
            true,
            ReportTo::Launcher,
        ),
        (
            "fatal marker",
            errored_end(None).signal,
            Some(&fatal),
            true,
            ReportTo::Launcher,
        ),
        (
            "fatal marker with quota wording on a child",
            errored_end(None).signal,
            Some(&worded_fatal),
            true,
            ReportTo::Launcher,
        ),
        (
            "fatal marker with quota wording on a print run",
            errored_end(None).signal,
            Some(&worded_fatal),
            false,
            ReportTo::Launcher,
        ),
    ] {
        let (_dir, _paths, mut record) = held_candidate();
        let kind = record.kind.clone();
        record.subagent = subagent;
        record.report_to = report_to;
        let obs = AgentLifecycleObservation::new(Some("child".into()), signal);
        assert_eq!(
            fold_lifecycle(
                &mut record,
                kind.as_str(),
                &obs,
                None,
                err,
                at,
                at,
                None,
                false
            ),
            LifecycleFold::NewlyTerminal,
            "{case}"
        );
        assert_eq!(record.status, RunStatus::Failed, "{case}");
    }

    // Every run that closes on a turn end holds on a limit or an overload marker, with or without
    // a deadline: a second pausing end after a retry holds it again, and a clean end completes it.
    // A pausing end whose message is its own error text (as Qwen and Qoder send it) stores no
    // answer, so a clean end with no text after the retry leaves none.
    let observed = |signal| AgentLifecycleObservation::new(Some("child".into()), signal);
    let retry = observed(LifecycleSignal::TurnStarted { turn_id: None });
    let clean_end = observed(LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    });
    for (case, subagent, report_to, deadline, loop_attempt) in [
        ("child", true, ReportTo::Launcher, true, false),
        ("report_to Nobody", true, ReportTo::Nobody, true, false),
        (
            "print with a deadline",
            false,
            ReportTo::Launcher,
            true,
            false,
        ),
        (
            "print without a deadline",
            false,
            ReportTo::Launcher,
            false,
            false,
        ),
        ("loop attempt", false, ReportTo::Launcher, false, true),
    ] {
        for err in [&rate_limit, &overload] {
            let (_dir, _paths, mut record) = held_candidate();
            let kind = record.kind.clone();
            record.subagent = subagent;
            record.report_to = report_to;
            if !deadline {
                record.deadline_at = None;
                record.deadline_notice_at = None;
            }
            record.loop_fire =
                loop_attempt.then(|| crate::ids::FireId::new(&crate::ids::TaskId::new()));
            let class = err.class;
            let started = record.started_at;
            let after = |secs| started + Duration::from_secs(secs);
            let (first, resumed, second, done) = (after(10), after(20), after(30), after(40));
            for (obs, err, at) in [
                (&errored_end(None), Some(err), first),
                (&retry, None, resumed),
                (&errored_end(None), Some(err), second),
            ] {
                let message = err.and_then(|err| err.label.clone());
                fold_lifecycle(
                    &mut record,
                    kind.as_str(),
                    obs,
                    message,
                    err,
                    at,
                    at,
                    None,
                    false,
                );
                assert_eq!(
                    (
                        record.status,
                        record.completed_at,
                        record.last_message.as_deref()
                    ),
                    (RunStatus::Running, None, None),
                    "{case} {class:?} at {at}"
                );
            }
            assert_eq!(
                fold_lifecycle(
                    &mut record,
                    kind.as_str(),
                    &clean_end,
                    None,
                    None,
                    done,
                    done,
                    None,
                    false
                ),
                LifecycleFold::NewlyTerminal,
                "{case} {class:?}"
            );
            assert_eq!(
                (record.status, record.last_message),
                (RunStatus::Completed, None),
                "{case} {class:?}"
            );
        }
    }
}

/// `result_file_store`'s run as the launch's own answer, which its launcher is owed.
fn owed_result_file_store() -> (tempfile::TempDir, Store, RunRecord, PathBuf) {
    let (dir, store, mut record, path) = result_file_store();
    record.follow_ups = 0;
    record.earlier_answers.clear();
    create(store.paths(), &record).unwrap();
    (dir, store, record, path)
}

fn end_turn(store: &Store, id: &RunId) -> RunRecord {
    fold_turn(store.paths(), id, turn_ended(), Some("a reply"), false)
}

#[test]
fn an_owed_turn_end_with_no_result_is_reminded_once_then_settles_with_none() {
    use crate::store::run::{ParkCause, ResultReminder};

    for planted in [None, Some(" \n\t\n")] {
        let (_dir, store, record, path) = owed_result_file_store();
        let id = &record.run_id;
        if let Some(text) = planted {
            std::fs::write(&path, text).unwrap();
        }
        let parked = end_turn(&store, id);
        assert_eq!(
            (parked.status, parked.parked_on),
            (RunStatus::Running, Some(ParkCause::Message)),
            "{planted:?}"
        );
        let reminder = parked
            .result_reminder
            .clone()
            .expect("the reminder is issued");
        assert!(!reminder.spent);
        assert_eq!(
            end_turn(&store, id),
            parked,
            "a replayed Stop changes nothing"
        );
        let woke = fold_turn(store.paths(), id, turn_started(), None, false);
        assert_eq!(woke.parked_at, None);
        assert_eq!(
            woke.result_reminder,
            Some(ResultReminder {
                spent: true,
                ..reminder
            })
        );
        let settled = end_turn(&store, id);
        assert_eq!(settled.status, RunStatus::Completed);
        assert_eq!(settled.last_message, None);
        assert_eq!(published(&store, &settled), None);
    }
}

#[test]
fn a_reminded_turn_that_writes_its_result_settles_with_it() {
    let (_dir, store, record, path) = owed_result_file_store();
    let id = &record.run_id;
    end_turn(&store, id);
    fold_turn(store.paths(), id, turn_started(), None, false);
    std::fs::write(&path, "the result").unwrap();
    let settled = end_turn(&store, id);
    assert_eq!(
        (settled.status, settled.last_message.as_deref()),
        (RunStatus::Completed, Some("the result"))
    );
}

#[test]
fn a_follow_up_a_message_opened_is_owed_and_one_typed_in_the_pane_settles_quietly() {
    let (_dir, store, mut record, _path) = result_file_store();
    record.opened_by = vec![crate::ids::MessageId::new()];
    create(store.paths(), &record).unwrap();
    let parked = end_turn(&store, &record.run_id);
    assert!(
        parked.result_reminder.is_some(),
        "a message-opened follow-up is owed"
    );
    assert_eq!(parked.status, RunStatus::Running);

    let (_dir, store, record, _path) = result_file_store();
    let settled = end_turn(&store, &record.run_id);
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.result_reminder, None);
    assert!(
        settled.joined_at.is_some(),
        "an unowed answer reports nothing"
    );
    assert_eq!(
        settled.earlier_answers, record.earlier_answers,
        "earlier answers stay owed"
    );
}

#[test]
fn an_unowed_answer_is_joined_only_when_its_take_finds_no_result() {
    for written in [Some("the result"), None] {
        let (_dir, store, record, path) = result_file_store();
        if let Some(text) = written {
            std::fs::write(&path, text).unwrap();
        }
        // The unlocked probe read no result; a write after it lands before the locked take.
        let observation = AgentLifecycleObservation::new(Some("child".into()), turn_ended());
        let (settled, (), _) = write_record(store.paths(), &record.run_id, |record, now| {
            fold_lifecycle(
                record,
                "claude",
                &observation,
                None,
                None,
                now,
                now,
                None,
                false,
            );
            Ok(RecordMutation::Write(()))
        })
        .unwrap();
        assert_eq!(settled.status, RunStatus::Completed, "{written:?}");
        assert_eq!(settled.last_message.as_deref(), written);
        assert_eq!(
            settled.joined_at.is_some(),
            written.is_none(),
            "{written:?}: a taken result is reported"
        );
        assert_eq!(
            settled.answer_claims().last().map(|claim| claim.owed),
            Some(written.is_some()),
            "{written:?}"
        );
    }
}

#[test]
fn a_limit_park_after_the_reminder_spends_it_and_the_resumed_turn_settles_with_none() {
    use crate::agents::{AgentTurnError, TurnErrorClass};

    let (_dir, store, record, _path) = owed_result_file_store();
    let (paths, id) = (store.paths(), &record.run_id);
    end_turn(&store, id);
    let observation = AgentLifecycleObservation::new(
        Some("child".into()),
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let error = AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: Timestamp::now(),
        label: Some("rate limited".to_owned()),
        refill_at: None,
    };
    record_lifecycle_at(
        paths,
        id,
        "claude",
        &observation,
        None,
        Some(&error),
        None,
        || None,
    )
    .unwrap();
    let held = load(paths, id).unwrap();
    assert_eq!((held.status, held.parked_at), (RunStatus::Running, None));
    assert!(held.result_reminder.as_ref().unwrap().spent);
    let settled = end_turn(&store, id);
    assert_eq!(
        (settled.status, settled.last_message),
        (RunStatus::Completed, None)
    );
}

fn unread_park_fixture() -> (tempfile::TempDir, Store, RunRecord) {
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use crate::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};

    let (dir, paths, mut record) = setup_for("antigravity");
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let agent_id = AgentSessionId::from("parked-agent");
    let launch_id = AgentSessionId::from("parked-launch");
    record.status = RunStatus::Running;
    record.agent_id = Some(agent_id.clone());
    record.launch_id = Some(launch_id.clone());
    create(store.paths(), &record).unwrap();

    let mut registered =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    registered.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "SessionStart",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();
    let agent = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.agent_id == agent_id)
        .cloned()
        .expect("registered root card must be visible before parking");

    for index in 0..3 {
        let wait = MessageRecord::new(
            record.workspace_id.clone(),
            &agent,
            format!("WAIT notice {index}"),
            DeliveryGate::Any,
        )
        .with_sender(MessageSender::Harness {
            notice: HarnessNotice::Wait,
        });
        store.queue_message(&wait, "park-test").unwrap();
    }

    let agy = crate::agents::definition_by_kind("antigravity").unwrap();
    let stop = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    assert!(
        settle_lifecycle(
            &store,
            &record.run_id,
            agy,
            &stop,
            Some("written answer".into()),
            None,
        )
        .unwrap()
        .is_none(),
        "clean Stop with queued WAIT notices must park the run"
    );
    let parked = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(parked.parked_on, Some(ParkCause::WakeInFlight));

    // Delivery-time auto-compact starts, and the card drops out of the runtime
    // snapshot (simulated by a runtime owner the liveness probe reads as dead)
    // while its durable audit row stays open.
    let mut compacting =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Compacting);
    compacting.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        agent_id.as_str(),
        u32::MAX,
        Some("0".to_owned()),
    ));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "park-test",
            agent_kind: record.kind.clone(),
            event_name: "PreInvocation",
            observation: &compacting,
            spawned_subagents: &[],
        })
        .unwrap();

    assert!(
        store
            .audit_rows()
            .unwrap()
            .find(&record.kind, &agent_id)
            .is_some_and(|row| row.ended_at.is_none() && row.compacting_since.is_some()),
        "fixture must keep an open compacting audit row"
    );
    assert!(
        find_agent(
            &store.snapshot_cached().unwrap().agents,
            &record.kind,
            &agent_id
        )
        .is_none(),
        "fixture must drop the card from the runtime snapshot"
    );

    (dir, store, parked)
}

#[test]
fn hidden_open_row_holds_park_through_compaction_until_turn_resumes() {
    let (_dir, store, parked) = unread_park_fixture();
    let at = parked.parked_at.unwrap();
    let first = settle_stranded_park(&store, &parked, None).unwrap();
    let second = settle_stranded_park(&store, &parked, Some(at)).unwrap();
    let after = load(store.paths(), &parked.run_id).unwrap();
    assert_eq!(
        (first, second, after.status, after.failure_tail.as_deref()),
        (ParkCheck::Live, ParkCheck::Live, RunStatus::Running, None)
    );
    assert_eq!(
        after, parked,
        "owed checks on a hidden row must not change the run record"
    );

    let resumed = AgentLifecycleObservation::new(
        parked.agent_id.clone(),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    let agy = crate::agents::definition_by_kind("antigravity").unwrap();
    settle_lifecycle(&store, &parked.run_id, agy, &resumed, None, None).unwrap();
    let unparked = load(store.paths(), &parked.run_id).unwrap();
    assert_eq!(
        (unparked.status, unparked.parked_at, unparked.parked_on),
        (RunStatus::Running, None, None)
    );
}

#[test]
fn superseded_session_park_strands_and_fails() {
    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let id = AgentSessionId::from("cleared");
    let at = Timestamp::now();
    append_strand_session(&store, &record.kind, &id, at - Duration::from_secs(1));
    append_strand_session(&store, &record.kind, &"successor".into(), at);
    assert!(
        store
            .audit_rows()
            .unwrap()
            .find(&record.kind, &id)
            .is_some_and(|row| row.ended_at.is_none())
    );
    let snapshot = store.snapshot_cached().unwrap();
    assert!(find_agent(&snapshot.agents, &record.kind, &id).is_none());
    assert!(find_agent(&snapshot.agents, &record.kind, &"successor".into()).is_some());

    record.status = RunStatus::Running;
    record.agent_id = Some(id);
    record.parked_at = Some(at);
    record.parked_on = Some(ParkCause::Wait);
    create(store.paths(), &record).unwrap();
    let first = settle_stranded_park(&store, &record, None).unwrap();
    let second = settle_stranded_park(&store, &record, Some(at)).unwrap();
    let settled = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(
        (
            first,
            second,
            settled.status,
            settled.failure_tail.as_deref()
        ),
        (
            ParkCheck::Stranded(at),
            ParkCheck::Settled,
            RunStatus::Failed,
            Some(STRANDED_PARK_REASON)
        )
    );
}

fn append_strand_session(store: &Store, kind: &AgentKind, id: &AgentSessionId, at: Timestamp) {
    let mut observation =
        AgentLifecycleObservation::new(Some(id.clone()), LifecycleSignal::Registered);
    observation.origin = Some(crate::agents::SessionOrigin::Fresh);
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    let mut event = crate::store::event::EventEnvelope::agent_lifecycle(
        store.paths().workspace_id.clone(),
        "park-test",
        kind.as_str(),
        "SessionStart",
        &observation,
    );
    event.timestamp = at;
    store.append_event(&event).unwrap();
}

#[test]
fn strand_verdict_diagnostic_records_terminal_settles() {
    const AT_MS: u64 = 12_000;
    fn records(store: &Store) -> Vec<serde_json::Value> {
        let path = crate::diag::DiagSink::under(
            store.paths().root.clone(),
            store.paths().workspace_id.clone(),
            "",
            None,
        )
        .log_path()
        .unwrap();
        let log = match std::fs::read_to_string(path) {
            Ok(log) => log,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => panic!("read strand diagnostic log: {error}"),
        };
        log.lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect()
    }
    let envelope = |store: &Store, severity: &str, event: serde_json::Value| {
        let mut wire = serde_json::json!({
            "v": "rimz.diag.v1",
            "workspace_id": store.paths().workspace_id,
            "session_name": "",
            "at_ms": AT_MS,
            "severity": severity,
            "event": event
        });
        if let Some(build) = crate::build_id::current() {
            wire["build"] = build.into();
        }
        wire
    };

    let (_dir, store, parked) = unread_park_fixture();
    assert_eq!(
        settle_stranded_park_with_clock(&store, &parked, None, || AT_MS).unwrap(),
        ParkCheck::Live,
        "queued wakes on a hidden open row stay owed through Audit fallback"
    );
    assert!(
        records(&store).is_empty(),
        "an owed wake emits no strand verdict"
    );
    store
        .withdraw_messages("park-test", |_| Some("gone".to_owned()))
        .unwrap();
    let ParkCheck::Stranded(first) =
        settle_stranded_park_with_clock(&store, &parked, None, || AT_MS).unwrap()
    else {
        panic!("withdrawing all wakes on the hidden row must strand");
    };
    assert!(
        records(&store).is_empty(),
        "a tentative check is not a verdict"
    );
    assert_eq!(
        settle_stranded_park_with_clock(&store, &parked, Some(first), || AT_MS).unwrap(),
        ParkCheck::Settled
    );
    let mut actual = records(&store);
    let mut expected = vec![envelope(
        &store,
        "warn",
        serde_json::json!({
            "kind": "strand_verdict",
            "run_id": parked.run_id,
            "agent_kind": parked.kind,
            "agent_id": parked.agent_id,
            "launch_id": parked.launch_id,
            "parked_at": parked.parked_at,
            "parked_on": "wake_in_flight",
            "outcome": "failed",
            "card_in_snapshot": false,
            "owner_pid": u32::MAX,
            "owner_process_start": "0",
            "owner_liveness": "dead",
            "dropped_by": "dead_owner",
        }),
    )];
    for (cause, outcome, card) in [
        (ParkCause::Wait, "failed", "missing"),
        (ParkCause::Wait, "failed", "superseded"),
        (ParkCause::Message, "completed", "missing"),
        (ParkCause::Message, "completed", "visible"),
    ] {
        let (dir, paths, mut record) = setup();
        let runtime =
            RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        let at = Timestamp::now();
        record.status = RunStatus::Running;
        let id = AgentSessionId::from("parked-session");
        record.agent_id = Some(id.clone());
        record.parked_at = Some(at);
        record.parked_on = Some(cause);
        if card != "missing" {
            append_strand_session(&store, &record.kind, &id, at - Duration::from_secs(1));
        }
        if card == "superseded" {
            append_strand_session(&store, &record.kind, &"successor".into(), at);
        }
        create(store.paths(), &record).unwrap();
        let ParkCheck::Stranded(first) =
            settle_stranded_park_with_clock(&store, &record, None, || AT_MS).unwrap()
        else {
            panic!("{card} session must strand");
        };
        assert!(
            records(&store).is_empty(),
            "a tentative check is not a verdict"
        );
        assert_eq!(
            settle_stranded_park_with_clock(&store, &record, Some(first), || AT_MS).unwrap(),
            ParkCheck::Settled
        );
        actual.extend(records(&store));
        let mut event = serde_json::json!({
            "kind": "strand_verdict",
            "run_id": record.run_id,
            "agent_kind": record.kind,
            "agent_id": record.agent_id,
            "parked_at": at,
            "parked_on": cause,
            "outcome": outcome,
            "card_in_snapshot": card == "visible",
        });
        match card {
            "visible" => event["pending_waits"] = 0.into(),
            "superseded" => event["dropped_by"] = "superseded".into(),
            _ => {}
        }
        expected.push(envelope(
            &store,
            if outcome == "failed" { "warn" } else { "info" },
            event,
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn a_reminder_park_is_not_stranded_while_its_notice_is_live() {
    use crate::store::message::DeliveryGate;

    let (dir, store, record, _path) = owed_result_file_store();
    crate::workspace::record::write(
        store.paths(),
        &crate::workspace::record::WorkspaceRecord {
            layout: 2,
            workspace_id: record.workspace_id.clone(),
            project_root: dir.path().to_path_buf(),
            worktree_root: None,
            session_name: "room".to_owned(),
            root_class: crate::workspace::RootClass::Repo,
            rimz_bin: None,
            rimz_build: None,
            host_pid_ns: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: Timestamp::UNIX_EPOCH,
        },
    )
    .unwrap();
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "room",
            agent_kind: record.kind.clone(),
            event_name: "test",
            observation: &AgentLifecycleObservation::new(
                Some("child".into()),
                LifecycleSignal::Registered,
            ),
            spawned_subagents: &[],
        })
        .unwrap();
    let parked = end_turn(&store, &record.run_id);
    let parked_at = parked.parked_at.unwrap();
    let message_id = parked.result_reminder.clone().unwrap().message_id;
    assert_eq!(
        crate::store::message::read_record(store.paths(), &message_id).unwrap(),
        None,
        "the notice was never queued"
    );
    assert_eq!(
        settle_stranded_park(&store, &parked, Some(parked_at)).unwrap(),
        ParkCheck::Live,
        "a reminder whose notice is missing is queued again, not settled"
    );
    let notice = crate::store::message::read_record(store.paths(), &message_id)
        .unwrap()
        .expect("the strand check queued the notice by its id");
    assert_eq!(
        (notice.sender, notice.gate, notice.about_run.as_ref()),
        (
            crate::store::message::MessageSender::System,
            DeliveryGate::Done,
            Some(&record.run_id)
        )
    );
    assert_eq!(
        settle_stranded_park(&store, &parked, Some(parked_at)).unwrap(),
        ParkCheck::Live
    );
    store
        .withdraw_messages("room", |live| {
            (live.message_id == message_id).then(|| "gone".to_owned())
        })
        .unwrap();
    assert_eq!(
        settle_stranded_park(&store, &parked, Some(parked_at)).unwrap(),
        ParkCheck::Settled
    );
    let settled = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(
        (settled.status, settled.last_message),
        (RunStatus::Completed, None)
    );
}

#[test]
fn result_file_seen_and_queue_reminder_fall_back_to_audit_row_when_runtime_row_is_missing() {
    use crate::agents::{LaunchParams, PermissionMode};
    use crate::config::Isolation;
    use crate::ids::{AgentKind, AgentSessionId, PaneId};
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use crate::store::message::{DeliveryGate, MessageSender};
    use crate::store::writer::{AgentLaunchIdentity, AgentLifecycleIntent};
    use crate::{RuntimePaths, WorkspaceResolver};

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let state = StatePaths::for_project_root(dir.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let store = Store::open(state, runtime).unwrap();
    store.record_workspace(&workspace).unwrap();

    let kind = AgentKind::new_unchecked("claude");
    let parent_launch = AgentSessionId::from("launch_parent_result");
    let parent_session = AgentSessionId::from("parent-result-session");
    let parent_pane = PaneId::parse("tmux:%1").unwrap();
    store
        .bind_agent_launch(
            &AgentLaunchIdentity {
                kind: kind.clone(),
                agent_id: parent_launch.clone(),
                launch_id: None,
                name: "lead".to_owned(),
                name_explicit: false,
                launch: LaunchParams::default(),
                run_id: None,
                prompt: None,
            },
            "result-test",
            dir.path(),
            &parent_pane,
            None,
        )
        .unwrap();
    let mut parent_reg =
        AgentLifecycleObservation::new(Some(parent_session.clone()), LifecycleSignal::Registered);
    parent_reg.agent_name = Some("lead".to_owned());
    parent_reg.launch_id = Some(parent_launch.clone());
    parent_reg.pane_id = Some(parent_pane);
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "result-test",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &parent_reg,
            spawned_subagents: &[],
        })
        .unwrap();

    let child_launch = AgentSessionId::from("launch_hidden_result");
    let child_session = AgentSessionId::from("hidden-result-session");
    let child_pane = PaneId::parse("tmux:%2").unwrap();
    let host_result = store
        .paths()
        .temp_unit_dir(Some("lead"))
        .join("hidden.output");
    let mut run = RunRecord::new(
        store.paths().workspace_id.clone(),
        kind.clone(),
        PermissionMode::Auto,
        "write result".to_owned(),
        dir.path().to_owned(),
    );
    run.status = RunStatus::Running;
    run.launch_id = Some(child_launch.clone());
    run.agent_id = Some(child_session.clone());
    run.result_file = Some(host_result);
    create(store.paths(), &run).unwrap();

    store
        .bind_agent_launch(
            &AgentLaunchIdentity {
                kind: kind.clone(),
                agent_id: child_launch.clone(),
                launch_id: None,
                name: "hidden".to_owned(),
                name_explicit: false,
                launch: LaunchParams {
                    isolation: Some(Isolation::Scoped),
                    parent_agent_id: Some(parent_launch),
                    parent_agent_kind: Some(kind.clone()),
                    ..LaunchParams::default()
                },
                run_id: Some(run.run_id.clone()),
                prompt: None,
            },
            "result-test",
            dir.path(),
            &child_pane,
            None,
        )
        .unwrap();
    let mut child_reg =
        AgentLifecycleObservation::new(Some(child_session.clone()), LifecycleSignal::Registered);
    child_reg.agent_name = Some("hidden".to_owned());
    child_reg.launch_id = Some(child_launch.clone());
    child_reg.pane_id = Some(child_pane);
    child_reg.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        child_session.as_str(),
        u32::MAX,
        None,
    ));
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "result-test",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &child_reg,
            spawned_subagents: &[],
        })
        .unwrap();

    let snapshot = store.snapshot_cached().unwrap();
    assert!(
        crate::store::snapshot::find_agent(&snapshot.agents, kind.as_str(), &child_session)
            .is_none(),
        "precondition: dead owner hides child row from runtime snapshot"
    );
    assert!(
        crate::store::snapshot::find_agent(&snapshot.agents, kind.as_str(), &parent_session)
            .is_some(),
        "precondition: parent row remains in runtime snapshot"
    );
    assert!(
        store
            .audit_rows()
            .unwrap()
            .find(kind.as_str(), &child_session)
            .is_some(),
        "precondition: audit rows retain hidden child"
    );

    assert_eq!(
        result_file::seen(&store, &run),
        Some(PathBuf::from("/tmp/hidden.output")),
        "seen must resolve the hidden child through Audit and share its parent's temp unit"
    );

    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    let started = AgentLifecycleObservation::new(Some(child_session.clone()), turn_started());
    assert!(
        settle_lifecycle(&store, &run.run_id, adapter, &started, None, None)
            .unwrap()
            .is_none()
    );
    let ended = AgentLifecycleObservation::new(Some(child_session.clone()), turn_ended());
    assert!(
        settle_lifecycle(
            &store,
            &run.run_id,
            adapter,
            &ended,
            Some("forgot to write file".to_owned()),
            None,
        )
        .unwrap()
        .is_none(),
        "owed turn end with no result file must park on a reminder"
    );
    let parked = load(store.paths(), &run.run_id).unwrap();
    let message_id = parked
        .pending_result_reminder()
        .cloned()
        .expect("owed turn end with no result file must issue a reminder");

    assert!(result_file::queue_reminder(&store, "result-test", &run.run_id).unwrap());
    assert!(result_file::queue_reminder(&store, "result-test", &run.run_id).unwrap());

    let notices: Vec<_> = store
        .list_messages()
        .unwrap()
        .into_iter()
        .filter(|msg| msg.sender == MessageSender::System)
        .collect();
    assert_eq!(notices.len(), 1, "expected one System notice: {notices:?}");
    let notice = &notices[0];
    assert_eq!(notice.message_id, message_id);
    assert_eq!(notice.gate, DeliveryGate::Done);
    assert_eq!(notice.kind, kind);
    assert_eq!(notice.agent_id, child_session);
    assert_eq!(notice.launch_id.as_ref(), Some(&child_launch));
    assert_eq!(notice.about_run.as_ref(), Some(&run.run_id));
    assert!(
        notice.text.contains("/tmp/hidden.output"),
        "reminder must name the subagent's scoped temp path: {}",
        notice.text
    );
}

#[test]
fn clean_turn_end_with_armed_raised_ask_parks_unparks_and_completes_with_both_turns() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry};

    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let agent_id = AgentSessionId::from("fixer-session");
    let kind = record.kind.clone();
    record.status = RunStatus::Running;
    record.agent_id = Some(agent_id.clone());
    record.self_cleanup = true;
    create(store.paths(), &record).unwrap();

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "ask-run",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    let t1 = Timestamp::now();
    raised::raise(
        store.paths(),
        Entry {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Armed,
                raised_at: t1,
                basis_at: t1,
                opened_at: None,
                raised_by: None,
                text: None,
                brief: Some("Keep the old flag?".to_owned()),
            },
        },
    )
    .unwrap();

    let def = crate::agents::definition_by_kind(kind.as_str()).unwrap();
    let clean_end = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let settled_turn1 = settle_lifecycle(
        &store,
        &record.run_id,
        def,
        &clean_end,
        Some("Should we keep the old flag?".to_owned()),
        None,
    )
    .unwrap();
    assert!(
        settled_turn1.is_none(),
        "clean turn end with an armed raised ask must park instead of completing"
    );
    let parked = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(
        (
            parked.status,
            parked.parked_at.is_some(),
            parked.parked_on,
            parked.last_message.as_deref()
        ),
        (
            RunStatus::Running,
            true,
            Some(ParkCause::Message),
            Some("Should we keep the old flag?")
        )
    );

    // Promote Armed -> Open as `record_raised_attention` does after the run fold.
    let end_receipt = store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "ask-run",
            agent_kind: kind.clone(),
            event_name: "Stop",
            observation: &clean_end,
            spawned_subagents: &[],
        })
        .unwrap();
    raised::observe(
        store.paths(),
        &kind,
        &clean_end,
        end_receipt.transition,
        t1 + Duration::from_secs(1),
        false,
        Some("Should we keep the old flag?"),
    )
    .unwrap();
    assert_eq!(
        settle_stranded_park(&store, &parked, parked.parked_at).unwrap(),
        ParkCheck::Live,
        "park must stay live while raised ask remains open"
    );

    // User reply starts turn 2, unparking the run and closing the raised ask.
    let turn2_start = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    assert!(
        settle_lifecycle(&store, &record.run_id, def, &turn2_start, None, None)
            .unwrap()
            .is_none()
    );
    let unparked = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(
        (
            unparked.status,
            unparked.parked_at,
            unparked.parked_on,
            unparked.parked_answer.as_deref()
        ),
        (
            RunStatus::Running,
            None,
            None,
            Some("Should we keep the old flag?")
        )
    );
    let start_receipt = store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "ask-run",
            agent_kind: kind.clone(),
            event_name: "UserPromptSubmit",
            observation: &turn2_start,
            spawned_subagents: &[],
        })
        .unwrap();
    raised::observe(
        store.paths(),
        &kind,
        &turn2_start,
        start_receipt.transition,
        t1 + Duration::from_secs(5),
        true,
        None,
    )
    .unwrap();

    // Turn 2 ends cleanly with no open ask -> completes with both turns composed.
    let terminal = settle_lifecycle(
        &store,
        &record.run_id,
        def,
        &clean_end,
        Some("Kept the flag and finished the fix.".to_owned()),
        None,
    )
    .unwrap()
    .expect("second clean turn end after answer must settle the run");
    assert_eq!(terminal.status, RunStatus::Completed);
    assert_eq!(
        terminal.last_message.as_deref(),
        Some("Should we keep the old flag?\n\n---\n\nKept the flag and finished the fix.")
    );
}

#[test]
fn answered_in_turn_armed_ask_does_not_park_clean_turn_end() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry, HumanTurn};

    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let agent_id = AgentSessionId::from("answered-same-turn");
    let kind = record.kind.clone();
    record.status = RunStatus::Running;
    record.agent_id = Some(agent_id.clone());
    create(store.paths(), &record).unwrap();

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "ask-run",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    let t1 = Timestamp::now();
    raised::raise(
        store.paths(),
        Entry {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Armed,
                raised_at: t1,
                basis_at: t1,
                opened_at: None,
                raised_by: None,
                text: None,
                brief: Some("Need input".to_owned()),
            },
        },
    )
    .unwrap();
    // Human turn strictly after basis_at answers the Armed ask before the turn ends.
    let mut raised_record = raised::read(store.paths());
    raised_record.human_turns.push(Entry {
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        value: HumanTurn {
            at: t1 + Duration::from_secs(1),
        },
    });
    crate::disk::atomic::write_temp_then_rename(&store.paths().raised, &raised_record).unwrap();

    let def = crate::agents::definition_by_kind(kind.as_str()).unwrap();
    let clean_end = AgentLifecycleObservation::new(
        Some(agent_id),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let settled = settle_lifecycle(
        &store,
        &record.run_id,
        def,
        &clean_end,
        Some("Done after same-turn reply.".to_owned()),
        None,
    )
    .unwrap()
    .expect("answered-in-turn ask must not hold the run");
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.parked_at, None);
}

#[test]
fn stranded_park_on_withdrawn_ask_completes_with_parked_answer() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry};

    let (dir, paths, mut record) = setup();
    let runtime = RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let agent_id = AgentSessionId::from("withdrawn-ask");
    let kind = record.kind.clone();
    record.status = RunStatus::Running;
    record.agent_id = Some(agent_id.clone());
    create(store.paths(), &record).unwrap();

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "ask-run",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    let t1 = Timestamp::now();
    raised::raise(
        store.paths(),
        Entry {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Armed,
                raised_at: t1,
                basis_at: t1,
                opened_at: None,
                raised_by: None,
                text: None,
                brief: Some("Review this?".to_owned()),
            },
        },
    )
    .unwrap();

    let def = crate::agents::definition_by_kind(kind.as_str()).unwrap();
    let clean_end = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    assert!(
        settle_lifecycle(
            &store,
            &record.run_id,
            def,
            &clean_end,
            Some("Draft ready for review.".to_owned()),
            None,
        )
        .unwrap()
        .is_none()
    );
    let parked = load(store.paths(), &record.run_id).unwrap();
    let parked_at = parked.parked_at.expect("run parked on ask");

    // Withdrawing the ask with no new turn strands the park and settles it Completed.
    raised::withdraw(store.paths(), &kind, &agent_id, None).unwrap();
    assert_eq!(
        settle_stranded_park(&store, &parked, None).unwrap(),
        ParkCheck::Stranded(parked_at)
    );
    assert_eq!(
        settle_stranded_park(&store, &parked, Some(parked_at)).unwrap(),
        ParkCheck::Settled
    );
    let settled = load(store.paths(), &record.run_id).unwrap();
    assert_eq!(
        (
            settled.status,
            settled.last_message.as_deref(),
            settled.failure_tail.as_deref()
        ),
        (RunStatus::Completed, Some("Draft ready for review."), None)
    );
}

#[test]
fn errored_and_interrupted_turn_ends_settle_even_with_open_raised_ask() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry};

    for (name, signal, expected_status) in [
        (
            "errored-with-ask",
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
            RunStatus::Failed,
        ),
        (
            "interrupted-with-ask",
            LifecycleSignal::TurnInterrupted { turn_id: None },
            RunStatus::Canceled,
        ),
    ] {
        let (dir, paths, mut record) = setup();
        let runtime =
            RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        let agent_id = AgentSessionId::from(name);
        let kind = record.kind.clone();
        record.status = RunStatus::Running;
        record.agent_id = Some(agent_id.clone());
        create(store.paths(), &record).unwrap();

        let mut reg =
            AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
        reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: "ask-run",
                agent_kind: kind.clone(),
                event_name: "SessionStart",
                observation: &reg,
                spawned_subagents: &[],
            })
            .unwrap();

        let t1 = Timestamp::now();
        raised::raise(
            store.paths(),
            Entry {
                kind: kind.clone(),
                agent_id: agent_id.clone(),
                value: RaisedAsk {
                    ask_id: AskId::new(),
                    state: RaisedAskState::Open,
                    raised_at: t1,
                    basis_at: t1,
                    opened_at: Some(t1),
                    raised_by: None,
                    text: Some("Need input".to_owned()),
                    brief: None,
                },
            },
        )
        .unwrap();

        let def = crate::agents::definition_by_kind(kind.as_str()).unwrap();
        let observation = AgentLifecycleObservation::new(Some(agent_id), signal);
        let settled = settle_lifecycle(&store, &record.run_id, def, &observation, None, None)
            .unwrap()
            .expect("errored or interrupted turn end must settle despite an open raised ask");
        assert_eq!(settled.status, expected_status, "case {name}");
        assert_eq!(settled.parked_at, None, "case {name}");
    }
}

#[test]
fn stranded_ask_park_on_schema_call_queues_answer_notice_once_when_ask_closes_without_turn() {
    use crate::WorkspaceResolver;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::harness::block::Stay;
    use crate::harness::call::CallSpec;
    use crate::ids::AskId;
    use crate::store::call::Seat;
    use crate::store::message::MessageSender;
    use crate::store::raised::{self, Entry};

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths =
        StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime =
        RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    store.record_workspace(&workspace).unwrap();

    let kind = AgentKind::new_unchecked("claude");
    let launch_id = AgentSessionId::from("launch-b1");
    let agent_id = AgentSessionId::from("session-b1");
    let mut record = RunRecord::new(
        workspace.workspace_id.clone(),
        kind.clone(),
        PermissionMode::Auto,
        "return json".to_owned(),
        workspace.project_root.clone(),
    );
    record.status = RunStatus::Running;
    record.agent_id = Some(agent_id.clone());
    record.launch_id = Some(launch_id.clone());
    create(store.paths(), &record).unwrap();

    let t0 = Timestamp::now() - Duration::from_secs(10);
    CallSpec {
        stay: Stay::TurnEnd,
        schema: Some(crate::harness::block::Schema::parse("{ ok: any }").unwrap()),
        timeout: None,
    }
    .publish(
        store.paths(),
        vec![Seat {
            kind: kind.clone(),
            launch_id: launch_id.clone(),
        }],
        t0,
    )
    .unwrap();

    store
        .append_event(&crate::store::event::EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            crate::store::event::AgentLaunchPayload {
                agent_id: agent_id.clone(),
                launch_id: Some(launch_id.clone()),
                system_prompt_digest: None,
                agent_name: "b1".to_owned(),
                agent_name_explicit: false,
                launch: crate::agents::LaunchParams::default(),
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: Some(record.run_id.clone()),
                pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%1")),
                runtime_owner: None,
                worktree_path: None,
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.launch_id = Some(launch_id.clone());
    reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    raised::raise(
        store.paths(),
        Entry {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: t0 + Duration::from_secs(1),
                basis_at: t0 + Duration::from_secs(1),
                opened_at: Some(t0 + Duration::from_secs(1)),
                raised_by: None,
                text: Some("Need input?".to_owned()),
                brief: None,
            },
        },
    )
    .unwrap();

    let def = crate::agents::definition_by_kind(kind.as_str()).unwrap();
    let clean_end = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    assert!(
        settle_lifecycle(
            &store,
            &record.run_id,
            def,
            &clean_end,
            Some("Question for user.".to_owned()),
            None,
        )
        .unwrap()
        .is_none()
    );
    let parked = load(store.paths(), &record.run_id).unwrap();
    let parked_at = parked.parked_at.expect("run parked on ask");
    assert!(store.list_messages().unwrap().is_empty());
    assert!(
        crate::store::call::load(store.paths(), &launch_id)
            .unwrap()
            .unwrap()
            .asked
            .is_none()
    );

    // Withdraw the ask with no new turn: the first strand check sees Answer owed and queues
    // ANSWER_OWED once; repeated strand checks keep the park Live without duplicating it.
    raised::withdraw(store.paths(), &kind, &agent_id, None).unwrap();
    assert_eq!(
        settle_stranded_park(&store, &parked, None).unwrap(),
        ParkCheck::Live
    );
    let messages = store.list_messages().unwrap();
    assert_eq!(
        messages.len(),
        1,
        "withdrawn ask on schema call must queue one ANSWER_OWED notice: {messages:?}"
    );
    assert_eq!(messages[0].sender, MessageSender::System);
    let asked_id = crate::store::call::load(store.paths(), &launch_id)
        .unwrap()
        .unwrap()
        .asked
        .expect("call.asked must be stamped when notice queues");
    assert_eq!(messages[0].message_id, asked_id);

    assert_eq!(
        settle_stranded_park(&store, &parked, Some(parked_at)).unwrap(),
        ParkCheck::Live
    );
    assert_eq!(
        store.list_messages().unwrap().len(),
        1,
        "repeated strand checks must not queue a second ANSWER_OWED notice"
    );
}

#[test]
fn answer_raised_human_message_in_flight_precedes_answer_notice_on_strand() {
    use crate::WorkspaceResolver;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::harness::block::Stay;
    use crate::harness::call::CallSpec;
    use crate::ids::AskId;
    use crate::store::call::Seat;
    use crate::store::message::{DeliveryGate, MessageRecord, MessageSender};
    use crate::store::raised::{self, Entry};

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths =
        StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime =
        RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    store.record_workspace(&workspace).unwrap();

    let kind = AgentKind::new_unchecked("claude");
    let launch_id = AgentSessionId::from("launch-b1-answer");
    let agent_id = AgentSessionId::from("session-b1-answer");
    let mut record = RunRecord::new(
        workspace.workspace_id.clone(),
        kind.clone(),
        PermissionMode::Auto,
        "return json".to_owned(),
        workspace.project_root.clone(),
    );
    record.status = RunStatus::Running;
    record.agent_id = Some(agent_id.clone());
    record.launch_id = Some(launch_id.clone());
    create(store.paths(), &record).unwrap();

    let t0 = Timestamp::now() - Duration::from_secs(10);
    CallSpec {
        stay: Stay::TurnEnd,
        schema: Some(crate::harness::block::Schema::parse("{ ok: any }").unwrap()),
        timeout: None,
    }
    .publish(
        store.paths(),
        vec![Seat {
            kind: kind.clone(),
            launch_id: launch_id.clone(),
        }],
        t0,
    )
    .unwrap();

    store
        .append_event(&crate::store::event::EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            crate::store::event::AgentLaunchPayload {
                agent_id: agent_id.clone(),
                launch_id: Some(launch_id.clone()),
                system_prompt_digest: None,
                agent_name: "b1-answer".to_owned(),
                agent_name_explicit: false,
                launch: crate::agents::LaunchParams::default(),
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: Some(record.run_id.clone()),
                pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%1")),
                runtime_owner: None,
                worktree_path: None,
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();

    let mut reg =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    reg.launch_id = Some(launch_id.clone());
    reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    raised::raise(
        store.paths(),
        Entry {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: t0 + Duration::from_secs(1),
                basis_at: t0 + Duration::from_secs(1),
                opened_at: Some(t0 + Duration::from_secs(1)),
                raised_by: None,
                text: Some("Need input?".to_owned()),
                brief: None,
            },
        },
    )
    .unwrap();

    let def = crate::agents::definition_by_kind(kind.as_str()).unwrap();
    let clean_end = AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    assert!(
        settle_lifecycle(&store, &record.run_id, def, &clean_end, None, None)
            .unwrap()
            .is_none()
    );
    let parked = load(store.paths(), &record.run_id).unwrap();

    // Simulate `rimz answer`: dispatch a Human prompt first, then withdraw the ask.
    let agent_row = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|row| row.agent_id == agent_id)
        .cloned()
        .unwrap();
    let human_reply = MessageRecord::new(
        workspace.workspace_id.clone(),
        &agent_row,
        "Yes, proceed.".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Human);
    store
        .queue_message(&human_reply, &workspace.session_name)
        .unwrap();
    raised::withdraw(store.paths(), &kind, &agent_id, None).unwrap();

    // While the human answer message is in flight, strand check must NOT queue ANSWER_OWED.
    assert_eq!(
        settle_stranded_park(&store, &parked, None).unwrap(),
        ParkCheck::Live
    );
    assert!(
        crate::store::call::load(store.paths(), &launch_id)
            .unwrap()
            .unwrap()
            .asked
            .is_none(),
        "in-flight human answer must precede ANSWER_OWED"
    );
    assert_eq!(store.list_messages().unwrap().len(), 1);

    // If that prompt is canceled before opening a turn, strand check falls through to Answer
    // and queues ANSWER_OWED once.
    store
        .cancel_message(
            &human_reply.message_id,
            &workspace.session_name,
            "withdrawn before turn",
        )
        .unwrap();
    assert_eq!(
        settle_stranded_park(&store, &parked, None).unwrap(),
        ParkCheck::Live
    );
    let asked_id = crate::store::call::load(store.paths(), &launch_id)
        .unwrap()
        .unwrap()
        .asked
        .expect("canceling the in-flight prompt must let strand check queue ANSWER_OWED");
    let live = store.list_messages().unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].message_id, asked_id);
    assert_eq!(live[0].sender, MessageSender::System);
}

#[test]
fn stranded_ask_park_on_result_file_subagent_queues_reminder_before_completing() {
    use crate::WorkspaceResolver;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry};

    for result_present in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
        let paths =
            StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state")).unwrap();
        let runtime =
            RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        store.record_workspace(&workspace).unwrap();

        let kind = AgentKind::new_unchecked("claude");
        let agent_id = AgentSessionId::from(format!("child-a4-{result_present}"));
        let mut record = RunRecord::new(
            workspace.workspace_id.clone(),
            kind.clone(),
            PermissionMode::Auto,
            "write result".to_owned(),
            workspace.project_root.clone(),
        );
        record.status = RunStatus::Running;
        record.subagent = true;
        record.agent_id = Some(agent_id.clone());
        let result_path = dir.path().join(format!("result-{result_present}.md"));
        record.result_file = Some(result_path.clone());
        create(store.paths(), &record).unwrap();

        let mut reg =
            AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
        reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%2"));
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: kind.clone(),
                event_name: "SessionStart",
                observation: &reg,
                spawned_subagents: &[],
            })
            .unwrap();

        let t0 = Timestamp::now() - Duration::from_secs(10);
        raised::raise(
            store.paths(),
            Entry {
                kind: kind.clone(),
                agent_id: agent_id.clone(),
                value: RaisedAsk {
                    ask_id: AskId::new(),
                    state: RaisedAskState::Open,
                    raised_at: t0,
                    basis_at: t0,
                    opened_at: Some(t0),
                    raised_by: Some("user".to_owned()),
                    text: Some("Check this?".to_owned()),
                    brief: None,
                },
            },
        )
        .unwrap();

        let def = crate::agents::definition_by_kind(kind.as_str()).unwrap();
        let clean_end = AgentLifecycleObservation::new(
            Some(agent_id.clone()),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        );
        assert!(
            settle_lifecycle(&store, &record.run_id, def, &clean_end, None, None)
                .unwrap()
                .is_none()
        );
        let parked = load(store.paths(), &record.run_id).unwrap();
        let parked_at = parked.parked_at.expect("subagent parked on outside ask");
        assert!(parked.result_reminder.is_none());

        if result_present {
            std::fs::create_dir_all(result_path.parent().unwrap()).unwrap();
            std::fs::write(&result_path, "final result").unwrap();
        }
        raised::withdraw(store.paths(), &kind, &agent_id, None).unwrap();

        assert_eq!(
            settle_stranded_park(&store, &parked, None).unwrap(),
            ParkCheck::Stranded(parked_at)
        );
        if result_present {
            assert_eq!(
                settle_stranded_park(&store, &parked, Some(parked_at)).unwrap(),
                ParkCheck::Settled
            );
            let done = load(store.paths(), &record.run_id).unwrap();
            assert_eq!(done.status, RunStatus::Completed);
            assert!(done.result_reminder.is_none());
            assert!(store.list_messages().unwrap().is_empty());
        } else {
            assert_eq!(
                settle_stranded_park(&store, &parked, Some(parked_at)).unwrap(),
                ParkCheck::Live,
                "result-file subagent with no result must hold for one reminder before completing"
            );
            let reminded = load(store.paths(), &record.run_id).unwrap();
            assert_eq!(reminded.status, RunStatus::Running);
            let reminder = reminded
                .result_reminder
                .as_ref()
                .expect("result reminder must be armed");
            assert!(!reminder.spent);
            let messages = store.list_messages().unwrap();
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].message_id, reminder.message_id);

            // While the reminder is live, strand checks stay Live.
            assert_eq!(
                settle_stranded_park(&store, &reminded, reminded.parked_at).unwrap(),
                ParkCheck::Live
            );
            // Once the reminder is withdrawn without a turn, the next two strand checks settle
            // Completed without queueing a second reminder.
            store
                .cancel_message(
                    &reminder.message_id,
                    &workspace.session_name,
                    "reminder dropped",
                )
                .unwrap();
            let reminded_at = reminded.parked_at.expect("still parked on reminder");
            assert_eq!(
                settle_stranded_park(&store, &reminded, None).unwrap(),
                ParkCheck::Stranded(reminded_at)
            );
            assert_eq!(
                settle_stranded_park(&store, &reminded, Some(reminded_at)).unwrap(),
                ParkCheck::Settled
            );
            let done = load(store.paths(), &record.run_id).unwrap();
            assert_eq!(done.status, RunStatus::Completed);
            assert!(
                store.list_messages().unwrap().is_empty(),
                "canceled reminder must not queue a second reminder"
            );
        }
    }
}

#[test]
fn ask_park_keeps_run_deadline_across_unpark_and_emits_ask_strand_verdict() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::message::{DeliveryGate, MessageRecord, MessageSender};
    use crate::store::raised::{self, Entry};

    let build_subagent = |name: &str| {
        let (dir, paths, mut record) = setup();
        let runtime =
            RuntimePaths::under(record.workspace_id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        let agent_id = AgentSessionId::from(name);
        let kind = record.kind.clone();
        let now = Timestamp::now();
        let deadline = now + Duration::from_secs(120);
        let notice = now + Duration::from_secs(60);
        record.status = RunStatus::Running;
        record.subagent = true;
        record.agent_id = Some(agent_id.clone());
        record.timeout = Some(Duration::from_secs(600));
        record.deadline_at = Some(deadline);
        record.deadline_notice_at = Some(notice);
        create(store.paths(), &record).unwrap();

        let mut reg =
            AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
        reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: "b2-run",
                agent_kind: kind.clone(),
                event_name: "SessionStart",
                observation: &reg,
                spawned_subagents: &[],
            })
            .unwrap();
        (dir, store, record, agent_id, deadline, notice)
    };

    // Case 1: Ask park keeps original deadline_at and deadline_notice_at on unpark.
    let (_dir_ask, store_ask, rec_ask, agent_ask, orig_deadline_ask, orig_notice_ask) =
        build_subagent("b2-ask");
    let t0 = Timestamp::now() - Duration::from_secs(5);
    raised::raise(
        store_ask.paths(),
        Entry {
            kind: rec_ask.kind.clone(),
            agent_id: agent_ask.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: t0,
                basis_at: t0,
                opened_at: Some(t0),
                raised_by: Some("user".to_owned()),
                text: Some("Proceed?".to_owned()),
                brief: None,
            },
        },
    )
    .unwrap();
    let def = crate::agents::definition_by_kind(rec_ask.kind.as_str()).unwrap();
    let clean_end = |id: &AgentSessionId| {
        AgentLifecycleObservation::new(
            Some(id.clone()),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        )
    };
    let turn_start = |id: &AgentSessionId| {
        AgentLifecycleObservation::new(
            Some(id.clone()),
            LifecycleSignal::TurnStarted { turn_id: None },
        )
    };
    assert!(
        settle_lifecycle(
            &store_ask,
            &rec_ask.run_id,
            def,
            &clean_end(&agent_ask),
            None,
            None
        )
        .unwrap()
        .is_none()
    );
    assert!(
        settle_lifecycle(
            &store_ask,
            &rec_ask.run_id,
            def,
            &turn_start(&agent_ask),
            None,
            None
        )
        .unwrap()
        .is_none()
    );
    let after_ask_unpark = load(store_ask.paths(), &rec_ask.run_id).unwrap();
    assert_eq!(
        after_ask_unpark.deadline_at,
        Some(orig_deadline_ask),
        "ask park must keep the original run deadline on unpark"
    );
    assert_eq!(
        after_ask_unpark.deadline_notice_at,
        Some(orig_notice_ask),
        "ask park must keep deadline_notice_at on unpark"
    );

    // Case 2: Message park still rearms deadline_at and clears deadline_notice_at on unpark.
    let (_dir_msg, store_msg, rec_msg, agent_msg, orig_deadline_msg, _) = build_subagent("b2-msg");
    let row = store_msg
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|row| row.agent_id == agent_msg)
        .cloned()
        .unwrap();
    let prompt = MessageRecord::new(
        rec_msg.workspace_id.clone(),
        &row,
        "follow up".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Human);
    store_msg.queue_message(&prompt, "b2-run").unwrap();
    assert!(
        settle_lifecycle(
            &store_msg,
            &rec_msg.run_id,
            def,
            &clean_end(&agent_msg),
            None,
            None
        )
        .unwrap()
        .is_none()
    );
    assert!(
        settle_lifecycle(
            &store_msg,
            &rec_msg.run_id,
            def,
            &turn_start(&agent_msg),
            None,
            None
        )
        .unwrap()
        .is_none()
    );
    let after_msg_unpark = load(store_msg.paths(), &rec_msg.run_id).unwrap();
    assert!(
        after_msg_unpark
            .deadline_at
            .is_some_and(|rearmed| rearmed > orig_deadline_msg),
        "message park must still rearm the deadline: {:?}",
        after_msg_unpark.deadline_at
    );
    assert_eq!(after_msg_unpark.deadline_notice_at, None);

    // Case 3: Stranded ask park emits `parked_on: "ask"` in its StrandVerdict diagnostic.
    let (_dir_diag, store_diag, rec_diag, agent_diag, _, _) = build_subagent("b2-diag");
    raised::raise(
        store_diag.paths(),
        Entry {
            kind: rec_diag.kind.clone(),
            agent_id: agent_diag.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: t0,
                basis_at: t0,
                opened_at: Some(t0),
                raised_by: Some("user".to_owned()),
                text: Some("Check?".to_owned()),
                brief: None,
            },
        },
    )
    .unwrap();
    assert!(
        settle_lifecycle(
            &store_diag,
            &rec_diag.run_id,
            def,
            &clean_end(&agent_diag),
            None,
            None
        )
        .unwrap()
        .is_none()
    );
    let parked = load(store_diag.paths(), &rec_diag.run_id).unwrap();
    let parked_at = parked.parked_at.expect("parked on ask");
    raised::withdraw(store_diag.paths(), &rec_diag.kind, &agent_diag, None).unwrap();
    assert_eq!(
        settle_stranded_park_with_clock(&store_diag, &parked, None, || 42_000).unwrap(),
        ParkCheck::Stranded(parked_at)
    );
    assert_eq!(
        settle_stranded_park_with_clock(&store_diag, &parked, Some(parked_at), || 42_000).unwrap(),
        ParkCheck::Settled
    );
    let diag_path = crate::diag::DiagSink::under(
        store_diag.paths().root.clone(),
        store_diag.paths().workspace_id.clone(),
        "",
        None,
    )
    .log_path()
    .unwrap();
    let diag_lines: Vec<serde_json::Value> = std::fs::read_to_string(diag_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(diag_lines.len(), 1, "{diag_lines:?}");
    assert_eq!(diag_lines[0]["event"]["parked_on"], "ask");
}

#[test]
fn agent_context_pct_uses_context_fill_for_tokens_and_windowless_percentage() {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure};

    let t = Timestamp::from_second(1_000).unwrap();
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));

    let mut token_record = RunRecord::new(
        workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "go".to_owned(),
        Path::new("/tmp/rimz-run").to_path_buf(),
    );
    token_record.status = RunStatus::Running;
    token_record.agent_id = Some(AgentSessionId::from("s-tok"));
    let mut token_only = AgentState::stub("codex", "s-tok", AgentStatus::Running);
    let mut ctx = crate::agents::AgentContext::new("codex", t);
    let mut tokens = crate::agents::AgentTokenUsage::from_reading(ContextReading::from_call(
        CallSplit::new(Some(19_900), None, None, None).unwrap(),
        t,
    ));
    tokens.context_window_size = Some(100_000);
    ctx.tokens = Some(tokens);
    token_only.attach_context(Some(ctx));
    let snapshot = SidebarSnapshot::build_with_agents(workspace_id.clone(), vec![token_only], t);
    assert_eq!(
        live_status(&token_record, &snapshot).unwrap().context_pct,
        Some(19)
    );

    let mut pct_record = RunRecord::new(
        workspace_id.clone(),
        AgentKind::new_unchecked("grok"),
        PermissionMode::Auto,
        "go".to_owned(),
        Path::new("/tmp/rimz-run").to_path_buf(),
    );
    pct_record.status = RunStatus::Running;
    pct_record.agent_id = Some(AgentSessionId::from("s-pct"));
    let mut windowless_pct = AgentState::stub("grok", "s-pct", AgentStatus::Running);
    let mut ctx = crate::agents::AgentContext::new("grok", t);
    ctx.tokens = Some(crate::agents::AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent(42.9).unwrap(),
            OccupancyMeasure::ProviderFigure,
            t,
        ),
    ));
    windowless_pct.attach_context(Some(ctx));
    let snapshot = SidebarSnapshot::build_with_agents(workspace_id, vec![windowless_pct], t);
    assert_eq!(
        live_status(&pct_record, &snapshot).unwrap().context_pct,
        Some(42)
    );
}
