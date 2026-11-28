//! `rimz workflow` on script workflows: a run started by hand advances itself through its
//! steps, and `list`, `show`, `wait`, `cancel`, `resume`, and `validate` act on it.

use crate::common::Env;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Output;

mod scripts;

/// An installed workflow `name` whose `workflow.js` runs `body`.
fn install(env: &Env, name: &str, body: &str) {
    let dir = env.rimz_home().join("workflows").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("workflow.js"),
        format!("export const meta = {{ name: '{name}', description: 'a fixture' }}\n{body}\n"),
    )
    .unwrap();
}

fn room() -> Env {
    let env = Env::new();
    env.record(&env.project_root);
    env
}

fn command(env: &Env, args: &[&str]) -> Output {
    env.rimz()
        .current_dir(&env.project_root)
        .args(args)
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Start workflow `target` and return the run id its receipt names.
fn start(env: &Env, target: &str) -> String {
    let output = command(env, &["workflow", "run", target]);
    assert!(output.status.success(), "{}", text(&output));
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("the receipt names the run: {}", text(&output)))
        .to_owned()
}

fn show(env: &Env, id: &str) -> Value {
    let output = command(env, &["workflow", "show", id, "--json"]);
    assert!(output.status.success(), "{}", text(&output));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn wait(env: &Env, id: &str, timeout: &str) -> (Option<i32>, String) {
    let output = command(env, &["workflow", "wait", id, "--timeout", timeout]);
    (output.status.code(), text(&output))
}

/// A record's RFC 3339 time as the human screens print it: the local time.
fn local(at: &Value) -> String {
    let at = at.as_str().and_then(|at| at.parse().ok());
    rimz::utils::time::format_local_timestamp(at.unwrap_or_else(|| panic!("a time: {at:?}")))
}

fn homes(env: &Env) -> usize {
    fs::read_dir(env.state_path_for(&env.project_root).workflow_runs_dir())
        .map(|dir| dir.count())
        .unwrap_or(0)
}

#[test]
fn a_run_settles_its_command_with_no_manual_advance_and_reads_back_done() {
    let env = room();
    install(
        &env,
        "echo",
        "await shell({ command: 'printf hi', timeout: '1m' })\nreturn { said: 'hi' }",
    );
    let id = start(&env, "echo");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let shown = show(&env, &id);
    assert_eq!(
        shown["record"]["ended"]["ending"],
        json!({"state": "done", "result": {"said": "hi"}}),
        "{shown:#}"
    );
    assert_eq!(shown["answers"][0]["block"], "shell", "{shown:#}");
    let human = text(&command(&env, &["workflow", "show", &id]));
    let answered = format!("· {}", local(&shown["answers"][0]["at"]));
    assert!(
        human.contains(&format!(
            "started {}",
            local(&shown["record"]["created_at"])
        )) && human.lines().any(|line| line.ends_with(&answered)),
        "{human}"
    );
    let listed = command(&env, &["workflow", "list", "--all"]);
    let listed = text(&listed);
    assert!(
        listed
            .lines()
            .any(|line| line.contains(&id) && line.contains("done") && line.contains(" ago ")),
        "{listed}"
    );
}

#[test]
fn a_waiting_run_is_shown_open_canceled_and_resumed() {
    let env = room();
    install(&env, "hold", "return await watch({ when: 'pr=merged' })");
    let id = start(&env, "hold");
    let record = &show(&env, &id)["record"];
    let opened = record["open"]
        .as_object()
        .and_then(|open| open.values().next())
        .map(|step| local(&step["opened"]))
        .unwrap_or_else(|| panic!("an open step: {record:#}"));
    let shown = command(&env, &["workflow", "show", &id]);
    let shown = text(&shown);
    assert!(
        shown.contains(&format!("open since {opened}, waits on")),
        "{shown}"
    );
    let (code, waited) = wait(&env, &id, "1s");
    assert_eq!(code, Some(124), "{waited}");
    assert!(waited.contains("left running"), "{waited}");
    let listed = command(&env, &["workflow", "list"]);
    assert!(text(&listed).contains(&id), "{}", text(&listed));

    let canceled = command(&env, &["workflow", "cancel", &id]);
    assert!(canceled.status.success(), "{}", text(&canceled));
    assert_eq!(
        show(&env, &id)["record"]["ended"]["ending"]["state"],
        "canceled"
    );
    assert_eq!(wait(&env, &id, "5s").0, Some(1));

    let resumed = command(&env, &["workflow", "resume", &id, "--timeout", "10m"]);
    assert!(resumed.status.success(), "{}", text(&resumed));
    let record = &show(&env, &id)["record"];
    assert!(
        record["ended"].is_null()
            && record["open"]
                .as_object()
                .is_some_and(|open| open.len() == 1),
        "{record:#}"
    );
    let shown = text(&command(&env, &["workflow", "show", &id]));
    let times_out = format!("times out {}", local(&record["bounds"]["expires"]));
    assert!(shown.contains(&times_out), "{shown}");
    let canceled = command(&env, &["workflow", "cancel", &id]);
    assert!(canceled.status.success(), "{}", text(&canceled));
}

#[test]
fn an_agent_step_whose_launch_cannot_start_settles_as_a_failure_the_script_catches() {
    let env = room();
    install(
        &env,
        "ghost",
        "try { await agent({ profile: 'no-such-profile', prompt: 'p' }) } catch (e) { return e.cause }",
    );
    let id = start(&env, "ghost");
    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    assert_eq!(
        shown["record"]["ended"]["ending"]["state"], "done",
        "{shown:#}"
    );
    assert!(
        shown["record"]["ended"]["ending"]["result"].is_string(),
        "the step failed with a cause: {shown:#}"
    );
}

#[test]
fn a_script_that_does_not_load_refuses_the_start_and_leaves_no_home() {
    let env = room();
    install(&env, "broken", "return (");
    let output = command(&env, &["workflow", "run", "broken"]);
    assert!(!output.status.success(), "{}", text(&output));
    assert_eq!(homes(&env), 0, "{}", text(&output));
}

#[test]
fn a_table_format_directory_gets_its_sentence_from_run_validate_and_try() {
    let env = room();
    let dir = env.rimz_home().join("workflows/table");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("workflow.toml"), "[workflow]\nstart = 'pr'\n").unwrap();
    let path = dir.to_string_lossy().into_owned();
    let by_name = ("table", ["run", "validate"].as_slice());
    let by_path = (path.as_str(), ["run", "validate", "try"].as_slice());
    for (target, verbs) in [by_name, by_path] {
        for &verb in verbs {
            let output = command(&env, &["workflow", verb, target]);
            let said = text(&output);
            assert!(
                !output.status.success()
                    && said.contains(&format!(
                        "{} is a table-format workflow, a format RimZ no longer runs; write its \
                         steps as a script in {}",
                        dir.join("workflow.toml").display(),
                        dir.join("workflow.js").display()
                    )),
                "{verb} {target}: {said}"
            );
        }
    }
    assert_eq!(homes(&env), 0);
}

#[test]
fn validate_names_a_script_that_loads_and_refuses_one_that_does_not() {
    let env = room();
    install(&env, "echo", "return 1");
    install(&env, "broken", "return (");
    let valid = command(&env, &["workflow", "validate", "echo"]);
    assert!(
        valid.status.success() && text(&valid).contains("echo: a fixture"),
        "{}",
        text(&valid)
    );
    let invalid = command(&env, &["workflow", "validate", "broken"]);
    assert!(!invalid.status.success(), "{}", text(&invalid));
}

#[test]
fn an_unknown_run_id_is_refused_by_name() {
    let env = room();
    let id = "wf_0190b8172c0070008000000000000009";
    for verb in ["show", "cancel", "resume", "wait"] {
        let output = command(&env, &["workflow", verb, id]);
        assert!(
            !output.status.success()
                && text(&output).contains(&format!("unknown workflow run {id}")),
            "{verb}: {}",
            text(&output)
        );
    }
}
