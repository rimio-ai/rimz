use super::*;
use crate::agents::context::{AgentContext, TurnSettle, TurnSettleOutcome};
use crate::agents::{
    AgentLifecycleObservation, LifecycleSignal, PendingWait, PendingWaitTrigger, PermissionMode,
};
use crate::ids::MuxName;
use crate::store::idle_stop::IdleStopRequest;
use crate::store::message::{DeliveryGate, MessageRecord, MessageStatus};
use crate::store::run::{PeerRun, ReportTo, RunLifecycle, RunRecord, RunStatus};
use crate::store::snapshot::PaneAgent;

fn ts(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).expect("timestamp")
}

fn fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = WorkspaceId::from_project_root(dir.path());
    let state = StatePaths::under(id.clone(), &dir.path().join("state")).expect("state");
    let runtime = RuntimePaths::under(id, &dir.path().join("runtime")).expect("runtime");
    (dir, Store::open(state, runtime).expect("store"))
}

/// Rested since 1000 with a three-minute stop requested at 500.
fn rested() -> (AgentState, IdleStop) {
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("session-1"),
        AgentStatus::Idle,
        ts(1_000),
    );
    agent.name = Some("coder".to_owned());
    agent.turn_ended_at = Some(ts(1_000));
    let stop = IdleStop {
        after_secs: 180,
        requested_at: ts(500),
        requested_by: None,
    };
    (agent, stop)
}

const DUE: i64 = 1_180;

#[test]
fn pending_ingress_holds_only_newer_same_kind_frames_until_applied() {
    use crate::disk::lock::{SharedAppendLock, WorkspaceLock};
    use crate::store::ingress::{self, HookDrainCursor, HookIngress};
    for (kind, at, holds) in [
        ("claude", 501, true),
        ("codex", 501, false),
        ("claude", 500, false),
        ("claude", 499, false),
    ] {
        let (_dir, store) = fixture();
        let (agent, stop) = rested();
        let frame = HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::ids::EventId::new(),
            ts: ts(at),
            source: AgentKind::new_unchecked(kind),
            event: Some("UserPromptSubmit".into()),
            payload: "{}".into(),
            cwd: _dir.path().into(),
            hook_pid: std::process::id(),
            env: Default::default(),
        };
        let end = {
            let lock = SharedAppendLock::acquire(&store.paths().hook_ingress_lock).unwrap();
            ingress::append(store.paths(), &frame, &lock).unwrap()
        };
        let decision = verdict(&store, &agent, &stop, DUE);
        assert_eq!(
            matches!(decision, Verdict::Hold(_)),
            holds,
            "{kind} {at}: {decision:?}"
        );
        let lock = WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
        ingress::write_cursor(
            store.paths(),
            &HookDrainCursor {
                applied: end,
                claimed: end,
                applied_event_id: Some(frame.event_id.clone()),
                claimed_event_id: Some(frame.event_id),
                ..Default::default()
            },
            &lock,
        )
        .unwrap();
        drop(lock);
        assert_eq!(
            verdict(&store, &agent, &stop, DUE),
            Verdict::Stop { idle_secs: 180 }
        );
    }
}

fn decide_alone(store: &Store, agent: &AgentState, stop: &IdleStop, now: Timestamp) -> Verdict {
    decide(store, std::slice::from_ref(agent), agent, stop, now).expect("decide")
}

fn verdict(store: &Store, agent: &AgentState, stop: &IdleStop, now: i64) -> Verdict {
    decide(store, std::slice::from_ref(agent), agent, stop, ts(now)).expect("decide")
}

#[test]
fn hibernating_agent_is_due_for_idle_stop() {
    let (_dir, store) = fixture();
    let (mut agent, stop) = rested();
    agent.hibernation = Some(crate::agents::state::Hibernation {
        frozen_at: ts(1_100),
        step: 0,
        reclaimed_bytes: 100,
        wake_error: None,
        unloaded_at: None,
    });
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Stop { idle_secs: 180 }
    );
    assert_eq!(due_at(&agent, &stop, ts(10_000)), Some(ts(DUE)));
}

#[test]
fn each_rollup_term_holds_the_stop_alone_and_a_clear_agent_stops() {
    let (_dir, store) = fixture();
    let (clear, stop) = rested();
    assert_eq!(
        verdict(&store, &clear, &stop, DUE),
        Verdict::Stop { idle_secs: 180 }
    );
    assert_eq!(due_at(&clear, &stop, ts(10_000)), Some(ts(DUE)));

    let hold = |name: &str, expected: Hold, change: &dyn Fn(&mut AgentState)| {
        let mut agent = clear.clone();
        change(&mut agent);
        assert_eq!(
            verdict(&store, &agent, &stop, DUE),
            Verdict::Hold(expected),
            "{name}"
        );
        assert_eq!(due_at(&agent, &stop, ts(10_000)), None, "{name}");
    };
    hold("ended", Hold::Ended, &|agent| {
        agent.ended_at = Some(ts(1_100))
    });
    hold("provider subagent", Hold::ProviderSubagent, &|agent| {
        agent.parent_agent_id = Some("parent".into());
    });
    hold("awaiting input", Hold::AwaitingInput, &|agent| {
        agent.status = AgentStatus::Waiting;
        agent.waiting_since = Some(agent.last_activity);
    });
    hold("budget park", Hold::BudgetPark, &|agent| {
        agent.budget_park = Some(crate::agents::BudgetPark {
            cap_usd: 1.0,
            spend_usd: 1.0,
            window: crate::agents::BudgetWindow::Session,
            at: ts(1_000),
            scope: crate::agents::BudgetScope::Agent,
            account_kind: None,
            resets_at: None,
            reset_window: None,
        });
    });
    hold("compacting", Hold::Compacting, &|agent| {
        agent.compacting_since = Some(ts(1_100));
    });
    for status in [
        AgentStatus::Running,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        hold(status.as_str(), Hold::Busy, &|agent| agent.status = status);
    }
    hold("parked on background work", Hold::Busy, &|agent| {
        agent.status = AgentStatus::Running;
        agent.phase = TurnPhase::Parked;
    });
    hold("background shell", Hold::Busy, &|agent| {
        agent
            .background_shells
            .push(crate::agents::BackgroundShell {
                id: "shell-1".to_owned(),
                command: None,
                description: None,
                started_at: ts(900),
            });
    });
    hold("sleeping on a wait", Hold::Busy, &|agent| {
        agent.pending_waits.push(PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "wait-command".to_owned(),
            trigger: PendingWaitTrigger::Command {
                command: "cargo xtask gate".to_owned(),
                label: None,
            },
            armed_at: Some(ts(900)),
        });
    });
}

#[test]
fn the_clock_runs_from_the_later_of_turn_end_and_request() {
    let (_dir, store) = fixture();
    let (mut agent, mut stop) = rested();
    assert_eq!(
        verdict(&store, &agent, &stop, DUE - 1),
        Verdict::Hold(Hold::Clock)
    );

    // A RimZ-delivered turn before the deadline restarts the clock at its end.
    agent.turn_ended_at = Some(ts(1_100));
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Hold(Hold::Clock)
    );
    assert_eq!(due_at(&agent, &stop, ts(10_000)), Some(ts(1_280)));
    assert_eq!(
        verdict(&store, &agent, &stop, 1_280),
        Verdict::Stop { idle_secs: 180 }
    );

    // A request against a long-idle agent waits the full duration from the request.
    stop.requested_at = ts(5_000);
    assert_eq!(
        verdict(&store, &agent, &stop, 5_179),
        Verdict::Hold(Hold::Clock)
    );
    assert_eq!(
        verdict(&store, &agent, &stop, 5_200),
        Verdict::Stop { idle_secs: 200 }
    );

    // Fractions of a second count: the stop never comes early.
    let (mut fractional, three_minutes) = rested();
    let ms = |ms: i64| Timestamp::from_millisecond(ms).expect("timestamp");
    fractional.turn_ended_at = Some(ms(1_000_900));
    assert_eq!(
        due_at(&fractional, &three_minutes, ts(10_000)),
        Some(ms(1_180_900))
    );
    assert_eq!(
        decide_alone(&store, &fractional, &three_minutes, ms(1_180_899)),
        Verdict::Hold(Hold::Clock)
    );
    assert_eq!(
        decide_alone(&store, &fractional, &three_minutes, ms(1_180_900)),
        Verdict::Stop { idle_secs: 180 }
    );

    // An agent that never closed a turn rests from the request.
    agent.turn_ended_at = None;
    assert_eq!(due_at(&agent, &stop, ts(10_000)), Some(ts(5_180)));

    // Zero fires at the first evaluation.
    stop.after_secs = 0;
    assert_eq!(
        verdict(&store, &agent, &stop, 5_000),
        Verdict::Stop { idle_secs: 0 }
    );
}

/// A row the lifecycle left `status` whose provider marker proves it settled at 2000.
fn settled_by_marker(status: AgentStatus, outcome: TurnSettleOutcome) -> AgentState {
    let (mut agent, _) = rested();
    agent.status = status;
    agent.last_activity = ts(1_900);
    agent.context = Some(AgentContext {
        settle: Some(TurnSettle::new(ts(2_000), outcome)),
        ..AgentContext::default()
    });
    agent
}

#[test]
fn a_turn_settled_only_by_a_provider_marker_rests_from_the_marker() {
    let (_dir, store) = fixture();
    let (_, stop) = rested();
    for (status, outcome) in [
        (AgentStatus::Running, TurnSettleOutcome::Interrupted),
        (AgentStatus::Waiting, TurnSettleOutcome::Interrupted),
        (AgentStatus::Running, TurnSettleOutcome::Complete),
    ] {
        // The previous turn ended at 1000 and the request is older still, so
        // only the marker restarts the clock.
        let agent = settled_by_marker(status, outcome);
        let case = format!("{status:?} {outcome:?}");
        assert_eq!(due_at(&agent, &stop, ts(10_000)), Some(ts(2_180)), "{case}");
        assert_eq!(
            verdict(&store, &agent, &stop, 2_179),
            Verdict::Hold(Hold::Clock),
            "{case}"
        );
        assert_eq!(
            verdict(&store, &agent, &stop, 2_180),
            Verdict::Stop { idle_secs: 180 },
            "{case}"
        );

        let request = IdleStopRequest {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            stop: stop.clone(),
        };
        crate::store::idle_stop::arm(store.paths(), request).expect("arm");
        let mut snapshot = SidebarSnapshot::build_with_agents(
            store.paths().workspace_id.clone(),
            vec![agent],
            ts(2_179),
        );
        let mut spawned = 0;
        stop_idle_agents_with(&snapshot, store.paths(), store.runtime_paths(), |_| {
            spawned += 1;
            true
        });
        assert_eq!(
            spawned, 0,
            "the producer waits out the marker's rest: {case}"
        );
        project_requests(&mut snapshot, store.paths());
        assert_eq!(
            snapshot.agents[0]
                .idle_stop
                .as_ref()
                .and_then(|stop| stop.due_at),
            Some(ts(2_180)),
            "{case}"
        );
    }

    // A marker the session's later events passed proves nothing.
    let mut stale = settled_by_marker(AgentStatus::Running, TurnSettleOutcome::Interrupted);
    stale.last_activity = ts(2_000);
    assert_eq!(
        verdict(&store, &stale, &stop, 9_000),
        Verdict::Hold(Hold::Busy)
    );
    let mut resting = settled_by_marker(AgentStatus::Idle, TurnSettleOutcome::Complete);
    resting.last_activity = ts(1_000);
    assert_eq!(
        due_at(&resting, &stop, ts(10_000)),
        Some(ts(2_180)),
        "a newer rest marker advances the clock on a resting row too"
    );
    resting.context.as_mut().unwrap().settle =
        Some(TurnSettle::new(ts(900), TurnSettleOutcome::Complete));
    assert_eq!(
        due_at(&resting, &stop, ts(10_000)),
        Some(ts(DUE)),
        "an older marker leaves the hook-ended rest clock alone"
    );
}

#[test]
fn a_failed_compaction_restarts_the_clock() {
    let (_dir, store) = fixture();
    for signal in [
        LifecycleSignal::Registered,
        LifecycleSignal::TurnStarted { turn_id: None },
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    ] {
        observe(&store, "session-1", None, signal);
    }
    std::thread::sleep(Duration::from_millis(5));
    for signal in [
        LifecycleSignal::Compacting,
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: true,
            echo: false,
        },
    ] {
        observe(&store, "session-1", None, signal);
    }
    let agent = store.snapshot_cached().expect("snapshot").agents[0].clone();
    let ended = agent.turn_ended_at.expect("turn end");
    assert!(
        resting(&agent, ts(10_000)).is_ok(),
        "the failed compaction leaves it resting"
    );
    assert!(
        agent.last_activity > ended,
        "the compaction came after the turn end"
    );
    let stop = IdleStop {
        after_secs: 180,
        requested_at: Timestamp::UNIX_EPOCH,
        requested_by: None,
    };
    let after = jiff::SignedDuration::from_secs(180);
    assert_eq!(
        decide_alone(&store, &agent, &stop, ended + after),
        Verdict::Hold(Hold::Clock),
        "rest is counted from the compaction, not the turn before it"
    );
    assert_eq!(
        decide_alone(&store, &agent, &stop, agent.last_activity + after),
        Verdict::Stop { idle_secs: 180 }
    );
}

#[test]
fn manual_compaction_on_parked_row_keeps_idle_stop_held_busy() {
    let (_dir, store) = fixture();
    for signal in [
        LifecycleSignal::Registered,
        LifecycleSignal::TurnStarted { turn_id: None },
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
        LifecycleSignal::Compacting,
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
    ] {
        observe(&store, "session-1", None, signal);
    }
    let agent = store.snapshot_cached().expect("snapshot").agents[0].clone();
    assert_eq!(agent.status, AgentStatus::Running);
    assert_eq!(agent.phase, TurnPhase::Parked);
    let stop = IdleStop {
        after_secs: 180,
        requested_at: Timestamp::UNIX_EPOCH,
        requested_by: None,
    };
    let later = agent.last_activity + jiff::SignedDuration::from_secs(600);
    assert_eq!(resting(&agent, later), Err(Hold::Busy));
    assert_eq!(
        decide_alone(&store, &agent, &stop, later),
        Verdict::Hold(Hold::Busy)
    );
}

/// A live `rimz subagents` child of `parent`, resting with nothing owed.
fn kept_child(parent: &AgentState, id: &str) -> AgentState {
    let (mut child, _) = rested();
    child.agent_id = id.into();
    child.name = Some(id.to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child
}

#[test]
fn the_stop_waits_for_every_agent_it_would_close() {
    let (_dir, store) = fixture();
    let (parent, stop) = rested();
    let child = kept_child(&parent, "child");
    let tree =
        |agents: &[AgentState]| decide(&store, agents, &parent, &stop, ts(DUE)).expect("decide");
    assert_eq!(
        tree(&[parent.clone(), child.clone()]),
        Verdict::Stop { idle_secs: 180 },
        "a kept child at rest with nothing owed closes with its parent"
    );
    // The child needs no rest of its own: the grace is the root's.
    let mut fresh = child.clone();
    fresh.turn_ended_at = Some(ts(DUE));
    assert_eq!(
        tree(&[parent.clone(), fresh]),
        Verdict::Stop { idle_secs: 180 }
    );

    let mut working = child.clone();
    working.status = AgentStatus::Running;
    assert_eq!(
        tree(&[parent.clone(), working.clone()]),
        Verdict::Hold(Hold::Tree)
    );
    let mut ended = working.clone();
    ended.ended_at = Some(ts(1_100));
    assert_eq!(
        tree(&[parent.clone(), ended]),
        Verdict::Stop { idle_secs: 180 },
        "an ended child is not closed, so it holds nothing"
    );
    let mut grandchild = kept_child(&child, "grandchild");
    grandchild.status = AgentStatus::Running;
    assert_eq!(
        tree(&[parent.clone(), child.clone(), grandchild]),
        Verdict::Hold(Hold::Tree)
    );
    let mut unrelated = working;
    unrelated.parent_agent_id = Some("someone-else".into());
    assert_eq!(
        tree(&[parent.clone(), unrelated]),
        Verdict::Stop { idle_secs: 180 }
    );

    // Work queued for a kept, joined child holds the parent until it lands.
    let message = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &child,
        "one more thing".to_owned(),
        DeliveryGate::Done,
    );
    store
        .queue_message(&message, "idle-stop-test")
        .expect("queue");
    assert_eq!(
        tree(&[parent.clone(), child.clone()]),
        Verdict::Hold(Hold::Tree)
    );
    assert!(
        store
            .cancel_message(&message.message_id, "idle-stop-test", "test")
            .expect("cancel")
    );
    assert_eq!(
        tree(&[parent.clone(), child]),
        Verdict::Stop { idle_secs: 180 }
    );
}

#[test]
fn a_lingering_failed_child_holds_only_through_debt() {
    let (dir, store) = fixture();
    let (parent, stop) = rested();
    register(&store, "session-1", None);
    register(&store, "child", Some(&parent));
    let mut run = RunRecord::new(
        store.paths().workspace_id.clone(),
        parent.kind.clone(),
        PermissionMode::Auto,
        "work".to_owned(),
        dir.path().to_owned(),
    );
    run.agent_id = Some("child".into());
    run.status = RunStatus::Failed;
    run.joined_at = Some(ts(1_100));
    super::super::run::create(store.paths(), &run).expect("run");
    let mut child = kept_child(&parent, "child");
    child.status = AgentStatus::Failed;
    assert_eq!(
        decide(
            &store,
            &[parent.clone(), child.clone()],
            &parent,
            &stop,
            ts(DUE)
        )
        .expect("decide"),
        Verdict::Stop { idle_secs: 180 },
        "a lingering Failed child with no debt must not return Hold::Tree (R8)"
    );
    let message = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &child,
        "retry".to_owned(),
        DeliveryGate::Done,
    );
    store
        .queue_message(&message, "idle-stop-test")
        .expect("queue");
    assert_eq!(
        decide(&store, &[parent.clone(), child], &parent, &stop, ts(DUE)).expect("decide"),
        Verdict::Hold(Hold::Tree),
        "a lingering Failed child with an open message still holds through debt"
    );
}

#[test]
fn an_undelivered_message_holds_until_it_is_terminal() {
    for status in [
        MessageStatus::Queued,
        MessageStatus::Sent,
        MessageStatus::Delivered,
    ] {
        let (_dir, store) = fixture();
        let (agent, stop) = rested();
        let mut message = MessageRecord::new(
            store.paths().workspace_id.clone(),
            &agent,
            "rebase first".to_owned(),
            DeliveryGate::Done,
        );
        // A scheduled message is owed as much as a ready one.
        message.not_before = Some(ts(9_000));
        message.status = status;
        store
            .queue_message(&message, "idle-stop-test")
            .expect("queue");
        let expected = if status.is_terminal() {
            Verdict::Stop { idle_secs: 180 }
        } else {
            Verdict::Hold(Hold::Message)
        };
        assert_eq!(verdict(&store, &agent, &stop, DUE), expected, "{status:?}");

        let (mut other, _) = rested();
        other.agent_id = "session-2".into();
        other.name = Some("other".to_owned());
        assert_eq!(
            verdict(&store, &other, &stop, DUE),
            Verdict::Stop { idle_secs: 180 },
            "another card's message holds nothing"
        );
    }
}

/// Register `id` in the store's log, as the owed-wake reads find it.
fn register(store: &Store, id: &str, parent: Option<&AgentState>) {
    observe(store, id, parent, LifecycleSignal::Registered);
}

fn observe(store: &Store, id: &str, parent: Option<&AgentState>, signal: LifecycleSignal) {
    let mut observation = AgentLifecycleObservation::new(Some(id.into()), signal);
    observation.agent_name = Some(id.to_owned());
    if let Some(parent) = parent {
        observation.launch.parent_agent_id = Some(parent.agent_id.clone());
        observation.launch.parent_agent_kind = Some(parent.kind.clone());
        observation.launch.launch_depth = Some(1);
    }
    store
        .append_event(&crate::store::event::EventEnvelope::agent_lifecycle(
            store.paths().workspace_id.clone(),
            "idle-stop-test",
            "claude",
            "test",
            &observation,
        ))
        .expect("register");
}

#[test]
fn a_launched_child_holds_until_its_answer_is_collected() {
    for (status, joined, expected) in [
        (
            RunStatus::Running,
            false,
            Verdict::Hold(Hold::Owed(OwedWake::Subagents)),
        ),
        (
            RunStatus::Completed,
            false,
            Verdict::Hold(Hold::Owed(OwedWake::Subagents)),
        ),
        (RunStatus::Completed, true, Verdict::Stop { idle_secs: 180 }),
    ] {
        let (dir, store) = fixture();
        let (agent, stop) = rested();
        register(&store, "session-1", None);
        register(&store, "child", Some(&agent));
        let mut run = RunRecord::new(
            store.paths().workspace_id.clone(),
            agent.kind.clone(),
            PermissionMode::Auto,
            "work".to_owned(),
            dir.path().to_owned(),
        );
        run.agent_id = Some("child".into());
        run.status = status;
        run.joined_at = joined.then_some(ts(1_100));
        super::super::run::create(store.paths(), &run).expect("run");
        assert_eq!(
            verdict(&store, &agent, &stop, DUE),
            expected,
            "{status:?} joined={joined}"
        );
    }
}

#[test]
fn a_detached_child_holds_the_tree_while_it_works_and_owes_nothing_after() {
    for (run_status, child_status, expected) in [
        (
            RunStatus::Running,
            AgentStatus::Running,
            Verdict::Hold(Hold::Tree),
        ),
        (
            RunStatus::Completed,
            AgentStatus::Idle,
            Verdict::Stop { idle_secs: 180 },
        ),
    ] {
        let (dir, store) = fixture();
        let (agent, stop) = rested();
        register(&store, "session-1", None);
        register(&store, "child", Some(&agent));
        let mut run = RunRecord::new(
            store.paths().workspace_id.clone(),
            agent.kind.clone(),
            PermissionMode::Auto,
            "work".to_owned(),
            dir.path().to_owned(),
        );
        run.agent_id = Some("child".into());
        run.report_to = ReportTo::Nobody;
        run.status = run_status;
        super::super::run::create(store.paths(), &run).expect("run");
        let mut child = kept_child(&agent, "child");
        child.status = child_status;
        assert_eq!(
            decide(&store, &[agent.clone(), child], &agent, &stop, ts(DUE)).expect("decide"),
            expected,
            "{run_status:?}: a detached answer is owed to nobody, a working child is still closed"
        );
    }
}

#[test]
fn a_harness_wake_in_flight_holds_until_it_lands() {
    use crate::store::message::{HarnessNotice, MessageSender};
    for notice in [
        HarnessNotice::Wait,
        HarnessNotice::Signal,
        HarnessNotice::SubagentReport,
        HarnessNotice::TeamReport,
    ] {
        for status in [MessageStatus::Queued, MessageStatus::Delivered] {
            let (_dir, store) = fixture();
            let (agent, stop) = rested();
            register(&store, "session-1", None);
            let mut message = MessageRecord::new(
                store.paths().workspace_id.clone(),
                &agent,
                "wake".to_owned(),
                DeliveryGate::Done,
            )
            .with_sender(MessageSender::Harness {
                notice: notice.clone(),
            });
            message.status = status;
            store
                .queue_message(&message, "idle-stop-test")
                .expect("queue");
            let expected = if status.is_terminal() {
                Verdict::Stop { idle_secs: 180 }
            } else {
                Verdict::Hold(Hold::Owed(OwedWake::WakeInFlight))
            };
            assert_eq!(
                verdict(&store, &agent, &stop, DUE),
                expected,
                "{notice:?} {status:?}"
            );
        }
    }
}

/// An open run holds the stop, which would cancel it; a session run settles as its session
/// closes, so it holds nothing.
#[test]
fn an_open_run_holds_so_the_stop_never_cancels() {
    for (peer, lifecycle) in [
        (false, RunLifecycle::Turn),
        (true, RunLifecycle::Turn),
        (false, RunLifecycle::Session),
    ] {
        for status in [RunStatus::Running, RunStatus::Completed] {
            let (dir, store) = fixture();
            let (mut agent, stop) = rested();
            agent.launch_id = Some("launch-1".into());
            let mut run = RunRecord::new(
                store.paths().workspace_id.clone(),
                agent.kind.clone(),
                PermissionMode::Auto,
                "work".to_owned(),
                dir.path().to_owned(),
            );
            run.agent_id = Some(agent.agent_id.clone());
            run.peer = peer.then(|| PeerRun {
                launch_id: "launch-1".into(),
                opened_by: Vec::new(),
            });
            run.status = status;
            run.lifecycle = lifecycle;
            super::super::run::create(store.paths(), &run).expect("run");
            let expected = if status.is_terminal() || lifecycle == RunLifecycle::Session {
                Verdict::Stop { idle_secs: 180 }
            } else {
                Verdict::Hold(Hold::OpenRun)
            };
            assert_eq!(
                verdict(&store, &agent, &stop, DUE),
                expected,
                "peer={peer} {lifecycle:?} {status:?}"
            );
        }
    }
}

#[test]
fn a_team_seat_waits_for_its_board_to_read_done() {
    let (dir, store) = fixture();
    let (mut agent, stop) = rested();
    agent.team = Some("forge".to_owned());
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Hold(Hold::Board),
        "a seat with no checkout has no board"
    );
    agent.worktree_path = Some(dir.path().to_string_lossy().into_owned());
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Hold(Hold::Board),
        "no board file"
    );
    std::fs::create_dir_all(dir.path().join(".rimz/team")).unwrap();
    std::fs::write(
        dir.path().join(".rimz/team/blackboard.md"),
        "Stage: Review (@judge)\n",
    )
    .unwrap();
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Hold(Hold::Board)
    );
    std::fs::create_dir_all(dir.path().join(".rimz/team")).unwrap();
    std::fs::write(dir.path().join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Stop { idle_secs: 180 }
    );
}

#[test]
fn requests_project_onto_their_sessions_and_stale_ones_clear() {
    let (_dir, store) = fixture();
    let (agent, stop) = rested();
    let (mut other, _) = rested();
    other.agent_id = "session-2".into();
    other.idle_stop = Some(PendingIdleStop {
        stop: stop.clone(),
        due_at: None,
    });
    let (mut busy, _) = rested();
    busy.agent_id = "session-3".into();
    busy.status = AgentStatus::Running;
    for session in ["session-1", "session-3"] {
        crate::store::idle_stop::arm(
            store.paths(),
            IdleStopRequest {
                kind: agent.kind.clone(),
                agent_id: session.into(),
                stop: stop.clone(),
            },
        )
        .expect("arm");
    }
    let mut snapshot = SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![agent, other, busy],
        ts(DUE),
    );
    project_requests(&mut snapshot, store.paths());
    let pending = |id: &str| {
        find_agent(
            &snapshot.agents,
            &AgentKind::new_unchecked("claude"),
            &id.into(),
        )
        .expect("agent")
        .idle_stop
        .clone()
    };
    let running = pending("session-1").expect("resting agent's request");
    assert_eq!(
        running,
        PendingIdleStop {
            stop: stop.clone(),
            due_at: Some(ts(DUE)),
        }
    );
    assert_eq!(pending("session-2"), None);
    let held = pending("session-3").expect("busy agent's request");
    assert_eq!(held.due_at, None, "a busy agent's clock is not running");

    assert_eq!(held.label(ts(DUE)), "after 3m idle");
    assert_eq!(running.label(ts(DUE - 61)), "after 3m idle, in 2m");
    assert_eq!(running.label(ts(DUE)), "after 3m idle, due");
}

#[test]
fn producer_spawns_for_a_due_request_paces_and_leaves_the_record_alone() {
    let (_dir, store) = fixture();
    let (paths, runtime) = (store.paths(), store.runtime_paths());
    let (agent, stop) = rested();
    let request = IdleStopRequest {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        stop,
    };
    crate::store::idle_stop::arm(paths, request.clone()).expect("arm");
    let snapshot_at = |agent: &AgentState, now: i64, pane: bool| {
        let mut snapshot = SidebarSnapshot::build_with_agents(
            paths.workspace_id.clone(),
            vec![agent.clone()],
            ts(now),
        );
        if pane {
            std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(PaneAgent {
                checkout: None,
                root_lane: false,
                lane: None,
                kind: agent.kind.clone(),
                kind_ordinal: None,
                name: None,
                name_explicit: false,
                profile: None,
                role: None,
                channel: None,
                agent_id: Some(agent.agent_id.clone()),
                pane_id: PaneId::from_parts(MuxName::Tmux, "%1"),
                pane_pid: None,
                worktree_path: None,
                worktree_branch: None,
            });
        }
        snapshot
    };
    let spawned = |snapshot: &SidebarSnapshot| {
        let mut requests = Vec::new();
        stop_idle_agents_with(snapshot, paths, runtime, |request| {
            requests.push(request.clone());
            true
        });
        requests
    };

    assert!(spawned(&snapshot_at(&agent, DUE - 1, true)).is_empty());
    assert!(spawned(&snapshot_at(&agent, DUE, false)).is_empty());
    let mut running = agent.clone();
    running.status = AgentStatus::Running;
    assert!(spawned(&snapshot_at(&running, DUE, true)).is_empty());

    assert_eq!(
        spawned(&snapshot_at(&agent, DUE, true)),
        [IdleStopHelperRequest {
            workspace_id: paths.workspace_id.clone(),
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: PaneId::from_parts(MuxName::Tmux, "%1"),
            label: "@claude".to_owned(),
        }]
    );
    // A declining helper leaves the request armed; the producer asks again
    // after the throttle with no new turn.
    assert!(spawned(&snapshot_at(&agent, DUE + 29, true)).is_empty());
    assert_eq!(spawned(&snapshot_at(&agent, DUE + 30, true)).len(), 1);
    assert_eq!(crate::store::idle_stop::read(paths), [request]);
    assert!(read_fire_record(&fire_record_path(runtime, &agent.kind, &agent.agent_id)).is_some());
}

#[test]
fn pings_neither_defer_a_stop_nor_let_keep_warm_hold_against_it() {
    let (_dir, store) = fixture();
    let ping = "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    let append = |signal: LifecycleSignal, prompt: Option<&str>| {
        let mut observation = AgentLifecycleObservation::new(Some("session-1".into()), signal);
        observation.prompt = crate::agents::SanitizedPrompt::new(prompt);
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: "idle-stop-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .expect("append");
    };
    let end = || LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    };
    append(LifecycleSignal::TurnStarted { turn_id: None }, Some("do X"));
    append(end(), None);
    let rested_at = store.snapshot().unwrap().agents[0].turn_ended_at.unwrap();
    append(LifecycleSignal::TurnStarted { turn_id: None }, Some(ping));
    append(end(), None);
    let mut agent = store.snapshot().unwrap().agents[0].clone();
    assert!(agent.pinged_at > Some(rested_at));
    let stop = IdleStop {
        after_secs: 180,
        requested_at: rested_at,
        requested_by: None,
    };
    let due = rested_at
        .checked_add(jiff::SignedDuration::from_secs(180))
        .unwrap();
    assert_eq!(
        decide_alone(&store, &agent, &stop, due),
        Verdict::Stop { idle_secs: 180 },
        "the stop runs from the real rest, not the ping"
    );

    agent.idle_stop = Some(PendingIdleStop { stop, due_at: None });
    assert_eq!(
        crate::harness::cache_keepalive::holds(
            &agent,
            Some(std::time::Duration::from_secs(7200)),
            &crate::config::HarnessConfig::default(),
            rested_at,
        ),
        None,
        "a requested stop ends the hold"
    );
}

#[test]
fn ping_rest_markers_do_not_move_rest_clock_while_real_rests_still_do() {
    use crate::agents::{
        AgentContext, AgentTurnError, TurnErrorClass, TurnSettle, TurnSettleOutcome,
    };

    let (_dir, store) = fixture();
    let ts = |secs| Timestamp::from_second(secs).unwrap();
    let base_rested = || {
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("session-ping-rest"),
            AgentStatus::Success,
            ts(1_001),
        );
        agent.turn_started_at = Some(ts(1_000));
        agent.turn_ended_at = Some(ts(1_001));
        agent
    };
    let stop = IdleStop {
        after_secs: 180,
        requested_at: ts(1_001),
        requested_by: None,
    };

    let mut refused = base_rested();
    refused.ping_opened_at = Some(ts(4_000));
    refused.pinged_at = Some(ts(4_001));
    refused.context = Some(AgentContext {
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: true,
            class: TurnErrorClass::PausedRateLimit,
            at: ts(4_002),
            label: Some("rate limited".to_owned()),
            refill_at: None,
        }),
        ..Default::default()
    });
    assert_eq!(rested_since(&refused, ts(0)), ts(1_001));
    assert_eq!(
        decide_alone(&store, &refused, &stop, ts(1_181)),
        Verdict::Stop { idle_secs: 180 }
    );

    let mut retired = refused.clone();
    retired.context = Some(AgentContext {
        unstopped_rest_at: Some(ts(4_002)),
        ..Default::default()
    });
    assert_eq!(rested_since(&retired, ts(0)), ts(1_001));

    let mut open_ping = base_rested();
    open_ping.ping_turn = true;
    open_ping.ping_opened_at = Some(ts(4_000));
    open_ping.context = Some(AgentContext {
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: true,
            class: TurnErrorClass::Failed,
            at: ts(4_002),
            label: Some("api error".to_owned()),
            refill_at: None,
        }),
        ..Default::default()
    });
    assert_eq!(rested_since(&open_ping, ts(0)), ts(1_001));

    let mut prior_rest = base_rested();
    prior_rest.ping_opened_at = Some(ts(4_000));
    prior_rest.pinged_at = Some(ts(4_001));
    prior_rest.context = Some(AgentContext {
        unstopped_rest_at: Some(ts(2_000)),
        ..Default::default()
    });
    assert_eq!(rested_since(&prior_rest, ts(0)), ts(2_000));
    prior_rest.ping_turn = true;
    prior_rest.pinged_at = None;
    assert_eq!(rested_since(&prior_rest, ts(0)), ts(2_000));

    let mut post_ping_lost = refused;
    post_ping_lost.context = Some(AgentContext {
        recorded_request_at: Some(ts(5_000)),
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: true,
            class: TurnErrorClass::PausedRateLimit,
            at: ts(4_002),
            label: Some("rate limited".to_owned()),
            refill_at: None,
        }),
        ..Default::default()
    });
    assert_eq!(
        post_ping_lost.effective_status(ts(5_010)),
        AgentStatus::Running
    );
    post_ping_lost.context.as_mut().unwrap().settle =
        Some(TurnSettle::new(ts(5_050), TurnSettleOutcome::Interrupted));
    assert_eq!(rested_since(&post_ping_lost, ts(0)), ts(5_050));
    assert_eq!(due_at(&post_ping_lost, &stop, ts(5_100)), Some(ts(5_230)));
    assert_eq!(
        decide_alone(&store, &post_ping_lost, &stop, ts(5_100)),
        Verdict::Hold(Hold::Clock)
    );
    assert_eq!(
        decide_alone(&store, &post_ping_lost, &stop, ts(5_230)),
        Verdict::Stop { idle_secs: 180 }
    );
}

#[test]
fn an_open_raised_ask_holds_idle_stop_until_closed() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry};

    let (_dir, store) = fixture();
    let (agent, stop) = rested();
    let mut reg =
        AgentLifecycleObservation::new(Some(agent.agent_id.clone()), LifecycleSignal::Registered);
    reg.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "idle-stop-test",
            agent_kind: agent.kind.clone(),
            event_name: "SessionStart",
            observation: &reg,
            spawned_subagents: &[],
        })
        .unwrap();

    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Stop { idle_secs: 180 }
    );

    let now = Timestamp::now();
    raised::raise(
        store.paths(),
        Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: now,
                basis_at: now,
                opened_at: Some(now),
                raised_by: None,
                text: Some("Need review".to_owned()),
                brief: Some("Need review".to_owned()),
            },
        },
    )
    .unwrap();
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Hold(Hold::Owed(OwedWake::Ask)),
        "rest agent with an open raised ask must hold idle stop"
    );

    raised::withdraw(store.paths(), &agent.kind, &agent.agent_id, None).unwrap();
    assert_eq!(
        verdict(&store, &agent, &stop, DUE),
        Verdict::Stop { idle_secs: 180 },
        "withdrawing the ask releases the idle-stop hold"
    );
}

#[test]
fn newer_recorded_request_holds_idle_stop_and_esc_restarts_rest_clock() {
    let (_dir, store) = fixture();
    for status in [AgentStatus::Idle, AgentStatus::Success] {
        let (mut agent, stop) = rested();
        agent.status = status;
        agent.context = Some(AgentContext {
            recorded_request_at: Some(ts(1_050)),
            ..AgentContext::default()
        });
        assert_eq!(
            verdict(&store, &agent, &stop, DUE),
            Verdict::Hold(Hold::Busy),
            "{status:?}"
        );
        assert_eq!(due_at(&agent, &stop, ts(10_000)), None, "{status:?}");

        for dropped in [false, true] {
            let mut interrupted = agent.clone();
            interrupted.context = Some(AgentContext {
                recorded_request_at: Some(ts(1_050)),
                settle: (!dropped)
                    .then_some(TurnSettle::new(ts(1_100), TurnSettleOutcome::Interrupted)),
                unstopped_rest_at: dropped.then_some(ts(1_100)),
                ..AgentContext::default()
            });
            assert_eq!(
                rested_since(&interrupted, stop.requested_at),
                ts(1_100),
                "{status:?} dropped={dropped}"
            );
            assert_eq!(
                due_at(&interrupted, &stop, ts(10_000)),
                Some(ts(1_280)),
                "{status:?} dropped={dropped}"
            );
            assert_eq!(
                verdict(&store, &interrupted, &stop, 1_279),
                Verdict::Hold(Hold::Clock),
                "{status:?} dropped={dropped}"
            );
            assert_eq!(
                verdict(&store, &interrupted, &stop, 1_280),
                Verdict::Stop { idle_secs: 180 },
                "{status:?} dropped={dropped}"
            );
        }
    }
}

mod started;
