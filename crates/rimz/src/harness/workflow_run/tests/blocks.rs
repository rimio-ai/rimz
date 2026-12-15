//! Each block as a step: the immediate blocks, agents, teams, called workflows, the starts and
//! their fences.

use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{Value, json};

use super::super::room::{Admit, Ending as LaunchEnding, Launched, Look, Pin, Room, StepScope};
use super::*;
use crate::agents::WorkflowTier;
use crate::store::workflow_run::Hold;

const AGENT: &str = "await agent({ profile: 'opus', prompt: 'build' })";

#[test]
fn now_is_answered_with_the_rooms_time() {
    let h = Harness::new();
    h.start(script("return await now()"));
    assert_eq!(h.done(), json!(h.fake.now().as_millisecond()));
}

#[test]
fn two_advances_at_once_answer_a_now_once() {
    let h = Harness::new();
    let (state, room, id) = (h.state.clone(), Rc::clone(&h.room), h.id.clone());
    let inner = Rc::clone(&h.fake);
    h.fake.hook("now", move || {
        let due = store::load(&state.workflow_run(&id))
            .ok()
            .flatten()
            .is_some_and(|record| {
                record
                    .open
                    .get(&1)
                    .is_some_and(|step| step.work == Work::Due)
            });
        if due {
            inner.later(jiff::SignedDuration::from_secs(5));
            advance(&state, &room, &id).unwrap();
        }
        due
    });
    h.start(script("const at = await now()\nreturn at"));
    let lines = h.lines();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert_eq!(Settled::Result(h.done()), lines[0].settled);
}

#[test]
fn a_schedule_is_booked_and_answered_with_its_id() {
    let h = Harness::new();
    h.start(script(
        "return await schedule({ name: 'nightly', trigger: 'at', value: '1h', tool: 'agent', arguments: { profile: 'opus', prompt: 'p' } })",
    ));
    assert_eq!(h.done(), json!({ "id": "booking-nightly" }));
}

#[test]
fn a_booking_the_room_refuses_fails_the_call_invalid() {
    let h = Harness::new();
    h.fake.refuse_bookings("the name is another starter's");
    h.start(script(
        "try { await schedule({ name: 'n', trigger: 'at', value: '1h', tool: 'agent', arguments: { profile: 'o', prompt: 'p' } }) } catch (e) { return [e.cause, e.reason, e.step] }",
    ));
    assert_eq!(
        h.done(),
        json!(["invalid", "the name is another starter's", 1])
    );
}

#[test]
fn a_crash_between_a_booking_and_its_line_books_again_under_the_same_name() {
    let h = Harness::new();
    h.fake.crash_at("book", 1, true);
    h.start(script(
        "return await schedule({ name: 'n', trigger: 'at', value: '1h', tool: 'agent', arguments: { profile: 'o', prompt: 'p' } })",
    ));
    assert!(h.record().ended.is_none());
    h.advance();
    assert_eq!(h.done(), json!({ "id": "booking-n" }));
    let names: Vec<Value> = h
        .fake
        .bookings()
        .iter()
        .map(|booking| booking["name"].clone())
        .collect();
    assert_eq!(names, [json!("n"), json!("n")]);
    assert_eq!(h.lines().len(), 1);
}

#[test]
fn a_watch_answers_with_the_readings_of_the_look_that_read_it_true_in_one_line() {
    let h = Harness::new();
    h.start(script("return await watch({ when: 'pr=merged' })"));
    assert_eq!(h.work(1), Work::Watch);
    h.advance();
    h.fake.set_look(
        "pr=merged",
        Look {
            truth: Some(true),
            readings: BTreeMap::from([
                ("pr".to_owned(), Some("merged".to_owned())),
                ("ci".to_owned(), None),
            ]),
        },
    );
    h.advance();
    assert_eq!(
        h.done(),
        json!({ "readings": { "ci": null, "pr": "merged" } })
    );
    assert!(h.fake.calls("look") >= 3);
    assert_eq!(h.lines().len(), 1);
}

#[test]
fn an_agent_that_completed_answers_its_last_message_and_handle() {
    let h = Harness::new();
    h.start(script(
        "return await agent({ profile: 'opus', name: 'builder', prompt: 'build' })",
    ));
    let launch = &h.fake.live()[0];
    assert_eq!(
        launch.pin,
        Pin {
            run: h.id.clone(),
            step: 1,
            attempt: 1
        }
    );
    h.fake.end(&launch.id, completed("built it"));
    h.advance();
    assert_eq!(
        h.done(),
        json!({ "report": "built it", "handle": "builder" })
    );
    assert_eq!(h.record().launches, 1);
}

#[test]
fn an_agent_with_a_schema_answers_what_it_handed_in_or_fails_invalid() {
    let body = "try { return await agent({ profile: 'judge', prompt: 'p', schema: 'object' }) } catch (e) { return [e.cause, e.reason, e.handle] }";
    let h = Harness::new();
    h.start(script(body));
    let id = h.fake.live()[0].id.clone();
    h.fake.end(
        &id,
        Some(LaunchEnding::Completed {
            message: "m".to_owned(),
            answer: Some(json!({ "outcome": "pass" })),
        }),
    );
    h.advance();
    assert_eq!(h.done(), json!({ "outcome": "pass" }));

    let h = Harness::new();
    h.start(script(body));
    let id = h.fake.live()[0].id.clone();
    h.fake.end(&id, completed("no answer"));
    h.advance();
    assert_eq!(
        h.done(),
        json!([
            "invalid",
            "the agent ended without handing in the answer its schema asks for",
            "agent"
        ])
    );
}

#[test]
fn an_agent_that_failed_or_was_canceled_fails_died_at_once_with_its_handle() {
    for (ending, reason) in [
        (
            LaunchEnding::Failed("the provider crashed".to_owned()),
            "the agent failed: the provider crashed",
        ),
        (
            LaunchEnding::Canceled("the user stopped it".to_owned()),
            "the agent was canceled: the user stopped it",
        ),
    ] {
        let h = Harness::new();
        h.start(script(&format!(
            "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason, e.handle, e.step] }}"
        )));
        let id = h.fake.live()[0].id.clone();
        h.fake.end(&id, Some(ending));
        h.advance();
        assert_eq!(h.done(), json!(["died", reason, "agent", 1]));
        assert_eq!(
            h.fake.launched().len(),
            1,
            "an ending is never started again"
        );
    }
}

#[test]
fn an_agent_gone_with_no_ending_is_started_three_times_then_fails_died() {
    let h = Harness::new();
    h.start(script(&format!(
        "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason] }}"
    )));
    for attempt in 1..=3 {
        let live = h.fake.live();
        assert_eq!(live.len(), 1, "attempt {attempt}");
        assert_eq!(live[0].pin.attempt, attempt);
        h.fake.end(&live[0].id, None);
        h.advance();
    }
    assert_eq!(
        h.done(),
        json!(["died", "its work was gone with no ending after 3 starts"])
    );
    assert_eq!(h.record().launches, 3);
}

#[test]
fn a_launch_that_returns_to_a_record_that_no_longer_holds_it_is_stopped() {
    let h = Harness::new();
    let (state, room, id) = (h.state.clone(), Rc::clone(&h.room), h.id.clone());
    h.fake.hook("launch", move || {
        cancel(&state, &room, &id).unwrap();
        true
    });
    h.start(script(AGENT));
    assert_eq!(h.ending(), Some(Ending::Canceled));
    assert_eq!(h.fake.stopped(), ["L1"]);
    assert!(h.fake.live().is_empty());
}

#[test]
fn a_restored_agent_is_taken_up_by_its_launch_id() {
    let h = Harness::new();
    h.fake.crash_at("launch", 1, true);
    assert!(
        h.start(script(
            "return (await agent({ profile: 'opus', prompt: 'p' })).report"
        ))
        .is_none()
    );
    assert!(matches!(h.work(1), Work::Starting { .. }));
    // The room went down with the agent, and a rebirth brought it back under its pin.
    h.fake.end("L1", None);
    h.fake.restore(
        Pin {
            run: h.id.clone(),
            step: 1,
            attempt: 1,
        },
        "L1",
    );
    h.advance();
    assert_eq!(
        h.work(1),
        Work::Launch {
            launches: vec!["L1".to_owned()],
            handle: Some("agent".to_owned())
        }
    );
    h.fake.end("L1", completed("restored and done"));
    h.advance();
    assert_eq!(h.done(), json!("restored and done"));
    assert_eq!(h.fake.launched().len(), 1);
}

#[test]
fn a_restored_agent_of_an_older_attempt_is_stopped() {
    let h = Harness::new();
    h.start(script(AGENT));
    h.fake.end("L1", None);
    h.advance();
    assert_eq!(h.fake.live()[0].pin.attempt, 2);
    h.fake.restore(
        Pin {
            run: h.id.clone(),
            step: 1,
            attempt: 1,
        },
        "L1",
    );
    h.advance();
    assert_eq!(h.fake.stopped(), ["L1"]);
    let live: Vec<String> = h.fake.live().into_iter().map(|launch| launch.id).collect();
    assert_eq!(live, ["L2"]);
}

#[test]
fn a_launch_whose_outcome_is_unknown_is_found_by_its_pin() {
    let h = Harness::new();
    h.fake
        .answer_next_launch(Launched::Unknown("the launcher timed out".to_owned()));
    h.start(script(AGENT));
    assert!(
        matches!(h.work(1), Work::Launch { ref launches, .. } if launches == &["L1".to_owned()])
    );
    assert_eq!(h.fake.launched().len(), 1);
}

#[test]
fn a_launch_the_room_refuses_fails_invalid_and_stays_counted() {
    let h = Harness::new();
    h.fake
        .answer_next_launch(Launched::Refused("no profile is named opus".to_owned()));
    h.start(script(&format!(
        "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason] }}"
    )));
    assert_eq!(h.done(), json!(["invalid", "no profile is named opus"]));
    assert_eq!(h.record().launches, 1);
}

#[test]
fn a_team_done_with_seats_alive_answers_the_leaders_message_and_stops_its_seats() {
    let h = Harness::new();
    h.start(script(
        "return await team({ team: 'crew', prompt: 'p', worktree: 'w' })",
    ));
    assert_eq!(h.fake.live().len(), 2);
    h.fake.board_done(1, 1, "the crew shipped it");
    h.advance();
    assert_eq!(h.done(), json!({ "report": "the crew shipped it" }));
    assert!(h.fake.live().is_empty());
    assert_eq!(h.fake.stopped(), ["L1", "L2"]);
}

#[test]
fn a_team_whose_seats_ended_without_done_fails_died_and_one_gone_starts_again() {
    let h = Harness::new();
    h.start(script("try { await team({ team: 'crew', prompt: 'p', worktree: 'w' }) } catch (e) { return [e.cause, e.reason] }"));
    h.fake.end("L1", None);
    h.fake.end("L2", None);
    h.advance();
    assert_eq!(
        h.fake
            .live()
            .iter()
            .map(|launch| launch.pin.attempt)
            .collect::<Vec<_>>(),
        [2, 2]
    );
    h.fake.end("L3", completed("left"));
    h.fake.end("L4", None);
    h.advance();
    assert_eq!(
        h.done(),
        json!([
            "died",
            "the team's seats ended and its board never read done"
        ])
    );
}

#[test]
fn launches_past_the_parallel_cap_wait_their_turn_lowest_number_first() {
    let h = Harness::new();
    h.start(script(
        "return await pipeline([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], lane => agent({ profile: 'opus', prompt: 'lane ' + lane }))",
    ));
    assert_eq!(h.fake.live().len(), 8);
    let held = |h: &Harness| -> Vec<u64> {
        h.record()
            .open
            .values()
            .filter(|step| {
                matches!(
                    step.work,
                    Work::Held {
                        hold: Hold::Parallel,
                        ..
                    }
                )
            })
            .map(|step| step.number)
            .collect()
    };
    assert_eq!(held(&h), [9, 10]);
    h.fake.end("L5", completed("5"));
    h.advance();
    assert_eq!(held(&h), [10]);
    assert_eq!(h.fake.live().last().unwrap().pin.step, 9);
}

#[test]
fn a_room_hold_waits_and_fails_capacity_at_give_up_and_skip_capacity_passes_it() {
    let h = Harness::new();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "5h headroom is 3%".to_owned(),
        kind: None,
        key: None,
    }));
    let mut input = h.input(script(&format!(
        "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason] }}"
    )));
    input.give_up = Some("1h".to_owned());
    let status = h.start_with(input).unwrap();
    assert!(
        matches!(h.work(1), Work::Held { hold: Hold::Room { ref reason, .. }, .. } if reason == "5h headroom is 3%")
    );
    assert_eq!(status.next, h.record().give_up);
    h.fake.later(jiff::SignedDuration::from_hours(2));
    h.advance();
    assert_eq!(
        h.done(),
        json!([
            "capacity",
            "the room held the launch past its give_up: 5h headroom is 3%"
        ])
    );

    let h = Harness::new();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "5h headroom is 3%".to_owned(),
        kind: None,
        key: None,
    }));
    h.start(script(
        "return await workflow({ script: \"export default async function () { return (await agent({ profile: 'opus', prompt: 'p' })).report }\", skip_capacity: true })",
    ));
    assert_eq!(
        (h.fake.live().len(), h.fake.calls("launch")),
        (1, 1),
        "skip_capacity of the enclosing call passes the room's hold, and still takes its turn"
    );
}

#[test]
fn a_held_launch_keeps_attempt_launches_and_journal_clean_honours_give_up_and_forwards_skip() {
    use crate::ids::HoldKind;

    let h = Harness::new();
    let held_at = h.fake.now();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "capacity check failing: claude exit 1".to_owned(),
        kind: Some(HoldKind::CheckFailed),
        key: None,
    }));
    h.start(script(AGENT));
    assert_eq!(
        h.work(1),
        Work::Held {
            since: held_at,
            hold: Hold::Room {
                reason: "capacity check failing: claude exit 1".to_owned(),
                kind: Some(HoldKind::CheckFailed),
                key: None,
            },
        },
        "first held launch must park step with hold kind and timestamp"
    );
    assert_eq!(h.record().open[&1].attempt, 0);
    assert_eq!(h.record().launches, 0);
    assert_eq!(
        h.journal()
            .into_iter()
            .filter(|event| matches!(event, Event::Start { .. }))
            .collect::<Vec<_>>(),
        Vec::<Event>::new(),
        "held launch must append no Event::Start"
    );

    h.fake.later(jiff::SignedDuration::from_mins(1));
    h.advance();
    assert_eq!(
        h.work(1),
        Work::Held {
            since: held_at,
            hold: Hold::Room {
                reason: "capacity check failing: claude exit 1".to_owned(),
                kind: Some(HoldKind::CheckFailed),
                key: None,
            },
        },
        "repeated identical hold must preserve since, attempt, and launches"
    );
    assert_eq!(h.record().open[&1].attempt, 0);
    assert_eq!(h.record().launches, 0);
    assert_eq!(
        h.journal()
            .into_iter()
            .filter(|event| matches!(event, Event::Start { .. }))
            .collect::<Vec<_>>(),
        Vec::<Event>::new(),
        "repeated held launch must still append no Event::Start"
    );
    let held = |record: &crate::store::workflow_run::Record| {
        matches!(
            record.open.get(&1).map(|step| &step.work),
            Some(Work::Held { .. })
        )
    };
    assert_eq!(
        h.fake
            .shown()
            .iter()
            .filter(|(before, after)| !held(before) && held(after))
            .count(),
        1,
        "a hold that stays must show the room one hold edge"
    );

    h.fake.set_launch_hold(None);
    h.advance();
    assert!(
        matches!(h.work(1), Work::Launch { .. }),
        "step must launch once hold clears: {:?}",
        h.work(1)
    );
    assert_eq!(h.record().open[&1].attempt, 1);
    assert_eq!(h.record().launches, 1);
    assert_eq!(h.fake.live()[0].pin.attempt, 1);
    assert_eq!(
        h.journal()
            .into_iter()
            .filter(|event| matches!(event, Event::Start { .. }))
            .collect::<Vec<_>>(),
        vec![Event::Start {
            step: 1,
            attempt: 1,
        }]
    );

    let h = Harness::new();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "2 of 2 agents open".to_owned(),
        kind: Some(HoldKind::MachineCap),
        key: None,
    }));
    let mut input = h.input(script(&format!(
        "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason] }}"
    )));
    input.give_up = Some("1h".to_owned());
    let status = h.start_with(input).unwrap();
    assert!(matches!(
        h.work(1),
        Work::Held {
            hold: Hold::Room {
                kind: Some(HoldKind::MachineCap),
                ..
            },
            ..
        }
    ));
    assert_eq!(status.next, h.record().give_up);
    h.fake.later(jiff::SignedDuration::from_hours(2));
    h.advance();
    assert_eq!(
        h.done(),
        json!([
            "capacity",
            "the room held the launch past its give_up: 2 of 2 agents open"
        ])
    );
    assert_eq!(h.record().launches, 0);
    assert_eq!(h.lines()[0].attempts, Some(0));
    assert_eq!(
        h.journal()
            .into_iter()
            .filter(|event| matches!(event, Event::Start { .. }))
            .collect::<Vec<_>>(),
        Vec::<Event>::new()
    );

    let h = Harness::new();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "2 of 2 agents open".to_owned(),
        kind: Some(HoldKind::MachineCap),
        key: None,
    }));
    h.start(script(
        "return await workflow({ script: \"export default async function () { return (await agent({ profile: 'opus', prompt: 'p' })).report }\", skip_capacity: true })",
    ));
    assert_eq!(h.fake.live().len(), 1);
    assert_eq!(h.fake.launch_skips(), vec![true]);

    let h = Harness::new();
    h.fake.crash_at("launch", 1, false);
    assert!(h.start(script(AGENT)).is_none());
    assert!(matches!(h.work(1), Work::Starting { .. }));
    assert_eq!(h.record().open[&1].attempt, 1);
    assert_eq!(h.record().launches, 1);
    assert_eq!(
        h.journal()
            .into_iter()
            .filter(|event| matches!(event, Event::Start { .. }))
            .collect::<Vec<_>>(),
        Vec::<Event>::new()
    );
    h.fake.reborn();
    h.advance();
    assert!(matches!(h.work(1), Work::Launch { .. }));
    assert_eq!(h.record().open[&1].attempt, 2);
    assert_eq!(h.record().launches, 2);
    assert_eq!(h.fake.live()[0].pin.attempt, 2);
    assert_eq!(
        h.journal()
            .into_iter()
            .filter(|event| matches!(event, Event::Start { .. }))
            .collect::<Vec<_>>(),
        vec![
            Event::Start {
                step: 1,
                attempt: 1,
            },
            Event::Start {
                step: 1,
                attempt: 2,
            },
        ]
    );
}

#[test]
fn a_refusal_from_admit_fails_the_call_invalid() {
    let h = Harness::new();
    h.fake.set_admit(Admit::PolicyRefused(
        "cannot launch: config.toml unreadable".to_owned(),
    ));
    h.start(script(&format!(
        "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason] }}"
    )));
    assert_eq!(
        h.done(),
        json!(["invalid", "cannot launch: config.toml unreadable"])
    );
    assert_eq!(h.record().launches, 0);
}

#[test]
fn a_called_workflow_runs_in_the_run_with_no_line_of_its_own() {
    let h = Harness::new();
    let child = h.workflow("child", "const at = await now()\nreturn { at, n: args.n }");
    h.fake.install("child", &child);
    h.start(script(
        "return await workflow({ name: 'child', args: { n: 2 } })",
    ));
    assert_eq!(
        h.done(),
        json!({ "at": h.fake.now().as_millisecond(), "n": 2 })
    );
    let numbers: Vec<(u64, String)> = h
        .lines()
        .into_iter()
        .map(|line| (line.number, line.block))
        .collect();
    assert_eq!(numbers, [(2, "now".to_owned())]);
}

#[test]
fn a_workflow_calls_timeout_drops_the_steps_under_it_and_stops_their_work() {
    let h = Harness::new();
    h.start(script(
        "try { await workflow({ script: \"export default async function () { await agent({ profile: 'opus', prompt: 'p' }) }\", timeout: '1m' }) } catch (e) { return [e.cause, e.step] }",
    ));
    assert_eq!(h.fake.live().len(), 1);
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.advance();
    assert_eq!(h.done(), json!(["timeout", 1]));
    assert_eq!(h.fake.stopped(), ["L1"]);
    assert_eq!(h.lines().len(), 1);
}

#[test]
fn a_step_still_open_when_its_workflow_call_returns_is_stopped() {
    let h = Harness::new();
    h.start(script(
        "return await workflow({ script: \"export default async function () { agent({ profile: 'opus', prompt: 'p' }); await now(); return 'early' }\" })",
    ));
    assert_eq!(h.done(), json!("early"));
    assert_eq!(h.fake.stopped(), ["L1"]);
}

#[test]
fn a_workflow_call_whose_read_is_refused_fails_invalid_at_its_number_and_the_refusal_is_kept() {
    let h = Harness::new();
    h.start(script(
        "try { await workflow({ name: 'missing' }) } catch (e) { return [e.cause, e.reason, e.step] }",
    ));
    assert_eq!(
        h.done(),
        json!(["invalid", "no installed workflow is named `missing`", 1])
    );
    let sealed = store::sealed(&h.state.workflow_run(&h.id).files(1).join("1"))
        .unwrap()
        .unwrap();
    assert_eq!(
        sealed.refusal.as_deref(),
        Some("no installed workflow is named `missing`")
    );
}

#[test]
fn a_called_workflow_reads_its_own_files_and_a_relative_path_against_its_callers_directory() {
    let h = Harness::new();
    let root = h.workflow("flow", "return await workflow({ path: 'inner' })");
    std::fs::create_dir_all(root.join("inner")).unwrap();
    std::fs::write(
        root.join("inner/workflow.js"),
        module("return file('note.md')"),
    )
    .unwrap();
    std::fs::write(root.join("inner/note.md"), "inner note").unwrap();
    h.start(Origin::Path(root));
    assert_eq!(h.done(), json!("inner note"));
}

#[test]
fn a_called_directory_with_no_script_fails_its_call_invalid() {
    let h = Harness::new();
    let dir = h.workflow(
        "flow",
        "const out = []
         for (const path of ['checks', 'old']) {
           try { await workflow({ path }) } catch (e) { out.push([e.cause, e.step, e.reason]) }
         }
         return out",
    );
    std::fs::create_dir_all(dir.join("checks")).unwrap();
    std::fs::create_dir_all(dir.join("old")).unwrap();
    std::fs::write(dir.join("old/workflow.toml"), "").unwrap();
    h.start(Origin::Path(dir.clone()));
    assert_eq!(
        h.done(),
        json!([
            [
                "invalid",
                1,
                format!("{} holds no `workflow.js`", dir.join("checks").display())
            ],
            [
                "invalid",
                2,
                crate::packs::require_script(&dir.join("old")).unwrap_err()
            ]
        ])
    );
}

#[test]
fn a_done_teams_seats_are_stopped_before_the_next_launch() {
    let h = Harness::new();
    h.start(script(
        "await team({ team: 'crew', prompt: 'one', worktree: 'w' })\n\
         return (await team({ team: 'crew', prompt: 'two', worktree: 'w' })).report",
    ));
    h.fake.board_done(1, 1, "one done");
    h.advance();
    let order: Vec<&str> = h
        .fake
        .trail()
        .into_iter()
        .filter(|call| matches!(*call, "launch" | "stop_launches"))
        .collect();
    assert_eq!(order, ["launch", "stop_launches", "launch"]);
    assert_eq!(h.fake.stopped(), ["L1", "L2"]);
}

#[test]
fn the_room_admits_each_launch_by_its_call() {
    let h = Harness::new();
    h.fake.set_launch_hold_for(
        "a",
        Launched::Held {
            reason: "profile a has no headroom".to_owned(),
            kind: None,
            key: None,
        },
    );
    h.start(script(
        "const a = agent({ profile: 'a', prompt: 'p' })\n\
         const b = agent({ profile: 'b', prompt: 'p' })\n\
         return [(await a).report, (await b).report]",
    ));
    assert!(
        matches!(
            h.work(1),
            Work::Held {
                hold: Hold::Room { .. },
                ..
            }
        ),
        "{:?}",
        h.work(1)
    );
    assert!(matches!(h.work(2), Work::Launch { .. }), "{:?}", h.work(2));
}

#[test]
fn a_workflow_call_and_its_child_expiring_together_owe_the_childs_stop_once() {
    let h = Harness::new();
    h.start(script(
        "try { await workflow({ script: \"export default async function () { return (await agent({ profile: 'c', prompt: 'c', timeout: '1m' })).report }\", timeout: '1m' }) } catch (e) { return e.cause }",
    ));
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
    let stops = h
        .journal()
        .into_iter()
        .filter(|event| matches!(event, Event::Stop { .. }))
        .count();
    assert_eq!(stops, 1, "{:#?}", h.journal());
}

#[test]
fn an_agent_given_schema_null_completes_with_its_report() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p', schema: null })).report",
    ));
    h.fake.end("L1", completed("plain"));
    h.advance();
    assert_eq!(h.done(), json!("plain"));
}

#[test]
fn a_launch_waits_while_a_stop_of_launches_is_owed_and_the_advance_returns() {
    let h = Harness::new();
    h.start(script(
        "await team({ team: 'crew', prompt: 'one', worktree: 'w' })\n\
         return (await team({ team: 'crew', prompt: 'two', worktree: 'w' })).report",
    ));
    h.fake.board_done(1, 1, "one done");
    h.fake.fail("stop_launches", true);
    assert!(h.advance().is_some());
    assert_eq!(
        h.fake.launched().len(),
        2,
        "no launch beside the live seats"
    );
    assert!(matches!(h.work(2), Work::Due), "{:?}", h.work(2));
    h.fake.fail("stop_launches", false);
    h.advance();
    assert_eq!(h.fake.stopped(), ["L1", "L2"]);
    assert_eq!(h.fake.live().len(), 2);
}

#[cfg(unix)]
#[test]
fn a_called_script_the_run_cannot_read_fails_its_call_invalid() {
    let h = Harness::new();
    // Apart from the run's own directory, which the run copies whole.
    let dir = h.workflow("called", "return 1");
    let linked = dir.join("linked");
    let flow = h.workflow(
        "flow",
        &format!(
            "try {{ await workflow({{ path: '{}' }}); return null }} \
             catch (e) {{ return [e.cause, e.reason] }}",
            linked.display()
        ),
    );
    // A dangling symlink inside a workflow directory fails `copy_tree`'s `canonicalize` with
    // `NotFound` even as root, reaching the `NotFound | PermissionDenied` refusal arm.
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(linked.join("workflow.js"), module("return 1")).unwrap();
    let broken = linked.join("broken.js");
    std::os::unix::fs::symlink("missing.js", &broken).unwrap();
    let ran = caught(|| start(&h.state, &h.room, h.input(Origin::Path(flow))));
    assert!(ran.is_some());
    let done = h.done();
    let call = done.as_array().unwrap();
    assert_eq!(call.len(), 2, "{done}");
    assert_eq!(call[0], json!("invalid"), "{done}");
    let reason = call[1].as_str().unwrap();
    assert!(
        reason.starts_with(&format!("reading {}: ", broken.display())),
        "{done}"
    );
}

#[test]
fn a_launch_whose_outcome_is_unknown_hands_its_step_back_when_the_launches_do_not_list() {
    let h = Harness::new();
    h.fake
        .answer_next_launch(Launched::Unknown("the launcher timed out".to_owned()));
    let fake = Rc::clone(&h.fake);
    h.fake.hook_after("launch", move || {
        fake.fail("launches", true);
        true
    });
    assert!(start(&h.state, &h.room, h.input(script(AGENT))).is_err());
    assert!(matches!(h.work(1), Work::Due), "{:?}", h.work(1));
}

#[test]
fn step_owner_reaches_admit_launch_and_book_across_nested_calls() {
    let h = Harness::new();
    let inline_under_root = module(
        "await agent({ profile: 'root-script-agent', prompt: 'p' })\n\
         await schedule({ name: 'root-script-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'root-script-agent', prompt: 'p' } })\n\
         return 'sr'",
    );
    let inline_under_child = module(
        "await agent({ profile: 'child-script-agent', prompt: 'p' })\n\
         await schedule({ name: 'child-script-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'child-script-agent', prompt: 'p' } })\n\
         return 'sc'",
    );
    let inline_under_path = module(
        "await agent({ profile: 'path-script-agent', prompt: 'p' })\n\
         await schedule({ name: 'path-script-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'path-script-agent', prompt: 'p' } })\n\
         return 'sp'",
    );
    let root = h.workflow(
        "land",
        &format!(
            "await agent({{ profile: 'root-agent', prompt: 'p' }})\n\
             await schedule({{ name: 'root-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: {{ profile: 'root-agent', prompt: 'p' }} }})\n\
             await workflow({{ script: {} }})\n\
             await workflow({{ path: 'land_rel.js' }})\n\
             return await workflow({{ name: 'child' }})",
            serde_json::to_string(&inline_under_root).unwrap()
        ),
    );
    std::fs::write(
        root.join("land_rel.js"),
        module(
            "await agent({ profile: 'root-path-agent', prompt: 'p' })\n\
             await schedule({ name: 'root-path-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'root-path-agent', prompt: 'p' } })\n\
             return 'rp'",
        ),
    )
    .unwrap();
    let child = h.workflow(
        "child",
        &format!(
            "await agent({{ profile: 'child-agent', prompt: 'p' }})\n\
             await schedule({{ name: 'child-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: {{ profile: 'child-agent', prompt: 'p' }} }})\n\
             await workflow({{ script: {} }})\n\
             await workflow({{ name: 'grandchild' }})\n\
             return await workflow({{ path: 'rel.js' }})",
            serde_json::to_string(&inline_under_child).unwrap()
        ),
    );
    let grandchild = h.workflow(
        "grandchild",
        "await agent({ profile: 'grandchild-agent', prompt: 'p' })\n\
         await schedule({ name: 'grandchild-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'grandchild-agent', prompt: 'p' } })\n\
         return 'gc'",
    );
    std::fs::write(
        child.join("rel.js"),
        module(&format!(
            "await agent({{ profile: 'path-agent', prompt: 'p' }})\n\
             await schedule({{ name: 'path-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: {{ profile: 'path-agent', prompt: 'p' }} }})\n\
             await workflow({{ script: {} }})\n\
             return 'ok'",
            serde_json::to_string(&inline_under_path).unwrap()
        )),
    )
    .unwrap();
    h.fake.install_repo("land", &root);
    h.fake.install("child", &child);
    h.fake.install("grandchild", &grandchild);
    h.start(Origin::Name("land".to_owned()));
    for id in ["L1", "L2", "L3", "L4", "L5", "L6", "L7", "L8"] {
        h.fake.end(id, completed("done"));
        h.advance();
    }
    assert_eq!(h.done(), json!("ok"));
    let expected = [
        (
            "root",
            StepScope::Workflow {
                name: "land".to_owned(),
                tier: WorkflowTier::Repo,
            },
        ),
        (
            "root-script",
            StepScope::Workflow {
                name: "land".to_owned(),
                tier: WorkflowTier::Repo,
            },
        ),
        (
            "root-path",
            StepScope::PathUnder {
                name: "land".to_owned(),
                tier: WorkflowTier::Repo,
            },
        ),
        (
            "child",
            StepScope::Workflow {
                name: "child".to_owned(),
                tier: WorkflowTier::Machine,
            },
        ),
        (
            "child-script",
            StepScope::Workflow {
                name: "child".to_owned(),
                tier: WorkflowTier::Machine,
            },
        ),
        (
            "grandchild",
            StepScope::Workflow {
                name: "grandchild".to_owned(),
                tier: WorkflowTier::Machine,
            },
        ),
        (
            "path",
            StepScope::PathUnder {
                name: "child".to_owned(),
                tier: WorkflowTier::Machine,
            },
        ),
        (
            "path-script",
            StepScope::PathUnder {
                name: "child".to_owned(),
                tier: WorkflowTier::Machine,
            },
        ),
    ];
    let agents: Vec<_> = expected
        .iter()
        .map(|(k, scope)| (format!("{k}-agent"), scope.clone()))
        .collect();
    let scheds: Vec<_> = expected
        .iter()
        .map(|(k, scope)| (format!("{k}-sched"), scope.clone()))
        .collect();
    assert_eq!(h.fake.launch_owners(), agents);
    assert_eq!(h.fake.booking_owners(), scheds);

    let h2 = Harness::new();
    let path_root = h2.workflow(
        "by-path",
        "await agent({ profile: 'path-root-agent', prompt: 'p' })\n\
         await schedule({ name: 'path-root-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'path-root-agent', prompt: 'p' } })\n\
         await workflow({ path: 'helper.js' })\n\
         return await workflow({ name: 'callee' })",
    );
    std::fs::write(
        path_root.join("helper.js"),
        module(
            "await agent({ profile: 'path-helper-agent', prompt: 'p' })\n\
             await schedule({ name: 'path-helper-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'path-helper-agent', prompt: 'p' } })\n\
             return 'h'",
        ),
    )
    .unwrap();
    let callee = h2.workflow(
        "callee",
        "await agent({ profile: 'callee-agent', prompt: 'p' })\n\
         await schedule({ name: 'callee-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'callee-agent', prompt: 'p' } })\n\
         return 'from-path'",
    );
    h2.fake.install("callee", &callee);
    h2.start(Origin::Path(path_root));
    for id in ["L1", "L2", "L3"] {
        h2.fake.end(id, completed("done"));
        h2.advance();
    }
    assert_eq!(h2.done(), json!("from-path"));
    assert_eq!(
        h2.fake.launch_owners(),
        [
            ("path-root-agent".to_owned(), StepScope::Doorway),
            ("path-helper-agent".to_owned(), StepScope::Doorway),
            (
                "callee-agent".to_owned(),
                StepScope::Workflow {
                    name: "callee".to_owned(),
                    tier: WorkflowTier::Machine,
                }
            ),
        ]
    );
    assert_eq!(
        h2.fake.booking_owners(),
        [
            ("path-root-sched".to_owned(), StepScope::Doorway),
            ("path-helper-sched".to_owned(), StepScope::Doorway),
            (
                "callee-sched".to_owned(),
                StepScope::Workflow {
                    name: "callee".to_owned(),
                    tier: WorkflowTier::Machine,
                }
            ),
        ]
    );
}

#[test]
fn step_under_old_shape_open_workflow_call_fails_invalid_without_launching_or_booking() {
    // Held agent step under an open `workflow` call rewritten to the old `{ source, value }` shape
    // fails `invalid` without calling `admit` or `launch` unowned.
    let h = Harness::new();
    let child = h.workflow(
        "child",
        "await agent({ profile: 'child-agent', prompt: 'p' })\nreturn 'done'",
    );
    h.fake.install("child", &child);
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "busy".to_owned(),
        kind: None,
        key: None,
    }));
    h.start(script("return await workflow({ name: 'child' })"));
    let admits_before = h.fake.calls("admit");
    assert!(admits_before >= 1);
    assert!(h.fake.launch_owners().is_empty());

    h.edit_record(|record| {
        record.open.get_mut(&1).unwrap().object = json!({ "source": "name", "value": "child" });
    });
    h.fake.set_launch_hold(None);
    h.advance();

    assert_eq!(
        h.fake.calls("admit"),
        admits_before,
        "admit must not run for a step under an old-shape workflow call"
    );
    assert!(
        h.fake.launch_owners().is_empty(),
        "step under an old-shape workflow call must never launch unowned"
    );
    let (reason, step, failure) = h.failed();
    assert_eq!(step, Some(2));
    assert_eq!(
        failure.as_ref().and_then(|f| f["cause"].as_str()),
        Some("invalid"),
        "{failure:?}"
    );
    assert!(
        reason.contains("old call shape")
            && reason.contains("`name`")
            && reason.contains("`path`")
            && reason.contains("`script`")
            && reason.contains("update the script"),
        "unexpected old-shape agent refusal: {reason}"
    );

    // Due schedule step nested through an inner `script` call under an old-shape outer `workflow`
    // call fails `invalid` without calling `book` unowned.
    let h2 = Harness::new();
    let sched_child = h2.workflow(
        "sched-child",
        "return await workflow({ script: \"export default async function () { \
           return await schedule({ name: 'later', trigger: 'at', value: '5m', tool: 'agent', \
             arguments: { profile: 'p', prompt: 'p' } }) }\" })",
    );
    h2.fake.install("sched-child", &sched_child);
    h2.fake.crash_at("book", 1, false);
    assert!(
        h2.start(script("return await workflow({ name: 'sched-child' })"))
            .is_none()
    );
    assert!(h2.fake.booking_owners().is_empty());
    assert_eq!(h2.fake.calls("book"), 1);

    h2.edit_record(|record| {
        record.open.get_mut(&1).unwrap().object =
            json!({ "source": "name", "value": "sched-child" });
    });
    h2.advance();

    assert_eq!(
        h2.fake.calls("book"),
        1,
        "book must not run for a step under an old-shape workflow call"
    );
    assert!(h2.fake.booking_owners().is_empty());
    let (reason, step, failure) = h2.failed();
    assert_eq!(step, Some(3));
    assert_eq!(
        failure.as_ref().and_then(|f| f["cause"].as_str()),
        Some("invalid"),
        "{failure:?}"
    );
    assert!(
        reason.contains("old call shape")
            && reason.contains("`name`")
            && reason.contains("`path`")
            && reason.contains("`script`")
            && reason.contains("update the script"),
        "unexpected old-shape schedule refusal: {reason}"
    );
}

#[test]
fn seal_allows_name_call_with_embedded_trees_and_refuses_path_or_unsafe_name() {
    let h = Harness::new();
    let path_flow = h.workflow("path-flow", "return 'ok'");
    std::fs::create_dir_all(path_flow.join("agents")).unwrap();
    std::fs::create_dir_all(path_flow.join("subagents")).unwrap();
    let err = create(&h.state, &h.room, h.input(Origin::Path(path_flow.clone())))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(&path_flow.display().to_string()),
        "expected folder path in refusal: {err}"
    );
    assert!(
        err.contains("agents/") && err.contains("subagents/"),
        "expected both trees named in refusal: {err}"
    );
    assert!(
        err.contains("workflows") && err.contains("by name"),
        "expected install-and-start-by-name fix in refusal: {err}"
    );

    let root = h.workflow(
        "land",
        "const installed = await workflow({ name: 'child-installed' })\n\
         const refused = []\n\
         for (const call of [\n\
           { path: 'child-rel' },\n\
           { name: 'pr.child' },\n\
           { path: 'child-empty-embedded' },\n\
         ]) {\n\
           try { await workflow(call) } catch (e) { refused.push([e.cause, e.reason]) }\n\
         }\n\
         return { installed, refused }",
    );
    std::fs::create_dir_all(root.join("agents")).unwrap();
    let child_installed = h.workflow("child-installed", "return 'child'");
    std::fs::create_dir_all(child_installed.join("agents")).unwrap();
    let child_rel = root.join("child-rel");
    std::fs::create_dir_all(child_rel.join("subagents")).unwrap();
    std::fs::write(child_rel.join("workflow.js"), module("return 'rel'")).unwrap();
    let child_empty = root.join("child-empty-embedded");
    std::fs::create_dir_all(child_empty.join("agents")).unwrap();
    let unsafe_child = h.workflow("pr.child", "return 'unsafe'");
    std::fs::create_dir_all(unsafe_child.join("agents")).unwrap();
    h.fake.install("land", &root);
    h.fake.install("child-installed", &child_installed);
    h.fake.install("pr.child", &unsafe_child);
    h.start(Origin::Name("land".to_owned()));
    let done = h.done();
    assert_eq!(done["installed"], json!("child"), "{done}");
    let refused = done["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 3, "{done}");
    assert_eq!(refused[0][0], json!("invalid"), "{done}");
    let rel_reason = refused[0][1].as_str().unwrap();
    assert!(
        rel_reason.contains(&child_rel.display().to_string())
            && rel_reason.contains("subagents/")
            && rel_reason.contains("workflows")
            && rel_reason.contains("by name")
            && !rel_reason.contains("started directly"),
        "unexpected nested path refusal: {rel_reason}"
    );
    assert_eq!(refused[1][0], json!("invalid"), "{done}");
    let unsafe_reason = refused[1][1].as_str().unwrap();
    assert!(
        unsafe_reason.contains(&unsafe_child.display().to_string())
            && unsafe_reason.contains("agents/")
            && unsafe_reason.contains("pr.child")
            && unsafe_reason.contains("rename")
            && !unsafe_reason.contains("started directly"),
        "unexpected nested unsafe-name refusal: {unsafe_reason}"
    );

    let expected_empty_reason =
        crate::packs::refuse_embedded_trees(&child_empty, None).unwrap_err();
    let replay = super::super::files::replay_reader(
        Some(root.clone()),
        crate::agents::WorkflowTier::Doorway,
        |_name, _allow_repo| Ok(None),
    );
    let replay_empty_reason = replay(&crate::harness::workflow_script::Calling {
        number: 1,
        parent: None,
        target: crate::harness::block::WorkflowTarget::Path("child-empty-embedded"),
        cwd: None,
    })
    .err()
    .expect("entry-less embedded-tree dir must refuse in replay");
    assert_eq!(
        vec![
            ("seal_cause", refused[2][0].as_str().unwrap_or_default()),
            ("seal_reason", refused[2][1].as_str().unwrap_or_default()),
            ("replay_reason", replay_empty_reason.as_str()),
        ],
        vec![
            ("seal_cause", "invalid"),
            ("seal_reason", expected_empty_reason.as_str()),
            ("replay_reason", expected_empty_reason.as_str()),
        ]
    );
}

#[test]
fn seal_refuses_unsafe_installed_workflow_name_with_embedded_trees() {
    let h = Harness::new();
    let unsafe_with_trees = h.workflow("pr.land", "return 'ok'");
    std::fs::create_dir_all(unsafe_with_trees.join("agents")).unwrap();
    h.fake.install("pr.land", &unsafe_with_trees);
    let err = create(
        &h.state,
        &h.room,
        h.input(Origin::Name("pr.land".to_owned())),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains(&unsafe_with_trees.display().to_string())
            && err.contains("agents/")
            && err.contains("pr.land")
            && err.contains("rename"),
        "expected unsafe-name rename refusal on start: {err}"
    );

    let unsafe_plain = h.workflow("pr.plain", "return 'ok'");
    h.fake.install("pr.plain", &unsafe_plain);
    let h2 = Harness::new();
    h2.fake.install("pr.plain", &unsafe_plain);
    h2.start(Origin::Name("pr.plain".to_owned()));
    assert_eq!(h2.done(), json!("ok"));
}

#[test]
fn a_workflow_folder_with_a_helper_is_sealed_and_runs_and_missing_helper_refuses_start() {
    let h = Harness::new();
    let dir = h.dir_path().join("with-helper");
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::write(
        dir.join("lib/step.js"),
        "export async function run() { return (await shell({ command: 'echo hi' })).stdout.trim() }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("workflow.js"),
        format!(
            "{META}\
             import {{ run }} from './lib/step.js'\n\
             export default async function () {{ return await run() }}\n"
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    // Editing the origin helper after start does not affect the sealed copy.
    std::fs::write(
        dir.join("lib/step.js"),
        "export async function run() { return 'edited' }\n",
    )
    .unwrap();
    h.run_hosts();
    assert_eq!(h.done(), json!("hi"));

    let broken = h.dir_path().join("missing-helper");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(
        broken.join("workflow.js"),
        format!(
            "{META}\
             import {{ nope }} from './missing.js'\n\
             export default async function () {{ return nope }}\n"
        ),
    )
    .unwrap();
    let err = create(&h.state, &h.room, h.input(Origin::Path(broken)))
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "the workflow's script does not load: cannot import './missing.js': file does not exist"
    );
}

#[test]
fn a_sleep_opens_until_now_plus_duration_and_answers_null_when_due() {
    let h = Harness::new();
    let started = h.fake.now();
    let until = started + jiff::SignedDuration::from_mins(15);
    let status = h
        .start(script(
            "const slept = await sleep('15m')\nconst at = await now()\nreturn [slept, at]",
        ))
        .unwrap();
    let step = &h.record().open[&1];
    assert_eq!(step.work, Work::Sleep { until });
    assert_eq!(step.expires, None);
    assert_eq!(step.summary, "15m");
    assert_eq!(status.next, Some(until));
    assert_eq!(
        (
            h.fake.calls("admit"),
            h.fake.calls("launch"),
            h.fake.calls("start_host"),
            h.fake.calls("look"),
            h.fake.calls("book"),
        ),
        (0, 0, 0, 0, 0)
    );

    // Before `until`, advancing leaves the sleep open with nothing settled.
    h.fake.later(jiff::SignedDuration::from_secs(15 * 60 - 1));
    let before = h.advance().unwrap();
    assert_eq!(h.work(1), Work::Sleep { until });
    assert_eq!(before.next, Some(until));
    assert!(h.lines().is_empty());

    // At `until`, a single advance answers `null` and executes the script's next call in the same
    // advance.
    h.fake.later(jiff::SignedDuration::from_secs(1));
    h.advance();
    assert_eq!(h.done(), json!([null, until.as_millisecond()]));
    let lines = h.lines();
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert_eq!(lines[0].block, "sleep");
    assert_eq!(lines[0].settled, Settled::Result(Value::Null));
    assert_eq!(lines[1].block, "now");
}

#[test]
fn a_sleep_fails_invalid_on_a_bad_duration_and_drops_under_a_workflow_timeout_and_resumes_afresh() {
    // Bad duration fails invalid without opening a step.
    let bad = Harness::new();
    bad.start(script(
        "try { await sleep('soon') } catch (e) { return [e.block, e.cause, e.step] }",
    ));
    assert_eq!(bad.done(), json!(["sleep", "invalid", null]));
    assert!(bad.lines().is_empty());

    // A workflow call's timeout drops a sleep under it.
    let timed = Harness::new();
    timed.start(script(
        "try { await workflow({ script: \"export default async function () { await sleep('15m') }\", timeout: '1m' }) } catch (e) { return [e.cause, e.step] }",
    ));
    assert!(matches!(timed.work(2), Work::Sleep { .. }));
    timed.fake.later(jiff::SignedDuration::from_mins(2));
    timed.advance();
    assert_eq!(timed.done(), json!(["timeout", 1]));
    assert!(timed.record().open.is_empty());

    // An agent open beside a sleep does not move `until`, and the sleep still settles at `until`.
    let beside = Harness::new();
    let started = beside.fake.now();
    let until = started + jiff::SignedDuration::from_mins(5);
    beside.start(script(
        "const a = agent({ profile: 'opus', prompt: 'ask' })\n\
         const s = await sleep('5m')\n\
         const r = await a\n\
         return [s, r.report]",
    ));
    assert_eq!(beside.work(2), Work::Sleep { until });
    assert_eq!(beside.fake.live().len(), 1);
    beside.fake.later(jiff::SignedDuration::from_mins(3));
    beside.advance();
    assert_eq!(beside.work(2), Work::Sleep { until });
    beside.fake.later(jiff::SignedDuration::from_mins(2));
    beside.advance();
    assert!(!beside.record().open.contains_key(&2));
    assert_eq!(beside.lines().len(), 1);
    assert_eq!(beside.lines()[0].settled, Settled::Result(Value::Null));
    let launch_id = beside.fake.live()[0].id.clone();
    beside.fake.end(&launch_id, completed("done"));
    beside.advance();
    assert_eq!(beside.done(), json!([null, "done"]));

    // Resuming a canceled run with an unanswered sleep opens the sleep afresh from the resume time.
    let resumed = Harness::new();
    resumed.start(script("await sleep('10m')\nreturn 'woke'"));
    let first_until = match resumed.work(1) {
        Work::Sleep { until } => until,
        other => panic!("expected Work::Sleep, got {other:?}"),
    };
    cancel(&resumed.state, &resumed.room, &resumed.id).unwrap();
    resumed.fake.later(jiff::SignedDuration::from_mins(4));
    let resumed_at = resumed.fake.now();
    resume(&resumed.state, &resumed.room, &resumed.id, None, None).unwrap();
    let second_until = resumed_at + jiff::SignedDuration::from_mins(10);
    assert_ne!(first_until, second_until);
    assert_eq!(
        resumed.work(1),
        Work::Sleep {
            until: second_until
        }
    );
}

#[test]
fn workflow_cwd_sets_the_base_for_admit_launch_watch_and_book_across_nested_calls() {
    let h = Harness::new();
    let a = h.checkout.join("a");
    let ab = a.join("b");
    let ab_sub = ab.join("sub");
    std::fs::create_dir_all(&ab_sub).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_leaf = outside.path().join("leaf");
    std::fs::create_dir_all(&outside_leaf).unwrap();

    for when in ["ci=passed", "pr=merged", "pr=closed", "ci=failed"] {
        h.fake.set_look(
            when,
            Look {
                truth: Some(true),
                readings: BTreeMap::new(),
            },
        );
    }

    let root = h.workflow(
        "root",
        "await agent({ profile: 'root-agent', prompt: 'p' })\n\
         await watch({ when: 'ci=passed' })\n\
         await schedule({ name: 'root-sched', trigger: 'at', value: '5m', tool: 'shell', arguments: { command: 'true' } })\n\
         return await workflow({ name: 'outer', cwd: 'a' })",
    );
    let outer = h.workflow(
        "outer",
        "return await workflow({ name: 'inner', cwd: 'b' })",
    );
    let inner = h.workflow(
        "inner",
        &format!(
            "await agent({{ profile: 'ab-agent', prompt: 'p' }})\n\
             await watch({{ when: 'pr=merged' }})\n\
             await watch({{ when: 'pr=closed', cwd: 'sub' }})\n\
             await schedule({{ name: 'ab-sched', trigger: 'at', value: '5m', tool: 'shell', arguments: {{ command: 'true' }} }})\n\
             await team({{ team: 'ab-team', prompt: 'p', worktree: 'wt' }})\n\
             return await workflow({{ name: 'abs', cwd: {} }})",
            serde_json::to_string(&outside.path().display().to_string()).unwrap()
        ),
    );
    let abs = h.workflow(
        "abs",
        "return await workflow({ name: 'leaf', cwd: 'leaf' })",
    );
    let leaf = h.workflow(
        "leaf",
        "await agent({ profile: 'leaf-agent', prompt: 'p' })\n\
         await watch({ when: 'ci=failed' })\n\
         await schedule({ name: 'leaf-sched', trigger: 'at', value: '5m', tool: 'shell', arguments: { command: 'true' } })\n\
         return 'done'",
    );
    for (name, dir) in [
        ("root", &root),
        ("outer", &outer),
        ("inner", &inner),
        ("abs", &abs),
        ("leaf", &leaf),
    ] {
        h.fake.install(name, dir);
    }

    h.start(Origin::Name("root".to_owned()));
    // Complete root-agent (L1), ab-agent (L2), ab-team (L3 + L4), leaf-agent (L5).
    h.fake.end("L1", completed("r"));
    h.advance();
    h.fake.end("L2", completed("ab"));
    h.advance();
    let team_step = h
        .record()
        .open
        .values()
        .find(|step| step.block == "team")
        .expect("team step open")
        .number;
    h.fake.board_done(team_step, 1, "team-done");
    h.advance();
    h.fake.end("L5", completed("leaf"));
    h.advance();

    assert_eq!(h.done(), json!("done"));
    assert_eq!(
        h.fake.launch_dirs(),
        [
            ("root-agent".to_owned(), h.checkout.clone()),
            ("ab-agent".to_owned(), ab.clone()),
            ("ab-team".to_owned(), ab.clone()),
            ("ab-team".to_owned(), ab.clone()),
            ("leaf-agent".to_owned(), outside_leaf.clone()),
        ]
    );
    assert_eq!(
        h.fake.look_dirs(),
        [
            ("ci=passed".to_owned(), h.checkout.clone()),
            ("pr=merged".to_owned(), ab.clone()),
            ("pr=closed".to_owned(), ab_sub),
            ("ci=failed".to_owned(), outside_leaf.clone()),
        ]
    );
    assert_eq!(
        h.fake.booking_dirs(),
        [
            ("root-sched".to_owned(), h.checkout.clone()),
            ("ab-sched".to_owned(), ab),
            ("leaf-sched".to_owned(), outside_leaf),
        ]
    );
}

#[test]
fn workflow_cwd_missing_or_file_fails_invalid_and_starts_nothing_under_it() {
    let h = Harness::new();
    let existing = h.checkout.join("a");
    std::fs::create_dir_all(&existing).unwrap();
    let plain_file = h.checkout.join("plain.txt");
    std::fs::write(&plain_file, "not a dir").unwrap();

    let zero_step = h.workflow("zero", "return 'should-not-run'");
    let with_work = h.workflow(
        "with-work",
        "await agent({ profile: 'never', prompt: 'p' })\n\
         await schedule({ name: 'never-s', trigger: 'at', value: '5m', tool: 'shell', arguments: { command: 'true' } })\n\
         return 'should-not-run'",
    );
    let nested_bad = h.workflow(
        "nested-bad",
        "try { await workflow({ name: 'with-work', cwd: 'missing-inner' }) }\n\
         catch (e) { return [e.block, e.cause, e.reason] }",
    );
    h.fake.install("zero", &zero_step);
    h.fake.install("with-work", &with_work);
    h.fake.install("nested-bad", &nested_bad);

    h.start(script(
        "const caught = []\n\
         for (const call of [\n\
           { name: 'zero', cwd: 'no-such-dir' },\n\
           { name: 'with-work', cwd: 'plain.txt' },\n\
         ]) {\n\
           try { await workflow(call) } catch (e) { caught.push([e.block, e.cause, e.reason]) }\n\
         }\n\
         const nested = await workflow({ name: 'nested-bad', cwd: 'a' })\n\
         return { caught, nested }",
    ));

    let done = h.done();
    let caught = done["caught"].as_array().unwrap();
    assert_eq!(caught.len(), 2, "{done}");
    assert_eq!(caught[0][0], json!("workflow"));
    assert_eq!(caught[0][1], json!("invalid"));
    let missing_reason = caught[0][2].as_str().unwrap();
    assert!(
        missing_reason.contains("cwd")
            && missing_reason.contains(&h.checkout.join("no-such-dir").display().to_string()),
        "unexpected missing dir reason: {missing_reason}"
    );
    assert_eq!(caught[1][0], json!("workflow"));
    assert_eq!(caught[1][1], json!("invalid"));
    let file_reason = caught[1][2].as_str().unwrap();
    assert!(
        file_reason.contains("cwd") && file_reason.contains(&plain_file.display().to_string()),
        "unexpected non-dir reason: {file_reason}"
    );
    assert_eq!(done["nested"][0], json!("workflow"));
    assert_eq!(done["nested"][1], json!("invalid"));
    let nested_reason = done["nested"][2].as_str().unwrap();
    assert!(
        nested_reason.contains("cwd")
            && nested_reason.contains(&existing.join("missing-inner").display().to_string()),
        "unexpected nested missing dir reason: {nested_reason}"
    );
    assert!(
        h.fake.launched().is_empty(),
        "nothing under a failed call may launch"
    );
    assert!(
        h.fake.bookings().is_empty(),
        "nothing under a failed call may book"
    );
    assert_eq!(
        h.fake.calls("start_host"),
        0,
        "nothing under a failed call may start a host"
    );

    // Uncaught missing cwd ends the run Failed naming cwd and the path.
    let h2 = Harness::new();
    let child = h2.workflow("child", "return 'ok'");
    h2.fake.install("child", &child);
    h2.start(script(
        "return await workflow({ name: 'child', cwd: 'gone' })",
    ));
    match h2.ending() {
        Some(Ending::Failed { reason, .. }) => {
            assert!(
                reason.contains("cwd")
                    && reason.contains(&h2.checkout.join("gone").display().to_string()),
                "unexpected uncaught reason: {reason}"
            );
        }
        other => panic!("expected Failed ending, got {other:?}"),
    }
}

#[test]
fn settled_steps_record_opened_parent_input_and_generation_attempts() {
    use crate::store::workflow_run::{StepAgent, StepSeat};

    let h = Harness::new();
    let expected_agent = StepAgent {
        handle: Some("@bold-pillar".to_owned()),
        provider: "antigravity".to_owned(),
        session: Some("sess-agent".to_owned()),
        run: Some("run_agent".to_owned()),
        transcript: Some("/tmp/agent.jsonl".to_owned()),
    };
    let expected_leader = StepAgent {
        handle: Some("@glad-hazel".to_owned()),
        provider: "claude".to_owned(),
        session: Some("sess-lead".to_owned()),
        run: Some("run_lead".to_owned()),
        transcript: Some("/tmp/lead.jsonl".to_owned()),
    };
    let expected_seats = vec![
        StepSeat {
            handle: Some("@glad-hazel".to_owned()),
            name: Some("glad-hazel".to_owned()),
            role: Some("coder".to_owned()),
            leader: true,
            provider: "claude".to_owned(),
            session: Some("sess-lead".to_owned()),
            run: Some("run_lead".to_owned()),
        },
        StepSeat {
            handle: Some("@steady-quill".to_owned()),
            name: Some("steady-quill".to_owned()),
            role: Some("reviewer".to_owned()),
            leader: false,
            provider: "codex".to_owned(),
            session: Some("sess-rev".to_owned()),
            run: None,
        },
    ];
    h.fake.set_agent_facts(5, 2, expected_agent.clone());
    h.fake.set_agent_facts(6, 1, expected_leader.clone());
    h.fake.set_seats(6, 1, expected_seats.clone());
    h.fake.set_look(
        "pr=merged",
        Look {
            truth: Some(true),
            readings: BTreeMap::from([("pr".to_owned(), Some("merged".to_owned()))]),
        },
    );

    h.start(script(
        "await now()\n\
         await schedule({ name: 'n', trigger: 'at', value: '1h', tool: 'agent', arguments: { profile: 'o', prompt: 'p' } })\n\
         await shell({ command: 'echo ok' })\n\
         await watch({ when: 'pr=merged' })\n\
         await agent({ profile: 'sweeper', prompt: 'p' })\n\
         await team({ team: 'spot', prompt: 't', worktree: 'w' })\n\
         return await workflow({ script: 'export default async function () { return await now() }' })",
    ));
    h.run_hosts();
    // Restart agent step 5 once so its generation attempts count is 2.
    let first = h.fake.live()[0].id.clone();
    h.fake.end(&first, None);
    h.advance();
    let second = h.fake.live()[0].id.clone();
    h.fake.end(&second, completed("restarted and done"));
    h.advance();
    // Settle team step 6 via board Done.
    h.fake.board_done(6, 1, "shipped");
    h.advance();
    assert_eq!(h.done(), json!(h.fake.now().as_millisecond()));

    let by_number: BTreeMap<u64, AnswerLine> = h
        .lines()
        .into_iter()
        .map(|line| (line.number, line))
        .collect();
    // 1: now, 2: schedule, 3: shell, 4: watch, 5: agent, 6: team, 8: child now (parent 7)
    assert_eq!(
        by_number.keys().copied().collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 8]
    );
    for (num, parent, attempts) in [
        (1, None, None),
        (2, None, None),
        (3, None, Some(1)),
        (4, None, None),
        (5, None, Some(2)),
        (6, None, Some(1)),
        (8, Some(7), None),
    ] {
        let line = &by_number[&num];
        assert!(line.opened.is_some(), "step {num} missing opened");
        assert!(line.input.is_some(), "step {num} missing input");
        assert_eq!(line.parent, parent, "step {num} parent");
        assert_eq!(line.attempts, attempts, "step {num} attempts");
    }
    assert_eq!(
        by_number[&3].input.as_ref().unwrap()["command"],
        json!("echo ok")
    );
    assert_eq!(by_number[&5].agent, Some(expected_agent));
    assert_eq!(by_number[&6].agent, Some(expected_leader));
    assert_eq!(by_number[&6].seats, expected_seats);
    assert_eq!(by_number[&6].board.as_deref(), Some("Done"));
}

#[test]
fn team_answer_keeps_leader_handle_seats_and_non_done_board_on_failure() {
    use crate::store::workflow_run::{StepAgent, StepSeat};

    let h = Harness::new();
    // Recover the live team from Work::Starting to also cover launched()'s live-team branch.
    h.fake.crash_at("launch", 1, true);
    assert!(
        h.start(script(
            "try { await team({ team: 'spot', prompt: 'p', worktree: 'w' }) } catch (e) { return [e.cause, e.handle] }",
        ))
        .is_none()
    );
    h.advance();
    assert!(
        matches!(h.work(1), Work::Launch { handle: Some(ref handle), .. } if handle == "leader"),
        "live team step must keep leader handle, got {:?}",
        h.work(1)
    );

    let seats = vec![
        StepSeat {
            handle: Some("@glad-hazel".to_owned()),
            name: Some("glad-hazel".to_owned()),
            role: Some("coder".to_owned()),
            leader: true,
            provider: "claude".to_owned(),
            session: Some("sess-lead".to_owned()),
            run: Some("run_lead".to_owned()),
        },
        StepSeat {
            handle: Some("@ended-seat".to_owned()),
            name: Some("ended-seat".to_owned()),
            role: Some("reviewer".to_owned()),
            leader: false,
            provider: "codex".to_owned(),
            session: Some("sess-ended".to_owned()),
            run: None,
        },
    ];
    let leader = StepAgent {
        handle: Some("@glad-hazel".to_owned()),
        provider: "claude".to_owned(),
        session: Some("sess-lead".to_owned()),
        run: Some("run_lead".to_owned()),
        transcript: None,
    };
    h.fake.set_agent_facts(1, 1, leader.clone());
    h.fake.set_seats(1, 1, seats.clone());
    h.fake.set_board_stage(1, 1, "Build");
    h.fake.end("L1", completed("done talking"));
    h.fake.end("L2", None);
    h.advance();

    assert_eq!(h.done(), json!(["died", "leader"]));
    let lines = h.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].agent, Some(leader));
    assert_eq!(lines[0].seats, seats);
    assert_eq!(lines[0].board.as_deref(), Some("Build"));
}

#[test]
fn a_called_workflow_is_stored_in_the_display_log_both_at_once_and_after_rounds() {
    use crate::store::workflow_run::{DroppedStep, Step};

    let h = Harness::new();
    h.start(script(
        "const immediate = await workflow({ script: 'export default () => ({ fast: 1 })' })\n\
         const delayed = await workflow({ script: 'export default async function () { const t = await now(); return { slow: t } }' })\n\
         let threw\n\
         try {\n\
           await workflow({ script: 'export default async function () { agent({ profile: \"opus\", prompt: \"bg\" }); await now(); throw new Error(\"child boom\") }' })\n\
         } catch (e) { threw = e.message }\n\
         await now()\n\
         return [immediate, delayed, threw]",
    ));
    assert_eq!(
        h.done(),
        json!([
            { "fast": 1 },
            { "slow": h.fake.now().as_millisecond() },
            "child boom"
        ])
    );

    // Answers log has NO workflow call lines at all (steps 3, 6, 7 are `now`).
    let answer_blocks: Vec<(u64, String)> =
        h.lines().into_iter().map(|l| (l.number, l.block)).collect();
    assert_eq!(
        answer_blocks,
        [
            (3, "now".to_owned()),
            (6, "now".to_owned()),
            (7, "now".to_owned()),
        ]
    );

    // Display call log holds all three workflow calls once each, with their outcomes & dropped
    // steps.
    let paths = h.state.workflow_run(&h.id);
    let calls = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls.iter().map(|c| c.number).collect::<Vec<_>>(),
        [1, 2, 4],
        "{calls:#?}"
    );
    assert_eq!(calls[0].settled, Settled::Result(json!({ "fast": 1 })));
    assert_eq!(calls[0].attempts, None);
    assert!(calls[0].opened.is_some());
    assert!(calls[0].input.is_some());
    assert_eq!(
        calls[1].settled,
        Settled::Result(json!({ "slow": h.fake.now().as_millisecond() }))
    );
    assert!(
        matches!(&calls[2].settled, Settled::Failure(v) if v["reason"].as_str().is_some_and(|r| r.contains("child boom"))),
        "{:?}",
        calls[2].settled
    );
    assert_eq!(
        calls[2].dropped,
        [DroppedStep {
            number: 5,
            block: "agent".to_owned(),
            summary: "opus".to_owned(),
        }]
    );

    // store::steps merges answers and display calls in ascending number order.
    let merged = store::steps(&paths, &h.record()).unwrap();
    let kinds: Vec<(u64, &str)> = merged
        .iter()
        .map(|step| match step {
            Step::Answered(l) => (l.number, "answered"),
            Step::Called(l) => (l.number, "called"),
            Step::Open(o) => (o.number, "open"),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            (1, "called"),
            (2, "called"),
            (3, "answered"),
            (4, "called"),
            (6, "answered"),
            (7, "answered"),
        ]
    );
}

#[test]
fn a_timed_out_watch_records_its_newest_false_look_without_spinning_advance() {
    let h = Harness::new();
    let look_one = BTreeMap::from([
        ("ci".to_owned(), Some("pending".to_owned())),
        ("pr".to_owned(), Some("open".to_owned())),
    ]);
    h.fake.set_look(
        "pr=merged",
        Look {
            truth: Some(false),
            readings: look_one.clone(),
        },
    );
    h.start(script(
        "try { await watch({ when: 'pr=merged', timeout: '10m' }) } catch (e) { return e.cause }",
    ));
    let t1 = h.fake.now();
    assert_eq!(
        h.record().open[&1]
            .last_look
            .as_ref()
            .map(|l| (&l.at, &l.readings)),
        Some((&t1, &look_one))
    );
    let looks_after_start = h.fake.calls("look");

    // Same readings at a later clock: no write, no spin, timestamp stays t1.
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.advance();
    assert_eq!(
        h.fake.calls("look"),
        looks_after_start + 1,
        "unchanged false look must not spin advance_rounds"
    );
    assert_eq!(h.record().open[&1].last_look.as_ref().unwrap().at, t1);

    // Unknown look (truth: None): must not overwrite the recorded false look.
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.fake.set_look(
        "pr=merged",
        Look {
            truth: None,
            readings: BTreeMap::from([("ci".to_owned(), None), ("pr".to_owned(), None)]),
        },
    );
    h.advance();
    assert_eq!(
        h.record().open[&1].last_look.as_ref().unwrap().readings,
        look_one
    );

    // Changed false readings: updates last_look without spinning advance_rounds.
    h.fake.later(jiff::SignedDuration::from_mins(2));
    let t2 = h.fake.now();
    let look_two = BTreeMap::from([
        ("ci".to_owned(), Some("passed".to_owned())),
        ("pr".to_owned(), Some("open".to_owned())),
    ]);
    h.fake.set_look(
        "pr=merged",
        Look {
            truth: Some(false),
            readings: look_two.clone(),
        },
    );
    let looks_before_update = h.fake.calls("look");
    h.advance();
    assert_eq!(
        h.fake.calls("look"),
        looks_before_update + 1,
        "recording a changed last_look must not count as round progress"
    );
    assert_eq!(
        h.record().open[&1]
            .last_look
            .as_ref()
            .map(|l| (&l.at, &l.readings)),
        Some((&t2, &look_two))
    );

    // Timeout takes one fresh look off-lock and records its readings with the timeout look's time.
    h.fake.later(jiff::SignedDuration::from_mins(10));
    let t3 = h.fake.now();
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
    let lines = h.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0].last_look,
        Some(crate::store::workflow_run::WatchLook {
            at: t3,
            readings: look_two,
        })
    );
}

#[test]
fn a_timed_out_watch_keeps_its_open_last_look_when_the_timeout_look_fails() {
    let h = Harness::new();
    let look_one = BTreeMap::from([
        ("ci".to_owned(), Some("passed".to_owned())),
        ("pr".to_owned(), Some("open".to_owned())),
    ]);
    h.fake.set_look(
        "pr=merged",
        Look {
            truth: Some(false),
            readings: look_one.clone(),
        },
    );
    h.start(script(
        "try { await watch({ when: 'pr=merged', timeout: '10m' }) } catch (e) { return e.cause }",
    ));
    let t1 = h.fake.now();

    // At timeout, the fresh look fails (unknown truth) -> fall back to the open step's last look
    // at its real timestamp t1.
    h.fake.set_look(
        "pr=merged",
        Look {
            truth: None,
            readings: BTreeMap::new(),
        },
    );
    h.fake.later(jiff::SignedDuration::from_mins(11));
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
    let lines = h.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0].last_look,
        Some(crate::store::workflow_run::WatchLook {
            at: t1,
            readings: look_one,
        })
    );
}

#[test]
fn parent_mutating_returned_workflow_object_after_later_step_appends_no_replacement_row() {
    let h = Harness::new();
    h.start(script(
        "const r = await workflow({ script: 'export default () => ({ a: 1 })' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         r.extra = 1\n\
         return [r, b.report]",
    ));
    let paths = h.state.workflow_run(&h.id);
    let before = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].settled, Settled::Result(json!({ "a": 1 })));
    let len_before = h.record().display_log;

    h.fake.end("L1", completed("ok"));
    h.advance();
    assert_eq!(h.done(), json!([{ "a": 1, "extra": 1 }, "ok"]));

    let after = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        after.len(),
        1,
        "later parent mutation must not append a replacement display row: {after:#?}"
    );
    assert_eq!(after[0].settled, Settled::Result(json!({ "a": 1 })));
    assert_eq!(h.record().display_log, len_before);
}

#[test]
fn thrown_failure_object_with_invalid_step_records_no_step_on_ending() {
    for bad_step in [0_u64, 99] {
        let h = Harness::new();
        h.start(script(&format!(
            "throw {{ block: 'shell', cause: 'exit', reason: 'boom', step: {bad_step} }}"
        )));
        let (reason, step, _) = h.failed();
        assert_eq!(reason, "boom");
        assert_eq!(
            step, None,
            "unmade step {bad_step} must not become Ending::Failed.step"
        );
    }
}

#[test]
fn repo_workflow_relative_child_reads_sealed_root_and_refuses_leaving_or_absolute_path() {
    let h = Harness::new();
    let ship = h.workflow("ship", "");
    let land = ship.join("land");
    let abs_land = serde_json::to_string(&land.to_string_lossy().into_owned()).unwrap();
    std::fs::write(
        ship.join("workflow.js"),
        module(&format!(
            "await agent({{ profile: 'opus', prompt: 'pause' }})\n\
             const land = await workflow({{ path: './land' }})\n\
             let added = null\n\
             try {{ await workflow({{ path: './added' }}) }} catch (e) {{ added = [e.cause, e.reason] }}\n\
             let other = null\n\
             try {{ await workflow({{ path: '../other' }}) }} catch (e) {{ other = [e.cause, e.reason] }}\n\
             let abs = null\n\
             try {{ await workflow({{ path: {abs_land} }}) }} catch (e) {{ abs = [e.cause, e.reason] }}\n\
             const by_name = await workflow({{ name: 'other' }})\n\
             return {{ land, added, other, abs, by_name }}"
        )),
    )
    .unwrap();
    std::fs::create_dir_all(&land).unwrap();
    std::fs::write(
        land.join("workflow.js"),
        module(
            "const sib = await workflow({ path: '../sub/sib.js' })\n\
             return { land: 'v1', sib }",
        ),
    )
    .unwrap();
    std::fs::create_dir_all(ship.join("sub")).unwrap();
    std::fs::write(ship.join("sub/sib.js"), module("return 'sib-v1'")).unwrap();
    let other = h.workflow("other", "return 'other-live'");

    h.fake.install_repo("ship", &ship);
    h.fake.install_repo("other", &other);
    h.start_with(h.input(Origin::Name("ship".to_owned())))
        .unwrap();
    assert_eq!(h.fake.live().len(), 1);

    // Edit every live child file and add a new child folder after root sealing.
    std::fs::write(land.join("workflow.js"), module("return 'land-v2'")).unwrap();
    std::fs::write(ship.join("sub/sib.js"), module("return 'sib-v2'")).unwrap();
    std::fs::create_dir_all(ship.join("added")).unwrap();
    std::fs::write(ship.join("added/workflow.js"), module("return 'added'")).unwrap();
    std::fs::write(other.join("workflow.js"), module("return 'other-v2'")).unwrap();

    h.fake.end("L1", completed("done"));
    h.advance();
    let done = h.done();
    assert_eq!(done["land"], json!({ "land": "v1", "sib": "sib-v1" }));
    assert_eq!(
        done["added"],
        json!([
            "invalid",
            format!(
                "{} is no workflow file or directory",
                ship.join("added").display()
            ),
        ])
    );
    assert_eq!(done["other"][0], "invalid", "{done:#}");
    let other_reason = done["other"][1].as_str().unwrap_or_default();
    assert!(
        other_reason.contains("../other") && other_reason.contains("workflow({ name })"),
        "leaving a repo workflow by path must refuse and point to workflow({{ name }}): {other_reason}"
    );
    assert_eq!(done["abs"][0], "invalid", "{done:#}");
    let abs_reason = done["abs"][1].as_str().unwrap_or_default();
    assert!(
        abs_reason.contains(&land.display().to_string())
            && abs_reason.contains("workflow({ name })"),
        "absolute workflow({{ path }}) from a repo workflow must refuse even into its own item: {abs_reason}"
    );
    assert_eq!(done["by_name"], "other-v2", "{done:#}");
}

#[cfg(unix)]
#[test]
fn replay_reader_refuses_escaping_symlinks_inside_repo_workflow_folder() {
    use std::os::unix::fs::symlink;

    use super::super::files::replay_reader;
    use crate::harness::block::WorkflowTarget;
    use crate::harness::workflow_script::Calling;

    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    let repo_wf = root.path().join("repo/.rimz/workflows/ship");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(repo_wf.join("sub")).unwrap();
    std::fs::create_dir_all(repo_wf.join("inner")).unwrap();
    std::fs::write(
        outside.join("workflow.js"),
        "export default () => 'escaped';\n",
    )
    .unwrap();
    std::fs::write(
        repo_wf.join("workflow.js"),
        "export default () => 'root';\n",
    )
    .unwrap();
    std::fs::write(repo_wf.join("inner/ok.js"), "export default () => 42;\n").unwrap();

    symlink(outside.join("workflow.js"), repo_wf.join("lnk_file.js")).unwrap();
    symlink(&outside, repo_wf.join("lnk_dir")).unwrap();
    symlink(outside.join("workflow.js"), repo_wf.join("sub/workflow.js")).unwrap();
    symlink(repo_wf.join("inner/ok.js"), repo_wf.join("in_link.js")).unwrap();

    let wf_dir = repo_wf.clone();
    let reader = replay_reader(
        None,
        crate::agents::WorkflowTier::Doorway,
        move |name, _allow_repo| Ok((name == "ship").then(|| (wf_dir.clone(), true))),
    );
    let root_call = reader(&Calling {
        number: 1,
        parent: None,
        target: WorkflowTarget::Name("ship"),
        cwd: None,
    })
    .expect("repo workflow root loads");
    assert_eq!(root_call.text, "export default () => 'root';\n");

    for (number, target) in [(2, "./lnk_file.js"), (3, "./lnk_dir"), (4, "./sub")] {
        let err = reader(&Calling {
            number,
            parent: Some(1),
            target: WorkflowTarget::Path(target),
            cwd: None,
        })
        .err()
        .expect("escaping symlink inside repo workflow must refuse");
        assert!(
            err.contains("leaves the repository workflow's folder")
                && err.contains("workflow({ name })"),
            "{target}: {err}"
        );
    }

    let ok = reader(&Calling {
        number: 5,
        parent: Some(1),
        target: WorkflowTarget::Path("./in_link.js"),
        cwd: None,
    })
    .expect("contained symlink inside repo workflow succeeds");
    assert_eq!(ok.text, "export default () => 42;\n");
}

#[test]
fn repo_workflow_inline_script_child_stays_confined_to_parent_item() {
    use super::super::files::replay_reader;
    use crate::harness::block::WorkflowTarget;
    use crate::harness::workflow_script::Calling;

    let h = Harness::new();
    let outside = h.dir_path().join("outside.js");
    std::fs::write(&outside, module("return 'escaped'")).unwrap();
    let outside_str = outside.to_string_lossy().into_owned();
    let abs_outside = serde_json::to_string(&outside_str).unwrap();

    let ship = h.workflow("ship", "");
    std::fs::create_dir_all(ship.join("sub")).unwrap();
    std::fs::write(ship.join("sub/helper.js"), module("return 'helper'")).unwrap();
    let other = h.workflow("other", "return 'other-live'");

    let nested_script = serde_json::to_string(&format!(
        "export default async function () {{ return await workflow({{ path: {abs_outside} }}) }}"
    ))
    .unwrap();
    let inner_script = serde_json::to_string(&format!(
        "export default async function () {{\n\
         let abs = null\n\
         try {{ abs = await workflow({{ path: {abs_outside} }}) }} catch (e) {{ abs = [e.cause, e.reason] }}\n\
         let leaving = null\n\
         try {{ leaving = await workflow({{ path: '../outside.js' }}) }} catch (e) {{ leaving = [e.cause, e.reason] }}\n\
         let rel = null\n\
         try {{ rel = await workflow({{ path: './sub/helper.js' }}) }} catch (e) {{ rel = [e.cause, e.reason] }}\n\
         let nested = null\n\
         try {{ nested = await workflow({{ script: {nested_script} }}) }} catch (e) {{ nested = [e.cause, e.reason] }}\n\
         const by_name = await workflow({{ name: 'other' }})\n\
         return {{ abs, leaving, rel, nested, by_name }}\n\
         }}"
    ))
    .unwrap();
    std::fs::write(
        ship.join("workflow.js"),
        module(&format!(
            "return await workflow({{ script: {inner_script} }})"
        )),
    )
    .unwrap();

    h.fake.install_repo("ship", &ship);
    h.fake.install_repo("other", &other);
    h.start_with(h.input(Origin::Name("ship".to_owned())))
        .unwrap();
    let done = h.done();

    assert_eq!(done["abs"][0], "invalid", "{done:#}");
    let abs_reason = done["abs"][1].as_str().unwrap_or_default();
    assert!(
        abs_reason.contains("is called from an inline script")
            && abs_reason.contains("workflow({ name })"),
        "inline child of repo workflow must refuse absolute path: {abs_reason}"
    );
    assert_eq!(done["leaving"][0], "invalid", "{done:#}");
    let leaving_reason = done["leaving"][1].as_str().unwrap_or_default();
    assert!(
        leaving_reason.contains("is called from an inline script")
            && leaving_reason.contains("workflow({ name })"),
        "inline child of repo workflow must refuse leaving path: {leaving_reason}"
    );
    assert_eq!(done["rel"][0], "invalid", "{done:#}");
    let rel_reason = done["rel"][1].as_str().unwrap_or_default();
    assert!(
        rel_reason.contains("is called from an inline script"),
        "inline child of repo workflow has no folder for relative paths: {rel_reason}"
    );
    assert_eq!(done["nested"][0], "invalid", "{done:#}");
    let nested_reason = done["nested"][1].as_str().unwrap_or_default();
    assert!(
        nested_reason.contains("is called from an inline script")
            && nested_reason.contains("workflow({ name })"),
        "nested inline child of repo workflow must stay confined: {nested_reason}"
    );
    assert_eq!(done["by_name"], "other-live", "{done:#}");

    let ship_dir = ship.clone();
    let reader = replay_reader(
        None,
        crate::agents::WorkflowTier::Doorway,
        move |name, _allow_repo| Ok((name == "ship").then(|| (ship_dir.clone(), true))),
    );
    reader(&Calling {
        number: 1,
        parent: None,
        target: WorkflowTarget::Name("ship"),
        cwd: None,
    })
    .expect("repo workflow root loads in replay");
    reader(&Calling {
        number: 2,
        parent: Some(1),
        target: WorkflowTarget::Script("export default () => 1"),
        cwd: None,
    })
    .expect("inline script child loads in replay");
    let abs_err = reader(&Calling {
        number: 3,
        parent: Some(2),
        target: WorkflowTarget::Path(&outside_str),
        cwd: None,
    })
    .err()
    .expect("replay inline child must refuse absolute path");
    assert!(
        abs_err.contains("is called from an inline script")
            && abs_err.contains("workflow({ name })"),
        "{abs_err}"
    );
    let leaving_err = reader(&Calling {
        number: 4,
        parent: Some(2),
        target: WorkflowTarget::Path("../outside.js"),
        cwd: None,
    })
    .err()
    .expect("replay inline child must refuse leaving path");
    assert!(
        leaving_err.contains("is called from an inline script")
            && leaving_err.contains("workflow({ name })"),
        "{leaving_err}"
    );
    let rel_err = reader(&Calling {
        number: 5,
        parent: Some(2),
        target: WorkflowTarget::Path("./sub/helper.js"),
        cwd: None,
    })
    .err()
    .expect("replay inline child has no directory for relative paths");
    assert!(
        rel_err.contains("is called from an inline script"),
        "{rel_err}"
    );
    reader(&Calling {
        number: 6,
        parent: Some(2),
        target: WorkflowTarget::Script("export default () => 2"),
        cwd: None,
    })
    .expect("nested inline script child loads in replay");
    let nested_err = reader(&Calling {
        number: 7,
        parent: Some(6),
        target: WorkflowTarget::Path(&outside_str),
        cwd: None,
    })
    .err()
    .expect("replay nested inline child must refuse absolute path");
    assert!(
        nested_err.contains("is called from an inline script")
            && nested_err.contains("workflow({ name })"),
        "{nested_err}"
    );
}

#[cfg(unix)]
#[test]
fn replay_reader_refuses_escaping_workflow_js_symlink_for_name_target() {
    use std::os::unix::fs::symlink;

    use super::super::files::replay_reader;
    use crate::harness::block::WorkflowTarget;
    use crate::harness::workflow_script::Calling;

    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    let escaped = root.path().join("escaped");
    let contained = root.path().join("contained");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&escaped).unwrap();
    std::fs::create_dir_all(&contained).unwrap();
    std::fs::write(
        outside.join("secret.js"),
        "export default () => 'secret';\n",
    )
    .unwrap();
    std::fs::write(contained.join("real.js"), "export default () => 'ok';\n").unwrap();
    symlink(outside.join("secret.js"), escaped.join("workflow.js")).unwrap();
    symlink(contained.join("real.js"), contained.join("workflow.js")).unwrap();

    for from_repo in [true, false] {
        let escaped_dir = escaped.clone();
        let contained_dir = contained.clone();
        let reader = replay_reader(
            None,
            crate::agents::WorkflowTier::Doorway,
            move |name, _allow_repo| match name {
                "escaped" => Ok(Some((escaped_dir.clone(), from_repo))),
                "contained" => Ok(Some((contained_dir.clone(), from_repo))),
                _ => Ok(None),
            },
        );
        let err = reader(&Calling {
            number: 1,
            parent: None,
            target: WorkflowTarget::Name("escaped"),
            cwd: None,
        })
        .err()
        .expect("escaping workflow.js symlink must refuse in replay");
        assert!(
            err.contains("links outside the workflow's directory"),
            "from_repo={from_repo}: {err}"
        );
        let ok = reader(&Calling {
            number: 2,
            parent: None,
            target: WorkflowTarget::Name("contained"),
            cwd: None,
        })
        .expect("contained workflow.js symlink must load in replay");
        assert_eq!(ok.text, "export default () => 'ok';\n");
    }
}

#[cfg(unix)]
#[test]
fn replay_reader_refuses_dir_holding_only_escaping_or_dangling_workflow_js_for_path_target() {
    use std::os::unix::fs::symlink;

    use super::super::files::replay_reader;
    use crate::harness::block::WorkflowTarget;
    use crate::harness::workflow_script::Calling;

    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    let base = root.path().join("caller");
    let evil_dir = base.join("evil_dir");
    let dangling_dir = base.join("dangling_dir");
    let evil_toml_dir = base.join("evil_toml_dir");
    let named_dangling = root.path().join("named_dangling");
    for dir in [
        &outside,
        &evil_dir,
        &dangling_dir,
        &evil_toml_dir,
        &named_dangling,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let outside_js = outside.join("secret.js");
    let outside_toml = outside.join("legacy.toml");
    std::fs::write(&outside_js, "export default () => 'outside-secret';\n").unwrap();
    std::fs::write(&outside_toml, "name = 'legacy'\n").unwrap();

    symlink(&outside_js, evil_dir.join("workflow.js")).unwrap();
    symlink("missing.js", dangling_dir.join("workflow.js")).unwrap();
    std::fs::write(
        evil_toml_dir.join("workflow.js"),
        "export default () => 1;\n",
    )
    .unwrap();
    symlink(&outside_toml, evil_toml_dir.join("workflow.toml")).unwrap();
    symlink("missing.js", named_dangling.join("workflow.js")).unwrap();

    let named_dangling_clone = named_dangling.clone();
    let reader = replay_reader(
        Some(base),
        crate::agents::WorkflowTier::Doorway,
        move |name, _allow_repo| {
            Ok((name == "dangling").then(|| (named_dangling_clone.clone(), false)))
        },
    );

    let actual = vec![
        (
            "path_escaping_js",
            reader(&Calling {
                number: 1,
                parent: None,
                target: WorkflowTarget::Path("./evil_dir"),
                cwd: None,
            })
            .map(|called| called.text),
        ),
        (
            "path_dangling_js",
            reader(&Calling {
                number: 2,
                parent: None,
                target: WorkflowTarget::Path("./dangling_dir"),
                cwd: None,
            })
            .map(|called| called.text),
        ),
        (
            "path_escaping_toml",
            reader(&Calling {
                number: 3,
                parent: None,
                target: WorkflowTarget::Path("./evil_toml_dir"),
                cwd: None,
            })
            .map(|called| called.text),
        ),
        (
            "name_dangling_js",
            reader(&Calling {
                number: 4,
                parent: None,
                target: WorkflowTarget::Name("dangling"),
                cwd: None,
            })
            .map(|called| called.text),
        ),
    ];
    let expected = vec![
        (
            "path_escaping_js",
            Err(format!(
                "{} links outside the workflow's directory",
                root.path().join("caller/./evil_dir/workflow.js").display()
            )),
        ),
        (
            "path_dangling_js",
            Err(format!(
                "{} links outside the workflow's directory",
                root.path()
                    .join("caller/./dangling_dir/workflow.js")
                    .display()
            )),
        ),
        (
            "path_escaping_toml",
            Err(format!(
                "{} links outside the workflow's directory",
                root.path()
                    .join("caller/./evil_toml_dir/workflow.toml")
                    .display()
            )),
        ),
        (
            "name_dangling_js",
            Err(format!(
                "{} links outside the workflow's directory",
                named_dangling.join("workflow.js").display()
            )),
        ),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn a_middleware_hold_tracks_key_identity_reason_updates_give_up_and_later_launch() {
    let h = Harness::new();
    let t0 = h.fake.now();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "middleware gate.js held opus: window closed (10m left)".to_owned(),
        kind: None,
        key: Some("maint".to_owned()),
    }));
    h.start(script(AGENT));
    assert_eq!(
        h.work(1),
        Work::Held {
            since: t0,
            hold: Hold::Room {
                reason: "middleware gate.js held opus: window closed (10m left)".to_owned(),
                kind: None,
                key: Some("maint".to_owned()),
            },
        }
    );
    assert_eq!(h.record().open[&1].attempt, 0);
    assert_eq!(h.record().launches, 0);
    assert!(
        h.journal()
            .into_iter()
            .all(|event| !matches!(event, Event::Start { .. }))
    );

    let launches_before = h.fake.calls("launch");
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "middleware gate.js held opus: window closed (8m left)".to_owned(),
        kind: None,
        key: Some("maint".to_owned()),
    }));
    h.advance();
    assert_eq!(
        h.work(1),
        Work::Held {
            since: t0,
            hold: Hold::Room {
                reason: "middleware gate.js held opus: window closed (8m left)".to_owned(),
                kind: None,
                key: Some("maint".to_owned()),
            },
        },
        "same hold key with new reason must update reason without resetting since"
    );
    assert_eq!(
        h.fake.calls("launch") - launches_before,
        1,
        "same-key reason update must not be treated as progress that spins another round"
    );
    assert_eq!(h.record().open[&1].attempt, 0);
    assert_eq!(h.record().launches, 0);

    h.fake.later(jiff::SignedDuration::from_mins(3));
    let t2 = h.fake.now();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "middleware quota.js held opus: budget cooling".to_owned(),
        kind: None,
        key: Some("budget-cool".to_owned()),
    }));
    h.advance();
    assert_eq!(
        h.work(1),
        Work::Held {
            since: t2,
            hold: Hold::Room {
                reason: "middleware quota.js held opus: budget cooling".to_owned(),
                kind: None,
                key: Some("budget-cool".to_owned()),
            },
        },
        "different hold key must start a new hold with a fresh since timestamp"
    );
    assert_eq!(h.record().open[&1].attempt, 0);
    assert_eq!(h.record().launches, 0);

    h.fake.set_launch_hold(None);
    h.advance();
    assert!(matches!(h.work(1), Work::Launch { .. }));
    assert_eq!(h.record().open[&1].attempt, 1);
    assert_eq!(h.record().launches, 1);
    assert_eq!(
        h.journal()
            .into_iter()
            .filter(|event| matches!(event, Event::Start { .. }))
            .collect::<Vec<_>>(),
        vec![Event::Start {
            step: 1,
            attempt: 1,
        }]
    );

    let h = Harness::new();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "middleware gate.js held opus: window closed".to_owned(),
        kind: None,
        key: Some("maint".to_owned()),
    }));
    let mut input = h.input(script(&format!(
        "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason] }}"
    )));
    input.give_up = Some("1h".to_owned());
    let status = h.start_with(input).unwrap();
    assert_eq!(status.next, h.record().give_up);
    h.fake.later(jiff::SignedDuration::from_hours(2));
    h.advance();
    assert_eq!(
        h.done(),
        json!([
            "capacity",
            "the room held the launch past its give_up: middleware gate.js held opus: window closed"
        ])
    );
    assert_eq!(h.record().launches, 0);
    assert_eq!(h.lines()[0].attempts, Some(0));

    let h = Harness::new();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "middleware gate.js held opus: window closed".to_owned(),
        kind: None,
        key: Some("maint".to_owned()),
    }));
    h.start(script(
        "return await workflow({ script: \"export default async function () { return (await agent({ profile: 'opus', prompt: 'p' })).report }\", skip_capacity: true })",
    ));
    assert!(
        matches!(
            h.work(2),
            Work::Held {
                hold: Hold::Room {
                    kind: None,
                    key: Some(ref key),
                    ..
                },
                ..
            } if key == "maint"
        ),
        "skip_capacity must not bypass middleware holds: {:?}",
        h.work(2)
    );
}

#[test]
fn a_middleware_hold_with_changing_key_does_not_spin_advance_rounds() {
    use std::cell::Cell;

    let h = Harness::new();
    let seq = Rc::new(Cell::new(0u32));
    let fake = Rc::clone(&h.fake);
    let seq_hook = Rc::clone(&seq);
    fake.set_launch_hold(Some(Launched::Held {
        reason: "middleware gate.js held opus: rotating key 0".to_owned(),
        kind: None,
        key: Some("k-0".to_owned()),
    }));
    h.fake.hook("launch", move || {
        let next = seq_hook.get() + 1;
        seq_hook.set(next);
        assert!(
            next <= 4,
            "middleware hold with changing key spun advance_rounds ({next} launch calls)"
        );
        fake.set_launch_hold(Some(Launched::Held {
            reason: format!("middleware gate.js held opus: rotating key {next}"),
            kind: None,
            key: Some(format!("k-{next}")),
        }));
        false
    });
    h.start(script(AGENT));

    let calls_before = h.fake.calls("launch");
    h.fake.later(jiff::SignedDuration::from_mins(1));
    h.advance();
    assert_eq!(
        h.fake.calls("launch") - calls_before,
        1,
        "changing middleware hold key must not trigger another round in the same advance"
    );
    assert_eq!(h.record().open[&1].attempt, 0);
    assert_eq!(h.record().launches, 0);
}

#[test]
fn a_policy_refused_launch_fails_invalid_counted_catchable_and_marks_uncaught_ending() {
    let h = Harness::new();
    h.fake.answer_next_launch(Launched::PolicyRefused(
        "middleware gate.js rejected opus: blocked".to_owned(),
    ));
    h.start(script(&format!(
        "try {{ {AGENT} }} catch (e) {{ return [e.cause, e.reason] }}"
    )));
    assert_eq!(
        h.done(),
        json!(["invalid", "middleware gate.js rejected opus: blocked"])
    );
    assert_eq!(h.record().launches, 1);
    assert_eq!(h.lines()[0].attempts, Some(1));
    assert!(h.lines()[0].launch_refused);

    let h = Harness::new();
    h.fake.answer_next_launch(Launched::PolicyRefused(
        "middleware gate.js rejected opus: blocked".to_owned(),
    ));
    h.start(script(AGENT));
    assert!(matches!(
        h.ending(),
        Some(Ending::Failed {
            step: Some(1),
            launch_refused: true,
            ..
        })
    ));
    assert_eq!(h.record().launches, 1);
    assert!(h.lines()[0].launch_refused);

    let h = Harness::new();
    h.fake.set_admit(Admit::PolicyRefused(
        "cannot launch: config.toml unreadable".to_owned(),
    ));
    h.start(script(AGENT));
    assert!(matches!(
        h.ending(),
        Some(Ending::Failed {
            step: Some(1),
            launch_refused: true,
            ..
        })
    ));
    assert_eq!(h.record().launches, 0);
    assert!(h.lines()[0].launch_refused);

    let h = Harness::new();
    h.fake
        .answer_next_launch(Launched::Refused("no profile is named opus".to_owned()));
    h.start(script(AGENT));
    assert!(matches!(
        h.ending(),
        Some(Ending::Failed {
            step: Some(1),
            launch_refused: false,
            ..
        })
    ));
    assert!(!h.lines()[0].launch_refused);
}

#[test]
fn nested_workflow_name_lookup_follows_caller_tier_in_run_and_replay() {
    use super::super::files::replay_reader;
    use crate::harness::block::WorkflowTarget;
    use crate::harness::workflow_script::Calling;

    let h = Harness::new();
    let machine_helper = h.workflow("machine-helper", "return 'machine'");
    let repo_helper = h.workflow("repo-helper", "return 'repo'");
    let machine_leaf = h.workflow("machine-leaf", "return 'machine-leaf'");
    let repo_leaf = h.workflow("repo-leaf", "return 'repo-leaf'");
    let machine_mid = h.workflow("machine-mid", "return await workflow({ name: 'leaf' })");
    let machine_outer = h.workflow(
        "machine-outer",
        "const a = await workflow({ name: 'helper' })\n\
         const b = await workflow({ path: 'sub.js' })\n\
         const c = await workflow({ script: \"export default async () => await workflow({ name: 'helper' })\" })\n\
         return [a, b, c]",
    );
    std::fs::write(
        machine_outer.join("sub.js"),
        module("return await workflow({ name: 'helper' })"),
    )
    .unwrap();
    let repo_outer = h.workflow(
        "repo-outer",
        "const direct = await workflow({ name: 'helper' })\n\
         const viaMachine = await workflow({ name: 'mid' })\n\
         return [direct, viaMachine]",
    );

    h.fake.install("helper", &machine_helper);
    h.fake.install_repo("helper", &repo_helper);
    h.fake.install("leaf", &machine_leaf);
    h.fake.install_repo("leaf", &repo_leaf);
    h.fake.install("mid", &machine_mid);
    h.fake.install("machine-outer", &machine_outer);
    h.fake.install_repo("repo-outer", &repo_outer);

    h.start(Origin::Name("machine-outer".to_owned()));
    assert_eq!(h.done(), json!(["machine", "machine", "machine"]));

    let h2 = Harness::new();
    h2.fake.install("helper", &machine_helper);
    h2.fake.install_repo("helper", &repo_helper);
    h2.fake.install("leaf", &machine_leaf);
    h2.fake.install_repo("leaf", &repo_leaf);
    h2.fake.install("mid", &machine_mid);
    h2.fake.install_repo("repo-outer", &repo_outer);
    h2.start(Origin::Name("repo-outer".to_owned()));
    assert_eq!(h2.done(), json!(["repo", "machine-leaf"]));

    let lookup = {
        let mh = machine_helper.clone();
        let rh = repo_helper.clone();
        let ml = machine_leaf.clone();
        let rl = repo_leaf.clone();
        let mm = machine_mid.clone();
        move |name: &str, allow_repo: bool| match name {
            "helper" => Ok(Some(if allow_repo {
                (rh.clone(), true)
            } else {
                (mh.clone(), false)
            })),
            "leaf" => Ok(Some(if allow_repo {
                (rl.clone(), true)
            } else {
                (ml.clone(), false)
            })),
            "mid" => Ok(Some((mm.clone(), false))),
            _ => Ok(None),
        }
    };

    let machine_reader = replay_reader(
        Some(machine_outer.clone()),
        WorkflowTier::Machine,
        lookup.clone(),
    );
    let direct = machine_reader(&Calling {
        number: 1,
        parent: None,
        target: WorkflowTarget::Name("helper"),
        cwd: None,
    })
    .unwrap();
    assert!(direct.text.contains("machine"), "{}", direct.text);
    machine_reader(&Calling {
        number: 2,
        parent: None,
        target: WorkflowTarget::Path("sub.js"),
        cwd: None,
    })
    .unwrap();
    let via_path = machine_reader(&Calling {
        number: 3,
        parent: Some(2),
        target: WorkflowTarget::Name("helper"),
        cwd: None,
    })
    .unwrap();
    assert!(via_path.text.contains("machine"), "{}", via_path.text);

    let doorway_reader = replay_reader(None, WorkflowTier::Doorway, lookup);
    let doorway_helper = doorway_reader(&Calling {
        number: 1,
        parent: None,
        target: WorkflowTarget::Name("helper"),
        cwd: None,
    })
    .unwrap();
    assert!(
        doorway_helper.text.contains("repo"),
        "{}",
        doorway_helper.text
    );
    doorway_reader(&Calling {
        number: 2,
        parent: None,
        target: WorkflowTarget::Name("mid"),
        cwd: None,
    })
    .unwrap();
    let mid_leaf = doorway_reader(&Calling {
        number: 3,
        parent: Some(2),
        target: WorkflowTarget::Name("leaf"),
        cwd: None,
    })
    .unwrap();
    assert!(mid_leaf.text.contains("machine-leaf"), "{}", mid_leaf.text);
}

#[test]
fn unreadable_or_missing_sealed_owner_record_fails_step_invalid_without_launching() {
    let h = Harness::new();
    let ship = h.workflow(
        "ship",
        "await agent({ profile: 'coder', prompt: 'p' })\nreturn 'done'",
    );
    h.fake.install_repo("ship", &ship);
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "busy".to_owned(),
        kind: None,
        key: None,
    }));
    h.start(Origin::Name("ship".to_owned()));
    assert!(h.fake.launch_owners().is_empty());

    let read_json = h
        .state
        .workflow_run(&h.id)
        .files(1)
        .join("root")
        .join("read.json");
    std::fs::write(&read_json, b"{corrupt").unwrap();
    h.fake.set_launch_hold(None);
    let _ = super::super::advance(&h.state, &h.room, &h.id);

    assert!(
        h.fake.launch_owners().is_empty(),
        "corrupt sealed record must never launch as Machine"
    );
    let lines = h.lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let failure = match &lines[0].settled {
        crate::store::workflow_run::Settled::Failure(failure) => failure,
        other => panic!("expected invalid step failure, got {other:?}"),
    };
    assert_eq!(failure["cause"].as_str(), Some("invalid"), "{failure:?}");
    let reason = failure["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("reading sealed workflow `root`"),
        "unexpected corrupt sealed refusal: {reason}"
    );

    let h2 = Harness::new();
    let child = h2.workflow(
        "child",
        "await agent({ profile: 'coder', prompt: 'p' })\nreturn 'done'",
    );
    h2.fake.install_repo("child", &child);
    h2.fake.set_launch_hold(Some(Launched::Held {
        reason: "busy".to_owned(),
        kind: None,
        key: None,
    }));
    h2.start(script("return await workflow({ name: 'child' })"));
    assert!(h2.fake.launch_owners().is_empty());

    let child_read_json = h2
        .state
        .workflow_run(&h2.id)
        .files(1)
        .join("1")
        .join("read.json");
    std::fs::remove_file(&child_read_json).unwrap();
    h2.fake.set_launch_hold(None);
    let _ = super::super::advance(&h2.state, &h2.room, &h2.id);

    assert!(
        h2.fake.launch_owners().is_empty(),
        "missing sealed record must never launch as Machine"
    );
    let lines2 = h2.lines();
    assert_eq!(lines2.len(), 1, "{lines2:?}");
    let failure2 = match &lines2[0].settled {
        crate::store::workflow_run::Settled::Failure(failure) => failure,
        other => panic!("expected invalid step failure, got {other:?}"),
    };
    assert_eq!(failure2["cause"].as_str(), Some("invalid"), "{failure2:?}");
    let reason2 = failure2["reason"].as_str().unwrap_or_default();
    assert!(
        reason2.contains("sealed workflow `1` has no sealed record"),
        "unexpected missing sealed refusal: {reason2}"
    );
}
