//! Two processes at one run: a hook of the fake room runs the other process's step between two
//! calls of this one, and the step this one publishes after is compared with what moved.

use std::collections::BTreeMap;

use serde_json::json;

use super::super::room::Look;
use super::*;

fn true_look() -> Look {
    Look {
        truth: Some(true),
        readings: BTreeMap::new(),
    }
}

#[test]
fn a_resume_that_loses_to_another_leaves_the_files_its_record_names() {
    let h = Harness::new();
    h.start(script(
        "const t = await now()\nawait watch({ when: 'pr=merged' })\nreturn t",
    ));
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    let other = h.other();
    // `now` is the first room call a resume makes once it has planned.
    h.fake.hook("now", move || {
        other
            .as_process(|other| resume(&other.state, &other.room, &other.id, None, None))
            .expect("the other resume ran");
        other.fake.set_look("pr=merged", true_look());
        other.advance();
        true
    });
    let lost = resume(&h.state, &h.room, &h.id, None, None).unwrap_err();
    assert_eq!(
        format!("{lost:#}"),
        format!(
            "workflow run {} changed while it resumed; resume it again",
            h.id
        )
    );
    assert_eq!(h.lines().len(), 2);
    assert_eq!(h.done(), json!(h.fake.now().as_millisecond()));
    assert!(
        h.state
            .workflow_run(&h.id)
            .files(h.record().files)
            .join("root")
            .exists()
    );
}

#[test]
fn a_launch_another_process_made_after_this_one_read_the_record_is_not_stopped() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    h.fake.end("L1", None);
    let other = h.other();
    h.fake.hook("launches", move || {
        other.advance();
        true
    });
    h.advance();
    assert_eq!(h.fake.stopped(), Vec::<String>::new());
    assert_eq!(
        h.fake
            .live()
            .iter()
            .map(|launch| launch.id.as_str())
            .collect::<Vec<_>>(),
        ["L2"]
    );
    assert!(matches!(h.work(1), Work::Launch { .. }), "{:?}", h.work(1));
}

#[test]
fn a_launch_of_a_run_resumed_after_this_process_read_it_ended_is_not_stopped() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    let other = h.other();
    h.fake.hook("launches", move || {
        other
            .as_process(|other| resume(&other.state, &other.room, &other.id, None, None))
            .expect("the other resume ran");
        true
    });
    h.advance();
    assert_eq!(h.fake.stopped(), ["L1"]);
    assert_eq!(
        h.fake
            .live()
            .iter()
            .map(|launch| launch.id.as_str())
            .collect::<Vec<_>>(),
        ["L2"]
    );
}

#[test]
fn a_host_that_settled_its_step_before_its_spawner_published_is_not_killed() {
    let h = Harness::new();
    let other = h.other();
    h.fake.hook_after("start_host", move || {
        other.run_hosts();
        true
    });
    h.start(script(
        "return (await shell({ command: 'echo out' })).stdout",
    ));
    assert_eq!(h.done(), json!("out\n"));
    assert_eq!(h.fake.calls("kill"), 0);
}

#[test]
fn a_run_expiry_read_before_another_process_resumed_the_run_does_not_end_it() {
    let h = Harness::new();
    let mut input = h.input(script("await watch({ when: 'pr=merged' })\nreturn 1"));
    input.timeout = Some("1m".to_owned());
    h.start_with(input);
    h.fake.later(jiff::SignedDuration::from_mins(2));
    let other = h.other();
    h.fake.hook("now", move || {
        other
            .as_process(|other| cancel(&other.state, &other.room, &other.id))
            .expect("the other cancel ran");
        other
            .as_process(|other| resume(&other.state, &other.room, &other.id, Some("1h"), None))
            .expect("the other resume ran");
        true
    });
    h.advance();
    assert_eq!(h.ending(), None, "{:#?}", h.record());
    assert!(h.record().open.contains_key(&1));
}

#[test]
fn two_first_passes_at_once_journal_their_marks_once() {
    let h = Harness::new();
    let other = h.other();
    h.fake.hook("zone", move || {
        other.advance();
        true
    });
    h.start(script(
        "log('a')\nawait watch({ when: 'pr=merged' })\nreturn 1",
    ));
    let logs = h
        .journal()
        .into_iter()
        .filter(|event| matches!(event, Event::Log { .. }))
        .count();
    assert_eq!(logs, 1, "{:#?}", h.journal());
}

#[test]
fn a_launch_is_not_reserved_while_another_process_owes_a_stop_of_launches() {
    let h = Harness::new();
    h.start(script(
        "const one = team({ team: 'crew', prompt: 'one', worktree: 'w' })\n\
         await watch({ when: 'pr=merged' })\n\
         const two = await team({ team: 'crew', prompt: 'two', worktree: 'w' })\n\
         return [(await one).report, two.report]",
    ));
    h.fake.set_look("pr=merged", true_look());
    let other = h.other();
    h.fake.hook("admit", move || {
        let now = other.fake.now();
        other.publish(|change| {
            change.settle(1, Settled::Result(json!({ "report": "one done" })), now);
            change
                .next
                .owed
                .push(crate::store::workflow_run::Stop::Launches {
                    launches: vec!["L1".to_owned(), "L2".to_owned()],
                });
        });
        true
    });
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
fn a_pass_that_read_the_record_before_a_resume_removed_its_log_reads_again() {
    let h = Harness::new();
    h.start(script(
        "const t = await now()\nawait watch({ when: 'pr=merged' })\nawait watch({ when: 'ci=passed' })\nreturn t",
    ));
    h.fake.set_look("pr=merged", true_look());
    let other = h.other();
    // `zone` is the first room call of a pass, made once it has read the record.
    h.fake.hook("zone", move || {
        other
            .as_process(|other| cancel(&other.state, &other.room, &other.id))
            .expect("the other cancel ran");
        other
            .as_process(|other| resume(&other.state, &other.room, &other.id, None, None))
            .expect("the other resume ran");
        true
    });
    assert!(h.advance().is_some());
    assert_eq!(h.ending(), None, "{:#?}", h.record());
    assert!(h.record().open.contains_key(&3), "{:#?}", h.record());
}

#[test]
fn two_processes_unpausing_the_same_timer_move_its_instant_once() {
    use jiff::SignedDuration;

    let h = Harness::new();
    let t0 = h.fake.now();
    let mut input = h.input(script(
        "return (await agent({ profile: 'a', prompt: 'p', timeout: '5m' })).report",
    ));
    input.timeout = Some("5m".to_owned());
    h.start_with(input);

    let asked = t0 + SignedDuration::from_secs(60);
    h.fake.set_asking("L1", Some(Some(asked)));
    h.fake.set_now(t0 + SignedDuration::from_secs(90));
    h.advance();
    assert!(h.record().bounds.paused.is_some());
    assert!(h.record().open[&1].paused.is_some());

    // Answer seen at 160s: span is 100s, so both instants move from 300s to 400s once.
    h.fake.set_asking("L1", None);
    h.fake.set_now(t0 + SignedDuration::from_secs(160));
    let other = h.other();
    h.fake.hook("now", move || {
        other.advance();
        true
    });
    h.advance();

    let expected = Some(t0 + SignedDuration::from_secs(400));
    let rec = h.record();
    assert_eq!(rec.bounds.paused, None);
    assert_eq!(rec.bounds.expires, expected);
    assert_eq!(rec.open[&1].paused, None);
    assert_eq!(rec.open[&1].expires, expected);
}

#[test]
fn a_launch_published_after_this_advances_listing_is_not_restarted_or_failed() {
    use std::cell::Cell;
    use std::rc::Rc;

    let h = Harness::new();
    // Stop after the first pass opens step 1 as `Due`, before `admit` launches it.
    h.fake.crash_at("admit", 1, false);
    assert!(
        h.start(script(
            "return (await agent({ profile: 'a', prompt: 'p' })).report",
        ))
        .is_none()
    );
    assert!(matches!(h.work(1), Work::Due));

    // Between this advance's listing (which sees no launch yet) and its observe, another process
    // advances step 1 to `Work::Launch` (`L1`).
    let other = h.other();
    let fired = Rc::new(Cell::new(false));
    let seen_hook = Rc::clone(&fired);
    h.fake.hook_after("launches", move || {
        seen_hook.set(true);
        other.advance();
        true
    });
    h.advance();

    assert!(fired.get(), "after-launches hook must fire");
    assert_eq!(h.ending(), None, "{:#?}", h.record());
    assert_eq!(h.record().open[&1].attempt, 1, "{:#?}", h.record().open[&1]);
    assert!(matches!(h.work(1), Work::Launch { .. }), "{:?}", h.work(1));
    assert_eq!(
        h.fake
            .launched()
            .iter()
            .map(|launch| launch.id.as_str())
            .collect::<Vec<_>>(),
        ["L1"]
    );
    assert_eq!(h.fake.stopped(), Vec::<String>::new());
}

#[test]
fn a_stale_listing_does_not_reinstate_a_cleared_pause_mark_or_double_credit_a_wait() {
    use jiff::SignedDuration;
    use std::cell::Cell;
    use std::rc::Rc;

    let h = Harness::new();
    let t0 = h.fake.now();
    let mut input = h.input(script(
        "return (await agent({ profile: 'a', prompt: 'p', timeout: '5m' })).report",
    ));
    input.timeout = Some("5m".to_owned());
    h.start_with(input);

    let asked = t0 + SignedDuration::from_secs(10);
    h.fake.set_asking("L1", Some(Some(asked)));
    h.fake.set_now(t0 + SignedDuration::from_secs(20));
    h.advance();
    assert!(h.record().bounds.paused.is_some());
    assert!(h.record().open[&1].paused.is_some());

    // This advance lists launches while L1 still reads asking; before it syncs waits, the user
    // answers and another advance clears both marks and moves both instants from 300s to 400s.
    h.fake.set_now(t0 + SignedDuration::from_secs(110));
    let other = h.other();
    let fired = Rc::new(Cell::new(false));
    let seen_hook = Rc::clone(&fired);
    h.fake.hook_after("launches", move || {
        seen_hook.set(true);
        other.fake.set_asking("L1", None);
        other.advance();
        true
    });
    h.advance();

    assert!(fired.get(), "after-launches hook must fire");
    let expected = Some(t0 + SignedDuration::from_secs(400));
    let rec = h.record();
    assert_eq!(rec.bounds.paused, None, "run mark must not be reinstated");
    assert_eq!(rec.bounds.expires, expected);
    assert_eq!(
        rec.open[&1].paused, None,
        "step mark must not be reinstated"
    );
    assert_eq!(rec.open[&1].expires, expected);

    // A later advance sees no reinstated mark and credits nothing more.
    h.fake.set_now(t0 + SignedDuration::from_secs(121));
    h.advance();
    let rec = h.record();
    assert_eq!(rec.bounds.paused, None);
    assert_eq!(rec.bounds.expires, expected);
    assert_eq!(rec.open[&1].paused, None);
    assert_eq!(rec.open[&1].expires, expected);
}
