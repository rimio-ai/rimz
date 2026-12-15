//! A resume: from the first call that must run, over a fresh copy of the script, with the
//! lines below it kept.

use serde_json::json;

use super::*;

fn resumed(h: &Harness) {
    caught(|| resume(&h.state, &h.room, &h.id, None, None)).expect("the resume ran");
    h.fake.reborn();
}

fn die(h: &Harness, id: &str) {
    h.fake.end(
        id,
        Some(super::super::room::Ending::Failed(
            "the provider crashed".to_owned(),
        )),
    );
    h.advance();
}

#[test]
fn a_resume_is_refused_while_the_run_runs_once_it_ended_done_and_while_its_work_is_alive() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    let refused = |h: &Harness| {
        format!(
            "{:#}",
            resume(&h.state, &h.room, &h.id, None, None).unwrap_err()
        )
    };
    assert_eq!(
        refused(&h),
        format!("workflow run {} has not ended, so it does not resume", h.id)
    );
    h.edit_record(|record| {
        record.open.clear();
        record.ended = Some(crate::store::workflow_run::Ended {
            ending: Ending::Canceled,
            at: record.created_at,
            open: Vec::new(),
        });
    });
    assert_eq!(
        refused(&h),
        format!(
            "workflow run {} still has launch L1 alive; stop it before the run resumes",
            h.id
        )
    );
    h.fake.end("L1", completed("x"));
    h.edit_record(|record| {
        record.ended.as_mut().unwrap().ending = Ending::Done { result: json!(1) };
    });
    assert_eq!(
        refused(&h),
        format!("workflow run {} ended done, so it does not resume", h.id)
    );
}

#[test]
fn a_resume_past_an_edit_runs_the_edited_call_and_keeps_the_answers_before_it() {
    let h = Harness::new();
    let body = |prompt: &str| {
        format!(
            "const one = await shell({{ command: 'echo one' }})\n\
             const two = await agent({{ profile: 'a', prompt: '{prompt}' }})\n\
             const three = await agent({{ profile: 'b', prompt: 'p' }})\n\
             return [one.stdout, two.report, three.report]"
        )
    };
    let dir = h.workflow("flow", &body("v1"));
    h.start(Origin::Path(dir.clone()));
    h.run_hosts();
    h.fake.end("L1", completed("two"));
    h.advance();
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(3));
    std::fs::write(dir.join("workflow.js"), module(&body("v2"))).unwrap();
    resumed(&h);
    assert!(
        h.fake.take_hosts().is_empty(),
        "the command keeps its answer"
    );
    let prompts: Vec<String> = h
        .fake
        .live()
        .iter()
        .map(|launch| launch.object["prompt"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(prompts, ["v2"]);
    drive(&h, world);
    assert_eq!(h.done(), json!(["one\n", "L3 done", "L4 done"]));
    assert_eq!(h.record().files, 2);
    assert_eq!(h.record().launches, 4, "launches made are kept");
}

#[test]
fn a_resume_past_an_open_step_starts_it_again() {
    let h = Harness::new();
    let mut input = h.input(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    input.max_launches = Some(2);
    h.start_with(input);
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    assert_eq!(h.fake.stopped(), ["L1"]);
    resumed(&h);
    assert_eq!(
        h.record().bounds.launches,
        2,
        "a resume given no cap keeps the run's"
    );
    drive(&h, world);
    assert_eq!(h.done(), json!("L2 done"));
}

#[test]
fn a_resume_past_a_caught_failure_hands_the_saved_failure_back() {
    let h = Harness::new();
    h.start(script(
        "let first\ntry { first = (await agent({ profile: 'a', prompt: 'p' })).report } catch (e) { first = e.cause }\n\
         const second = await agent({ profile: 'b', prompt: 'p' })\nreturn [first, second.report]",
    ));
    die(&h, "L1");
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(2));
    resumed(&h);
    let live: Vec<String> = h
        .fake
        .live()
        .into_iter()
        .map(|launch| launch.object["profile"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(live, ["b"]);
    drive(&h, world);
    assert_eq!(h.done(), json!(["died", "L3 done"]));
}

#[test]
fn a_resume_past_a_caught_failure_in_a_pipeline_replays_the_same_calls() {
    let h = Harness::new();
    h.start(script(
        "let first\n\
         try { await pipeline(['x', 'y'], lane => agent({ profile: lane, prompt: lane })) }\n\
         catch (e) { first = [e.step, e.cause] }\n\
         const last = await agent({ profile: 'z', prompt: 'z' })\n\
         return [first, last.report]",
    ));
    die(&h, "L1");
    assert!(
        h.fake.live().iter().any(|launch| launch.id == "L2"),
        "lane y finishes before pipeline throws"
    );
    assert_eq!(
        h.record().open.keys().copied().collect::<Vec<_>>(),
        [2],
        "call 3 does not start while lane y is still open"
    );
    h.fake.end("L2", completed("y done"));
    h.advance();
    die(&h, "L3");
    assert_eq!(h.failed().1, Some(3));
    resumed(&h);
    let live: Vec<String> = h
        .fake
        .live()
        .into_iter()
        .map(|launch| launch.object["profile"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(live, ["z"], "replayed pipeline calls keep their answers");
    drive(&h, world);
    assert_eq!(h.done(), json!([[1, "died"], "L4 done"]));
}

#[test]
fn a_resume_past_an_edit_inside_a_workflow_call_whose_timeout_was_caught_runs_the_call_again() {
    let h = Harness::new();
    let dir = h.workflow(
        "flow",
        "let called\ntry { called = await workflow({ path: 'child', timeout: '1m' }) } catch (e) { called = e.cause }\n\
         const last = await agent({ profile: 'z', prompt: 'z' })\nreturn [called, last.report]",
    );
    let child = |command: &str| {
        module(&format!(
            "await shell({{ command: '{command}' }})\nreturn (await agent({{ profile: 'c', prompt: 'c' }})).report"
        ))
    };
    std::fs::create_dir_all(dir.join("child")).unwrap();
    std::fs::write(dir.join("child/workflow.js"), child("echo v1")).unwrap();
    h.start(Origin::Path(dir.clone()));
    h.run_hosts();
    assert_eq!(h.fake.live().len(), 1);
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.advance();
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(4));
    std::fs::write(dir.join("child/workflow.js"), child("echo v2")).unwrap();
    resumed(&h);
    drive(&h, world);
    assert_eq!(h.done(), json!(["L3 done", "L4 done"]));
    let commands: Vec<String> = h
        .lines()
        .into_iter()
        .filter(|line| line.block == "shell")
        .map(|line| line.summary)
        .collect();
    assert_eq!(commands, ["echo v2"]);
}

#[test]
fn a_resume_with_a_workflow_call_open_at_the_end_keeps_its_finished_childrens_answers() {
    let h = Harness::new();
    h.start(script(
        "return await workflow({ script: \"export default async function () { await shell({ command: 'echo a' }); return (await agent({ profile: 'c', prompt: 'c' })).report }\" })",
    ));
    h.run_hosts();
    assert_eq!(h.fake.live().len(), 1);
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    assert_eq!(h.record().ended.unwrap().open, [1, 3]);
    resumed(&h);
    assert!(
        h.fake.take_hosts().is_empty(),
        "the command under the call keeps its answer"
    );
    drive(&h, world);
    assert_eq!(h.done(), json!("L2 done"));
}

#[test]
fn a_resume_after_a_crash_between_sealing_and_its_publish_seals_again() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    die(&h, "L1");
    h.fake.crash_at("now", h.fake.calls("now") + 1, false);
    assert!(caught(|| resume(&h.state, &h.room, &h.id, None, None)).is_none());
    h.fake.reborn();
    let paths = h.state.workflow_run(&h.id);
    let generations = || {
        let mut names: Vec<String> = std::fs::read_dir(paths.home.join("files"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert!(!paths.files(2).exists() && h.record().files == 1);
    assert_eq!(
        generations().len(),
        2,
        "the run's copy and the staging the crash left"
    );
    resumed(&h);
    assert_eq!(h.record().files, 2);
    assert_eq!(generations(), ["2"]);
    drive(&h, world);
    assert_eq!(h.done(), json!("L2 done"));
}

#[test]
fn a_resume_runs_the_workflow_a_call_past_the_cut_names_now() {
    let h = Harness::new();
    let old = h.workflow("old", "return 'old'");
    let new = h.workflow("new", "return 'new'");
    h.fake.install("old", &old);
    h.fake.install("new", &new);
    std::fs::write(h.checkout.join("mode"), "old").unwrap();
    h.start(script(
        "const a = agent({ profile: 'a', prompt: 'p' })\n\
         const s = await shell({ command: 'cat mode' })\n\
         const w = await workflow({ name: s.stdout })\n\
         return [w, (await a).report]",
    ));
    h.run_hosts();
    assert_eq!(h.record().open.keys().copied().collect::<Vec<_>>(), [1]);
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    std::fs::write(h.checkout.join("mode"), "new").unwrap();
    resumed(&h);
    drive(&h, world);
    assert_eq!(h.done(), json!(["new", "L2 done"]));
}

#[test]
fn a_command_whose_stop_has_not_landed_keeps_it_owed_and_refuses_a_resume() {
    let h = Harness::new();
    h.start(script(
        "return (await shell({ command: 'echo out' })).stdout",
    ));
    let (_, host) = h.fake.take_hosts().remove(0);
    h.fake.linger(&host);
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    assert_eq!(
        h.record().owed,
        [crate::store::workflow_run::Stop::Process {
            process: host.clone()
        }]
    );
    let refused = resume(&h.state, &h.room, &h.id, None, None).unwrap_err();
    assert!(
        format!("{refused:#}").contains("still has a command alive"),
        "{refused:#}"
    );
    h.fake.kill_process(&host);
    h.advance();
    assert!(h.record().owed.is_empty());
}

#[test]
fn a_resume_whose_cleanup_fails_after_its_publish_returns_its_status_and_advances() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    die(&h, "L1");
    // A regular file in `files/` makes `remove_stale`'s `remove_dir_all` fail with ENOTDIR even
    // as root.
    let stale = h
        .state
        .workflow_run(&h.id)
        .home
        .join("files/.9.left.staging");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, "").unwrap();
    let status = resume(&h.state, &h.room, &h.id, None, None)
        .expect("the resume published, so it returns its status");
    assert!(stale.is_file(), "stale entry must have survived ENOTDIR");
    assert_eq!(status.ended, None);
    let live: Vec<String> = h.fake.live().into_iter().map(|launch| launch.id).collect();
    assert_eq!(live, ["L2"]);
}

#[test]
fn a_resume_that_cannot_take_the_lock_leaves_no_staging() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    die(&h, "L1");
    let lock = h.state.workspace_lock.clone();
    h.fake.hook("now", move || {
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        true
    });
    let refused = resume(&h.state, &h.room, &h.id, None, None);
    std::fs::remove_dir(&h.state.workspace_lock).unwrap();
    assert!(refused.is_err());
    let names: Vec<String> = std::fs::read_dir(h.state.workflow_run(&h.id).home.join("files"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["1"]);
}

#[test]
fn a_resume_removes_the_large_results_a_crashed_resume_left_in_its_log_generation() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    die(&h, "L1");
    let results = h.state.workflow_run(&h.id).results();
    std::fs::create_dir_all(&results).unwrap();
    std::fs::write(results.join("2.7.json"), "\"left\"").unwrap();
    resumed(&h);
    assert!(!results.join("2.7.json").exists());
}

#[test]
fn a_resume_owes_an_agent_starter_its_report_again_and_a_task_starter_none() {
    use crate::store::workflow_run::Starter;
    let task = Record::sample(WorkflowRunId::new(), Path::new("/checkout"))
        .task_started("sh", crate::ids::FireId::new(&crate::ids::TaskId::new()))
        .starter;
    let agent = Starter::Agent {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        launch: "lead".into(),
        detach: false,
    };
    for (starter, owed) in [(agent, true), (task, false)] {
        let h = Harness::new();
        let mut input = h.input(script("throw new Error('once')"));
        input.starter = starter;
        h.start_with(input);
        h.failed();
        let guard = WorkspaceLock::acquire(&h.state.workspace_lock).unwrap();
        assert!(strike_report(&h.state, &h.id, &guard).unwrap());
        drop(guard);
        resumed(&h);
        h.failed();
        assert_eq!(h.record().report, owed);
    }
}

#[test]
fn a_resume_refuses_a_path_workflow_that_gained_embedded_trees() {
    let h = Harness::new();
    let dir = h.workflow("flow", "throw new Error('once')");
    h.start(Origin::Path(dir.clone()));
    h.failed();
    std::fs::create_dir_all(dir.join("agents")).unwrap();
    let err = format!(
        "{:#}",
        resume(&h.state, &h.room, &h.id, None, None).unwrap_err()
    );
    assert!(
        err.contains(&dir.display().to_string())
            && err.contains("agents/")
            && err.contains("by name"),
        "expected seal refusal on path resume: {err}"
    );
}

#[test]
fn a_resume_refuses_an_unsafe_installed_workflow_that_gained_embedded_trees() {
    let h = Harness::new();
    let dir = h.workflow("pr.land", "throw new Error('once')");
    h.fake.install("pr.land", &dir);
    h.start(Origin::Name("pr.land".to_owned()));
    h.failed();
    std::fs::create_dir_all(dir.join("subagents")).unwrap();
    let err = format!(
        "{:#}",
        resume(&h.state, &h.room, &h.id, None, None).unwrap_err()
    );
    assert!(
        err.contains(&dir.display().to_string())
            && err.contains("subagents/")
            && err.contains("pr.land")
            && err.contains("rename"),
        "expected unsafe-name rename refusal on resume: {err}"
    );
}

#[test]
fn a_resume_clears_a_paused_run_timeout_with_or_without_a_new_timeout() {
    use jiff::SignedDuration;

    for next_timeout in [None, Some("10m")] {
        let h = Harness::new();
        let t0 = h.fake.now();
        let mut input = h.input(script(
            "return (await agent({ profile: 'a', prompt: 'p' })).report",
        ));
        input.timeout = Some("5m".to_owned());
        h.start_with(input);

        let asked = t0 + SignedDuration::from_secs(60);
        h.fake.set_asking("L1", Some(Some(asked)));
        h.fake.set_now(t0 + SignedDuration::from_secs(90));
        h.advance();
        assert!(
            h.record().bounds.paused.is_some(),
            "run timeout must be marked paused before cancel ({next_timeout:?})"
        );

        caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
        let resume_now = t0 + SignedDuration::from_secs(120);
        h.fake.set_now(resume_now);
        caught(|| resume(&h.state, &h.room, &h.id, next_timeout, None)).unwrap();
        h.fake.reborn();

        let rec = h.record();
        assert_eq!(rec.bounds.paused, None, "{next_timeout:?}");
        assert_eq!(
            rec.bounds.expires,
            next_timeout.map(|_| resume_now + SignedDuration::from_mins(10)),
            "{next_timeout:?}"
        );
    }
}

#[test]
fn resume_keeps_display_calls_below_the_cut_and_tolerates_a_missing_display_log() {
    // Scenario A: display log present; call below the cut is kept with no duplicate on resume,
    // and call at or past the cut is replaced cleanly.
    let h = Harness::new();
    let dir = h.workflow(
        "flow",
        "const a = await workflow({ script: 'export default async function () { const t = await now(); return { first: t } }' })\n\
         const b = await agent({ profile: 'b', prompt: 'v1' })\n\
         const c = await workflow({ script: 'export default () => \"after\"' })\n\
         return [a, b.report, c]",
    );
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    assert_eq!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .iter()
            .map(|c| c.number)
            .collect::<Vec<_>>(),
        [1]
    );
    die(&h, "L1");
    assert_eq!(h.failed().1, Some(3));

    resumed(&h);
    drive(&h, world);
    assert_eq!(
        h.done(),
        json!([{ "first": h.fake.now().as_millisecond() }, "L2 done", "after"])
    );
    let calls = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls.iter().map(|c| c.number).collect::<Vec<_>>(),
        [1, 4],
        "kept call 1 is not duplicated and post-cut call 4 is recorded once: {calls:#?}"
    );
    assert_eq!(
        calls[0].settled,
        Settled::Result(json!({ "first": h.fake.now().as_millisecond() }))
    );
    assert_eq!(calls[1].settled, Settled::Result(json!("after")));

    // Scenario B: display log deleted before resume; resume still succeeds and replays cleanly.
    let h = Harness::new();
    h.start(script(
        "const a = await workflow({ script: 'export default async function () { const t = await now(); return t }' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    ));
    die(&h, "L1");
    let paths = h.state.workflow_run(&h.id);
    std::fs::remove_file(paths.calls(h.record().log.generation)).unwrap();
    resumed(&h);
    drive(&h, world);
    assert_eq!(h.done(), json!([h.fake.now().as_millisecond(), "L2 done"]));
}

#[test]
fn can_resume_matches_resumes_liveness_gate() {
    let h = Harness::new();
    h.start(script(
        "return (await agent({ profile: 'a', prompt: 'p' })).report",
    ));
    // Running: cannot resume.
    assert!(!can_resume(&h.record(), &*h.room));
    assert!(resume(&h.state, &h.room, &h.id, None, None).is_err());

    // Ended canceled with live launch: cannot resume.
    h.edit_record(|record| {
        record.open.clear();
        record.ended = Some(crate::store::workflow_run::Ended {
            ending: Ending::Canceled,
            at: record.created_at,
            open: Vec::new(),
        });
    });
    assert!(!can_resume(&h.record(), &*h.room));
    assert!(resume(&h.state, &h.room, &h.id, None, None).is_err());

    // Live launch ended, but live owed process: cannot resume.
    h.fake.end("L1", completed("x"));
    let proc = h.fake.spawn();
    h.edit_record(|record| {
        record.owed.push(crate::store::workflow_run::Stop::Process {
            process: proc.clone(),
        });
    });
    assert!(!can_resume(&h.record(), &*h.room));
    assert!(resume(&h.state, &h.room, &h.id, None, None).is_err());

    // Process dead, canceled: CAN resume.
    h.fake.kill_process(&proc);
    assert!(can_resume(&h.record(), &*h.room));

    // Ended done: cannot resume.
    h.edit_record(|record| {
        record.ended.as_mut().unwrap().ending = Ending::Done { result: json!(1) };
    });
    assert!(!can_resume(&h.record(), &*h.room));
    assert!(resume(&h.state, &h.room, &h.id, None, None).is_err());

    // Ended failed with no live work: CAN resume, and resume succeeds.
    h.edit_record(|record| {
        record.owed.clear();
        record.ended.as_mut().unwrap().ending = Ending::Failed {
            reason: "boom".to_owned(),
            step: Some(1),
            failure: None,
            launch_refused: false,
        };
    });
    assert!(can_resume(&h.record(), &*h.room));
    resumed(&h);
    drive(&h, world);
    assert_eq!(h.done(), json!("L2 done"));
}

#[test]
fn resume_replaces_stale_display_row_when_fixed_or_edited_child_settles_differently() {
    use crate::store::workflow_run::{self as store, Settled, Step};

    // Scenario 1: nested workflow call throws (run ends failed with step: None, no answers).
    // Fixing the child and resuming replays with first_to_run == None; the display row must follow
    // the replay (showing the new result) while preserving the stored `opened` timestamp.
    let h = Harness::new();
    let dir = h.workflow("fixed-child", "return await workflow({ path: 'child.js' })");
    std::fs::write(
        dir.join("child.js"),
        module("throw new Error('child broke')"),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let (reason, step, _) = h.failed();
    assert!(reason.contains("child broke"), "{reason}");
    assert_eq!(step, None);
    let paths = h.state.workflow_run(&h.id);
    let before = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(before.len(), 1);
    let opened_at = before[0].opened.expect("initial display row has opened");
    assert!(matches!(before[0].settled, Settled::Failure(_)));

    // Fix child.js, advance clock, and resume.
    h.fake.later(jiff::SignedDuration::from_mins(5));
    std::fs::write(dir.join("child.js"), module("return { ok: true }")).unwrap();
    resumed(&h);
    assert_eq!(h.done(), json!({ "ok": true }));
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert_eq!(merged.len(), 1, "{merged:#?}");
    match &merged[0] {
        Step::Called(line) => {
            assert_eq!(line.settled, Settled::Result(json!({ "ok": true })));
            assert_eq!(line.opened, Some(opened_at));
        }
        other => panic!("expected Step::Called with fixed result, got {other:#?}"),
    }

    // Scenario 2: child below the resume cut returns a different value after edit (`first_to_run`
    // is the failing later step). The kept display row must update to the new value with `opened`
    // preserved, and a subsequent pass must not append a duplicate.
    let h = Harness::new();
    let dir = h.workflow(
        "edited-child",
        "const a = await workflow({ path: 'child.js' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    );
    std::fs::write(dir.join("child.js"), module("return { v: 1 }")).unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    let initial = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(initial.len(), 1);
    let opened_at = initial[0].opened.expect("initial opened");
    assert_eq!(initial[0].settled, Settled::Result(json!({ "v": 1 })));

    die(&h, "L1");
    assert_eq!(h.failed().1, Some(2));

    h.fake.later(jiff::SignedDuration::from_mins(5));
    std::fs::write(dir.join("child.js"), module("return { v: 2 }")).unwrap();
    resumed(&h);
    // Pass 1 after resume: step 2 is now open and step 1's display row already reflects `{ v: 2 }`.
    let calls_mid = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls_mid.last().unwrap().settled,
        Settled::Result(json!({ "v": 2 }))
    );
    let count_before_finish = calls_mid.len();
    // Finish step 2 -> pass 2 runs and must not duplicate step 1's replacement row.
    drive(&h, world);
    assert_eq!(h.done(), json!([{ "v": 2 }, "L2 done"]));
    let calls_after = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls_after.len(),
        count_before_finish,
        "subsequent pass must not duplicate unchanged replacement row: {calls_after:#?}"
    );
    let merged = store::steps(&paths, &h.record()).unwrap();
    match &merged[0] {
        Step::Called(line) => {
            assert_eq!(line.number, 1);
            assert_eq!(line.settled, Settled::Result(json!({ "v": 2 })));
            assert_eq!(line.opened, Some(opened_at));
        }
        other => panic!("expected updated Step::Called, got {other:#?}"),
    }
}

#[test]
fn malformed_display_log_does_not_block_advance_or_resume() {
    let corrupt_of_len = |len: usize| {
        let mut bytes = b"{not-valid-json".to_vec();
        while bytes.len() + 1 < len {
            bytes.push(b' ');
        }
        bytes.push(b'\n');
        bytes.truncate(len);
        bytes
    };

    // 1) Advance succeeds even if calls.<gen>.jsonl holds a full-length malformed JSON line.
    let h = Harness::new();
    h.start(script(
        "const a = await workflow({ script: 'export default () => 1' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    ));
    let paths = h.state.workflow_run(&h.id);
    let rec = h.record();
    assert!(rec.display_log > 0);
    std::fs::write(
        paths.calls(rec.log.generation),
        corrupt_of_len(rec.display_log as usize),
    )
    .unwrap();
    h.fake.end("L1", completed("ok"));
    h.advance();
    assert_eq!(h.done(), json!([1, "ok"]));

    // 2) Resume succeeds even if calls.<gen>.jsonl holds a full-length malformed JSON line.
    let h = Harness::new();
    h.start(script(
        "const a = await workflow({ script: 'export default () => 2' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    ));
    die(&h, "L1");
    let paths = h.state.workflow_run(&h.id);
    let rec = h.record();
    assert!(rec.display_log > 0);
    std::fs::write(
        paths.calls(rec.log.generation),
        corrupt_of_len(rec.display_log as usize),
    )
    .unwrap();
    resumed(&h);
    drive(&h, world);
    assert_eq!(h.done(), json!([2, "L2 done"]));
}

#[test]
fn resume_case1_reopened_thrown_call_reads_open_and_cancels_without_old_failure() {
    use crate::store::workflow_run::{self as store, Step};

    let h = Harness::new();
    let dir = h.workflow("case1", "return await workflow({ path: 'child.js' })");
    std::fs::write(
        dir.join("child.js"),
        module("throw new Error('old child failure')"),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    assert_eq!(h.failed().1, None);
    let paths = h.state.workflow_run(&h.id);
    assert_eq!(store::display_calls(&paths, &h.record()).unwrap().len(), 1);

    std::fs::write(
        dir.join("child.js"),
        module("return (await agent({ profile: 'a', prompt: 'p' })).report"),
    )
    .unwrap();
    resumed(&h);
    assert!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .is_empty(),
        "reopened call 1 must not keep its old failure display row"
    );
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(
        matches!(
            merged.as_slice(),
            [Step::Open(s1), Step::Open(s2)] if s1.number == 1 && s2.number == 2
        ),
        "step 1 must read open, not failed: {merged:#?}"
    );
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    let canceled = h.record();
    assert!(
        store::display_calls(&paths, &canceled).unwrap().is_empty(),
        "canceled run must never surface the old failure display row"
    );
    assert!(
        canceled.ended.as_ref().is_some_and(|e| e.open.contains(&1)),
        "step 1 must be in ended.open (stopped with the run): {:#?}",
        canceled.ended
    );
    assert!(
        store::steps(&paths, &canceled).unwrap().is_empty(),
        "no stale failed row may remain in steps after cancel"
    );
}

#[test]
fn resume_no_cut_drops_display_row_for_unsettled_workflow_call() {
    use crate::store::workflow_run as store;

    // When `first_to_run` is `None` (no cut, e.g. edited child awaits an unsettled promise so
    // the script ends `stuck` with no non-workflow call open), call 1 is still in `replayed.calls`
    // but NOT settled in `replayed.called`. Its old display row must be dropped.
    let h = Harness::new();
    let dir = h.workflow(
        "no-cut-unsettled",
        "return await workflow({ path: 'child.js' })",
    );
    std::fs::write(
        dir.join("child.js"),
        module("throw new Error('old child failure')"),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    assert_eq!(h.failed().1, None);
    let paths = h.state.workflow_run(&h.id);
    assert_eq!(store::display_calls(&paths, &h.record()).unwrap().len(), 1);

    std::fs::write(dir.join("child.js"), module("await new Promise(() => {})")).unwrap();
    resumed(&h);
    assert_eq!(h.failed().1, None);
    assert!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .is_empty(),
        "no-cut resume must drop display row when call 1 no longer settles"
    );
    assert!(
        store::steps(&paths, &h.record()).unwrap().is_empty(),
        "no stale failed display row may survive in steps"
    );
}

#[test]
fn resume_case2_edited_parallel_sibling_drops_stale_returned_row_while_new_child_runs() {
    use crate::store::workflow_run::{self as store, Settled, Step};

    let h = Harness::new();
    let dir = h.workflow(
        "case2",
        "return await Promise.all([\n\
           workflow({ path: 'a.js' }),\n\
           workflow({ path: 'b.js' }),\n\
         ])",
    );
    std::fs::write(dir.join("a.js"), module("await now()\nreturn 'a-v1'")).unwrap();
    std::fs::write(
        dir.join("b.js"),
        module("return (await agent({ profile: 'b', prompt: 'p' })).report"),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    die(&h, "L1");
    assert_eq!(h.failed().1, Some(4));
    assert!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .iter()
            .any(|line| line.number == 1 && line.settled == Settled::Result(json!("a-v1"))),
        "before resume, call 1 recorded returned a-v1"
    );

    std::fs::write(
        dir.join("a.js"),
        module(
            "await now()\n\
             const r = await agent({ profile: 'a', prompt: 'extra' })\n\
             return 'a-v2:' + r.report",
        ),
    )
    .unwrap();
    resumed(&h);
    assert!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .is_empty(),
        "edited sibling call 1 must drop its old a-v1 row while its new child runs"
    );
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(
        merged
            .iter()
            .any(|step| matches!(step, Step::Open(s) if s.number == 1)),
        "call 1 must read Step::Open while its new child runs: {merged:#?}"
    );
    drive(&h, world);
    assert_eq!(h.done(), json!(["a-v2:L3 done", "L2 done"]));
}

#[test]
fn resume_case3_removed_call_leaves_no_display_row_or_step() {
    use crate::store::workflow_run as store;

    let h = Harness::new();
    let dir = h.workflow(
        "case3",
        "await workflow({ script: 'export default () => \"early\"' })\n\
         await watch({ when: 'ci=passed' })\n\
         return 'done'",
    );
    h.fake.set_look(
        "ci=passed",
        Look {
            truth: Some(false),
            readings: std::collections::BTreeMap::from([(
                "ci".to_owned(),
                Some("pending".to_owned()),
            )]),
        },
    );
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    assert_eq!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .iter()
            .map(|c| c.number)
            .collect::<Vec<_>>(),
        [1]
    );
    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    std::fs::write(dir.join("workflow.js"), module("return 'bare'")).unwrap();
    resumed(&h);
    assert_eq!(h.done(), json!("bare"));
    assert!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .is_empty(),
        "removed call 1 must leave no display row"
    );
    assert!(
        store::steps(&paths, &h.record()).unwrap().is_empty(),
        "removed call 1 must leave no step in steps"
    );
}

#[test]
fn resume_case4_sibling_below_cut_reopened_by_dropping_post_cut_child_drops_old_row() {
    use crate::store::workflow_run::{self as store, Settled, Step};

    let h = Harness::new();
    let dir = h.workflow(
        "case4",
        "return await Promise.all([\n\
           workflow({ path: 'a.js' }),\n\
           workflow({ path: 'b.js' }),\n\
         ])",
    );
    std::fs::write(
        dir.join("a.js"),
        module(
            "const first = await agent({ profile: 'a1', prompt: 'p1' })\n\
             const second = await agent({ profile: 'a2', prompt: 'p2' })\n\
             return [first.report, second.report]",
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("b.js"),
        module("return (await agent({ profile: 'b1', prompt: 'p3' })).report"),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    // Open steps: 1 (a.js), 2 (a1 -> L1), 3 (b.js), 4 (b1 -> L2).
    // Complete L1 (step 2) -> opens step 5 (a2 -> L3).
    h.fake.end("L1", completed("a1-ok"));
    h.advance();
    // Complete L3 (step 5) -> a.js (call 1) settles with ["a1-ok", "a2-ok"].
    h.fake.end("L3", completed("a2-ok"));
    h.advance();
    assert!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .iter()
            .any(|c| c.number == 1 && c.settled == Settled::Result(json!(["a1-ok", "a2-ok"]))),
        "call 1 must have settled before step 4 fails"
    );
    // Fail L2 (step 4, under call 3) -> run fails at step 4 (cut = 4, drops step 5).
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(4));

    resumed(&h);
    assert!(
        store::display_calls(&paths, &h.record())
            .unwrap()
            .is_empty(),
        "call 1 reopened by dropping step 5 >= cut must drop its old display row"
    );
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(
        merged
            .iter()
            .any(|step| matches!(step, Step::Open(s) if s.number == 1)),
        "call 1 must read Step::Open while step 5 re-runs: {merged:#?}"
    );
    drive(&h, world);
    assert_eq!(h.done(), json!([["a1-ok", "L5 done"], "L4 done"]));
}

#[test]
fn resume_replacement_display_row_preserves_earlier_dropped_steps() {
    use crate::store::workflow_run::{self as store, DroppedStep, Settled, Step};

    let h = Harness::new();
    let dir = h.workflow(
        "keep-dropped",
        "const a = await workflow({ path: 'child.js' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    );
    // Call 1 opens bg agent (step 2) and awaits now() (step 3), returning immediately so step 2
    // is recorded in call 1's `dropped` list.
    std::fs::write(
        dir.join("child.js"),
        module(
            "agent({ profile: 'bg', prompt: 'bg' })\n\
             const t = await now()\n\
             return { v: 1, t }",
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    let before = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0].dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "bg".to_owned(),
        }],
        "initial display row must record dropped step 2"
    );
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(4));

    // Edit child.js so call 1 still settles from kept answer 3, but with a new return value.
    std::fs::write(
        dir.join("child.js"),
        module(
            "agent({ profile: 'bg', prompt: 'bg' })\n\
             const t = await now()\n\
             return { v: 2, t }",
        ),
    )
    .unwrap();
    resumed(&h);
    drive(&h, world);
    let merged = store::steps(&paths, &h.record()).unwrap();
    match &merged[0] {
        Step::Called(line) => {
            assert_eq!(line.number, 1);
            assert_eq!(
                line.settled,
                Settled::Result(json!({ "v": 2, "t": h.fake.now().as_millisecond() }))
            );
            assert_eq!(
                line.dropped,
                [DroppedStep {
                    number: 2,
                    block: "agent".to_owned(),
                    summary: "bg".to_owned(),
                }],
                "replacement row must preserve earlier dropped steps when this pass drops none"
            );
        }
        other => panic!("expected replacement Step::Called, got {other:#?}"),
    }
}

#[test]
fn malformed_display_log_keeps_good_lines_and_does_not_grow_on_later_passes() {
    use crate::store::workflow_run::{self as store, Settled, Step};

    let h = Harness::new();
    h.start(script(
        "const a = await workflow({ script: 'export default () => \"kept\"' })\n\
         const b = await agent({ profile: 'b', prompt: 'p1' })\n\
         const c = await agent({ profile: 'c', prompt: 'p2' })\n\
         return [a, b.report, c.report]",
    ));
    let paths = h.state.workflow_run(&h.id);
    let generation = h.record().log.generation;
    let calls_path = paths.calls(generation);
    let good = std::fs::read(&calls_path).unwrap();
    // Put a malformed line right beside the good line and advance record.display_log to cover both
    // directly on disk (`edit_record` commits and truncates the display log back to the old
    // length).
    let mut mixed = b"{not-valid-json\n".to_vec();
    mixed.extend_from_slice(&good);
    std::fs::write(&calls_path, &mixed).unwrap();
    let mixed_len = mixed.len() as u64;
    let mut record = h.record();
    record.display_log = mixed_len;
    crate::disk::atomic::write_temp_then_rename(&paths.record, &record).unwrap();

    // `steps` must skip the bad line and keep reading the good line.
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(
        merged.iter().any(
            |s| matches!(s, Step::Called(l) if l.number == 1 && l.settled == Settled::Result(json!("kept")))
        ),
        "steps must read good display row beside malformed line: {merged:#?}"
    );
    let orig_opened = match &merged[0] {
        Step::Called(l) => l.opened,
        other => panic!("expected Step::Called(1), got {other:#?}"),
    };

    // Pass 2 (agent b finishes) and pass 3 (agent c dies): display log must not grow.
    h.fake.end("L1", completed("b-ok"));
    h.advance();
    assert_eq!(
        h.record().display_log,
        mixed_len,
        "pass 2 must not re-append already-stored call 1 beside malformed line"
    );
    die(&h, "L2");
    assert_eq!(
        h.record().display_log,
        mixed_len,
        "pass 3 must not grow display log"
    );

    // Resuming over a malformed display log succeeds and carries the good row into the next gen.
    resumed(&h);
    let kept = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        kept.len(),
        1,
        "resume must carry only the good display row: {kept:#?}"
    );
    assert_eq!(kept[0].number, 1);
    assert_eq!(kept[0].opened, orig_opened);
    assert_eq!(kept[0].settled, Settled::Result(json!("kept")));
    h.fake.end("L3", completed("c-ok"));
    h.advance();
    assert_eq!(h.done(), json!(["kept", "b-ok", "c-ok"]));
}

#[test]
fn resume_edited_child_dropping_prior_calls_clears_stale_dropped_steps() {
    use crate::store::workflow_run::{self as store, DroppedStep, Settled, Step};

    // Reviewer trigger (R3-1 steps 1 to 5): call 1 drops step 2 (bg agent), awaits now() (step 3),
    // and returns; root step 4 dies. Editing child.js to `return { v: 2 }` removes steps 2 and 3,
    // so the root's agent becomes step 2. Neither the resume's kept row nor the first pass's
    // replacement row may keep step 2 in `dropped`.
    let h = Harness::new();
    let dir = h.workflow(
        "drop-stale",
        "const a = await workflow({ path: 'child.js' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    );
    std::fs::write(
        dir.join("child.js"),
        module(
            "agent({ profile: 'bg', prompt: 'bg' })\n\
             const t = await now()\n\
             return { v: 1, t }",
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    let before = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0].dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "bg".to_owned(),
        }]
    );
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(4));

    std::fs::write(dir.join("child.js"), module("return { v: 2 }")).unwrap();
    resumed(&h);

    // Every display-log row in the resumed generation (both the row `kept_lines` wrote at resume
    // and the replacement row the first pass appended) must carry no stale dropped step 2.
    let calls = store::display_calls(&paths, &h.record()).unwrap();
    assert!(
        !calls.is_empty(),
        "resumed run must record call 1 in the display log"
    );
    for (idx, row) in calls.iter().enumerate() {
        assert!(
            row.dropped.is_empty(),
            "display row {idx} must not keep stale dropped step 2: {calls:#?}"
        );
    }
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert_eq!(
        merged.len(),
        2,
        "expected call 1 and root step 2: {merged:#?}"
    );
    match &merged[0] {
        Step::Called(line) => {
            assert_eq!(line.number, 1);
            assert_eq!(line.settled, Settled::Result(json!({ "v": 2 })));
            assert!(line.dropped.is_empty());
        }
        other => panic!("expected Step::Called(1), got {other:#?}"),
    }
    match &merged[1] {
        Step::Open(open) => {
            assert_eq!(open.number, 2);
            assert_eq!(open.block, "agent");
            assert_eq!(open.summary, "b");
            assert_eq!(open.parent, None);
        }
        other => panic!("expected root agent as Step::Open(2), got {other:#?}"),
    }
}

#[test]
fn resume_edited_child_dropping_calls_with_same_return_value_clears_dropped_steps() {
    use crate::store::workflow_run::{self as store, DroppedStep, Settled, Step};

    // Case A (cut arm): child drops its calls yet returns the exact same value ("same").
    let h = Harness::new();
    let dir = h.workflow(
        "same-value-cut",
        "const a = await workflow({ path: 'child.js' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    );
    std::fs::write(
        dir.join("child.js"),
        module(
            "agent({ profile: 'bg', prompt: 'bg' })\n\
             await now()\n\
             return 'same'",
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    assert_eq!(
        store::display_calls(&paths, &h.record()).unwrap()[0]
            .dropped
            .len(),
        1
    );
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(4));

    std::fs::write(dir.join("child.js"), module("return 'same'")).unwrap();
    resumed(&h);
    let calls = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls.len(),
        1,
        "clean kept row needs no duplicate: {calls:#?}"
    );
    assert_eq!(calls[0].settled, Settled::Result(json!("same")));
    assert!(
        calls[0].dropped.is_empty(),
        "cut-arm kept row must clear stale dropped steps: {calls:#?}"
    );
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(matches!(&merged[0], Step::Called(l) if l.number == 1 && l.dropped.is_empty()));
    assert!(matches!(&merged[1], Step::Open(o) if o.number == 2 && o.parent.is_none()));

    // Case B (no-cut arm): root throws after call 1, so `first_to_run` is `None`. Editing child.js
    // to drop its calls and return the same value shrinks `dropped`, forcing resume to rewrite the
    // display log with an empty `dropped` list.
    let h2 = Harness::new();
    let dir2 = h2.workflow(
        "same-value-no-cut",
        "const a = await workflow({ path: 'child.js' })\n\
         throw new Error('after ' + a)",
    );
    std::fs::write(
        dir2.join("child.js"),
        module(
            "agent({ profile: 'bg', prompt: 'bg' })\n\
             await now()\n\
             return 'same'",
        ),
    )
    .unwrap();
    h2.start(Origin::Path(dir2.clone()));
    let paths2 = h2.state.workflow_run(&h2.id);
    assert_eq!(h2.failed().1, None);
    let gen_before = h2.record().log.generation;
    assert_eq!(
        store::display_calls(&paths2, &h2.record()).unwrap()[0]
            .dropped
            .len(),
        1
    );
    std::fs::write(dir2.join("child.js"), module("return 'same'")).unwrap();
    resumed(&h2);
    assert!(
        h2.record().log.generation > gen_before,
        "no-cut resume must rewrite the display log when dropped shrinks"
    );
    let calls2 = store::display_calls(&paths2, &h2.record()).unwrap();
    assert!(
        calls2.iter().all(|row| row.dropped.is_empty()),
        "no-cut resume and first pass must hold no stale dropped step: {calls2:#?}"
    );

    // Case C (pass Path 2 directly): a stored display row whose settled value, digest, parent, and
    // phase all match still counts as changed when its `dropped` list shrinks on a pass.
    let h3 = Harness::new();
    let dir3 = h3.workflow(
        "pass-shrink-dropped",
        "const a = await workflow({ path: 'child.js' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    );
    std::fs::write(dir3.join("child.js"), module("return 'same'")).unwrap();
    h3.start(Origin::Path(dir3));
    let paths3 = h3.state.workflow_run(&h3.id);
    let mut rec3 = h3.record();
    let calls_path3 = paths3.calls(rec3.log.generation);
    let mut row_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&calls_path3).unwrap()).unwrap();
    row_json["dropped"] = json!([DroppedStep {
        number: 2,
        block: "agent".to_owned(),
        summary: "bg".to_owned(),
    }]);
    let mut injected = serde_json::to_vec(&row_json).unwrap();
    injected.push(b'\n');
    std::fs::write(&calls_path3, &injected).unwrap();
    rec3.display_log = injected.len() as u64;
    crate::disk::atomic::write_temp_then_rename(&paths3.record, &rec3).unwrap();

    h3.fake.end("L1", completed("done-b"));
    h3.advance();
    assert_eq!(h3.done(), json!(["same", "done-b"]));
    let merged3 = store::steps(&paths3, &h3.record()).unwrap();
    match &merged3[0] {
        Step::Called(line) => {
            assert_eq!(line.number, 1);
            assert!(
                line.dropped.is_empty(),
                "pass must append a replacement clearing stale dropped even with same value: {line:#?}"
            );
        }
        other => panic!("expected Step::Called(1), got {other:#?}"),
    }
}

#[test]
fn resume_different_call_digest_at_kept_number_does_not_reuse_opened_or_row() {
    use crate::store::workflow_run::{self as store, Settled, Step};

    let h = Harness::new();
    let dir = h.workflow(
        "diff-digest",
        "const a = await workflow({ path: 'a.js' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    );
    std::fs::write(dir.join("a.js"), module("return 'a'")).unwrap();
    std::fs::write(dir.join("b.js"), module("return 'b'")).unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    let t0 = h.fake.now();
    let before = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].opened, Some(t0));
    die(&h, "L1");
    assert_eq!(h.failed().1, Some(2));

    // Advance the clock and replace call 1 with a different call (different digest) at step 1.
    h.fake.later(jiff::SignedDuration::from_mins(10));
    let t1 = h.fake.now();
    assert_ne!(t1, t0);
    std::fs::write(
        dir.join("workflow.js"),
        module(
            "const a = await workflow({ path: 'b.js' })\n\
             const b = await agent({ profile: 'b', prompt: 'p' })\n\
             return [a, b.report]",
        ),
    )
    .unwrap();
    resumed(&h);

    let calls = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls.len(),
        1,
        "resume must drop the old-digest row so the first pass writes one fresh row: {calls:#?}"
    );
    assert_eq!(calls[0].settled, Settled::Result(json!("b")));
    assert_eq!(
        calls[0].opened,
        Some(t1),
        "different call at step 1 must not reuse earlier call's opened timestamp"
    );

    // Also verify `record_settled_calls` itself never copies `opened` across mismatched digests
    // even if a stale row with another digest is already in `calls.<gen>.jsonl` on disk.
    let calls_path = paths.calls(h.record().log.generation);
    let mut rec = h.record();
    let mut stale: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&calls_path).unwrap()).unwrap();
    stale["digest"] = json!("deadbeef");
    stale["opened"] = json!(t0);
    let mut stale_bytes = serde_json::to_vec(&stale).unwrap();
    stale_bytes.push(b'\n');
    std::fs::write(&calls_path, &stale_bytes).unwrap();
    rec.display_log = stale_bytes.len() as u64;
    crate::disk::atomic::write_temp_then_rename(&paths.record, &rec).unwrap();

    h.fake.later(jiff::SignedDuration::from_mins(5));
    let t2 = h.fake.now();
    h.fake.end("L2", completed("b-done"));
    h.advance();
    assert_eq!(h.done(), json!(["b", "b-done"]));
    let merged = store::steps(&paths, &h.record()).unwrap();
    match &merged[0] {
        Step::Called(line) => {
            assert_eq!(
                line.opened,
                Some(t2),
                "pass must not copy `opened` from a display row with a different digest: {line:#?}"
            );
        }
        other => panic!("expected Step::Called(1), got {other:#?}"),
    }
}

#[test]
fn resume_r4_1_edited_inner_that_settles_clears_stale_dropped_steps() {
    use crate::store::workflow_run::{self as store, DroppedStep, Settled, Step};

    // Case A (exact step numbers 1=outer, 2=mid, 3=inner, 4=agent bg, 5=now, 6=agent last):
    // call 1 initially drops [2, 3, 4]. Editing inner.js so it no longer awaits the agent settles
    // calls 3, 2, and 1 in the resumed replay; call 1's `dropped` must no longer list 2, 3, or 4.
    let h = Harness::new();
    let dir = h.workflow(
        "r4-1-inner-settles",
        "const out = await workflow({ path: 'outer.js' })\n\
         const last = await agent({ profile: 'last', prompt: 'p' })\n\
         return [out, last.report]",
    );
    std::fs::write(
        dir.join("outer.js"),
        module(
            "workflow({ path: 'mid.js' })\n\
             await now()\n\
             return 'outer'",
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("mid.js"),
        module("return await workflow({ path: 'inner.js' })"),
    )
    .unwrap();
    std::fs::write(
        dir.join("inner.js"),
        module(
            "await agent({ profile: 'bg', prompt: 'bg' })\n\
             return 'inner'",
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    let before = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0].dropped,
        [
            DroppedStep {
                number: 2,
                block: "workflow".to_owned(),
                summary: "path mid.js".to_owned(),
            },
            DroppedStep {
                number: 3,
                block: "workflow".to_owned(),
                summary: "path inner.js".to_owned(),
            },
            DroppedStep {
                number: 4,
                block: "agent".to_owned(),
                summary: "bg".to_owned(),
            },
        ]
    );
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(6));

    std::fs::write(
        dir.join("inner.js"),
        module(
            "agent({ profile: 'bg', prompt: 'bg' })\n\
             return 'inner'",
        ),
    )
    .unwrap();
    resumed(&h);

    let calls = store::display_calls(&paths, &h.record()).unwrap();
    let call1_rows: Vec<&AnswerLine> = calls.iter().filter(|row| row.number == 1).collect();
    assert!(
        !call1_rows.is_empty(),
        "resumed run must keep call 1 in display log"
    );
    for (idx, row) in call1_rows.iter().enumerate() {
        assert!(
            row.dropped.is_empty(),
            "call 1 display row {idx} must not keep steps settled or dropped by inner: {calls:#?}"
        );
    }
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(
        merged.iter().any(|step| matches!(
            step,
            Step::Called(l) if l.number == 3 && l.settled == Settled::Result(json!("inner"))
        )),
        "step 3 (inner.js) must read as settled done with \"inner\": {merged:#?}"
    );
    assert!(
        merged
            .iter()
            .any(|step| matches!(step, Step::Called(l) if l.number == 1 && l.dropped.is_empty())),
        "step 1 (outer.js) must carry empty dropped list: {merged:#?}"
    );

    // Case B: inner.js removes the agent call completely while outer.js keeps `now()` at step 2.
    let h2 = Harness::new();
    let dir2 = h2.workflow(
        "r4-1-inner-drops-agent",
        "const out = await workflow({ path: 'outer.js' })\n\
         const last = await agent({ profile: 'last', prompt: 'p' })\n\
         return [out, last.report]",
    );
    std::fs::write(
        dir2.join("outer.js"),
        module(
            "const t = now()\n\
             workflow({ path: 'mid.js' })\n\
             await t\n\
             return 'outer'",
        ),
    )
    .unwrap();
    std::fs::write(
        dir2.join("mid.js"),
        module("return await workflow({ path: 'inner.js' })"),
    )
    .unwrap();
    std::fs::write(
        dir2.join("inner.js"),
        module(
            "await agent({ profile: 'bg', prompt: 'bg' })\n\
             return 'inner'",
        ),
    )
    .unwrap();
    h2.start(Origin::Path(dir2.clone()));
    let paths2 = h2.state.workflow_run(&h2.id);
    assert_eq!(
        store::display_calls(&paths2, &h2.record()).unwrap()[0]
            .dropped
            .iter()
            .map(|d| d.number)
            .collect::<Vec<_>>(),
        [3, 4, 5]
    );
    die(&h2, "L2");
    assert_eq!(h2.failed().1, Some(6));

    std::fs::write(dir2.join("inner.js"), module("return 'inner'")).unwrap();
    resumed(&h2);

    let calls2 = store::display_calls(&paths2, &h2.record()).unwrap();
    for row in calls2.iter().filter(|row| row.number == 1) {
        assert!(
            row.dropped.is_empty(),
            "call 1 must clear settled mid/inner from dropped: {calls2:#?}"
        );
    }
}

#[test]
fn resume_r4_2_timed_out_workflow_answer_filters_stale_dropped_steps() {
    use crate::store::workflow_run::{self as store, DroppedStep, Step};

    // Case A (cut arm, reviewer trigger R4-2): timed-out child call in a try/catch stores
    // `dropped: [2, 3]` on its answers-log line. Editing child.js to await one `watch` shifts the
    // root's agent to step 3; resume must clear both 2 and 3 from line 1's `dropped`.
    let h = Harness::new();
    let dir = h.workflow(
        "r4-2-timeout-cut",
        "let out\n\
         try {\n\
           out = await workflow({ path: 'child.js', timeout: '1m' })\n\
         } catch (e) {\n\
           out = e.cause\n\
         }\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [out, b.report]",
    );
    std::fs::write(
        dir.join("child.js"),
        module(
            "agent({ profile: 'slow1', prompt: 'p1' })\n\
             await agent({ profile: 'slow2', prompt: 'p2' })",
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.advance();
    let before_lines = h.lines();
    assert_eq!(before_lines[0].number, 1);
    assert_eq!(
        before_lines[0].dropped,
        [
            DroppedStep {
                number: 2,
                block: "agent".to_owned(),
                summary: "slow1".to_owned(),
            },
            DroppedStep {
                number: 3,
                block: "agent".to_owned(),
                summary: "slow2".to_owned(),
            },
        ]
    );
    die(&h, "L3");
    assert_eq!(h.failed().1, Some(4));

    std::fs::write(
        dir.join("child.js"),
        module("await watch({ when: 'ci=passed' })"),
    )
    .unwrap();
    resumed(&h);

    let after_lines = h.lines();
    assert_eq!(after_lines.len(), 1, "{after_lines:#?}");
    assert_eq!(after_lines[0].number, 1);
    assert!(
        after_lines[0].dropped.is_empty(),
        "kept timeout answer line must clear stale dropped steps 2 and 3: {after_lines:#?}"
    );
    let paths = h.state.workflow_run(&h.id);
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(
        matches!(
            merged.as_slice(),
            [Step::Answered(l), Step::Open(o)]
                if l.number == 1 && l.dropped.is_empty() && o.number == 3 && o.parent.is_none()
        ),
        "expected clean timed-out call 1 and root open agent at step 3: {merged:#?}"
    );

    // Case B (no-cut arm): root throws after catching the timeout, so `first_to_run` is `None`.
    // Editing child.js to await one `watch` shrinks line 1's `dropped`, so resume must bump the
    // log generation and persist the filtered answers.
    let h2 = Harness::new();
    let dir2 = h2.workflow(
        "r4-2-timeout-no-cut",
        "let out\n\
         try {\n\
           out = await workflow({ path: 'child.js', timeout: '1m' })\n\
         } catch (e) {\n\
           out = e.cause\n\
         }\n\
         throw new Error('after ' + out)",
    );
    std::fs::write(
        dir2.join("child.js"),
        module(
            "agent({ profile: 'slow1', prompt: 'p1' })\n\
             await agent({ profile: 'slow2', prompt: 'p2' })",
        ),
    )
    .unwrap();
    h2.start(Origin::Path(dir2.clone()));
    h2.fake.later(jiff::SignedDuration::from_mins(2));
    h2.advance();
    assert_eq!(h2.failed().1, None);
    let gen_before = h2.record().log.generation;
    assert_eq!(h2.lines()[0].dropped.len(), 2);

    std::fs::write(
        dir2.join("child.js"),
        module("await watch({ when: 'ci=passed' })"),
    )
    .unwrap();
    resumed(&h2);
    assert!(
        h2.record().log.generation > gen_before,
        "no-cut resume must rewrite answers when a timeout line's dropped list shrinks"
    );
    assert!(
        h2.lines()[0].dropped.is_empty(),
        "no-cut resume must clear stale dropped steps on timeout line: {:#?}",
        h2.lines()
    );
}

#[test]
fn resume_nested_closes_attribute_dropped_steps_to_the_closing_call_and_filter_matches() {
    use crate::store::workflow_run::{self as store, DroppedStep};

    // Case A: inner and outer both close in the same pass (inner first, then outer). First write
    // attributes inner-bg (4) to inner (3) and outer-bg (2) to outer (1); an ordinary resume keeps
    // both lists intact.
    let h = Harness::new();
    let dir = h.workflow(
        "nested-same-pass",
        "const out = await workflow({ path: 'outer.js' })\n\
         const last = await agent({ profile: 'last', prompt: 'p' })\n\
         return [out, last.report]",
    );
    std::fs::write(
        dir.join("outer.js"),
        module(
            "agent({ profile: 'outer-bg', prompt: 'obg' })\n\
             return await workflow({ path: 'inner.js' })",
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("inner.js"),
        module(
            "agent({ profile: 'inner-bg', prompt: 'ibg' })\n\
             await now()\n\
             return 'inner-v1'",
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    let initial = store::display_calls(&paths, &h.record()).unwrap();
    let row_of = |rows: &[AnswerLine], n: u64| {
        rows.iter()
            .rfind(|row| row.number == n)
            .cloned()
            .unwrap_or_else(|| panic!("missing display row for call {n}: {rows:#?}"))
    };
    assert_eq!(
        row_of(&initial, 3).dropped,
        [DroppedStep {
            number: 4,
            block: "agent".to_owned(),
            summary: "inner-bg".to_owned(),
        }]
    );
    assert_eq!(
        row_of(&initial, 1).dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "outer-bg".to_owned(),
        }]
    );
    die(&h, "L3");
    assert_eq!(h.failed().1, Some(6));

    std::fs::write(
        dir.join("inner.js"),
        module(
            "agent({ profile: 'inner-bg', prompt: 'ibg' })\n\
             await now()\n\
             return 'inner-v2'",
        ),
    )
    .unwrap();
    resumed(&h);
    let after = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        row_of(&after, 3).dropped,
        [DroppedStep {
            number: 4,
            block: "agent".to_owned(),
            summary: "inner-bg".to_owned(),
        }],
        "inner call 3 must keep its own dropped step 4 after resume: {after:#?}"
    );
    assert_eq!(
        row_of(&after, 1).dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "outer-bg".to_owned(),
        }],
        "outer call 1 must keep its own dropped step 2 after resume: {after:#?}"
    );

    // Case B: outer initially closed first (taking outer-bg, inner, inner-bg, inner-wait). After
    // editing inner.js so inner closes before outer in the same replay, inner drops inner-bg (5)
    // and outer drops only outer-bg (2). Call 1's carried list must keep only step 2.
    let h2 = Harness::new();
    let dir2 = h2.workflow(
        "nested-reordered-close",
        "const out = await workflow({ path: 'outer.js' })\n\
         const last = await agent({ profile: 'last', prompt: 'p' })\n\
         return [out, last.report]",
    );
    std::fs::write(
        dir2.join("outer.js"),
        module(
            "agent({ profile: 'outer-bg', prompt: 'obg' })\n\
             const t = now()\n\
             workflow({ path: 'inner.js' })\n\
             await t\n\
             return 'outer'",
        ),
    )
    .unwrap();
    std::fs::write(
        dir2.join("inner.js"),
        module(
            "agent({ profile: 'inner-bg', prompt: 'ibg' })\n\
             await agent({ profile: 'inner-wait', prompt: 'iw' })\n\
             return 'inner'",
        ),
    )
    .unwrap();
    h2.start(Origin::Path(dir2.clone()));
    let paths2 = h2.state.workflow_run(&h2.id);
    assert_eq!(
        store::display_calls(&paths2, &h2.record()).unwrap()[0]
            .dropped
            .iter()
            .map(|d| d.number)
            .collect::<Vec<_>>(),
        [2, 4, 5, 6]
    );
    die(&h2, "L4");
    assert_eq!(h2.failed().1, Some(7));

    std::fs::write(
        dir2.join("inner.js"),
        module(
            "agent({ profile: 'inner-bg', prompt: 'ibg' })\n\
             return 'inner'",
        ),
    )
    .unwrap();
    resumed(&h2);
    let after2 = store::display_calls(&paths2, &h2.record()).unwrap();
    assert_eq!(
        row_of(&after2, 1).dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "outer-bg".to_owned(),
        }],
        "outer call 1 must drop 4 (settled) and 5 (dropped by inner) from its dropped list: {after2:#?}"
    );
}

#[test]
fn resume_same_block_edited_object_at_carried_dropped_number_refreshes_summary() {
    use crate::store::workflow_run::{self as store, DroppedStep};

    // Case A (cut arm + display row): edited same-block dropped call prints its new summary.
    let h = Harness::new();
    let dir = h.workflow(
        "refresh-summary-cut",
        "const a = await workflow({ path: 'child.js' })\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [a, b.report]",
    );
    std::fs::write(
        dir.join("child.js"),
        module(
            "agent({ profile: 'old-bg', prompt: 'p1' })\n\
             await now()\n\
             return 'same'",
        ),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    let paths = h.state.workflow_run(&h.id);
    assert_eq!(
        store::display_calls(&paths, &h.record()).unwrap()[0].dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "old-bg".to_owned(),
        }]
    );
    die(&h, "L2");
    assert_eq!(h.failed().1, Some(4));

    std::fs::write(
        dir.join("child.js"),
        module(
            "agent({ profile: 'new-bg', prompt: 'p2' })\n\
             await now()\n\
             return 'same'",
        ),
    )
    .unwrap();
    resumed(&h);
    let calls = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls.last().unwrap().dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "new-bg".to_owned(),
        }],
        "cut-arm display row must refresh dropped step summary: {calls:#?}"
    );

    // Case B (no-cut arm + display row): summary change with equal length still rewrites the log.
    let h2 = Harness::new();
    let dir2 = h2.workflow(
        "refresh-summary-no-cut",
        "const a = await workflow({ path: 'child.js' })\n\
         throw new Error('after ' + a)",
    );
    std::fs::write(
        dir2.join("child.js"),
        module(
            "agent({ profile: 'old-bg', prompt: 'p1' })\n\
             await now()\n\
             return 'same'",
        ),
    )
    .unwrap();
    h2.start(Origin::Path(dir2.clone()));
    let paths2 = h2.state.workflow_run(&h2.id);
    assert_eq!(h2.failed().1, None);
    let gen_before = h2.record().log.generation;

    std::fs::write(
        dir2.join("child.js"),
        module(
            "agent({ profile: 'new-bg', prompt: 'p2' })\n\
             await now()\n\
             return 'same'",
        ),
    )
    .unwrap();
    resumed(&h2);
    assert!(
        h2.record().log.generation > gen_before,
        "no-cut resume must rewrite display log when a dropped step's summary changes"
    );
    let calls2 = store::display_calls(&paths2, &h2.record()).unwrap();
    assert_eq!(
        calls2.last().unwrap().dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "new-bg".to_owned(),
        }],
        "no-cut display row must refresh dropped step summary: {calls2:#?}"
    );

    // Case C (no-cut arm + timeout answer line): refreshed summary on a kept timeout answer line.
    let h3 = Harness::new();
    let dir3 = h3.workflow(
        "refresh-summary-timeout",
        "let out\n\
         try {\n\
           out = await workflow({ path: 'child.js', timeout: '1m' })\n\
         } catch (e) {\n\
           out = e.cause\n\
         }\n\
         throw new Error('after ' + out)",
    );
    std::fs::write(
        dir3.join("child.js"),
        module("await agent({ profile: 'old-slow', prompt: 'p1' })"),
    )
    .unwrap();
    h3.start(Origin::Path(dir3.clone()));
    h3.fake.later(jiff::SignedDuration::from_mins(2));
    h3.advance();
    assert_eq!(h3.failed().1, None);
    let gen_before3 = h3.record().log.generation;

    std::fs::write(
        dir3.join("child.js"),
        module("await agent({ profile: 'new-slow', prompt: 'p2' })"),
    )
    .unwrap();
    resumed(&h3);
    assert!(
        h3.record().log.generation > gen_before3,
        "no-cut resume must rewrite answers when a timeout line's dropped summary changes"
    );
    assert_eq!(
        h3.lines()[0].dropped,
        [DroppedStep {
            number: 2,
            block: "agent".to_owned(),
            summary: "new-slow".to_owned(),
        }],
        "timeout answer line must refresh dropped step summary: {:#?}",
        h3.lines()
    );
}

#[test]
fn resume_drops_unused_timeout_line_when_edited_child_settles() {
    use crate::store::workflow_run::{self as store, Settled, Step};

    // Case A (no-cut arm): root returns an awaited child that timed out. Editing child.js to
    // `return 7` settles the child before the replay reads the timeout line, so `first_to_run` is
    // `None`. Resume must drop the unused timeout line so the resumed run records call 1 as
    // settled with 7 instead of leaving a stale timeout answer in the log.
    let h = Harness::new();
    let dir = h.workflow(
        "unused-timeout-no-cut",
        "return await workflow({ path: 'child.js', timeout: '1m' })",
    );
    std::fs::write(
        dir.join("child.js"),
        module("await agent({ profile: 'slow', prompt: 'p' })"),
    )
    .unwrap();
    h.start(Origin::Path(dir.clone()));
    h.fake.later(jiff::SignedDuration::from_mins(2));
    h.advance();
    assert_eq!(h.failed().1, Some(1));
    assert_eq!(h.lines().len(), 1);
    let gen_before = h.record().log.generation;

    std::fs::write(dir.join("child.js"), module("return 7")).unwrap();
    resumed(&h);
    assert_eq!(h.done(), json!(7));
    assert!(
        h.record().log.generation > gen_before,
        "no-cut resume must rewrite the log when dropping an unused timeout line"
    );
    assert!(
        h.lines().is_empty(),
        "stale timeout line must be dropped from answers: {:#?}",
        h.lines()
    );
    let paths = h.state.workflow_run(&h.id);
    let calls = store::display_calls(&paths, &h.record()).unwrap();
    assert_eq!(
        calls.len(),
        1,
        "expected one settled display row: {calls:#?}"
    );
    assert_eq!(calls[0].number, 1);
    assert_eq!(calls[0].settled, Settled::Result(json!(7)));
    let merged = store::steps(&paths, &h.record()).unwrap();
    assert!(
        matches!(
            merged.as_slice(),
            [Step::Called(line)] if line.number == 1 && line.settled == Settled::Result(json!(7))
        ),
        "step 1 must read as settled done with 7, not timed out: {merged:#?}"
    );

    // Case B (no-cut arm with an earlier used answer): an answer line read before the child
    // settles stays in the log while the unused timeout line after it is dropped.
    let h2 = Harness::new();
    let dir2 = h2.workflow(
        "unused-timeout-keeps-earlier-answer",
        "const t = await now()\n\
         const out = await workflow({ path: 'child.js', timeout: '1m' })\n\
         return [t, out]",
    );
    std::fs::write(
        dir2.join("child.js"),
        module("await agent({ profile: 'slow', prompt: 'p' })"),
    )
    .unwrap();
    h2.start(Origin::Path(dir2.clone()));
    h2.fake.later(jiff::SignedDuration::from_mins(2));
    h2.advance();
    assert_eq!(h2.failed().1, Some(2));
    let t0 = h2.lines()[0].settled.clone();
    assert_eq!(h2.lines().len(), 2);

    std::fs::write(dir2.join("child.js"), module("return 7")).unwrap();
    resumed(&h2);
    let Settled::Result(t0_val) = t0 else {
        panic!("expected now() result");
    };
    assert_eq!(h2.done(), json!([t0_val, 7]));
    let lines2 = h2.lines();
    assert_eq!(
        lines2.len(),
        1,
        "earlier used now() answer stays while unused timeout line is dropped: {lines2:#?}"
    );
    assert_eq!(lines2[0].number, 1);
    assert_eq!(lines2[0].block, "now");
    let paths2 = h2.state.workflow_run(&h2.id);
    let merged2 = store::steps(&paths2, &h2.record()).unwrap();
    assert!(
        matches!(
            merged2.as_slice(),
            [Step::Answered(a), Step::Called(c)]
                if a.number == 1 && c.number == 2 && c.settled == Settled::Result(json!(7))
        ),
        "expected step 1 now() and step 2 settled with 7: {merged2:#?}"
    );

    // Case C (cut arm): caught timed-out child made `now()` (step 2) before timing out. Editing
    // child.js to `return 7` shifts the root's next agent call onto step 2, halting the initial
    // replay at step 2 before line 1 is read. Resume must still drop line 1 so the resumed run
    // does not fail replay on "a workflow whose body has ended".
    let h3 = Harness::new();
    let dir3 = h3.workflow(
        "unused-timeout-cut-arm",
        "let out\n\
         try {\n\
           out = await workflow({ path: 'child.js', timeout: '1m' })\n\
         } catch (e) {\n\
           out = e.cause\n\
         }\n\
         const b = await agent({ profile: 'b', prompt: 'p' })\n\
         return [out, b.report]",
    );
    std::fs::write(
        dir3.join("child.js"),
        module(
            "await now()\n\
             await agent({ profile: 'slow', prompt: 'p' })",
        ),
    )
    .unwrap();
    h3.start(Origin::Path(dir3.clone()));
    h3.fake.later(jiff::SignedDuration::from_mins(2));
    h3.advance();
    die(&h3, "L2");
    assert_eq!(h3.failed().1, Some(4));

    std::fs::write(dir3.join("child.js"), module("return 7")).unwrap();
    resumed(&h3);
    assert!(
        h3.lines().is_empty(),
        "cut-arm resume must drop stale timeout line for call 1: {:#?}",
        h3.lines()
    );
    drive(&h3, world);
    assert_eq!(h3.done(), json!([7, "L3 done"]));
    let paths3 = h3.state.workflow_run(&h3.id);
    let merged3 = store::steps(&paths3, &h3.record()).unwrap();
    assert!(
        matches!(
            merged3.as_slice(),
            [Step::Called(c), Step::Answered(a)]
                if c.number == 1 && c.settled == Settled::Result(json!(7)) && a.number == 2
        ),
        "expected step 1 settled with 7 and step 2 agent: {merged3:#?}"
    );
}

#[test]
fn the_shared_folder_and_its_files_survive_resume() {
    let h = Harness::new();
    let v1 = "const one = await shell({ command: 'printf kept-across-resume > \"$RIMZ_WORKFLOW_SHARED/sentinel\"; echo one' })\n\
              const two = await shell({ command: 'exit 7' })\n\
              return [one.stdout, two.stdout]";
    let v2 = "const one = await shell({ command: 'printf kept-across-resume > \"$RIMZ_WORKFLOW_SHARED/sentinel\"; echo one' })\n\
              const two = await shell({ command: 'cat \"$RIMZ_WORKFLOW_SHARED/sentinel\"' })\n\
              return [one.stdout, two.stdout]";
    let dir = h.workflow("shared-resume", v1);
    h.start(Origin::Path(dir.clone()));
    for _ in 0..8 {
        if h.record().ended.is_some() {
            break;
        }
        h.run_hosts();
    }
    assert_eq!(h.failed().1, Some(2));
    let sentinel = h.state.workflow_run(&h.id).shared().join("sentinel");
    assert_eq!(
        std::fs::read_to_string(&sentinel).unwrap(),
        "kept-across-resume"
    );

    std::fs::write(dir.join("workflow.js"), module(v2)).unwrap();
    resumed(&h);
    assert_eq!(
        std::fs::read_to_string(&sentinel).unwrap(),
        "kept-across-resume",
        "resume must keep the shared folder and its files"
    );
    assert_eq!(
        h.record().open.keys().copied().collect::<Vec<_>>(),
        [2],
        "step 1 must keep its answer and not re-run"
    );
    h.run_hosts();
    assert_eq!(h.done(), json!(["one\n", "kept-across-resume"]));
    assert_eq!(h.record().files, 2);
}

#[test]
fn sealed_run_with_logged_retired_agent_call_halts_and_resumes_after_edit() {
    let h = Harness::new();
    let old_body = "\
const one = await shell({ command: 'echo one' })
let two
try {
  two = await agent({ profile: 'a', agent: 'claude', prompt: 'v1' })
} catch (e) {
  return ['caught', e.reason]
}
const three = await agent({ profile: 'b', prompt: 'p' })
return [one.stdout, two.report, three.report]";
    let dir = h.workflow(
        "legacy",
        "const one = await shell({ command: 'echo one' })\n\
         const two = await agent({ profile: 'a', prompt: 'v1' })\n\
         const three = await agent({ profile: 'b', prompt: 'p' })\n\
         return [one.stdout, two.report, three.report]",
    );
    h.start(Origin::Path(dir.clone()));
    h.run_hosts();
    h.fake.end("L1", completed("two"));
    h.advance();

    // Simulate a pre-upgrade sealed run: sealed copy holds `agent: 'claude'`, step 2's logged
    // answer line holds that old call's digest, and step 3 has not settled yet (next pass replays).
    let old_obj = json!({ "profile": "a", "agent": "claude", "prompt": "v1" });
    let old_digest = crate::harness::block::digest(BlockName::Agent, &old_obj);
    let paths = h.state.workflow_run(&h.id);
    let rec = h.record();
    let sealed_entry = paths.files(rec.files).join("root/workflow/workflow.js");
    assert!(
        sealed_entry.exists(),
        "expected sealed entry at {}",
        sealed_entry.display()
    );
    std::fs::write(&sealed_entry, module(old_body)).unwrap();
    let log_path = paths.answers(rec.log.generation);
    let raw_log = std::fs::read_to_string(&log_path).unwrap();
    let rewritten = raw_log
        .lines()
        .map(|line| {
            let mut val: serde_json::Value = serde_json::from_str(line).unwrap();
            if val["number"] == json!(2) {
                val["digest"] = json!(old_digest);
            }
            serde_json::to_string(&val).unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&log_path, &rewritten).unwrap();
    h.edit_record(|record| {
        record.log.length = rewritten.len() as u64;
        record.covered = Some(1);
    });

    // Advancing the sealed run halts on step 2 (not caught!) naming `harness`, `model`, and
    // `rimz workflow resume`, without rewriting the logged answer lines.
    h.advance();
    let (reason, step, failure) = h.failed();
    assert_eq!(step, Some(2), "{reason}");
    assert_eq!(
        failure.as_ref().and_then(|f| f["cause"].as_str()),
        Some("replay"),
        "{failure:?}"
    );
    assert!(
        reason.contains("harness")
            && reason.contains("model")
            && reason.contains("rimz workflow resume"),
        "unexpected sealed-run halt reason: {reason}"
    );
    let logged_after_halt = store::answers(&paths, &h.record()).unwrap();
    assert_eq!(logged_after_halt[1].digest, old_digest);

    // Editing the workflow source to `harness: 'claude'` and resuming keeps step 1's answer
    // and runs edited step 2.
    let updated_body = old_body.replace("agent: 'claude'", "harness: 'claude'");
    std::fs::write(dir.join("workflow.js"), module(&updated_body)).unwrap();
    resumed(&h);
    assert!(
        h.fake.take_hosts().is_empty(),
        "step 1 shell keeps its logged answer across resume"
    );
    let live = h.fake.live();
    assert_eq!(live.len(), 1, "{live:?}");
    assert_eq!(live[0].object["harness"], json!("claude"));
    assert!(live[0].object.get("agent").is_none());
    drive(&h, world);
    assert_eq!(h.done(), json!(["one\n", "L3 done", "L4 done"]));
}

#[test]
fn sealed_fanout_with_open_retired_agent_call_halts_when_sibling_answers_first() {
    let h = Harness::new();
    let old_body = "\
const zero = await shell({ command: 'echo zero' })
const [a, b] = await Promise.all([
  agent({ profile: 'a', agent: 'claude', prompt: 'p1' }).catch(e => ['caught', e.reason]),
  agent({ profile: 'b', agent: 'claude', prompt: 'p2' }).catch(e => ['caught', e.reason]),
])
return [zero.stdout, a.report, b.report]";
    let dir = h.workflow(
        "legacy-fanout",
        "const zero = await shell({ command: 'echo zero' })\n\
         const [a, b] = await Promise.all([\n\
           agent({ profile: 'a', prompt: 'p1' }),\n\
           agent({ profile: 'b', prompt: 'p2' }),\n\
         ])\n\
         return [zero.stdout, a.report, b.report]",
    );
    h.start(Origin::Path(dir.clone()));
    h.run_hosts();
    assert_eq!(
        h.record().open.keys().copied().collect::<Vec<_>>(),
        [2, 3],
        "both fanout agent calls must be open after step 1 completes"
    );

    // Simulate a pre-upgrade sealed fanout: both open steps and the sealed script carry `agent`.
    let old_obj_2 = json!({ "profile": "a", "agent": "claude", "prompt": "p1" });
    let old_obj_3 = json!({ "profile": "b", "agent": "claude", "prompt": "p2" });
    let old_digest_2 = crate::harness::block::digest(BlockName::Agent, &old_obj_2);
    let old_digest_3 = crate::harness::block::digest(BlockName::Agent, &old_obj_3);
    let paths = h.state.workflow_run(&h.id);
    let rec = h.record();
    let sealed_entry = paths.files(rec.files).join("root/workflow/workflow.js");
    assert!(sealed_entry.exists(), "{}", sealed_entry.display());
    std::fs::write(&sealed_entry, module(old_body)).unwrap();
    h.edit_record(|record| {
        let step_2 = record.open.get_mut(&2).expect("open step 2");
        step_2.object = old_obj_2.clone();
        step_2.digest = old_digest_2.clone();
        let step_3 = record.open.get_mut(&3).expect("open step 3");
        step_3.object = old_obj_3.clone();
        step_3.digest = old_digest_3.clone();
    });

    // Sibling step 3 answers first while step 2 is still open. Replay must halt at open step 2
    // outside `.catch`, naming `harness`, `model`, and `rimz workflow resume`.
    h.fake.end("L2", completed("b-done"));
    h.advance();
    let (reason, step, failure) = h.failed();
    assert_eq!(step, Some(2), "{reason}");
    assert_eq!(
        failure.as_ref().and_then(|f| f["cause"].as_str()),
        Some("replay"),
        "{failure:?}"
    );
    assert!(
        reason.contains("harness")
            && reason.contains("model")
            && reason.contains("rimz workflow resume"),
        "unexpected open-step halt reason: {reason}"
    );

    // Editing the workflow source to `harness: 'claude'` and resuming keeps step 1's shell answer
    // and runs both fanout seats cleanly.
    let updated_body = old_body.replace("agent: 'claude'", "harness: 'claude'");
    std::fs::write(dir.join("workflow.js"), module(&updated_body)).unwrap();
    resumed(&h);
    assert!(
        h.fake.take_hosts().is_empty(),
        "step 1 shell keeps its logged answer across resume"
    );
    let live = h.fake.live();
    assert_eq!(live.len(), 2, "{live:?}");
    for launched in &live {
        assert_eq!(launched.object["harness"], json!("claude"));
        assert!(launched.object.get("agent").is_none());
    }
    drive(&h, world);
    assert_eq!(h.done(), json!(["zero\n", "L3 done", "L4 done"]));
}

#[test]
fn machine_booked_task_starter_seals_machine_at_create_and_keeps_it_on_resume() {
    use crate::agents::WorkflowTier;
    use crate::store::workflow_run::{Sealed, Starter};

    let h = Harness::new();
    let home_dir = h.workflow("home-deploy", "throw new Error('from-home-once')");
    let repo_dir = h.workflow("repo-deploy", "return 'from-repo'");
    h.fake.install("deploy", &home_dir);
    h.fake.install_repo("deploy", &repo_dir);

    let mut input = h.input(Origin::Name("deploy".to_owned()));
    input.starter = Starter::Task {
        task: "nightly".to_owned(),
        fire: crate::ids::FireId::new(&crate::ids::TaskId::new()),
        evidence: None,
        facts: serde_json::Value::Null,
        manual: false,
        booked_by: Vec::new(),
        booked_tier: Some(WorkflowTier::Machine),
        on: None,
    };
    h.start_with(input);
    let (reason, _, _) = h.failed();
    assert!(reason.contains("from-home-once"), "{reason}");

    let read_sealed = || -> Sealed {
        let rec = h.record();
        let bytes = std::fs::read(
            h.state
                .workflow_run(&h.id)
                .files(rec.files)
                .join("root")
                .join("read.json"),
        )
        .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    };
    assert_eq!(read_sealed().tier, Some(WorkflowTier::Machine));

    std::fs::write(
        home_dir.join("workflow.js"),
        module("return 'from-home-resumed'"),
    )
    .unwrap();
    resumed(&h);
    assert_eq!(h.done(), json!("from-home-resumed"));
    assert_eq!(read_sealed().tier, Some(WorkflowTier::Machine));
}

#[test]
fn released_machine_booked_run_keeps_machine_lookup_on_resume() {
    use crate::agents::WorkflowTier;
    use crate::store::workflow_run::{Sealed, Starter};

    let h = Harness::new();
    let home_dir = h.workflow(
        "home-deploy",
        "await agent({ profile: 'a', prompt: 'p' })\nreturn 'from-home-initial'",
    );
    let repo_dir = h.workflow("repo-deploy", "return 'from-repo'");
    h.fake.install("deploy", &home_dir);
    h.fake.install_repo("deploy", &repo_dir);

    let mut input = h.input(Origin::Name("deploy".to_owned()));
    input.starter = Starter::Task {
        task: "nightly".to_owned(),
        fire: crate::ids::FireId::new(&crate::ids::TaskId::new()),
        evidence: None,
        facts: serde_json::Value::Null,
        manual: false,
        booked_by: Vec::new(),
        booked_tier: Some(WorkflowTier::Machine),
        on: None,
    };
    h.start_with(input);
    assert!(h.record().ended.is_none());
    assert_eq!(h.record().booked_tier, Some(WorkflowTier::Machine));

    let guard = WorkspaceLock::acquire(&h.state.workspace_lock).unwrap();
    assert!(release(&h.state, &h.id, &guard).unwrap());
    drop(guard);
    assert_eq!(h.record().starter, Starter::Hand);
    assert_eq!(h.record().booked_tier, Some(WorkflowTier::Machine));

    caught(|| cancel(&h.state, &h.room, &h.id)).unwrap();
    assert_eq!(h.record().state(), "canceled");

    std::fs::write(
        home_dir.join("workflow.js"),
        module("return 'from-home-resumed'"),
    )
    .unwrap();
    resumed(&h);
    assert_eq!(h.done(), json!("from-home-resumed"));

    let rec = h.record();
    assert_eq!(rec.booked_tier, Some(WorkflowTier::Machine));
    let bytes = std::fs::read(
        h.state
            .workflow_run(&h.id)
            .files(rec.files)
            .join("root")
            .join("read.json"),
    )
    .unwrap();
    let sealed: Sealed = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(sealed.tier, Some(WorkflowTier::Machine));
}
