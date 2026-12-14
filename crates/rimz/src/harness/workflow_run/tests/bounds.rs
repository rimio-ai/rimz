//! The run's bounds, each reached inside a `try`: the run ends at once, and no `catch` or
//! `finally` sees it.

use serde_json::json;

use super::*;

#[test]
fn the_launch_cap_ends_the_run_at_the_launch_past_it() {
    let h = Harness::new();
    let mut input = h.input(script(
        "try { await agent({ profile: 'a', prompt: 'p' }) } catch {}\ntry { await agent({ profile: 'b', prompt: 'p' }) } catch { return 'caught' } finally { await now() }\nreturn 'after'",
    ));
    input.max_launches = Some(1);
    h.start_with(input);
    h.fake.end("L1", completed("a"));
    h.advance();
    let (reason, step, failure) = h.failed();
    assert_eq!(reason, "call 2 would launch past the run's launch cap of 1");
    assert_eq!(
        (step, failure.unwrap()["cause"].clone()),
        (Some(2), json!("launches"))
    );
    assert_eq!(h.fake.launched().len(), 1);
    assert_eq!(
        h.lines().iter().map(|line| line.number).collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(h.record().ended.unwrap().open, [2]);
}

#[test]
fn the_step_cap_ends_the_run_at_the_call_past_it() {
    let h = Harness::new();
    // The start stops before its first pass publishes, so the cap can be lowered first.
    h.fake.crash_at("zone", 1, true);
    assert!(
        h.start(script(
            "try { await now(); await now(); await now() } catch { return 'caught' } finally { await now() }",
        ))
        .is_none()
    );
    h.edit_record(|record| record.bounds.steps = 2);
    h.advance();
    let (reason, step, failure) = h.failed();
    assert_eq!(
        reason,
        "the script would make call 3, past the run's step cap of 2"
    );
    assert_eq!(
        (step, failure.unwrap()["cause"].clone()),
        (Some(3), json!("steps"))
    );
    assert_eq!(h.lines().len(), 2);
}

#[test]
fn the_runs_timeout_ends_it_failed_timeout() {
    let h = Harness::new();
    let mut input = h.input(script(
        "try { await watch({ when: 'pr=merged' }) } catch { return 'caught' } finally { await now() }",
    ));
    input.timeout = Some("1h".to_owned());
    let status = h.start_with(input).unwrap();
    assert_eq!(status.next, h.record().bounds.expires);
    h.fake.later(jiff::SignedDuration::from_hours(2));
    h.advance();
    let (reason, step, failure) = h.failed();
    assert_eq!(
        (reason.as_str(), step),
        ("the run ran past its timeout", None)
    );
    assert_eq!(failure.unwrap()["cause"], json!("timeout"));
    assert!(h.lines().is_empty());
    assert_eq!(h.record().ended.unwrap().open, [1]);
}

#[test]
fn a_steps_timeout_fails_it_timeout_and_stops_its_work() {
    let h = Harness::new();
    h.start(script(
        "try { await agent({ profile: 'a', prompt: 'p', timeout: '10m' }) } catch (e) { return [e.cause, e.reason, e.handle] }",
    ));
    h.fake.later(jiff::SignedDuration::from_mins(11));
    h.advance();
    assert_eq!(
        h.done(),
        json!(["timeout", "the call ran past its timeout of 10m", "agent"])
    );
    assert_eq!(h.fake.stopped(), ["L1"]);
}

#[test]
fn a_command_steps_timeout_names_its_output_log() {
    let h = Harness::new();
    h.start(script(
        "try { await shell({ command: 'sleep 30', timeout: '10m' }) } catch (e) { return [e.cause, e.output] }",
    ));
    h.fake.later(jiff::SignedDuration::from_mins(11));
    h.advance();
    let log = h.state.workflow_run(&h.id).step(1).join("output.log");
    assert_eq!(h.done(), json!(["timeout", log.display().to_string()]));
}

#[test]
fn a_step_already_past_its_timeout_fails_timeout_before_any_cap_is_read() {
    for call in [
        "agent({ profile: 'a', prompt: 'p', timeout: '0s' })",
        "shell({ command: 'echo out', timeout: '0s' })",
    ] {
        let h = Harness::new();
        let mut input = h.input(script(&format!(
            "try {{ await {call} }} catch (e) {{ return e.cause }}"
        )));
        input.max_launches = Some(0);
        h.start_with(input);
        assert_eq!(h.done(), json!("timeout"), "{call}");
        assert!(h.fake.launched().is_empty(), "{call}");
        assert!(h.fake.take_hosts().is_empty(), "{call}");
    }
}

#[test]
fn a_step_under_a_workflow_call_past_its_timeout_fails_the_call_timeout_before_any_cap_is_read() {
    let h = Harness::new();
    let mut input = h.input(script(
        "try { await workflow({ script: \"export default async function () { return (await agent({ profile: 'a', prompt: 'p' })).report }\", timeout: '0s' }) } catch (e) { return e.cause }",
    ));
    input.max_launches = Some(0);
    h.start_with(input);
    assert_eq!(h.done(), json!("timeout"));
    assert!(h.fake.launched().is_empty());
}

#[test]
fn a_steps_timer_pauses_while_its_agent_waits_and_moves_when_answered() {
    use crate::store::workflow_run::Paused;
    use jiff::SignedDuration;

    let h = Harness::new();
    let t0 = h.fake.now();
    h.start(script(
        "try { await agent({ profile: 'a', prompt: 'p', timeout: '5m' }) } catch (e) { return [e.cause, e.reason, e.handle] }",
    ));
    let asked = t0 + SignedDuration::from_secs(100);
    h.fake.set_asking("L1", Some(Some(asked)));
    h.fake.set_now(t0 + SignedDuration::from_secs(350));
    let status = h.advance().unwrap();
    assert_eq!(status.ended, None);
    assert_eq!(status.next, None, "marked timer is skipped in status.next");
    assert_eq!(
        h.record().open[&1].paused,
        Some(Paused {
            since: asked,
            step: 1,
        })
    );
    assert!(h.fake.stopped().is_empty());

    h.fake.set_asking("L1", None);
    h.fake.set_now(t0 + SignedDuration::from_secs(400));
    let status = h.advance().unwrap();
    let moved = t0 + SignedDuration::from_secs(600);
    assert_eq!(status.ended, None);
    assert_eq!(status.next, Some(moved));
    assert_eq!(h.record().open[&1].paused, None);
    assert_eq!(h.record().open[&1].expires, Some(moved));

    h.fake.set_now(t0 + SignedDuration::from_secs(599));
    assert_eq!(h.advance().unwrap().ended, None);

    h.fake.set_now(moved);
    h.advance();
    assert_eq!(
        h.done(),
        json!(["timeout", "the call ran past its timeout of 5m", "agent"])
    );
    assert_eq!(h.fake.stopped(), ["L1"]);
}

#[test]
fn a_late_pass_starts_the_pause_at_asking_and_does_not_time_out_before_the_moved_instant() {
    use crate::store::workflow_run::Paused;
    use jiff::SignedDuration;

    let h = Harness::new();
    let t0 = h.fake.now();
    h.start(script(
        "try { await agent({ profile: 'a', prompt: 'p', timeout: '5m' }) } catch (e) { return e.cause }",
    ));
    let asked = t0 + SignedDuration::from_secs(295);
    h.fake.set_asking("L1", Some(Some(asked)));
    h.fake.set_now(t0 + SignedDuration::from_secs(305));
    let status = h.advance().unwrap();
    assert_eq!(status.ended, None);
    assert_eq!(
        h.record().open[&1].paused,
        Some(Paused {
            since: asked,
            step: 1,
        })
    );
    assert_eq!(
        h.record().open[&1].expires,
        Some(t0 + SignedDuration::from_secs(300))
    );

    h.fake.set_asking("L1", None);
    h.fake.set_now(t0 + SignedDuration::from_secs(310));
    let status = h.advance().unwrap();
    let moved = t0 + SignedDuration::from_secs(315);
    assert_eq!(status.ended, None);
    assert_eq!(h.record().open[&1].paused, None);
    assert_eq!(h.record().open[&1].expires, Some(moved));

    h.fake.set_now(t0 + SignedDuration::from_secs(314));
    assert_eq!(h.advance().unwrap().ended, None);

    h.fake.set_now(moved);
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
}

#[test]
fn a_calls_and_runs_timers_pause_for_a_waiting_step_while_a_sibling_shell_still_times_out() {
    use crate::store::workflow_run::Paused;
    use jiff::SignedDuration;

    let h = Harness::new();
    let t0 = h.fake.now();
    let child = module(
        "await parallel([\n\
           () => agent({ profile: 'a', prompt: 'p' }),\n\
           () => agent({ profile: 'b', prompt: 'p' }),\n\
         ])\n\
         return 'child'",
    );
    let mut input = h.input(script(&format!(
        "return await parallel([\n\
           () => workflow({{ script: {}, timeout: '4m' }}).catch(e => e.cause),\n\
           () => shell({{ command: 'sleep 30', timeout: '2m' }}).catch(e => e.cause),\n\
           () => sleep('2m'),\n\
         ])",
        serde_json::to_string(&child).unwrap()
    )));
    input.timeout = Some("5m".to_owned());
    h.start_with(input);

    let rec = h.record();
    let step_by = |block: &str, profile: Option<&str>| {
        rec.open
            .values()
            .find(|s| {
                s.block == block
                    && profile.is_none_or(|p| s.object.get("profile") == Some(&json!(p)))
            })
            .unwrap()
            .number
    };
    let wf_step = step_by("workflow", None);
    let a_step = step_by("agent", Some("a"));
    let b_step = step_by("agent", Some("b"));
    let sh_step = step_by("shell", None);
    let sl_step = step_by("sleep", None);
    let launch_id = |profile: &str| {
        h.fake
            .launched()
            .into_iter()
            .find(|l| l.object.get("profile") == Some(&json!(profile)))
            .unwrap()
            .id
    };
    let a_launch = launch_id("a");
    let b_launch = launch_id("b");

    let asked_a = t0 + SignedDuration::from_secs(60);
    h.fake.set_asking(&a_launch, Some(Some(asked_a)));
    h.fake.set_now(t0 + SignedDuration::from_secs(65));
    h.advance();
    let rec = h.record();
    assert_eq!(
        rec.bounds.paused,
        Some(Paused {
            since: asked_a,
            step: a_step,
        })
    );
    assert_eq!(
        rec.open[&wf_step].paused,
        Some(Paused {
            since: asked_a,
            step: a_step,
        })
    );
    assert_eq!(rec.open[&sh_step].paused, None);
    assert_eq!(rec.open[&sl_step].paused, None);

    // Sibling shell and sleep still expire / wake at 2m (120s) while call and run stay paused.
    h.fake.set_now(t0 + SignedDuration::from_secs(130));
    h.advance();
    let rec = h.record();
    assert!(!rec.open.contains_key(&sh_step), "sibling shell timed out");
    assert!(!rec.open.contains_key(&sl_step), "sibling sleep woke");
    assert!(rec.open.contains_key(&wf_step));
    assert_eq!(rec.ended, None);

    // Overlapping wait: `b` starts asking while `a` stops; `since` stays `asked_a`, `step` renames.
    let asked_b = t0 + SignedDuration::from_secs(150);
    h.fake.set_asking(&b_launch, Some(Some(asked_b)));
    h.fake.set_asking(&a_launch, None);
    h.fake.set_now(t0 + SignedDuration::from_secs(250));
    h.advance();
    let rec = h.record();
    assert_eq!(
        rec.bounds.paused,
        Some(Paused {
            since: asked_a,
            step: b_step,
        })
    );
    assert_eq!(
        rec.open[&wf_step].paused,
        Some(Paused {
            since: asked_a,
            step: b_step,
        })
    );

    // Answer seen at 310s (past run's original 300s): span is 310 - 60 = 250s.
    h.fake.set_asking(&b_launch, None);
    h.fake.set_now(t0 + SignedDuration::from_secs(310));
    h.advance();
    let rec = h.record();
    assert_eq!(rec.ended, None);
    assert_eq!(rec.bounds.paused, None);
    assert_eq!(
        rec.bounds.expires,
        Some(t0 + SignedDuration::from_secs(550))
    );
    assert_eq!(rec.open[&wf_step].paused, None);
    assert_eq!(
        rec.open[&wf_step].expires,
        Some(t0 + SignedDuration::from_secs(490))
    );

    // At moved call instant (490s), workflow call times out and the script returns all three.
    h.fake.set_now(t0 + SignedDuration::from_secs(490));
    h.advance();
    assert_eq!(h.done(), json!(["timeout", "timeout", null]));
}

#[test]
fn a_follower_seat_asking_pauses_the_team_step_widens_its_launches_and_surfaces_waits_on_user() {
    use super::super::room::Pin;
    use crate::store::workflow_run::{Paused, StepAgents, waits_on_user};
    use jiff::SignedDuration;

    let h = Harness::new();
    let t0 = h.fake.now();
    let mut input = h.input(script(
        "try { await team({ team: 'crew', prompt: 'p', worktree: 'w', timeout: '5m' }) } catch (e) { return e.cause }",
    ));
    input.timeout = Some("10m".to_owned());
    h.start_with(input);

    let seat_id = "seat:codex:helper";
    h.fake.add_seat(
        Pin {
            run: h.id.clone(),
            step: 1,
            attempt: 1,
        },
        seat_id,
    );
    let asked = t0 + SignedDuration::from_secs(100);
    h.fake.set_asking(seat_id, Some(Some(asked)));
    h.fake.set_now(t0 + SignedDuration::from_secs(350));
    h.advance();

    let rec = h.record();
    assert_eq!(rec.ended, None);
    assert_eq!(
        rec.open[&1].paused,
        Some(Paused {
            since: asked,
            step: 1,
        })
    );
    assert_eq!(
        rec.bounds.paused,
        Some(Paused {
            since: asked,
            step: 1,
        })
    );
    let Work::Launch { launches, .. } = &rec.open[&1].work else {
        panic!("expected Work::Launch, got {:?}", rec.open[&1].work);
    };
    assert!(
        launches.iter().any(|l| l == seat_id),
        "team launches must widen to follower seat: {launches:?}"
    );
    let widened_count = launches.len();

    // A second advance with the same seats does not duplicate them.
    h.advance();
    let Work::Launch { launches, .. } = h.work(1) else {
        panic!("expected Work::Launch");
    };
    assert_eq!(launches.len(), widened_count);

    // `waits_on_user` reads the widened launches and finds the asking follower seat.
    let mut seat = crate::testkit::agent_state("codex", "helper", t0);
    seat.launch_id = Some("helper".to_owned().into());
    seat.status = crate::agents::AgentStatus::Waiting;
    let agents = [seat];
    assert_eq!(
        waits_on_user(&h.record(), &StepAgents::new(&[], &agents)),
        Some(1)
    );
}

#[test]
fn a_raised_ask_pauses_step_and_run_timers_and_surfaces_waits_on_user() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::store::workflow_run::{Paused, StepAgents, waits_on_user};
    use jiff::SignedDuration;

    let h = Harness::new();
    let t0 = h.fake.now();
    let mut input = h.input(script(
        "try { await agent({ profile: 'fixer', prompt: 'p', timeout: '5m' }) } catch (e) { return e.cause }",
    ));
    input.timeout = Some("10m".to_owned());
    h.start_with(input);

    let launch = h.fake.launched()[0].id.clone();
    let ask_opened = t0 + SignedDuration::from_secs(60);

    // A resting agent holding an open raised ask reads as waiting on the user through StepAgents.
    let mut agent = crate::testkit::agent_state("claude", "fixer", t0);
    agent.launch_id = Some("launch-fixer".to_owned().into());
    agent.status = crate::agents::AgentStatus::Idle;
    agent.raised_ask = Some(RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: t0 + SignedDuration::from_secs(45),
        basis_at: t0 + SignedDuration::from_secs(45),
        opened_at: Some(ask_opened),
        raised_by: None,
        text: Some("Proceed with force-push?".to_owned()),
        brief: Some("Force-push?".to_owned()),
    });
    let mut run = crate::store::run::RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        agent.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "p".to_owned(),
        std::path::PathBuf::from("/repo"),
    );
    run.launch_id = agent.launch_id.clone();
    let record_with_run = crate::store::workflow_run::Record {
        open: std::collections::BTreeMap::from([(
            1,
            crate::store::workflow_run::OpenStep {
                work: Work::Launch {
                    launches: vec![run.run_id.to_string()],
                    handle: Some("@fixer".to_owned()),
                },
                ..h.record().open[&1].clone()
            },
        )]),
        ..h.record()
    };
    assert_eq!(
        waits_on_user(&record_with_run, &StepAgents::new(&[run], &[agent])),
        Some(1),
        "resting step agent with an open raised ask must surface waits_on_user"
    );

    // And the ask's open time pauses both the step timer and the run timer past original expiry.
    h.fake.set_asking(&launch, Some(Some(ask_opened)));
    h.fake.set_now(t0 + SignedDuration::from_secs(360));
    h.advance();
    let rec = h.record();
    assert_eq!(rec.ended, None);
    assert_eq!(
        rec.open[&1].paused,
        Some(Paused {
            since: ask_opened,
            step: 1,
        })
    );
    assert_eq!(
        rec.bounds.paused,
        Some(Paused {
            since: ask_opened,
            step: 1,
        })
    );

    // Once answered at 420s (360s wait), both deadlines shift forward by 360s.
    h.fake.set_asking(&launch, None);
    h.fake.set_now(t0 + SignedDuration::from_secs(420));
    h.advance();
    let rec = h.record();
    assert_eq!(rec.open[&1].paused, None);
    assert_eq!(
        rec.open[&1].expires,
        Some(t0 + SignedDuration::from_secs(300 + 360))
    );
    assert_eq!(rec.bounds.paused, None);
    assert_eq!(
        rec.bounds.expires,
        Some(t0 + SignedDuration::from_secs(600 + 360))
    );
}

#[test]
fn a_step_starts_under_a_workflow_call_whose_instant_passed_while_marked() {
    use super::super::room::Look;
    use jiff::SignedDuration;
    use std::collections::BTreeMap;

    let h = Harness::new();
    let t0 = h.fake.now();
    let child = module(
        "const [a, b] = await parallel([\n\
           () => agent({ profile: 'a', prompt: 'p' }),\n\
           async () => {\n\
             await watch({ when: 'ci=passed' })\n\
             return await agent({ profile: 'b', prompt: 'p' })\n\
           },\n\
         ])\n\
         return [a.report, b.report]",
    );
    h.start(script(&format!(
        "return await workflow({{ script: {}, timeout: '5m' }})",
        serde_json::to_string(&child).unwrap()
    )));
    let asked = t0 + SignedDuration::from_secs(100);
    h.fake.set_asking("L1", Some(Some(asked)));
    h.fake.set_now(t0 + SignedDuration::from_secs(120));
    h.advance();
    assert!(h.record().open[&1].paused.is_some());

    // Past the call's original 5m instant while marked paused: the watch settles and agent `b`
    // starts.
    h.fake.set_look(
        "ci=passed",
        Look {
            truth: Some(true),
            readings: BTreeMap::new(),
        },
    );
    h.fake.set_now(t0 + SignedDuration::from_secs(350));
    h.advance();

    assert_eq!(h.ending(), None);
    let live = h.fake.live();
    let live_profiles: Vec<&str> = live
        .iter()
        .filter_map(|l| l.object.get("profile").and_then(serde_json::Value::as_str))
        .collect();
    assert_eq!(live_profiles, ["a", "b"]);
}

#[test]
fn asking_is_clamped_to_step_opened_and_now_and_unstamped_counts_from_now() {
    use crate::store::workflow_run::Paused;
    use jiff::SignedDuration;

    // Earlier than `step.opened` -> clamped to `step.opened`.
    let h = Harness::new();
    let t0 = h.fake.now();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p', timeout: '5m' })).report",
    ));
    let opened = h.record().open[&1].opened;
    h.fake
        .set_asking("L1", Some(Some(opened - SignedDuration::from_secs(60))));
    h.fake.set_now(t0 + SignedDuration::from_secs(30));
    h.advance();
    assert_eq!(
        h.record().open[&1].paused,
        Some(Paused {
            since: opened,
            step: 1,
        })
    );

    // Later than `now` -> clamped to `now`.
    let h = Harness::new();
    let t0 = h.fake.now();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p', timeout: '5m' })).report",
    ));
    let pass_now = t0 + SignedDuration::from_secs(30);
    h.fake
        .set_asking("L1", Some(Some(pass_now + SignedDuration::from_secs(60))));
    h.fake.set_now(pass_now);
    h.advance();
    assert_eq!(
        h.record().open[&1].paused,
        Some(Paused {
            since: pass_now,
            step: 1,
        })
    );

    // Unstamped asking row (`Some(None)`) -> counts from the pass's `now`.
    let h = Harness::new();
    let t0 = h.fake.now();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p', timeout: '5m' })).report",
    ));
    let pass_now = t0 + SignedDuration::from_secs(80);
    h.fake.set_asking("L1", Some(None));
    h.fake.set_now(pass_now);
    h.advance();
    assert_eq!(
        h.record().open[&1].paused,
        Some(Paused {
            since: pass_now,
            step: 1,
        })
    );
}

#[test]
fn an_ask_at_or_after_the_instant_times_out_in_the_same_round() {
    use jiff::SignedDuration;

    // Step timer: ask strictly after the instant (320s > 300s) and at the exact instant (300s ==
    // 300s).
    for (asked_secs, pass_secs) in [(320, 325), (300, 300)] {
        let h = Harness::new();
        let t0 = h.fake.now();
        h.start(script(
            "try { await agent({ profile: 'a', prompt: 'p', timeout: '5m' }) } catch (e) { return e.cause }",
        ));
        h.fake
            .set_asking("L1", Some(Some(t0 + SignedDuration::from_secs(asked_secs))));
        h.fake.set_now(t0 + SignedDuration::from_secs(pass_secs));
        h.advance();
        assert_eq!(
            h.done(),
            json!("timeout"),
            "step timer ask at {asked_secs}s (pass {pass_secs}s) must time out"
        );
        assert_eq!(h.fake.stopped(), ["L1"]);
    }

    // Unstamped ask at or after the instant (since = now = 300s == 300s).
    let h = Harness::new();
    let t0 = h.fake.now();
    h.start(script(
        "try { await agent({ profile: 'a', prompt: 'p', timeout: '5m' }) } catch (e) { return e.cause }",
    ));
    h.fake.set_asking("L1", Some(None));
    h.fake.set_now(t0 + SignedDuration::from_secs(300));
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
    assert_eq!(h.fake.stopped(), ["L1"]);

    // Run timer: ask strictly after and at the exact run instant (300s).
    for (asked_secs, pass_secs) in [(320, 325), (300, 300)] {
        let h = Harness::new();
        let t0 = h.fake.now();
        let mut input = h.input(script(
            "return (await agent({ profile: 'a', prompt: 'p' })).report",
        ));
        input.timeout = Some("5m".to_owned());
        h.start_with(input);
        h.fake
            .set_asking("L1", Some(Some(t0 + SignedDuration::from_secs(asked_secs))));
        h.fake.set_now(t0 + SignedDuration::from_secs(pass_secs));
        h.advance();
        let (reason, step, failure) = h.failed();
        assert_eq!(
            (reason.as_str(), step, failure.unwrap()["cause"].clone()),
            ("the run ran past its timeout", None, json!("timeout")),
            "run timer ask at {asked_secs}s (pass {pass_secs}s) must time out"
        );
        assert_eq!(h.record().bounds.paused, None);
        assert_eq!(h.fake.stopped(), ["L1"]);
    }

    // Workflow call timer: inner agent asks after the call's instant (300s).
    let h = Harness::new();
    let t0 = h.fake.now();
    let child = module("return (await agent({ profile: 'a', prompt: 'p' })).report");
    h.start(script(&format!(
        "try {{ await workflow({{ script: {}, timeout: '5m' }}) }} catch (e) {{ return e.cause }}",
        serde_json::to_string(&child).unwrap()
    )));
    h.fake
        .set_asking("L1", Some(Some(t0 + SignedDuration::from_secs(320))));
    h.fake.set_now(t0 + SignedDuration::from_secs(325));
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
    assert_eq!(h.fake.stopped(), ["L1"]);
}

#[test]
fn ending_a_run_clears_its_pause_mark_and_keeps_its_expiry() {
    use jiff::SignedDuration;

    // Cancel clears `bounds.paused` and keeps `bounds.expires`.
    let h = Harness::new();
    let t0 = h.fake.now();
    let mut input = h.input(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    input.timeout = Some("1h".to_owned());
    h.start_with(input);
    let expires = h.record().bounds.expires;
    h.fake
        .set_asking("L1", Some(Some(t0 + SignedDuration::from_secs(60))));
    h.fake.set_now(t0 + SignedDuration::from_secs(90));
    h.advance();
    assert!(h.record().bounds.paused.is_some());

    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    let rec = h.record();
    assert!(rec.ended.is_some());
    assert_eq!(rec.bounds.paused, None);
    assert_eq!(rec.bounds.expires, expires);

    // Uncaught failure (`pass::apply` -> `Change::end`) clears `bounds.paused` and keeps
    // `bounds.expires`.
    let h = Harness::new();
    let t0 = h.fake.now();
    let mut input = h.input(script(
        "await Promise.race([\n\
           agent({ profile: 'a', prompt: 'p' }),\n\
           shell({ command: 'exit 1' }),\n\
         ])",
    ));
    input.timeout = Some("1h".to_owned());
    h.start_with(input);
    let expires = h.record().bounds.expires;
    h.fake
        .set_asking("L1", Some(Some(t0 + SignedDuration::from_secs(60))));
    h.fake.set_now(t0 + SignedDuration::from_secs(90));
    h.advance();
    assert!(h.record().bounds.paused.is_some());

    h.run_hosts();
    let rec = h.record();
    assert!(rec.ended.is_some());
    assert_eq!(rec.bounds.paused, None);
    assert_eq!(rec.bounds.expires, expires);
}

#[test]
fn run_bounds_records_the_given_timeout_duration_across_start_and_resume() {
    let h = Harness::new();
    let mut input = h.input(script("await watch({ when: 'pr=merged' })\nreturn 1"));
    input.timeout = Some("2h".to_owned());
    h.start_with(input);
    assert_eq!(h.record().bounds.timeout.as_deref(), Some("2h"));
    assert!(h.record().bounds.expires.is_some());

    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    caught(|| resume(&h.state, &h.room, &h.id, Some("45m"), None)).unwrap();
    assert_eq!(h.record().bounds.timeout.as_deref(), Some("45m"));
    assert!(h.record().bounds.expires.is_some());

    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    caught(|| resume(&h.state, &h.room, &h.id, None, None)).unwrap();
    assert_eq!(h.record().bounds.timeout, None);
    assert_eq!(h.record().bounds.expires, None);
}

#[test]
fn a_timed_out_agent_step_records_every_timeout_state_and_children_before_stopping() {
    use crate::store::workflow_run::{
        StepAgent, TimeoutAgent, TimeoutAgentState, TimeoutChild, TimeoutChildKind,
        TimeoutChildStop, TimeoutSnapshot,
    };

    let cases = [
        (TimeoutAgentState::AtRest, None),
        (TimeoutAgentState::MidTurn, None),
        (
            TimeoutAgentState::AskingUser,
            Some("Approve deploy?".to_owned()),
        ),
        (TimeoutAgentState::Unknown, None),
    ];
    for (state, ask) in cases {
        let h = Harness::new();
        let since = h.fake.now() + jiff::SignedDuration::from_mins(4);
        let activity = h.fake.now() + jiff::SignedDuration::from_mins(5);
        let child = TimeoutChild {
            handle: Some("@simple-cable".to_owned()),
            kind: TimeoutChildKind::Subagent,
            profile: Some("gatekeeper".to_owned()),
            provider: "codex".to_owned(),
            session: Some("sess-child".to_owned()),
            run: Some("run_child".to_owned()),
            transcript: Some("/tmp/child.jsonl".to_owned()),
            started: Some(since),
            state: TimeoutAgentState::MidTurn,
            last_activity: Some(activity),
            task: Some("Run the gate".to_owned()),
            stop: TimeoutChildStop::WithParent,
        };
        let expected_agent = StepAgent {
            handle: Some("@bold-pillar".to_owned()),
            provider: "antigravity".to_owned(),
            session: Some("sess-root".to_owned()),
            run: Some("run_root".to_owned()),
            transcript: Some("/tmp/root.jsonl".to_owned()),
        };
        let expected_snapshot = TimeoutSnapshot {
            agent: TimeoutAgent {
                handle: None,
                provider: None,
                state,
                since: (state != TimeoutAgentState::Unknown).then_some(since),
                last_activity: (state != TimeoutAgentState::Unknown).then_some(activity),
                ask: ask.clone(),
            },
            children: vec![child],
        };
        h.fake.set_agent_facts(1, 1, expected_agent.clone());
        h.fake.set_timeout_snapshot(1, 1, expected_snapshot.clone());

        h.start(script(
            "try { await agent({ profile: 'sweeper', prompt: 'p', timeout: '10m' }) } catch (e) { return e.cause }",
        ));
        h.fake.later(jiff::SignedDuration::from_mins(11));
        h.advance();
        assert_eq!(h.done(), json!("timeout"), "{state:?}");

        let lines = h.lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].attempts, Some(1), "{state:?}");
        assert_eq!(lines[0].agent, Some(expected_agent), "{state:?}");
        assert_eq!(lines[0].at_timeout, Some(expected_snapshot), "{state:?}");

        let order: Vec<&str> = h
            .fake
            .trail()
            .into_iter()
            .filter(|call| matches!(*call, "step_facts" | "stop_launches"))
            .collect();
        assert_eq!(
            order.first().copied(),
            Some("step_facts"),
            "timeout snapshot must be read before any stop runs ({state:?}): {order:?}"
        );
        assert!(
            order.len() >= 2 && order[1..].iter().all(|call| *call == "stop_launches"),
            "owed stop must run after step_facts ({state:?}): {order:?}"
        );
    }
}

#[test]
fn a_never_registered_agent_timeout_records_not_registered() {
    use crate::store::workflow_run::{Hold, TimeoutAgentState, TimeoutSnapshot};

    // Case 1: expired while still Work::Due (never launched) -> no at_timeout snapshot.
    let h = Harness::new();
    h.start(script(
        "try { await agent({ profile: 'a', prompt: 'p', timeout: '0s' }) } catch (e) { return e.cause }",
    ));
    assert_eq!(h.done(), json!("timeout"));
    let lines = h.lines();
    assert_eq!(lines[0].agent, None);
    assert_eq!(lines[0].attempts, Some(0));
    assert_eq!(lines[0].at_timeout, None);

    // Case 2: expired while held by the run's parallel cap -> no at_timeout, reason names hold.
    let h = Harness::new();
    let parallel_script = "const slots = Array.from({ length: 8 }, () => agent({ profile: 'a', prompt: 'p' }))\n\
         const held = agent({ profile: 'b', prompt: 'p', timeout: '5m' }).catch(e => [e.cause, e.reason])\n\
         const got = await held\n\
         await Promise.all(slots)\n\
         return got";
    h.start(script(parallel_script));
    assert!(matches!(
        h.work(9),
        Work::Held {
            hold: Hold::Parallel,
            ..
        }
    ));
    h.fake.later(jiff::SignedDuration::from_mins(6));
    h.advance();
    let held_line = h
        .lines()
        .into_iter()
        .find(|line| line.number == 9)
        .expect("step 9 timed out");
    assert_eq!(held_line.at_timeout, None);
    match &held_line.settled {
        crate::store::workflow_run::Settled::Failure(val) => {
            let reason = val["reason"].as_str().unwrap_or("");
            assert!(
                reason.contains("parallel cap"),
                "parallel-held timeout must name the hold: {reason}"
            );
        }
        other => panic!("expected failure, got {other:?}"),
    }

    // Case 3: expired while held by the room -> no at_timeout, reason names the room hold.
    let h = Harness::new();
    h.fake.set_launch_hold(Some(Launched::Held {
        reason: "claude 5h window short".to_owned(),
        kind: None,
        key: None,
    }));
    h.start(script(
        "try { await agent({ profile: 'a', prompt: 'p', timeout: '5m' }) } catch (e) { return [e.cause, e.reason] }",
    ));
    assert!(matches!(
        h.work(1),
        Work::Held {
            hold: Hold::Room { .. },
            ..
        }
    ));
    h.fake.later(jiff::SignedDuration::from_mins(6));
    h.advance();
    let lines = h.lines();
    assert_eq!(lines[0].at_timeout, None);
    let done = h.done();
    assert_eq!(done[0], json!("timeout"));
    assert!(
        done[1]
            .as_str()
            .is_some_and(|r| r.contains("claude 5h window short")),
        "room-held timeout must name the room hold: {done}"
    );

    // Case 4: expired while Work::Starting before any launch registered -> NotRegistered.
    let h = Harness::new();
    h.fake.crash_at("launch", 1, false);
    assert!(
        h.start(script(
            "try { await agent({ profile: 'a', prompt: 'p', timeout: '10m' }) } catch (e) { return e.cause }",
        ))
        .is_none()
    );
    assert!(matches!(h.work(1), Work::Starting { .. }));
    h.fake.later(jiff::SignedDuration::from_mins(11));
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
    let lines = h.lines();
    assert_eq!(lines[0].agent, None);
    assert_eq!(lines[0].attempts, Some(1));
    assert_eq!(lines[0].at_timeout, Some(TimeoutSnapshot::not_registered()));
    assert_eq!(
        lines[0].at_timeout.as_ref().map(|s| s.agent.state),
        Some(TimeoutAgentState::NotRegistered)
    );
}

#[test]
fn a_timed_out_workflow_call_records_the_open_steps_it_dropped() {
    use crate::store::workflow_run::DroppedStep;

    let h = Harness::new();
    h.start(script(
        "try { await workflow({ script: \"export default async function () { agent({ profile: 'opus', prompt: 'p' }); await watch({ when: 'pr=merged' }) }\", timeout: '1m' }) } catch (e) { return e.cause }",
    ));
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.advance();
    assert_eq!(h.done(), json!("timeout"));
    let lines = h.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].block, "workflow");
    assert_eq!(lines[0].attempts, None);
    assert_eq!(
        lines[0].dropped,
        [
            DroppedStep {
                number: 2,
                block: "agent".to_owned(),
                summary: "opus".to_owned(),
            },
            DroppedStep {
                number: 3,
                block: "watch".to_owned(),
                summary: "pr=merged".to_owned(),
            },
        ]
    );
}
