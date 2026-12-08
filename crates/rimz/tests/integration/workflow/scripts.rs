//! `rimz workflow try`: the example workflows walked over answers written by hand, and the
//! refusals and caps of the script engine in the real binary.

use super::*;

/// Run `rimz workflow try` on a fixture workflow over one of its `tries/` answers files.
fn walk(name: &str, args: Option<&str>, answers: &str) -> (Vec<String>, String) {
    let env = Env::new();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/workflows")
        .join(name);
    let mut command = env.rimz();
    command.arg("workflow").arg("try").arg(&dir);
    if let Some(args) = args {
        command.args(["--args", args]);
    }
    let output = command
        .arg("--answers")
        .arg(dir.join("tries").join(format!("{answers}.jsonl")))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = stdout
        .lines()
        .filter(|line| line.starts_with(|char: char| char.is_ascii_digit()))
        .map(str::to_owned)
        .collect();
    let end = stdout.lines().last().unwrap_or_default().to_owned();
    (calls, end)
}

/// The condition `cases` watches for land's `FORGE`: an outcome case while the queued case, which
/// waits, does not read true.
const FORGE: &str = "(pr=merged) || (pr=closed) || (pr=open && pr.queue=dequeued) || ((pr=open && pr.mergeable=conflicting) && !(pr=open && pr.queue=queued)) || ((pr=open && ci=failed) && !(pr=open && pr.queue=queued)) || ((pr=open && ci=passed && pr.queue=none) && !(pr=open && pr.queue=queued))";

/// The condition land's hold watches: the PR no longer reads unqueued, its case false or a case
/// before it true.
const BROKEN: &str = "!((pr=open && ci=passed && pr.queue=none) && !((pr=merged) || (pr=closed) || (pr=open && pr.queue=dequeued) || (pr=open && pr.queue=queued) || (pr=open && pr.mergeable=conflicting) || (pr=open && ci=failed)))";

/// A walk of land with its two long conditions named.
fn land(answers: &str) -> (Vec<String>, String) {
    let (calls, end) = walk("land", None, answers);
    let calls = calls
        .into_iter()
        .map(|call| call.replace(BROKEN, "BROKEN").replace(FORGE, "FORGE"))
        .collect();
    (calls, end)
}

#[test]
fn land_repairs_a_red_gate_and_lands() {
    let (calls, end) = land("red-gate");
    assert_eq!(
        calls,
        [
            "1 shell \"$RIMZ_WORKFLOW_FILES\"/checks/team.py close",
            "2 shell \"$RIMZ_WORKFLOW_FILES\"/checks/send.py",
            "3 now",
            "4 watch FORGE (timeout 259200s)",
            "5 agent fixer",
            "6 shell \"$RIMZ_WORKFLOW_FILES\"/checks/send.py resend",
            "7 now",
            "8 watch FORGE (timeout 259200s)",
            "9 shell cargo clean",
            "10 shell \"$RIMZ_WORKFLOW_FILES\"/checks/notes.py sift",
        ]
    );
    assert_eq!(end, r#"returns {"pr":"merged"}"#);
}

/// A green PR that stays unqueued through the hold counts once the forge reads it again. Each
/// round's watches share its 3-day deadline, and the hold gets its whole 30 minutes.
#[test]
fn land_holds_a_green_pr_then_reads_the_forge_again_before_the_fixer_goes() {
    let (calls, end) = land("held");
    assert_eq!(
        calls,
        [
            "1 shell \"$RIMZ_WORKFLOW_FILES\"/checks/team.py close",
            "2 shell \"$RIMZ_WORKFLOW_FILES\"/checks/send.py",
            "3 now",
            "4 watch FORGE (timeout 259200s)",
            "5 now",
            "6 watch BROKEN (timeout 30m)",
            "7 now",
            "8 watch FORGE (timeout 257340s)",
            "9 agent fixer",
            "10 shell \"$RIMZ_WORKFLOW_FILES\"/checks/send.py resend",
            "11 now",
            "12 watch FORGE (timeout 259200s)",
            "13 shell cargo clean",
            "14 shell \"$RIMZ_WORKFLOW_FILES\"/checks/notes.py sift",
        ]
    );
    assert_eq!(end, r#"returns {"pr":"merged"}"#);
}

/// A PR merged mid-hold can still read green and unqueued, so the hold breaks on the earlier
/// case and no fixer goes to the merged PR.
#[test]
fn land_sends_no_fixer_to_a_pr_merged_mid_hold() {
    let (calls, end) = land("merged-mid-hold");
    assert_eq!(
        calls,
        [
            "1 shell \"$RIMZ_WORKFLOW_FILES\"/checks/team.py close",
            "2 shell \"$RIMZ_WORKFLOW_FILES\"/checks/send.py",
            "3 now",
            "4 watch FORGE (timeout 259200s)",
            "5 now",
            "6 watch BROKEN (timeout 30m)",
            "7 now",
            "8 watch FORGE (timeout 258480s)",
            "9 shell cargo clean",
            "10 shell \"$RIMZ_WORKFLOW_FILES\"/checks/notes.py sift",
        ]
    );
    assert_eq!(end, r#"returns {"pr":"merged"}"#);
}

/// A hold that breaks on a red CI reads the forge from the top, and the fixer goes to the red PR.
#[test]
fn land_repairs_a_pr_whose_hold_broke_on_a_red_ci() {
    let (calls, end) = land("broken-then-red");
    assert_eq!(
        calls,
        [
            "1 shell \"$RIMZ_WORKFLOW_FILES\"/checks/team.py close",
            "2 shell \"$RIMZ_WORKFLOW_FILES\"/checks/send.py",
            "3 now",
            "4 watch FORGE (timeout 259200s)",
            "5 now",
            "6 watch BROKEN (timeout 30m)",
            "7 now",
            "8 watch FORGE (timeout 258660s)",
            "9 agent fixer",
            "10 shell \"$RIMZ_WORKFLOW_FILES\"/checks/send.py resend",
            "11 now",
            "12 watch FORGE (timeout 259200s)",
            "13 shell cargo clean",
            "14 shell \"$RIMZ_WORKFLOW_FILES\"/checks/notes.py sift",
        ]
    );
    assert_eq!(end, r#"returns {"pr":"merged"}"#);
}

#[test]
fn land_lands_a_merged_pr() {
    let (calls, end) = walk("land", None, "clean");
    assert_eq!(calls.len(), 6, "{calls:?}");
    assert_eq!(end, r#"returns {"pr":"merged"}"#);
}

#[test]
fn ralph_replans_out_of_an_item() {
    let (calls, end) = walk("ralph", Some(r#"{"goal":"/goals/tokens"}"#), "replan");
    assert_eq!(
        calls,
        [
            "1 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py todo",
            "2 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py start",
            "3 agent opus",
            "4 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py gate",
            "5 agent judge",
            "6 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py todo",
            "7 agent fable",
            "8 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py todo",
            "9 agent judge",
            "10 agent opus",
        ]
    );
    assert_eq!(end, r#"returns {"outcome":"complete"}"#);
}

/// The condition `cases` watches for ralph's `PR`: an outcome case while no waiting case before
/// it, a queued PR or a pending CI, reads true.
const PR: &str = "(pr=merged) || (pr=closed) || ((pr=open && pr.queue=dequeued) && !(pr=open && pr.queue=queued)) || ((pr=open && pr.mergeable=conflicting) && !(pr=open && pr.queue=queued)) || ((pr=open && ci=failed) && !(pr=open && pr.queue=queued)) || ((pr=open && pr.review=changes_requested) && !(pr=open && pr.queue=queued) && !(ci=pending))";

/// A change request on the milestone's PR goes to a sweep, and the next look, with its own 7-day
/// deadline, reads the merge.
#[test]
fn ralph_sweeps_a_change_request_then_waits_for_the_merge() {
    let (calls, end) = walk("ralph", Some(r#"{"goal":"/goals/tokens"}"#), "swept");
    let calls: Vec<_> = calls.iter().map(|call| call.replace(PR, "PR")).collect();
    assert_eq!(
        calls,
        [
            "1 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py todo",
            "2 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py start",
            "3 agent opus",
            "4 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py gate",
            "5 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py changed",
            "6 agent judge",
            "7 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py pr",
            "8 now",
            "9 watch PR (timeout 604800s)",
            "10 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py trouble",
            "11 agent opus",
            "12 now",
            "13 watch PR (timeout 604800s)",
            "14 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py advance",
            "15 shell \"$RIMZ_WORKFLOW_FILES\"/checks/ralph.py todo",
            "16 agent judge",
            "17 agent opus",
        ]
    );
    assert_eq!(end, r#"returns {"outcome":"complete"}"#);
}

#[test]
fn ralph_reports_a_built_goal() {
    let (calls, end) = walk("ralph", Some(r#"{"goal":"/goals/tokens"}"#), "clean");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(end, r#"returns {"outcome":"complete"}"#);
}

#[test]
fn steward_halts_one_lane_and_the_other_goes_on() {
    let (calls, end) = walk(
        "steward",
        Some(r#"{"job":"/jobs/rename","batch":1}"#),
        "halted-lane",
    );
    assert_eq!(
        calls,
        [
            "1 shell \"$RIMZ_WORKFLOW_FILES\"/checks/steward.py lanes",
            "2 agent opus",
            "3 agent opus",
            "4 agent judge",
            "5 shell \"$RIMZ_WORKFLOW_FILES\"/checks/steward.py gate",
            "6 shell \"$RIMZ_WORKFLOW_FILES\"/checks/steward.py halt",
            "7 shell \"$RIMZ_WORKFLOW_FILES\"/checks/steward.py due",
            "8 agent opus",
        ]
    );
    assert_eq!(
        end,
        r#"returns {"halted":true,"lanes":[{"lane":"l1","units":{"u1":"halted"}},{"lane":"l2","units":{"u3":"landed"}}]}"#
    );
}

#[test]
fn steward_lands_every_unit() {
    let (calls, end) = walk(
        "steward",
        Some(r#"{"job":"/jobs/rename","batch":1}"#),
        "clean",
    );
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert_eq!(
        end,
        r#"returns {"halted":false,"lanes":[{"lane":"l1","units":{"u1":"landed"}}]}"#
    );
}

#[test]
fn review_change_merges_the_reviews_that_answered() {
    let (calls, end) = walk(
        "review-change",
        Some(r#"{"base":"origin/main"}"#),
        "failed-reviewer",
    );
    assert_eq!(
        calls,
        [
            "1 agent judge (correctness)",
            "2 agent judge (tests)",
            "3 agent judge (docs)",
            "4 agent judge (merge)",
            "5 agent opus",
            "6 shell cargo xtask check",
            "7 agent opus",
            "8 shell cargo xtask check",
        ]
    );
    assert_eq!(
        end,
        r#"returns {"blocking":["a test misses the empty case"],"found":"fix"}"#
    );
}

#[test]
fn review_change_returns_a_clean_review() {
    let (calls, end) = walk("review-change", Some(r#"{"base":"origin/main"}"#), "clean");
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(end, r#"returns {"blocking":[],"found":"clean"}"#);
}

/// The condition `cases` watches for babysit-pr's `PR`: an outcome case while a pending CI, which
/// waits, does not read true.
const BABYSIT: &str = "(pr=merged) || (pr=closed) || ((pr=open) && !(ci=pending))";

/// A red PR gets a sweeper, and after the merge a judge sends notes of an unknown shape to triage.
#[test]
fn babysit_pr_validates_then_sweeps_a_red_pr_and_triages_its_notes() {
    let env = Env::new();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/babysit-pr");
    let validated = env
        .rimz()
        .args(["workflow", "validate"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        validated.status.success()
            && text(&validated).contains(
                "babysit-pr: Sweeps a pull request until it merges, then triages the notes the \
                 team left"
            ),
        "{}",
        text(&validated)
    );

    let (calls, end) = walk("babysit-pr", None, "swept");
    let calls: Vec<_> = calls
        .iter()
        .map(|call| call.replace(BABYSIT, "PR"))
        .collect();
    assert_eq!(
        calls,
        [
            "1 now",
            "2 watch PR (timeout 172800s)",
            "3 agent sweeper",
            "4 now",
            "5 watch PR (timeout 172800s)",
            "6 shell \"$RIMZ_WORKFLOW_FILES\"/checks/notes.py",
            "7 agent haiku",
            "8 agent yagni",
            "9 shell \"$RIMZ_WORKFLOW_FILES\"/checks/notes.py",
        ]
    );
    assert_eq!(end, r#"returns {"notes":"ruled","pr":"merged"}"#);
}

/// The notes the third triage round closed are read once more before the walk gives up.
#[test]
fn babysit_pr_rules_the_notes_its_third_triage_closed() {
    let (calls, end) = walk("babysit-pr", None, "triaged");
    assert_eq!(calls.len(), 9, "{calls:?}");
    assert_eq!(end, r#"returns {"notes":"ruled","pr":"merged"}"#);
}

#[test]
fn babysit_pr_rules_a_merged_pr_with_no_open_notes() {
    let (calls, end) = walk("babysit-pr", None, "merged");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(end, r#"returns {"notes":"ruled","pr":"merged"}"#);
}

#[test]
fn fan_out_runs_dependent_units_across_a_slot_pool() {
    let (calls, end) = walk("fan-out", None, "clean");
    assert_eq!(
        calls,
        [
            "1 agent opus (a-slot-a)",
            "2 agent opus (b-slot-b)",
            "3 agent opus (c-slot-a)",
            "4 agent opus (d-slot-a)",
        ]
    );
    assert_eq!(
        end,
        r#"returns [{"deps":[],"id":"a","report":"a ok","slot":"slot-a"},{"deps":[],"id":"b","report":"b ok","slot":"slot-b"},{"deps":[],"id":"c","report":"c ok","slot":"slot-a"},{"deps":["a","c"],"id":"d","report":"d ok","slot":"slot-a"}]"#
    );
}

#[test]
fn fan_out_skips_dependents_of_a_failed_unit_and_finishes_the_rest() {
    let (calls, end) = walk("fan-out", None, "failed-unit");
    assert_eq!(
        calls,
        [
            "1 agent opus (a-slot-a)",
            "2 agent opus (b-slot-b)",
            "3 agent opus (c-slot-a)",
        ]
    );
    assert_eq!(end, "fails at call 1 (agent): died: worker died");
}

fn try_script(env: &Env, text: &str) -> std::process::Output {
    let script = env.project_root.join("script.js");
    fs::write(&script, text).unwrap();
    env.rimz()
        .args(["workflow", "try"])
        .arg(&script)
        .output()
        .unwrap()
}

/// The release allocator (jemalloc on Linux) also serves the engine's heap, whose cap holds.
#[test]
fn the_memory_cap_stops_an_allocating_script_in_the_binary() {
    let env = Env::new();
    let output = try_script(
        &env,
        "export const meta = { name: 'grow', description: 'Allocates until a cap stops it' }\n\
         export default async function () {\n\
           const kept = []\n\
           while (true) kept.push('x'.repeat(65536) + kept.length)\n\
         }\n",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(
        stdout,
        "grow: Allocates until a cap stops it\nfails: invalid: the script passed the 256 MiB memory cap of one pass\n"
    );
}

#[test]
fn a_script_that_cannot_load_exits_nonzero_with_its_line() {
    let env = Env::new();
    let cases = [
        (
            "top-return.js",
            "export const meta = { name: 'bad', description: 'Top return' }\nreturn 1\n",
            "line 2:",
            "export default async function () { ... }",
        ),
        (
            "no-default.js",
            "export const meta = { name: 'bad', description: 'No default' }\nconst x = 1\n",
            "export default async function () { ... }",
            "",
        ),
        (
            "non-fn.js",
            "export const meta = { name: 'bad', description: 'Non function' }\nexport default 42\n",
            "export default async function () { ... }",
            "",
        ),
    ];
    for (file, body, first, second) in cases {
        let script = env.project_root.join(file);
        fs::write(&script, body).unwrap();
        for sub in ["try", "validate"] {
            let output = env
                .rimz()
                .args(["workflow", sub])
                .arg(&script)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{sub} on {file}: {stderr}");
            assert!(
                stderr.contains(first) && stderr.contains(second),
                "{sub} on {file} expected `{first}` and `{second}`, got: {stderr}"
            );
            assert!(
                output.stdout.is_empty(),
                "{sub} on {file} stdout: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }

    // A bad import in the entry file names `workflow.js` once; one in a helper names both.
    let flow = env.project_root.join("bad-imports");
    fs::create_dir_all(flow.join("lib")).unwrap();
    let entry = flow.join("workflow.js");
    fs::write(
        &entry,
        "export const meta = { name: 'bad', description: 'Bad import' }\n\
         import { x } from './missing.js'\n\
         export default async function () { return x }\n",
    )
    .unwrap();
    let entry_prefix = format!(
        "{}: cannot import './missing.js': file does not exist",
        entry.display()
    );
    for sub in ["try", "validate"] {
        let output = env
            .rimz()
            .args(["workflow", sub])
            .arg(&flow)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{sub} entry import: {stderr}"
        );
        assert!(
            stderr.contains(&entry_prefix) && !stderr.contains("workflow.js: workflow.js:"),
            "{sub} entry import expected `{entry_prefix}` once, got: {stderr}"
        );
    }
    fs::write(
        flow.join("lib/bad.js"),
        "import { x } from './missing.js'\nexport const y = x\n",
    )
    .unwrap();
    fs::write(
        &entry,
        "export const meta = { name: 'bad', description: 'Bad helper import' }\n\
         import { y } from './lib/bad.js'\n\
         export default async function () { return y }\n",
    )
    .unwrap();
    let helper_prefix = format!(
        "{}: lib/bad.js: cannot import './missing.js': file does not exist",
        entry.display()
    );
    for sub in ["try", "validate"] {
        let output = env
            .rimz()
            .args(["workflow", sub])
            .arg(&flow)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{sub} helper import: {stderr}"
        );
        assert!(
            stderr.contains(&helper_prefix),
            "{sub} helper import expected `{helper_prefix}`, got: {stderr}"
        );
    }
}

#[test]
fn types_prints_the_declarations_of_a_scripts_globals() {
    let env = Env::new();
    let output = env.rimz().args(["workflow", "types"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(
        stdout.starts_with(
            "// The globals of a RimZ workflow script, printed by `rimz workflow types`.\n"
        ) && stdout.contains("declare function shell(block: Shell): Promise<ShellResult>;\n")
            && stdout.contains("declare function onCause<T>(")
            && stdout.contains("declare function pool(slots: number):")
            && stdout.contains("declare function dag<T>(")
            && stdout.contains("declare function check<O extends string = string>(")
            && stdout.contains("declare function poll<T>(")
            && !stdout.contains("declare namespace shell"),
        "{stdout}"
    );
}

/// The clock is a call the answers file answers, and the call answers run out at gets a template
/// of its answer: its result's fields, a watch's keys unread, and the failure form.
#[test]
fn try_answers_now_and_offers_a_template_for_the_call_it_waits_on() {
    let env = Env::new();
    let script = env.project_root.join("script.js");
    fs::write(
        &script,
        "export const meta = { name: 'wait', description: 'Waits on a PR' }\n\
         export default async function () {\n\
           const since = await now()\n\
           return [since, await watch({ when: 'pr=merged || ci=failed', timeout: '1h' })]\n\
         }\n",
    )
    .unwrap();
    let answers = env.project_root.join("answers.jsonl");
    fs::write(&answers, "{\"result\":1764268800000}\n").unwrap();
    let output = env
        .rimz()
        .args(["workflow", "try"])
        .arg(&script)
        .arg("--answers")
        .arg(&answers)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        stdout,
        "wait: Waits on a PR\n\
         1 now\n  answer 1764268800000\n\
         2 watch pr=merged || ci=failed (timeout 1h)\n  no answer\n\
         waits on call 2, the first with no answer; answer it with a line like one of these:\n\
         \x20 {\"result\":{\"readings\":{\"ci\":null,\"pr\":null}}}\n\
         \x20 {\"failure\":{\"cause\":\"...\"}}\n"
    );
}

/// A phase change and a log line print where the script made them, among its calls.
#[test]
fn try_prints_phase_changes_and_log_lines_among_the_calls() {
    let env = Env::new();
    let script = env.project_root.join("script.js");
    fs::write(
        &script,
        "export const meta = { name: 'gate', description: 'Gates a change' }\n\
         export default async function () {\n\
           phase('Gate')\n\
           const gate = await shell({ command: 'cargo xtask gate' })\n\
           phase('Gate')\n\
           phase('Fix')\n\
           log(`the gate exited ${gate.code}\\nsending the fixer`)\n\
           await shell({ command: 'cargo xtask fix' })\n\
           phase('Report')\n\
           return gate.code\n\
         }\n",
    )
    .unwrap();
    let answers = env.project_root.join("answers.jsonl");
    fs::write(
        &answers,
        "{\"result\":{\"code\":3}}\n{\"result\":{\"code\":0}}\n",
    )
    .unwrap();
    let output = env
        .rimz()
        .args(["workflow", "try"])
        .arg(&script)
        .arg("--answers")
        .arg(&answers)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        stdout,
        "gate: Gates a change\n\
         phase Gate\n\
         1 shell cargo xtask gate\n  answer {\"code\":3}\n\
         phase Fix\n\
         log the gate exited 3\n\
         log sending the fixer\n\
         2 shell cargo xtask fix\n  answer {\"code\":0}\n\
         phase Report\n\
         returns 3\n"
    );
}

/// A nested call reads its path against the directory of the script that makes it, as a run does,
/// and a table-format directory is refused with the sentence a run gives.
#[test]
fn try_reads_a_nested_call_against_its_callers_directory() {
    let env = Env::new();
    let flow = env.project_root.join("flow");
    let meta = "export const meta = { name: 'nest', description: 'Nests' }\n";
    fs::create_dir_all(flow.join("sub")).unwrap();
    fs::create_dir_all(flow.join("old")).unwrap();
    fs::write(flow.join("old/workflow.toml"), "").unwrap();
    fs::write(
        flow.join("workflow.js"),
        format!(
            "{meta}export default async function () {{\n\
               const old = await workflow({{ path: 'old' }}).catch(e => e.reason)\n\
               return [await workflow({{ path: 'sub/one.js' }}), old]\n\
             }}\n"
        ),
    )
    .unwrap();
    fs::write(
        flow.join("sub/one.js"),
        format!(
            "{meta}export default async function () {{ return await workflow({{ path: 'two.js' }}) }}\n"
        ),
    )
    .unwrap();
    fs::write(
        flow.join("sub/two.js"),
        format!("{meta}export default async function () {{ return 'two' }}\n"),
    )
    .unwrap();
    let output = env
        .rimz()
        .args(["workflow", "try"])
        .arg(&flow)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let table = flow.join("old/workflow.toml");
    let returned = serde_json::json!([
        "two",
        format!(
            "{} is a table-format workflow, a format RimZ no longer runs; write its steps as a \
             script in {} (`rimz workflow types` prints the globals a script calls)",
            table.display(),
            flow.join("old/workflow.js").display()
        )
    ]);
    assert!(
        stdout.ends_with(&format!("returns {returned}\n")),
        "{stdout}"
    );
}

fn try_with(env: &Env, args: &[&str]) -> std::process::Output {
    try_with_stdin(env, args, None)
}

fn try_with_stdin(env: &Env, args: &[&str], stdin: Option<&[u8]>) -> std::process::Output {
    let script = env.project_root.join("script.js");
    fs::write(
        &script,
        "export const meta = { name: 'echo', description: 'Returns its args' }\n\
         export default async function () { return args }\n",
    )
    .unwrap();
    let mut cmd = env.rimz();
    cmd.args(["workflow", "try"]).arg(&script).args(args);
    match stdin {
        Some(payload) => {
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            use std::io::Write as _;
            let mut child = cmd.spawn().unwrap();
            child.stdin.take().unwrap().write_all(payload).unwrap();
            child.wait_with_output().unwrap()
        }
        None => cmd.output().unwrap(),
    }
}

#[test]
fn try_takes_any_json_value_as_its_args() {
    let env = Env::new();
    for (label, argv, stdin, expected) in [
        ("inline -1", &["--args", "-1"][..], None, "-1"),
        (
            "inline quoted hyphen",
            &["--args", r#""-""#][..],
            None,
            r#""-""#,
        ),
        (
            "stdin --args -",
            &["--args", "-"][..],
            Some("{\n  \"goal\": \"ship\",\n  \"n\": 2\n}\n"),
            r#"{"goal":"ship","n":2}"#,
        ),
        ("stdin --args=-", &["--args=-"][..], Some("-1"), "-1"),
    ] {
        let output = try_with_stdin(&env, argv, stdin.map(str::as_bytes));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{label}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            stdout,
            format!("echo: Returns its args\nreturns {expected}\n"),
            "{label}"
        );
    }

    for (label, argv, stdin, expected_suffix) in [
        (
            "leading-space hyphen stays inline",
            &["--args", " -"][..],
            None,
            "`--args` is not JSON: EOF while parsing a value at line 1 column 2\n",
        ),
        (
            "empty stdin",
            &["--args", "-"][..],
            Some(b"".as_slice()),
            "`--args -`: stdin is empty; pipe the JSON in, e.g. `--args - < job.json`\n",
        ),
        (
            "whitespace-only stdin",
            &["--args", "-"][..],
            Some(b" \t\n".as_slice()),
            "`--args -`: stdin is empty; pipe the JSON in, e.g. `--args - < job.json`\n",
        ),
        (
            "non-JSON stdin",
            &["--args", "-"][..],
            Some(b"{goal".as_slice()),
            "`--args -`: stdin is not JSON: key must be a string at line 1 column 2\n",
        ),
        (
            "UTF-16 stdin",
            &["--args", "-"][..],
            Some(b"\xff\xfe{\x00}\x00".as_slice()),
            "`--args -`: stdin is not JSON: expected value at line 1 column 1\n",
        ),
    ] {
        let output = try_with_stdin(&env, argv, stdin);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{label}: {stderr}");
        assert!(
            stderr.ends_with(expected_suffix),
            "{label}: expected suffix {expected_suffix:?}, got: {stderr:?}"
        );
        assert!(
            output.stdout.is_empty(),
            "{label}: unexpected stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
fn try_refuses_args_that_are_not_json_as_a_usage_error() {
    let env = Env::new();
    let output = try_with(&env, &["--args", "{goal"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.ends_with("`--args` is not JSON: key must be a string at line 1 column 2\n"),
        "{stderr}"
    );
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn try_exits_nonzero_for_an_answers_file_it_cannot_read() {
    let env = Env::new();
    let missing = env.project_root.join("missing.jsonl");
    let output = try_with(&env, &["--answers", missing.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(&format!("reading {}", missing.display()))
            && stderr.contains("No such file or directory"),
        "{stderr}"
    );
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn try_suggests_and_accepts_null_for_a_sleep_call() {
    let env = Env::new();
    let script = env.project_root.join("nap.js");
    fs::write(
        &script,
        "export const meta = { name: 'nap', description: 'Sleeps before returning' }\n\
         export default async function () {\n\
           const got = await sleep('15m')\n\
           return { slept: got }\n\
         }\n",
    )
    .unwrap();

    let pending = env
        .rimz()
        .args(["workflow", "try"])
        .arg(&script)
        .output()
        .unwrap();
    let pending_out = String::from_utf8_lossy(&pending.stdout);
    assert_eq!(
        pending.status.code(),
        Some(0),
        "{pending_out}{}",
        String::from_utf8_lossy(&pending.stderr)
    );
    assert!(
        pending_out.contains("1 sleep 15m\n  no answer\n")
            && pending_out.contains("  {\"result\":null}\n"),
        "{pending_out}"
    );

    let answers = env.project_root.join("answers.jsonl");
    fs::write(&answers, "{\"result\": null}\n").unwrap();
    let done = env
        .rimz()
        .args(["workflow", "try"])
        .arg(&script)
        .arg("--answers")
        .arg(&answers)
        .output()
        .unwrap();
    let done_out = String::from_utf8_lossy(&done.stdout);
    assert_eq!(
        done.status.code(),
        Some(0),
        "{done_out}{}",
        String::from_utf8_lossy(&done.stderr)
    );
    assert!(
        done_out.contains("1 sleep 15m\n  answer null\n")
            && done_out.contains("returns {\"slept\":null}\n"),
        "{done_out}"
    );
}

#[test]
fn try_refuses_path_workflow_call_with_embedded_trees_and_allows_name_call() {
    let env = Env::new();
    let workflows = env.rimz_home().join("workflows");
    let child_named = workflows.join("child-embedded");
    fs::create_dir_all(child_named.join("agents")).unwrap();
    fs::write(
        child_named.join("workflow.js"),
        "export const meta = { name: 'child-embedded', description: 'Named child' }\n\
         export default async function () { return 'named-ok' }\n",
    )
    .unwrap();
    let unsafe_named = workflows.join("pr.bad");
    fs::create_dir_all(unsafe_named.join("agents")).unwrap();
    fs::write(
        unsafe_named.join("workflow.js"),
        "export const meta = { name: 'pr.bad', description: 'Unsafe named child' }\n\
         export default async function () { return 'nope' }\n",
    )
    .unwrap();

    let caller = env.project_root.join("caller");
    let child_rel = caller.join("child-rel");
    fs::create_dir_all(child_rel.join("subagents")).unwrap();
    fs::write(
        child_rel.join("workflow.js"),
        "export const meta = { name: 'child-rel', description: 'Relative path child' }\n\
         export default async function () { return 'rel-ok' }\n",
    )
    .unwrap();
    fs::write(
        caller.join("workflow.js"),
        "export const meta = { name: 'caller', description: 'Calls nested workflows' }\n\
         export default async function () {\n\
           const named = await workflow({ name: 'child-embedded' })\n\
           let path_err = null\n\
           try { await workflow({ path: 'child-rel' }) } catch (e) { path_err = [e.cause, e.reason] }\n\
           let unsafe_err = null\n\
           try { await workflow({ name: 'pr.bad' }) } catch (e) { unsafe_err = [e.cause, e.reason] }\n\
           return { named, path_err, unsafe_err }\n\
         }\n",
    )
    .unwrap();

    let output = env
        .rimz()
        .args(["workflow", "try"])
        .arg(&caller)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let returns = stdout
        .lines()
        .find_map(|line| line.strip_prefix("returns "))
        .unwrap_or_else(|| panic!("expected returns line:\n{stdout}"));
    let parsed: serde_json::Value = serde_json::from_str(returns).unwrap();
    assert_eq!(parsed["named"], "named-ok", "{parsed:#}");
    assert_eq!(parsed["path_err"][0], "invalid", "{parsed:#}");
    let path_reason = parsed["path_err"][1].as_str().unwrap_or("");
    assert!(
        path_reason.contains(&child_rel.display().to_string())
            && path_reason.contains("subagents/")
            && path_reason.contains("workflows")
            && path_reason.contains("by name")
            && !path_reason.contains("started directly"),
        "unexpected try path refusal: {path_reason}"
    );
    assert_eq!(parsed["unsafe_err"][0], "invalid", "{parsed:#}");
    let unsafe_reason = parsed["unsafe_err"][1].as_str().unwrap_or("");
    assert!(
        unsafe_reason.contains(&unsafe_named.display().to_string())
            && unsafe_reason.contains("agents/")
            && unsafe_reason.contains("pr.bad")
            && unsafe_reason.contains("rename"),
        "unexpected try unsafe-name refusal: {unsafe_reason}"
    );
}

#[test]
fn try_does_not_check_workflow_call_cwd() {
    let env = Env::new();
    let output = try_script(
        &env,
        "export const meta = { name: 'try-cwd', description: 'Calls workflow with missing cwd' }\n\
         export default async function () {\n\
           return await workflow({\n\
             script: 'export default () => \"ok\"',\n\
             cwd: '/no/such/workflow-cwd-dir',\n\
           })\n\
         }\n",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("returns \"ok\""),
        "expected try to skip missing cwd check:\n{stdout}"
    );
}
