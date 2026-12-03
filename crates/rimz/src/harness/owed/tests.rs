use super::*;
use crate::agents::{AgentLifecycleObservation, LifecycleSignal, PermissionMode};
use crate::store::message::{
    DeliveryGate, HarnessNotice, MessageRecord, MessageSender, MessageStatus,
};
use crate::store::run::{ReportTo, RunRecord, RunStatus};
use crate::store::writer::AgentLifecycleIntent;
use crate::{RuntimePaths, StatePaths, WorkspaceId};

fn fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let state = StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = RuntimePaths::under(id, &dir.path().join("runtime")).unwrap();
    let store = Store::open(state, runtime).unwrap();
    (dir, store)
}

fn register(store: &Store, name: &str, parent: Option<&str>) {
    let mut observation =
        AgentLifecycleObservation::new(Some(name.into()), LifecycleSignal::Registered);
    observation.agent_name = Some(name.to_owned());
    observation.pane_id = Some(
        crate::ids::PaneId::parse(match name {
            "parent" => "tmux:%1",
            "child" => "tmux:%2",
            "other" => "tmux:%3",
            _ => unreachable!("fixture names have distinct panes"),
        })
        .unwrap(),
    );
    if let Some(parent) = parent {
        observation.launch.parent_agent_id = Some(parent.into());
        observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("codex"));
        observation.launch.launch_depth = Some(1);
    }
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "owed-test",
            agent_kind: AgentKind::new_unchecked("codex"),
            event_name: "test",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
}

#[test]
fn owed_read_skips_audit_fallback_for_deliberate_snapshot_exclusions() {
    use crate::agents::SessionOrigin;
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use crate::store::event::EventEnvelope;
    use jiff::Timestamp;
    use std::time::Duration;

    let kind = AgentKind::new_unchecked("codex");
    let mut actual = Vec::new();
    for (case, queue_wake) in [
        ("open_hidden_with_wake", true),
        ("open_hidden_no_wake", false),
        ("no_row", false),
        ("visible_with_wake", true),
        ("visible_no_wake", false),
        ("replaced", true),
        ("superseded", true),
        ("ghost", true),
    ] {
        let (_dir, store) = fixture();
        let id = AgentSessionId::from("parent");
        let now = Timestamp::now();
        let session = |name: &str, at: Timestamp| {
            let mut observation =
                AgentLifecycleObservation::new(Some(name.into()), LifecycleSignal::Registered);
            observation.agent_name = Some(name.to_owned());
            observation.origin = Some(SessionOrigin::Fresh);
            observation.pane_id = Some(crate::ids::PaneId::parse("tmux:%1").unwrap());
            let mut event = EventEnvelope::agent_lifecycle(
                store.paths().workspace_id.clone(),
                "owed-test",
                kind.as_str(),
                "SessionStart",
                &observation,
            );
            event.timestamp = at;
            // Keep the durable row open: this test exercises the snapshot reap only.
            crate::store::event_log::append(&store.paths().events_log, &event).unwrap();
        };
        match case {
            "open_hidden_with_wake"
            | "open_hidden_no_wake"
            | "visible_with_wake"
            | "visible_no_wake" => {
                register(&store, id.as_str(), None);
                if case.starts_with("open_hidden") {
                    let mut observation = AgentLifecycleObservation::new(
                        Some(id.clone()),
                        LifecycleSignal::TurnStarted { turn_id: None },
                    );
                    observation.runtime_owner = Some(RuntimeOwner::new(
                        RuntimeOwnerKind::Agent,
                        id.as_str(),
                        u32::MAX,
                        None,
                    ));
                    store
                        .append_agent_lifecycle(AgentLifecycleIntent {
                            session_name: "owed-test",
                            agent_kind: kind.clone(),
                            event_name: "test",
                            observation: &observation,
                            spawned_subagents: &[],
                        })
                        .unwrap();
                }
            }
            "superseded" => {
                session(id.as_str(), now - Duration::from_secs(2));
                session("successor", now);
            }
            "ghost" => session(id.as_str(), now - Duration::from_secs(4 * 60 * 60)),
            "replaced" => {
                for (agent_id, epoch, pane_id) in [
                    (id.as_str(), 0, "tmux:%1"),
                    ("launch_replacement", 1, "tmux:%2"),
                ] {
                    store.append_event(&EventEnvelope::new(
                        store.paths().workspace_id.clone(), "owed-test", kind.as_str(),
                        "agent", "agent.launched", serde_json::json!({
                            "agent_id": agent_id, "launch_id": "launch_original",
                            "agent_name": "parent", "epoch": epoch, "state": "bound", "pane_id": pane_id
                        }),
                    )).unwrap();
                }
            }
            "no_row" => {}
            _ => unreachable!("all fixture cases are listed"),
        }
        if case != "no_row" {
            let row = store
                .audit_rows()
                .unwrap()
                .find(&kind, &id)
                .cloned()
                .expect("{case} must still have an open durable row");
            assert!(
                row.ended_at.is_none(),
                "{case} must still have an open durable row"
            );
            if queue_wake {
                let wake = MessageRecord::new(
                    store.paths().workspace_id.clone(),
                    &row,
                    "shell finished".to_owned(),
                    DeliveryGate::Any,
                )
                .with_sender(MessageSender::Harness {
                    notice: HarnessNotice::Wait,
                });
                store.queue_message(&wake, "owed-test").unwrap();
            }
        }
        assert_eq!(
            find_agent(&store.snapshot_cached().unwrap().agents, &kind, &id).is_some(),
            case.starts_with("visible"),
            "{case}"
        );
        actual.push((
            case,
            read_owed_wake(&store, &kind, &id, |_, _, _| ()).unwrap(),
        ));
    }
    assert_eq!(
        actual,
        [
            (
                "open_hidden_with_wake",
                OwedReading::Owed(OwedWake::WakeInFlight)
            ),
            ("open_hidden_no_wake", OwedReading::None(())),
            ("no_row", OwedReading::None(())),
            (
                "visible_with_wake",
                OwedReading::Owed(OwedWake::WakeInFlight)
            ),
            ("visible_no_wake", OwedReading::None(())),
            ("replaced", OwedReading::None(())),
            ("superseded", OwedReading::None(())),
            ("ghost", OwedReading::None(())),
        ]
    );
}

#[test]
fn compaction_continue_keeps_only_its_live_card_owed_until_it_settles_or_clears() {
    use crate::store::message::SoftCompactStep;

    let turn_end = |errored| LifecycleSignal::TurnEnded {
        errored,
        parked_on_background: false,
        turn_id: None,
    };
    for (queued, terminal, after, expected) in [
        (false, false, None, None),
        (true, false, None, Some("soft compaction")),
        (true, true, None, None),
        (true, false, Some(turn_end(false)), Some("soft compaction")),
        (true, false, Some(turn_end(true)), Some("soft compaction")),
        (
            true,
            false,
            Some(LifecycleSignal::TurnInterrupted { turn_id: None }),
            None,
        ),
        (true, false, Some(LifecycleSignal::Ended), None),
    ] {
        let (_dir, store) = fixture();
        register(&store, "parent", None);
        register(&store, "other", None);
        let kind = AgentKind::new_unchecked("codex");
        let lifecycle = |signal| {
            let observation = AgentLifecycleObservation::new(Some("parent".into()), signal);
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "owed-test",
                    agent_kind: kind.clone(),
                    event_name: "test",
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        };
        lifecycle(LifecycleSignal::TurnStarted { turn_id: None });
        let agent = store
            .agent_with_context(&kind, &"parent".into(), crate::RuntimeScope::Runtime)
            .unwrap()
            .unwrap();
        let mut reminder = MessageRecord::new(
            store.paths().workspace_id.clone(),
            &agent,
            "compact yourself".into(),
            DeliveryGate::Any,
        );
        reminder.soft_compact = Some(SoftCompactStep::WrapUp);
        reminder.status = MessageStatus::Sent;
        store.queue_message(&reminder, "owed-test").unwrap();
        if queued {
            let mut continuation = MessageRecord::new(
                store.paths().workspace_id.clone(),
                &agent,
                "continue".into(),
                DeliveryGate::Done,
            );
            continuation.soft_compact = Some(SoftCompactStep::Continue);
            continuation.sender = crate::store::message::MessageSender::System;
            store.queue_message(&continuation, "owed-test").unwrap();
            if terminal {
                store
                    .cancel_message(&continuation.message_id, "owed-test", "test settled")
                    .unwrap();
            }
        }
        let label = format!("queued={queued}, terminal={terminal}, after={after:?}");
        let owed = store
            .audit_rows()
            .unwrap()
            .find(&kind, &agent.agent_id)
            .and_then(|agent| agent.soft_compact.clone())
            .is_some_and(|mark| mark.continue_owed.is_some());
        assert_eq!(owed, queued && !terminal, "{label}");
        if let Some(signal) = after {
            lifecycle(signal);
        }
        assert_eq!(
            owed_wake(&store, &kind, &agent.agent_id)
                .unwrap()
                .map(OwedWake::as_str),
            expected,
            "{label}"
        );
        assert_eq!(owed_wake(&store, &kind, &"other".into()).unwrap(), None);
    }
}

#[test]
fn owed_team_is_scoped_to_its_launcher_and_skips_done_boards() {
    for (own, status, done, detached, expected) in [
        (true, RunStatus::Running, false, false, Some(OwedWake::Team)),
        (true, RunStatus::Completed, false, false, None),
        (false, RunStatus::Running, false, false, None),
        (true, RunStatus::Running, true, false, None),
        (true, RunStatus::Running, false, true, None),
    ] {
        let (dir, store) = fixture();
        register(&store, "parent", None);
        let kind = AgentKind::new_unchecked("codex");
        let mut observation =
            AgentLifecycleObservation::new(Some("leader".into()), LifecycleSignal::Registered);
        observation.agent_name = Some("leader".into());
        observation.launch.team = Some("forge".into());
        observation.launch.launched_by = Some(Box::new(crate::agents::LaunchedBy {
            kind: kind.clone(),
            agent_id: if own { "parent" } else { "someone-else" }.into(),
        }));
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "owed-test",
                agent_kind: kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
        let mut record = RunRecord::new(
            store.paths().workspace_id.clone(),
            kind.clone(),
            PermissionMode::Auto,
            "work".into(),
            dir.path().into(),
        );
        record.status = status;
        if detached {
            record.report_to = ReportTo::Nobody;
        }
        record.team = Some(crate::store::run::TeamRun {
            launch_id: "leader".into(),
            instance: "forge#external".parse().unwrap(),
        });
        super::super::run::create(store.paths(), &record).unwrap();
        if done {
            std::fs::create_dir_all(dir.path().join(".rimz/team")).unwrap();
            std::fs::write(dir.path().join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
        }
        assert_eq!(OwedWake::Team.as_str(), "team");
        assert_eq!(
            owed_wake(&store, &kind, &"parent".into()).unwrap(),
            expected
        );
    }
}

#[test]
fn a_run_the_agent_started_holds_it_until_its_report_is_sent() {
    use crate::store::workflow_run::{Ended, Ending, Record, Starter};

    for (launch, ended, report, detach, expected) in [
        ("parent", false, true, false, Some(OwedWake::Workflow)),
        ("parent", true, true, false, Some(OwedWake::Workflow)),
        ("parent", true, false, false, None),
        ("parent", false, false, true, None),
        ("other", false, true, false, None),
    ] {
        let (_dir, store) = fixture();
        register(&store, "parent", None);
        register(&store, "other", None);
        let id = crate::ids::WorkflowRunId::new();
        let run = Record {
            starter: Starter::Agent {
                kind: AgentKind::new_unchecked("codex"),
                launch: launch.into(),
                detach,
            },
            depth: 1,
            report,
            ended: ended.then(|| Ended {
                ending: Ending::Done {
                    result: serde_json::Value::Null,
                },
                at: jiff::Timestamp::UNIX_EPOCH,
                open: Vec::new(),
            }),
            ..Record::sample(id.clone(), std::path::Path::new("/project"))
        };
        let paths = store.paths().workflow_run(&id);
        std::fs::create_dir_all(&paths.home).unwrap();
        std::fs::write(&paths.record, serde_json::to_vec(&run).unwrap()).unwrap();
        assert_eq!(
            owed_wake(&store, &AgentKind::new_unchecked("codex"), &"parent".into()).unwrap(),
            expected,
            "{launch} ended={ended} report={report}"
        );
    }
    assert_eq!(OwedWake::Workflow.as_str(), "workflow run");
}

#[test]
fn owed_messages_hold_only_their_card_until_terminal() {
    use crate::store::message::MessageBody;

    let peer = MessageSender::Agent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: Some("peer".into()),
        name: Some("peer".to_owned()),
        profile: None,
        role: None,
        channel: None,
    };
    let senders = [
        HarnessNotice::Wait,
        HarnessNotice::Signal,
        HarnessNotice::SubagentReport,
        HarnessNotice::TeamReport,
        HarnessNotice::WorkflowReport,
        HarnessNotice::Stage,
        HarnessNotice::Deadline,
        HarnessNotice::SubagentRestarted,
        HarnessNotice::SubagentStalled,
        HarnessNotice::MessageUndelivered,
        HarnessNotice::MessageQueued,
    ]
    .map(|notice| (MessageSender::Harness { notice }, MessageBody::Prompt))
    .into_iter()
    .chain([
        (MessageSender::Human, MessageBody::Prompt),
        (peer.clone(), MessageBody::Prompt),
        (MessageSender::Human, MessageBody::Command),
        (peer, MessageBody::Command),
        (MessageSender::System, MessageBody::Prompt),
    ]);
    for (sender, body) in senders {
        for status in [
            MessageStatus::Queued,
            MessageStatus::Claimed,
            MessageStatus::Sent,
            MessageStatus::Delivered,
            MessageStatus::TimedOut,
        ] {
            let (_dir, store) = fixture();
            register(&store, "parent", None);
            register(&store, "other", None);
            let agent = store
                .snapshot_cached()
                .unwrap()
                .agents
                .iter()
                .find(|agent| agent.agent_id.as_str() == "parent")
                .cloned()
                .unwrap();
            let mut message = MessageRecord::new(
                store.paths().workspace_id.clone(),
                &agent,
                "wake".to_owned(),
                DeliveryGate::Done,
            )
            .with_sender(sender.clone());
            message.body = body;
            message.status = status;
            store.queue_message(&message, "owed-test").unwrap();
            let expected = match &sender {
                _ if status.is_terminal() => None,
                MessageSender::Harness {
                    notice:
                        HarnessNotice::Wait
                        | HarnessNotice::Signal
                        | HarnessNotice::SubagentReport
                        | HarnessNotice::TeamReport
                        | HarnessNotice::WorkflowReport,
                } => Some(OwedWake::WakeInFlight),
                MessageSender::Human | MessageSender::Agent { .. }
                    if body == MessageBody::Prompt =>
                {
                    Some(OwedWake::Message)
                }
                _ => None,
            };
            assert_eq!(
                owed_wake(&store, &agent.kind, &agent.agent_id).unwrap(),
                expected,
                "{sender:?} {body:?} {status:?}"
            );
            for id in ["other", "missing"] {
                assert_eq!(owed_wake(&store, &agent.kind, &id.into()).unwrap(), None);
            }
            assert_eq!(
                owed_wake(&store, &AgentKind::new_unchecked("claude"), &agent.agent_id).unwrap(),
                None
            );
        }
    }
}

#[test]
fn overdue_sent_wake_is_not_owed_without_reconciliation() {
    let (_dir, store) = fixture();
    register(&store, "parent", None);
    let agent = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "parent")
        .cloned()
        .unwrap();
    let now = jiff::Timestamp::now();
    let mut message = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &agent,
        "wake".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Wait,
    });
    message.status = MessageStatus::Sent;
    let overdue = now - message.body.delivery_window() - std::time::Duration::from_secs(60);
    for (sent_at, retry_after, compacting, expected) in [
        (overdue, None, false, None),
        (now, None, false, Some(OwedWake::WakeInFlight)),
        (
            overdue,
            Some(now + message.body.delivery_window()),
            false,
            Some(OwedWake::WakeInFlight),
        ),
        (overdue, None, true, Some(OwedWake::WakeInFlight)),
    ] {
        if compacting {
            let observation = AgentLifecycleObservation::new(
                Some(agent.agent_id.clone()),
                LifecycleSignal::Compacting,
            );
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "owed-test",
                    agent_kind: agent.kind.clone(),
                    event_name: "PreCompact",
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        }
        message.updated_at = sent_at;
        message.last_sent_at = Some(sent_at);
        message.retry_after = retry_after;
        store.queue_message(&message, "owed-test").unwrap();
        assert_eq!(
            owed_wake(&store, &agent.kind, &agent.agent_id).unwrap(),
            expected
        );
    }
}

#[test]
fn overdue_sent_prompt_is_not_owed_without_reconciliation() {
    let (_dir, store) = fixture();
    register(&store, "parent", None);
    let agent = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "parent")
        .cloned()
        .unwrap();
    let now = jiff::Timestamp::now();
    let mut message = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &agent,
        "rebase first".to_owned(),
        DeliveryGate::Done,
    );
    message.status = MessageStatus::Sent;
    let overdue = now - message.body.delivery_window() - std::time::Duration::from_secs(60);
    for (sent_at, expected) in [(overdue, None), (now, Some(OwedWake::Message))] {
        message.updated_at = sent_at;
        message.last_sent_at = Some(sent_at);
        store.queue_message(&message, "owed-test").unwrap();
        assert_eq!(
            owed_wake(&store, &agent.kind, &agent.agent_id).unwrap(),
            expected
        );
    }
}

#[test]
fn owed_fleet_includes_ended_unreported_children() {
    for ((status, joined, reported, report_to, expected), held) in [
        (
            RunStatus::Running,
            false,
            false,
            ReportTo::Launcher,
            Some(OwedWake::Subagents),
        ),
        (
            RunStatus::Completed,
            false,
            false,
            ReportTo::Launcher,
            Some(OwedWake::Subagents),
        ),
        (RunStatus::Completed, true, false, ReportTo::Launcher, None),
        (RunStatus::Completed, false, true, ReportTo::Launcher, None),
        (RunStatus::Running, false, false, ReportTo::Nobody, None),
        (RunStatus::Completed, false, false, ReportTo::Nobody, None),
    ]
    .into_iter()
    .map(|row| (row, false))
    .chain([(
        (
            RunStatus::Running,
            false,
            false,
            ReportTo::Launcher,
            Some(OwedWake::Subagents),
        ),
        true,
    )]) {
        let (dir, store) = fixture();
        register(&store, "parent", None);
        register(&store, "child", Some("parent"));
        let kind = AgentKind::new_unchecked("codex");
        let mut run = RunRecord::new(
            store.paths().workspace_id.clone(),
            kind.clone(),
            PermissionMode::Auto,
            "work".to_owned(),
            dir.path().to_owned(),
        );
        run.agent_id = Some("child".into());
        run.status = status;
        run.report_to = report_to;
        run.joined_at = joined.then_some(jiff::Timestamp::now());
        run.report_message_id = reported.then(crate::MessageId::new);
        let at = jiff::Timestamp::now();
        run.limit_hold = held.then_some(crate::store::run::LimitHold {
            activity: at,
            since: at,
            until: at,
        });
        super::super::run::create(store.paths(), &run).unwrap();
        if status.is_terminal() {
            let observation =
                AgentLifecycleObservation::new(Some("child".into()), LifecycleSignal::Ended);
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "owed-test",
                    agent_kind: kind.clone(),
                    event_name: "test",
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        }
        assert_eq!(
            owed_wake(&store, &kind, &"parent".into()).unwrap(),
            expected,
            "{status:?} joined={joined} reported={reported} {report_to:?} held={held}"
        );
    }
}

#[test]
fn owed_wake_survives_missing_runtime_row_for_every_row_gated_term() {
    use crate::agents::{AgentContext, TurnSettle, TurnSettleOutcome};
    use crate::store::call::CallRecord;
    use crate::store::message::SoftCompactStep;

    let setup_hidden = || {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
        let state = StatePaths::for_project_root(dir.path()).unwrap();
        let runtime = RuntimePaths::for_state(&state).unwrap();
        let store = Store::open(state, runtime).unwrap();
        store.record_workspace(&workspace).unwrap();
        let kind = AgentKind::new_unchecked("antigravity");
        let launch_id = AgentSessionId::from("launch_hidden");
        let session_id = AgentSessionId::from("hidden-session");
        let pane = crate::ids::PaneId::parse("tmux:%1").unwrap();
        let identity = crate::store::writer::AgentLaunchIdentity {
            kind: kind.clone(),
            agent_id: launch_id.clone(),
            launch_id: None,
            name: "hidden".to_owned(),
            name_explicit: false,
            launch: crate::agents::LaunchParams::default(),
            run_id: None,
            prompt: None,
        };
        store
            .bind_agent_launch(&identity, "owed-test", dir.path(), &pane, None)
            .unwrap();
        let mut observation =
            AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Registered);
        observation.agent_name = Some("hidden".to_owned());
        observation.launch_id = Some(launch_id.clone());
        observation.pane_id = Some(pane.clone());
        observation.runtime_owner = Some(crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            session_id.as_str(),
            u32::MAX,
            None,
        ));
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "owed-test",
                agent_kind: kind.clone(),
                event_name: "SessionStart",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
        assert!(
            find_agent(
                &store.snapshot_cached().unwrap().agents,
                kind.as_str(),
                &session_id,
            )
            .is_none(),
            "precondition: dead owner hides row from runtime snapshot"
        );
        let row = store
            .audit_rows()
            .unwrap()
            .find(kind.as_str(), &session_id)
            .cloned()
            .expect("precondition: audit rows retain the hidden session");
        (dir, store, kind, launch_id, session_id, pane, row)
    };

    let seed_wait = |dir: &tempfile::TempDir,
                     store: &Store,
                     target_kind: &AgentKind,
                     target_session: AgentSessionId| {
        crate::harness::schedule::instances::seed(
            store.paths(),
            "shell-wait",
            &crate::config::TaskEntry {
                watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
                root: dir.path().to_owned(),
                wait: Some(crate::config::TaskTarget {
                    kind: target_kind.clone(),
                    session: target_session,
                    handle: "@hidden".into(),
                }),
                ..crate::config::TaskEntry::default()
            },
        );
    };

    let resume_hidden = |store: &Store,
                         kind: &AgentKind,
                         session_id: &AgentSessionId,
                         pane: &crate::ids::PaneId,
                         next_launch: &AgentSessionId,
                         prior_launch: &AgentSessionId| {
        store
            .attach_agent_pane(
                kind,
                session_id,
                Some(next_launch),
                &crate::ids::LoginName::default(),
                "owed-test",
                pane,
                crate::pane::RuntimeOwner::new(
                    crate::pane::RuntimeOwnerKind::Agent,
                    session_id.as_str(),
                    u32::MAX,
                    None,
                ),
                None,
                None,
                None,
            )
            .unwrap();
        assert!(
            find_agent(
                &store.snapshot_cached().unwrap().agents,
                kind.as_str(),
                session_id,
            )
            .is_none(),
            "precondition: resumed dead owner stays hidden from runtime snapshot"
        );
        let resumed = store
            .audit_rows()
            .unwrap()
            .find(kind.as_str(), session_id)
            .cloned()
            .expect("precondition: audit rows retain resumed session");
        assert_eq!(resumed.launch_id.as_ref(), Some(next_launch));
        assert_eq!(resumed.prior_launch_ids, vec![prior_launch.clone()]);
    };

    let mut actual: Vec<(&'static str, Option<OwedWake>)> = Vec::new();
    let mut expected: Vec<(&'static str, Option<OwedWake>)> = Vec::new();
    let mut record = |name: &'static str, want: Option<OwedWake>, got: Option<OwedWake>| {
        expected.push((name, want));
        actual.push((name, got));
    };

    // No debt on the hidden row, and no debt when neither source has a row.
    {
        let (_dir, store, kind, _, session_id, _, _) = setup_hidden();
        record(
            "no_debt",
            None,
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }
    {
        let (_dir, store, kind, _, _, _, _) = setup_hidden();
        record(
            "never_registered",
            None,
            owed_wake(&store, &kind, &"never-registered".into()).unwrap(),
        );
    }

    // Queued and claimed harness Wait notices.
    for (name, status) in [
        ("queued_wait_notice", MessageStatus::Queued),
        ("claimed_wait_notice", MessageStatus::Claimed),
    ] {
        let (_dir, store, kind, _, session_id, _, row) = setup_hidden();
        let mut wake = MessageRecord::new(
            store.paths().workspace_id.clone(),
            &row,
            "shell finished".to_owned(),
            DeliveryGate::Any,
        )
        .with_sender(MessageSender::Harness {
            notice: HarnessNotice::Wait,
        });
        wake.status = status;
        store.queue_message(&wake, "owed-test").unwrap();
        record(
            name,
            Some(OwedWake::WakeInFlight),
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }

    // Armed one-shot waits in the loop catalog: current launch id, legacy session id,
    // prior launch id after resume, plus neighbouring negative cases.
    {
        let (dir, store, kind, launch_id, session_id, _, _) = setup_hidden();
        seed_wait(&dir, &store, &kind, launch_id);
        record(
            "armed_wait_launch_target",
            Some(OwedWake::Wait),
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }
    {
        let (dir, store, kind, _, session_id, _, _) = setup_hidden();
        seed_wait(&dir, &store, &kind, session_id.clone());
        record(
            "armed_wait_session_target",
            Some(OwedWake::Wait),
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }
    for (name, target_kind, target_launch, want) in [
        (
            "armed_wait_prior_launch_target",
            "antigravity",
            "launch_hidden",
            Some(OwedWake::Wait),
        ),
        (
            "armed_wait_unrelated_launch_target",
            "antigravity",
            "launch_unrelated",
            None,
        ),
    ] {
        let (dir, store, kind, launch_id, session_id, pane, _) = setup_hidden();
        let next_launch = AgentSessionId::from("launch_resumed");
        resume_hidden(&store, &kind, &session_id, &pane, &next_launch, &launch_id);
        seed_wait(
            &dir,
            &store,
            &AgentKind::new_unchecked(target_kind),
            AgentSessionId::from(target_launch),
        );
        record(name, want, owed_wake(&store, &kind, &session_id).unwrap());
    }

    // Raised ask owed while live on a hidden row (both Armed and Open).
    for (name, state) in [
        (
            "raised_ask_armed",
            crate::agents::state::RaisedAskState::Armed,
        ),
        (
            "raised_ask_open",
            crate::agents::state::RaisedAskState::Open,
        ),
    ] {
        let (_dir, store, kind, _, session_id, _, _) = setup_hidden();
        let now = jiff::Timestamp::now();
        crate::store::raised::raise(
            store.paths(),
            crate::store::raised::Entry {
                kind: kind.clone(),
                agent_id: session_id.clone(),
                value: crate::agents::state::RaisedAsk {
                    ask_id: crate::ids::AskId::new(),
                    state,
                    raised_at: now,
                    basis_at: now,
                    opened_at: (state == crate::agents::state::RaisedAskState::Open).then_some(now),
                    raised_by: None,
                    text: (state == crate::agents::state::RaisedAskState::Open)
                        .then(|| "Ship?".to_owned()),
                    brief: Some("Ship?".to_owned()),
                },
            },
        )
        .unwrap();
        record(
            name,
            Some(OwedWake::Ask),
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }

    // Call schema answer owed.
    {
        let (_dir, store, kind, launch_id, session_id, _, _) = setup_hidden();
        std::fs::create_dir_all(&store.paths().calls_dir).unwrap();
        let now = jiff::Timestamp::now();
        let call = CallRecord {
            launch_id,
            seats: Vec::new(),
            stay: false,
            schema: serde_json::json!({"type": "object", "required": ["verdict"]})
                .as_object()
                .cloned(),
            created_at: now,
            deadline: None,
            answer: None,
            asked: None,
            timed_out_at: None,
            rest_secs: None,
            rest_booked_at: None,
        };
        crate::store::call::create(store.paths(), &call).unwrap();
        record(
            "call_answer",
            Some(OwedWake::Answer),
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }

    // Conversation prompt owed.
    {
        let (_dir, store, kind, _, session_id, _, row) = setup_hidden();
        let prompt = MessageRecord::new(
            store.paths().workspace_id.clone(),
            &row,
            "continue work".to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::Human);
        store.queue_message(&prompt, "owed-test").unwrap();
        record(
            "conversation_prompt",
            Some(OwedWake::Message),
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }

    // Soft-compaction continue owed while unended and uninterrupted, cleared by an Interrupted
    // context sidecar on the fallback row.
    {
        let (_dir, store, kind, _, session_id, _, row) = setup_hidden();
        let mut continuation = MessageRecord::new(
            store.paths().workspace_id.clone(),
            &row,
            "continue".to_owned(),
            DeliveryGate::Done,
        );
        continuation.soft_compact = Some(SoftCompactStep::Continue);
        continuation.sender = MessageSender::System;
        store.queue_message(&continuation, "owed-test").unwrap();
        record(
            "soft_compact_continue",
            Some(OwedWake::SoftCompact),
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }
    {
        let (_dir, store, kind, _, session_id, _, row) = setup_hidden();
        let mut continuation = MessageRecord::new(
            store.paths().workspace_id.clone(),
            &row,
            "continue".to_owned(),
            DeliveryGate::Done,
        );
        continuation.soft_compact = Some(SoftCompactStep::Continue);
        continuation.sender = MessageSender::System;
        store.queue_message(&continuation, "owed-test").unwrap();
        let after = jiff::Timestamp::now() + std::time::Duration::from_secs(5);
        let mut context = AgentContext::new(kind.as_str(), after);
        context.settle = Some(TurnSettle::new(after, TurnSettleOutcome::Interrupted));
        crate::store::agent_context::write(
            store.runtime_paths(),
            kind.as_str(),
            session_id.as_str(),
            &context,
            None,
            false,
        )
        .unwrap();
        record(
            "soft_compact_interrupted_sidecar",
            None,
            owed_wake(&store, &kind, &session_id).unwrap(),
        );
    }

    assert_eq!(actual, expected);
}

#[test]
fn raised_ask_is_owed_before_answer_and_suppresses_answer_notice_until_closed() {
    use crate::agents::LaunchParams;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::harness::call::{CallSpec, queue_answer_notice};
    use crate::ids::AskId;
    use crate::store::call::Seat;
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use crate::store::raised::{self, Entry, HumanTurn};

    let (_dir, store) = fixture();
    let kind = AgentKind::new_unchecked("codex");
    let launch_id = AgentSessionId::from("launch-schema");
    let session_id = AgentSessionId::from("parent");
    store
        .append_event(&EventEnvelope::agent_launched(
            store.paths().workspace_id.clone(),
            "owed-test",
            &kind,
            AgentLaunchPayload {
                agent_id: session_id.clone(),
                launch_id: Some(launch_id.clone()),
                system_prompt_digest: None,
                agent_name: "parent".to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(crate::ids::PaneId::parse("tmux:%1").unwrap()),
                runtime_owner: None,
                worktree_path: None,
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let mut reg =
        AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Registered);
    reg.agent_name = Some("parent".to_owned());
    reg.launch_id = Some(launch_id.clone());
    reg.pane_id = Some(crate::ids::PaneId::parse("tmux:%1").unwrap());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "owed-test",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    let now = jiff::Timestamp::now();
    let call = CallSpec {
        stay: crate::harness::block::Stay::TurnEnd,
        schema: serde_json::json!({"type": "object", "required": ["verdict"]})
            .as_object()
            .cloned(),
        timeout: None,
    };
    call.publish(
        store.paths(),
        vec![Seat {
            kind: kind.clone(),
            launch_id: launch_id.clone(),
        }],
        now,
    )
    .unwrap();

    let mut run = RunRecord::new(
        store.paths().workspace_id.clone(),
        kind.clone(),
        PermissionMode::Auto,
        "work".to_owned(),
        _dir.path().to_path_buf(),
    );
    run.status = RunStatus::Running;
    run.agent_id = Some(session_id.clone());
    run.launch_id = Some(launch_id.clone());
    run.parked_at = Some(now);
    run.parked_on = Some(ParkCause::Message);
    super::super::run::create(store.paths(), &run).unwrap();

    assert_eq!(OwedWake::Ask.as_str(), "raised ask");
    assert_eq!(OwedWake::Ask.park_cause(), ParkCause::Message);
    assert_eq!(
        owed_wake(&store, &kind, &session_id).unwrap(),
        Some(OwedWake::Answer),
        "schema call without ask owes Answer"
    );

    // Armed self-raise takes precedence over Answer and suppresses the submit notice.
    let armed = Entry {
        kind: kind.clone(),
        agent_id: session_id.clone(),
        value: RaisedAsk {
            ask_id: AskId::new(),
            state: RaisedAskState::Armed,
            raised_at: now,
            basis_at: now,
            opened_at: None,
            raised_by: None,
            text: None,
            brief: Some("Ship now?".to_owned()),
        },
    };
    raised::raise(store.paths(), armed.clone()).unwrap();
    assert_eq!(
        owed_wake(&store, &kind, &session_id).unwrap(),
        Some(OwedWake::Ask),
        "armed raised ask must precede Answer"
    );
    queue_answer_notice(&store, "owed-test", &run.run_id).unwrap();
    assert!(
        store.list_messages().unwrap().is_empty(),
        "answer notice must be suppressed while armed ask is owed"
    );
    assert!(
        crate::store::call::load(store.paths(), &launch_id)
            .unwrap()
            .unwrap()
            .asked
            .is_none(),
        "call.asked must remain unset while ask suppresses notice"
    );

    // Open ask also precedes Answer and suppresses the submit notice.
    let mut open = armed;
    open.value.state = RaisedAskState::Open;
    open.value.opened_at = Some(now);
    raised::raise(store.paths(), open.clone()).unwrap();
    assert_eq!(
        owed_wake(&store, &kind, &session_id).unwrap(),
        Some(OwedWake::Ask),
        "open raised ask must precede Answer"
    );
    queue_answer_notice(&store, "owed-test", &run.run_id).unwrap();
    assert!(
        store.list_messages().unwrap().is_empty(),
        "answer notice must be suppressed while open ask is owed"
    );

    // A human turn strictly after basis_at answers the ask so the read falls through to Answer.
    let mut record = raised::read(store.paths());
    record.human_turns.push(Entry {
        kind: kind.clone(),
        agent_id: session_id.clone(),
        value: HumanTurn {
            at: now + jiff::SignedDuration::from_secs(1),
        },
    });
    crate::disk::atomic::write_temp_then_rename(&store.paths().raised, &record).unwrap();
    assert_eq!(
        owed_wake(&store, &kind, &session_id).unwrap(),
        Some(OwedWake::Answer),
        "answered ask must fall through to Answer"
    );
    queue_answer_notice(&store, "owed-test", &run.run_id).unwrap();
    let messages = store.list_messages().unwrap();
    assert_eq!(
        messages.len(),
        1,
        "answer notice must queue once the ask is closed: {messages:?}"
    );
    assert_eq!(messages[0].sender, MessageSender::System);
}

#[test]
fn ended_session_in_snapshot_with_open_raised_ask_owes_nothing() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry};

    let (_dir, store) = fixture();
    let kind = AgentKind::new_unchecked("codex");
    register(&store, "parent", None);
    let child_id = AgentSessionId::from("ended-child");
    let mut reg =
        AgentLifecycleObservation::new(Some(child_id.clone()), LifecycleSignal::Registered);
    reg.agent_name = Some("child".to_owned());
    reg.parent_agent_id = Some(AgentSessionId::from("parent"));
    reg.launch.launch_depth = Some(1);
    reg.pane_id = Some(crate::ids::PaneId::parse("tmux:%2").unwrap());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "owed-test",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();
    let ended = AgentLifecycleObservation::new(Some(child_id.clone()), LifecycleSignal::Ended);
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "owed-test",
            agent_kind: kind.clone(),
            event_name: "SessionEnd",
            observation: &ended,
            spawned_subagents: &[],
        })
        .unwrap();

    // Ended launched child stays retained in the runtime snapshot while its parent lives.
    let snap_child = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.kind == kind && agent.agent_id == child_id)
        .cloned()
        .expect("ended child row stays in runtime snapshot while parent lives");
    assert!(snap_child.ended_at.is_some());

    let now = jiff::Timestamp::now();
    raised::raise(
        store.paths(),
        Entry {
            kind: kind.clone(),
            agent_id: child_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: now,
                basis_at: now,
                opened_at: Some(now),
                raised_by: Some("user".to_owned()),
                text: Some("Review?".to_owned()),
                brief: None,
            },
        },
    )
    .unwrap();

    assert_eq!(
        owed_wake(&store, &kind, &child_id).unwrap(),
        None,
        "an ended session card must not owe Ask even if raised.json retains an open ask"
    );
}
