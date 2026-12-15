use std::convert::Infallible;
use std::path::Path;

use jiff::Timestamp;
use serde_json::json;

use super::*;
use crate::agents::{AgentLifecycleObservation, AskKind, LaunchParams, LifecycleSignal};
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
use crate::store::workflow_run::{Ended, Ending, OpenStep, Work};
use crate::{RuntimePaths, StatePaths};

struct TestRoom {
    _dir: tempfile::TempDir,
    store: Store,
    asking_launch: String,
    running_launch: String,
}

impl TestRoom {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
        let store = Store::open(
            StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
            RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        )
        .unwrap();
        let kind = AgentKind::new_unchecked("claude");
        for (agent_id, pane, waiting) in [
            ("asking-seat", "terminal_1", true),
            ("running-seat", "terminal_2", false),
        ] {
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace_id.clone(),
                    "room",
                    &kind,
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: AgentSessionId::from(agent_id),
                        launch_id: Some(AgentSessionId::from(agent_id)),
                        agent_name: agent_id.to_owned(),
                        agent_name_explicit: true,
                        launch: LaunchParams::default(),
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane)),
                        runtime_owner: None,
                        worktree_path: Some(dir.path().to_string_lossy().into_owned()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                ))
                .unwrap();
            let signal = if waiting {
                LifecycleSignal::AwaitingInput {
                    kind: AskKind::Question,
                    ask_id: None,
                    detail: None,
                    extra_questions: 0,
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                }
            } else {
                LifecycleSignal::TurnStarted { turn_id: None }
            };
            let obs = AgentLifecycleObservation::new(Some(AgentSessionId::from(agent_id)), signal);
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace_id.clone(),
                    "room",
                    kind.as_str(),
                    "test",
                    &obs,
                ))
                .unwrap();
        }
        Self {
            _dir: dir,
            store,
            asking_launch: "seat:claude:asking-seat".to_owned(),
            running_launch: "seat:claude:running-seat".to_owned(),
        }
    }

    fn reading(&self, record: Record) -> RunReading {
        read(Some(&self.store), record)
    }
}

fn run_id(suffix: u8) -> WorkflowRunId {
    WorkflowRunId::parse(&format!("wf_0190b8172c00700080000000000000{suffix:02x}")).unwrap()
}

fn open_launch_step(number: u64, launch: &str) -> OpenStep {
    OpenStep {
        number,
        parent: None,
        block: "agent".to_owned(),
        object: json!({}),
        digest: format!("digest-{number}"),
        phase: None,
        summary: format!("step {number}"),
        opened: Timestamp::UNIX_EPOCH,
        attempt: 1,
        expires: None,
        paused: None,
        work: Work::Launch {
            launches: vec![launch.to_owned()],
            handle: None,
        },
        last_look: None,
    }
}

fn running_record(id: WorkflowRunId, room: &TestRoom) -> Record {
    let mut record = Record::sample(id, Path::new("/repo"));
    record
        .open
        .insert(1, open_launch_step(1, &room.running_launch));
    record
}

fn asking_record(id: WorkflowRunId, step: u64, room: &TestRoom) -> Record {
    let mut record = Record::sample(id, Path::new("/repo"));
    record
        .open
        .insert(step, open_launch_step(step, &room.asking_launch));
    record
}

fn ended_record(id: WorkflowRunId, ending: Ending) -> Record {
    let mut record = Record::sample(id, Path::new("/repo"));
    record.ended = Some(Ended {
        ending,
        at: Timestamp::UNIX_EPOCH,
        open: Vec::new(),
    });
    record
}

#[test]
fn read_classifies_ended_asking_and_running_and_ended_beats_asking() {
    let room = TestRoom::new();
    let mut ended_with_asking_step = asking_record(run_id(1), 2, &room);
    ended_with_asking_step.ended = Some(Ended {
        ending: Ending::Done {
            result: json!("ok"),
        },
        at: Timestamp::UNIX_EPOCH,
        open: Vec::new(),
    });
    let mut multi_step = running_record(run_id(2), &room);
    multi_step
        .open
        .insert(3, open_launch_step(3, &room.asking_launch));
    multi_step
        .open
        .insert(5, open_launch_step(5, &room.asking_launch));

    let cases = [
        (
            "asking_with_store",
            read(Some(&room.store), asking_record(run_id(3), 2, &room)),
            (false, Some(2)),
        ),
        (
            "running_with_store",
            read(Some(&room.store), running_record(run_id(4), &room)),
            (false, None),
        ),
        (
            "asking_without_store",
            read(None, asking_record(run_id(5), 2, &room)),
            (false, None),
        ),
        (
            "ended_beats_asking",
            read(Some(&room.store), ended_with_asking_step),
            (true, None),
        ),
        (
            "first_asking_step_in_order",
            read(Some(&room.store), multi_step),
            (false, Some(3)),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(name, reading, _)| (*name, (reading.is_ended(), reading.asking_step())))
        .collect();
    let expected: Vec<_> = cases.iter().map(|(name, _, want)| (*name, *want)).collect();
    assert_eq!(actual, expected);
}

#[test]
fn asking_beats_ended_interrupt_and_deadline_in_both_modes() {
    let room = TestRoom::new();
    let ended_id = run_id(1);
    let asking_id = run_id(2);
    let second_asking_id = run_id(3);

    for mode in [WaitMode::All, WaitMode::Any] {
        for (ids, expected_index, expected_step) in [
            (vec![ended_id.clone(), asking_id.clone()], 1usize, 4u64),
            (vec![asking_id.clone(), ended_id.clone()], 0usize, 4u64),
            (
                vec![second_asking_id.clone(), asking_id.clone()],
                0usize,
                7u64,
            ),
        ] {
            let mut interrupt_calls = 0usize;
            let outcome: WaitOutcome<&'static str> = wait(
                &ids,
                mode,
                Some(Instant::now()),
                |id| {
                    let record = if *id == ended_id {
                        ended_record(id.clone(), Ending::Done { result: json!(1) })
                    } else if *id == asking_id {
                        asking_record(id.clone(), 4, &room)
                    } else {
                        asking_record(id.clone(), 7, &room)
                    };
                    Ok::<_, Infallible>(room.reading(record))
                },
                || {
                    interrupt_calls += 1;
                    Some("queued")
                },
            )
            .unwrap();
            match outcome.stop {
                WaitStop::Asking { index, step } => {
                    assert_eq!(index, expected_index, "mode={mode:?}, ids={ids:?}");
                    assert_eq!(step, expected_step, "mode={mode:?}, ids={ids:?}");
                    assert_eq!(outcome.readings.len(), ids.len());
                }
                other => panic!(
                    "expected Asking({expected_index}, {expected_step}) for mode={mode:?}, \
                     ids={ids:?}, got {other:?}"
                ),
            }
            assert_eq!(
                interrupt_calls, 0,
                "interrupt must not run when asking stops wait (mode={mode:?})"
            );
        }
    }
}

#[test]
fn any_mode_returns_first_ended_in_input_order_and_all_mode_waits_for_every_run() {
    let room = TestRoom::new();
    let id_running = run_id(1);
    let id_ended_a = run_id(2);
    let id_ended_b = run_id(3);

    let read_one = |id: &WorkflowRunId| {
        let record = if *id == id_running {
            running_record(id.clone(), &room)
        } else if *id == id_ended_a {
            ended_record(
                id.clone(),
                Ending::Failed {
                    reason: "boom".into(),
                    step: Some(1),
                    failure: None,
                    launch_refused: false,
                },
            )
        } else {
            ended_record(
                id.clone(),
                Ending::Done {
                    result: json!("ok"),
                },
            )
        };
        Ok::<_, Infallible>(room.reading(record))
    };

    // `--any` with `[running, ended_a, ended_b]` picks `ended_a` (index 1) and skips interrupt.
    let mut interrupt_calls = 0usize;
    let outcome: WaitOutcome<&'static str> = wait(
        &[id_running.clone(), id_ended_a.clone(), id_ended_b.clone()],
        WaitMode::Any,
        Some(Instant::now()),
        read_one,
        || {
            interrupt_calls += 1;
            Some("queued")
        },
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            WaitOutcome {
                stop: WaitStop::Ended { selected: Some(1) },
                ref readings,
            } if readings.len() == 3 && readings[1].record().id == id_ended_a
        ),
        "expected Ended(selected: Some(1)), got {outcome:?}"
    );
    assert_eq!(interrupt_calls, 0);

    // `--any` with `[ended_b, ended_a]` picks index 0 (input order, even when all ended).
    let outcome: WaitOutcome<&'static str> = wait(
        &[id_ended_b.clone(), id_ended_a.clone()],
        WaitMode::Any,
        Some(Instant::now()),
        read_one,
        || Some("queued"),
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            WaitOutcome {
                stop: WaitStop::Ended { selected: Some(0) },
                ref readings,
            } if readings[0].record().id == id_ended_b
        ),
        "expected Ended(selected: Some(0)), got {outcome:?}"
    );

    // `WaitMode::All` with `[ended_a, ended_b]` returns `selected: None` with both readings.
    let mut all_interrupt_calls = 0usize;
    let outcome: WaitOutcome<&'static str> = wait(
        &[id_ended_a.clone(), id_ended_b.clone()],
        WaitMode::All,
        Some(Instant::now()),
        read_one,
        || {
            all_interrupt_calls += 1;
            Some("queued")
        },
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            WaitOutcome {
                stop: WaitStop::Ended { selected: None },
                ref readings,
            } if readings.len() == 2 && readings.iter().all(RunReading::is_ended)
        ),
        "expected Ended(selected: None), got {outcome:?}"
    );
    assert_eq!(all_interrupt_calls, 0);

    // `WaitMode::All` with `[ended_a, running]` does not stop as Ended; falls through to deadline.
    let outcome: WaitOutcome<&'static str> = wait(
        &[id_ended_a.clone(), id_running.clone()],
        WaitMode::All,
        Some(Instant::now()),
        read_one,
        || None,
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            WaitOutcome {
                stop: WaitStop::TimedOut,
                ref readings,
            } if readings.len() == 2 && readings[0].is_ended() && !readings[1].is_ended()
        ),
        "expected TimedOut with [Ended, Running], got {outcome:?}"
    );
}

#[test]
fn interrupt_beats_deadline_and_carries_partial_readings() {
    let room = TestRoom::new();
    let id_ended = run_id(1);
    let id_running = run_id(2);

    let mut interrupt_calls = 0usize;
    let outcome = wait(
        &[id_ended.clone(), id_running.clone()],
        WaitMode::All,
        Some(Instant::now()),
        |id| {
            let record = if *id == id_ended {
                ended_record(
                    id.clone(),
                    Ending::Done {
                        result: json!(true),
                    },
                )
            } else {
                running_record(id.clone(), &room)
            };
            Ok::<_, Infallible>(room.reading(record))
        },
        || {
            interrupt_calls += 1;
            Some("queued-prompt")
        },
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            WaitOutcome {
                stop: WaitStop::Interrupted("queued-prompt"),
                ref readings,
            } if readings.len() == 2 && readings[0].is_ended() && !readings[1].is_ended()
        ),
        "expected Interrupted over elapsed deadline, got {outcome:?}"
    );
    assert_eq!(interrupt_calls, 1);

    // MCP-style layered interrupt probe: cancellation wins before checking queued prompts.
    let mut queued_checked = 0usize;
    let cancelled = true;
    let mcp_outcome = wait(
        std::slice::from_ref(&id_running),
        WaitMode::All,
        Some(Instant::now()),
        |id| Ok::<_, Infallible>(room.reading(running_record(id.clone(), &room))),
        || {
            if cancelled {
                return Some("cancelled");
            }
            queued_checked += 1;
            Some("queued")
        },
    )
    .unwrap();
    assert!(
        matches!(
            mcp_outcome,
            WaitOutcome {
                stop: WaitStop::Interrupted("cancelled"),
                ..
            }
        ),
        "expected cancelled interrupt, got {mcp_outcome:?}"
    );
    assert_eq!(queued_checked, 0);
}

#[test]
fn wait_polls_across_a_sleep_and_rereads_every_id_each_pass() {
    let room = TestRoom::new();
    let id_a = run_id(1);
    let id_b = run_id(2);
    let mut seen = Vec::new();
    let mut interrupt_calls = 0usize;
    let started = Instant::now();

    let outcome: WaitOutcome<()> = wait(
        &[id_a.clone(), id_b.clone()],
        WaitMode::All,
        Some(started + Duration::from_secs(5)),
        |id| {
            seen.push(id.clone());
            let pass = (seen.len() - 1) / 2;
            let record = if *id == id_a || pass >= 1 {
                ended_record(
                    id.clone(),
                    Ending::Done {
                        result: json!(pass),
                    },
                )
            } else {
                running_record(id.clone(), &room)
            };
            Ok::<_, Infallible>(room.reading(record))
        },
        || {
            interrupt_calls += 1;
            None
        },
    )
    .unwrap();

    assert!(
        matches!(
            outcome,
            WaitOutcome {
                stop: WaitStop::Ended { selected: None },
                ref readings,
            } if readings.len() == 2 && readings.iter().all(RunReading::is_ended)
        ),
        "expected Ended on second pass, got {outcome:?}"
    );
    assert_eq!(seen, vec![id_a.clone(), id_b.clone(), id_a, id_b]);
    assert_eq!(interrupt_calls, 1);
    assert!(
        started.elapsed() >= POLL_INTERVAL,
        "second pass must sleep one poll interval, elapsed={:?}",
        started.elapsed()
    );
}

#[test]
fn wait_times_out_after_a_poll_and_propagates_mid_wait_locator_error() {
    let id = run_id(1);
    let mut running = Record::sample(id.clone(), Path::new("/repo"));
    running
        .open
        .insert(1, open_launch_step(1, "seat:claude:running-seat"));

    // Deadline in the future waits at least the deadline (sleeps one poll) before timing out.
    let mut timeout_polls = 0usize;
    let bound = Duration::from_millis(50);
    let started = Instant::now();
    let outcome: WaitOutcome<()> = wait(
        std::slice::from_ref(&id),
        WaitMode::All,
        Some(started + bound),
        |_| {
            timeout_polls += 1;
            Ok::<_, Infallible>(RunReading::Running(running.clone()))
        },
        || None,
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            WaitOutcome {
                stop: WaitStop::TimedOut,
                ref readings,
            } if readings.len() == 1 && !readings[0].is_ended()
        ),
        "expected TimedOut after polling past deadline, got {outcome:?}"
    );
    assert_eq!(timeout_polls, 2);
    assert!(
        started.elapsed() >= bound,
        "timeout must wait at least the deadline ({bound:?}), elapsed={:?}",
        started.elapsed()
    );

    // A record disappearing mid-wait returns the caller's typed reader error on the next pass.
    let mut missing_polls = 0usize;
    let err = wait::<(), crate::mcp::Failure>(
        std::slice::from_ref(&id),
        WaitMode::All,
        Some(Instant::now() + Duration::from_secs(5)),
        |id| {
            missing_polls += 1;
            if missing_polls == 1 {
                Ok(RunReading::Running(running.clone()))
            } else {
                Err(crate::mcp::Failure::new(format!(
                    "workflow:{id} has no record left to read"
                )))
            }
        },
        || None,
    )
    .unwrap_err();
    assert_eq!(missing_polls, 2);
    assert_eq!(
        err.error,
        format!("workflow:{id} has no record left to read")
    );
}
