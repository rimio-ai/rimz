use std::fs;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::harness::block::digest;

const META: &str = "export const meta = { name: 'try', description: 'A script under test' }\n";

fn script(body: &str) -> String {
    format!("{META}export default async function () {{{body}\n}}")
}

fn pass<'a>(text: &'a str, log: &'a Log) -> Pass<'a> {
    Pass {
        name: "workflow.js",
        text,
        args: None,
        log,
        caps: Caps::PASS,
        dir: None,
        reader: None,
        covered: None,
        steps: None,
        open: None,
    }
}

/// Replay `body` over hand-written answers.
#[track_caller]
fn answered(body: &str, answers: Vec<Outcome>) -> Replay {
    let text = script(body);
    let log = Log::Answers(answers);
    replay(&pass(&text, &log)).unwrap_or_else(|error| panic!("{error}"))
}

#[track_caller]
fn ran(body: &str) -> End {
    answered(body, Vec::new()).end
}

fn result(value: Value) -> Outcome {
    Outcome::Result(value)
}

fn exit(code: i32) -> Outcome {
    Outcome::Failure(Failure {
        code: Some(code),
        stdout: Some("red\n".to_owned()),
        output: Some("/tmp/gate.log".to_owned()),
        ..pass_failure(Cause::Exit, format!("the command exited {code}"), None)
    })
}

/// The log a run of `body` over `answers` would have recorded, in call order.
#[track_caller]
fn recorded(body: &str, answers: Vec<Outcome>) -> Vec<Line> {
    let replay = answered(body, answers.clone());
    replay
        .calls
        .iter()
        .zip(answers)
        .map(|(call, outcome)| Line {
            number: call.number,
            block: call.block,
            digest: call.digest.clone(),
            outcome,
        })
        .collect()
}

#[track_caller]
fn first(body: &str, log: Vec<Line>, open_at_end: &[u64]) -> Option<u64> {
    let text = script(body);
    let log = Log::Recorded(log);
    let replayed = replay(&pass(&text, &log)).unwrap_or_else(|error| panic!("{error}"));
    first_to_run(&replayed, &log, open_at_end)
}

#[track_caller]
fn refused(text: &str) -> String {
    let log = Log::Answers(Vec::new());
    match replay(&pass(text, &log)) {
        Ok(replay) => panic!("loaded, and ended {:?}", replay.end),
        Err(reason) => reason,
    }
}

fn returned(value: Value) -> End {
    End::Returned(value)
}

#[test]
fn weak_references_do_not_exist() {
    assert_eq!(
        ran("return [typeof WeakRef, typeof FinalizationRegistry]"),
        returned(json!(["undefined", "undefined"]))
    );
}

#[test]
fn weak_collections_do_not_exist() {
    assert_eq!(
        ran("return [typeof WeakMap, typeof WeakSet, typeof Map, typeof Set]"),
        returned(json!(["undefined", "undefined", "function", "function"]))
    );
}

#[test]
fn timers_do_not_exist() {
    assert_eq!(
        ran("return [typeof setTimeout, typeof setInterval, typeof setImmediate]"),
        returned(json!(["undefined", "undefined", "undefined"]))
    );
}

#[test]
fn no_host_module_reaches_the_file_system_network_or_process() {
    assert_eq!(
        ran(
            "return [typeof std, typeof os, typeof bjson, typeof require, typeof process, typeof fetch, typeof performance]"
        ),
        returned(json!([
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined"
        ]))
    );
}

#[test]
fn the_clock_throws() {
    let no_clock =
        "a workflow script has no clock: `await now()` gives the time, which the run's log keeps";
    assert_eq!(
        ran(
            "const tries = [() => Date.now(), () => new Date(), () => Date(), () => Date(0), \
             () => new (new Date(0).constructor)()]\n\
             return tries.map(clock => { try { clock(); return 'ran' } catch (error) { return error.message } })"
        ),
        returned(json!([no_clock, no_clock, no_clock, no_clock, no_clock]))
    );
}

#[test]
fn now_is_a_call_the_log_answers_and_takes_no_object() {
    let replay = answered(
        "const at = await now()\n\
         const tried = []\n\
         for (const call of [() => now({}), () => now(5)]) {\n\
           try { await call() } catch (failure) { tried.push([failure.block, failure.cause, failure.step, failure.reason]) }\n\
         }\n\
         return [at, tried]",
        vec![result(json!(1_764_268_800_000_u64))],
    );
    let refused = json!([
        "now",
        "invalid",
        null,
        "a `now` call takes no object: call `now()`"
    ]);
    assert_eq!(
        (replay.calls, replay.end),
        (
            vec![Call {
                number: 1,
                block: BlockName::Now,
                object: json!({}),
                digest: digest(BlockName::Now, &json!({})),
                parent: None,
                phase: None,
            }],
            returned(json!([1_764_268_800_000_u64, [refused, refused]]))
        )
    );
}

#[test]
fn ms_reads_the_duration_grammar_of_a_timeout_and_makes_no_call() {
    let replay = answered(
        "const thrown = text => { try { return ms(text) } catch (error) { return error.message } }\n\
         return [ms('90s'), ms('30m'), ms('2h'), ms('3d'), ms('0s'), thrown('366d'), thrown('')]",
        Vec::new(),
    );
    assert_eq!(
        (replay.calls, replay.end),
        (
            Vec::new(),
            returned(json!([
                90_000,
                1_800_000,
                7_200_000,
                259_200_000,
                0,
                "`ms`: duration `366d` is longer than the 365d maximum",
                "`ms`: duration is empty",
            ]))
        )
    );
}

#[test]
fn reads_decides_a_condition_on_the_watchs_three_valued_walk_and_makes_no_call() {
    let replay = answered(
        "const read = { ci: 'passed', pr: null }\n\
         const thrown = (when, readings) => { try { return reads(when, readings) } catch (error) { return error.message } }\n\
         return [reads('ci=passed', read), reads('pr=open || ci=passed', read),\n\
           reads('pr=open && ci=failed', read), reads('!pr=open', read), reads('pr=open', {}),\n\
           reads('pr=merged,closed || (pr=open && ci=failed)', { pr: 'closed' }),\n\
           thrown('pr=', read), thrown('pr=open', { pr: 1 })]",
        Vec::new(),
    );
    assert_eq!(
        (replay.calls, replay.end),
        (
            Vec::new(),
            returned(json!([
                true,
                true,
                false,
                null,
                null,
                true,
                "`reads`: clause 1, position 4: empty term; use key=value",
                "`reads`: the readings are not an object of strings and nulls: invalid type: integer `1`, expected a string",
            ]))
        )
    );
}

#[test]
fn phase_and_log_make_no_call_and_each_call_carries_its_phase() {
    let text = script(
        "const said = log('starting')\n\
         phase('Gate')\n\
         const gate = await shell({ command: 'gate' })\n\
         phase('Gate')\n\
         phase('Fix')\n\
         log(`the gate exited ${gate.code}`)\n\
         await shell({ command: 'fix' })\n\
         return [said, phase('Done')]",
    );
    let log = Log::Answers(vec![result(json!({"code": 3})), result(json!({"code": 0}))]);
    // The marks a pass made before the last line are those an earlier pass over one line made.
    let replay = replay(&Pass {
        covered: Some(1),
        ..pass(&text, &log)
    })
    .unwrap();
    let titles: Vec<_> = replay
        .marks
        .iter()
        .filter_map(|mark| match &mark.progress {
            Progress::Phase(title) => Some(title.as_ptr()),
            Progress::Log(_) => None,
        })
        .collect();
    // A call shares its title with the phase's mark, whose charge covers it, and copies nothing.
    assert_eq!(
        replay
            .calls
            .iter()
            .map(|call| call.phase.as_deref().map(str::as_ptr))
            .collect::<Vec<_>>(),
        vec![Some(titles[0]), Some(titles[1])]
    );
    let call = |number, command: &str, phase: &str| {
        (
            number,
            digest(BlockName::Shell, &json!({ "command": command })),
            Some(phase.into()),
        )
    };
    let mark = |after, replayed, progress| Mark {
        after,
        replayed,
        progress,
    };
    let phase = |title: &str| Progress::Phase(title.into());
    let log = |line: &str| Progress::Log(line.to_owned());
    assert_eq!(
        (
            replay
                .calls
                .into_iter()
                .map(|call| (call.number, call.digest, call.phase))
                .collect::<Vec<_>>(),
            replay.marks,
            replay.end
        ),
        (
            vec![call(1, "gate", "Gate"), call(2, "fix", "Fix")],
            vec![
                mark(0, true, log("starting")),
                mark(0, true, phase("Gate")),
                mark(1, true, phase("Fix")),
                mark(1, true, log("the gate exited 3")),
                mark(2, false, phase("Done")),
            ],
            returned(json!([null, null]))
        )
    );
}

#[test]
fn a_renamed_phase_keeps_the_logs_answers() {
    let body = "phase('Gate')\nawait shell({ command: 'a' })\nphase('Fix')\nreturn await shell({ command: 'b' })";
    let text = script(&body.replace("'Fix'", "'Repair'"));
    let log = Log::Recorded(recorded(body, vec![result(json!(1)), result(json!(2))]));
    let replay = replay(&pass(&text, &log)).unwrap();
    assert_eq!((replay.used, replay.end), (2, returned(json!(2))));
}

/// Lines arrive in the order calls settle, so a mark is told new by the lines handed back before
/// it, not by the calls made before it.
#[test]
fn a_mark_is_replayed_when_the_runs_last_pass_covered_the_lines_before_it() {
    let body = "const a = shell({ command: 'a' })\n\
                await shell({ command: 'b' })\n\
                log('b settled')\n\
                await a\n\
                log('a settled')";
    let marks = |lines: Vec<Line>, covered| {
        let text = script(body);
        let log = Log::Recorded(lines);
        replay(&Pass {
            covered,
            ..pass(&text, &log)
        })
        .unwrap()
        .marks
    };
    let settled = |line: &str, replayed| Mark {
        after: 2,
        replayed,
        progress: Progress::Log(line.to_owned()),
    };
    let both = || {
        vec![
            line(2, "b", result(json!(2))),
            line(1, "a", result(json!(1))),
        ]
    };
    assert_eq!(
        [
            marks(vec![line(2, "b", result(json!(2)))], None),
            marks(vec![line(2, "b", result(json!(2)))], Some(0)),
            marks(both(), Some(1)),
            // Two lines arrived since a pass over none: neither mark was made before.
            marks(both(), Some(0)),
            marks(both(), Some(2)),
        ],
        [
            vec![settled("b settled", false)],
            vec![settled("b settled", false)],
            vec![settled("b settled", true), settled("a settled", false)],
            vec![settled("b settled", false), settled("a settled", false)],
            vec![settled("b settled", true), settled("a settled", true)],
        ]
    );
}

#[test]
fn phase_and_log_take_text() {
    let replay = answered(
        "const thrown = mark => { try { mark() } catch (error) { return error.message } }\n\
         return [thrown(() => phase()), thrown(() => phase(3)), thrown(() => log({ line: 'a' }))]",
        Vec::new(),
    );
    assert_eq!(
        (replay.marks, replay.end),
        (
            Vec::new(),
            returned(json!([
                "`phase` takes its title as text",
                "`phase` takes its title as text",
                "`log` takes its line as text",
            ]))
        )
    );
}

/// A PR's cases as a script hands them to `cases`: a queued PR waits, and a green one counts once
/// it has stayed green half an hour.
const PR_CASES: &str = "const PR = [\n\
  { outcome: 'merged', when: 'pr=merged' },\n\
  { when: 'pr.queue=queued' },\n\
  { outcome: 'red', when: 'ci=failed' },\n\
  { outcome: 'green', when: 'ci=passed', for: '30m' },\n\
]\n";

/// What `cases` over `PR_CASES` watches: an outcome case while no waiting case before it reads
/// true.
const PR_ANY: &str =
    "(pr=merged) || ((ci=failed) && !(pr.queue=queued)) || ((ci=passed) && !(pr.queue=queued))";

/// What the hold of the green case watches: green no longer the first case that reads true.
const PR_NOT_GREEN: &str = "!((ci=passed) && !((pr=merged) || (pr.queue=queued) || (ci=failed)))";

fn readings(pr: &str, queue: &str, ci: &str) -> Outcome {
    result(json!({ "readings": { "ci": ci, "pr": pr, "pr.queue": queue } }))
}

fn timed_out() -> Outcome {
    Outcome::Failure(pass_failure(
        Cause::Timeout,
        "the watch ran out its timeout".to_owned(),
        None,
    ))
}

/// The objects of the calls a replay made, and how it ended.
fn objects(replay: Replay) -> (Vec<Value>, End) {
    let objects = replay.calls.into_iter().map(|call| call.object).collect();
    (objects, replay.end)
}

#[test]
fn cases_watches_each_outcome_case_behind_the_waiting_cases_before_it() {
    let replay = answered(
        &format!("{PR_CASES}return await cases(PR, {{ label: 'the PR', cwd: '/work' }})"),
        vec![result(
            json!({ "readings": { "ci": "failed", "pr": null, "pr.queue": "none" } }),
        )],
    );
    assert_eq!(
        objects(replay),
        (
            vec![json!({ "when": PR_ANY, "label": "the PR", "cwd": "/work" })],
            returned(json!({
                "outcome": "red",
                "readings": { "ci": "failed", "pr": null, "pr.queue": "none" }
            }))
        )
    );
    let queued = answered(
        &format!(
            "{PR_CASES}try {{ return await cases(PR) }} catch (error) {{ return error.message }}"
        ),
        vec![readings("open", "queued", "failed")],
    );
    assert_eq!(
        queued.end,
        returned(json!(
            "`cases`: the watch fired on readings no outcome case reads true on"
        ))
    );
}

/// A held case counts only when its hold ran out and the look after it still has it win: a PR
/// merged mid-hold breaks the hold though it still reads green, and a case that wins the look
/// after a kept hold counts in its place.
#[test]
fn cases_counts_a_held_case_once_it_held_and_still_wins() {
    let walk = |answers: Vec<Outcome>| {
        objects(answered(
            &format!("{PR_CASES}return (await cases(PR)).outcome"),
            answers,
        ))
    };
    let any = json!({ "when": PR_ANY });
    let hold = json!({ "when": PR_NOT_GREEN, "timeout": "30m" });
    let green = || readings("open", "none", "passed");
    assert_eq!(
        walk(vec![green(), timed_out(), green()]),
        (
            vec![any.clone(), hold.clone(), any.clone()],
            returned(json!("green"))
        )
    );
    assert_eq!(
        walk(vec![
            green(),
            readings("merged", "none", "passed"),
            readings("merged", "none", "passed")
        ]),
        (
            vec![any.clone(), hold.clone(), any.clone()],
            returned(json!("merged"))
        )
    );
    assert_eq!(
        walk(vec![
            green(),
            timed_out(),
            readings("open", "none", "failed")
        ]),
        (
            vec![any.clone(), hold.clone(), any.clone()],
            returned(json!("red"))
        )
    );
    assert_eq!(
        walk(vec![
            green(),
            readings("open", "none", "failed"),
            readings("open", "none", "failed")
        ]),
        (vec![any.clone(), hold, any], returned(json!("red")))
    );
}

/// `timeout` is one deadline for the whole call: each watch gets the time left, read with a `now`
/// call before it and rounded up to the second, and a hold longer than the time left watches that
/// long and fails the call with the watch's timeout. A script that replaces the globals and
/// methods `cases` uses changes none of this.
#[test]
fn cases_gives_each_watch_the_time_left_before_its_deadline() {
    let body = format!(
        "{PR_CASES}globalThis.watch = globalThis.now = globalThis.ms = globalThis.reads = () => {{ throw new Error('replaced') }}\n\
         Math.ceil = () => 0\n\
         try {{ return (await cases(PR, {{ timeout: '1h' }})).outcome }} catch (failure) {{ return [failure.cause, failure.step] }}"
    );
    let at = 1_764_268_800_000_u64;
    let walk = |answers: Vec<Outcome>| objects(answered(&body, answers));
    let green = || readings("open", "none", "passed");
    let any = |timeout: &str| json!({ "when": PR_ANY, "timeout": timeout });
    let hold = |timeout: &str| json!({ "when": PR_NOT_GREEN, "timeout": timeout });
    assert_eq!(
        walk(vec![
            result(json!(at)),
            green(),
            result(json!(at + 1_000_500)),
            timed_out(),
            result(json!(at + 2_800_250)),
            green(),
        ]),
        (
            vec![
                json!({}),
                any("3600s"),
                json!({}),
                hold("30m"),
                json!({}),
                any("800s")
            ],
            returned(json!("green"))
        )
    );
    assert_eq!(
        walk(vec![
            result(json!(at)),
            green(),
            result(json!(at + 3_000_000)),
            timed_out(),
        ]),
        (
            vec![json!({}), any("3600s"), json!({}), hold("600s")],
            returned(json!(["timeout", 4]))
        )
    );
}

#[test]
fn cases_refuses_a_list_it_cannot_decide_before_any_call() {
    let tries = [
        ("[]", "`cases`: takes a list of one or more cases"),
        ("'ci=failed'", "`cases`: takes a list of one or more cases"),
        (
            "[{ when: 'ci=pending' }]",
            "`cases`: no case has an `outcome`, so none can win",
        ),
        (
            "[{ when: 'ci=pending', for: '5m' }, { outcome: 'red', when: 'ci=failed' }]",
            "`cases`: case 1 has `for` but no `outcome`: a waiting case has nothing to hold",
        ),
        (
            "[{ outcome: 'red', when: 'ci=failed', fro: '5m' }]",
            "`cases`: case 1 takes `when`, `outcome`, and `for`, not `fro`",
        ),
        (
            "[{ outcome: 'red', when: 'ci=failed' }, { outcome: 'green' }]",
            "`cases`: case 2 has no `when` condition",
        ),
        ("[null]", "`cases`: case 1 has no `when` condition"),
        (
            "[{ outcome: 'red', when: 'ci=' }]",
            "`cases`: case 1 `when`: clause 1, position 4: empty term; use key=value",
        ),
        (
            "[{ outcome: 'red', when: 'ci=failed', for: '366d' }]",
            "`cases`: case 1 `for`: duration `366d` is longer than the 365d maximum",
        ),
        (
            "[{ outcome: 'red', when: 'ci=failed', for: 5 }]",
            "`cases`: case 1 `for`: a duration is text, such as `30m`",
        ),
        (
            "[{ outcome: 'red', when: 'ci=failed' }], { timout: '3d' }",
            "`cases`: the options take `label`, `cwd`, and `timeout`, not `timout`",
        ),
        (
            "[{ outcome: 'red', when: 'ci=failed' }], Object.create({ timout: '3d' })",
            "`cases`: the options take `label`, `cwd`, and `timeout`, not `timout`",
        ),
        (
            "[{ outcome: 'red', when: 'ci=failed' }], { timeout: '' }",
            "`cases`: `timeout`: duration is empty",
        ),
    ];
    let body = tries
        .iter()
        .map(|(arguments, _)| {
            format!("async () => {{ try {{ await cases({arguments}) }} catch (error) {{ return error.message }} }}")
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let replay = answered(
        &format!(
            "Array.isArray = () => true; String.prototype.slice = () => ''\n\
             const tries = [{body}]\n\
             const messages = []\n\
             for (const one of tries) messages.push(await one())\n\
             return messages"
        ),
        Vec::new(),
    );
    let messages: Vec<&str> = tries.iter().map(|(_, message)| *message).collect();
    assert_eq!(
        (replay.calls, replay.end),
        (Vec::new(), returned(json!(messages)))
    );
}

#[test]
fn poll_returns_once_until_holds_and_sleeps_every_between_misses() {
    let body = "const opts = {\n\
                  until: r => r.status === 'ready',\n\
                  every: '5m',\n\
                }\n\
                return await poll(async () => {\n\
                  const out = await shell({ command: 'probe' })\n\
                  opts.every = '99d'\n\
                  opts.until = () => false\n\
                  return out\n\
                }, opts)";
    let pending = || result(json!({ "status": "pending" }));
    let ready = || result(json!({ "status": "ready", "sha": "abc" }));
    let slept = || result(json!(null));

    // Succeeds on the first probe: no `sleep`, no `now`.
    let immediate = answered(body, vec![ready()]);
    assert_eq!(
        (
            immediate
                .calls
                .iter()
                .map(|c| (c.block, c.object.clone()))
                .collect::<Vec<_>>(),
            immediate.end,
        ),
        (
            vec![(BlockName::Shell, json!({ "command": "probe" }))],
            returned(json!({ "status": "ready", "sha": "abc" })),
        )
    );

    // Succeeds after three misses: sleeps `every` between probes, never calls `now`, and ignores
    // mutations to `options` made after the call starts.
    let after_retries = answered(
        body,
        vec![
            pending(),
            slept(),
            pending(),
            slept(),
            pending(),
            slept(),
            ready(),
        ],
    );
    let probe = (BlockName::Shell, json!({ "command": "probe" }));
    let wait = (BlockName::Sleep, json!({ "for": "5m" }));
    assert_eq!(
        (
            after_retries
                .calls
                .iter()
                .map(|c| (c.block, c.object.clone()))
                .collect::<Vec<_>>(),
            after_retries.end,
        ),
        (
            vec![
                probe.clone(),
                wait.clone(),
                probe.clone(),
                wait.clone(),
                probe.clone(),
                wait,
                probe,
            ],
            returned(json!({ "status": "ready", "sha": "abc" })),
        )
    );

    // Also reachable from an imported helper file in a directory workflow.
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("helper.js"),
        "export const waitReady = () => poll(\n\
           () => shell({ command: 'helper-probe' }),\n\
           { until: r => r.ok, every: '1m' },\n\
         )\n",
    )
    .unwrap();
    let text = format!(
        "{META}import {{ waitReady }} from './helper.js'\n\
         export default async function () {{ return await waitReady() }}\n"
    );
    let log = Log::Answers(vec![
        result(json!({ "ok": false })),
        slept(),
        result(json!({ "ok": true })),
    ]);
    let from_helper = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&text, &log)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        (
            from_helper
                .calls
                .iter()
                .map(|c| (c.block, c.object.clone()))
                .collect::<Vec<_>>(),
            from_helper.end,
        ),
        (
            vec![
                (BlockName::Shell, json!({ "command": "helper-probe" })),
                (BlockName::Sleep, json!({ "for": "1m" })),
                (BlockName::Shell, json!({ "command": "helper-probe" })),
            ],
            returned(json!({ "ok": true })),
        )
    );
}

/// With `timeout`, the first `now` sets one deadline for the whole call, each miss reads `now`
/// and cuts the last sleep to what is left (rounded up to whole seconds), and running out throws
/// a `Failure` with cause `timeout` that `onCause('timeout', ...)` catches. Replacing globals and
/// built-in methods changes none of this.
#[test]
fn poll_cuts_the_last_sleep_to_its_deadline_and_fails_timeout_caught_by_on_cause() {
    let tamper = "globalThis.now = globalThis.sleep = globalThis.ms = () => { throw new Error('replaced') }\n\
                  Math.ceil = () => 0\n\
                  Object.keys = () => []\n\
                  Object.assign = () => ({})\n\
                  Array.isArray = () => true\n\
                  String.prototype.slice = () => ''\n\
                  Object.prototype.hasOwnProperty = () => false\n";
    let body = format!(
        "{tamper}\
         return await poll(\n\
           () => shell({{ command: 'probe' }}),\n\
           {{ until: r => r.ready, every: '5m', timeout: '12m' }},\n\
         ).catch(onCause('exit', () => 'wrong-cause'))\n\
          .catch(onCause('timeout', f => ({{\n\
            caught: true,\n\
            block: f.block,\n\
            cause: f.cause,\n\
            reason: f.reason,\n\
            step: f.step,\n\
            keys: Reflect.ownKeys(f).filter(k => Object.getOwnPropertyDescriptor(f, k).enumerable).sort(),\n\
            isError: f instanceof Error,\n\
          }})))"
    );
    let at = 1_764_268_800_000_u64;
    let miss = || result(json!({ "ready": false }));
    let hit = || result(json!({ "ready": true }));
    let slept = || result(json!(null));
    let probe = || (BlockName::Shell, json!({ "command": "probe" }));
    let now_call = || (BlockName::Now, json!({}));
    let sleep_call = |d: &str| (BlockName::Sleep, json!({ "for": d }));

    // Last sleep is cut to remaining time rounded up (`109_750ms` -> `110s`), and the probe
    // landing at the deadline succeeds.
    let won_at_deadline = answered(
        &body,
        vec![
            result(json!(at)),
            miss(),
            result(json!(at + 10_000)),
            slept(),
            miss(),
            result(json!(at + 310_000)),
            slept(),
            miss(),
            result(json!(at + 610_250)),
            slept(),
            hit(),
        ],
    );
    assert_eq!(
        (
            won_at_deadline
                .calls
                .iter()
                .map(|c| (c.block, c.object.clone()))
                .collect::<Vec<_>>(),
            won_at_deadline.end,
        ),
        (
            vec![
                now_call(),
                probe(),
                now_call(),
                sleep_call("5m"),
                probe(),
                now_call(),
                sleep_call("5m"),
                probe(),
                now_call(),
                sleep_call("110s"),
                probe(),
            ],
            returned(json!({ "ready": true })),
        )
    );

    // Miss at the deadline runs out of time and throws a `timeout` failure caught by `onCause`,
    // carrying `block: null`, `step: 1` (the first `now`), and only `Failure`'s fields.
    let timed_out = answered(
        &body,
        vec![
            result(json!(at)),
            miss(),
            result(json!(at + 10_000)),
            slept(),
            miss(),
            result(json!(at + 310_000)),
            slept(),
            miss(),
            result(json!(at + 610_250)),
            slept(),
            miss(),
            result(json!(at + 720_250)),
        ],
    );
    assert_eq!(
        (
            timed_out
                .calls
                .iter()
                .map(|c| (c.block, c.object.clone()))
                .collect::<Vec<_>>(),
            timed_out.end,
        ),
        (
            vec![
                now_call(),
                probe(),
                now_call(),
                sleep_call("5m"),
                probe(),
                now_call(),
                sleep_call("5m"),
                probe(),
                now_call(),
                sleep_call("110s"),
                probe(),
                now_call(),
            ],
            returned(json!({
                "caught": true,
                "block": null,
                "cause": "timeout",
                "reason": "poll ran past its timeout of 12m",
                "step": 1,
                "keys": ["block", "cause", "reason", "step"],
                "isError": true,
            })),
        )
    );

    // Exact-zero remaining time throws immediately without sleeping; remaining time equal to
    // `every` keeps `every`'s spelling.
    let boundary_body = "return await poll(\n\
                           () => shell({ command: 'probe' }),\n\
                           { until: r => r.ready, every: '5m', timeout: '10m' },\n\
                         )";
    let boundary = answered(
        boundary_body,
        vec![
            result(json!(at)),
            miss(),
            result(json!(at + 300_000)),
            slept(),
            miss(),
            result(json!(at + 600_000)),
        ],
    );
    assert_eq!(
        (
            boundary
                .calls
                .iter()
                .map(|c| (c.block, c.object.clone()))
                .collect::<Vec<_>>(),
            boundary.end,
        ),
        (
            vec![
                now_call(),
                probe(),
                now_call(),
                sleep_call("5m"),
                probe(),
                now_call(),
            ],
            End::Failed(pass_failure(
                Cause::Timeout,
                "poll ran past its timeout of 10m".to_owned(),
                Some(1),
            )),
        )
    );
}

#[test]
fn poll_refuses_bad_options_before_any_call() {
    let tries = [
        (
            "null, { until: () => true, every: '5m' }",
            "`poll`: takes a probe function",
        ),
        (
            "42, { until: () => true, every: '5m' }",
            "`poll`: takes a probe function",
        ),
        (
            "() => 1",
            "`poll`: takes an options object with `until` and `every`",
        ),
        (
            "() => 1, null",
            "`poll`: takes an options object with `until` and `every`",
        ),
        (
            "() => 1, []",
            "`poll`: takes an options object with `until` and `every`",
        ),
        (
            "() => 1, '5m'",
            "`poll`: takes an options object with `until` and `every`",
        ),
        (
            "() => 1, { until: () => true, every: '5m', wake: 'ci=passed' }",
            "`poll`: the options take `until`, `every`, and `timeout`, not `wake`",
        ),
        (
            "() => 1, { until: () => true, every: '5m', label: 'wait' }",
            "`poll`: the options take `until`, `every`, and `timeout`, not `label`",
        ),
        (
            "() => 1, { until: () => true, every: '5m', timout: '1h' }",
            "`poll`: the options take `until`, `every`, and `timeout`, not `timout`",
        ),
        (
            "() => 1, { every: '5m' }",
            "`poll`: `until` must be a function",
        ),
        (
            "() => 1, { until: true, every: '5m' }",
            "`poll`: `until` must be a function",
        ),
        (
            "() => 1, { until: () => true }",
            "`poll`: `every`: a duration is text, such as `30m`",
        ),
        (
            "() => 1, { until: () => true, every: 5 }",
            "`poll`: `every`: a duration is text, such as `30m`",
        ),
        (
            "() => 1, { until: () => true, every: '' }",
            "`poll`: `every`: duration is empty",
        ),
        (
            "() => 1, { until: () => true, every: 'soon' }",
            "`poll`: `every`: unknown duration unit `soon`; use s/m/h/d",
        ),
        (
            "() => 1, { until: () => true, every: '366d' }",
            "`poll`: `every`: duration `366d` is longer than the 365d maximum",
        ),
        (
            "() => 1, { until: () => true, every: '5m', timeout: 5 }",
            "`poll`: `timeout`: a duration is text, such as `30m`",
        ),
        (
            "() => 1, { until: () => true, every: '5m', timeout: null }",
            "`poll`: `timeout`: a duration is text, such as `30m`",
        ),
        (
            "() => 1, { until: () => true, every: '5m', timeout: '' }",
            "`poll`: `timeout`: duration is empty",
        ),
        (
            "() => 1, { until: () => true, every: '5m', timeout: '366d' }",
            "`poll`: `timeout`: duration `366d` is longer than the 365d maximum",
        ),
    ];
    let body = tries
        .iter()
        .map(|(arguments, _)| {
            format!("async () => {{ try {{ await poll({arguments}) }} catch (error) {{ return error.message }} }}")
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let replay = answered(
        &format!(
            "Array.isArray = () => true; String.prototype.slice = () => ''\n\
             Object.prototype.until = () => true\n\
             try {{\n\
               const tries = [{body}]\n\
               const messages = []\n\
               for (const one of tries) messages.push(await one())\n\
               return messages\n\
             }} finally {{\n\
               delete Object.prototype.until\n\
             }}"
        ),
        Vec::new(),
    );
    let messages: Vec<&str> = tries.iter().map(|(_, message)| *message).collect();
    assert_eq!(
        (replay.calls, replay.end),
        (Vec::new(), returned(json!(messages)))
    );
}

#[test]
fn poll_propagates_probe_failure_and_resume_reruns_whole_poll_from_first_now() {
    // A block failure from `probe` propagates untouched (and `onCause` catches it as that block's).
    let probe_fails = answered(
        "return await poll(\n\
           () => shell({ command: 'probe' }),\n\
           { until: r => r.ok, every: '5m' },\n\
         )",
        vec![result(json!({ "ok": false })), result(json!(null)), exit(2)],
    );
    assert_eq!(
        probe_fails.end,
        End::Failed(Failure {
            block: Some(BlockName::Shell),
            cause: Cause::Exit,
            reason: "the command exited 2".to_owned(),
            step: Some(3),
            code: Some(2),
            stdout: Some("red\n".to_owned()),
            output: Some("/tmp/gate.log".to_owned()),
            handle: None,
        })
    );

    // A plain throw from `probe` propagates untouched.
    let probe_throws = answered(
        "return await poll(\n\
           () => { throw new Error('probe broke') },\n\
           { until: () => true, every: '5m' },\n\
         )",
        Vec::new(),
    );
    assert!(
        matches!(&probe_throws.end, End::Threw(msg) if msg.starts_with("probe broke (workflow.js:")),
        "expected plain throw to propagate untouched, got: {:?}",
        probe_throws.end
    );

    // Uncaught `poll` timeout carries the step of `poll`'s first `now` (step 2, after step 1
    // `setup`), so `first_to_run` keeps step 1 and re-runs the whole `poll` with a fresh deadline.
    let body = "const setup = await shell({ command: 'setup' })\n\
                const polled = await poll(\n\
                  () => shell({ command: 'probe' }),\n\
                  { until: r => r.ready, every: '5m', timeout: '10m' },\n\
                )\n\
                return [setup, polled]";
    let at = 1_764_268_800_000_u64;
    let first_run_answers = vec![
        result(json!("done")),
        result(json!(at)),
        result(json!({ "ready": false })),
        result(json!(at + 600_000)),
    ];
    let log = recorded(body, first_run_answers);
    let failed = replay(&pass(&script(body), &Log::Recorded(log.clone()))).unwrap();
    assert_eq!(
        failed.end,
        End::Failed(pass_failure(
            Cause::Timeout,
            "poll ran past its timeout of 10m".to_owned(),
            Some(2),
        ))
    );
    let cut = first_to_run(&failed, &Log::Recorded(log.clone()), &[]);
    assert_eq!(cut, Some(2), "resume must cut at poll's first `now` step");

    // Replaying with only answers below `cut` keeps `setup` (step 1) and lets `poll` run afresh.
    let resumed_answers = vec![
        log[0].outcome.clone(),
        result(json!(at + 3_600_000)),
        result(json!({ "ready": true })),
    ];
    let resumed = answered(body, resumed_answers);
    assert_eq!(resumed.end, returned(json!(["done", { "ready": true }])));

    // Inside a nested `workflow` call, `poll`'s `now` and `sleep` calls carry that call's parent,
    // and its timeout's `step` still points at its first `now` call.
    let child = format!(
        "{META}export default async function () {{\n\
           return await poll(\n\
             () => shell({{ command: 'child-probe' }}),\n\
             {{ until: r => r.ready, every: '5m', timeout: '10m' }},\n\
           )\n\
         }}"
    );
    let nested_body = "await shell({ command: 'before' })\n\
                       return await workflow({ name: 'poller' })";
    let nested = called(
        nested_body,
        vec![
            line(1, "before", result(json!("ok"))),
            logged(3, BlockName::Now, json!({}), result(json!(at))),
            line(4, "child-probe", result(json!({ "ready": false }))),
            logged(5, BlockName::Now, json!({}), result(json!(at + 300_000))),
            logged(
                6,
                BlockName::Sleep,
                json!({ "for": "5m" }),
                result(json!(null)),
            ),
            line(7, "child-probe", result(json!({ "ready": false }))),
            logged(8, BlockName::Now, json!({}), result(json!(at + 600_000))),
        ],
        reading(&[("poller", "poller.js", &child)]),
    );
    assert_eq!(
        made(&nested),
        vec![
            (1, BlockName::Shell, None),
            (2, BlockName::Workflow, None),
            (3, BlockName::Now, Some(2)),
            (4, BlockName::Shell, Some(2)),
            (5, BlockName::Now, Some(2)),
            (6, BlockName::Sleep, Some(2)),
            (7, BlockName::Shell, Some(2)),
            (8, BlockName::Now, Some(2)),
        ]
    );
    assert_eq!(
        nested.end,
        End::Failed(pass_failure(
            Cause::Timeout,
            "poll ran past its timeout of 10m".to_owned(),
            Some(3),
        ))
    );
}

#[test]
fn a_date_from_a_value_works() {
    assert_eq!(
        ran(
            "const day = new Date(0)\nreturn [day.toISOString(), day instanceof Date, Date.UTC(1970, 0, 2)]"
        ),
        returned(json!(["1970-01-01T00:00:00.000Z", true, 86_400_000]))
    );
}

#[test]
fn the_time_zone_is_refused() {
    let zone = |sentence: &str| format!("a workflow script has no time zone: {sentence}");
    let text = zone("write a date as text with `toISOString` or `toUTCString`");
    let parts = zone("build a date from its parts with `new Date(Date.UTC(year, month, ...))`");
    let tries = [
        (
            "day.getHours()",
            zone("use `getUTCHours` in place of `getHours`"),
        ),
        ("day.getDay()", zone("use `getUTCDay` in place of `getDay`")),
        (
            "day.getFullYear()",
            zone("use `getUTCFullYear` in place of `getFullYear`"),
        ),
        (
            "day.setMinutes(5)",
            zone("use `setUTCMinutes` in place of `setMinutes`"),
        ),
        (
            "day.setDate(2)",
            zone("use `setUTCDate` in place of `setDate`"),
        ),
        (
            "day.getTimezoneOffset()",
            zone("every date is read in UTC, which has no offset"),
        ),
        ("day.toString()", text.clone()),
        ("day.toDateString()", text.clone()),
        ("day.toTimeString()", text.clone()),
        ("day.toLocaleString()", text.clone()),
        ("day.toLocaleDateString()", text.clone()),
        ("day.toLocaleTimeString()", text.clone()),
        ("String(day)", text.clone()),
        ("`${day}`", text.clone()),
        ("'at ' + day", text.clone()),
        ("new Date(2026, 0, 1)", parts.clone()),
        ("new Date(2026, 0)", parts.clone()),
        (
            "new Date('2026-01-01T00:00')",
            zone("give '2026-01-01T00:00' its zone, such as `Z` or `+02:00`"),
        ),
        (
            "Date.parse('2026-01-01T00:00')",
            zone("give '2026-01-01T00:00' its zone, such as `Z` or `+02:00`"),
        ),
        (
            "new Date('Jan 1 2026')",
            zone("give 'Jan 1 2026' its zone, such as `Z` or `+02:00`"),
        ),
        (
            "new Date({ valueOf: () => 0 })",
            "a date is built from milliseconds, a string with its zone, or another date".to_owned(),
        ),
    ];
    let body = tries
        .iter()
        .map(|(expression, _)| format!("() => {expression}"))
        .collect::<Vec<_>>()
        .join(", ");
    let expected: Vec<&str> = tries
        .iter()
        .map(|(_, sentence)| sentence.as_str())
        .collect();
    assert_eq!(
        ran(&format!(
            "const day = new Date(0)\n\
             return [{body}].map(zoned => {{ try {{ zoned(); return 'ran' }} catch (error) {{ return error.message }} }})"
        )),
        returned(json!(expected))
    );
}

#[test]
fn a_date_in_utc_works() {
    assert_eq!(
        ran("const day = new Date(Date.UTC(2026, 0, 1, 9))\n\
             const copy = new Date(day)\n\
             copy.setUTCHours(10)\n\
             copy.setTime(copy.getTime() + 1000)\n\
             return [day.getUTCHours(), day.getTime(), day.valueOf(), day.toISOString(), day.toJSON(), \
             day.toUTCString(), JSON.stringify({ day }), copy - day, copy > day, copy.getUTCSeconds(), \
             Date.parse('2026-01-01'), new Date('2026-01-01T00:00Z').getTime(), \
             Date.parse('2026-01-01T09:00:00+09:00'), new Date('Thu, 01 Jan 2026 00:00:00 GMT').getTime()]"),
        returned(json!([
            9,
            1_767_258_000_000_u64,
            1_767_258_000_000_u64,
            "2026-01-01T09:00:00.000Z",
            "2026-01-01T09:00:00.000Z",
            "Thu, 01 Jan 2026 09:00:00 GMT",
            "{\"day\":\"2026-01-01T09:00:00.000Z\"}",
            3_601_000,
            true,
            1,
            1_767_225_600_000_u64,
            1_767_225_600_000_u64,
            1_767_225_600_000_u64,
            1_767_225_600_000_u64,
        ]))
    );
}

#[test]
fn randomness_throws() {
    assert_eq!(
        ran("Math.random()"),
        End::Threw(
            "a workflow script has no randomness: take a seed from `args` (workflow.js:2)"
                .to_owned()
        )
    );
}

#[test]
fn the_time_cap_stops_an_endless_loop() {
    let text = script("await shell({ command: 'true' })\nwhile (true) {}");
    let log = Log::Answers(vec![result(
        json!({"code": 0, "stdout": "", "output": "/tmp/log"}),
    )]);
    let caps = Caps {
        time: Duration::from_millis(200),
        ..Caps::PASS
    };
    let replay = replay(&Pass {
        caps,
        ..pass(&text, &log)
    })
    .unwrap();
    assert_eq!(
        replay.end,
        End::Failed(pass_failure(
            Cause::Invalid,
            "the script ran past the 0.2s time cap of one pass".to_owned(),
            None
        ))
    );
}

#[test]
fn the_memory_cap_stops_an_allocating_loop() {
    let text = script("const kept = []\nwhile (true) kept.push('x'.repeat(4096) + kept.length)");
    let log = Log::Answers(Vec::new());
    let caps = Caps {
        memory: 16 << 20,
        ..Caps::PASS
    };
    let replay = replay(&Pass {
        caps,
        ..pass(&text, &log)
    })
    .unwrap();
    assert_eq!(
        replay.end,
        End::Failed(pass_failure(
            Cause::Invalid,
            "the script passed the 16 MiB memory cap of one pass".to_owned(),
            None
        ))
    );
}

#[test]
fn meta_is_read_without_running_the_body() {
    let loaded = load::load(&script("while (true) {}")).unwrap();
    assert_eq!(
        loaded,
        Meta {
            name: "try".to_owned(),
            description: "A script under test".to_owned(),
            args: None,
        }
    );
}

#[test]
fn meta_takes_comments_before_it_and_a_literal_of_any_quote() {
    let loaded = load::load(
        "// land: a header\n/* a block\n comment */\nexport const meta = {\n  name: \"land\",\n  'description': `Lands a PR\\u0021`, // why\n};\nexport default async function () { return 1 }\n",
    )
    .unwrap();
    assert_eq!(loaded.description, "Lands a PR!");
}

#[test]
fn a_missing_meta_is_refused_with_its_line() {
    assert_eq!(
        refused("// a header\n\nconst meta = { name: 'a', description: 'b' }\n"),
        "line 3: a workflow script starts with `export const meta = { name, description }`"
    );
}

#[test]
fn a_meta_that_is_not_a_literal_is_refused_with_its_line() {
    assert_eq!(
        refused("\nexport const meta = {\n  name: 'a',\n  description: describe() }\n"),
        "line 4: `meta` is a plain literal of strings, numbers, booleans, null, arrays, and objects, and `describe()` is not one"
    );
    assert_eq!(
        refused("export const meta = { name: 'a', description: `${x}` }\n"),
        "line 1: `meta` is a plain literal of strings, numbers, booleans, null, arrays, and objects, and `${x}`` is not one"
    );
    assert_eq!(
        refused("export const meta = { name: 'a' }\n"),
        "line 1: `meta`: missing field `description`"
    );
}

#[test]
fn meta_args_shape_is_checked_at_load_and_args_refusal_checks_absent_as_empty_object_and_null_as_null()
 {
    let valid = load::load(concat!(
        "export const meta = {\n",
        "  name: 'triage',\n",
        "  description: 'All optional args',\n",
        "  args: `{\n",
        "  // where notes live\n",
        "  notes_dir?: string,\n",
        "}`,\n",
        "}\n",
        "export default async function () { return 1 }\n",
    ))
    .expect("valid meta.args template literal loads");
    assert_eq!(
        valid.args.as_ref().map(|schema| schema.as_str()),
        Some("{\n  // where notes live\n  notes_dir?: string,\n}")
    );

    let json_schema_msg = "JSON Schema is no longer accepted; write a type string such as \
                           `{ verdict: 'pass' | 'fail' }`";
    let json_object_text_msg = "JSON Schema is no longer accepted; write a type string \
                                such as `{ verdict: 'pass' | 'fail' }` (text that parses \
                                as a JSON object reads as JSON Schema; use unquoted keys \
                                such as `{ kind: 'ping' }` for an object type of literals)";
    let shape_cases = [
        (
            "json schema object",
            "export const meta = { name: 'a', description: 'b', args: { type: 'object', additionalProperties: false } }\n\
             export default async function () {}\n",
            format!("line 1: `meta`: `args`: {json_schema_msg}"),
        ),
        (
            "second line json schema object",
            "\nexport const meta = { name: 'a', description: 'b', args: { properties: { x: { type: 'string' } } } }\n\
             export default async function () {}\n",
            format!("line 2: `meta`: `args`: {json_schema_msg}"),
        ),
        (
            "json object schema string",
            "export const meta = { name: 'a', description: 'b', args: '{\"type\":\"object\"}' }\n\
             export default async function () {}\n",
            format!("line 1: `meta`: `args`: {json_object_text_msg}"),
        ),
        (
            "bad type",
            "export const meta = { name: 'a', description: 'b', args: 'bogus' }\n\
             export default async function () {}\n",
            "line 1: `meta`: `args`: line 1, column 1: unknown type `bogus`".to_owned(),
        ),
        (
            "template substitution",
            "export const meta = { name: 'a', description: 'b', args: `${x}` }\n\
             export default async function () {}\n",
            "line 1: `meta` is a plain literal of strings, numbers, booleans, null, arrays, and objects, and `${x}`` is not one".to_owned(),
        ),
        (
            "null args schema",
            "export const meta = { name: 'a', description: 'b', args: null }\n\
             export default async function () {}\n",
            "line 1: `meta`: `args`: invalid type: null, expected a type string such as `{ verdict: 'pass' | 'fail' }`".to_owned(),
        ),
        (
            "number args schema",
            "export const meta = { name: 'a', description: 'b', args: 42 }\n\
             export default async function () {}\n",
            "line 1: `meta`: `args`: invalid type: integer `42`, expected a type string such as `{ verdict: 'pass' | 'fail' }`".to_owned(),
        ),
    ];
    let got_shape: Vec<_> = shape_cases
        .iter()
        .map(|(label, text, _)| {
            (
                *label,
                load::load(text).err(),
                loads("workflow.js", text, None).err(),
            )
        })
        .collect();
    let want_shape: Vec<_> = shape_cases
        .iter()
        .map(|(label, _, expected)| (*label, Some(expected.clone()), Some(expected.clone())))
        .collect();
    assert_eq!(got_shape, want_shape);

    let required = load::load(
        "export const meta = {\n\
           name: 'review',\n\
           description: 'Needs base',\n\
           args: '{ base: string, limit?: integer }',\n\
         }\n",
    )
    .unwrap();
    let open =
        load::load("export const meta = { name: 'open', description: 'Open', args: 'object' }\n")
            .unwrap();
    let scalar = load::load(
        "export const meta = { name: 'scalar', description: 'String', args: 'string' }\n",
    )
    .unwrap();
    let nullable_object = load::load(
        "export const meta = {\n\
           name: 'nullable',\n\
           description: 'Object or null',\n\
           args: '{ notes_dir?: string } | null',\n\
         }\n",
    )
    .unwrap();
    let nullable_enum = load::load(
        "export const meta = {\n\
           name: 'mode',\n\
           description: 'Nullable enum',\n\
           args: \"null | 'fast'\",\n\
         }\n",
    )
    .unwrap();
    let none = load::load("export const meta = { name: 'none', description: 'None' }\n").unwrap();

    let null = Value::Null;
    let valid_notes = json!({ "notes_dir": ".rimz/team" });
    let bogus = json!({ "bogus": 1 });
    let good_review = json!({ "base": "origin/main" });
    let extra_review = json!({ "base": "origin/main", "extra": true });
    let arbitrary = json!({ "anything": 1 });
    let hi = json!("hi");
    let fast = json!("fast");

    let check_cases: Vec<(&str, Option<String>, Option<&str>)> = vec![
        ("all-optional absent", valid.args_refusal(None), None),
        (
            "all-optional null",
            valid.args_refusal(Some(&null)),
            Some("the workflow's args do not fit its schema: `args` is not `object`"),
        ),
        (
            "all-optional valid",
            valid.args_refusal(Some(&valid_notes)),
            None,
        ),
        (
            "all-optional unknown",
            valid.args_refusal(Some(&bogus)),
            Some(
                "the workflow's args do not fit its schema: `args` has unknown key `bogus`; expected only `notes_dir`",
            ),
        ),
        (
            "required absent",
            required.args_refusal(None),
            Some("the workflow's args do not fit its schema: `args` lacks the required `base`"),
        ),
        (
            "required null",
            required.args_refusal(Some(&null)),
            Some("the workflow's args do not fit its schema: `args` is not `object`"),
        ),
        (
            "required valid",
            required.args_refusal(Some(&good_review)),
            None,
        ),
        (
            "required unknown",
            required.args_refusal(Some(&extra_review)),
            Some(
                "the workflow's args do not fit its schema: `args` has unknown key `extra`; expected one of `base`, `limit`",
            ),
        ),
        (
            "open object extra",
            open.args_refusal(Some(&arbitrary)),
            None,
        ),
        ("open object absent", open.args_refusal(None), None),
        (
            "scalar absent",
            scalar.args_refusal(None),
            Some("the workflow's args do not fit its schema: `args` is not `string`"),
        ),
        ("scalar valid", scalar.args_refusal(Some(&hi)), None),
        (
            "nullable object absent",
            nullable_object.args_refusal(None),
            None,
        ),
        (
            "nullable object null",
            nullable_object.args_refusal(Some(&null)),
            None,
        ),
        (
            "nullable object valid",
            nullable_object.args_refusal(Some(&valid_notes)),
            None,
        ),
        (
            "nullable enum null",
            nullable_enum.args_refusal(Some(&null)),
            None,
        ),
        (
            "nullable enum absent",
            nullable_enum.args_refusal(None),
            Some("the workflow's args do not fit its schema: `args` is not `null | 'fast'`"),
        ),
        (
            "nullable enum valid",
            nullable_enum.args_refusal(Some(&fast)),
            None,
        ),
        ("no schema absent", none.args_refusal(None), None),
        ("no schema arbitrary", none.args_refusal(Some(&hi)), None),
    ];
    let got_check: Vec<_> = check_cases
        .iter()
        .map(|(label, got, _)| (*label, got.as_deref()))
        .collect();
    let want_check: Vec<_> = check_cases
        .iter()
        .map(|(label, _, want)| (*label, *want))
        .collect();
    assert_eq!(got_check, want_check);
}

#[test]
fn an_error_carries_the_script_files_line() {
    assert_eq!(
        ran("\n\nthrow new Error('still red after three fixes')"),
        End::Threw("still red after three fixes (workflow.js:4)".to_owned())
    );
    assert_eq!(
        ran("const pr = null\nreturn pr.outcome"),
        End::Threw("TypeError: cannot read property 'outcome' of null (workflow.js:3)".to_owned())
    );
}

#[test]
fn args_and_files_reach_the_script() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("prompts")).unwrap();
    fs::write(dir.path().join("prompts/fix.md"), "Fix it.").unwrap();
    let text = script(
        "const read = path => { try { return file(path) } catch (error) { return error.message } }\n\
         return [args.base, read('./prompts/fix.md'), read('../outside.md'), read('/etc/hostname')]",
    );
    let log = Log::Answers(Vec::new());
    let args = json!({"base": "origin/main"});
    let replay = replay(&Pass {
        args: Some(&args),
        dir: Some(dir.path()),
        ..pass(&text, &log)
    })
    .unwrap();
    let leaves = |path: &str| {
        format!(
            "`file('{path}')` leaves the workflow's directory: name a file inside it, such as `prompts/fix.md`"
        )
    };
    assert_eq!(
        replay.end,
        returned(json!([
            "origin/main",
            "Fix it.",
            leaves("../outside.md"),
            leaves("/etc/hostname")
        ]))
    );
    assert_eq!(
        ran("try { file('prompts/fix.md') } catch (error) { return error.message }"),
        returned(json!(
            "a workflow that is one file has no directory for `file` to read"
        ))
    );
}

const LANES: &str = "const lanes = await pipeline(['a', 'b', 'c'],\n\
    lane => agent({ profile: 'opus', stay: false, prompt: 'build ' + lane }),\n\
    (built, lane) => shell({ command: 'check ' + lane }))\n\
    return lanes";

#[test]
fn a_second_replay_makes_the_same_calls_with_the_same_numbers() {
    let answers = vec![
        result(json!({"report": "a", "handle": "opus"})),
        result(json!({"report": "b", "handle": "opus-2"})),
        result(json!({"report": "c", "handle": "opus-3"})),
        result(json!({"code": 0, "stdout": "a ok", "output": "/tmp/a"})),
    ];
    let one = answered(LANES, answers.clone());
    let two = answered(LANES, answers);
    assert_eq!(one.calls, two.calls);
    let made: Vec<(u64, &str, &str)> = one
        .calls
        .iter()
        .map(|call| {
            let what = call
                .object
                .get("prompt")
                .or_else(|| call.object.get("command"));
            (
                call.number,
                call.block.as_str(),
                what.and_then(Value::as_str).unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        made,
        [
            (1, "agent", "build a"),
            (2, "agent", "build b"),
            (3, "agent", "build c"),
            (4, "shell", "check a"),
            (5, "shell", "check b"),
            (6, "shell", "check c"),
        ]
    );
    assert_eq!((one.open, one.used, one.end), (vec![5, 6], 4, End::Pending));
}

#[test]
fn pipeline_waits_for_every_lane_to_settle_then_throws_the_first_failure_in_item_order() {
    let ok_a = result(json!({"code": 0, "stdout": "a ok", "output": "/tmp/a"}));
    let ok_b = result(json!({"code": 0, "stdout": "b ok", "output": "/tmp/b"}));
    let ok_c = result(json!({"code": 0, "stdout": "c ok", "output": "/tmp/c"}));
    let agent_a = result(json!({"report": "a", "handle": "opus"}));
    let agent_b = result(json!({"report": "b", "handle": "opus-2"}));
    let agent_c = result(json!({"report": "c", "handle": "opus-3"}));

    let clean = answered(
        LANES,
        vec![
            agent_a.clone(),
            agent_b,
            agent_c.clone(),
            ok_a.clone(),
            ok_b,
            ok_c.clone(),
        ],
    );
    let died = pass_failure(Cause::Died, "gone".to_owned(), None);
    let pending = answered(
        LANES,
        vec![
            agent_a.clone(),
            Outcome::Failure(died.clone()),
            agent_c.clone(),
            ok_a.clone(),
        ],
    );
    let failed = answered(
        LANES,
        vec![agent_a, Outcome::Failure(died.clone()), agent_c, ok_a, ok_c],
    );

    let three = "return await pipeline(['a', 'b', 'c'], lane => shell({ command: lane }))";
    let calls = answered(three, Vec::new()).calls;
    let line = |index: usize, outcome: Outcome| Line {
        number: calls[index].number,
        block: calls[index].block,
        digest: calls[index].digest.clone(),
        outcome,
    };
    let text = script(three);
    let out_of_order_pending_log = Log::Recorded(vec![
        line(2, exit(3)),
        line(0, result(json!({"code": 0, "stdout": "a", "output": "/a"}))),
    ]);
    let out_of_order_pending =
        replay(&pass(&text, &out_of_order_pending_log)).expect("script loads");
    let out_of_order_done_log = Log::Recorded(vec![
        line(2, exit(3)),
        line(0, result(json!({"code": 0, "stdout": "a", "output": "/a"}))),
        line(1, exit(2)),
    ]);
    let out_of_order_done = replay(&pass(&text, &out_of_order_done_log)).expect("script loads");

    let script_throw = "return await pipeline(['a', 'b'], lane => { if (lane === 'a') throw new Error('bad lane'); return shell({ command: lane }) })";
    let throw_pending = answered(script_throw, Vec::new());
    let throw_done = answered(
        script_throw,
        vec![result(json!({"code": 0, "stdout": "b", "output": "/b"}))],
    );

    let undef_caught = ran(
        "try { await pipeline(['a', 'b'], lane => { if (lane === 'b') throw undefined; return lane }) } catch (e) { return ['caught', e === undefined] }",
    );
    let undef_uncaught = ran(
        "return await pipeline(['a', 'b'], lane => { if (lane === 'b') throw undefined; return lane })",
    );

    let Outcome::Failure(exit_two) = exit(2) else {
        unreachable!("exit builds a failure");
    };
    assert_eq!(
        (
            clean.end,
            (pending.end, pending.open),
            (failed.calls.len(), failed.end),
            (out_of_order_pending.end, out_of_order_pending.open),
            (out_of_order_done.calls.len(), out_of_order_done.end),
            (throw_pending.end, throw_pending.open),
            throw_done.end,
            undef_caught,
            undef_uncaught,
        ),
        (
            returned(json!([
                {"code": 0, "stdout": "a ok", "output": "/tmp/a"},
                {"code": 0, "stdout": "b ok", "output": "/tmp/b"},
                {"code": 0, "stdout": "c ok", "output": "/tmp/c"},
            ])),
            (End::Pending, vec![5]),
            (
                5,
                End::Failed(Failure {
                    block: Some(BlockName::Agent),
                    step: Some(2),
                    ..died
                }),
            ),
            (End::Pending, vec![2]),
            (
                3,
                End::Failed(Failure {
                    block: Some(BlockName::Shell),
                    step: Some(2),
                    ..exit_two
                }),
            ),
            (End::Pending, vec![1]),
            End::Threw("bad lane (workflow.js:2)".to_owned()),
            returned(json!(["caught", true])),
            End::Threw("undefined".to_owned()),
        )
    );
}

#[test]
fn parallel_waits_for_every_task_to_settle_then_throws_the_first_failure_in_list_order() {
    let ok =
        |name: &str| result(json!({"code": 0, "stdout": name, "output": format!("/tmp/{name}")}));
    let clean = answered(
        "return parallel([() => shell({ command: 'a' }), () => shell({ command: 'b' })])",
        vec![ok("a"), ok("b")],
    );

    let three = "return parallel([() => shell({ command: 'a' }), () => shell({ command: 'b' }), () => shell({ command: 'c' })])";
    let calls = answered(three, Vec::new()).calls;
    let line = |index: usize, outcome: Outcome| Line {
        number: calls[index].number,
        block: calls[index].block,
        digest: calls[index].digest.clone(),
        outcome,
    };
    let text = script(three);
    let pending_log = Log::Recorded(vec![line(2, exit(3)), line(0, ok("a"))]);
    let pending = replay(&pass(&text, &pending_log)).expect("script loads");
    let both_failed_log = Log::Recorded(vec![line(2, exit(3)), line(0, ok("a")), line(1, exit(2))]);
    let both_failed = replay(&pass(&text, &both_failed_log)).expect("script loads");

    let mixed = "return parallel([() => shell({ command: 'a' }), () => { throw new Error('no') }, () => shell({ command: 'c' })])";
    let mixed_pending = answered(mixed, Vec::new());
    let mixed_script_throw = answered(mixed, vec![ok("a"), ok("c")]);
    let mixed_first_wins = answered(mixed, vec![exit(1), ok("c")]);

    let undef_caught = ran(
        "try { await parallel([() => 'ok', () => { throw undefined }]) } catch (e) { return ['caught', e === undefined] }",
    );
    let undef_uncaught = ran("return await parallel([() => 'ok', () => { throw undefined }])");

    let Outcome::Failure(exit_one) = exit(1) else {
        unreachable!("exit builds a failure");
    };
    let Outcome::Failure(exit_two) = exit(2) else {
        unreachable!("exit builds a failure");
    };
    assert_eq!(
        (
            clean.end,
            (pending.end, pending.open),
            (both_failed.calls.len(), both_failed.end),
            (mixed_pending.end, mixed_pending.open),
            mixed_script_throw.end,
            mixed_first_wins.end,
            undef_caught,
            undef_uncaught,
        ),
        (
            returned(json!([
                {"code": 0, "stdout": "a", "output": "/tmp/a"},
                {"code": 0, "stdout": "b", "output": "/tmp/b"},
            ])),
            (End::Pending, vec![2]),
            (
                3,
                End::Failed(Failure {
                    block: Some(BlockName::Shell),
                    step: Some(2),
                    ..exit_two
                }),
            ),
            (End::Pending, vec![1, 2]),
            End::Threw("no (workflow.js:2)".to_owned()),
            End::Failed(Failure {
                block: Some(BlockName::Shell),
                step: Some(1),
                ..exit_one
            }),
            returned(json!(["caught", true])),
            End::Threw("undefined".to_owned()),
        )
    );
}

#[test]
fn promise_all_throws_the_first_failure_and_the_other_calls_go_on() {
    let replay = answered(
        "try { await Promise.all([shell({ command: 'a' }), shell({ command: 'b' }), shell({ command: 'c' })]) }\n\
         catch (failure) { return [failure.step, failure.cause] }",
        vec![
            result(json!({"code": 0, "stdout": "", "output": "/tmp/a"})),
            exit(2),
        ],
    );
    assert_eq!(
        (replay.end, replay.open),
        (returned(json!([2, "exit"])), vec![3])
    );
}

#[test]
fn a_caught_failure_is_handed_back_as_it_was() {
    assert_eq!(
        answered(
            "try { await shell({ command: 'cargo xtask check' }) } catch (failure) {\n\
             return [failure instanceof Error, failure.message, JSON.parse(JSON.stringify(failure)), { ...failure }.code] }",
            vec![exit(3)],
        )
        .end,
        returned(json!([true, "the command exited 3", {
            "block": "shell", "cause": "exit", "reason": "the command exited 3", "step": 1,
            "code": 3, "stdout": "red\n", "output": "/tmp/gate.log",
        }, 3]))
    );
}

#[test]
fn an_uncaught_failure_ends_the_run_failed_with_it() {
    let Outcome::Failure(failure) = exit(1) else {
        unreachable!("exit builds a failure");
    };
    assert_eq!(
        answered(
            "await shell({ command: 'a' })\nreturn 'green'",
            vec![exit(1)]
        )
        .end,
        End::Failed(Failure {
            block: Some(BlockName::Shell),
            step: Some(1),
            ..failure
        })
    );
}

#[test]
fn a_failed_call_never_awaited_ends_the_run_failed() {
    let replay = answered(
        "shell({ command: 'a' })\nawait shell({ command: 'b' })\nreturn 'done'",
        vec![
            exit(1),
            result(json!({"code": 0, "stdout": "", "output": "/tmp/b"})),
        ],
    );
    assert!(
        matches!(&replay.end, End::Failed(failure) if failure.step == Some(1) && failure.cause == Cause::Exit),
        "{:?}",
        replay.end
    );
}

#[test]
fn a_script_that_awaits_what_no_call_settles_is_stuck() {
    assert_eq!(
        ran("await new Promise(() => {})"),
        End::Failed(pass_failure(
            Cause::Stuck,
            "the script awaits something no call will settle".to_owned(),
            None
        ))
    );
}

#[test]
fn a_call_that_differs_from_the_log_is_replay() {
    let body = "await shell({ command: 'a' })\nawait shell({ command: 'b' })";
    let text = script(body);
    let mut lines = recorded(body, vec![result(json!(1)), result(json!(2))]);
    lines[1].digest = digest(BlockName::Shell, &json!({"command": "B"}));
    let log = Log::Recorded(lines);
    assert_eq!(
        replay(&pass(&text, &log)).unwrap().end,
        End::Failed(pass_failure(
            Cause::Replay,
            "call 2 passes `shell` another object than the log's".to_owned(),
            Some(2)
        ))
    );
    let mut lines = recorded(body, vec![result(json!(1))]);
    lines[0].block = BlockName::Agent;
    let log = Log::Recorded(lines);
    assert_eq!(
        replay(&pass(&text, &log)).unwrap().end,
        End::Failed(pass_failure(
            Cause::Replay,
            "call 1 is `shell` here and `agent` in the log".to_owned(),
            Some(1)
        ))
    );
}

#[test]
fn a_refused_call_fails_with_invalid_and_takes_no_number() {
    let replay = answered(
        "const tried = []\n\
         for (const call of [() => agent({ profile: 'opus', prompt: 'x', colour: 'red' }),\n\
                             () => shell({ command: 'a', on: 'fail' }),\n\
                             () => workflow({ name: 'land' })]) {\n\
           try { await call() } catch (failure) { tried.push([failure.block, failure.cause, failure.step, failure.reason]) }\n\
         }\n\
         return tried",
        Vec::new(),
    );
    assert_eq!(replay.calls, []);
    let End::Returned(tried) = replay.end else {
        panic!("{:?}", replay.end);
    };
    assert_eq!(
        tried[1],
        json!([
            "shell",
            "invalid",
            null,
            "a script awaits its calls and owns its run, so its `shell` does not take `on`"
        ])
    );
    assert_eq!(
        tried[2],
        json!([
            "workflow",
            "invalid",
            null,
            "this walk of the script does not follow a call into another workflow"
        ])
    );
    assert!(
        tried[0][3]
            .as_str()
            .is_some_and(|reason| reason.starts_with("unknown field `colour`")),
        "{tried}"
    );
}

#[test]
fn a_hand_written_failure_may_leave_out_its_reason() {
    assert_eq!(
        answers(
            "{\"result\": {\"outcome\": \"sent\"}}\n\n{\"failure\": {\"cause\": \"exit\", \"code\": 1}}\n"
        ),
        Ok(vec![
            result(json!({"outcome": "sent"})),
            Outcome::Failure(Failure {
                code: Some(1),
                ..pass_failure(
                    Cause::Exit,
                    "the answers file fails this call with `exit`".to_owned(),
                    None
                )
            }),
        ])
    );
    let refused = answers("{\"result\": 1}\n{\"failure\": {\"cause\": \"late\"}}").unwrap_err();
    assert!(
        refused.starts_with("line 2: unknown variant `late`"),
        "{refused}"
    );
}

const STEPS: &str =
    "await shell({ command: 'a' })\nawait shell({ command: 'b' })\nawait shell({ command: 'c' })";

#[test]
fn the_first_call_to_run_is_the_first_that_differs() {
    let log = recorded(
        STEPS,
        vec![result(json!(1)), result(json!(2)), result(json!(3))],
    );
    let edited = STEPS.replace("'b'", "'B'");
    assert_eq!(first(&edited, log, &[]), Some(2));
}

#[test]
fn the_first_call_to_run_is_one_still_open() {
    let body = "const [a, b, c] = [shell({ command: 'a' }), shell({ command: 'b' }), shell({ command: 'c' })]\n\
                return [await a, await b, await c]";
    let mut log = recorded(
        body,
        vec![result(json!(1)), result(json!(2)), result(json!(3))],
    );
    log.remove(1);
    assert_eq!(first(body, log, &[2]), Some(2));
}

#[test]
fn the_first_call_to_run_is_the_one_whose_failure_ended_the_run() {
    let log = recorded(STEPS, vec![result(json!(1)), exit(1)]);
    assert_eq!(first(STEPS, log, &[]), Some(2));
}

#[test]
fn a_caught_failure_keeps_its_answer_on_a_resume() {
    let body = "try { await shell({ command: 'a' }) } catch {}\nawait shell({ command: 'b' })\nawait shell({ command: 'c' })";
    let log = recorded(body, vec![exit(1), result(json!(2))]);
    assert_eq!(first(body, log, &[3]), Some(3));
}

#[test]
fn a_caught_failure_in_a_pipeline_keeps_its_answer_on_a_resume() {
    let caught = "try { await pipeline(['a'], lane => shell({ command: lane })) } catch {}\nawait shell({ command: 'b' })\nawait shell({ command: 'c' })";
    let caught_log = recorded(caught, vec![exit(1), result(json!(2))]);
    let uncaught = "await pipeline(['a', 'b'], lane => shell({ command: lane }))";
    let uncaught_log = recorded(uncaught, vec![exit(1), result(json!(2))]);
    assert_eq!(
        (
            first(caught, caught_log, &[3]),
            first(uncaught, uncaught_log, &[])
        ),
        (Some(3), Some(1))
    );
}

/// A replay of `body` under a 16 MiB heap and the caller's time cap.
#[track_caller]
fn capped(body: &str, time: Duration) -> End {
    let text = script(body);
    let log = Log::Answers(Vec::new());
    let caps = Caps {
        time,
        memory: 16 << 20,
    };
    replay(&Pass {
        caps,
        ..pass(&text, &log)
    })
    .unwrap_or_else(|error| panic!("{error}"))
    .end
}

const TIME_CAP: Duration = Duration::from_millis(300);

fn time_capped() -> End {
    End::Failed(pass_failure(
        Cause::Invalid,
        "the script ran past the 0.3s time cap of one pass".to_owned(),
        None,
    ))
}

fn memory_capped() -> End {
    End::Failed(pass_failure(
        Cause::Invalid,
        "the script passed the 16 MiB memory cap of one pass".to_owned(),
        None,
    ))
}

const ALLOCATE: &str = "const kept = []; while (true) kept.push('x'.repeat(4096) + kept.length)";

#[test]
fn a_cap_hit_in_a_host_conversion_ends_the_pass_invalid_whatever_the_script_caught() {
    let call = |work: &str| {
        format!(
            "try {{ await shell({{ command: 'a', toJSON() {{ {work} }} }}) }} catch (error) {{ return 'caught ' + error.message }}"
        )
    };
    let returned = |work: &str| format!("return {{ toJSON() {{ {work} }} }}");
    assert_eq!(
        [
            capped(&call("while (true) {}"), TIME_CAP),
            capped(&returned("while (true) {}"), TIME_CAP),
            capped(&call(ALLOCATE), Caps::PASS.time),
            capped(&returned(ALLOCATE), Caps::PASS.time),
        ],
        [
            time_capped(),
            time_capped(),
            memory_capped(),
            memory_capped()
        ]
    );
}

#[test]
fn a_memory_cap_hit_ends_the_pass_invalid_whatever_the_script_caught_and_did_after() {
    assert_eq!(
        [
            capped(
                &format!("try {{ {ALLOCATE} }} catch {{}}\nreturn 'went on'"),
                Caps::PASS.time,
            ),
            capped(
                &format!("try {{ {ALLOCATE} }} catch {{}}\nthrow new Error('something else')"),
                Caps::PASS.time,
            ),
            capped(
                &format!(
                    "return await pipeline([1, 2], lane => {{ if (lane === 1) {{ {ALLOCATE} }} return 'ok' }})"
                ),
                Caps::PASS.time,
            ),
            capped(
                &format!("return await parallel([() => {{ {ALLOCATE} }}, () => 'ok'])"),
                Caps::PASS.time,
            ),
        ],
        [
            memory_capped(),
            memory_capped(),
            memory_capped(),
            memory_capped()
        ]
    );
}

/// A pass keeps its marks outside the engine's heap, so their text counts against the cap.
#[test]
fn the_memory_cap_counts_the_marks_a_pass_keeps() {
    let mark = "const line = 'x'.repeat(4096)\nwhile (true) log(line)";
    assert_eq!(
        [
            capped(mark, Caps::PASS.time),
            capped(
                &format!("try {{ {mark} }} catch {{}}\nreturn 'went on'"),
                Caps::PASS.time,
            ),
        ],
        [memory_capped(), memory_capped()]
    );
}

/// A pass keeps each call's object outside the engine's heap, so a value the script holds once
/// counts against the cap again for each call it passes: a long string (the report's probe,
/// scaled to the cap), and an array of small items, whose copy holds far more than its JSON text.
#[test]
fn the_memory_cap_counts_the_call_objects_a_pass_keeps() {
    let calls =
        "const command = 'x'.repeat(1 << 20)\nfor (let i = 0; i < 40; i++) shell({ command })";
    let items = "const input = { zeros: new Array(1 << 17).fill(0) }\nfor (let i = 0; i < 10; i++) shell({ command: 'a', input })";
    assert_eq!(
        [
            capped(&format!("{calls}\nreturn 1"), Caps::PASS.time),
            capped(
                &format!("try {{ {calls} }} catch {{}}\nreturn 'went on'"),
                Caps::PASS.time,
            ),
            capped(&format!("{items}\nreturn 1"), Caps::PASS.time),
        ],
        [memory_capped(), memory_capped(), memory_capped()]
    );
}

#[test]
fn a_scripts_own_out_of_memory_error_is_thrown_as_any_error() {
    assert_eq!(
        capped("throw new InternalError('out of memory')", Caps::PASS.time),
        End::Threw("InternalError: out of memory (workflow.js:2)".to_owned())
    );
}

#[test]
fn no_script_action_reaches_the_native_date_or_the_host_zone() {
    let zone = |text: &str| {
        format!(
            "a workflow script has no time zone: give '{text}' its zone, such as `Z` or `+02:00`"
        )
    };
    let other = "a date is built from milliseconds, a string with its zone, or another date";
    let tries = [
        (
            "Reflect.construct = (target) => target; return String(new Date(0).constructor === Date)",
            "true".to_owned(),
        ),
        (
            "Reflect.construct = (target) => new target(); return String(new Date(0).getTime() !== 0)",
            "false".to_owned(),
        ),
        (
            "Reflect.apply = () => 0; return String(new Date(new Date(5)).getTime())",
            "5".to_owned(),
        ),
        ("new Date(' 1970-01-01 ')", zone(" 1970-01-01 ")),
        ("Date.parse(' 1970-01-01 ')", zone(" 1970-01-01 ")),
        (
            "new Date(Object.setPrototypeOf({ [Symbol.toPrimitive]() { return '2024-01-01T10:00' } }, Date.prototype))",
            other.to_owned(),
        ),
        ("new Date(new Proxy(new Date(0), {}))", other.to_owned()),
        (
            "RegExp.prototype.test = () => true; RegExp.prototype.exec = () => [''];\nnew Date('2024-01-01T10:00')",
            zone("2024-01-01T10:00"),
        ),
        (
            "String.prototype.trim = () => '1970-01-01Z'; String.prototype.replace = () => '1970-01-01Z';\nnew Date('2024-01-01T10:00')",
            zone("2024-01-01T10:00"),
        ),
        ("new Date('+2026')", zone("+2026")),
        ("new Date('2026-01-01 (UTC)')", zone("2026-01-01 (UTC)")),
        ("new Date('Jan 1 2026 +0000')", zone("Jan 1 2026 +0000")),
        (
            "Date.parse('2026-01-01T10:00' + ' '.repeat(130) + 'Z')",
            zone(&format!("2026-01-01T10:00{}Z", " ".repeat(130))),
        ),
        (
            "Date.parse({ toString: () => '1970-01-01' })",
            "a date is parsed from a string with its zone".to_owned(),
        ),
        (
            "const day = new Date(0); Function.prototype.call = () => 0; return String(day - new Date(7))",
            "-7".to_owned(),
        ),
    ];
    let body = tries
        .iter()
        .map(|(statements, _)| format!("() => {{ {statements} }}"))
        .collect::<Vec<_>>()
        .join(",\n");
    let expected: Vec<&str> = tries
        .iter()
        .map(|(_, sentence)| sentence.as_str())
        .collect();
    assert_eq!(
        ran(&format!(
            "return [{body}].map(probe => {{ try {{ return probe() ?? 'ran' }} catch (error) {{ return error.message }} }})"
        )),
        returned(json!(expected))
    );
}

#[test]
fn a_date_string_with_its_zone_or_a_date_only_iso_form_works() {
    assert_eq!(
        ran(
            "return ['2026', '2026-01', '2026-01-01', '+002026-01-01', '2026-01-01T09:00Z', \
             '2026-01-01T09:00:30Z', '2026-01-01T09:00:30.5Z', '2026-01-01T09:00:30.125Z', \
             '2026-01-01T18:00+09:00', '2026-01-01T04:00:00-05:00', \
             'Thu, 01 Jan 2026 09:00:00 GMT'].map(text => Date.parse(text))"
        ),
        returned(json!([
            1_767_225_600_000_u64,
            1_767_225_600_000_u64,
            1_767_225_600_000_u64,
            1_767_225_600_000_u64,
            1_767_258_000_000_u64,
            1_767_258_030_000_u64,
            1_767_258_030_500_u64,
            1_767_258_030_125_u64,
            1_767_258_000_000_u64,
            1_767_258_000_000_u64,
            1_767_258_000_000_u64,
        ]))
    );
}

fn line(number: u64, command: &str, outcome: Outcome) -> Line {
    Line {
        number,
        block: BlockName::Shell,
        digest: digest(BlockName::Shell, &json!({ "command": command })),
        outcome,
    }
}

#[test]
fn an_earlier_call_answered_later_in_the_log_keeps_its_answer_on_a_resume() {
    let body = "const a = shell({ command: 'a' })\nawait shell({ command: 'b' })\nawait shell({ command: 'c' })\nreturn await a";
    let log = || {
        vec![
            line(2, "b", result(json!(2))),
            line(3, "c", result(json!(3))),
            line(1, "a", result(json!(1))),
        ]
    };
    assert_eq!(first(body, log(), &[]), None);
    assert_eq!(first(&body.replace("'c'", "'C'"), log(), &[]), Some(3));
}

#[test]
fn a_call_beside_an_edited_one_keeps_its_answer_on_a_resume() {
    let body = "const [a, b] = [shell({ command: 'a' }), shell({ command: 'b' })]\nreturn [await a, await b]";
    let log = vec![
        line(2, "b", result(json!(2))),
        line(1, "a", result(json!(1))),
    ];
    assert_eq!(first(&body.replace("'b'", "'B'"), log, &[]), Some(2));
}

#[test]
fn a_call_answered_after_the_failure_that_ended_the_run_keeps_its_answer() {
    let body = "const a = shell({ command: 'a' })\nawait shell({ command: 'b' })\nreturn await a";
    let log = vec![line(2, "b", exit(1)), line(1, "a", result(json!(1)))];
    assert_eq!(first(body, log, &[]), Some(2));
}

#[test]
fn a_line_for_a_call_the_script_has_not_made_is_replay_with_nothing_open() {
    let ended = |body: &str, log: Vec<Line>| {
        let text = script(body);
        let log = Log::Recorded(log);
        replay(&pass(&text, &log)).unwrap().end
    };
    let unmade = |number: u64| {
        End::Failed(pass_failure(
            Cause::Replay,
            format!("the log answers call {number}, which the script has not made"),
            Some(number),
        ))
    };
    assert_eq!(
        [
            ended(
                "await new Promise(() => {})",
                vec![line(1, "a", result(json!(1)))]
            ),
            ended(
                "await shell({ command: 'a' })\nawait new Promise(() => {})",
                vec![
                    line(1, "a", result(json!(1))),
                    line(3, "c", result(json!(3)))
                ],
            ),
            ended(
                "return await shell({ command: 'a' })",
                vec![
                    line(1, "A", result(json!(0))),
                    line(1, "a", result(json!(1)))
                ],
            ),
            ended(
                "return await Promise.race([shell({ command: 'a' }), shell({ command: 'b' })])",
                vec![
                    line(1, "a", result(json!(1))),
                    line(2, "b", result(json!(2)))
                ],
            ),
        ],
        [
            unmade(1),
            unmade(3),
            End::Failed(pass_failure(
                Cause::Replay,
                "the log answers call 1 twice".to_owned(),
                Some(1),
            )),
            returned(json!(1)),
        ]
    );
}

#[test]
fn an_answers_file_cannot_fail_a_call_with_a_cause_that_ends_a_run_without_one() {
    assert_eq!(
        [
            answers("{\"failure\": {\"cause\": \"replay\"}}"),
            answers("{\"result\": 1}\n{\"failure\": {\"cause\": \"stuck\"}}"),
            answers("{\"failure\": {\"cause\": \"launches\"}}"),
            answers("{\"failure\": {\"cause\": \"steps\"}}"),
        ],
        [
            Err("line 1: a call cannot fail with `replay`: a call fails with `exit`, `died`, `timeout`, `capacity`, or `invalid`".to_owned()),
            Err("line 2: a call cannot fail with `stuck`: a call fails with `exit`, `died`, `timeout`, `capacity`, or `invalid`".to_owned()),
            Err("line 1: a call cannot fail with `launches`: a call fails with `exit`, `died`, `timeout`, `capacity`, or `invalid`".to_owned()),
            Err("line 1: a call cannot fail with `steps`: a call fails with `exit`, `died`, `timeout`, `capacity`, or `invalid`".to_owned()),
        ]
    );
}

#[test]
fn the_meta_statement_ends_at_its_literal() {
    let meta = "export const meta = { name: 'w', description: 'd' }";
    let follows = |line: usize, token: &str| {
        format!(
            "line {line}: the `meta` statement ends at its literal, so `{token}` cannot continue it: end it with `;` or a new line"
        )
    };
    assert_eq!(
        [
            refused(&format!("{meta} + 1; return 7")),
            refused(&format!("{meta} return 2")),
            refused(&format!("{meta} /* x */ + 1")),
            refused(&format!("{meta}\n+ 1; return 7")),
            refused(&format!("{meta}\n(globalThis.x = 5); return x")),
            refused(&format!("{meta} // note\n  instanceof Object")),
            refused(&format!("{meta}\n\n`tag`")),
            refused(&format!("{meta}\n!= 1")),
        ],
        [
            follows(1, "+"),
            follows(1, "return"),
            follows(1, "+"),
            follows(2, "+"),
            follows(2, "("),
            follows(2, "instanceof"),
            follows(3, "`"),
            follows(2, "!="),
        ]
    );
    for text in [
        format!("{meta}; export default async function () {{ return 7 }}"),
        format!("{meta}\nexport default async function () {{ return 7 }}"),
        format!("{meta}  \nexport default async function () {{ return 7 }}"),
        format!("{meta}\r\nexport default async function () {{ return 7 }}"),
        format!("{meta} // note\nexport default async function () {{ return 7 }}"),
        format!("{meta} /* note */\nexport default async function () {{ return 7 }}"),
        format!("{meta} /* note */; export default async function () {{ return 7 }}"),
        format!("{meta}\n// note\n; export default async function () {{ return 7 }}"),
        format!(
            "{meta}\ninner: for (;;) {{ break inner }}\nexport default async function () {{ return 7 }}"
        ),
        format!("{meta}\nif (true) {{}}\nexport default async function () {{ return 7 }}"),
        format!("{meta}\n++globalThis.count\nexport default async function () {{ return 7 }}"),
        format!("{meta}\n--globalThis.count\nexport default async function () {{ return 7 }}"),
    ] {
        let log = Log::Answers(Vec::new());
        assert_eq!(
            replay(&pass(&text, &log)).unwrap().end,
            returned(json!(7)),
            "{text}"
        );
    }
}

#[test]
fn a_meta_nested_past_the_bound_is_refused_with_its_line() {
    let deep = "[".repeat(1_000_000);
    assert_eq!(
        refused(&format!("\nexport const meta = {deep}")),
        "line 2: `meta` nests deeper than 64 levels"
    );
}

#[test]
fn a_name_that_starts_with_import_is_not_read_as_an_import() {
    let reason = refused(&script("imported = ;"));
    assert!(
        reason.starts_with("line 2: ") && !reason.contains("imports"),
        "{reason}"
    );
}

/// A reader of called workflows: each `value` a script names, as (value, file name, text), and
/// any other value refused.
fn reading(scripts: &[(&str, &str, &str)]) -> Rc<Reader> {
    let scripts: Vec<(String, String, String)> = scripts
        .iter()
        .map(|(value, name, text)| ((*value).to_owned(), (*name).to_owned(), (*text).to_owned()))
        .collect();
    Rc::new(move |calling: &Calling<'_>| {
        if let WorkflowTarget::Script(text) = calling.target {
            return Ok(Called {
                name: "script.js".to_owned(),
                text: text.to_owned(),
                dir: None,
            });
        }
        let target = calling.target.text();
        scripts
            .iter()
            .find(|(value, _, _)| value == target)
            .map(|(_, name, text)| Called {
                name: name.clone(),
                text: text.clone(),
                dir: None,
            })
            .ok_or_else(|| format!("no workflow is installed as `{target}`"))
    })
}

/// Replay `body` over `lines` with `reader`.
#[track_caller]
fn called(body: &str, lines: Vec<Line>, reader: Rc<Reader>) -> Replay {
    let text = script(body);
    let log = Log::Recorded(lines);
    replay(&Pass {
        reader: Some(reader),
        ..pass(&text, &log)
    })
    .unwrap_or_else(|error| panic!("{error}"))
}

fn logged(number: u64, block: BlockName, object: Value, outcome: Outcome) -> Line {
    Line {
        number,
        block,
        digest: digest(block, &object),
        outcome,
    }
}

/// Each call's number, block, and parent.
fn made(replay: &Replay) -> Vec<(u64, BlockName, Option<u64>)> {
    replay
        .calls
        .iter()
        .map(|call| (call.number, call.block, call.parent))
        .collect()
}

const CHILD: &str = "export const meta = { name: 'child', description: 'A called workflow' }\n\
    export default async function () {\n\
      const x = await shell({ command: 'x' })\n\
      const won = await cases([{ when: 'pr=merged', outcome: 'merged' }])\n\
      return [x, won.outcome]\n\
    }";

#[test]
fn a_called_workflows_calls_take_the_callers_numbers_and_name_their_parent() {
    let replay = called(
        "const a = await shell({ command: 'a' })\n\
         const b = await workflow({ name: 'child' })\n\
         return [a, b, await shell({ command: 'c' })]",
        vec![
            line(1, "a", result(json!(1))),
            line(3, "x", result(json!("x"))),
            logged(
                4,
                BlockName::Watch,
                json!({ "when": "(pr=merged)" }),
                result(json!({ "readings": { "pr": "merged" } })),
            ),
            line(5, "c", result(json!("c"))),
        ],
        reading(&[("child", "child.js", CHILD)]),
    );
    use BlockName::{Shell, Watch, Workflow};
    assert_eq!(
        made(&replay),
        [
            (1, Shell, None),
            (2, Workflow, None),
            (3, Shell, Some(2)),
            (4, Watch, Some(2)),
            (5, Shell, None),
        ]
    );
    assert_eq!(
        (replay.open, replay.end),
        (vec![], returned(json!([1, ["x", "merged"], "c"])))
    );
}

const LANE: &str = "export const meta = { name: 'lane', description: 'One lane' }\n\
    export default async function () {\n\
      phase('checking ' + args.lane)\n\
      return await shell({ command: 'check ' + args.lane })\n\
    }";

#[test]
fn called_workflows_side_by_side_keep_their_numbers_and_phases_on_a_second_replay() {
    let body =
        "return await pipeline(['p', 'q'], lane => workflow({ name: 'lane', args: { lane } }))";
    let lines = || {
        vec![
            line(4, "check q", result(json!("q ok"))),
            line(2, "check p", result(json!("p ok"))),
        ]
    };
    let reader = reading(&[("lane", "lane.js", LANE)]);
    let one = called(body, lines(), Rc::clone(&reader));
    let two = called(body, lines(), reader);
    assert_eq!(one.calls, two.calls);
    let phases: Vec<_> = one
        .calls
        .iter()
        .map(|call| {
            (
                call.number,
                call.parent,
                call.phase.as_deref().map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(
        phases,
        [
            (1, None, None),
            (2, Some(1), Some("checking p".to_owned())),
            (3, None, None),
            (4, Some(3), Some("checking q".to_owned())),
        ]
    );
    assert_eq!(one.end, returned(json!(["p ok", "q ok"])));
}

#[test]
fn a_called_body_settles_its_call_with_what_it_returns_or_throws() {
    let replay = called(
        "const got = await workflow({ script: 'export default () => args.n + 1', args: { n: 1 } })\n\
         let thrown\n\
         try { await workflow({ script: \"export default () => { throw { why: 'no' } }\" }) } catch (value) { thrown = value }\n\
         return [got, thrown]",
        Vec::new(),
        reading(&[]),
    );
    assert_eq!(
        (made(&replay), replay.open, replay.end),
        (
            vec![
                (1, BlockName::Workflow, None),
                (2, BlockName::Workflow, None)
            ],
            vec![],
            returned(json!([2, { "why": "no" }]))
        )
    );
}

#[test]
fn a_called_body_reads_its_own_files_and_throws_at_its_own_line() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("brief.md"), "Brief.").unwrap();
    let files = dir.path().to_path_buf();
    let reader: Rc<Reader> = Rc::new(move |_: &Calling<'_>| {
        Ok(Called {
            name: "child.js".to_owned(),
            text: format!(
                "{META}export default async function () {{log(file('brief.md'))\nthrow new Error('boom')\n}}"
            ),
            dir: Some(files.clone()),
        })
    });
    let replay = called("await workflow({ path: 'child' })", Vec::new(), reader);
    assert_eq!(replay.end, End::Threw("boom (child.js:3)".to_owned()));
    assert_eq!(
        replay.marks.first().map(|mark| &mark.progress),
        Some(&Progress::Log("Brief.".to_owned()))
    );
}

#[test]
fn a_called_workflow_that_cannot_be_read_fails_at_its_number() {
    let replay = called(
        "const tried = []\n\
         for (const name of ['ghost', 'bare', 'broken']) {\n\
           try { await workflow({ name }) } catch (failure) { tried.push([failure.block, failure.cause, failure.step, failure.reason]) }\n\
         }\n\
         return tried",
        Vec::new(),
        reading(&[
            ("bare", "bare.js", "return 1"),
            ("broken", "broken.js", &script("return 1 +* 2")),
        ]),
    );
    assert_eq!(replay.open, Vec::<u64>::new());
    let End::Returned(tried) = replay.end else {
        panic!("{:?}", replay.end);
    };
    assert_eq!(
        [tried[0].clone(), tried[1].clone()],
        [
            json!([
                "workflow",
                "invalid",
                1,
                "no workflow is installed as `ghost`"
            ]),
            json!([
                "workflow",
                "invalid",
                2,
                "bare.js: line 1: a workflow script starts with `export const meta = { name, description }`"
            ]),
        ]
    );
    assert!(
        tried[2][3]
            .as_str()
            .is_some_and(|reason| reason.starts_with("broken.js: line 2: ")),
        "{tried}"
    );
}

#[test]
fn nested_workflow_call_refuses_bad_args_invalid_before_callee_starts() {
    let strict = "\
        export const meta = {\n\
          name: 'strict',\n\
          description: 'Needs base',\n\
          args: '{ base: string }',\n\
        }\n\
        export default async function () {\n\
          await shell({ command: 'echo should-not-run' })\n\
          return args.base\n\
        }\n";
    let optional = "\
        export const meta = {\n\
          name: 'optional',\n\
          description: 'Optional args',\n\
          args: '{ notes_dir?: string }',\n\
        }\n\
        export default async function () {\n\
          return { undef: args === undefined, dir: args?.notes_dir ?? null }\n\
        }\n";
    let bad_schema = "\
        export const meta = {\n\
          name: 'bad-schema',\n\
          description: 'Malformed schema',\n\
          args: { type: 'object', additionalProperties: false },\n\
        }\n\
        export default async function () {\n\
          await shell({ command: 'echo should-not-run' })\n\
        }\n";
    let inline_strict = "\
        export const meta = {\n\
          name: 'inline',\n\
          description: 'Inline schema',\n\
          args: '{ k: string }',\n\
        }\n\
        export default async function () {\n\
          await shell({ command: 'echo should-not-run' })\n\
          return args.k\n\
        }\n";

    let body = format!(
        "const missing = await workflow({{ name: 'strict' }})\n\
           .catch(onCause('invalid', f => [f.block, f.cause, f.step, f.reason]))\n\
         const nullArgs = await workflow({{ name: 'strict', args: null }})\n\
           .catch(onCause('invalid', f => [f.block, f.cause, f.step, f.reason]))\n\
         const unknown = await workflow({{ name: 'strict', args: {{ base: 'main', extra: 1 }} }})\n\
           .catch(onCause('invalid', f => [f.block, f.cause, f.step, f.reason]))\n\
         const malformed = await workflow({{ name: 'bad-schema' }})\n\
           .catch(onCause('invalid', f => [f.block, f.cause, f.step, f.reason]))\n\
         const inlineBad = await workflow({{ script: {inline_strict:?}, args: {{}} }})\n\
           .catch(onCause('invalid', f => [f.block, f.cause, f.step, f.reason]))\n\
         const optAbsent = await workflow({{ name: 'optional' }})\n\
         const optNull = await workflow({{ name: 'optional', args: null }})\n\
         const optGiven = await workflow({{ name: 'optional', args: {{ notes_dir: 'd' }} }})\n\
         return {{ missing, nullArgs, unknown, malformed, inlineBad, optAbsent, optNull, optGiven }}"
    );

    let replay = called(
        &body,
        Vec::new(),
        reading(&[
            ("strict", "strict.js", strict),
            ("optional", "optional.js", optional),
            ("bad-schema", "bad-schema.js", bad_schema),
        ]),
    );
    assert!(
        replay
            .calls
            .iter()
            .all(|call| call.block == BlockName::Workflow),
        "no child block may run under a refused nested call: {:?}",
        replay.calls
    );
    let End::Returned(result) = replay.end else {
        panic!("expected return, got {:?}", replay.end);
    };
    assert_eq!(
        result,
        json!({
            "missing": [
                "workflow",
                "invalid",
                1,
                "the workflow's args do not fit its schema: `args` lacks the required `base`"
            ],
            "nullArgs": [
                "workflow",
                "invalid",
                2,
                "the workflow's args do not fit its schema: `args` lacks the required `base`"
            ],
            "unknown": [
                "workflow",
                "invalid",
                3,
                "the workflow's args do not fit its schema: `args` has unknown key `extra`; expected only `base`"
            ],
            "malformed": [
                "workflow",
                "invalid",
                4,
                "bad-schema.js: line 1: `meta`: `args`: JSON Schema is no longer accepted; write a type string such as `{ verdict: 'pass' | 'fail' }`"
            ],
            "inlineBad": [
                "workflow",
                "invalid",
                5,
                "the workflow's args do not fit its schema: `args` lacks the required `k`"
            ],
            "optAbsent": { "undef": true, "dir": null },
            "optNull": { "undef": true, "dir": null },
            "optGiven": { "undef": false, "dir": "d" },
        })
    );
}

#[test]
fn a_line_answers_a_workflow_call_only_with_a_failure_before_its_body_ends() {
    let slow = "export const meta = { name: 'slow', description: 'Waits' }\n\
                export default async function () {\n\
                  await shell({ command: 'x' })\n\
                  return 'late'\n\
                }";
    let quick = "export const meta = { name: 'quick', description: 'Returns' }\n\
                 export default async function () { return 'quick' }";
    let call = |name: &str| json!({ "name": name, "timeout": "1h" });
    let body = |name: &str| {
        format!(
            "try {{ return await workflow({{ name: '{name}', timeout: '1h' }}) }}\n\
             catch (failure) {{ return [failure.cause, failure.step] }}"
        )
    };
    let timeout = Outcome::Failure(pass_failure(
        Cause::Timeout,
        "the workflow ran past its timeout".to_owned(),
        None,
    ));
    let reader = reading(&[("slow", "slow.js", slow), ("quick", "quick.js", quick)]);
    let timed = called(
        &body("slow"),
        vec![logged(
            1,
            BlockName::Workflow,
            call("slow"),
            timeout.clone(),
        )],
        Rc::clone(&reader),
    );
    assert_eq!(
        (made(&timed).len(), timed.open, timed.end),
        (2, vec![], returned(json!(["timeout", 1])))
    );
    let ended = called(
        "const got = await workflow({ name: 'quick', timeout: '1h' })\n\
         return [got, await shell({ command: 'y' })]",
        vec![logged(1, BlockName::Workflow, call("quick"), timeout)],
        Rc::clone(&reader),
    );
    let answered = called(
        &body("slow"),
        vec![logged(
            1,
            BlockName::Workflow,
            call("slow"),
            result(json!("late")),
        )],
        reader,
    );
    assert_eq!(
        [ended.end, answered.end],
        [
            End::Failed(pass_failure(
                Cause::Replay,
                "the log answers call 1, a workflow whose body has ended".to_owned(),
                Some(1),
            )),
            End::Failed(pass_failure(
                Cause::Replay,
                "the log answers call 1, a workflow, with a result: a workflow's body gives its result".to_owned(),
                Some(1),
            )),
        ]
    );
}

#[test]
fn a_step_left_open_under_a_settled_workflow_call_is_never_settled() {
    let replay = called(
        "return await workflow({ script: \"export default async function () { shell({ command: 'left' }); return 'done' }\" })",
        Vec::new(),
        reading(&[]),
    );
    assert_eq!(
        (made(&replay).len(), replay.open, replay.end),
        (2, vec![], returned(json!("done")))
    );
}

#[test]
fn a_body_makes_no_call_once_its_workflow_call_has_settled() {
    let replay = called(
        "await workflow({ script: \"export default async function () { (async () => { await null; await null; await null; shell({ command: 'late' }) })(); return 'done' }\" })\nawait new Promise(() => {})",
        Vec::new(),
        reading(&[]),
    );
    assert_eq!(
        (made(&replay).len(), replay.open, replay.end),
        (
            1,
            vec![],
            End::Failed(pass_failure(
                Cause::Stuck,
                "the script awaits something no call will settle".to_owned(),
                None
            ))
        )
    );
}

#[test]
fn a_script_waiting_only_on_a_workflow_call_is_stuck() {
    let replay = called(
        "await workflow({ script: 'export default async function () { await new Promise(() => {}) }' })",
        Vec::new(),
        reading(&[]),
    );
    assert_eq!(
        (replay.open, replay.end),
        (
            vec![1],
            End::Failed(pass_failure(
                Cause::Stuck,
                "the script awaits something no call will settle".to_owned(),
                None
            ))
        )
    );
}

#[test]
fn a_workflow_call_past_eight_deep_fails_at_its_number() {
    let deep = "export const meta = { name: 'deep', description: 'Calls itself' }\n\
                export default async function () { return await workflow({ name: 'deep' }) }";
    let replay = called(
        "return await workflow({ name: 'deep' })",
        Vec::new(),
        reading(&[("deep", "deep.js", deep)]),
    );
    assert_eq!(replay.calls.len(), 9);
    assert_eq!(
        replay.end,
        End::Failed(Failure {
            block: Some(BlockName::Workflow),
            ..pass_failure(
                Cause::Invalid,
                "call 9 would run a workflow 9 calls deep, past the bound of 8".to_owned(),
                Some(9),
            )
        })
    );
}

#[test]
fn the_call_past_the_step_cap_is_not_made_and_ends_the_pass() {
    let text = script(
        "try { for (let i = 0; i < 5; i++) await now() } catch { return 'caught' } finally { log('finally') }",
    );
    let log = Log::Answers(vec![result(json!(1)), result(json!(2)), result(json!(3))]);
    let replay = replay(&Pass {
        steps: Some(3),
        ..pass(&text, &log)
    })
    .unwrap();
    assert_eq!(
        (replay.calls.len(), replay.marks.len(), replay.end),
        (
            3,
            0,
            End::Failed(pass_failure(
                Cause::Steps,
                "the script would make call 4, past the run's step cap of 3".to_owned(),
                Some(4),
            ))
        )
    );
}

#[test]
fn the_first_call_to_run_is_never_an_open_workflow_call() {
    let text = script(
        "await workflow({ script: \"export default async function () { await shell({ command: 'x' }) }\" })",
    );
    let log = Log::Recorded(Vec::new());
    let first = |open_at_end: &[u64]| {
        let replayed = replay(&Pass {
            reader: Some(reading(&[])),
            ..pass(&text, &log)
        })
        .unwrap();
        first_to_run(&replayed, &log, open_at_end)
    };
    assert_eq!([first(&[]), first(&[1])], [Some(2), Some(2)]);
}

#[test]
fn a_line_for_a_call_under_a_workflow_call_that_settled_earlier_in_the_pass_is_consumed() {
    let body = "const got = await workflow({ script: 'export default async function () { const a = now(); const b = now(); return await a }' })\n\
                return [got, await now()]";
    let now = |number: u64, value: Value| logged(number, BlockName::Now, json!({}), result(value));
    let consumed = called(
        body,
        vec![now(2, json!(1)), now(3, json!(2)), now(4, json!(3))],
        reading(&[]),
    );
    assert_eq!(
        (consumed.used, consumed.open, consumed.end),
        (3, vec![], returned(json!([1, 3])))
    );
    let unmade = called(
        body,
        vec![now(2, json!(1)), now(3, json!(2)), now(5, json!(3))],
        reading(&[]),
    );
    assert_eq!(
        unmade.end,
        End::Failed(pass_failure(
            Cause::Replay,
            "the log answers call 5, which the script has not made".to_owned(),
            Some(5),
        ))
    );
}

#[test]
fn an_error_whose_stack_getter_logs_is_described() {
    assert_eq!(
        ran("const error = new Error('boom')\n\
             Object.defineProperty(error, 'stack', { get() { log('read'); return '' } })\n\
             throw error"),
        End::Threw("boom".to_owned())
    );
}

#[test]
fn a_line_for_a_dropped_workflow_call_answers_it_only_with_a_failure() {
    let body = "const got = await workflow({ script: \"export default async function () { const w = workflow({ script: 'export default async function () { return await now() }' }); return 1 }\" })\n\
                return [got, await now()]";
    let inner = json!({ "script": "export default async function () { return await now() }" });
    let timeout = Outcome::Failure(pass_failure(
        Cause::Timeout,
        "the workflow ran past its timeout".to_owned(),
        None,
    ));
    let line = |outcome: Outcome| logged(2, BlockName::Workflow, inner.clone(), outcome);
    let now = logged(4, BlockName::Now, json!({}), result(json!(9)));
    let consumed = called(body, vec![line(timeout), now.clone()], reading(&[]));
    assert_eq!((consumed.used, consumed.end), (2, returned(json!([1, 9]))));
    let answered = called(body, vec![line(result(json!(5))), now], reading(&[]));
    assert_eq!(
        answered.end,
        End::Failed(pass_failure(
            Cause::Replay,
            "the log answers call 2, a workflow, with a result: a workflow's body gives its result"
                .to_owned(),
            Some(2),
        ))
    );
}

#[test]
fn a_module_default_export_runs_async_or_sync_and_allows_other_exports() {
    let log = Log::Answers(vec![result(json!({"code": 0}))]);
    let async_text = format!(
        "{META}\
         export const EXTRA = 41\n\
         export default async function () {{\n\
           const ran = await shell({{ command: 'ok' }})\n\
           return EXTRA + (ran.code === 0 ? 1 : 0)\n\
         }}\n"
    );
    let replayed = replay(&pass(&async_text, &log)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(replayed.end, returned(json!(42)));

    let sync_text = format!(
        "{META}\
         export function helper() {{ return 7 }}\n\
         export default function () {{ return helper() }}\n"
    );
    let empty = Log::Answers(Vec::new());
    let replayed = replay(&pass(&sync_text, &empty)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(replayed.end, returned(json!(7)));
}

#[test]
fn invalid_module_forms_do_not_load() {
    let top_return = refused(&format!("{META}\nreturn 1\n"));
    assert!(
        top_return.contains("line 3:")
            && top_return.contains("export default async function () { ... }")
            && top_return.contains("return"),
        "top-level return refusal: {top_return}"
    );

    let no_default = refused(&format!("{META}const x = 1\n"));
    assert!(
        no_default.contains("export default async function () { ... }")
            && !no_default.contains("line "),
        "missing default export refusal: {no_default}"
    );

    let non_fn_default = refused(&format!("{META}export default 42\n"));
    assert!(
        non_fn_default.contains("export default async function () { ... }")
            && !non_fn_default.contains("line "),
        "non-function default refusal: {non_fn_default}"
    );

    // A module whose top level throws synchronously with no default export, or with a
    // non-function default export, does not load (and fails `loads` / `validate`).
    let throw_no_default = format!("{META}throw new Error('top boom')\n");
    for reason in [
        refused(&throw_no_default),
        loads("workflow.js", &throw_no_default, None).unwrap_err(),
    ] {
        assert!(
            reason.contains("export default async function () { ... }"),
            "sync top-level throw without default export: {reason}"
        );
    }

    let non_fn_then_throw = format!("{META}export default 7\nthrow new Error('top boom')\n");
    for reason in [
        refused(&non_fn_then_throw),
        loads("workflow.js", &non_fn_then_throw, None).unwrap_err(),
    ] {
        assert!(
            reason.contains("default export must be a function"),
            "non-function default before sync throw: {reason}"
        );
    }

    // A non-function default export beside or behind a top-level `await` fails `loads` /
    // `validate`.
    let non_fn_before_await = format!("{META}export default 7\nawait 0\n");
    for reason in [
        refused(&non_fn_before_await),
        loads("workflow.js", &non_fn_before_await, None).unwrap_err(),
    ] {
        assert!(
            reason.contains("default export must be a function"),
            "non-function default before top-level await: {reason}"
        );
    }

    let non_fn_after_await = format!("{META}await 0\nexport default 7\n");
    let after_await_err = loads("workflow.js", &non_fn_after_await, None).unwrap_err();
    assert!(
        after_await_err.contains("default export must be a function"),
        "non-function default after top-level await: {after_await_err}"
    );
}

#[test]
fn a_helper_named_angle_bindings_loads_as_itself() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("<bindings>"),
        "export const tag = 'from-helper'\nexport const hasShell = typeof shell\n",
    )
    .unwrap();
    let text = format!(
        "{META}\
         import {{ tag, hasShell }} from './<bindings>'\n\
         export default async function () {{ return [tag, hasShell] }}\n"
    );
    let empty = Log::Answers(Vec::new());
    let replayed = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(replayed.end, returned(json!(["from-helper", "function"])));
}

#[test]
fn a_helper_function_calls_a_block_with_its_bodys_parent_and_bindings() {
    let root_dir = tempfile::tempdir().unwrap();
    fs::write(root_dir.path().join("note.txt"), "root-note").unwrap();
    fs::write(
        root_dir.path().join("helper.js"),
        "export async function run(cmd) {\n\
           return [await shell({ command: cmd }), file('note.txt'), args.who, typeof globalThis.shell]\n\
         }\n",
    )
    .unwrap();
    let root_text = format!(
        "{META}\
         import {{ run }} from './helper.js'\n\
         export default async function () {{\n\
           const a = await run('root-cmd')\n\
           const b = await workflow({{ name: 'child', args: {{ who: 'child' }} }})\n\
           const c = await workflow({{ script: 'export default () => args.n + 1', args: {{ n: 9 }} }})\n\
           return [a, b, c]\n\
         }}\n"
    );

    let child_dir = tempfile::tempdir().unwrap();
    fs::write(child_dir.path().join("note.txt"), "child-note").unwrap();
    fs::write(
        child_dir.path().join("helper.js"),
        "export async function run(cmd) {\n\
           return [await shell({ command: cmd }), file('note.txt'), args.who, typeof globalThis.args]\n\
         }\n",
    )
    .unwrap();
    let child_text = format!(
        "{META}\
         import {{ run }} from './helper.js'\n\
         export default async function () {{\n\
           return await run('child-cmd')\n\
         }}\n"
    );
    let child_path = child_dir.path().to_path_buf();
    let reader: Rc<Reader> = Rc::new(move |calling: &Calling<'_>| {
        if let WorkflowTarget::Script(text) = calling.target {
            return Ok(Called {
                name: "script.js".to_owned(),
                text: text.to_owned(),
                dir: None,
            });
        }
        Ok(Called {
            name: "child.js".to_owned(),
            text: child_text.clone(),
            dir: Some(child_path.clone()),
        })
    });
    let log = Log::Recorded(vec![
        line(1, "root-cmd", result(json!("r"))),
        line(3, "child-cmd", result(json!("c"))),
    ]);
    let root_args = json!({ "who": "root" });
    let replayed = replay(&Pass {
        args: Some(&root_args),
        dir: Some(root_dir.path()),
        reader: Some(reader),
        ..pass(&root_text, &log)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        made(&replayed),
        [
            (1, BlockName::Shell, None),
            (2, BlockName::Workflow, None),
            (3, BlockName::Shell, Some(2)),
            (4, BlockName::Workflow, None),
        ]
    );
    assert_eq!(
        replayed.end,
        returned(json!([
            ["r", "root-note", "root", "undefined"],
            ["c", "child-note", "child", "undefined"],
            10,
        ]))
    );
}

#[test]
fn replay_records_settled_workflow_call_outcomes_without_touching_answers() {
    let body = "const a = await workflow({ script: 'export default () => ({ ok: true, n: 2 })' })\n\
                const b = await workflow({ script: 'export default async function () { const t = await now(); return [t, \"done\"] }' })\n\
                let threw\n\
                try { await workflow({ script: 'export default () => { throw new Error(\"boom\") }' }) } catch (e) { threw = e.message }\n\
                let failed\n\
                try { await workflow({ script: 'export default async function () { await shell({ command: \"false\" }) }' }) } catch (e) { failed = e.cause }\n\
                return [a, b, threw, failed]";
    let lines = vec![
        logged(3, BlockName::Now, json!({}), result(json!(99))),
        logged(6, BlockName::Shell, json!({ "command": "false" }), exit(1)),
    ];
    let replay = called(body, lines, reading(&[]));
    assert_eq!(
        replay.end,
        returned(json!([{ "ok": true, "n": 2 }, [99, "done"], "boom", "exit"]))
    );
    assert_eq!(replay.called.len(), 4, "{:#?}", replay.called);
    assert_eq!(
        replay.called[0],
        (1, End::Returned(json!({ "ok": true, "n": 2 })))
    );
    assert_eq!(replay.called[1], (2, End::Returned(json!([99, "done"]))));
    assert!(
        matches!(&replay.called[2], (4, End::Threw(msg)) if msg.contains("boom")),
        "{:?}",
        replay.called[2]
    );
    assert!(
        matches!(&replay.called[3], (5, End::Failed(f)) if f.cause == Cause::Exit && f.step == Some(6)),
        "{:?}",
        replay.called[3]
    );
}

#[test]
fn a_hoisted_helper_reached_through_a_circular_import_calls_a_block() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("a.js"),
        "import { boot } from './b.js'\n\
         export const early = boot()\n\
         export function ping() { return now() }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("b.js"),
        "import { ping } from './a.js'\n\
         export function boot() { return ping() }\n",
    )
    .unwrap();
    let text = format!(
        "{META}\
         import {{ early }} from './a.js'\n\
         export default async function () {{ return await early }}\n"
    );
    let log = Log::Answers(vec![result(json!(1234))]);
    let replayed = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&text, &log)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(made(&replayed), [(1, BlockName::Now, None)]);
    assert_eq!(replayed.end, returned(json!(1234)));
}

#[test]
fn two_calls_of_one_workflow_keep_separate_module_state() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("counter.js"),
        "let n = 0\nexport function bump() { n += 1; return n }\n",
    )
    .unwrap();
    let child_text = format!(
        "{META}\
         import {{ bump }} from './counter.js'\n\
         export default async function () {{ return [bump(), bump()] }}\n"
    );
    let child_dir = dir.path().to_path_buf();
    let reader: Rc<Reader> = Rc::new(move |_: &Calling<'_>| {
        Ok(Called {
            name: "child.js".to_owned(),
            text: child_text.clone(),
            dir: Some(child_dir.clone()),
        })
    });
    let root_text = format!(
        "{META}\
         export default async function () {{\n\
           const first = await workflow({{ name: 'c' }})\n\
           const second = await workflow({{ name: 'c' }})\n\
           return [first, second]\n\
         }}\n"
    );
    let log = Log::Answers(Vec::new());
    let replayed = replay(&Pass {
        reader: Some(reader),
        ..pass(&root_text, &log)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(replayed.end, returned(json!([[1, 2], [1, 2]])));
}

#[test]
fn static_import_resolution_and_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.js"), "export const s = 1\n").unwrap();
    fs::create_dir_all(dir.path().join("lib")).unwrap();
    fs::write(dir.path().join("common.js"), "export const v = 'ok'\n").unwrap();
    fs::write(
        dir.path().join("lib/steps.js"),
        "import { v } from '../common.js'\nexport const answer = () => v\n",
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        outside.path().join("secret.js"),
        dir.path().join("escape.js"),
    )
    .unwrap();

    // '../common.js' from a subfolder resolves.
    let ok_text = format!(
        "{META}\
         import {{ answer }} from './lib/steps.js'\n\
         export default () => answer()\n"
    );
    let empty = Log::Answers(Vec::new());
    let replayed = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&ok_text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(replayed.end, returned(json!("ok")));

    let refuse_in = |text: &str, root: Option<&Path>| {
        replay(&Pass {
            dir: root,
            ..pass(text, &empty)
        })
        .unwrap_err()
    };

    // Non-relative specifier: entry file omits its own name so callers print it once.
    let bare = refuse_in(
        &format!("{META}import x from 'lodash'\nexport default () => x\n"),
        Some(dir.path()),
    );
    assert!(
        !bare.contains("workflow.js") && bare.starts_with("cannot import 'lodash':"),
        "bare specifier refusal: {bare}"
    );

    // Relative path leaving the folder.
    let leaves = refuse_in(
        &format!("{META}import x from '../secret.js'\nexport default () => x\n"),
        Some(dir.path()),
    );
    assert!(
        !leaves.contains("workflow.js") && leaves.starts_with("cannot import '../secret.js':"),
        "leaving folder refusal: {leaves}"
    );

    // Symlink leaving the folder.
    #[cfg(unix)]
    {
        let link = refuse_in(
            &format!("{META}import x from './escape.js'\nexport default () => x\n"),
            Some(dir.path()),
        );
        assert!(
            !link.contains("workflow.js") && link.starts_with("cannot import './escape.js':"),
            "symlink escape refusal: {link}"
        );
    }

    // Missing file from a helper names the importing helper and specifier.
    fs::write(
        dir.path().join("lib/bad.js"),
        "import { nope } from './missing.js'\nexport const y = nope\n",
    )
    .unwrap();
    let missing = refuse_in(
        &format!("{META}import {{ y }} from './lib/bad.js'\nexport default () => y\n"),
        Some(dir.path()),
    );
    assert!(
        missing.starts_with("lib/bad.js: cannot import './missing.js':"),
        "missing file refusal: {missing}"
    );

    // Single-file body (no directory).
    let no_dir = refuse_in(
        &format!("{META}import {{ v }} from './common.js'\nexport default () => v\n"),
        None,
    );
    assert!(
        !no_dir.contains("workflow.js")
            && no_dir.starts_with("cannot import './common.js':")
            && no_dir.contains("one file has no directory"),
        "single-file import refusal: {no_dir}"
    );

    // A called workflow whose entry file fails an import still names that file once.
    let child_dir = dir.path().to_path_buf();
    let child_reader: Rc<Reader> = Rc::new(move |_: &Calling<'_>| {
        Ok(Called {
            name: "child.js".to_owned(),
            text: format!(
                "{META}import {{ nope }} from './missing.js'\nexport default () => nope\n"
            ),
            dir: Some(child_dir.clone()),
        })
    });
    let caller_text = format!(
        "{META}export default async function () {{ await workflow({{ name: 'child' }}) }}\n"
    );
    let called = replay(&Pass {
        reader: Some(child_reader),
        ..pass(&caller_text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    let End::Failed(failure) = called.end else {
        panic!(
            "expected called workflow import failure, got {:?}",
            called.end
        );
    };
    assert_eq!(
        failure.reason,
        "child.js: cannot import './missing.js': file does not exist"
    );

    // Dynamic import() rejects when it runs.
    let dynamic_text = format!(
        "{META}\
         export default async function () {{\n\
           try {{ await import('./common.js'); return 'loaded' }}\n\
           catch (error) {{ return error.message }}\n\
         }}\n"
    );
    let dynamic = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&dynamic_text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    let End::Returned(Value::String(reason)) = dynamic.end else {
        panic!(
            "expected dynamic import rejection string, got {:?}",
            dynamic.end
        );
    };
    assert!(
        reason.contains("static") && reason.contains("import"),
        "dynamic import rejection: {reason}"
    );
}

#[test]
fn settled_workflow_call_serialization_degrades_cleanly_without_failing_the_pass() {
    // 1) Failing `toJSON`, cyclic values, and throwing `toString` degrade cleanly at settle
    // without leaving a pending exception, failing the pass, or poisoning later settled calls.
    let body = "const a = await workflow({ script: 'export default () => ({ toJSON() { throw new Error(\"boom\") } })' })\n\
                const b = await workflow({ script: 'export default () => { const o = {}; o.self = o; return o }' })\n\
                let bad_throw\n\
                try { await workflow({ script: 'export default () => { throw { toString() { throw new Error(\"no text\") } } }' }) } catch { bad_throw = true }\n\
                const c = await workflow({ script: 'export default () => ({ ok: 2 })' })\n\
                return [typeof a, typeof b, bad_throw, c.ok]";
    let got = called(body, Vec::new(), reading(&[]));
    assert_eq!(
        got.end,
        returned(json!(["object", "object", true, 2])),
        "non-serializable display values must not alter or fail the pass: {got:#?}"
    );
    assert_eq!(got.called[0], (1, End::Returned(Value::Null)));
    assert_eq!(got.called[1], (2, End::Returned(Value::Null)));
    assert_eq!(
        got.called[2],
        (3, End::Threw("a value that is not text".to_owned()))
    );
    assert_eq!(got.called[3], (4, End::Returned(json!({ "ok": 2 }))));

    // 2) Display serialization stays off the pass's memory-cap charge: near a tight cap, display
    // serialization degrades to `null` without tripping the memory-cap latch, and records the
    // full value when the cap has headroom.
    let big_body = "const s = await workflow({ script: 'export default () => \"x\".repeat(1200000)' })\n\
                    return s.length";
    let text = script(big_body);
    let log = Log::Recorded(Vec::new());
    let mut tight = pass(&text, &log);
    tight.reader = Some(reading(&[]));
    tight.caps.memory = 2 * 1024 * 1024;
    let replayed = replay(&tight).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(replayed.end, returned(json!(1_200_000)));
    assert_eq!(replayed.called[0], (1, End::Returned(Value::Null)));

    let mut roomy = pass(&text, &log);
    roomy.reader = Some(reading(&[]));
    roomy.caps.memory = 4 * 1024 * 1024;
    let replayed_roomy = replay(&roomy).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(replayed_roomy.end, returned(json!(1_200_000)));
    assert!(
        matches!(&replayed_roomy.called[0], (1, End::Returned(Value::String(s))) if s.len() == 1_200_000),
        "{:?}",
        replayed_roomy.called
    );
}

#[test]
fn an_error_thrown_in_a_helper_names_the_helpers_path_and_line() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("lib")).unwrap();
    fs::write(
        dir.path().join("lib/boom.js"),
        "export function fail() {\n  const x = 1\n  throw new Error('helper blew up')\n}\n",
    )
    .unwrap();
    let text = format!(
        "{META}\
         import {{ fail }} from './lib/boom.js'\n\
         export default async function () {{ fail() }}\n"
    );
    let empty = Log::Answers(Vec::new());
    let replayed = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        replayed.end,
        End::Threw("helper blew up (lib/boom.js:3)".to_owned())
    );

    // A throw during module graph evaluation is also the script's own error.
    fs::write(
        dir.path().join("lib/top.js"),
        "\nthrow new Error('top blew up')\n",
    )
    .unwrap();
    let top_text = format!(
        "{META}\
         import './lib/top.js'\n\
         export default async function () {{}}\n"
    );
    let top = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&top_text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(top.end, End::Threw("top blew up (lib/top.js:2)".to_owned()));
}

#[test]
fn an_error_in_a_called_bodys_helper_names_the_called_workflow_and_file() {
    let child_dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(child_dir.path().join("lib")).unwrap();
    fs::write(
        child_dir.path().join("lib/x.js"),
        "export function boom() {\n  const n = 1\n  throw new Error('callee broke')\n}\n",
    )
    .unwrap();
    let child_text = format!(
        "{META}\
         import {{ boom }} from './lib/x.js'\n\
         export default async function () {{ boom() }}\n"
    );
    let child_path = child_dir.path().to_path_buf();
    let reader: Rc<Reader> = Rc::new(move |_calling: &Calling<'_>| {
        Ok(Called {
            name: "workflow.js".to_owned(),
            text: child_text.clone(),
            dir: Some(child_path.clone()),
        })
    });
    let empty = Log::Answers(Vec::new());

    for (call_js, expected_frame) in [
        ("workflow({ name: 'review' })", "review/lib/x.js:3"),
        ("workflow({ path: './sub/' })", "./sub/lib/x.js:3"),
    ] {
        let root_text = format!("{META}export default async function () {{ await {call_js} }}\n");
        let replayed = replay(&Pass {
            reader: Some(Rc::clone(&reader)),
            ..pass(&root_text, &empty)
        })
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            replayed.end,
            End::Threw(format!("callee broke ({expected_frame})")),
            "{call_js}"
        );
    }
}

#[test]
fn a_top_level_redeclaration_of_a_per_body_name_does_not_load() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("other.js"), "export const helper = 1\n").unwrap();
    let empty = Log::Answers(Vec::new());
    for (decl, name, expected_line) in [
        ("const shell = 1", "shell", "line 3:"),
        ("let args = {}", "args", "line 3:"),
        ("var file = 2", "file", "line 3:"),
        ("function agent() {}", "agent", "line 3:"),
        // QuickJS's `js_parse_class` consumes `}` before calling `define_var`, so the parser's
        // token is on the following line when no semicolon ends the class.
        ("class watch {}", "watch", "line 4:"),
        ("export const phase = 1", "phase", "line 3:"),
        (
            "import { helper as shell } from './other.js'",
            "shell",
            "line 3:",
        ),
        ("import * as team from './other.js'", "team", "line 3:"),
        ("const brief = 1", "brief", "line 3:"),
        ("const sleep = 1", "sleep", "line 3:"),
        ("const check = 1", "check", "line 3:"),
        ("const poll = 1", "poll", "line 3:"),
    ] {
        let text = format!("{META}\n{decl}\nexport default async function () {{}}\n");
        let err = replay(&Pass {
            dir: Some(dir.path()),
            ..pass(&text, &empty)
        })
        .unwrap_err();
        assert!(
            err.contains(expected_line) && err.contains(name) && err.contains("workflow global"),
            "decl `{decl}` gave: {err}"
        );
    }

    // Also caught inside a helper file, naming the helper path and line.
    fs::write(dir.path().join("bad.js"), "\nconst shell = 1\n").unwrap();
    let text = format!(
        "{META}\
         import './bad.js'\n\
         export default async function () {{}}\n"
    );
    let err = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&text, &empty)
    })
    .unwrap_err();
    assert!(
        err.contains("bad.js")
            && err.contains("line 2:")
            && err.contains("shell")
            && err.contains("workflow global"),
        "helper decl gave: {err}"
    );

    // None of the per-body names are reachable on globalThis, while true globals stay there,
    // and `shell` carries no attached helpers.
    let probe = ran("return {\n\
           perBody: ['agent', 'team', 'shell', 'watch', 'workflow', 'schedule', 'now', 'sleep', 'cases', 'poll', 'check', 'file', 'brief', 'phase', 'args'].map(k => typeof globalThis[k]),\n\
           globals: ['pipeline', 'parallel', 'onCause', 'pool', 'dag', 'ms', 'reads', 'log', 'describe'].map(k => typeof globalThis[k]),\n\
           shellKeys: Object.keys(shell),\n\
         }");
    assert_eq!(
        probe,
        returned(json!({
            "perBody": vec!["undefined"; 15],
            "globals": vec!["function"; 9],
            "shellKeys": [],
        }))
    );
}

#[test]
fn brief_formats_a_bodys_file_with_optional_json_data() {
    let root_dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(root_dir.path().join("prompts")).unwrap();
    fs::write(root_dir.path().join("prompts/fix.md"), "Fix it.").unwrap();
    fs::write(
        root_dir.path().join("helper.js"),
        "export const fromHelper = data => brief('prompts/fix.md', data)\n",
    )
    .unwrap();

    let child_dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(child_dir.path().join("prompts")).unwrap();
    fs::write(child_dir.path().join("prompts/fix.md"), "Child fix.").unwrap();
    let child_text = format!(
        "{META}export default async function () {{ return brief('prompts/fix.md', {{ from: 'child' }}) }}\n"
    );
    let child_path = child_dir.path().to_path_buf();
    let reader: Rc<Reader> = Rc::new(move |_: &Calling<'_>| {
        Ok(Called {
            name: "child.js".to_owned(),
            text: child_text.clone(),
            dir: Some(child_path.clone()),
        })
    });

    let root_text = format!(
        "{META}\
         import {{ fromHelper }} from './helper.js'\n\
         export default async function () {{\n\
           const withData = brief('prompts/fix.md', {{ a: 1, b: [2] }})\n\
           const omitted = brief('prompts/fix.md')\n\
           const explicitUndef = brief('prompts/fix.md', undefined)\n\
           const withNull = brief('prompts/fix.md', null)\n\
           const viaHelper = fromHelper({{ ok: true }})\n\
           const fromChild = await workflow({{ name: 'child' }})\n\
           let fnErr\n\
           try {{ brief('prompts/fix.md', () => {{}}) }} catch (e) {{ fnErr = e.message }}\n\
           return {{ withData, omitted, explicitUndef, withNull, viaHelper, fromChild, fnErr }}\n\
         }}\n"
    );
    let empty = Log::Answers(Vec::new());
    let replayed = replay(&Pass {
        dir: Some(root_dir.path()),
        reader: Some(reader),
        ..pass(&root_text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));

    let single_file =
        ran("try { brief('prompts/fix.md', { a: 1 }) } catch (e) { return e.message }");

    let End::Returned(Value::Object(got)) = &replayed.end else {
        panic!("expected returned object, got {:?}", replayed.end);
    };
    let fn_err = got
        .get("fnErr")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert_eq!(
        (
            got.get("withData"),
            got.get("omitted"),
            got.get("explicitUndef"),
            got.get("withNull"),
            got.get("viaHelper"),
            got.get("fromChild"),
            fn_err.contains("brief"),
            single_file,
        ),
        (
            Some(&json!(
                "Fix it.\n\n{\n  \"a\": 1,\n  \"b\": [\n    2\n  ]\n}"
            )),
            Some(&json!("Fix it.")),
            Some(&json!("Fix it.")),
            Some(&json!("Fix it.\n\nnull")),
            Some(&json!("Fix it.\n\n{\n  \"ok\": true\n}")),
            Some(&json!("Child fix.\n\n{\n  \"from\": \"child\"\n}")),
            true,
            returned(json!(
                "a workflow that is one file has no directory for `file` to read"
            )),
        ),
        "fn_err={fn_err:?}"
    );
}

#[test]
fn check_runs_quoted_shell_call_validates_json_outcome_and_refuses_bad_input() {
    let dir = tempfile::tempdir().unwrap();
    let in_dir = |body: &str, answers: Vec<Outcome>| {
        let text = script(body);
        let log = Log::Answers(answers);
        replay(&Pass {
            dir: Some(dir.path()),
            ..pass(&text, &log)
        })
        .unwrap_or_else(|e| panic!("{e}"))
    };
    let ok_json = result(json!({
        "code": 0,
        "stdout": "  {\"outcome\":\"pass\",\"n\":3}\n",
        "output": "/tmp/ok.log",
    }));
    let bad_json = result(json!({
        "code": 0,
        "stdout": "{truncated",
        "output": "/tmp/bad.log",
    }));
    let two_values = result(json!({
        "code": 0,
        "stdout": "{\"outcome\":\"pass\"}{\"outcome\":\"fail\"}",
        "output": "/tmp/two.log",
    }));
    let array_json = result(json!({
        "code": 0,
        "stdout": "[\"pass\"]",
        "output": "/tmp/arr.log",
    }));
    let missing_outcome = result(json!({
        "code": 0,
        "stdout": "{\"n\":1}",
        "output": "/tmp/no-outcome.log",
    }));
    let non_text_outcome = result(json!({
        "code": 0,
        "stdout": "{\"outcome\":12}",
        "output": "/tmp/num-outcome.log",
    }));
    let wrong_outcome = result(json!({
        "code": 0,
        "stdout": "{\"outcome\":\"maybe\"}",
        "output": "/tmp/wrong.log",
    }));

    // A log recorded by `shell(o)` replays under `check(...)` with no `replay` halt:
    // `outcomes` does not enter the shell object or its digest, and plain words stay bare.
    let plain_body = "return await shell({ command: '\"$RIMZ_WORKFLOW_FILES\"/checks/gate.py close 12', timeout: '5m', input: { a: 1 } })";
    let check_body = "return await check('checks/gate.py', ['close', 12], { outcomes: ['pass', 'fail'], timeout: '5m', input: { a: 1 } })";
    let log_from_shell = recorded(plain_body, vec![ok_json.clone()]);
    let replayed_under_check = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&script(check_body), &Log::Recorded(log_from_shell))
    })
    .unwrap_or_else(|e| panic!("{e}"));

    // Words with spaces, quotes, empty string, and finite numbers are quoted via `shlex`.
    let quoted = in_dir(
        "return await check('checks/my check.py', ['hello world', '', 12, 1.5, -0], { outcomes: ['pass'], label: 'run check', cwd: 'sub' })",
        vec![ok_json.clone()],
    );

    // Non-JSON stdout caught inside the script has exactly Failure's fields and no extras.
    let caught_bad = in_dir(
        "try { await check('checks/gate.py', [], { outcomes: ['pass'] }) }\n\
         catch (e) {\n\
           return {\n\
             isError: e instanceof Error,\n\
             keys: Object.keys(e).sort(),\n\
             block: e.block,\n\
             cause: e.cause,\n\
             step: e.step,\n\
             code: e.code,\n\
             stdout: e.stdout,\n\
             output: e.output,\n\
             reason: e.reason,\n\
           }\n\
         }",
        vec![bad_json.clone()],
    );

    // Uncaught bad stdout ends End::Failed at that step, so `first_to_run` names it.
    let uncaught_body = "await shell({ command: 'first' })\n\
         return await check('checks/gate.py', [], { outcomes: ['pass'] })";
    let uncaught_text = script(uncaught_body);
    let uncaught_first = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(
            &uncaught_text,
            &Log::Answers(vec![ok_json.clone(), bad_json.clone()]),
        )
    })
    .unwrap_or_else(|e| panic!("{e}"));
    let uncaught_log: Vec<Line> = uncaught_first
        .calls
        .iter()
        .zip([ok_json.clone(), bad_json])
        .map(|(call, outcome)| Line {
            number: call.number,
            block: call.block,
            digest: call.digest.clone(),
            outcome,
        })
        .collect();
    let uncaught = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&uncaught_text, &Log::Recorded(uncaught_log.clone()))
    })
    .unwrap_or_else(|e| panic!("{e}"));
    let resume_step = first_to_run(&uncaught, &Log::Recorded(uncaught_log), &[]);

    // Every invalid-stdout rule produces a `shell` failure of cause `invalid` at step 1 naming
    // which rule broke and the log path.
    let bad_outputs = [
        ("two_values", two_values, "not JSON", "/tmp/two.log"),
        ("array", array_json, "not a JSON object", "/tmp/arr.log"),
        (
            "missing_outcome",
            missing_outcome,
            "no text `outcome`",
            "/tmp/no-outcome.log",
        ),
        (
            "non_text_outcome",
            non_text_outcome,
            "no text `outcome`",
            "/tmp/num-outcome.log",
        ),
        (
            "wrong_outcome",
            wrong_outcome,
            "check outcome `maybe` is not one of `pass` or `fail`",
            "/tmp/wrong.log",
        ),
    ];
    let bad_output_results: Vec<_> = bad_outputs
        .into_iter()
        .map(|(label, answer, want_reason, want_output)| {
            let replayed = in_dir(
                "return await check('checks/gate.py', [], { outcomes: ['pass', 'fail'] })",
                vec![answer],
            );
            match replayed.end {
                End::Failed(failure) => (
                    label,
                    failure.block == Some(BlockName::Shell)
                        && failure.cause == Cause::Invalid
                        && failure.step == Some(1)
                        && failure.output.as_deref() == Some(want_output)
                        && failure.reason.contains(want_reason)
                        && failure.reason.contains(want_output),
                    failure.reason,
                ),
                other => (label, false, format!("{other:?}")),
            }
        })
        .collect();

    // Nonzero exit fails `exit` unchanged, and bad `shell` fields get `shell`'s refusal with no
    // step.
    let nonzero = in_dir(
        "return await check('checks/gate.py', [], { outcomes: ['pass'] })",
        vec![exit(7)],
    );
    let bad_shell_field = in_dir(
        "const out = []\n\
         for (const opts of [\n\
           { outcomes: ['pass'], timeout: 'soon' },\n\
           { outcomes: ['pass'], on: 'fail' },\n\
           { outcomes: ['pass'], bogus: 1 },\n\
         ]) {\n\
           try { await check('checks/gate.py', [], opts) }\n\
           catch (e) { out.push([e.block, e.cause, e.step ?? null, e.reason]) }\n\
         }\n\
         return out",
        Vec::new(),
    );

    // Pre-call refusals throw a worded Error before numbering any call.
    let refusals = [
        (
            "123, [], { outcomes: ['ok'] }",
            "`check`: takes a path as text",
        ),
        (
            "'', [], { outcomes: ['ok'] }",
            "`check('')` leaves the workflow's directory: name a file inside it, such as `checks/gate.py`",
        ),
        (
            "'/etc/passwd', [], { outcomes: ['ok'] }",
            "`check('/etc/passwd')` leaves the workflow's directory: name a file inside it, such as `checks/gate.py`",
        ),
        (
            "'../escape.py', [], { outcomes: ['ok'] }",
            "`check('../escape.py')` leaves the workflow's directory: name a file inside it, such as `checks/gate.py`",
        ),
        (
            "'checks/../escape.py', [], { outcomes: ['ok'] }",
            "`check('checks/../escape.py')` leaves the workflow's directory: name a file inside it, such as `checks/gate.py`",
        ),
        (
            "'checks/a\\0b.py', [], { outcomes: ['ok'] }",
            "`check`: path contains a NUL character",
        ),
        (
            "'checks/\\uD800.py', [], { outcomes: ['ok'] }",
            "`check`: path contains an unpaired surrogate",
        ),
        (
            "'checks/a.py', 'not-list', { outcomes: ['ok'] }",
            "`check`: takes words as a list of text and finite numbers",
        ),
        (
            "'checks/a.py', [true], { outcomes: ['ok'] }",
            "`check`: word 1 must be text or a finite number",
        ),
        (
            "'checks/a.py', [NaN], { outcomes: ['ok'] }",
            "`check`: word 1 must be text or a finite number",
        ),
        (
            "'checks/a.py', [Infinity], { outcomes: ['ok'] }",
            "`check`: word 1 must be text or a finite number",
        ),
        (
            "'checks/a.py', ['ok', 'a\\0b'], { outcomes: ['ok'] }",
            "`check`: word 2 contains a NUL character",
        ),
        (
            "'checks/a.py', ['ok', '\\uD800'], { outcomes: ['ok'] }",
            "`check`: word 2 contains an unpaired surrogate",
        ),
        (
            "'checks/a.py', []",
            "`check`: takes an options object with `outcomes`",
        ),
        (
            "'checks/a.py', [], { outcomes: ['ok'], command: 'echo x' }",
            "`check`: options do not take `command`",
        ),
        (
            "'checks/a.py', [], {}",
            "`check`: `outcomes` must be a list of one or more text names",
        ),
        (
            "'checks/a.py', [], { outcomes: [] }",
            "`check`: `outcomes` must be a list of one or more text names",
        ),
        (
            "'checks/a.py', [], { outcomes: ['ok', 2] }",
            "`check`: outcome 2 must be non-empty text",
        ),
        (
            "'checks/a.py', [], { outcomes: [''] }",
            "`check`: outcome 1 must be non-empty text",
        ),
    ];
    let refusal_cases = refusals
        .iter()
        .map(|(args, _)| {
            format!(
                "async () => {{ try {{ await check({args}) }} catch (e) {{ return [e instanceof Error, e.block ?? null, e.message] }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let refused_replay = in_dir(
        &format!(
            "const out = []\nfor (const one of [{refusal_cases}]) out.push(await one())\nreturn out"
        ),
        Vec::new(),
    );
    let single_file = ran(
        "try { await check('checks/a.py', [], { outcomes: ['ok'] }) } catch (e) { return [e instanceof Error, e.block ?? null, e.message] }",
    );

    // In a called directory body, `check` carries that body's parent; in a called one-file body,
    // it refuses.
    let child_dir = tempfile::tempdir().unwrap();
    let child_dir_path = child_dir.path().to_path_buf();
    let child_text = format!(
        "{META}export default async function () {{ return await check('checks/in-child.py', ['go'], {{ outcomes: ['pass'] }}) }}\n"
    );
    let one_file_child = format!(
        "{META}export default async function () {{ try {{ await check('checks/a.py', [], {{ outcomes: ['ok'] }}) }} catch (e) {{ return e.message }} }}\n"
    );
    let reader: Rc<Reader> = Rc::new(move |calling: &Calling<'_>| match calling.target.text() {
        "child" => Ok(Called {
            name: "child.js".to_owned(),
            text: child_text.clone(),
            dir: Some(child_dir_path.clone()),
        }),
        _ => Ok(Called {
            name: "one.js".to_owned(),
            text: one_file_child.clone(),
            dir: None,
        }),
    });
    let nested_log = Log::Recorded(vec![line(
        2,
        "\"$RIMZ_WORKFLOW_FILES\"/checks/in-child.py go",
        ok_json,
    )]);
    let nested_text = script(
        "const a = await workflow({ name: 'child' })\n\
         const b = await workflow({ name: 'one' })\n\
         return [a, b]",
    );
    let nested = replay(&Pass {
        dir: Some(dir.path()),
        reader: Some(reader),
        ..pass(&nested_text, &nested_log)
    })
    .unwrap_or_else(|e| panic!("{e}"));

    let bad_summary = match &caught_bad.end {
        End::Returned(Value::Object(fields)) => {
            let reason = fields
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Ok((
                fields.get("isError").cloned(),
                fields.get("keys").cloned(),
                fields.get("block").cloned(),
                fields.get("cause").cloned(),
                fields.get("step").cloned(),
                fields.get("code").cloned(),
                fields.get("stdout").cloned(),
                fields.get("output").cloned(),
                reason.contains("/tmp/bad.log") && reason.contains("not JSON"),
            ))
        }
        other => Err(format!("{other:?}")),
    };
    let uncaught_check = match &uncaught.end {
        End::Failed(failure) => Ok((
            failure.block,
            failure.cause,
            failure.step,
            failure.code,
            failure.stdout.as_deref(),
            failure.output.as_deref(),
            failure.handle.as_deref(),
            failure.reason.contains("/tmp/bad.log"),
        )),
        other => Err(format!("{other:?}")),
    };
    let nonzero_is_exit = matches!(
        &nonzero.end,
        End::Failed(failure)
            if failure.block == Some(BlockName::Shell)
                && failure.cause == Cause::Exit
                && failure.code == Some(7)
                && failure.step == Some(1)
    );
    let expected_refusals: Vec<Value> = refusals
        .iter()
        .map(|(_, msg)| json!([true, null, msg]))
        .collect();
    let expected_bad_outputs: Vec<_> = bad_output_results
        .iter()
        .map(|(label, _, reason)| (*label, true, reason.clone()))
        .collect();

    assert_eq!(
        (
            replayed_under_check.end,
            quoted.calls.first().map(|call| call.object.clone()),
            bad_summary,
            uncaught_check,
            resume_step,
            bad_output_results,
            nonzero_is_exit,
        ),
        (
            returned(json!({ "outcome": "pass", "n": 3 })),
            Some(json!({
                "command": "\"$RIMZ_WORKFLOW_FILES\"/'checks/my check.py' 'hello world' '' 12 1.5 0",
                "label": "run check",
                "cwd": "sub",
            })),
            Ok((
                Some(json!(true)),
                Some(json!([
                    "block", "cause", "code", "output", "reason", "stdout", "step"
                ])),
                Some(json!("shell")),
                Some(json!("invalid")),
                Some(json!(1)),
                Some(json!(0)),
                Some(json!("{truncated")),
                Some(json!("/tmp/bad.log")),
                true,
            )),
            Ok((
                Some(BlockName::Shell),
                Cause::Invalid,
                Some(2),
                Some(0),
                Some("{truncated"),
                Some("/tmp/bad.log"),
                None,
                true,
            )),
            Some(2),
            expected_bad_outputs,
            true,
        ),
        "caught_bad={:?}",
        caught_bad.end,
    );
    assert_eq!(
        (
            bad_shell_field.calls.len(),
            refused_replay.calls.len(),
            refused_replay.end,
            single_file,
            made(&nested),
            nested.end,
        ),
        (
            0,
            0,
            returned(Value::Array(expected_refusals)),
            returned(json!([
                true,
                null,
                "a workflow that is one file has no directory for `check` to run a file from"
            ])),
            vec![
                (1, BlockName::Workflow, None),
                (2, BlockName::Shell, Some(1)),
                (3, BlockName::Workflow, None),
            ],
            returned(json!([
                { "outcome": "pass", "n": 3 },
                "a workflow that is one file has no directory for `check` to run a file from",
            ])),
        ),
        "bad_shell_field={:?}",
        bad_shell_field.end,
    );
    let End::Returned(Value::Array(shell_errs)) = bad_shell_field.end else {
        panic!(
            "expected bad_shell_field array, got {:?}",
            bad_shell_field.end
        );
    };
    assert_eq!(shell_errs.len(), 3, "{shell_errs:?}");
    assert_eq!(
        (
            shell_errs[0][0].clone(),
            shell_errs[0][1].clone(),
            shell_errs[0][2].clone(),
            shell_errs[0][3]
                .as_str()
                .unwrap_or("")
                .contains("`timeout`"),
            shell_errs[1][0].clone(),
            shell_errs[1][1].clone(),
            shell_errs[1][2].clone(),
            shell_errs[1][3].as_str().unwrap_or("").contains("`on`"),
            shell_errs[2][0].clone(),
            shell_errs[2][1].clone(),
            shell_errs[2][2].clone(),
            shell_errs[2][3].as_str().unwrap_or("").contains("`bogus`"),
        ),
        (
            json!("shell"),
            json!("invalid"),
            json!(null),
            true,
            json!("shell"),
            json!("invalid"),
            json!(null),
            true,
            json!("shell"),
            json!("invalid"),
            json!(null),
            true,
        ),
        "{shell_errs:?}"
    );

    // Many references to one large string count against the pass's memory cap while reading
    // words, before the host copies them into a command or reaches a trailing NUL refusal.
    let cap = Caps {
        memory: 4 << 20,
        ..Caps::PASS
    };
    let cap_end = End::Failed(pass_failure(
        Cause::Invalid,
        "the script passed the 4 MiB memory cap of one pass".to_owned(),
        None,
    ));
    let empty = Log::Answers(Vec::new());
    let big_words_text = script(
        "const big = 'x'.repeat(1 << 20)\n\
         return await check('checks/gate.py', Array(6).fill(big), { outcomes: ['ok'] })",
    );
    let big_words = replay(&Pass {
        caps: cap,
        dir: Some(dir.path()),
        ..pass(&big_words_text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    let big_before_nul_text = script(
        "const big = 'x'.repeat(1 << 20)\n\
         return await check('checks/gate.py', [...Array(6).fill(big), 'a\\0b'], { outcomes: ['ok'] })",
    );
    let big_before_nul = replay(&Pass {
        caps: cap,
        dir: Some(dir.path()),
        ..pass(&big_before_nul_text, &empty)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        (
            big_words.calls.len(),
            big_words.end,
            big_before_nul.calls.len(),
            big_before_nul.end,
        ),
        (0, cap_end.clone(), 0, cap_end)
    );
}

#[test]
fn on_cause_catches_matching_block_failures_rethrows_others_and_refuses_bad_input() {
    let refusals = [
        (
            "[], () => 1",
            "`onCause`: takes a cause or a list of one or more causes (`exit`, `died`, `timeout`, `capacity`, or `invalid`)",
        ),
        (
            "null, () => 1",
            "`onCause`: takes a cause or a list of one or more causes (`exit`, `died`, `timeout`, `capacity`, or `invalid`)",
        ),
        (
            "'replay', () => 1",
            "`onCause`: `replay` is not a catchable cause: expected `exit`, `died`, `timeout`, `capacity`, or `invalid`",
        ),
        (
            "'stuck', () => 1",
            "`onCause`: `stuck` is not a catchable cause: expected `exit`, `died`, `timeout`, `capacity`, or `invalid`",
        ),
        (
            "'launches', () => 1",
            "`onCause`: `launches` is not a catchable cause: expected `exit`, `died`, `timeout`, `capacity`, or `invalid`",
        ),
        (
            "'steps', () => 1",
            "`onCause`: `steps` is not a catchable cause: expected `exit`, `died`, `timeout`, `capacity`, or `invalid`",
        ),
        (
            "['exit', 'bogus'], () => 1",
            "`onCause`: `bogus` is not a catchable cause: expected `exit`, `died`, `timeout`, `capacity`, or `invalid`",
        ),
        (
            "[1], () => 1",
            "`onCause`: cause 1 is not a cause name: expected `exit`, `died`, `timeout`, `capacity`, or `invalid`",
        ),
        ("'exit'", "`onCause`: takes a handler function"),
        ("'exit', 42", "`onCause`: takes a handler function"),
    ];
    let refusal_cases = refusals
        .iter()
        .map(|(args, _)| {
            format!("() => {{ try {{ onCause({args}) }} catch (e) {{ return e.message }} }}")
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let refused = answered(
        &format!(
            "Array.isArray = () => false; Set.prototype.has = () => false\n\
             return [{refusal_cases}].map(f => f())"
        ),
        Vec::new(),
    );

    let behavior = answered(
        "const caughtSingle = await shell({ command: 'a' })\n\
           .catch(onCause('exit', f => ({ handled: f.cause, code: f.code })))\n\
         const list = ['died', 'timeout']\n\
         const handler = onCause(list, async f => ({ handled: f.cause }))\n\
         list.length = 0\n\
         const caughtList = await shell({ command: 'b' }).catch(handler)\n\
         let otherSame = false\n\
         const otherErr = { block: 'shell', cause: 'capacity', reason: 'full' }\n\
         try { await Promise.reject(otherErr).catch(onCause('exit', () => 'nope')) }\n\
         catch (e) { otherSame = e === otherErr }\n\
         let plainSame = false\n\
         const plainErr = new Error('plain')\n\
         try { await Promise.reject(plainErr).catch(onCause('exit', () => 'nope')) }\n\
         catch (e) { plainSame = e === plainErr }\n\
         let withCauseSame = false\n\
         const withCause = new Error('x', { cause: 'timeout' })\n\
         try { await Promise.reject(withCause).catch(onCause('timeout', () => 'nope')) }\n\
         catch (e) { withCauseSame = e === withCause }\n\
         let badBlockSame = false\n\
         const badBlock = new Error('boom')\n\
         badBlock.block = 'phase-1'\n\
         badBlock.cause = 'timeout'\n\
         badBlock.reason = 'boom'\n\
         try { await Promise.reject(badBlock).catch(onCause('timeout', () => 'nope')) }\n\
         catch (e) { badBlockSame = e === badBlock }\n\
         let noReasonSame = false\n\
         const noReason = new Error('boom')\n\
         noReason.block = 'shell'\n\
         noReason.cause = 'timeout'\n\
         try { await Promise.reject(noReason).catch(onCause('timeout', () => 'nope')) }\n\
         catch (e) { noReasonSame = e === noReason }\n\
         let inheritedSame = false\n\
         const inherited = Object.create({ block: 'shell', cause: 'exit', reason: 'x' })\n\
         try { await Promise.reject(inherited).catch(onCause('exit', () => 'nope')) }\n\
         catch (e) { inheritedSame = e === inherited }\n\
         let syncSelfErr\n\
         try { await shell({ command: 'c' }).catch(onCause('exit', f => f)) }\n\
         catch (e) { syncSelfErr = e.message }\n\
         let asyncSelfErr\n\
         try { await shell({ command: 'd' }).catch(onCause('exit', async f => f)) }\n\
         catch (e) { asyncSelfErr = e.message }\n\
         return {\n\
           caughtSingle, caughtList, otherSame, plainSame, withCauseSame,\n\
           badBlockSame, noReasonSame, inheritedSame, syncSelfErr, asyncSelfErr,\n\
         }",
        vec![exit(3), timed_out(), exit(4), exit(5)],
    );

    let dir = tempfile::tempdir().unwrap();
    let check_invalid_text = script(
        "return await check('checks/gate.py', [], { outcomes: ['pass'] })\n\
           .catch(onCause('invalid', f => ({ block: f.block, cause: f.cause, step: f.step })))",
    );
    let check_invalid_log = Log::Answers(vec![result(json!({
        "code": 0,
        "stdout": "{\"outcome\":\"other\"}",
        "output": "/tmp/check.log",
    }))]);
    let check_invalid = replay(&Pass {
        dir: Some(dir.path()),
        ..pass(&check_invalid_text, &check_invalid_log)
    })
    .unwrap_or_else(|e| panic!("{e}"));

    let want_refusals: Vec<&str> = refusals.iter().map(|(_, msg)| *msg).collect();
    assert_eq!(
        (
            refused.calls.len(),
            refused.end,
            behavior.end,
            check_invalid.end,
        ),
        (
            0,
            returned(json!(want_refusals)),
            returned(json!({
                "caughtSingle": { "handled": "exit", "code": 3 },
                "caughtList": { "handled": "timeout" },
                "otherSame": true,
                "plainSame": true,
                "withCauseSame": true,
                "badBlockSame": true,
                "noReasonSame": true,
                "inheritedSame": true,
                "syncSelfErr": "`onCause`: handler returned the failure itself; return a value the run reads instead",
                "asyncSelfErr": "`onCause`: handler returned the failure itself; return a value the run reads instead",
            })),
            returned(json!({ "block": "shell", "cause": "invalid", "step": 1 })),
        )
    );
}

#[test]
fn pool_bounds_concurrency_hands_slots_to_waiters_and_refuses_bad_input() {
    let refusals = [
        "0",
        "-1",
        "1.5",
        "NaN",
        "Infinity",
        "[]",
        "['']",
        "[1]",
        "['a', 'a']",
        "'a'",
        "null",
        "{}",
    ];
    let refusal_cases = refusals
        .iter()
        .map(|arg| {
            format!(
                "() => {{ try {{ pool({arg}); return 'ok' }} catch (e) {{ return e.message }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let refused = answered(
        &format!("return [{refusal_cases}].map(f => f())"),
        Vec::new(),
    );
    let End::Returned(Value::Array(refusal_msgs)) = &refused.end else {
        panic!("expected refusal messages, got {:?}", refused.end);
    };
    assert_eq!(refused.calls.len(), 0);
    assert_eq!(refusal_msgs.len(), refusals.len(), "{refusal_msgs:?}");
    for (arg, msg) in refusals.iter().zip(refusal_msgs) {
        let text = msg.as_str().unwrap_or("");
        assert!(
            text.starts_with("`pool`: "),
            "pool({arg}) expected `pool` refusal, got {text:?}"
        );
    }

    // Named pool takes slots in list order, copies input whole, hands released slots straight to
    // the longest waiter so an arriving caller cannot exceed the cap, and recovers after sync and
    // async throws without leaving an unhandled rejection.
    let ok = |tag: &str| result(json!({ "code": 0, "stdout": tag, "output": "/tmp/p.log" }));
    let script_body = "const slots = ['a', 'b']\n\
         const withSlot = pool(slots)\n\
         slots[0] = 'mutated'\n\
         slots.push('c')\n\
         let active = 0\n\
         let peak = 0\n\
         const order = []\n\
         const run = (name, cmd) => withSlot(async slot => {\n\
           active++\n\
           if (active > peak) peak = active\n\
           order.push('start:' + name + ':' + slot)\n\
           try {\n\
             const res = await shell({ command: cmd + ':' + slot })\n\
             order.push('end:' + name + ':' + slot)\n\
             return [name, slot, res.stdout]\n\
           } finally {\n\
             active--\n\
           }\n\
         })\n\
         // Task 1 ('a') and Task 2 ('b') run first; Task 3 queues. Task 1 hooks its own\n\
         // returned promise before `withSlot` awaits it, queuing a microtask that runs right\n\
         // after `withSlot`'s `finally { release(slot) }` and before Task 3 resumes. Task 4\n\
         // calls `withSlot` in that window and must still queue behind Task 3 under cap 2.\n\
         let t4\n\
         const t1 = withSlot(slot => {\n\
           active++\n\
           if (active > peak) peak = active\n\
           order.push('start:t1:' + slot)\n\
           const p = shell({ command: 'c1:' + slot }).then(res => {\n\
             order.push('end:t1:' + slot)\n\
             active--\n\
             return ['t1', slot, res.stdout]\n\
           })\n\
           p.then(() => {\n\
             Promise.resolve().then(() => {\n\
               order.push('arrive:t4')\n\
               t4 = run('t4', 'c4')\n\
             })\n\
           })\n\
           return p\n\
         })\n\
         const t2 = run('t2', 'c2')\n\
         const t3 = run('t3', 'c3')\n\
         const [r1, r2, r3] = await Promise.all([t1, t2, t3])\n\
         const r4 = await t4\n\
         // Once both slots are free, the next task gets 'a'.\n\
         const afterIdle = await withSlot(slot => slot)\n\
         // Counted pool passes zero-based indices.\n\
         const counted = pool(2)\n\
         const indices = await Promise.all([\n\
           counted(async i => { await shell({ command: 'n' + i }); return i }),\n\
           counted(async i => { await shell({ command: 'n' + i }); return i }),\n\
           counted(async i => { await shell({ command: 'n' + i }); return i }),\n\
         ])\n\
         // Sync and async throws reject only that withSlot call and release the slot.\n\
         const one = pool(1)\n\
         const syncErr = await one(() => { throw new Error('sync boom') }).catch(e => e.message)\n\
         const asyncErr = await one(async () => { await shell({ command: 'boom' }) }).catch(e => e.cause)\n\
         const recovered = await one(i => 'slot-' + i)\n\
         return { peak, r1, r2, r3, r4, order, afterIdle, indices, syncErr, asyncErr, recovered }";
    let answers = vec![
        ok("1"),
        ok("2"),
        ok("3"),
        ok("4"),
        ok("n0"),
        ok("n1"),
        ok("n2"),
        exit(9),
    ];
    let run_one = answered(script_body, answers.clone());
    let run_two = answered(script_body, answers);
    assert_eq!(
        run_one.calls, run_two.calls,
        "second replay must number pool calls identically"
    );
    assert_eq!(
        run_one.end,
        returned(json!({
            "peak": 2,
            "r1": ["t1", "a", "1"],
            "r2": ["t2", "b", "2"],
            "r3": ["t3", "a", "3"],
            "r4": ["t4", "b", "4"],
            "order": [
                "start:t1:a",
                "start:t2:b",
                "end:t1:a",
                "arrive:t4",
                "start:t3:a",
                "end:t2:b",
                "start:t4:b",
                "end:t3:a",
                "end:t4:b",
            ],
            "afterIdle": "a",
            "indices": [0, 1, 0],
            "syncErr": "sync boom",
            "asyncErr": "exit",
            "recovered": "slot-0",
        }))
    );

    // Out-of-order release (slot 1 freed before slot 0) still hands slot 0 first once both are
    // free.
    let list_order = answered(
        "const w = pool(['first', 'second'])\n\
         const p1 = w(async s => { await shell({ command: s }); return s })\n\
         const p2 = w(async s => { await shell({ command: s }); return s })\n\
         await Promise.all([p1, p2])\n\
         return await w(s => s)",
        vec![],
    );
    let calls = list_order.calls;
    let out_of_order_log = Log::Recorded(vec![
        Line {
            number: calls[1].number,
            block: calls[1].block,
            digest: calls[1].digest.clone(),
            outcome: ok("second"),
        },
        Line {
            number: calls[0].number,
            block: calls[0].block,
            digest: calls[0].digest.clone(),
            outcome: ok("first"),
        },
    ]);
    let list_order_done = replay(&pass(
        &script(
            "const w = pool(['first', 'second'])\n\
             const p1 = w(async s => { await shell({ command: s }); return s })\n\
             const p2 = w(async s => { await shell({ command: s }); return s })\n\
             await Promise.all([p1, p2])\n\
             return await w(s => s)",
        ),
        &out_of_order_log,
    ))
    .unwrap();
    assert_eq!(list_order_done.end, returned(json!("first")));
}

#[test]
fn dag_runs_in_dependency_order_propagates_failures_and_refuses_bad_input() {
    let refusals = [
        ("'not-array', () => 1", "`dag`: takes a list of items"),
        ("[{ id: 'a' }], 'not-fn'", "`dag`: takes a lane function"),
        (
            "[{ id: 'a' }], () => 1, null",
            "`dag`: options must be an object with `id` and `after`",
        ),
        (
            "[{ id: 'a' }], () => 1, { extra: 1 }",
            "`dag`: the options take `id` and `after`, not `extra`",
        ),
        (
            "[{ id: 'a' }], () => 1, { id: 'x' }",
            "`dag`: `id` must be a function",
        ),
        (
            "[{ id: 'a' }], () => 1, { after: 'x' }",
            "`dag`: `after` must be a function",
        ),
        ("[{ id: 1 }], () => 1", "`dag`: item 1 has no text id"),
        ("[null], () => 1", "`dag`: item 1 has no text id"),
        (
            "[{ id: 'a' }, { id: 'a' }], () => 1",
            "`dag`: duplicate id `a`",
        ),
        (
            "[{ id: 'a', after: 'b' }], () => 1",
            "`dag`: `a` `after` is not a list",
        ),
        (
            "[{ id: 'a', after: ['missing'] }], () => 1",
            "`dag`: `a` depends on unknown id `missing`",
        ),
        (
            "[{ id: 'a', after: ['a'] }], () => 1",
            "`dag`: cycle involving `a`",
        ),
        (
            "[{ id: 'a', after: ['b'] }, { id: 'b', after: ['a'] }], () => 1",
            "`dag`: cycle involving `a`",
        ),
        (
            "[{ id: 'deploy', after: ['build'] }, { id: 'build', after: ['test'] }, { id: 'test', after: ['build'] }], () => 1",
            "`dag`: cycle involving `build`",
        ),
    ];
    let refusal_cases = refusals
        .iter()
        .map(|(args, _)| {
            format!(
                "async () => {{ try {{ await dag({args}); return 'ok' }} catch (e) {{ return e.message }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let refused = answered(
        &format!(
            "const out = []\nfor (const f of [{refusal_cases}]) out.push(await f())\nreturn out"
        ),
        Vec::new(),
    );
    let want_refusals: Vec<&str> = refusals.iter().map(|(_, msg)| *msg).collect();

    // A runnable root never makes a call when a cycle or unknown dependency fails validation.
    let no_start_on_bad = answered(
        "const errs = []\n\
         const callLane = item => shell({ command: item.id })\n\
         try {\n\
           await dag([\n\
             { id: 'root' },\n\
             { id: 'deploy', after: ['build'] },\n\
             { id: 'build', after: ['test'] },\n\
             { id: 'test', after: ['build'] },\n\
           ], callLane)\n\
         } catch (e) { errs.push(e.message) }\n\
         try {\n\
           await dag([{ id: 'root' }, { id: 'bad', after: ['missing'] }], callLane)\n\
         } catch (e) { errs.push(e.message) }\n\
         return errs",
        Vec::new(),
    );
    assert_eq!(
        (
            refused.calls.len(),
            refused.end,
            no_start_on_bad.calls.len(),
            no_start_on_bad.end,
        ),
        (
            0,
            returned(json!(want_refusals)),
            0,
            returned(json!([
                "`dag`: cycle involving `build`",
                "`dag`: `bad` depends on unknown id `missing`",
            ])),
        )
    );

    // Copying `items` happens before any selector runs, so an `id` selector that mutates the
    // list changes nothing `dag` runs.
    let selector_mutation = answered(
        "const items = [{ id: 'a' }, { id: 'b' }]\n\
         return await dag(items, item => item.id, {\n\
           id: item => {\n\
             if (item.id === 'a') {\n\
               items[1] = { id: 'mutated' }\n\
               items.push({ id: 'extra' })\n\
             }\n\
             return item.id\n\
           },\n\
         })",
        Vec::new(),
    );
    assert_eq!(selector_mutation.end, returned(json!(["a", "b"])));

    // Ordering, custom accessors read once, inputs copied whole, and `deps` in `after` order.
    let ok = |tag: &str| result(json!({ "code": 0, "stdout": tag, "output": "/tmp/d.log" }));
    let diamond_body = "let idReads = 0, afterReads = 0\n\
         const items = [\n\
           { name: 'd', needs: ['c', 'b'] },\n\
           { name: 'a' },\n\
           { name: 'b', needs: ['a'] },\n\
           { name: 'c', needs: ['a'] },\n\
         ]\n\
         const started = []\n\
         const out = await dag(items, async (item, deps) => {\n\
           started.push(item.name)\n\
           items.push({ name: 'ignored' })\n\
           if (item.needs) item.needs.push('bogus')\n\
           const res = await shell({ command: item.name })\n\
           return { name: item.name, out: res.stdout, deps: deps.map(d => d.name) }\n\
         }, {\n\
           id: item => { idReads++; return item.name },\n\
           after: item => { afterReads++; return item.needs ?? [] },\n\
         })\n\
         const empty = await dag([], () => 'x')\n\
         return { idReads, afterReads, started, out, empty }";
    let diamond_answers = vec![ok("A"), ok("B"), ok("C"), ok("D")];
    let diamond_one = answered(diamond_body, diamond_answers.clone());
    let diamond_two = answered(diamond_body, diamond_answers);
    assert_eq!(diamond_one.calls, diamond_two.calls);
    assert_eq!(
        diamond_one.end,
        returned(json!({
            "idReads": 4,
            "afterReads": 4,
            "started": ["a", "b", "c", "d"],
            "out": [
                { "name": "d", "out": "D", "deps": ["c", "b"] },
                { "name": "a", "out": "A", "deps": [] },
                { "name": "b", "out": "B", "deps": ["a"] },
                { "name": "c", "out": "C", "deps": ["a"] },
            ],
            "empty": [],
        }))
    );

    // Failure propagation: a dependent never starts, unrelated lanes settle, catching `dag`'s
    // throw leaves no unhandled rejection so the run ends `done`, and multiple failed deps pick
    // the first failed dependency in `after` order.
    let caught_fail = answered(
        "const started = []\n\
         const items = [\n\
           { id: 'join', after: ['second', 'first'] },\n\
           { id: 'first' },\n\
           { id: 'second' },\n\
           { id: 'side' },\n\
         ]\n\
         try {\n\
           await dag(items, async item => {\n\
             started.push(item.id)\n\
             return await shell({ command: item.id })\n\
           })\n\
           return 'unexpected'\n\
         } catch (failure) {\n\
           return { started, cause: failure.cause, code: failure.code, step: failure.step }\n\
         }",
        vec![exit(11), exit(22), ok("side")],
    );
    assert_eq!(
        (caught_fail.calls.len(), caught_fail.end),
        (
            3,
            returned(json!({
                "started": ["first", "second", "side"],
                "cause": "exit",
                "code": 22,
                "step": 2,
            })),
        )
    );

    // Transitive propagation: `a -> b -> c` with `a` failing never starts `b` or `c` and
    // surfaces `a`'s failure (even when `c` appears first in `items`).
    let transitive = answered(
        "const started = []\n\
         try {\n\
           await dag(\n\
             [{ id: 'c', after: ['b'] }, { id: 'b', after: ['a'] }, { id: 'a' }],\n\
             async item => {\n\
               started.push(item.id)\n\
               return await shell({ command: item.id })\n\
             },\n\
           )\n\
           return 'unexpected'\n\
         } catch (failure) {\n\
           return { started, cause: failure.cause, code: failure.code, step: failure.step }\n\
         }",
        vec![exit(17)],
    );
    assert_eq!(
        (transitive.calls.len(), transitive.end),
        (
            1,
            returned(json!({
                "started": ["a"],
                "cause": "exit",
                "code": 17,
                "step": 1,
            })),
        )
    );

    // Uncaught `dag` failure waits for unrelated lanes before failing with the first failure in
    // item order.
    let pending_body = "return await dag(\n\
         [{ id: 'a' }, { id: 'b', after: ['a'] }, { id: 'c' }],\n\
         item => shell({ command: item.id }),\n\
       )";
    let pending = answered(pending_body, vec![exit(3)]);
    let failed = answered(pending_body, vec![exit(3), ok("c")]);
    assert_eq!(
        (
            pending.calls.len(),
            pending.open,
            pending.end,
            failed.calls.len(),
            matches!(
                &failed.end,
                End::Failed(f) if f.cause == Cause::Exit && f.code == Some(3) && f.step == Some(1)
            ),
        ),
        (2, vec![2], End::Pending, 2, true)
    );
}

#[test]
fn parallel_pipeline_and_dag_ignore_replaced_array_iterator() {
    let body = "Array.prototype[Symbol.iterator] = function* () { yield 7 }\n\
                const par = await parallel([async () => 1, async () => 2])\n\
                const pipe = await pipeline([1, 2], async x => x + 1)\n\
                const graph = await dag(\n\
                  [{ id: 'a' }, { id: 'b', after: ['a'] }],\n\
                  async (item, deps) => item.id === 'a' ? 10 : deps[0] + 5,\n\
                )\n\
                const empty = await parallel([])\n\
                let threw = null\n\
                try { await parallel([async () => 1, async () => { throw 'boom' }]) }\n\
                catch (e) { threw = e }\n\
                return { par, pipe, graph, empty, threw }";
    assert_eq!(
        ran(body),
        returned(json!({
            "par": [1, 2],
            "pipe": [2, 3],
            "graph": [10, 15],
            "empty": [],
            "threw": "boom",
        }))
    );
}

#[test]
fn describe_formats_failures_errors_and_primitives_without_making_a_call() {
    let shell_failure = answered(
        "try { await shell({ command: 'false' }) }\n\
         catch (failure) {\n\
           const d = describe(failure)\n\
           return { described: d, hasStdout: Object.prototype.hasOwnProperty.call(d, 'stdout') }\n\
         }",
        vec![exit(2)],
    );
    let pure = answered(
        "const err = new Error('boom')\n\
         err.stdout = 'huge'\n\
         err.output = '/tmp/err.log'\n\
         return {\n\
           plainError: describe(new Error('plain')),\n\
           errorWithFields: describe(err),\n\
           keepsReason: describe({ reason: 'kept', message: 'ignored', stdout: 'drop', output: '/log' }),\n\
           text: describe('went wrong'),\n\
           nil: describe(null),\n\
           undef: describe(undefined),\n\
           num: describe(42),\n\
         }",
        Vec::new(),
    );
    assert_eq!(
        (shell_failure.end, pure.calls.len(), pure.end),
        (
            returned(json!({
                "described": {
                    "block": "shell",
                    "cause": "exit",
                    "reason": "the command exited 2",
                    "step": 1,
                    "code": 2,
                    "output": "/tmp/gate.log",
                },
                "hasStdout": false,
            })),
            0,
            returned(json!({
                "plainError": { "reason": "plain" },
                "errorWithFields": { "output": "/tmp/err.log", "reason": "boom" },
                "keepsReason": { "reason": "kept", "message": "ignored", "output": "/log" },
                "text": { "reason": "went wrong" },
                "nil": { "reason": "null" },
                "undef": { "reason": "undefined" },
                "num": { "reason": "42" },
            })),
        )
    );
}

#[test]
fn a_helper_file_larger_than_the_heap_cap_ends_the_pass_on_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let big = format!("export const big = '{}'\n", "x".repeat(3 * 1024 * 1024));
    fs::write(dir.path().join("big.js"), big).unwrap();
    let text = format!(
        "{META}\
         import {{ big }} from './big.js'\n\
         export default () => big.length\n"
    );
    let empty = Log::Answers(Vec::new());
    let replayed = replay(&Pass {
        caps: Caps {
            memory: 2 << 20,
            ..Caps::PASS
        },
        dir: Some(dir.path()),
        ..pass(&text, &empty)
    })
    .unwrap_or_else(|e| panic!("expected cap end, got load error: {e}"));
    assert_eq!(
        replayed.end,
        End::Failed(pass_failure(
            Cause::Invalid,
            "the script passed the 2 MiB memory cap of one pass".to_owned(),
            None,
        ))
    );
}

#[test]
fn sleep_is_a_call_with_a_for_object_and_validates_its_duration() {
    let replay = answered(
        "const slept = await sleep('15m')\n\
         const tried = []\n\
         for (const call of [() => sleep(), () => sleep(5), () => sleep({ for: '15m' }), () => sleep('soon'), () => sleep(''), () => sleep('366d')]) {\n\
           try { await call() } catch (failure) { tried.push([failure.block, failure.cause, failure.step, failure.reason]) }\n\
         }\n\
         return [slept, tried]",
        vec![result(json!(null))],
    );
    assert_eq!(
        replay.calls,
        vec![Call {
            number: 1,
            block: BlockName::Sleep,
            object: json!({ "for": "15m" }),
            digest: digest(BlockName::Sleep, &json!({ "for": "15m" })),
            parent: None,
            phase: None,
        }]
    );
    let End::Returned(Value::Array(parts)) = replay.end else {
        panic!("expected Returned array, got {:?}", replay.end);
    };
    assert_eq!(parts[0], json!(null));
    let tried = parts[1].as_array().expect("tried array");
    assert_eq!(tried.len(), 6, "{tried:?}");
    for entry in tried {
        assert_eq!(entry[0], json!("sleep"), "{entry}");
        assert_eq!(entry[1], json!("invalid"), "{entry}");
        assert_eq!(entry[2], json!(null), "{entry}");
        assert!(!entry[3].as_str().unwrap_or("").is_empty(), "{entry}");
    }
    assert!(
        tried[3][3].as_str().unwrap().contains("`for`")
            && tried[4][3].as_str().unwrap().contains("`for`")
            && tried[5][3].as_str().unwrap().contains("365d"),
        "{tried:?}"
    );
}

#[test]
fn settled_workflow_call_captures_value_at_settle_not_later_parent_mutation() {
    let body = "const r = await workflow({ script: 'export default () => ({ a: 1 })' })\n\
                r.extra = 1\n\
                return r";
    let got = called(body, Vec::new(), reading(&[]));
    assert_eq!(got.end, returned(json!({ "a": 1, "extra": 1 })));
    assert_eq!(
        got.called,
        vec![(1, End::Returned(json!({ "a": 1 })))],
        "display value must reflect what the child returned at settle, without parent mutation"
    );
}

#[test]
fn thrown_failure_with_zero_or_unmade_step_clears_step() {
    let zero = ran("throw { block: 'shell', cause: 'exit', reason: 'boom', step: 0 }");
    assert!(
        matches!(&zero, End::Failed(f) if f.reason == "boom" && f.step.is_none()),
        "step 0 must be cleared: {zero:#?}"
    );
    let high = ran("throw { block: 'shell', cause: 'exit', reason: 'boom', step: 99 }");
    assert!(
        matches!(&high, End::Failed(f) if f.reason == "boom" && f.step.is_none()),
        "unmade step 99 must be cleared: {high:#?}"
    );
    // A step the run actually made stays intact, while one past the call count is cleared.
    let made_step = replay(&pass(
        &script("await now()\nthrow { block: 'shell', cause: 'exit', reason: 'boom', step: 1 }"),
        &Log::Answers(vec![result(json!(1))]),
    ))
    .unwrap();
    assert!(
        matches!(&made_step.end, End::Failed(f) if f.step == Some(1)),
        "real step 1 must be preserved: {:#?}",
        made_step.end
    );
    let past_made = replay(&pass(
        &script("await now()\nthrow { block: 'shell', cause: 'exit', reason: 'boom', step: 2 }"),
        &Log::Answers(vec![result(json!(1))]),
    ))
    .unwrap();
    assert!(
        matches!(&past_made.end, End::Failed(f) if f.step.is_none()),
        "unmade step 2 past 1 call must be cleared: {:#?}",
        past_made.end
    );
}

#[test]
fn undefined_properties_are_omitted_from_block_calls_and_their_digests() {
    let dir = tempfile::tempdir().unwrap();
    let reader = reading(&[]);
    let run_case = |body: &str, log: &Log, with_dir: bool, with_reader: bool| {
        let text = script(body);
        replay(&Pass {
            dir: with_dir.then_some(dir.path()),
            reader: with_reader.then(|| Rc::clone(&reader)),
            ..pass(&text, log)
        })
        .unwrap_or_else(|error| panic!("{error}"))
    };

    let agent_answer = result(json!({ "report": "ok", "handle": "reviewer" }));
    let team_answer = result(json!({ "report": "done" }));
    let shell_answer = result(json!({ "code": 0, "stdout": "ok\n", "output": "/tmp/out.log" }));
    let watch_answer = result(json!({ "readings": { "ci": "passed" } }));
    let schedule_answer = result(json!({ "id": "b1" }));
    let check_answer = result(json!({
        "code": 0,
        "stdout": "{\"outcome\":\"pass\"}\n",
        "output": "/tmp/check.log",
    }));
    let cases_answer = result(json!({ "readings": { "ci": "failed" } }));

    struct Case<'a> {
        label: &'a str,
        omitted: &'a str,
        with_undefined: &'a str,
        answers: Vec<Outcome>,
        with_dir: bool,
        with_reader: bool,
    }

    let table = [
        Case {
            label: "agent",
            omitted: "return await agent({ profile: 'reviewer', prompt: 'check' })",
            with_undefined: "return await agent({ profile: 'reviewer', prompt: 'check', description: undefined, name: undefined, model: undefined, effort: undefined, harness: undefined, agent: undefined, worktree: undefined, existing: undefined, cwd: undefined, stay: undefined, schema: undefined, timeout: undefined, report: undefined, bogus: undefined })",
            answers: vec![agent_answer],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "team",
            omitted: "return await team({ team: 'dev', prompt: 'ship', worktree: 'feat-x' })",
            with_undefined: "return await team({ team: 'dev', prompt: 'ship', worktree: 'feat-x', existing: undefined, description: undefined, timeout: undefined, report: undefined, bogus: undefined })",
            answers: vec![team_answer],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "shell",
            omitted: "return await shell({ command: 'echo ok' })",
            with_undefined: "return await shell({ command: 'echo ok', label: undefined, input: undefined, on: undefined, check_in: undefined, cwd: undefined, timeout: undefined, bogus: undefined })",
            answers: vec![shell_answer.clone()],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "watch",
            omitted: "return await watch({ when: 'ci=passed' })",
            with_undefined: "return await watch({ when: 'ci=passed', label: undefined, check_in: undefined, cwd: undefined, timeout: undefined, bogus: undefined })",
            answers: vec![watch_answer],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "workflow",
            omitted: "return await workflow({ script: \"export default () => args === undefined ? 'omitted' : args\" })",
            with_undefined: "return await workflow({ script: \"export default () => args === undefined ? 'omitted' : args\", name: undefined, path: undefined, args: undefined, worktree: undefined, cwd: undefined, timeout: undefined, max_launches: undefined, give_up: undefined, skip_capacity: undefined, detach: undefined, bogus: undefined })",
            answers: Vec::new(),
            with_dir: false,
            with_reader: true,
        },
        Case {
            label: "schedule shell",
            omitted: "return await schedule({ name: 'nightly', trigger: 'at', value: '30m', tool: 'shell', arguments: { command: 'echo ok' } })",
            with_undefined: "return await schedule({ name: 'nightly', trigger: 'at', value: '30m', tool: 'shell', arguments: { command: 'echo ok', label: undefined, cwd: undefined, timeout: undefined, input: undefined, on: undefined, check_in: undefined, worktree: undefined, bogus: undefined }, for: undefined, repeat: undefined, worktree: undefined, overlap: undefined, on: undefined, max_strikes: undefined, bogus: undefined })",
            answers: vec![schedule_answer.clone()],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "schedule agent",
            omitted: "return await schedule({ name: 'triage', trigger: 'when', value: 'ci=failed', tool: 'agent', arguments: { profile: 'reviewer', prompt: 'look' } })",
            with_undefined: "return await schedule({ name: 'triage', trigger: 'when', value: 'ci=failed', tool: 'agent', arguments: { profile: 'reviewer', prompt: 'look', description: undefined, name: undefined, model: undefined, effort: undefined, harness: undefined, agent: undefined, worktree: undefined, existing: undefined, cwd: undefined, stay: undefined, schema: undefined, timeout: undefined, report: undefined, bogus: undefined }, for: undefined, repeat: undefined, worktree: undefined, overlap: undefined, on: undefined, max_strikes: undefined, bogus: undefined })",
            answers: vec![schedule_answer],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "check",
            omitted: "return await check('checks/gate.py', ['run'], { outcomes: ['pass'] })",
            with_undefined: "return await check('checks/gate.py', ['run'], { outcomes: ['pass'], command: undefined, label: undefined, input: undefined, cwd: undefined, timeout: undefined, bogus: undefined })",
            answers: vec![check_answer.clone()],
            with_dir: true,
            with_reader: false,
        },
        Case {
            label: "check inherited command",
            omitted: "return await check('checks/gate.py', ['run'], { outcomes: ['pass'] })",
            with_undefined: "const opts = Object.create({ command: 'echo inherited' }); opts.outcomes = ['pass']; return await check('checks/gate.py', ['run'], opts)",
            answers: vec![check_answer],
            with_dir: true,
            with_reader: false,
        },
        Case {
            label: "cases",
            omitted: "return await cases([{ when: 'ci=pending' }, { when: 'ci=failed', outcome: 'red' }])",
            with_undefined: "return await cases([{ when: 'ci=pending', outcome: undefined, bogus: undefined }, { when: 'ci=failed', outcome: 'red', for: undefined, bogus: undefined }], { label: undefined, cwd: undefined, timeout: undefined, bogus: undefined })",
            answers: vec![cases_answer],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "poll",
            omitted: "let n = 0; return await poll(async () => (await shell({ command: 'probe ' + (++n) })).stdout, { until: out => out === 'ok', every: '5m' })",
            with_undefined: "let n = 0; return await poll(async () => (await shell({ command: 'probe ' + (++n) })).stdout, { until: out => out === 'ok', every: '5m', timeout: undefined, bogus: undefined })",
            answers: vec![
                result(json!({ "code": 0, "stdout": "wait", "output": "/tmp/p1.log" })),
                result(json!(null)),
                result(json!({ "code": 0, "stdout": "ok", "output": "/tmp/p2.log" })),
            ],
            with_dir: false,
            with_reader: false,
        },
        Case {
            label: "dag",
            omitted: "return await dag([{ id: 'a' }], async item => (await shell({ command: 'run ' + item.id })).stdout)",
            with_undefined: "return await dag([{ id: 'a' }], async item => (await shell({ command: 'run ' + item.id })).stdout, { id: undefined, after: undefined, bogus: undefined })",
            answers: vec![shell_answer.clone()],
            with_dir: false,
            with_reader: false,
        },
    ];

    for case in &table {
        let omitted = run_case(
            case.omitted,
            &Log::Answers(case.answers.clone()),
            case.with_dir,
            case.with_reader,
        );
        let with_undefined = run_case(
            case.with_undefined,
            &Log::Answers(case.answers.clone()),
            case.with_dir,
            case.with_reader,
        );
        assert!(
            !omitted.calls.is_empty(),
            "{}: expected at least one recorded call",
            case.label
        );
        assert!(
            matches!(omitted.end, End::Returned(_)),
            "{}: expected Returned, got {:?}",
            case.label,
            omitted.end
        );
        assert_eq!(
            (&with_undefined.calls, &with_undefined.end),
            (&omitted.calls, &omitted.end),
            "{}: undefined properties must record the same call object and digest as omitted",
            case.label
        );
        let lines: Vec<Line> = omitted
            .calls
            .iter()
            .zip(case.answers.iter().cloned())
            .map(|(call, outcome)| Line {
                number: call.number,
                block: call.block,
                digest: call.digest.clone(),
                outcome,
            })
            .collect();
        let replayed = run_case(
            case.with_undefined,
            &Log::Recorded(lines),
            case.with_dir,
            case.with_reader,
        );
        assert_eq!(
            replayed.end, omitted.end,
            "{}: undefined form must replay over the omitted form's recorded log",
            case.label
        );
    }

    // Edges: required field set to `undefined` reads as missing; `null` is not omitted
    // (`existing: null` is refused); a non-`undefined` unknown key is still refused.
    let refused_edges = answered(
        "const tried = []\n\
         for (const call of [\n\
           () => agent({ profile: 'reviewer', prompt: undefined }),\n\
           () => shell({ command: undefined }),\n\
           () => agent({ profile: 'reviewer', prompt: 'check', existing: null }),\n\
           () => team({ team: 'dev', prompt: 'ship', worktree: 'feat-x', existing: null }),\n\
           () => schedule({ name: 'triage', trigger: 'when', value: 'ci=failed', tool: 'agent', arguments: { profile: 'reviewer', prompt: 'look', existing: null } }),\n\
           () => agent({ profile: 'reviewer', prompt: 'check', bogus: 1 }),\n\
         ]) {\n\
           try { await call(); tried.push(['accepted']) }\n\
           catch (failure) { tried.push([failure.block, failure.cause, failure.step ?? null, failure.reason]) }\n\
         }\n\
         return tried",
        Vec::new(),
    );
    assert!(refused_edges.calls.is_empty(), "{:?}", refused_edges.calls);
    let End::Returned(Value::Array(tried)) = refused_edges.end else {
        panic!("expected Returned array, got {:?}", refused_edges.end);
    };
    assert_eq!(tried.len(), 6, "{tried:?}");
    let edge_checks: &[(&str, &str, bool)] = &[
        ("agent", "missing field `prompt`", true),
        ("shell", "missing field `command`", true),
        ("agent", "invalid type: null, expected a boolean", true),
        ("team", "invalid type: null, expected a boolean", true),
        (
            "schedule",
            "`arguments`: invalid type: null, expected a boolean",
            true,
        ),
        ("agent", "unknown field `bogus`, expected one of ", false),
    ];
    for (entry, (block, want, exact)) in tried.iter().zip(edge_checks) {
        let reason = entry[3].as_str().unwrap_or("");
        assert_eq!(
            (&entry[0], &entry[1], &entry[2]),
            (&json!(block), &json!("invalid"), &json!(null)),
            "unexpected failure shape: {entry}"
        );
        if *exact {
            assert_eq!(reason, *want, "unexpected refusal reason for {block}");
        } else {
            assert!(
                reason.starts_with(want),
                "expected reason starting with {want:?}, got {reason:?}"
            );
        }
    }

    // Helper refusals: non-`undefined` unknown keys (including `null`), non-`undefined` `command`
    // on `check`, and required fields set to `undefined` are still refused before any call.
    let helper_refusal_cases = [
        (
            "check('checks/gate.py', [], { outcomes: ['ok'], command: null })",
            "`check`: options do not take `command`",
        ),
        (
            "check('checks/gate.py', [], { outcomes: ['ok'], command: 'echo x' })",
            "`check`: options do not take `command`",
        ),
        (
            "check('checks/gate.py', [], { outcomes: undefined })",
            "`check`: `outcomes` must be a list of one or more text names",
        ),
        (
            "cases([{ when: 'ci=failed', outcome: 'red', bogus: 1 }])",
            "`cases`: case 1 takes `when`, `outcome`, and `for`, not `bogus`",
        ),
        (
            "cases([{ when: 'ci=failed', outcome: 'red' }], { bogus: null })",
            "`cases`: the options take `label`, `cwd`, and `timeout`, not `bogus`",
        ),
        (
            "cases([{ when: undefined, outcome: 'red' }])",
            "`cases`: case 1 has no `when` condition",
        ),
        (
            "poll(() => 1, { until: () => true, every: '5m', bogus: 1 })",
            "`poll`: the options take `until`, `every`, and `timeout`, not `bogus`",
        ),
        (
            "poll(() => 1, { until: () => true, every: '5m', bogus: null })",
            "`poll`: the options take `until`, `every`, and `timeout`, not `bogus`",
        ),
        (
            "poll(() => 1, { until: undefined, every: '5m' })",
            "`poll`: `until` must be a function",
        ),
        (
            "dag([{ id: 'a' }], () => 1, { bogus: 1 })",
            "`dag`: the options take `id` and `after`, not `bogus`",
        ),
        (
            "dag([{ id: 'a' }], () => 1, { bogus: null })",
            "`dag`: the options take `id` and `after`, not `bogus`",
        ),
    ];
    let helper_refusal_body = helper_refusal_cases
        .iter()
        .map(|(call, _)| {
            format!("async () => {{ try {{ await {call}; return 'accepted' }} catch (e) {{ return e.message }} }}")
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let helper_refused = run_case(
        &format!(
            "const out = []\nfor (const one of [{helper_refusal_body}]) out.push(await one())\nreturn out"
        ),
        &Log::Answers(Vec::new()),
        true,
        false,
    );
    let expected_helper_refusals: Vec<&str> =
        helper_refusal_cases.iter().map(|(_, m)| *m).collect();
    assert_eq!(
        (helper_refused.calls, helper_refused.end),
        (Vec::new(), returned(json!(expected_helper_refusals)))
    );

    // `null` on an optional field stays in the recorded object and changes its digest.
    let shell_omitted = answered(
        "return await shell({ command: 'echo ok' })",
        vec![shell_answer.clone()],
    );
    let shell_null = answered(
        "return await shell({ command: 'echo ok', label: null })",
        vec![shell_answer],
    );
    assert_ne!(shell_null.calls[0].digest, shell_omitted.calls[0].digest);
    assert_eq!(
        objects(shell_null).0,
        vec![json!({ "command": "echo ok", "label": null })]
    );

    // An `undefined` list item becomes `null`, while an `undefined` property on a nested object
    // disappears.
    let list_replay = called(
        "const plain = await workflow({ script: 'export default () => args', args: [1, undefined] })\n\
         const nested = await workflow({ script: 'export default () => args', args: [1, undefined, { a: undefined, b: 2 }] })\n\
         return { plain, nested }",
        Vec::new(),
        reader,
    );
    assert_eq!(
        list_replay.calls[0].object["args"],
        json!([1, null]),
        "list item undefined becomes null in call object"
    );
    assert_eq!(
        list_replay.calls[1].object["args"],
        json!([1, null, { "b": 2 }]),
        "nested object undefined property is dropped while list item becomes null"
    );
    assert_eq!(
        list_replay.end,
        returned(json!({ "plain": [1, null], "nested": [1, null, { "b": 2 }] }))
    );
}

#[test]
fn replayed_agent_call_with_retired_agent_key_halts_even_when_caught_while_new_call_is_catchable() {
    use crate::harness::block::digest;

    let script_src = script(
        "try {\n\
           await agent({ profile: 'coder', agent: 'claude', prompt: 'hi' })\n\
           return 'ran'\n\
         } catch (e) {\n\
           return [e.cause, e.step, e.reason]\n\
         }",
    );

    // New call (empty log): catchable `invalid` taking no step number, naming `harness` and
    // `model`.
    let fresh = replay(&pass(&script_src, &Log::Recorded(Vec::new()))).unwrap();
    assert_eq!(fresh.calls, []);
    match &fresh.end {
        End::Returned(val) => {
            assert_eq!(val[0], json!("invalid"), "{val}");
            assert_eq!(val[1], json!(null), "{val}");
            let reason = val[2].as_str().unwrap_or_default();
            assert!(
                reason.contains("`harness` with `model`")
                    && reason.contains("a harness needs a model"),
                "new call refusal: {reason}"
            );
        }
        other => panic!("expected caught invalid for new call, got {other:#?}"),
    }

    // Replayed call (logged at step 1 with old digest): halts outside `try/catch` naming
    // `harness`, `model`, and `rimz workflow resume`.
    let old_object = json!({ "profile": "coder", "agent": "claude", "prompt": "hi" });
    let logged = Log::Recorded(vec![Line {
        number: 1,
        block: BlockName::Agent,
        digest: digest(BlockName::Agent, &old_object),
        outcome: result(json!({ "report": "ok", "handle": "@coder" })),
    }]);
    let replayed = replay(&pass(&script_src, &logged)).unwrap();
    match &replayed.end {
        End::Failed(failure) => {
            assert_eq!(failure.cause, Cause::Replay, "{failure:#?}");
            assert_eq!(failure.step, Some(1), "{failure:#?}");
            assert!(
                failure.reason.contains("`harness` and `model`")
                    && failure.reason.contains("a harness needs a model")
                    && failure.reason.contains("rimz workflow resume"),
                "replayed halt reason: {}",
                failure.reason
            );
        }
        other => panic!("expected replay halt outside catch, got {other:#?}"),
    }
}

#[test]
fn open_retired_agent_call_halts_replay_without_marking_open_steps_answered() {
    use crate::harness::block::digest;

    // Step 1 is still open (retired `agent` key) while sibling step 2 has already answered.
    let fanout_src = script(
        "const [a, b] = await Promise.all([\n\
           agent({ profile: 'a', agent: 'claude', prompt: 'p1' }).catch(e => ['caught', e.cause, e.reason]),\n\
           agent({ profile: 'b', agent: 'claude', prompt: 'p2' }).catch(e => ['caught', e.cause, e.reason]),\n\
         ])\n\
         return [a, b]",
    );
    let obj_1 = json!({ "profile": "a", "agent": "claude", "prompt": "p1" });
    let obj_2 = json!({ "profile": "b", "agent": "claude", "prompt": "p2" });
    let logged = Log::Recorded(vec![Line {
        number: 2,
        block: BlockName::Agent,
        digest: digest(BlockName::Agent, &obj_2),
        outcome: result(json!({ "report": "b-done", "handle": "@b" })),
    }]);
    let open = BTreeMap::from([(1, (BlockName::Agent, digest(BlockName::Agent, &obj_1)))]);
    let halted = replay(&Pass {
        open: Some(&open),
        ..pass(&fanout_src, &logged)
    })
    .unwrap();
    match &halted.end {
        End::Failed(failure) => {
            assert_eq!(failure.cause, Cause::Replay, "{failure:#?}");
            assert_eq!(failure.step, Some(1), "{failure:#?}");
            assert!(
                failure.reason.contains("`harness` and `model`")
                    && failure.reason.contains("a harness needs a model")
                    && failure.reason.contains("rimz workflow resume"),
                "open retired-agent halt reason: {}",
                failure.reason
            );
        }
        other => panic!("expected Cause::Replay halt on open step 1, got {other:#?}"),
    }

    // A normal (non-retired) open step must not be treated as answered or digest-checked by the
    // normal log-mismatch branch.
    let normal_src = script(
        "const a = await agent({ profile: 'a', prompt: 'edited' })\n\
         return a.report",
    );
    let other_open = BTreeMap::from([(
        1,
        (
            BlockName::Agent,
            digest(
                BlockName::Agent,
                &json!({ "profile": "a", "prompt": "original" }),
            ),
        ),
    )]);
    let empty_log = Log::Recorded(Vec::new());
    let pending = replay(&Pass {
        open: Some(&other_open),
        ..pass(&normal_src, &empty_log)
    })
    .unwrap();
    assert_eq!(
        (pending.end, pending.open, pending.used),
        (End::Pending, vec![1], 0)
    );
}
