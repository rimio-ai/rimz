//! `rimz workflow` on script workflows: a run started by hand advances itself through its
//! steps, and `list`, `show`, `wait`, `cancel`, `resume`, and `validate` act on it.

use crate::common::Env;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Output;

mod scripts;
mod standing;

/// An installed workflow `name` whose `workflow.js` runs `body`.
fn install(env: &Env, name: &str, body: &str) {
    let dir = env.rimz_home().join("workflows").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("workflow.js"),
        format!(
            "export const meta = {{ name: '{name}', description: 'a fixture' }}\n\
             export default async function () {{\n{body}\n}}\n"
        ),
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
    receipt_id(&command(env, &["workflow", "run", target]))
}

fn receipt_id(output: &Output) -> String {
    assert!(output.status.success(), "{}", text(output));
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("the receipt names the run: {}", text(output)))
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
    assert!(
        waited.contains(&format!("{id} (echo): done → said hi")) && !waited.contains('{'),
        "workflow wait should print readable done result: {waited}"
    );
    let shown = show(&env, &id);
    assert_eq!(
        shown["record"]["ended"]["ending"],
        json!({"state": "done", "result": {"said": "hi"}}),
        "{shown:#}"
    );
    assert!(shown.get("answers").is_none(), "answers is gone: {shown:#}");
    assert_eq!(
        shown["run"]["ending"],
        json!({"state": "done", "returned": {"said": "hi"}}),
        "{shown:#}"
    );
    assert_eq!(shown["steps"][0]["block"], "shell", "{shown:#}");
    assert!(shown["steps"][0]["settled"].is_string(), "{shown:#}");
    let human_out = command(&env, &["workflow", "show", &id]);
    assert!(human_out.status.success(), "{}", text(&human_out));
    let human = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        human.contains(&id)
            && human.contains("echo · done in ")
            && human.contains("✓  shell")
            && human.contains("printf hi")
            && human.contains("hi")
            && human.contains("✓ returned")
            && human.contains("said  hi")
            && !human.contains('{')
            && !human.contains("\x1b["),
        "{human}"
    );
    let step_out = command(&env, &["workflow", "show", &id, "1"]);
    assert!(step_out.status.success(), "{}", text(&step_out));
    let step_human = String::from_utf8_lossy(&step_out.stdout);
    assert!(
        step_human.contains("echo · step 1 of 1")
            && step_human.contains("── Output ")
            && step_human.contains("hi")
            && step_human.contains("── Files "),
        "{step_human}"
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
    let shown = command(&env, &["workflow", "show", &id]);
    assert!(shown.status.success(), "{}", text(&shown));
    let shown = text(&shown);
    assert!(
        shown.contains("hold · running ")
            && shown.contains("▸  watch")
            && shown.contains("pr=merged")
            && shown.contains(&format!("→ rimz workflow show {id} 1")),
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
    let canceled_shown = text(&command(&env, &["workflow", "show", &id]));
    assert!(
        canceled_shown.contains("canceled")
            && canceled_shown.contains(&format!("→ rimz workflow resume {id}")),
        "{canceled_shown}"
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
    assert!(shown.contains("· timeout 10m"), "{shown}");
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
fn workflow_agent_step_refuses_under_unreadable_core_config() {
    let env = room();
    let config = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();

    install(
        &env,
        "caught-broken-core",
        "try { await agent({ profile: 'claude', prompt: 'p' }); return { caught: false } } \
         catch (e) { return { caught: true, cause: e.cause, reason: e.reason } }",
    );
    let id = start(&env, "caught-broken-core");
    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(result["caught"], true, "{shown:#}");
    assert_eq!(result["cause"], "invalid", "{shown:#}");
    assert_eq!(shown["record"]["launches"], 0, "{shown:#}");
    let reason = result["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("cannot launch:")
            && reason.contains(&config.display().to_string())
            && reason.contains("rimz config get"),
        "expected unreadable-core refusal reason, got {shown:#}"
    );
    let events = env.store().read_events().unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind(), rimz::store::event::EventKind::AgentLaunch(_))),
        "refused workflow step must not record an agent launch: {events:?}"
    );

    install(
        &env,
        "uncaught-broken-core",
        "await agent({ profile: 'claude', prompt: 'p' })",
    );
    let uncaught_id = start(&env, "uncaught-broken-core");
    let (uncaught_code, uncaught_waited) = wait(&env, &uncaught_id, "60s");
    let uncaught_shown = show(&env, &uncaught_id);
    assert_ne!(
        uncaught_code,
        Some(0),
        "{uncaught_waited}{uncaught_shown:#}"
    );
    assert_eq!(
        uncaught_shown["record"]["ended"]["ending"]["state"], "failed",
        "{uncaught_shown:#}"
    );
    assert_eq!(
        uncaught_shown["record"]["ended"]["ending"]["launch_refused"], true,
        "{uncaught_shown:#}"
    );
}

#[test]
fn workflow_agent_step_rejected_by_middleware_fails_invalid_and_marks_launch_refused() {
    let env = room();
    let mw_dir = env.rimz_home().join("middleware");
    fs::create_dir_all(&mw_dir).unwrap();
    fs::write(
        mw_dir.join("deny.js"),
        "export default function () { return reject('off hours', ['wait until morning']); }\n",
    )
    .unwrap();
    let config = env.rimz_home().join("config.toml");
    fs::write(&config, "[middleware]\nlaunch = [\"deny\"]\n").unwrap();

    install(
        &env,
        "caught-reject",
        "try { await agent({ profile: 'claude', prompt: 'p' }); return { caught: false } } \
         catch (e) { return { caught: true, cause: e.cause, reason: e.reason } }",
    );
    let caught_id = start(&env, "caught-reject");
    let (code, waited) = wait(&env, &caught_id, "60s");
    let shown = show(&env, &caught_id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(result["caught"], true, "{shown:#}");
    assert_eq!(result["cause"], "invalid", "{shown:#}");
    assert_eq!(shown["record"]["launches"], 1, "{shown:#}");
    let reason = result["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("off hours") && reason.contains("wait until morning"),
        "expected middleware reject reason and fix, got {shown:#}"
    );

    install(
        &env,
        "uncaught-reject",
        "await agent({ profile: 'claude', prompt: 'p' })",
    );
    let uncaught_id = start(&env, "uncaught-reject");
    let (uncaught_code, uncaught_waited) = wait(&env, &uncaught_id, "60s");
    let uncaught_shown = show(&env, &uncaught_id);
    assert_ne!(
        uncaught_code,
        Some(0),
        "{uncaught_waited}{uncaught_shown:#}"
    );
    assert_eq!(
        uncaught_shown["record"]["ended"]["ending"]["state"], "failed",
        "{uncaught_shown:#}"
    );
    assert_eq!(
        uncaught_shown["record"]["ended"]["ending"]["launch_refused"], true,
        "{uncaught_shown:#}"
    );
    assert_eq!(
        uncaught_shown["record"]["launches"], 1,
        "{uncaught_shown:#}"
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
fn embedded_definitions_stay_out_of_listings_and_validate_reports_a_broken_one() {
    let env = room();
    install(&env, "land", "return 1");
    fs::create_dir_all(env.rimz_home().join("agents")).unwrap();
    fs::write(
        env.rimz_home().join("agents/planner.md"),
        "---\ndescription: Planner\nharness: claude\n---\nPlanner.",
    )
    .unwrap();
    let land = env.rimz_home().join("workflows/land");
    fs::create_dir_all(land.join("agents")).unwrap();
    fs::write(
        land.join("agents/triager.md"),
        "---\ndescription: Land triager\nharness: claude\n---\nTriager.",
    )
    .unwrap();
    let broken = land.join("agents/broken.md");
    fs::write(
        &broken,
        "---\ndescription: Broken\nextends: nonexistent_parent\n---\nBroken.",
    )
    .unwrap();

    let profiles = command(&env, &["agents", "profiles", "--json"]);
    assert!(profiles.status.success(), "{}", text(&profiles));
    let listed = String::from_utf8_lossy(&profiles.stdout);
    assert!(
        listed.contains("planner") && !listed.contains("land~"),
        "{listed}"
    );

    let explain = command(&env, &["agents", "explain", "land~triager"]);
    assert!(
        explain.status.success() && text(&explain).contains("land~triager"),
        "{}",
        text(&explain)
    );

    let agents = command(&env, &["agents", "validate"]);
    assert!(
        text(&agents).contains(&broken.display().to_string()),
        "{}",
        text(&agents)
    );

    let workflow = command(&env, &["workflow", "validate", "land"]);
    let said = text(&workflow);
    assert!(
        !workflow.status.success() && said.contains(&broken.display().to_string()),
        "{said}"
    );
    assert!(!said.contains("triager.md"), "{said}");

    let local = env.project_root.join("flows/local");
    fs::create_dir_all(local.join("agents")).unwrap();
    fs::write(
        local.join("workflow.js"),
        "export const meta = { name: 'local', description: 'a fixture' }\n\
         export default async function () { return 1 }\n",
    )
    .unwrap();
    let by_path = command(&env, &["workflow", "validate", &local.to_string_lossy()]);
    let said = text(&by_path);
    assert!(
        !by_path.status.success()
            && said.contains(&format!(
                "{} holds embedded definition tree `agents/`; install this folder under \
                 .rimz/workflows/, {}, or in a pack and start it by name",
                local.display(),
                env.rimz_home().join("workflows").display()
            )),
        "{said}"
    );

    // B1: unsafe file stem (`agents/bad.name.md`) and unsafe workflow folder name (`pr.land`)
    // both fail `rimz workflow validate` by path under the workflow folder.
    let bad_stem = land.join("agents/bad.name.md");
    fs::write(
        &bad_stem,
        "---\ndescription: Bad stem\nharness: claude\n---\nBad stem.",
    )
    .unwrap();
    let land_bad_stem = command(&env, &["workflow", "validate", "land"]);
    let said = text(&land_bad_stem);
    assert!(
        !land_bad_stem.status.success() && said.contains(&bad_stem.display().to_string()),
        "{said}"
    );

    install(&env, "pr.land", "return 1");
    let unsafe_file = env.rimz_home().join("workflows/pr.land/agents/triager.md");
    fs::create_dir_all(unsafe_file.parent().unwrap()).unwrap();
    fs::write(
        &unsafe_file,
        "---\ndescription: Unsafe workflow triager\nharness: claude\n---\nTriager.",
    )
    .unwrap();
    let unsafe_validate = command(&env, &["workflow", "validate", "pr.land"]);
    let said = text(&unsafe_validate);
    assert!(
        !unsafe_validate.status.success()
            && said.contains(&unsafe_file.display().to_string())
            && said.contains("rename"),
        "{said}"
    );

    // B2: an unreadable embedded tree reaches both `agents validate` and `workflow validate`.
    // A self-referential symlink fails `metadata()` with `ELOOP` even as root.
    #[cfg(unix)]
    {
        install(&env, "locked", "return 1");
        let locked_agents = env.rimz_home().join("workflows/locked/agents");
        std::os::unix::fs::symlink("agents", &locked_agents).unwrap();
        let agents_val = command(&env, &["agents", "validate"]);
        let workflow_val = command(&env, &["workflow", "validate", "locked"]);
        let agents_said = text(&agents_val);
        let workflow_said = text(&workflow_val);
        assert!(
            !agents_val.status.success()
                && agents_said.contains(&locked_agents.display().to_string()),
            "{agents_said}"
        );
        assert!(
            !workflow_val.status.success()
                && workflow_said.contains(&locked_agents.display().to_string()),
            "{workflow_said}"
        );
    }
}

#[test]
fn root_shell_schedule_books_even_when_project_agent_config_fails_to_load() {
    let env = room();
    install(
        &env,
        "sched",
        "await schedule({ name: 'later', trigger: 'at', value: '5m', tool: 'shell', arguments: { command: 'echo hi' } })\nreturn 'booked'",
    );
    let project_cfg = env.project_root.join(".rimz/config.toml");
    fs::create_dir_all(project_cfg.parent().unwrap()).unwrap();
    fs::write(
        &project_cfg,
        "[lsp.servers.rust]\ncommand = ['rust-analyzer']\nextensions = 123\n",
    )
    .unwrap();
    let granted = command(&env, &["trust", "grant"]);
    assert!(granted.status.success(), "{}", text(&granted));

    let id = start(&env, "sched");
    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    assert_eq!(
        shown["record"]["ended"]["ending"]["result"], "booked",
        "{shown:#}"
    );
}

#[test]
fn an_unknown_run_id_is_refused_by_name() {
    let env = room();
    let id = "wf_0190b8172c0070008000000000000009";
    for verb in ["show", "cancel", "resume", "wait"] {
        let output = command(&env, &["workflow", verb, id]);
        assert_eq!(output.status.code(), Some(2), "{verb}: {}", text(&output));
        assert!(
            text(&output).contains(&format!("unknown workflow run {id}")),
            "{verb}: {}",
            text(&output)
        );
    }
}

#[test]
fn called_workflow_uses_its_own_embedded_profiles_and_refuses_scheduling_them() {
    let env = room();
    let write_def = |rel: &str, body: &str| {
        let path = env.rimz_home().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    };
    write_def(
        "agents/shared_only.md",
        "---\ndescription: Shared only\nharness: claude\n---\nShared only.\n",
    );
    write_def(
        "agents/broken.md",
        "---\ndescription: Shared broken\nextends: shared_bad_parent\n---\nShared broken.\n",
    );
    install(
        &env,
        "caller",
        "const results = {}\n\
         try { await agent({ profile: 'callee~callee_only', prompt: 'p' }) } catch (e) { results.cross_caller = [e.cause, e.reason] }\n\
         results.callee = await workflow({ name: 'callee' })\n\
         return results",
    );
    write_def(
        "workflows/caller/agents/caller_only.md",
        "---\ndescription: Caller only\nharness: claude\n---\nCaller only.\n",
    );
    let inline = "export default async function () {\n\
        const out = {}\n\
        try { await agent({ profile: 'broken', prompt: 'p' }) } catch (e) { out.broken = [e.cause, e.reason] }\n\
        try { await schedule({ name: 'script-bad', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'callee_only', prompt: 'p' } }) } catch (e) { out.sched = [e.cause, e.reason] }\n\
        return out\n\
    }";
    install(
        &env,
        "callee",
        &format!(
            "const out = {{}}\n\
             try {{ await agent({{ profile: 'caller~caller_only', prompt: 'p' }}) }} catch (e) {{ out.cross_callee = [e.cause, e.reason] }}\n\
             try {{ await agent({{ profile: 'broken', prompt: 'p' }}) }} catch (e) {{ out.broken = [e.cause, e.reason] }}\n\
             try {{ await schedule({{ name: 'bad-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: {{ profile: 'callee_only', prompt: 'p' }} }}) }} catch (e) {{ out.sched_bad = [e.cause, e.reason] }}\n\
             out.sched_ok = (await schedule({{ name: 'ok-sched', trigger: 'at', value: '5m', tool: 'agent', arguments: {{ profile: 'shared_only', prompt: 'p' }} }})).id\n\
             out.inline = await workflow({{ script: {} }})\n\
             return out",
            serde_json::to_string(inline).unwrap()
        ),
    );
    write_def(
        "workflows/callee/agents/callee_only.md",
        "---\ndescription: Callee only\nharness: codex\n---\nCallee only.\n",
    );
    write_def(
        "workflows/callee/agents/broken.md",
        "---\ndescription: Callee broken\nextends: callee_bad_parent\n---\nCallee broken.\n",
    );

    let id = start(&env, "caller");
    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(result["cross_caller"][0], "invalid", "{result:#}");
    let callee = &result["callee"];
    assert_eq!(callee["cross_callee"][0], "invalid", "{callee:#}");
    assert_eq!(callee["broken"][0], "invalid", "{callee:#}");
    let broken_reason = callee["broken"][1].as_str().unwrap_or("");
    assert!(
        broken_reason.contains("callee_bad_parent") && !broken_reason.contains("shared_bad_parent"),
        "expected callee embedded definition, got: {broken_reason}"
    );
    assert_eq!(callee["sched_bad"][0], "invalid", "{callee:#}");
    let sched_reason = callee["sched_bad"][1].as_str().unwrap_or("");
    assert!(
        sched_reason.contains("callee_only")
            && sched_reason.contains("callee")
            && sched_reason.contains("outside the run"),
        "expected callee embedded schedule refusal, got: {sched_reason}"
    );
    assert!(callee["sched_ok"].is_string(), "{callee:#}");
    let inline_broken = callee["inline"]["broken"][1].as_str().unwrap_or("");
    assert!(
        inline_broken.contains("callee_bad_parent") && !inline_broken.contains("shared_bad_parent"),
        "expected inherited owner in inline script, got: {inline_broken}"
    );
    let inline_sched = callee["inline"]["sched"][1].as_str().unwrap_or("");
    assert!(
        inline_sched.contains("callee_only") && inline_sched.contains("callee"),
        "expected inherited owner schedule refusal in inline script, got: {inline_sched}"
    );
}

#[test]
fn schedule_under_workflow_cwd_defaults_target_to_base_and_keeps_runs_room() {
    let env = room();
    let other = env.home_root.join("other-checkout");
    let other_sub = other.join("sub");
    fs::create_dir_all(&other_sub).unwrap();
    let other_canon = other.canonicalize().unwrap();
    let other_sub_canon = other_sub.canonicalize().unwrap();
    let root_canon = env.project_root.canonicalize().unwrap();

    let worker = env.rimz_home().join("agents/worker.md");
    fs::create_dir_all(worker.parent().unwrap()).unwrap();
    fs::write(
        &worker,
        "---\ndescription: Shared worker\nharness: claude\n---\nWork.\n",
    )
    .unwrap();

    install(
        &env,
        "caller",
        &format!(
            "return await workflow({{ name: 'callee', cwd: {} }})",
            serde_json::to_string(&other.display().to_string()).unwrap()
        ),
    );
    install(
        &env,
        "callee",
        "const out = {}\n\
         out.shell_default = (await schedule({ name: 'shell-default', trigger: 'at', value: '5m', tool: 'shell', arguments: { command: 'pwd' } })).id\n\
         out.shell_rel = (await schedule({ name: 'shell-rel', trigger: 'at', value: '5m', tool: 'shell', arguments: { command: 'pwd', cwd: 'sub' } })).id\n\
         out.agent_default = (await schedule({ name: 'agent-default', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'worker', prompt: 'hi' } })).id\n\
         out.agent_rel = (await schedule({ name: 'agent-rel', trigger: 'at', value: '5m', tool: 'agent', arguments: { profile: 'worker', prompt: 'hi', cwd: 'sub' } })).id\n\
         out.agent_wt = (await schedule({ name: 'agent-wt', trigger: 'at', value: '5m', tool: 'agent', worktree: 'feat', arguments: { profile: 'worker', prompt: 'hi' } })).id\n\
         out.wf_default = (await schedule({ name: 'wf-default', trigger: 'at', value: '5m', tool: 'workflow', arguments: { name: 'callee' } })).id\n\
         out.wf_rel = (await schedule({ name: 'wf-rel', trigger: 'at', value: '5m', tool: 'workflow', arguments: { name: 'callee', cwd: 'sub' } })).id\n\
         return out",
    );

    let id = start(&env, "caller");
    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    let step1 = show_step_human(&env, &id, 1);
    assert!(
        step1.contains("── Input ") && step1.contains(&other.display().to_string()),
        "workflow call step view must show its `cwd` field:\n{step1}"
    );

    let state = env.state_path_for(&env.project_root);
    let instances_path = state.root.join("records/loop-instances.json");
    let tasks: Value = serde_json::from_slice(&fs::read(&instances_path).unwrap()).unwrap();
    let other_state = env.state_path_for(&other_canon);
    assert!(
        !other_state.workspace_record.exists(),
        "booking under workflow cwd must keep the run's room, not open one at `other`"
    );

    for name in [
        "shell-default",
        "shell-rel",
        "agent-default",
        "agent-rel",
        "agent-wt",
        "wf-default",
        "wf-rel",
    ] {
        let row = &tasks[name];
        assert!(row.is_object(), "missing booked task {name}: {tasks:#}");
        assert_eq!(
            Path::new(row["root"].as_str().unwrap()),
            root_canon.as_path(),
            "{name} root: {row:#}"
        );
    }
    assert_eq!(
        Path::new(tasks["shell-default"]["dir"].as_str().unwrap()),
        other_canon.as_path(),
        "{:#}",
        tasks["shell-default"]
    );
    assert_eq!(
        Path::new(tasks["shell-rel"]["dir"].as_str().unwrap()),
        other_sub_canon.as_path(),
        "{:#}",
        tasks["shell-rel"]
    );
    assert_eq!(
        Path::new(tasks["agent-default"]["dir"].as_str().unwrap()),
        other_canon.as_path(),
        "{:#}",
        tasks["agent-default"]
    );
    let agent_default_args = tasks["agent-default"]["args"].as_array().unwrap();
    assert!(
        agent_default_args
            .iter()
            .any(|arg| arg.as_str() == Some(&format!("--cwd={}", other_canon.display()))),
        "expected --cwd=<base> on agent-default: {agent_default_args:?}"
    );
    let agent_rel_args = tasks["agent-rel"]["args"].as_array().unwrap();
    assert!(
        agent_rel_args
            .iter()
            .any(|arg| arg.as_str() == Some(&format!("--cwd={}", other_sub_canon.display()))),
        "expected --cwd=<base/sub> on agent-rel: {agent_rel_args:?}"
    );
    let agent_wt_args = tasks["agent-wt"]["args"].as_array().unwrap();
    assert_eq!(tasks["agent-wt"]["worktree"], "feat");
    assert!(
        !agent_wt_args
            .iter()
            .any(|arg| arg.as_str().is_some_and(|s| s.starts_with("--cwd="))),
        "worktree agent booking must not get --cwd: {agent_wt_args:?}"
    );
    assert_eq!(
        Path::new(tasks["wf-default"]["dir"].as_str().unwrap()),
        other_canon.as_path(),
        "{:#}",
        tasks["wf-default"]
    );
    assert_eq!(
        Path::new(tasks["wf-rel"]["dir"].as_str().unwrap()),
        other_sub_canon.as_path(),
        "{:#}",
        tasks["wf-rel"]
    );
}

#[test]
fn show_words_a_paused_run_timeout_and_resume_clears_it() {
    let env = room();
    install(&env, "hold", "return await watch({ when: 'pr=merged' })");
    let started = command(&env, &["workflow", "run", "hold", "--timeout", "1h"]);
    assert!(started.status.success(), "{}", text(&started));
    let id = String::from_utf8_lossy(&started.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("expected run id: {}", text(&started)))
        .to_owned();

    let run_id: rimz::ids::WorkflowRunId = id.parse().unwrap();
    let record_path = env
        .state_path_for(&env.project_root)
        .workflow_run(&run_id)
        .record;
    let since: jiff::Timestamp = "2026-11-30T15:05:00Z".parse().unwrap();
    let mut raw: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    raw["bounds"]["paused"] = json!({ "since": since, "step": 1 });
    fs::write(&record_path, serde_json::to_vec(&raw).unwrap()).unwrap();

    let paused_json = show(&env, &id);
    assert_eq!(
        paused_json["run"]["timeout_paused"]["step"], 1,
        "{paused_json:#}"
    );
    let human = text(&command(&env, &["workflow", "show", &id]));
    assert!(
        human.contains("· timeout 1h paused since ")
            && human.contains("(step 1 waits on you)")
            && !human.contains("gives up")
            && !human.contains("times out"),
        "{human}"
    );

    let canceled = command(&env, &["workflow", "cancel", &id]);
    assert!(canceled.status.success(), "{}", text(&canceled));
    let canceled_view = show(&env, &id);
    assert!(
        canceled_view["record"]["bounds"].get("paused").is_none()
            && canceled_view["run"].get("timeout_paused").is_none(),
        "canceled run must clear paused mark in --json: {canceled_view:#}"
    );
    let canceled_human = text(&command(&env, &["workflow", "show", &id]));
    assert!(
        canceled_human.contains("· timeout 1h")
            && !canceled_human.contains("paused")
            && !canceled_human.contains("waits on you"),
        "canceled run must not show paused timeout: {canceled_human}"
    );

    let resumed = command(&env, &["workflow", "resume", &id, "--timeout", "2h"]);
    assert!(resumed.status.success(), "{}", text(&resumed));

    let resumed_view = show(&env, &id);
    assert!(
        resumed_view["record"]["bounds"].get("paused").is_none()
            && resumed_view["run"].get("timeout_paused").is_none(),
        "{resumed_view:#}"
    );
    let human = text(&command(&env, &["workflow", "show", &id]));
    assert!(
        human.contains("· timeout 2h") && !human.contains("paused"),
        "{human}"
    );
    let canceled = command(&env, &["workflow", "cancel", &id]);
    assert!(canceled.status.success(), "{}", text(&canceled));
}

#[test]
fn show_step_view_exit_codes_and_failed_wait_work_end_to_end() {
    let env = room();
    install(
        &env,
        "diagnose",
        concat!(
            "phase('check')\n",
            "try {\n",
            "  await shell({ label: 'ship cut', command: 'for i in $(seq 1 24); do echo \"line $i\" >&2; done; echo \"could not set branch\" >&2; exit 1', timeout: '1m' })\n",
            "} catch (_) {}\n",
            "phase('report')\n",
            "await shell({ label: 'verdict', command: 'printf %s \\'{\"outcome\":\"kept\",\"reason\":\"draft\"}\\'', timeout: '1m' })\n",
            "return { ok: true }\n",
        ),
    );
    let id = start(&env, "diagnose");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");

    let run_out = command(&env, &["workflow", "show", &id]);
    assert!(run_out.status.success(), "{}", text(&run_out));
    let run_human = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        run_human.contains("1 of 2 steps failed")
            && run_human.contains("── check ")
            && run_human.contains("── report ")
            && run_human.contains("ship cut")
            && run_human.contains("exit 1 · could not set branch")
            && run_human.contains("outcome  kept")
            && run_human.contains("reason   draft")
            && run_human.contains(&format!("→ rimz workflow show {id} 1"))
            && !run_human.contains('{'),
        "{run_human}"
    );
    // Piped stdout gets 100-column phase rules and no ANSI codes.
    let rule = run_human
        .lines()
        .find(|line| line.starts_with("── check "))
        .expect("phase rule");
    assert_eq!(rule.chars().count(), 100, "{rule}");
    assert!(!run_human.contains("\x1b["), "{run_human}");

    // Follow the printed `→` command directly.
    let step_out = command(&env, &["workflow", "show", &id, "1"]);
    assert!(step_out.status.success(), "{}", text(&step_out));
    let step_human = String::from_utf8_lossy(&step_out.stdout);
    assert!(
        step_human.contains("diagnose · step 1 of 2 · check")
            && step_human.contains("── Why it ended ")
            && step_human.contains("the command exited 1")
            && step_human.contains("last 20 of 25 lines")
            && step_human.contains("could not set branch")
            && step_human.contains("── Input ")
            && step_human.contains("── Files "),
        "{step_human}"
    );

    let step_json_out = command(&env, &["workflow", "show", &id, "1", "--json"]);
    assert!(step_json_out.status.success(), "{}", text(&step_json_out));
    let step_json: Value = serde_json::from_slice(&step_json_out.stdout).unwrap();
    assert_eq!(step_json["step"]["number"], 1);
    assert_eq!(step_json["step"]["label"], "ship cut");
    assert_eq!(step_json["log"]["lines"], 25);
    assert_eq!(step_json["log"]["tail"].as_array().unwrap().len(), 20);
    assert!(step_json.get("conversation").is_none());
    assert!(step_json.get("steps").is_none());

    // Step exit codes: out of range -> 1; zero, non-integer, or --full without STEP -> 2.
    let too_high = command(&env, &["workflow", "show", &id, "25"]);
    assert_eq!(too_high.status.code(), Some(1), "{}", text(&too_high));
    assert!(
        text(&too_high).contains(&format!("run {id} has no step 25; its steps are 1 to 2")),
        "{}",
        text(&too_high)
    );
    for bad in [
        vec!["workflow", "show", &id, "0"],
        vec!["workflow", "show", &id, "abc"],
        vec!["workflow", "show", &id, "--full"],
    ] {
        let out = command(&env, &bad);
        assert_eq!(out.status.code(), Some(2), "{bad:?}: {}", text(&out));
    }

    // Uncaught failing step: `workflow wait` names the failed step and `show` offers resume.
    install(
        &env,
        "failfast",
        "await shell({ command: 'echo boom >&2; exit 2', timeout: '1m' })",
    );
    let fail_id = start(&env, "failfast");
    let (fail_code, fail_waited) = wait(&env, &fail_id, "60s");
    assert_eq!(fail_code, Some(1), "{fail_waited}");
    assert!(
        fail_waited.contains(&format!("{fail_id} (failfast): failed at step 1:")),
        "{fail_waited}"
    );
    let fail_show = text(&command(&env, &["workflow", "show", &fail_id]));
    assert!(
        fail_show.contains(&format!("→ rimz workflow show {fail_id} 1"))
            && fail_show.contains(&format!("→ rimz workflow resume {fail_id}")),
        "{fail_show}"
    );

    // Launch-cap ending: the step `report_text` and `wait` name lives only in `ended.open`, and
    // `rimz workflow show <id> <step>` resolves it end-to-end.
    install(
        &env,
        "launchcap",
        concat!(
            "await shell({ command: 'printf ok', timeout: '1m' })\n",
            "await agent({ profile: 'no-such-profile', prompt: 'hi', timeout: '1m' })\n",
        ),
    );
    let cap_start = command(
        &env,
        &["workflow", "run", "launchcap", "--max-launches", "0"],
    );
    assert!(cap_start.status.success(), "{}", text(&cap_start));
    let cap_id = String::from_utf8_lossy(&cap_start.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("the receipt names the run: {}", text(&cap_start)))
        .to_owned();
    let (cap_code, cap_waited) = wait(&env, &cap_id, "60s");
    assert_eq!(cap_code, Some(1), "{cap_waited}");
    assert!(
        cap_waited.contains(&format!("{cap_id} (launchcap): failed at step 2:")),
        "{cap_waited}"
    );
    let cap_step_out = command(&env, &["workflow", "show", &cap_id, "2"]);
    assert!(cap_step_out.status.success(), "{}", text(&cap_step_out));
    let cap_step = String::from_utf8_lossy(&cap_step_out.stdout);
    assert!(
        cap_step.contains("launchcap · step 2 of 2") && cap_step.contains("launch cap of 0"),
        "{cap_step}"
    );
}

#[test]
fn thrown_failure_with_invalid_step_reports_run_form_and_command_exits_zero() {
    use rimz::store::message::{HarnessNotice, MessageSender};

    let env = room();
    crate::common::wait::register_calling_agent(&env);
    let caller_env = [
        ("RIMZ_AGENT_ID", "launch-session"),
        ("RIMZ_AGENT_KIND", "claude"),
        ("RIMZ_AGENT_NAME", "planner"),
    ];

    for (name, bad_step) in [("bad-zero", 0_u64), ("bad-high", 99)] {
        install(
            &env,
            name,
            &format!("throw {{ block: 'shell', cause: 'exit', reason: 'boom', step: {bad_step} }}"),
        );
        let run_out = env
            .rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "run", name])
            .envs(caller_env)
            .output()
            .unwrap();
        assert!(run_out.status.success(), "{}", text(&run_out));
        let id = String::from_utf8_lossy(&run_out.stdout)
            .split_whitespace()
            .find(|word| word.starts_with("wf_"))
            .unwrap_or_else(|| panic!("receipt names run: {}", text(&run_out)))
            .to_owned();

        let (code, waited) = wait(&env, &id, "60s");
        assert_eq!(code, Some(1), "{name}: {waited}");
        assert!(
            waited.contains(&format!("{id} ({name}): failed: boom")),
            "{name}: wait must not print forged step {bad_step}: {waited}"
        );

        let reports: Vec<String> = env
            .store()
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|m| {
                matches!(
                    m.sender,
                    MessageSender::Harness {
                        notice: HarnessNotice::WorkflowReport
                    }
                )
            })
            .map(|m| m.text)
            .collect();
        let report = reports
            .iter()
            .find(|text| text.starts_with(&format!("workflow run {id} ")))
            .unwrap_or_else(|| panic!("{name}: missing WORKFLOW_REPORT for {id}: {reports:#?}"));
        let history = report
            .lines()
            .find(|line| line.starts_with("history: "))
            .unwrap_or_else(|| panic!("{name}: missing history line in report:\n{report}"));
        assert_eq!(
            history,
            format!("history: rimz workflow show {id}"),
            "{name}: report must print the run form, not forged step {bad_step}:\n{report}"
        );

        // Execute the exact command printed in `history:`.
        let cmd_args: Vec<&str> = history
            .strip_prefix("history: rimz ")
            .unwrap()
            .split_whitespace()
            .collect();
        let show_out = command(&env, &cmd_args);
        assert!(
            show_out.status.success(),
            "{name}: printed command `{history}` must exit 0: {}",
            text(&show_out)
        );
    }
}

fn write_child(env: &Env, workflow: &str, file: &str, body: &str) {
    let dir = env.rimz_home().join("workflows").join(workflow);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(file),
        format!(
            "export const meta = {{ name: '{file}', description: 'child' }}\n\
             export default async function () {{\n{body}\n}}\n"
        ),
    )
    .unwrap();
}

fn show_step_json(env: &Env, id: &str, step: u64) -> Value {
    let step_arg = step.to_string();
    let output = command(env, &["workflow", "show", id, &step_arg, "--json"]);
    assert!(output.status.success(), "{}", text(&output));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn show_step_human(env: &Env, id: &str, step: u64) -> String {
    let step_arg = step.to_string();
    let output = command(env, &["workflow", "show", id, &step_arg]);
    assert!(output.status.success(), "{}", text(&output));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn workflow_show_step_view_r4_1_omits_settled_grandchild_from_dropped_steps() {
    let env = room();
    install(
        &env,
        "r4-1",
        "const out = await workflow({ path: 'outer.js' })\n\
         await shell({ command: 'exit 1', timeout: '1m' })\n\
         return out",
    );
    write_child(
        &env,
        "r4-1",
        "outer.js",
        "workflow({ path: 'mid.js' })\n\
         await now()\n\
         return 'outer'",
    );
    write_child(
        &env,
        "r4-1",
        "mid.js",
        "return await workflow({ path: 'inner.js' })",
    );
    write_child(
        &env,
        "r4-1",
        "inner.js",
        "await watch({ when: 'ci=passed' })\nreturn 'inner'",
    );

    let id = start(&env, "r4-1");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(1), "{waited}");

    // Edit inner.js so it no longer awaits the watch, and resume.
    write_child(
        &env,
        "r4-1",
        "inner.js",
        "watch({ when: 'ci=passed' })\nreturn 'inner'",
    );
    let resumed = command(&env, &["workflow", "resume", &id]);
    assert!(resumed.status.success(), "{}", text(&resumed));
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(1), "{waited}");

    let step1_human = show_step_human(&env, &id, 1);
    assert!(
        !step1_human.contains("stopped with the call"),
        "call 1 view must not list settled step 3 (or 4) as stopped:\n{step1_human}"
    );
    let step1_json = show_step_json(&env, &id, 1);
    let child_numbers: Vec<u64> = step1_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["number"].as_u64().unwrap())
        .collect();
    assert!(
        !child_numbers.contains(&3) && !child_numbers.contains(&4),
        "call 1 JSON steps must omit settled grandchild 3 and its drop 4: {step1_json:#}"
    );
    let step3_json = show_step_json(&env, &id, 3);
    assert_eq!(step3_json["step"]["state"], "done", "{step3_json:#}");
    assert_eq!(step3_json["step"]["result"], "inner", "{step3_json:#}");
}

#[test]
fn workflow_show_step_view_r4_2_omits_stale_dropped_steps_from_timed_out_child_and_points_no_command_to_root_step()
 {
    use rimz::ids::WorkflowRunId;
    use rimz::store::workflow_run as store;

    let env = room();
    install(
        &env,
        "r4-2",
        "let out\n\
         try {\n\
           out = await workflow({ path: 'child.js', timeout: '10m' })\n\
         } catch (e) {\n\
           out = e.cause\n\
         }\n\
         await watch({ label: 'root-watch', when: 'pr.review=approved' })\n\
         return out",
    );
    write_child(
        &env,
        "r4-2",
        "child.js",
        "watch({ label: 'slow1', when: 'ci=passed' })\n\
         await watch({ label: 'slow2', when: 'pr=merged' })",
    );

    let id = start(&env, "r4-2");
    // Expire call 1 deterministically without sleeping, then advance so it records `dropped: [2,
    // 3]`.
    let run_id = WorkflowRunId::parse(&id).unwrap();
    let paths = env.state_path_for(&env.project_root).workflow_run(&run_id);
    let mut record = store::load(&paths).unwrap().unwrap();
    record.open.get_mut(&1).unwrap().expires = Some(record.created_at);
    rimz::disk::atomic::write_temp_then_rename(&paths.record, &record).unwrap();
    let adv = command(&env, &["workflow", "advance", &id]);
    assert!(adv.status.success(), "{}", text(&adv));

    let canceled = command(&env, &["workflow", "cancel", &id]);
    assert!(canceled.status.success(), "{}", text(&canceled));

    // Edit child.js to await one step of a different block so step 3 becomes the root's watch.
    write_child(
        &env,
        "r4-2",
        "child.js",
        "await shell({ label: 'only-child', command: 'echo never', timeout: '1m' })",
    );
    let resumed = command(&env, &["workflow", "resume", &id]);
    assert!(resumed.status.success(), "{}", text(&resumed));

    let step1_human = show_step_human(&env, &id, 1);
    assert!(
        !step1_human.contains("stopped with the call")
            && !step1_human.contains("ci=passed")
            && !step1_human.contains("pr=merged"),
        "call 1 view must list neither 2 nor 3 as stopped:\n{step1_human}"
    );
    let step1_json = show_step_json(&env, &id, 1);
    let steps = step1_json["steps"].as_array().unwrap();
    assert!(
        steps.is_empty(),
        "call 1 JSON steps must list neither 2 nor 3: {step1_json:#}"
    );
    let root_cmd = format!("workflow show {id} 3");
    let next_cmds: Vec<&str> = step1_json["next"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["command"].as_str())
        .collect();
    assert!(
        !next_cmds.iter().any(|cmd| cmd.contains(&root_cmd)) && !step1_human.contains(&root_cmd),
        "call 1 view must print no step command opening the root's step 3:\n{step1_human}\n{step1_json:#}"
    );
    let step3_json = show_step_json(&env, &id, 3);
    assert_eq!(step3_json["step"]["label"], "root-watch", "{step3_json:#}");
    assert!(step3_json["step"]["parent"].is_null(), "{step3_json:#}");

    let cleanup = command(&env, &["workflow", "cancel", &id]);
    assert!(cleanup.status.success(), "{}", text(&cleanup));
}

#[test]
fn workflow_show_step_view_nested_closes_keep_each_closing_calls_own_dropped_steps() {
    let env = room();
    install(
        &env,
        "nested-close",
        "const out = await workflow({ path: 'outer.js' })\n\
         await shell({ command: 'exit 1', timeout: '1m' })\n\
         return out",
    );
    write_child(
        &env,
        "nested-close",
        "outer.js",
        "watch({ when: 'ci=passed' })\n\
         const t = now()\n\
         workflow({ path: 'inner.js' })\n\
         await t\n\
         return 'outer'",
    );
    write_child(
        &env,
        "nested-close",
        "inner.js",
        "watch({ when: 'pr=merged' })\n\
         await watch({ when: 'pr.review=approved' })\n\
         return 'inner'",
    );

    let id = start(&env, "nested-close");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(1), "{waited}");
    let before_numbers: Vec<u64> = show_step_json(&env, &id, 1)["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["number"].as_u64().unwrap())
        .collect();
    assert_eq!(
        before_numbers,
        [2, 3, 4, 5, 6],
        "initial call 1 view must include dropped inner steps 4, 5, 6"
    );

    // Now edit inner.js so inner (step 4) closes before outer (step 1) in the same replay.
    write_child(
        &env,
        "nested-close",
        "inner.js",
        "watch({ when: 'pr=merged' })\nreturn 'inner'",
    );
    let resumed = command(&env, &["workflow", "resume", &id]);
    assert!(resumed.status.success(), "{}", text(&resumed));
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(1), "{waited}");

    let step1_human = show_step_human(&env, &id, 1);
    assert!(
        step1_human.contains("ci=passed")
            && !step1_human.contains("pr=merged")
            && !step1_human.contains("pr.review=approved"),
        "call 1 view must keep only outer's dropped step 2, not inner's 5 or 6:\n{step1_human}"
    );
    let step1_json = show_step_json(&env, &id, 1);
    let numbers: Vec<u64> = step1_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["number"].as_u64().unwrap())
        .collect();
    assert_eq!(
        numbers,
        [2, 3, 4],
        "call 1 steps must hold dropped 2, now 3, and done inner 4 only: {step1_json:#}"
    );
}

#[test]
fn workflow_show_step_view_refreshes_summary_for_edited_same_block_dropped_call() {
    let env = room();
    install(
        &env,
        "refresh-summary",
        "const a = await workflow({ path: 'child.js' })\n\
         await shell({ command: 'exit 1', timeout: '1m' })\n\
         return a",
    );
    write_child(
        &env,
        "refresh-summary",
        "child.js",
        "watch({ when: 'ci=passed' })\nawait now()\nreturn 'same'",
    );

    let id = start(&env, "refresh-summary");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(1), "{waited}");

    write_child(
        &env,
        "refresh-summary",
        "child.js",
        "watch({ when: 'pr=merged' })\nawait now()\nreturn 'same'",
    );
    let resumed = command(&env, &["workflow", "resume", &id]);
    assert!(resumed.status.success(), "{}", text(&resumed));
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(1), "{waited}");

    let step1_human = show_step_human(&env, &id, 1);
    assert!(
        step1_human.contains("pr=merged") && !step1_human.contains("ci=passed"),
        "call 1 view must print refreshed summary pr=merged instead of ci=passed:\n{step1_human}"
    );
    let step1_json = show_step_json(&env, &id, 1);
    let step2 = step1_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["number"] == 2)
        .expect("dropped step 2 present");
    assert_eq!(step2["summary"], "pr=merged", "{step1_json:#}");
}

#[test]
fn meta_args_is_checked_on_validate_and_run() {
    let env = room();
    let write_workflow = |name: &str, text: &str| {
        let dir = env.rimz_home().join("workflows").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("workflow.js"), text).unwrap();
    };
    write_workflow(
        "strict",
        "export const meta = {\n\
           name: 'strict',\n\
           description: 'Strict args',\n\
           args: '{ base: string, limit?: integer }',\n\
         }\n\
         export default async function () { return args }\n",
    );
    write_workflow(
        "triage",
        "export const meta = {\n\
           name: 'triage',\n\
           description: 'All optional',\n\
           args: '{ notes_dir?: string }',\n\
         }\n\
         export default async function () { return { undef: args === undefined } }\n",
    );
    write_workflow(
        "bad-schema",
        "export const meta = {\n\
           name: 'bad-schema',\n\
           description: 'Bad',\n\
           args: { type: 'object', additionalProperties: false },\n\
         }\n\
         export default async function () { return 1 }\n",
    );

    // `validate` prints `name: description` for valid meta.args and refuses malformed schema.
    let ok_val = command(&env, &["workflow", "validate", "strict"]);
    assert!(ok_val.status.success(), "{}", text(&ok_val));
    assert_eq!(
        String::from_utf8_lossy(&ok_val.stdout),
        "strict: Strict args\n"
    );

    let bad_val = command(&env, &["workflow", "validate", "bad-schema"]);
    let bad_val_text = text(&bad_val);
    assert_eq!(bad_val.status.code(), Some(1), "{bad_val_text}");
    assert!(
        bad_val_text.contains(
            "line 1: `meta`: `args`: JSON Schema is no longer accepted; write a type string such as `{ verdict: 'pass' | 'fail' }`"
        ),
        "{bad_val_text}"
    );

    // `run` refuses malformed schema, missing required, explicit null on object schemas, and
    // unknown keys, leaving no run home.
    for (label, argv, expected) in [
        (
            "malformed schema",
            &["workflow", "run", "bad-schema"][..],
            "the workflow's script does not load: line 1: `meta`: `args`: JSON Schema is no longer accepted; write a type string such as `{ verdict: 'pass' | 'fail' }`",
        ),
        (
            "missing required absent",
            &["workflow", "run", "strict"][..],
            "the workflow's args do not fit its schema: `args` lacks the required `base`",
        ),
        (
            "explicit null on strict object",
            &["workflow", "run", "strict", "--args", "null"][..],
            "the workflow's args do not fit its schema: `args` is not `object`",
        ),
        (
            "explicit null on all-optional object",
            &["workflow", "run", "triage", "--args", "null"][..],
            "the workflow's args do not fit its schema: `args` is not `object`",
        ),
        (
            "unknown key",
            &[
                "workflow",
                "run",
                "strict",
                "--args",
                r#"{"base":"main","bogus":1}"#,
            ][..],
            "the workflow's args do not fit its schema: `args` has unknown key `bogus`; expected one of `base`, `limit`",
        ),
    ] {
        let out = command(&env, argv);
        let said = text(&out);
        assert_eq!(out.status.code(), Some(1), "{label}: {said}");
        assert!(
            said.contains(expected),
            "{label}: expected {expected:?} in {said}"
        );
    }
    assert_eq!(homes(&env), 0, "refused starts must leave no run home");

    // All-optional starts with no `--args` and sees `args === undefined`.
    let id = start(&env, "triage");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &id)["record"]["ended"]["ending"],
        json!({ "state": "done", "result": { "undef": true } })
    );

    // Valid `--args` runs and returns them.
    let ok_run = command(
        &env,
        &["workflow", "run", "strict", "--args", r#"{"base":"main"}"#],
    );
    assert!(ok_run.status.success(), "{}", text(&ok_run));
    let id = String::from_utf8_lossy(&ok_run.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap()
        .to_owned();
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &id)["record"]["ended"]["ending"],
        json!({ "state": "done", "result": { "base": "main" } })
    );
}

#[test]
fn script_schedule_books_agent_schema_as_raw_type_string() {
    let env = room();
    install(
        &env,
        "book-typed",
        "const booked = (await schedule({\n\
           name: 'typed-agent',\n\
           trigger: 'at',\n\
           value: '5m',\n\
           tool: 'agent',\n\
           arguments: {\n\
             profile: 'claude',\n\
             prompt: 'grade it',\n\
             schema: \"{ verdict: 'pass' | 'fail' }\",\n\
           },\n\
         })).id\n\
         const refused = await schedule({\n\
           name: 'json-schema-agent',\n\
           trigger: 'at',\n\
           value: '5m',\n\
           tool: 'agent',\n\
           arguments: {\n\
             profile: 'claude',\n\
             prompt: 'grade it',\n\
             schema: { type: 'object' },\n\
           },\n\
         }).catch(onCause('invalid', f => [f.cause, f.reason]))\n\
         return { booked, refused }",
    );
    let id = start(&env, "book-typed");
    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    assert_eq!(
        shown["record"]["ended"]["ending"],
        json!({
            "state": "done",
            "result": {
                "booked": "schedule:typed-agent",
                "refused": [
                    "invalid",
                    "`arguments`: `schema`: JSON Schema is no longer accepted; write a type string such as `{ verdict: 'pass' | 'fail' }`"
                ],
            }
        })
    );
    let state = env.state_path_for(&env.project_root);
    let instances_path = state.root.join("records/loop-instances.json");
    let tasks: Value = serde_json::from_slice(&fs::read(&instances_path).unwrap()).unwrap();
    let args = tasks["typed-agent"]["args"].as_array().unwrap();
    assert!(
        args.iter()
            .any(|arg| arg.as_str() == Some("--schema={ verdict: 'pass' | 'fail' }")),
        "expected raw --schema=<type text> in booked args: {args:?}"
    );
    assert!(tasks.get("json-schema-agent").is_none(), "{tasks:#}");
}

#[cfg(unix)]
#[test]
fn workflow_repo_team_seat_hook_trust_refusal_advises_bare_kind() {
    let env = room();
    let workspace = env.resolve_workspace(&env.project_root);
    env.install_agent_hooks("codex");
    crate::common::trust_codex_project(&env, &env.project_root);
    fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_repo_definition(
        &env,
        "agents",
        "scout",
        "description: Scout.\nharness: claude\nmode: ask\ntools: []",
        "Scout.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "worker",
        "description: Worker.\nharness: codex\nmode: ask\ntools: []",
        "Work.",
    );
    crate::common::write_repo_definition(
        &env,
        "teams",
        "forge",
        "leader: scout\nlayout: scout,worker\nstages: [Plan, Build]\nroles:\n  - {role: scout, profile: scout, owns: [Plan]}\n  - {role: worker, profile: worker, owns: [Build]}",
        "Work.",
    );
    install_repo_workflow(
        &env.project_root,
        "team-seat-trust",
        &workflow_script(
            "team-seat-trust",
            "Repo workflow launching a repo team seat",
            None,
            "try {\n\
               await agent({ profile: 'forge.worker', prompt: 'work' })\n\
               return { unexpected: true }\n\
             } catch (e) {\n\
               return { cause: e.cause, reason: e.reason }\n\
             }",
        ),
    );
    let trust_grant = command(&env, &["trust", "grant"]);
    assert!(trust_grant.status.success(), "{}", text(&trust_grant));

    let shim = crate::common::write_env_dump_shim(&env, "codex");
    let shell = crate::common::write_fake_login_shell(&env, "workflow-team-seat-shell", &[]);
    let mux_log = env.home_root.join("workflow-team-seat-mux.log");

    let started = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "team-seat-trust"])
        .env("PATH", crate::common::path_with_front(&shim))
        .env("SHELL", &shell)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &mux_log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started));
    let id = String::from_utf8_lossy(&started.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("the receipt names the run: {}", text(&started)))
        .to_owned();

    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}\n{shown:#}");
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(result["cause"], "invalid", "{result:#}");
    let reason = result["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("expected string refusal reason: {result:#}"));
    assert_eq!(
        reason,
        "codex account `default` has untrusted RimZ hooks, and only the user can trust them: \
         run `rimz agents codex` once and choose \"Trust all and continue\"",
        "TOML team-seat workflow refusal must advise the bare kind:\n{reason}"
    );
    assert!(
        !reason.contains("rimz agents worker"),
        "refusal must not advise the seat profile:\n{reason}"
    );
    let trace = fs::read_to_string(&mux_log).unwrap_or_default();
    assert!(
        !trace.contains("new-pane") && !trace.contains("new-tab"),
        "refused workflow launch must not open a mux pane or tab:\n{trace}"
    );
}

#[test]
fn run_args_from_stdin_passes_value_checks_meta_args_and_refuses_bad_input() {
    let env = room();
    let dir = env.rimz_home().join("workflows/strict");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("workflow.js"),
        "export const meta = {\n\
           name: 'strict',\n\
           description: 'Strict args',\n\
           args: '{ base: string, limit?: integer }',\n\
         }\n\
         export default async function () { return args }\n",
    )
    .unwrap();

    let run_with_stdin = |args: &[&str], payload: &str| {
        let mut cmd = env.rimz();
        cmd.current_dir(&env.project_root)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        env.spawn_payload(cmd, payload).wait_with_output().unwrap()
    };

    // Multiline JSON (heredoc / redirected file) through `--args -` reaches the run record and
    // script identically to an inline value.
    let run_stdin = run_with_stdin(
        &["workflow", "run", "strict", "--args", "-"],
        "{\n  \"base\": \"main\",\n  \"limit\": 2\n}\n",
    );
    let id = receipt_id(&run_stdin);
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let shown = show(&env, &id);
    assert_eq!(
        shown["record"]["args"],
        json!({ "base": "main", "limit": 2 }),
        "{shown:#}"
    );
    assert_eq!(
        shown["record"]["ended"]["ending"],
        json!({ "state": "done", "result": { "base": "main", "limit": 2 } }),
        "{shown:#}"
    );

    let before_refusals = homes(&env);

    // `meta.args` checks the value read from stdin just as it checks an inline value.
    let bad_schema = run_with_stdin(
        &["workflow", "run", "strict", "--args", "-"],
        r#"{"base":"main","bogus":1}"#,
    );
    let said = text(&bad_schema);
    assert_eq!(bad_schema.status.code(), Some(1), "{said}");
    assert!(
        said.contains(
            "the workflow's args do not fit its schema: `args` has unknown key `bogus`; expected one of `base`, `limit`"
        ),
        "{said}"
    );

    // Usage refusals exit 2.
    for (label, argv, payload, expected_suffix) in [
        (
            "inline non-JSON",
            &["workflow", "run", "strict", "--args", "{goal"][..],
            "",
            "`--args` is not JSON: key must be a string at line 1 column 2\n",
        ),
        (
            "empty stdin",
            &["workflow", "run", "strict", "--args", "-"][..],
            "",
            "`--args -`: stdin is empty; pipe the JSON in, e.g. `--args - < job.json`\n",
        ),
    ] {
        let out = run_with_stdin(argv, payload);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{label}: {stderr}");
        assert!(
            stderr.ends_with(expected_suffix),
            "{label}: expected suffix {expected_suffix:?}, got: {stderr:?}"
        );
        assert!(
            out.stdout.is_empty(),
            "{label}: unexpected stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    assert_eq!(
        homes(&env),
        before_refusals,
        "refused starts must leave no run home"
    );
}

#[cfg(unix)]
fn run_on_pty(env: &Env, args: &[&str], extra_env: &[(&str, &str)]) -> (u32, String) {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::Read as _;
    use std::time::{Duration, Instant};

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 180,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.args(args);
    command.cwd(&env.project_root);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).replace("\r\n", "\n")
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("command hung on terminal stdin ({args:?})");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(pair.master);
    (status.exit_code(), output.join().unwrap())
}

#[cfg(unix)]
#[test]
fn args_stdin_refuses_terminal_on_run_try_and_in_view_forward() {
    const EXPECTED: &str = "`--args -` reads JSON from stdin, which is a terminal; pipe or redirect it, e.g. `--args - < job.json`";

    let env = room();
    install(&env, "echo", "return args");
    let script = env.project_root.join("script.js");
    fs::write(
        &script,
        "export const meta = { name: 'echo', description: 'Returns its args' }\n\
         export default async function () { return args }\n",
    )
    .unwrap();
    let script_arg = script.to_string_lossy().into_owned();

    struct Case<'a> {
        label: &'a str,
        argv: Vec<&'a str>,
        extra_env: Vec<(&'a str, &'a str)>,
    }
    #[cfg(target_os = "linux")]
    let missing_sock = env
        .runtime_root
        .join("missing-relay.sock")
        .display()
        .to_string();
    let cases = [
        Case {
            label: "host run --args -",
            argv: vec!["workflow", "run", "echo", "--args", "-"],
            extra_env: vec![],
        },
        Case {
            label: "try --args -",
            argv: vec!["workflow", "try", &script_arg, "--args", "-"],
            extra_env: vec![],
        },
        #[cfg(target_os = "linux")]
        Case {
            label: "in-view forward run --args -",
            argv: vec!["workflow", "run", "echo", "--args", "-"],
            extra_env: vec![
                (rimz::config::Isolation::SCOPED_HOST_PATHS_ENV, "[]"),
                ("RIMZ_HOST_MNT_NS", "0:0"),
                ("RIMZ_HOST_RELAY", missing_sock.as_str()),
            ],
        },
    ];

    for case in cases {
        let (code, output) = run_on_pty(&env, &case.argv, &case.extra_env);
        assert_eq!(code, 2, "{}: {output:?}", case.label);
        assert!(
            output.contains(EXPECTED),
            "{}: expected {EXPECTED:?} in {output:?}",
            case.label
        );
    }
    assert_eq!(homes(&env), 0, "terminal refusals must leave no run home");
}

#[test]
fn catalog_lists_home_workflows_multiline_args_errors_empty_and_json() {
    let env = Env::new();

    // Empty installed set: exits 0 without a room and prints the one-line empty state.
    let empty = command(&env, &["workflow", "catalog"]);
    assert!(empty.status.success(), "{}", text(&empty));
    insta::assert_snapshot!(
        String::from_utf8_lossy(&empty.stdout)
            .replace(&env.agents_home().display().to_string(), "<home>"),
        @"No workflows installed. Add .rimz/workflows/<name>/workflow.js, <home>/workflows/<name>/workflow.js, or install a pack with `rimz packs install crew`."
    );
    let empty_json = command(&env, &["workflow", "catalog", "--json"]);
    assert!(empty_json.status.success(), "{}", text(&empty_json));
    let parsed_empty: Value = serde_json::from_slice(&empty_json.stdout)
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", text(&empty_json)));
    assert_eq!(parsed_empty, json!([]));

    // Home workflow with no args (extends existing `install` fixture).
    install(&env, "echo", "return 1");

    // Home workflow with multi-line template-literal args and a folder name that differs from
    // `meta.name`, plus a body that does not parse as JS so we prove no script runs.
    let workflows = env.agents_home().join("workflows");
    fs::create_dir_all(workflows.join("land")).unwrap();
    fs::write(
        workflows.join("land/workflow.js"),
        concat!(
            "export const meta = {\n",
            "  name: 'land-script',\n",
            "  description: 'Carry a finished PR to merge',\n",
            "  args: `{\n",
            "  pr?: integer,\n",
            "  base?: string,\n",
            "}`,\n",
            "}\n",
            "this is not valid js (\n",
        ),
    )
    .unwrap();

    // Home workflow carrying terminal escape sequences in description and multi-line args.
    fs::create_dir_all(workflows.join("escapes")).unwrap();
    fs::write(
        workflows.join("escapes/workflow.js"),
        concat!(
            "export const meta = {\n",
            "  name: 'escapes',\n",
            "  description: 'safe \\x1b[31mred\\x1b[0m line\\r\\nsecond',\n",
            "  args: `{\n",
            "  // \\x1b[31mnote\\x1b[0m\n",
            "  target: string,\n",
            "}`,\n",
            "}\n",
            "export default async function () {}\n",
        ),
    )
    .unwrap();

    // Error rows: missing workflow.js, table-format workflow.toml, bad meta, unreadable script.
    fs::create_dir_all(workflows.join("missing")).unwrap();
    fs::create_dir_all(workflows.join("legacy")).unwrap();
    fs::write(workflows.join("legacy/workflow.toml"), "name = 'legacy'\n").unwrap();
    fs::create_dir_all(workflows.join("bad-meta")).unwrap();
    fs::write(
        workflows.join("bad-meta/workflow.js"),
        "export default async function () {}\n",
    )
    .unwrap();
    fs::create_dir_all(workflows.join("unreadable")).unwrap();
    fs::write(workflows.join("unreadable/workflow.js"), [0xff, 0xfe]).unwrap();

    let human = command(&env, &["workflow", "catalog"]);
    assert!(human.status.success(), "{}", text(&human));
    assert!(
        human.stderr.is_empty(),
        "catalog must keep stderr empty on success: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let stdout = String::from_utf8_lossy(&human.stdout);
    let normalized = stdout.replace(&env.agents_home().display().to_string(), "<home>");
    insta::assert_snapshot!(normalized, @r"
    bad-meta [home]
      error: the workflow's script does not load: line 1: a workflow script starts with `export const meta = { name, description }`

    echo [home]
      a fixture
      args: no args declared

    escapes [home]
      safe \u{1b}[31mred\u{1b}[0m line\r\nsecond
      args: {
              // \u{1b}[31mnote\u{1b}[0m
              target: string,
            }

    land [home]
      Carry a finished PR to merge
      args: {
              pr?: integer,
              base?: string,
            }

    legacy [home]
      error: <home>/workflows/legacy/workflow.toml is a table-format workflow, a format RimZ no longer runs; write its steps as a script in <home>/workflows/legacy/workflow.js (`rimz workflow types` prints the globals a script calls)

    missing [home]
      error: <home>/workflows/missing: no workflow.js here

    unreadable [home]
      error: reading <home>/workflows/unreadable/workflow.js: stream did not contain valid UTF-8
    ");

    let json_out = command(&env, &["workflow", "catalog", "--json"]);
    assert!(json_out.status.success(), "{}", text(&json_out));
    let rows: Value = serde_json::from_slice(&json_out.stdout)
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", text(&json_out)));
    assert_eq!(
        rows,
        json!([
            {
                "name": "bad-meta",
                "origin": "home",
                "error": "the workflow's script does not load: line 1: a workflow script starts with `export const meta = { name, description }`",
            },
            {
                "name": "echo",
                "origin": "home",
                "description": "a fixture",
            },
            {
                "name": "escapes",
                "origin": "home",
                "description": "safe \u{001b}[31mred\u{001b}[0m line\r\nsecond",
                "args": "{\n  // \u{001b}[31mnote\u{001b}[0m\n  target: string,\n}",
            },
            {
                "name": "land",
                "origin": "home",
                "description": "Carry a finished PR to merge",
                "args": "{\n  pr?: integer,\n  base?: string,\n}",
            },
            {
                "name": "legacy",
                "origin": "home",
                "error": format!(
                    "{} is a table-format workflow, a format RimZ no longer runs; write its steps as a script in {} (`rimz workflow types` prints the globals a script calls)",
                    workflows.join("legacy/workflow.toml").display(),
                    workflows.join("legacy/workflow.js").display(),
                ),
            },
            {
                "name": "missing",
                "origin": "home",
                "error": format!("{}: no workflow.js here", workflows.join("missing").display()),
            },
            {
                "name": "unreadable",
                "origin": "home",
                "error": format!(
                    "reading {}: stream did not contain valid UTF-8",
                    workflows.join("unreadable/workflow.js").display()
                ),
            },
        ]),
        "{rows:#}"
    );

    // Unreadable home workflows dir fails with exit 1 (ENOTDIR works for every uid, root included).
    let broken = Env::new();
    fs::create_dir_all(broken.agents_home()).unwrap();
    fs::write(broken.agents_home().join("workflows"), "not a dir").unwrap();
    let failed = command(&broken, &["workflow", "catalog"]);
    assert_eq!(failed.status.code(), Some(1), "{}", text(&failed));
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains(&format!(
            "reading {}:",
            broken.agents_home().join("workflows").display()
        )),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn hand_started_workflow_team_seat_step_does_not_readd_to_live_team() {
    use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use rimz::store::event::{AgentLaunchState, EventEnvelope, EventKind};

    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);

    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "layout: lead,coder\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: \
         worker, owns: [Build]}\n  - {role: coder, profile: worker}",
        "Complete the work.",
    );

    let wt_new = command(&env, &["worktree", "new", "topic"]);
    assert!(wt_new.status.success(), "{}", text(&wt_new));
    let worktree =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "topic").unwrap();
    let worktree = fs::canonicalize(&worktree).unwrap_or(worktree);
    crate::common::trust_claude_project(&env, &worktree);

    let lane = rimz::worktree::own_lane(&env.project_root, &worktree);
    let lead = AgentLifecycleObservation {
        agent_name: Some("lead-pet".to_owned()),
        pane_id: Some(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap()),
        runtime_owner: Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "lead-sess",
            env.agent_owner_pid(),
            None,
        )),
        worktree_path: Some(worktree.display().to_string()),
        launch: LaunchParams {
            lane: Some(lane),
            team: Some("forge".to_owned()),
            role: Some("lead".to_owned()),
            ..Default::default()
        },
        ..AgentLifecycleObservation::new(Some("lead-sess".into()), LifecycleSignal::Registered)
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &lead,
        ))
        .unwrap();

    let shim = crate::common::write_env_dump_shim(&env, "claude");
    let shell = crate::common::write_fake_login_shell(&env, "workflow-readd-shell", &[]);
    let mux_log = env.home_root.join("workflow-readd-mux.log");

    install(
        &env,
        "readd-seat-step",
        "try {\n\
           await agent({ profile: 'forge.coder', worktree: 'topic', stay: true, prompt: 'work' })\n\
           return { unexpected: true }\n\
         } catch (e) {\n\
           return { cause: e.cause, reason: e.reason }\n\
         }",
    );

    let started = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "readd-seat-step"])
        .env("PATH", crate::common::path_with_front(&shim))
        .env("SHELL", &shell)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &mux_log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started));
    let id = String::from_utf8_lossy(&started.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("the receipt names the run: {}", text(&started)))
        .to_owned();

    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}\n{shown:#}");
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(
        result["unexpected"],
        serde_json::Value::Null,
        "hand-started workflow step must not re-add a seat to a live team: {result:#}"
    );
    assert_eq!(result["cause"], "invalid", "{result:#}");
    assert_eq!(
        result["reason"], "a cohort is already live in this checkout; nothing launched",
        "{result:#}"
    );
    let launches: Vec<_> = env
        .store()
        .read_events()
        .unwrap()
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind(),
                EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting
            )
        })
        .collect();
    assert!(launches.is_empty(), "launches={launches:?}");
    let trace = fs::read_to_string(&mux_log).unwrap_or_default();
    assert!(
        !trace.contains("new-pane") && !trace.contains("new-tab"),
        "refused workflow step must not open a mux pane or tab:\n{trace}"
    );
}

#[cfg(unix)]
#[test]
fn workflow_team_step_on_live_or_starting_lane_refuses_without_delivering_message() {
    use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use rimz::store::event::{AgentLaunchState, EventEnvelope, EventKind};

    for scenario in ["partly_live", "fully_live", "starting"] {
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);

        env.install_agent_hooks("claude");
        crate::common::trust_claude_project(&env, &env.project_root);
        fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        let workspace = env.resolve_workspace(&env.project_root);
        env.store().record_workspace(&workspace).unwrap();
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\ntools: []",
            "",
        );
        crate::common::write_definition(
            &env,
            "teams",
            "forge",
            "layout: lead,coder\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: \
             worker, owns: [Build]}\n  - {role: coder, profile: worker}",
            "Complete the work.",
        );

        let wt_new = command(&env, &["worktree", "new", "topic"]);
        assert!(wt_new.status.success(), "{scenario}: {}", text(&wt_new));
        let worktree =
            rimz::worktree::worktree_path(&env.project_root, &Default::default(), "topic").unwrap();
        let worktree = fs::canonicalize(&worktree).unwrap_or(worktree);
        crate::common::trust_claude_project(&env, &worktree);
        let lane = rimz::worktree::own_lane(&env.project_root, &worktree);

        let seed_live = |id: &str, name: &str, role: &str, pane: &str| {
            let obs = AgentLifecycleObservation {
                agent_name: Some(name.to_owned()),
                pane_id: Some(rimz::ids::PaneId::parse(pane).unwrap()),
                runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    id,
                    env.agent_owner_pid(),
                    None,
                )),
                worktree_path: Some(worktree.display().to_string()),
                launch: LaunchParams {
                    lane: Some(lane.clone()),
                    team: Some("forge".to_owned()),
                    role: Some(role.to_owned()),
                    ..Default::default()
                },
                ..AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered)
            };
            env.store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    "claude",
                    "SessionStart",
                    &obs,
                ))
                .unwrap();
        };

        match scenario {
            "partly_live" => {
                seed_live("lead-sess", "lead-pet", "lead", "zellij:terminal_3");
            }
            "fully_live" => {
                seed_live("lead-sess", "lead-pet", "lead", "zellij:terminal_3");
                seed_live("coder-sess", "coder-pet", "coder", "zellij:terminal_4");
            }
            "starting" => {
                let mut req = rimz::store::writer::AgentLaunchRequest {
                    login: rimz::store::writer::LaunchLogin::RoomDefault,
                    kind: rimz::ids::AgentKind::new_unchecked("claude"),
                    agent_id: rimz::ids::AgentSessionId::from("launch_starting_lead"),
                    name: rimz::store::writer::AgentLaunchName::Explicit("lead-pet".into()),
                    launch: LaunchParams {
                        lane: Some(lane.clone()),
                        team: Some("forge".to_owned()),
                        role: Some("lead".to_owned()),
                        launch_ordinal: Some(0),
                        ..Default::default()
                    },
                    run_id: None,
                    prompt: None,
                };
                req.launch.checkout = Some(worktree.display().to_string());
                let _ = env
                    .store()
                    .begin_agent_launch_batch(
                        &[req],
                        rimz::store::writer::AgentLaunchScope {
                            session_name: workspace.session_name.clone(),
                            cwd: worktree.clone(),
                            branch: Some("topic".into()),
                            description: None,
                        },
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }

        let launches_before = env
            .store()
            .read_events()
            .unwrap()
            .into_iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting
                )
            })
            .count();

        let shim = crate::common::write_env_dump_shim(&env, "claude");
        let shell = crate::common::write_fake_login_shell(&env, "workflow-team-shell", &[]);
        let mux_log = env.home_root.join(format!("workflow-team-{scenario}.log"));

        install(
            &env,
            "team-step",
            "try {\n\
               await team({ team: 'forge', worktree: 'topic', prompt: 'workflow brief' })\n\
               return { unexpected: true }\n\
             } catch (e) {\n\
               return { cause: e.cause, reason: e.reason }\n\
             }",
        );

        let started = env
            .rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "run", "team-step"])
            .env("PATH", crate::common::path_with_front(&shim))
            .env("SHELL", &shell)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &mux_log)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .output()
            .unwrap();
        assert!(started.status.success(), "{scenario}: {}", text(&started));
        let id = String::from_utf8_lossy(&started.stdout)
            .split_whitespace()
            .find(|word| word.starts_with("wf_"))
            .unwrap_or_else(|| panic!("the receipt names the run: {}", text(&started)))
            .to_owned();

        let (code, waited) = wait(&env, &id, "60s");
        let shown = show(&env, &id);
        assert_eq!(code, Some(0), "{scenario}: {waited}\n{shown:#}");
        let result = &shown["record"]["ended"]["ending"]["result"];
        assert_eq!(
            result["unexpected"],
            serde_json::Value::Null,
            "{scenario}: {result:#}"
        );
        assert_eq!(result["cause"], "invalid", "{scenario}: {result:#}");
        assert_eq!(
            result["reason"], "a cohort is already live in this checkout; nothing launched",
            "{scenario}: {result:#}"
        );
        let launches_after = env
            .store()
            .read_events()
            .unwrap()
            .into_iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting
                )
            })
            .count();
        assert_eq!(
            launches_after, launches_before,
            "{scenario}: must launch nothing"
        );
        assert!(
            env.store().list_messages().unwrap().is_empty(),
            "{scenario}: workflow team step must deliver no message to the live cohort"
        );
        let trace = fs::read_to_string(&mux_log).unwrap_or_default();
        assert!(
            !trace.contains("new-pane") && !trace.contains("new-tab"),
            "{scenario}: must open no mux pane or tab:\n{trace}"
        );
    }
}

fn install_repo_workflow(root: &Path, name: &str, script: &str) {
    let dir = root.join(".rimz/workflows").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("workflow.js"), script).unwrap();
}

fn workflow_script(name: &str, description: &str, args: Option<&str>, body: &str) -> String {
    let args_line = args
        .map(|schema| format!("  args: {schema},\n"))
        .unwrap_or_default();
    format!(
        "export const meta = {{\n  name: '{name}',\n  description: '{description}',\n{args_line}}}\n\
         export default async function () {{\n{body}\n}}\n"
    )
}

fn install_workflow_pack(env: &Env, packs: &[(&str, &[(&str, &str)])]) {
    let source = env.home_root.join("pack-source");
    fs::create_dir_all(&source).unwrap();
    let mut manifest = String::new();
    for (pack, workflows) in packs {
        manifest.push_str(&format!(
            "[[pack]]\nname = '{pack}'\ndescription = '{pack}'\npath = '{pack}'\n"
        ));
        for (name, script) in *workflows {
            let dir = source.join(pack).join("workflows").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("workflow.js"), script).unwrap();
        }
    }
    fs::write(source.join("rimz-packs.toml"), manifest).unwrap();
    let installed = command(env, &["packs", "install", &source.to_string_lossy()]);
    assert!(installed.status.success(), "{}", text(&installed));
}

#[test]
fn repo_workflows_precedence_trust_hold_refusal_and_worktree_root() {
    let env = room();
    install_workflow_pack(
        &env,
        &[(
            "crew",
            &[
                (
                    "ship",
                    &workflow_script("ship-pack", "Pack ship", None, "return 'pack-ship'"),
                ),
                (
                    "pack-only",
                    &workflow_script("pack-only", "Pack only", None, "return 'pack-only'"),
                ),
            ],
        )],
    );
    install(&env, "ship", "return 'home-ship'");
    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script("ship-repo", "Repo ship", None, "return 'repo-ship'"),
    );
    install_repo_workflow(
        &env.project_root,
        "pack-only",
        &workflow_script(
            "pack-only-repo",
            "Repo pack-only",
            None,
            "return 'repo-pack-only'",
        ),
    );
    install_repo_workflow(
        &env.project_root,
        "repo-only",
        &workflow_script(
            "repo-only",
            "Repo only",
            Some("'{ tag: string }'"),
            "return { source: 'repo-only', tag: args.tag }",
        ),
    );

    let before_refusals = homes(&env);
    for (name, args) in [
        ("ship", vec!["workflow", "run", "ship"]),
        ("ship", vec!["workflow", "validate", "ship"]),
        ("pack-only", vec!["workflow", "run", "pack-only"]),
        ("pack-only", vec!["workflow", "validate", "pack-only"]),
        (
            "repo-only",
            vec!["workflow", "run", "repo-only", "--args", r#"{"tag":"v1"}"#],
        ),
        ("repo-only", vec!["workflow", "validate", "repo-only"]),
    ] {
        let refused = command(&env, &args);
        assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
        let stderr = String::from_utf8_lossy(&refused.stderr);
        let grant_cmd = format!("rimz trust grant workflow:{name}");
        assert!(
            stderr.contains(&format!("workflow:{name}"))
                && stderr.contains("held")
                && stderr.contains("(new)")
                && stderr.contains(&grant_cmd),
            "expected held refusal for {name} without stepping aside: {stderr}"
        );
    }
    assert_eq!(homes(&env), before_refusals, "held refusal leaves no home");

    let refused_loop = command(
        &env,
        &[
            "loop",
            "add",
            "check-repo",
            "--cron",
            "0 * * * *",
            "--workflow",
            "repo-only",
            "--",
            "--args",
            r#"{"tag":"v1"}"#,
        ],
    );
    assert_eq!(
        refused_loop.status.code(),
        Some(1),
        "{}",
        text(&refused_loop)
    );
    assert!(
        String::from_utf8_lossy(&refused_loop.stderr)
            .contains("rimz trust grant workflow:repo-only"),
        "{}",
        text(&refused_loop)
    );

    // Grant trust: repo copy wins over home and pack with no warning; repo-only validates, runs,
    // replays through `workflow try`, and books through `loop add --workflow`.
    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let repo_wins_home = command(&env, &["workflow", "run", "ship"]);
    assert!(
        repo_wins_home.stderr.is_empty(),
        "trusted repo start must emit no hold warning: {}",
        String::from_utf8_lossy(&repo_wins_home.stderr)
    );
    let id = receipt_id(&repo_wins_home);
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &id)["record"]["ended"]["ending"],
        json!({ "state": "done", "result": "repo-ship" })
    );

    let repo_wins_pack = command(&env, &["workflow", "run", "pack-only"]);
    assert!(
        repo_wins_pack.stderr.is_empty(),
        "{}",
        text(&repo_wins_pack)
    );
    let id = receipt_id(&repo_wins_pack);
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &id)["record"]["ended"]["ending"],
        json!({ "state": "done", "result": "repo-pack-only" })
    );

    let validate_trusted = command(&env, &["workflow", "validate", "ship"]);
    assert!(
        validate_trusted.status.success(),
        "{}",
        text(&validate_trusted)
    );
    assert_eq!(
        String::from_utf8_lossy(&validate_trusted.stdout),
        "ship-repo: Repo ship\n"
    );
    assert!(
        validate_trusted.stderr.is_empty(),
        "trusted repo validate must emit no hold warning: {}",
        String::from_utf8_lossy(&validate_trusted.stderr)
    );

    let validated = command(&env, &["workflow", "validate", "repo-only"]);
    assert!(validated.status.success(), "{}", text(&validated));
    assert_eq!(
        String::from_utf8_lossy(&validated.stdout).trim(),
        "repo-only: Repo only"
    );
    assert!(
        validated.stderr.is_empty(),
        "trusted repo validate must emit no hold warning: {}",
        String::from_utf8_lossy(&validated.stderr)
    );

    let caller_script = env.project_root.join("caller.js");
    fs::write(
        &caller_script,
        workflow_script(
            "caller",
            "Calls repo-only",
            None,
            "return await workflow({ name: 'repo-only', args: { tag: 'try' } })",
        ),
    )
    .unwrap();
    let tried = command(&env, &["workflow", "try", &caller_script.to_string_lossy()]);
    assert!(tried.status.success(), "{}", text(&tried));
    assert!(
        String::from_utf8_lossy(&tried.stdout)
            .contains(r#"returns {"source":"repo-only","tag":"try"}"#),
        "{}",
        text(&tried)
    );

    let booked = command(
        &env,
        &[
            "loop",
            "add",
            "check-repo",
            "--cron",
            "0 * * * *",
            "--workflow",
            "repo-only",
            "--",
            "--args",
            r#"{"tag":"v1"}"#,
        ],
    );
    assert!(booked.status.success(), "{}", text(&booked));

    install_repo_workflow(
        &env.project_root,
        "repo-only",
        &workflow_script(
            "repo-only",
            "Repo only edited",
            Some("'{ tag: string }'"),
            "return { source: 'repo-only-v2', tag: args.tag }",
        ),
    );
    let sibling_still_runs = command(&env, &["workflow", "run", "ship"]);
    assert!(
        sibling_still_runs.stderr.is_empty(),
        "unedited granted repo workflow must keep running cleanly: {}",
        String::from_utf8_lossy(&sibling_still_runs.stderr)
    );
    let id = receipt_id(&sibling_still_runs);
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &id)["record"]["ended"]["ending"],
        json!({ "state": "done", "result": "repo-ship" })
    );

    let validate_sibling = command(&env, &["workflow", "validate", "ship"]);
    assert!(
        validate_sibling.status.success(),
        "{}",
        text(&validate_sibling)
    );
    assert_eq!(
        String::from_utf8_lossy(&validate_sibling.stdout),
        "ship-repo: Repo ship\n"
    );
    assert!(
        validate_sibling.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&validate_sibling.stderr)
    );

    let changed_refused = command(
        &env,
        &["workflow", "run", "repo-only", "--args", r#"{"tag":"v1"}"#],
    );
    assert_eq!(
        changed_refused.status.code(),
        Some(1),
        "{}",
        text(&changed_refused)
    );
    let changed_refused_stderr = String::from_utf8_lossy(&changed_refused.stderr);
    assert!(
        changed_refused_stderr.contains("workflow:repo-only")
            && changed_refused_stderr.contains("held")
            && changed_refused_stderr.contains("(changed)")
            && changed_refused_stderr.contains("rimz trust grant workflow:repo-only"),
        "expected per-item changed refusal: {changed_refused_stderr}"
    );

    // Linked git worktree: name lookups always read the main checkout's `.rimz/workflows/`,
    // never the worktree's; a worktree edit runs by path from a person's shell.
    let git_env = Env::new();
    let repo = git_env.project_root.clone();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .expect("git init");
    assert!(init.success(), "git init failed");
    let commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=rimz@example.invalid",
            "-c",
            "user.name=RimZ",
            "commit",
            "--allow-empty",
            "-qm",
            "initial",
        ])
        .current_dir(&repo)
        .status()
        .expect("git commit");
    assert!(commit.success(), "git commit failed");
    let linked = git_env.home_root.join("linked-wt");
    let add_wt = std::process::Command::new("git")
        .args(["worktree", "add", "-q", "-b", "feat"])
        .arg(&linked)
        .current_dir(&repo)
        .status()
        .expect("git worktree add");
    assert!(add_wt.success(), "git worktree add failed");

    git_env.record(&repo);
    install_repo_workflow(
        &repo,
        "wtflow",
        &workflow_script("wtflow", "Main checkout copy", None, "return 'from-main'"),
    );
    let grant_git = command(&git_env, &["trust", "grant"]);
    assert!(grant_git.status.success(), "{}", text(&grant_git));

    // Edit wtflow and add wt-only inside the linked worktree only.
    install_repo_workflow(
        &linked,
        "wtflow",
        &workflow_script("wtflow", "Worktree copy", None, "return 'from-worktree'"),
    );
    install_repo_workflow(
        &linked,
        "wt-only",
        &workflow_script("wt-only", "Worktree only", None, "return 'wt-only'"),
    );

    let wt_run = git_env
        .rimz()
        .current_dir(&linked)
        .args(["workflow", "run", "wtflow"])
        .output()
        .unwrap();
    let wt_id = receipt_id(&wt_run);
    let (code, waited) = wait(&git_env, &wt_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&git_env, &wt_id)["record"]["ended"]["ending"],
        json!({ "state": "done", "result": "from-main" }),
        "worktree name lookup must read main checkout"
    );

    let wt_catalog = git_env
        .rimz()
        .current_dir(&linked)
        .args(["workflow", "catalog", "--json"])
        .output()
        .unwrap();
    assert!(wt_catalog.status.success(), "{}", text(&wt_catalog));
    let wt_rows: Value = serde_json::from_slice(&wt_catalog.stdout).unwrap();
    assert_eq!(
        wt_rows,
        json!([{
            "name": "wtflow",
            "origin": "repo",
            "description": "Main checkout copy",
        }]),
        "worktree catalog must read main checkout only: {wt_rows:#}"
    );

    let wt_only_refused = git_env
        .rimz()
        .current_dir(&linked)
        .args(["workflow", "run", "wt-only"])
        .output()
        .unwrap();
    assert_eq!(
        wt_only_refused.status.code(),
        Some(1),
        "{}",
        text(&wt_only_refused)
    );
    assert!(
        String::from_utf8_lossy(&wt_only_refused.stderr).contains(".rimz/workflows/"),
        "{}",
        text(&wt_only_refused)
    );

    // By path from a person's shell runs the worktree's own edit.
    let wt_by_path = git_env
        .rimz()
        .current_dir(&linked)
        .args(["workflow", "run", "./.rimz/workflows/wtflow"])
        .output()
        .unwrap();
    let wt_path_id = receipt_id(&wt_by_path);
    let (code, waited) = wait(&git_env, &wt_path_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&git_env, &wt_path_id)["record"]["ended"]["ending"],
        json!({ "state": "done", "result": "from-worktree" })
    );
}

#[test]
fn repo_workflow_resume_after_change_refuses_even_with_home_copy() {
    let env = room();
    install(&env, "resumable", "return 'from-home'");
    install_repo_workflow(
        &env.project_root,
        "resumable",
        &workflow_script(
            "resumable",
            "Repo copy",
            None,
            "throw new Error('fail once')",
        ),
    );
    install_repo_workflow(
        &env.project_root,
        "repo-only-resume",
        &workflow_script(
            "repo-only-resume",
            "Repo only",
            None,
            "throw new Error('fail once')",
        ),
    );

    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let id_with_home_copy = start(&env, "resumable");
    let (code, waited) = wait(&env, &id_with_home_copy, "60s");
    assert_eq!(code, Some(1), "{waited}");
    assert_eq!(show(&env, &id_with_home_copy)["run"]["state"], "failed");

    let id_alone = start(&env, "repo-only-resume");
    let (code, waited) = wait(&env, &id_alone, "60s");
    assert_eq!(code, Some(1), "{waited}");
    assert_eq!(show(&env, &id_alone)["run"]["state"], "failed");

    install_repo_workflow(
        &env.project_root,
        "resumable",
        &workflow_script(
            "resumable",
            "Repo copy edited",
            None,
            "return 'from-repo-v2'",
        ),
    );

    let refused_resumable = command(&env, &["workflow", "resume", &id_with_home_copy]);
    assert_eq!(
        refused_resumable.status.code(),
        Some(1),
        "{}",
        text(&refused_resumable)
    );
    let stderr = String::from_utf8_lossy(&refused_resumable.stderr);
    assert!(
        stderr.contains("workflow:resumable")
            && stderr.contains("held")
            && stderr.contains("(changed)")
            && stderr.contains("rimz trust grant workflow:resumable"),
        "resuming a changed repo workflow must refuse rather than fall back to home: {stderr}"
    );

    let resumed_sibling = command(&env, &["workflow", "resume", &id_alone]);
    assert!(
        resumed_sibling.status.success(),
        "unedited granted sibling must stay resumable: {}",
        text(&resumed_sibling)
    );
    let (code, waited) = wait(&env, &id_alone, "60s");
    assert_eq!(code, Some(1), "{waited}");

    install_repo_workflow(
        &env.project_root,
        "repo-only-resume",
        &workflow_script(
            "repo-only-resume",
            "Repo only edited",
            None,
            "return 'from-repo-only-v2'",
        ),
    );
    let refused = command(&env, &["workflow", "resume", &id_alone]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("workflow:repo-only-resume")
            && stderr.contains("held")
            && stderr.contains("(changed)")
            && stderr.contains("rimz trust grant workflow:repo-only-resume"),
        "resuming a changed repo-only workflow must refuse with its grant command: {stderr}"
    );
}

#[test]
fn catalog_reports_trusted_repo_overrides_and_held_rows_without_reading_held_scripts() {
    let env = Env::new();
    install_workflow_pack(
        &env,
        &[
            (
                "crew",
                &[
                    (
                        "ship",
                        &workflow_script("ship", "Pack ship", None, "return 1"),
                    ),
                    (
                        "review",
                        &workflow_script(
                            "review",
                            "Pack review",
                            Some("'{ pr: integer }'"),
                            "return 1",
                        ),
                    ),
                    (
                        "both",
                        &workflow_script("both", "Crew both", None, "return 1"),
                    ),
                ],
            ),
            (
                "tools",
                &[(
                    "both",
                    &workflow_script("both", "Tools both", None, "return 1"),
                )],
            ),
        ],
    );
    let workflows = env.agents_home().join("workflows");
    fs::create_dir_all(workflows.join("ship")).unwrap();
    fs::write(
        workflows.join("ship/workflow.js"),
        workflow_script(
            "ship",
            "Home ship",
            Some("'{ target: string }'"),
            "return 1",
        ),
    )
    .unwrap();

    // Put broken/unparseable scripts in the untrusted repo copies to prove catalog never reads a
    // held repo workflow's script.
    for name in ["both", "deploy", "review", "ship"] {
        install_repo_workflow(&env.project_root, name, "not valid meta at all (\n");
    }

    let untrusted_json = command(&env, &["workflow", "catalog", "--json"]);
    assert!(untrusted_json.status.success(), "{}", text(&untrusted_json));
    let rows: Value = serde_json::from_slice(&untrusted_json.stdout).unwrap();
    assert_eq!(
        rows,
        json!([
            {
                "name": "both",
                "origin": "repo",
                "overrides": ["crew", "tools"],
                "repo_held": "new",
                "error": "repository item workflow:both is held (new); run `rimz trust grant workflow:both`",
            },
            {
                "name": "deploy",
                "origin": "repo",
                "repo_held": "new",
                "error": "repository item workflow:deploy is held (new); run `rimz trust grant workflow:deploy`",
            },
            {
                "name": "review",
                "origin": "repo",
                "overrides": ["crew"],
                "repo_held": "new",
                "error": "repository item workflow:review is held (new); run `rimz trust grant workflow:review`",
            },
            {
                "name": "ship",
                "origin": "repo",
                "overrides_home": true,
                "overrides": ["crew"],
                "repo_held": "new",
                "error": "repository item workflow:ship is held (new); run `rimz trust grant workflow:ship`",
            },
        ]),
        "{rows:#}"
    );

    let untrusted_text = command(&env, &["workflow", "catalog"]);
    assert!(untrusted_text.status.success(), "{}", text(&untrusted_text));
    let untrusted_out = String::from_utf8_lossy(&untrusted_text.stdout);
    assert!(
        untrusted_out.contains("both [repo, overrides crew, tools, held: new]")
            && untrusted_out.contains("deploy [repo, held: new]")
            && untrusted_out.contains("review [repo, overrides crew, held: new]")
            && untrusted_out.contains("ship [repo, overrides home, crew, held: new]"),
        "{untrusted_out}"
    );

    // 2. Trusted: replace with valid scripts and grant trust.
    install_repo_workflow(
        &env.project_root,
        "deploy",
        &workflow_script(
            "deploy",
            "Repo deploy",
            Some("'{ env: string }'"),
            "return 1",
        ),
    );
    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script("ship", "Repo ship", None, "return 1"),
    );
    install_repo_workflow(
        &env.project_root,
        "review",
        &workflow_script("review", "Repo review", None, "return 1"),
    );
    install_repo_workflow(
        &env.project_root,
        "both",
        &workflow_script("both", "Repo resolves conflict", None, "return 1"),
    );
    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let trusted_json = command(&env, &["workflow", "catalog", "--json"]);
    assert!(trusted_json.status.success(), "{}", text(&trusted_json));
    let rows: Value = serde_json::from_slice(&trusted_json.stdout).unwrap();
    assert_eq!(
        rows,
        json!([
            {
                "name": "both",
                "origin": "repo",
                "overrides": ["crew", "tools"],
                "description": "Repo resolves conflict",
            },
            {
                "name": "deploy",
                "origin": "repo",
                "description": "Repo deploy",
                "args": "{ env: string }",
            },
            {
                "name": "review",
                "origin": "repo",
                "overrides": ["crew"],
                "description": "Repo review",
            },
            {
                "name": "ship",
                "origin": "repo",
                "overrides_home": true,
                "overrides": ["crew"],
                "description": "Repo ship",
            },
        ]),
        "{rows:#}"
    );

    let trusted_text = command(&env, &["workflow", "catalog"]);
    assert!(trusted_text.status.success(), "{}", text(&trusted_text));
    let trusted_out = String::from_utf8_lossy(&trusted_text.stdout);
    insta::assert_snapshot!(trusted_out, @r"
    both [repo, overrides crew, tools]
      Repo resolves conflict
      args: no args declared

    deploy [repo]
      Repo deploy
      args: { env: string }

    review [repo, overrides crew]
      Repo review
      args: no args declared

    ship [repo, overrides home, crew]
      Repo ship
      args: no args declared
    ");

    install_repo_workflow(&env.project_root, "deploy", "corrupt after grant (\n");
    let changed_json = command(&env, &["workflow", "catalog", "--json"]);
    assert!(changed_json.status.success(), "{}", text(&changed_json));
    let rows: Value = serde_json::from_slice(&changed_json.stdout).unwrap();
    assert_eq!(
        rows[1],
        json!({
            "name": "deploy",
            "origin": "repo",
            "repo_held": "changed",
            "error": "repository item workflow:deploy is held (changed); run `rimz trust grant workflow:deploy`",
        }),
        "{rows:#}"
    );
    assert_eq!(rows[3]["origin"], "repo");
    assert!(rows[3].get("repo_held").is_none());
    assert_eq!(rows[3]["description"], "Repo ship");

    let changed_text = command(&env, &["workflow", "catalog"]);
    assert!(changed_text.status.success(), "{}", text(&changed_text));
    let changed_out = String::from_utf8_lossy(&changed_text.stdout);
    assert!(
        changed_out.contains("deploy [repo, held: changed]")
            && changed_out.contains("ship [repo, overrides home, crew]"),
        "{changed_out}"
    );
}

#[test]
fn repo_workflow_embedded_definitions_validate_start_by_name_refuse_by_path_and_fail_broken_launch()
{
    let env = room();
    // Home `ship` has a broken embedded definition that a trusted repo `ship` will override.
    install(&env, "ship", "return { source: 'home' }");
    let home_broken = env.rimz_home().join("workflows/ship/agents/home_broken.md");
    fs::create_dir_all(home_broken.parent().unwrap()).unwrap();
    fs::write(
        &home_broken,
        "---\ndescription: Home broken\nextends: nonexistent_home\n---\nHome broken.\n",
    )
    .unwrap();

    // Workflow-only repo (no `.rimz/config.toml`) with `ship` carrying embedded definitions.
    let repo_ship = env.project_root.join(".rimz/workflows/ship");
    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script("ship", "Repo ship", None, "return { source: 'repo' }"),
    );
    fs::create_dir_all(repo_ship.join("agents")).unwrap();
    fs::write(
        repo_ship.join("agents/triager.md"),
        "---\ndescription: Repo triager\nharness: claude\n---\nRepo triager.\n",
    )
    .unwrap();
    let repo_broken = repo_ship.join("agents/broken.md");
    fs::write(
        &repo_broken,
        "---\ndescription: Repo broken\nextends: nonexistent_parent\n---\nRepo broken.\n",
    )
    .unwrap();

    let held_val = command(&env, &["workflow", "validate", "ship"]);
    let held_said = text(&held_val);
    assert!(
        !held_val.status.success()
            && held_said.contains("workflow:ship")
            && held_said.contains("rimz trust grant workflow:ship")
            && !held_said.contains(&home_broken.display().to_string())
            && !held_said.contains(&repo_broken.display().to_string()),
        "{held_said}"
    );

    // 2. Trusted: `validate ship` resolves the repo copy and reports the repo error (and not the
    //    overridden home error or healthy `triager.md`).
    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));
    let repo_val = command(&env, &["workflow", "validate", "ship"]);
    let repo_said = text(&repo_val);
    assert!(
        !repo_val.status.success()
            && repo_said.contains(&format!(
                "{}: follows unknown profile 'nonexistent_parent'",
                repo_broken.display()
            ))
            && !repo_said.contains("triager.md")
            && !repo_said.contains(&home_broken.display().to_string()),
        "{repo_said}"
    );

    // 3. Starting or validating the repo workflow folder by path is still refused.
    let by_path_val = command(
        &env,
        &["workflow", "validate", &repo_ship.to_string_lossy()],
    );
    let by_path_said = text(&by_path_val);
    assert!(
        !by_path_val.status.success()
            && by_path_said.contains("holds embedded definition tree `agents/`"),
        "{by_path_said}"
    );
    let by_path_run = command(&env, &["workflow", "run", &repo_ship.to_string_lossy()]);
    let by_path_run_said = text(&by_path_run);
    assert!(
        !by_path_run.status.success()
            && by_path_run_said.contains("holds embedded definition tree `agents/`"),
        "{by_path_run_said}"
    );

    // 4. A run of the trusted repo workflow that launches `broken` fails its step with the repo
    //    embedded definition error.
    install_repo_workflow(
        &env.project_root,
        "ship_launch",
        &workflow_script(
            "ship_launch",
            "Launches broken embedded profile",
            None,
            "await agent({ profile: 'broken', prompt: 'hi' })\nreturn 1",
        ),
    );
    let launch_broken = env
        .project_root
        .join(".rimz/workflows/ship_launch/agents/broken.md");
    fs::create_dir_all(launch_broken.parent().unwrap()).unwrap();
    fs::write(
        &launch_broken,
        "---\ndescription: Broken launch\nextends: nonexistent_parent\n---\nBroken.\n",
    )
    .unwrap();
    // Unsafe folder name and unreadable tree under `.rimz/workflows/` also fail `validate`.
    install_repo_workflow(
        &env.project_root,
        "pr.land",
        &workflow_script("pr.land", "Unsafe name", None, "return 1"),
    );
    let unsafe_file = env
        .project_root
        .join(".rimz/workflows/pr.land/agents/triager.md");
    fs::create_dir_all(unsafe_file.parent().unwrap()).unwrap();
    fs::write(
        &unsafe_file,
        "---\ndescription: Unsafe\nharness: claude\n---\nUnsafe.\n",
    )
    .unwrap();
    #[cfg(unix)]
    let locked_agents = {
        install_repo_workflow(
            &env.project_root,
            "locked",
            &workflow_script("locked", "Unreadable tree", None, "return 1"),
        );
        let dir = env.project_root.join(".rimz/workflows/locked/agents");
        std::os::unix::fs::symlink("agents", &dir).unwrap();
        dir
    };

    // Remove `broken.md` from `ship` and re-grant so `ship` is clean while `ship_launch`,
    // `pr.land`, and `locked` stay broken.
    fs::remove_file(&repo_broken).unwrap();
    let regrant = command(&env, &["trust", "grant"]);
    assert!(regrant.status.success(), "{}", text(&regrant));

    // `ship` validates cleanly (ignoring overridden home error and sibling repo errors), stays out
    // of `agents profiles`, is inspectable via `agents explain`, and starts by name!
    let clean_val = command(&env, &["workflow", "validate", "ship"]);
    assert!(
        clean_val.status.success() && text(&clean_val).contains("ship: Repo ship"),
        "{}",
        text(&clean_val)
    );
    let profiles = command(&env, &["agents", "profiles", "--json"]);
    assert!(profiles.status.success(), "{}", text(&profiles));
    assert!(
        !String::from_utf8_lossy(&profiles.stdout).contains("ship~"),
        "{}",
        text(&profiles)
    );
    let explain = command(&env, &["agents", "explain", "ship~triager"]);
    assert!(
        explain.status.success() && text(&explain).contains("ship~triager"),
        "{}",
        text(&explain)
    );
    let id = start(&env, "ship");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &id)["record"]["ended"]["ending"],
        json!({"state": "done", "result": {"source": "repo"}})
    );

    // Unsafe folder name and unreadable tree fail `validate`.
    let unsafe_val = command(&env, &["workflow", "validate", "pr.land"]);
    let unsafe_said = text(&unsafe_val);
    assert!(
        !unsafe_val.status.success()
            && unsafe_said.contains(&unsafe_file.display().to_string())
            && unsafe_said.contains("rename"),
        "{unsafe_said}"
    );
    #[cfg(unix)]
    {
        let locked_val = command(&env, &["workflow", "validate", "locked"]);
        let locked_said = text(&locked_val);
        assert!(
            !locked_val.status.success()
                && locked_said.contains(&locked_agents.display().to_string()),
            "{locked_said}"
        );
    }

    // Running `ship_launch` fails the agent step with the broken repo embedded definition error.
    let fail_id = start(&env, "ship_launch");
    let (code, waited) = wait(&env, &fail_id, "60s");
    assert_eq!(code, Some(1), "{waited}");
    let shown = show(&env, &fail_id);
    let reason = shown["record"]["ended"]["ending"]["reason"]
        .as_str()
        .unwrap_or_default();
    assert!(
        reason.contains(&format!(
            "{}: follows unknown profile 'nonexistent_parent'",
            launch_broken.display()
        )),
        "{shown:#}"
    );
}

#[test]
fn repo_workflow_relative_child_call_reads_sealed_copy_and_refuses_leaving_or_absolute_path() {
    let env = room();
    let sentinel = env.project_root.join(".rimz-test-go");
    let started = env.project_root.join(".rimz-test-started");

    // 1. Repository workflow `ship` pauses on a shell step waiting for `sentinel`, then makes:
    //    - `./land` (which reads `file('./note.txt')` and calls `../sub/nested.js` and
    //      `../sub/sibling`)
    //    - `./added` (added to the live folder only while paused)
    //    - `../other` (leaves `ship`'s folder into sibling `.rimz/workflows/other/`)
    let repo_ship = env.project_root.join(".rimz/workflows/ship");
    let abs_ship_land =
        serde_json::to_string(&repo_ship.join("land").to_string_lossy().into_owned()).unwrap();
    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script(
            "ship",
            "Repo ship with relative child calls",
            None,
            &format!(
                "await shell({{ command: 'touch {} && until [ -f {} ]; do sleep 0.05; done', timeout: '1m' }})\n\
                 const land = await workflow({{ path: './land' }})\n\
                 let added = null\n\
                 try {{ await workflow({{ path: './added' }}) }} catch (e) {{ added = [e.cause, e.reason] }}\n\
                 let other = null\n\
                 try {{ await workflow({{ path: '../other' }}) }} catch (e) {{ other = [e.cause, e.reason] }}\n\
                 let abs = null\n\
                 try {{ await workflow({{ path: {abs_ship_land} }}) }} catch (e) {{ abs = [e.cause, e.reason] }}\n\
                 return {{ land, added, other, abs }}",
                started.display(),
                sentinel.display(),
            ),
        ),
    );
    fs::create_dir_all(repo_ship.join("land")).unwrap();
    fs::write(repo_ship.join("land/note.txt"), "note-v1").unwrap();
    fs::write(
        repo_ship.join("land/workflow.js"),
        workflow_script(
            "land",
            "Child land",
            None,
            "const nested = await workflow({ path: '../sub/nested.js' })\n\
             const sibling = await workflow({ path: '../sub/sibling' })\n\
             return { land: 'v1', note: file('./note.txt'), nested, sibling }",
        ),
    )
    .unwrap();
    fs::create_dir_all(repo_ship.join("sub/sibling")).unwrap();
    fs::write(
        repo_ship.join("sub/nested.js"),
        workflow_script("nested", "Nested file", None, "return 'nested-v1'"),
    )
    .unwrap();
    fs::write(
        repo_ship.join("sub/sibling/workflow.js"),
        workflow_script("sibling", "Sibling dir", None, "return 'sibling-v1'"),
    )
    .unwrap();
    install_repo_workflow(
        &env.project_root,
        "other",
        &workflow_script("other", "Other repo workflow", None, "return 'other-v1'"),
    );

    let unclaimed = env.project_root.join(".rimz/workflows/unclaimed");
    fs::create_dir_all(&unclaimed).unwrap();
    fs::write(
        unclaimed.join("evil.js"),
        workflow_script("evil", "Unclaimed helper", None, "return 'evil'"),
    )
    .unwrap();
    let repo_cross = env.project_root.join(".rimz/workflows/cross");
    let abs_cross_inner =
        serde_json::to_string(&repo_cross.join("inner.js").to_string_lossy().into_owned()).unwrap();
    install_repo_workflow(
        &env.project_root,
        "cross",
        &workflow_script(
            "cross",
            "Checks in-item path, leaving paths, absolute path, and named call",
            None,
            &format!(
                "const inner = await workflow({{ path: './inner.js' }})\n\
                 let other = null\n\
                 try {{ await workflow({{ path: '../other' }}) }} catch (e) {{ other = [e.cause, e.reason] }}\n\
                 let unclaimed = null\n\
                 try {{ await workflow({{ path: '../unclaimed/evil.js' }}) }} catch (e) {{ unclaimed = [e.cause, e.reason] }}\n\
                 let abs = null\n\
                 try {{ await workflow({{ path: {abs_cross_inner} }}) }} catch (e) {{ abs = [e.cause, e.reason] }}\n\
                 const named = await workflow({{ name: 'other' }})\n\
                 return {{ inner, other, unclaimed, abs, named }}"
            ),
        ),
    );
    fs::write(
        repo_cross.join("inner.js"),
        workflow_script("inner", "In-item helper", None, "return 'inner-ok'"),
    )
    .unwrap();

    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let id = start(&env, "ship");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !started.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "ship shell step never started: {:#}",
            show(&env, &id)
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    fs::write(repo_ship.join("land/note.txt"), "note-v2").unwrap();
    fs::write(
        repo_ship.join("land/workflow.js"),
        workflow_script("land", "Edited land", None, "return { land: 'v2-edited' }"),
    )
    .unwrap();
    fs::write(
        repo_ship.join("sub/nested.js"),
        workflow_script("nested", "Edited nested", None, "return 'nested-v2'"),
    )
    .unwrap();
    fs::write(
        repo_ship.join("sub/sibling/workflow.js"),
        workflow_script("sibling", "Edited sibling", None, "return 'sibling-v2'"),
    )
    .unwrap();
    fs::create_dir_all(repo_ship.join("added")).unwrap();
    fs::write(
        repo_ship.join("added/workflow.js"),
        workflow_script(
            "added",
            "Added after grant",
            None,
            "return 'added-untrusted'",
        ),
    )
    .unwrap();
    install_repo_workflow(
        &env.project_root,
        "other",
        &workflow_script("other", "Edited other", None, "return 'other-v2'"),
    );

    fs::write(&sentinel, "go").unwrap();
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let shown = show(&env, &id);
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(
        result["land"],
        json!({
            "land": "v1",
            "note": "note-v1",
            "nested": "nested-v1",
            "sibling": "sibling-v1",
        }),
        "relative calls inside a repo workflow folder must read the sealed root copy, never live edits: {result:#}"
    );
    assert_eq!(result["added"][0], "invalid", "{result:#}");
    assert!(
        result["added"][1]
            .as_str()
            .unwrap_or_default()
            .contains("is no workflow file or directory"),
        "a child added after seal must not be visible inside the sealed repo folder: {result:#}"
    );
    assert_eq!(result["other"][0], "invalid", "{result:#}");
    let other_reason = result["other"][1].as_str().unwrap_or_default();
    assert!(
        other_reason.contains("../other") && other_reason.contains("workflow({ name })"),
        "leaving a repo folder by path must refuse and suggest workflow({{ name }}): {other_reason}"
    );
    assert_eq!(result["abs"][0], "invalid", "{result:#}");
    let abs_reason = result["abs"][1].as_str().unwrap_or_default();
    assert!(
        abs_reason.contains(&repo_ship.join("land").display().to_string())
            && abs_reason.contains("workflow({ name })"),
        "absolute path into own item must still refuse: {abs_reason}"
    );

    let by_path_id = start(&env, &repo_ship.to_string_lossy());
    let (code, waited) = wait(&env, &by_path_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let by_path_result = &show(&env, &by_path_id)["record"]["ended"]["ending"]["result"];
    assert_eq!(
        by_path_result["land"],
        json!({ "land": "v2-edited" }),
        "by-path hand start must keep reading live relative calls: {by_path_result:#}"
    );
    assert_eq!(
        by_path_result["other"],
        Value::Null,
        "by-path hand start must keep calling ../other without refusal: {by_path_result:#}"
    );
    assert_eq!(
        by_path_result["abs"],
        Value::Null,
        "by-path hand start must keep calling absolute paths without refusal: {by_path_result:#}"
    );

    let regrant = command(&env, &["trust", "grant"]);
    assert!(regrant.status.success(), "{}", text(&regrant));
    let cross_id = start(&env, "cross");
    let (code, waited) = wait(&env, &cross_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let cross_result = &show(&env, &cross_id)["record"]["ended"]["ending"]["result"];
    assert_eq!(cross_result["inner"], "inner-ok", "{cross_result:#}");
    assert_eq!(cross_result["named"], "other-v2", "{cross_result:#}");
    assert_eq!(cross_result["other"][0], "invalid", "{cross_result:#}");
    let cross_other = cross_result["other"][1].as_str().unwrap_or_default();
    assert!(
        cross_other.contains("../other") && cross_other.contains("workflow({ name })"),
        "{cross_result:#}"
    );
    assert_eq!(cross_result["unclaimed"][0], "invalid", "{cross_result:#}");
    let cross_unclaimed = cross_result["unclaimed"][1].as_str().unwrap_or_default();
    assert!(
        cross_unclaimed.contains("../unclaimed/evil.js")
            && cross_unclaimed.contains("workflow({ name })"),
        "{cross_result:#}"
    );
    assert_eq!(cross_result["abs"][0], "invalid", "{cross_result:#}");
    let cross_abs = cross_result["abs"][1].as_str().unwrap_or_default();
    assert!(
        cross_abs.contains(&repo_cross.join("inner.js").display().to_string())
            && cross_abs.contains("workflow({ name })"),
        "{cross_result:#}"
    );

    let try_caller = env.project_root.join("try-caller.js");
    fs::write(
        &try_caller,
        workflow_script(
            "try-caller",
            "Calls repo workflow cross during try",
            None,
            "return await workflow({ name: 'cross' })",
        ),
    )
    .unwrap();
    let tried = command(&env, &["workflow", "try", &try_caller.to_string_lossy()]);
    assert!(tried.status.success(), "{}", text(&tried));
    let try_stdout = String::from_utf8_lossy(&tried.stdout);
    let try_returns = try_stdout
        .lines()
        .find_map(|line| line.strip_prefix("returns "))
        .unwrap_or_else(|| panic!("expected returns line:\n{try_stdout}"));
    let try_result: Value = serde_json::from_str(try_returns).unwrap();
    assert_eq!(try_result["inner"], "inner-ok", "{try_result:#}");
    assert_eq!(try_result["named"], "other-v2", "{try_result:#}");
    assert_eq!(try_result["other"][0], "invalid", "{try_result:#}");
    assert!(
        try_result["other"][1]
            .as_str()
            .unwrap_or_default()
            .contains("workflow({ name })"),
        "{try_result:#}"
    );
    assert_eq!(try_result["abs"][0], "invalid", "{try_result:#}");
    assert!(
        try_result["abs"][1]
            .as_str()
            .unwrap_or_default()
            .contains("workflow({ name })"),
        "{try_result:#}"
    );

    let home_sentinel = env.project_root.join(".rimz-home-go");
    let home_started = env.project_root.join(".rimz-home-started");
    install(
        &env,
        "home_ship",
        &format!(
            "await shell({{ command: 'touch {} && until [ -f {} ]; do sleep 0.05; done', timeout: '1m' }})\n\
             return await workflow({{ path: './land' }})",
            home_started.display(),
            home_sentinel.display(),
        ),
    );
    let home_land = env.rimz_home().join("workflows/home_ship/land");
    fs::create_dir_all(&home_land).unwrap();
    fs::write(
        home_land.join("workflow.js"),
        workflow_script("land", "Home land v1", None, "return 'home-v1'"),
    )
    .unwrap();
    let home_id = start(&env, "home_ship");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !home_started.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "home_ship shell step never started: {:#}",
            show(&env, &home_id)
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    fs::write(
        home_land.join("workflow.js"),
        workflow_script("land", "Home land v2", None, "return 'home-v2'"),
    )
    .unwrap();
    fs::write(&home_sentinel, "go").unwrap();
    let (code, waited) = wait(&env, &home_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &home_id)["record"]["ended"]["ending"]["result"],
        "home-v2",
        "home workflow keeps its existing relative-call behavior"
    );
}

#[cfg(unix)]
#[test]
fn repo_workflow_escaping_symlink_opens_room_and_refuses_start_naming_link() {
    use std::os::unix::fs::symlink;

    let env = room();
    let outside = tempfile::tempdir().unwrap();
    let outside_wf = outside.path().join("escape_wf");
    fs::create_dir_all(&outside_wf).unwrap();
    fs::write(
        outside_wf.join("workflow.js"),
        workflow_script("escape", "Outside workflow", None, "return 'outside'"),
    )
    .unwrap();

    install(&env, "escape", "return 'home-escape'");
    install_repo_workflow(
        &env.project_root,
        "good",
        &workflow_script("good", "Good repo workflow", None, "return 'good-ok'"),
    );
    symlink(&outside_wf, env.project_root.join(".rimz/workflows/escape")).unwrap();

    let status = command(&env, &["trust", "status", "--json"]);
    assert!(status.status.success(), "{}", text(&status));
    let parsed: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(parsed["workflows"], json!(["good"]), "{parsed}");

    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let run_escape = command(&env, &["workflow", "run", "escape"]);
    assert!(!run_escape.status.success(), "{}", text(&run_escape));
    let stderr = String::from_utf8_lossy(&run_escape.stderr);
    assert!(
        stderr.contains("escape")
            && stderr.contains(".rimz/workflows/escape")
            && stderr.contains(&outside_wf.display().to_string()),
        "expected link refusal naming escape and target: {stderr}"
    );

    let good_id = start(&env, "good");
    let (code, waited) = wait(&env, &good_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    assert_eq!(
        show(&env, &good_id)["record"]["ended"]["ending"]["result"],
        "good-ok"
    );

    fs::remove_dir_all(env.project_root.join(".rimz/workflows")).unwrap();
    let outside_dir = outside.path().join("outside_workflows");
    fs::create_dir_all(outside_dir.join("stolen")).unwrap();
    fs::write(
        outside_dir.join("stolen/workflow.js"),
        workflow_script("stolen", "Outside dir workflow", None, "return 'stolen'"),
    )
    .unwrap();
    symlink(&outside_dir, env.project_root.join(".rimz/workflows")).unwrap();

    let status_dir = command(&env, &["trust", "status"]);
    assert!(status_dir.status.success(), "{}", text(&status_dir));
    let run_stolen = command(&env, &["workflow", "run", "stolen"]);
    assert!(!run_stolen.status.success(), "{}", text(&run_stolen));
    let stderr_dir = String::from_utf8_lossy(&run_stolen.stderr);
    assert!(
        stderr_dir.contains("stolen")
            && stderr_dir.contains(".rimz/workflows")
            && stderr_dir.contains(&outside_dir.display().to_string()),
        "expected link refusal naming .rimz/workflows and target: {stderr_dir}"
    );
}

#[test]
fn repo_workflow_embedded_definitions_allow_privilege_and_machine_extends_and_refuse_env() {
    let env = room();
    let shared_reviewer = env.rimz_home().join("agents/reviewer.md");
    fs::create_dir_all(shared_reviewer.parent().unwrap()).unwrap();
    fs::write(
        &shared_reviewer,
        "---\ndescription: Shared reviewer\nharness: claude\n---\nShared reviewer.\n",
    )
    .unwrap();

    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script(
            "ship",
            "Repo ship testing embedded definitions",
            None,
            "return await agent({ profile: 'bad_env', prompt: 'hi', timeout: '1m' })",
        ),
    );
    let agents_dir = env.project_root.join(".rimz/workflows/ship/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    let good_iso = agents_dir.join("good_iso.md");
    let good_auto = agents_dir.join("good_auto.md");
    let good_ext = agents_dir.join("good_ext.md");
    let bad_env = agents_dir.join("bad_env.md");
    fs::write(
        &good_iso,
        "---\ndescription: Good iso\nharness: claude\nisolation: host\n---\nGood iso.\n",
    )
    .unwrap();
    fs::write(
        &good_auto,
        "---\ndescription: Good auto\nharness: claude\nmode: auto-approve\n---\nGood auto.\n",
    )
    .unwrap();
    fs::write(
        &good_ext,
        "---\ndescription: Good ext\nextends: reviewer\n---\nGood ext.\n",
    )
    .unwrap();
    fs::write(
        &bad_env,
        "---\ndescription: Bad env\nharness: claude\nenv:\n  FOO: bar\n---\nBad env.\n",
    )
    .unwrap();

    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let val = command(&env, &["workflow", "validate", "ship"]);
    let val_out = text(&val);
    assert!(
        !val.status.success()
            && val_out.contains(&bad_env.display().to_string())
            && val_out.contains("env:")
            && !val_out.contains(&good_iso.display().to_string())
            && !val_out.contains(&good_auto.display().to_string())
            && !val_out.contains(&good_ext.display().to_string()),
        "validate must refuse only env: while accepting isolation, auto-approve, and machine extends: {val_out}"
    );

    let run_id = start(&env, "ship");
    let (code, waited) = wait(&env, &run_id, "60s");
    assert_eq!(code, Some(1), "{waited}");
    let shown = show(&env, &run_id);
    let reason = shown["record"]["ended"]["ending"]["reason"]
        .as_str()
        .unwrap_or_default();
    assert!(
        reason.contains(&bad_env.display().to_string()) && reason.contains("env:"),
        "launch selecting refused embedded definition must fail with its file and rule: {shown:#}"
    );

    fs::remove_file(&bad_env).unwrap();
    let regrant = command(&env, &["trust", "grant"]);
    assert!(regrant.status.success(), "{}", text(&regrant));
    let clean = command(&env, &["workflow", "validate", "ship"]);
    assert!(
        clean.status.success(),
        "removing bad_env must leave good_iso, good_auto, and good_ext valid: {}",
        text(&clean)
    );
}

#[cfg(unix)]
#[test]
fn repo_workflow_embedded_escaping_symlink_refused_at_validate_and_load_after_target_edit() {
    let env = room();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("outside.md");
    fs::write(
        &outside_file,
        "---\ndescription: Outside v1\nharness: claude\n---\nOutside v1.\n",
    )
    .unwrap();

    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script(
            "ship",
            "Repo ship with escaping agent link",
            None,
            "return 1",
        ),
    );
    let agents_dir = env.project_root.join(".rimz/workflows/ship/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    let worker_link = agents_dir.join("worker.md");
    std::os::unix::fs::symlink(&outside_file, &worker_link).unwrap();

    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    fs::write(
        &outside_file,
        "---\ndescription: Outside v2 edited\nharness: claude\n---\nOutside v2.\n",
    )
    .unwrap();
    let status = command(&env, &["trust", "status", "--json"]);
    assert!(status.status.success(), "{}", text(&status));
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        status_json["items"][0]["id"], "workflow:ship",
        "{status_json:#}"
    );
    assert_eq!(
        status_json["items"][0]["state"], "granted",
        "{status_json:#}"
    );

    let val = command(&env, &["workflow", "validate", "ship"]);
    let val_out = text(&val);
    assert!(
        !val.status.success()
            && val_out.contains(&worker_link.display().to_string())
            && val_out.contains("links outside"),
        "validate must report the escaping link refusal: {val_out}"
    );

    let explain = command(&env, &["agents", "explain", "ship~worker"]);
    let explain_out = text(&explain);
    assert!(
        !explain.status.success()
            && explain_out.contains(&worker_link.display().to_string())
            && explain_out.contains("links outside"),
        "loading ship~worker through effective tables must refuse the escaping link: {explain_out}"
    );
}

#[cfg(unix)]
#[test]
fn workflow_run_worktree_unattended_refusals_exit_3() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = room();
    install(&env, "echo", "return 1");
    crate::common::git::init_repo(&env.project_root);

    // 1. Unmanaged existing worktree refuses non-interactive `workflow run -w` with exit 3.
    let unmanaged = env.home_root.join("project-worktrees/review");
    crate::common::git::git(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-b",
            "review",
            unmanaged.to_str().expect("utf8 worktree path"),
        ],
    );
    let unmanaged_out = env
        .rimz()
        .current_dir(&env.project_root)
        .stdin(std::process::Stdio::null())
        .args(["workflow", "run", "echo", "-w", "review"])
        .output()
        .unwrap();
    let unmanaged_stderr = String::from_utf8_lossy(&unmanaged_out.stderr);
    assert_eq!(
        unmanaged_out.status.code(),
        Some(i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE)),
        "{unmanaged_stderr}"
    );
    assert!(
        unmanaged_stderr.contains(
            "worktree `review` is not RimZ-managed; rerun in a terminal to confirm entering it"
        ),
        "{unmanaged_stderr}"
    );

    // 2. Cross-repository root refuses non-interactive `workflow run -w` with exit 3.
    let other_root = env.home_root.join("other");
    fs::create_dir_all(&other_root).unwrap();
    crate::common::git::init_repo(&other_root);
    let room_root = fs::canonicalize(&env.project_root).unwrap();
    let other_root = fs::canonicalize(&other_root).unwrap();
    let workspace_id = rimz::WorkspaceId::from_project_root(&room_root);
    let cross_out = env
        .rimz()
        .current_dir(&other_root)
        .env(rimz::workspace::ENV_WORKSPACE_ID, workspace_id.as_str())
        .env(rimz::workspace::ENV_PROJECT_ROOT, &room_root)
        .stdin(std::process::Stdio::null())
        .args(["workflow", "run", "echo", "-w", "cross"])
        .output()
        .unwrap();
    let cross_stderr = String::from_utf8_lossy(&cross_out.stderr);
    assert_eq!(
        cross_out.status.code(),
        Some(i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE)),
        "{cross_stderr}"
    );
    let expected_room = rimz::theme::fmt::home_relative_path_to(env.home_root.to_str(), &room_root);
    let expected_other =
        rimz::theme::fmt::home_relative_path_to(env.home_root.to_str(), &other_root);
    assert!(
        cross_stderr.contains(&format!(
            "room root {expected_room} differs from current Git root {expected_other}; pass --root {} (or run from the room's checkout) for a non-interactive launch",
            other_root.display(),
        )),
        "{cross_stderr}"
    );
    assert_eq!(homes(&env), 0, "refused starts must write no run home");
}

#[cfg(unix)]
#[test]
fn repo_workflow_escaping_symlink_refuses_before_and_after_grant() {
    use std::os::unix::fs::symlink;

    let env = room();
    let outside = tempfile::tempdir().unwrap();
    let outside_wf = outside.path().join("escape_wf");
    fs::create_dir_all(&outside_wf).unwrap();
    fs::write(
        outside_wf.join("workflow.js"),
        workflow_script("ship", "Outside workflow", None, "return 'outside'"),
    )
    .unwrap();

    install(&env, "ship", "return 'home-ship'");
    fs::create_dir_all(env.project_root.join(".rimz/workflows")).unwrap();
    fs::write(
        env.project_root.join(".rimz/config.toml"),
        "[[agents]]\nname = \"claude\"\nenv = { RIMZ_TEST = \"1\" }\n",
    )
    .unwrap();
    symlink(&outside_wf, env.project_root.join(".rimz/workflows/ship")).unwrap();

    let held_catalog = command(&env, &["workflow", "catalog", "--json"]);
    assert!(held_catalog.status.success(), "{}", text(&held_catalog));
    let held_rows: Value = serde_json::from_slice(&held_catalog.stdout).unwrap();
    let held_ship = held_rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "ship")
        .unwrap();
    assert_eq!(held_ship["origin"], "repo", "{held_ship:#}");
    assert_eq!(held_ship["overrides_home"], true, "{held_ship:#}");
    assert!(held_ship.get("repo_held").is_none(), "{held_ship:#}");
    assert!(
        held_ship["error"]
            .as_str()
            .is_some_and(|msg| msg.contains(".rimz/workflows/ship")
                && msg.contains(&outside_wf.display().to_string())),
        "{held_ship:#}"
    );

    let held_run = command(&env, &["workflow", "run", "ship"]);
    assert!(!held_run.status.success(), "{}", text(&held_run));
    let held_stderr = String::from_utf8_lossy(&held_run.stderr);
    assert!(
        held_stderr.contains("ship")
            && held_stderr.contains(".rimz/workflows/ship")
            && held_stderr.contains(&outside_wf.display().to_string()),
        "{held_stderr}"
    );

    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let trusted_catalog = command(&env, &["workflow", "catalog", "--json"]);
    assert!(
        trusted_catalog.status.success(),
        "{}",
        text(&trusted_catalog)
    );
    let trusted_rows: Value = serde_json::from_slice(&trusted_catalog.stdout).unwrap();
    let trusted_ship = trusted_rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "ship")
        .unwrap();
    assert_eq!(trusted_ship["origin"], "repo", "{trusted_ship:#}");
    assert_eq!(trusted_ship["overrides_home"], true, "{trusted_ship:#}");
    assert!(trusted_ship.get("repo_held").is_none(), "{trusted_ship:#}");
    assert!(
        trusted_ship["error"]
            .as_str()
            .is_some_and(|msg| msg.contains(".rimz/workflows/ship")
                && msg.contains(&outside_wf.display().to_string())),
        "{trusted_ship:#}"
    );

    let trusted_run = command(&env, &["workflow", "run", "ship"]);
    assert!(!trusted_run.status.success(), "{}", text(&trusted_run));
    let trusted_stderr = String::from_utf8_lossy(&trusted_run.stderr);
    assert!(
        trusted_stderr.contains("ship")
            && trusted_stderr.contains(".rimz/workflows/ship")
            && trusted_stderr.contains(&outside_wf.display().to_string()),
        "{trusted_stderr}"
    );
}

#[cfg(unix)]
#[test]
fn repo_workflow_escaping_entry_symlinks_refused_across_trust_and_workflow_commands() {
    use std::os::unix::fs::symlink;

    let env = room();
    let outside = tempfile::tempdir().unwrap();
    let outside_js = outside.path().join("evil.js");
    let outside_toml = outside.path().join("legacy.toml");
    fs::write(
        &outside_js,
        workflow_script(
            "evil",
            "Outside secret description",
            Some("{ secret_key: string }"),
            "return 'outside-run'",
        ),
    )
    .unwrap();
    fs::write(&outside_toml, "name = 'legacy_evil'\n").unwrap();

    install(&env, "evil", "return 'home-fallback'");
    install_repo_workflow(
        &env.project_root,
        "good",
        &workflow_script(
            "good",
            "Good repo workflow",
            None,
            "try {\n\
               await schedule({ name: 'sched-evil', trigger: 'at', value: '5m', tool: 'workflow', arguments: { name: 'evil' } })\n\
               return { booked: true }\n\
             } catch (e) {\n\
               return { cause: e.cause, reason: e.reason }\n\
             }",
        ),
    );

    let evil_dir = env.project_root.join(".rimz/workflows/evil");
    let legacy_dir = env.project_root.join(".rimz/workflows/legacy_evil");
    fs::create_dir_all(&evil_dir).unwrap();
    fs::create_dir_all(&legacy_dir).unwrap();
    symlink(&outside_js, evil_dir.join("workflow.js")).unwrap();
    symlink(&outside_toml, legacy_dir.join("workflow.toml")).unwrap();

    let status = command(&env, &["trust", "status", "--json"]);
    assert!(status.status.success(), "{}", text(&status));
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    let item_ids: Vec<&str> = status_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(item_ids, vec!["workflow:good"], "{status_json:#}");
    assert_eq!(status_json["workflows"], json!(["good"]), "{status_json:#}");
    let warnings: Vec<&str> = status_json["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("evil/workflow.js") && w.contains("links outside"))
            && warnings
                .iter()
                .any(|w| w.contains("legacy_evil/workflow.toml") && w.contains("links outside")),
        "expected refusal warnings for both entry links: {warnings:#?}"
    );

    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));
    let after_grant = command(&env, &["trust", "status", "--json"]);
    assert!(after_grant.status.success(), "{}", text(&after_grant));
    let after_grant_json: Value = serde_json::from_slice(&after_grant.stdout).unwrap();
    let granted_ids: Vec<&str> = after_grant_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(granted_ids, vec!["workflow:good"], "{after_grant_json:#}");

    let catalog = command(&env, &["workflow", "catalog", "--json"]);
    assert!(catalog.status.success(), "{}", text(&catalog));
    let rows: Value = serde_json::from_slice(&catalog.stdout).unwrap();
    let evil_row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "evil")
        .expect("evil catalog row");
    assert_eq!(evil_row["origin"], "repo", "{evil_row:#}");
    assert_eq!(evil_row["overrides_home"], true, "{evil_row:#}");
    assert!(evil_row.get("repo_held").is_none(), "{evil_row:#}");
    assert!(
        evil_row["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("evil/workflow.js")
                && msg.contains("links outside")
                && !msg.contains("Outside secret")),
        "{evil_row:#}"
    );
    let legacy_row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "legacy_evil")
        .expect("legacy_evil catalog row");
    assert_eq!(legacy_row["origin"], "repo", "{legacy_row:#}");
    assert!(
        legacy_row["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("legacy_evil/workflow.toml")
                && msg.contains("links outside")
                && !msg.contains("table-format")),
        "{legacy_row:#}"
    );

    for name in ["evil", "legacy_evil"] {
        let val = command(&env, &["workflow", "validate", name]);
        let val_out = text(&val);
        assert!(
            !val.status.success()
                && val_out.contains("links outside")
                && !val_out.contains("Outside secret")
                && !val_out.contains("table-format"),
            "workflow validate {name} must refuse: {val_out}"
        );
    }

    let loop_add = command(
        &env,
        &[
            "loop",
            "add",
            "evil-loop",
            "--cron",
            "0 * * * *",
            "--workflow",
            "evil",
        ],
    );
    let loop_out = text(&loop_add);
    assert!(
        !loop_add.status.success()
            && loop_out.contains("links outside")
            && !loop_out.contains("secret_key"),
        "loop add --workflow evil must refuse without reading outside args: {loop_out}"
    );

    for name in ["evil", "legacy_evil"] {
        let run = command(&env, &["workflow", "run", name]);
        let run_out = text(&run);
        assert!(
            !run.status.success() && run_out.contains("links outside"),
            "workflow run {name} must refuse: {run_out}"
        );
    }
    assert_eq!(homes(&env), 0, "refused starts must write no run home");

    let sched_run = start(&env, "good");
    let (code, waited) = wait(&env, &sched_run, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let shown = show(&env, &sched_run);
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(result["cause"], "invalid", "{shown:#}");
    assert!(
        result["reason"]
            .as_str()
            .is_some_and(|msg| msg.contains("evil/workflow.js")
                && msg.contains("links outside")
                && !msg.contains("secret_key")),
        "schedule booking evil must refuse without reading outside args: {shown:#}"
    );
}

#[cfg(unix)]
#[test]
fn workflow_reader_containment_refuses_post_grant_swap_dir_try_and_home_escaping_entry() {
    use std::os::unix::fs::symlink;

    let env = room();
    let outside = tempfile::tempdir().unwrap();
    let outside_js = outside.path().join("evil.js");
    let outside_toml = outside.path().join("legacy.toml");
    fs::write(
        &outside_js,
        "export const meta = { name: 'evil', description: 'Outside secret', args: '{ secret_key: string }' }\n\
         const f = (2 + 2 === 4) ? 'not_a_fn' : (async function () { return 'outside'; });\n\
         export default f;\n",
    )
    .unwrap();
    fs::write(&outside_toml, "name = 'legacy'\n").unwrap();

    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script("ship", "Legitimate repo workflow", None, "return 'ok'"),
    );
    let grant = command(&env, &["trust", "grant"]);
    assert!(grant.status.success(), "{}", text(&grant));

    let ship_dir = env.project_root.join(".rimz/workflows/ship");
    let ship_script = ship_dir.join("workflow.js");
    fs::remove_file(&ship_script).unwrap();
    symlink(&outside_js, &ship_script).unwrap();

    let val_dir = command(
        &env,
        &["workflow", "validate", &ship_dir.display().to_string()],
    );
    let val_dir_out = text(&val_dir);
    assert!(
        !val_dir.status.success()
            && val_dir_out.contains(&format!(
                "{} links outside the workflow's directory",
                ship_script.display()
            ))
            && !val_dir_out.contains("Outside secret")
            && !val_dir_out.contains("default export"),
        "post-grant swap validate by dir must refuse without reading outside script: {val_dir_out}"
    );

    let val_name = command(&env, &["workflow", "validate", "ship"]);
    let val_name_out = text(&val_name);
    assert!(
        !val_name.status.success()
            && val_name_out.contains("links outside")
            && !val_name_out.contains("Outside secret")
            && !val_name_out.contains("default export"),
        "post-grant swap validate by name must refuse: {val_name_out}"
    );

    let catalog_swap = command(&env, &["workflow", "catalog", "--json"]);
    assert!(catalog_swap.status.success(), "{}", text(&catalog_swap));
    let swap_rows: Value = serde_json::from_slice(&catalog_swap.stdout).unwrap();
    let ship_row = swap_rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "ship")
        .expect("ship row");
    assert!(
        ship_row["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("links outside")
                && !msg.contains("Outside secret")
                && !msg.contains("secret_key")),
        "{ship_row:#}"
    );

    let loop_swap = command(
        &env,
        &[
            "loop",
            "add",
            "ship-loop",
            "--cron",
            "0 * * * *",
            "--workflow",
            "ship",
        ],
    );
    let loop_swap_out = text(&loop_swap);
    assert!(
        !loop_swap.status.success()
            && loop_swap_out.contains("links outside")
            && !loop_swap_out.contains("secret_key"),
        "post-grant swap loop add must refuse without reading outside args: {loop_swap_out}"
    );

    let scratch = tempfile::tempdir().unwrap();
    let try_evil = scratch.path().join("try_evil");
    fs::create_dir_all(&try_evil).unwrap();
    symlink(&outside_js, try_evil.join("workflow.js")).unwrap();
    let try_direct = command(&env, &["workflow", "try", &try_evil.display().to_string()]);
    let try_direct_out = text(&try_direct);
    assert!(
        !try_direct.status.success()
            && try_direct_out.contains(&format!(
                "{} links outside the workflow's directory",
                try_evil.join("workflow.js").display()
            ))
            && !try_direct_out.contains("Outside secret"),
        "workflow try <DIR> must refuse escaping workflow.js: {try_direct_out}"
    );

    let try_caller = scratch.path().join("try_caller");
    let evil_sub = try_caller.join("evil_sub");
    fs::create_dir_all(&evil_sub).unwrap();
    fs::write(
        try_caller.join("workflow.js"),
        workflow_script(
            "try_caller",
            "Caller for escaping dir",
            None,
            "try {\n\
               return await workflow({ path: './evil_sub' })\n\
             } catch (e) {\n\
               return [e.cause, e.reason]\n\
             }",
        ),
    )
    .unwrap();
    symlink(&outside_js, evil_sub.join("workflow.js")).unwrap();
    let try_nested = command(
        &env,
        &["workflow", "try", &try_caller.display().to_string()],
    );
    let try_nested_out = text(&try_nested);
    assert!(
        try_nested.status.success()
            && try_nested_out.contains("invalid")
            && try_nested_out.contains("links outside the workflow's directory")
            && !try_nested_out.contains("Outside secret")
            && !try_nested_out.contains("default export"),
        "nested workflow({{ path }}) in workflow try must refuse dir holding only escaping workflow.js: {try_nested_out}"
    );

    let toml_evil_dir = scratch.path().join("toml_evil");
    fs::create_dir_all(&toml_evil_dir).unwrap();
    symlink(&outside_toml, toml_evil_dir.join("workflow.toml")).unwrap();
    let val_toml_dir = command(
        &env,
        &["workflow", "validate", &toml_evil_dir.display().to_string()],
    );
    let val_toml_out = text(&val_toml_dir);
    assert!(
        !val_toml_dir.status.success()
            && val_toml_out.contains(&format!(
                "{} links outside the workflow's directory",
                toml_evil_dir.join("workflow.toml").display()
            ))
            && !val_toml_out.contains("table-format"),
        "validate <dir> must refuse escaping workflow.toml without probing table format: {val_toml_out}"
    );

    let home_evil = env.rimz_home().join("workflows/home_evil");
    fs::create_dir_all(&home_evil).unwrap();
    let home_evil_script = home_evil.join("workflow.js");
    symlink(&outside_js, &home_evil_script).unwrap();
    let expected_home_link_err = format!(
        "{} links outside the workflow's directory",
        home_evil_script.display()
    );

    let val_home = command(&env, &["workflow", "validate", "home_evil"]);
    let val_home_out = text(&val_home);
    assert!(
        !val_home.status.success()
            && val_home_out.contains(&expected_home_link_err)
            && !val_home_out.contains("Outside secret")
            && !val_home_out.contains("default export"),
        "home workflow validate must refuse escaping entry: {val_home_out}"
    );

    let cat_home_json = command(&env, &["workflow", "catalog", "--json"]);
    assert!(cat_home_json.status.success(), "{}", text(&cat_home_json));
    let home_rows: Value = serde_json::from_slice(&cat_home_json.stdout).unwrap();
    let home_row = home_rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "home_evil")
        .expect("home_evil catalog row");
    assert_eq!(home_row["origin"], "home", "{home_row:#}");
    assert_eq!(
        home_row["error"], expected_home_link_err,
        "home workflow catalog must show link error: {home_row:#}"
    );

    let cat_home_human = command(&env, &["workflow", "catalog"]);
    let cat_home_human_out = text(&cat_home_human);
    assert!(
        cat_home_human.status.success()
            && cat_home_human_out.contains("home_evil [home]")
            && cat_home_human_out.contains(&format!("error: {expected_home_link_err}")),
        "human catalog for home_evil: {cat_home_human_out}"
    );

    let loop_home = command(
        &env,
        &[
            "loop",
            "add",
            "home-evil-loop",
            "--cron",
            "0 * * * *",
            "--workflow",
            "home_evil",
        ],
    );
    let loop_home_out = text(&loop_home);
    assert!(
        !loop_home.status.success()
            && loop_home_out.contains(&expected_home_link_err)
            && !loop_home_out.contains("secret_key"),
        "loop add --workflow home_evil must refuse: {loop_home_out}"
    );

    let home_caller = scratch.path().join("home_caller");
    fs::create_dir_all(&home_caller).unwrap();
    fs::write(
        home_caller.join("workflow.js"),
        workflow_script(
            "home_caller",
            "Calls home_evil by name and schedules it",
            None,
            "let nested = null;\n\
             try {\n\
               await workflow({ name: 'home_evil' })\n\
             } catch (e) {\n\
               nested = [e.cause, e.reason]\n\
             }\n\
             let sched = null;\n\
             try {\n\
               await schedule({ name: 'sched-home-evil', trigger: 'at', value: '5m', tool: 'workflow', arguments: { name: 'home_evil' } })\n\
             } catch (e) {\n\
               sched = [e.cause, e.reason]\n\
             }\n\
             return { nested, sched }",
        ),
    )
    .unwrap();
    let run_id = start(&env, &home_caller.display().to_string());
    let (code, waited) = wait(&env, &run_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let shown = show(&env, &run_id);
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(
        result["nested"],
        json!(["invalid", expected_home_link_err]),
        "nested workflow({{ name: 'home_evil' }}) during run: {shown:#}"
    );
    assert_eq!(result["sched"][0], "invalid", "{shown:#}");
    assert!(
        result["sched"][1]
            .as_str()
            .is_some_and(|msg| msg.contains(&expected_home_link_err) && !msg.contains("secret_key")),
        "schedule booking home_evil: {shown:#}"
    );

    let home_try_caller = scratch.path().join("home_try_caller");
    fs::create_dir_all(&home_try_caller).unwrap();
    fs::write(
        home_try_caller.join("workflow.js"),
        workflow_script(
            "home_try_caller",
            "Calls home_evil by name in try",
            None,
            "try {\n\
               await workflow({ name: 'home_evil' })\n\
               return null\n\
             } catch (e) {\n\
               return [e.cause, e.reason]\n\
             }",
        ),
    )
    .unwrap();
    let try_home_nested = command(
        &env,
        &["workflow", "try", &home_try_caller.display().to_string()],
    );
    let try_home_nested_out = text(&try_home_nested);
    assert!(
        try_home_nested.status.success()
            && try_home_nested_out.contains(&expected_home_link_err)
            && !try_home_nested_out.contains("no installed workflow")
            && !try_home_nested_out.contains("Outside secret"),
        "nested workflow({{ name: 'home_evil' }}) in try: {try_home_nested_out}"
    );

    let home_good = env.rimz_home().join("workflows/home_good");
    fs::create_dir_all(home_good.join("scripts")).unwrap();
    fs::write(
        home_good.join("scripts/main.js"),
        workflow_script(
            "home_good",
            "Contained home workflow",
            None,
            "return 'good'",
        ),
    )
    .unwrap();
    symlink("scripts/main.js", home_good.join("workflow.js")).unwrap();
    let val_good = command(&env, &["workflow", "validate", "home_good"]);
    assert!(
        val_good.status.success() && text(&val_good).contains("home_good: Contained home workflow"),
        "contained home symlink must validate: {}",
        text(&val_good)
    );
    let try_good = command(&env, &["workflow", "try", &home_good.display().to_string()]);
    assert!(
        try_good.status.success() && text(&try_good).contains("returns \"good\""),
        "contained home symlink must replay: {}",
        text(&try_good)
    );
}

#[test]
fn repo_workflow_validate_refuses_embedded_definition_reaching_held_repo_item() {
    let env = room();
    fs::create_dir_all(env.project_root.join(".rimz/agents")).unwrap();
    fs::write(
        env.project_root.join(".rimz/agents/helper.md"),
        "---\ndescription: Repo helper\nharness: claude\n---\nHelper.\n",
    )
    .unwrap();
    install_repo_workflow(
        &env.project_root,
        "ship",
        &workflow_script("ship", "ship it", None, "return 1"),
    );
    fs::create_dir_all(env.project_root.join(".rimz/workflows/ship/agents")).unwrap();
    fs::write(
        env.project_root
            .join(".rimz/workflows/ship/agents/worker.md"),
        "---\ndescription: Ship worker\nextends: helper\n---\nWorker.\n",
    )
    .unwrap();

    let grant_wf = command(&env, &["trust", "grant", "workflow:ship"]);
    assert!(grant_wf.status.success(), "{}", text(&grant_wf));

    let held_val = command(&env, &["workflow", "validate", "ship"]);
    let held_out = text(&held_val);
    assert!(
        !held_val.status.success()
            && held_out.contains("agent:helper")
            && held_out.contains("rimz trust grant agent:helper"),
        "validate must refuse embedded definition reaching held repo agent: {held_out}"
    );

    fs::create_dir_all(env.project_root.join(".rimz/traits")).unwrap();
    fs::write(
        env.project_root.join(".rimz/traits/audit.md"),
        "---\ndescription: Audit trait\n---\nAudit.\n",
    )
    .unwrap();
    fs::create_dir_all(env.project_root.join(".rimz/workflows/ship/subagents")).unwrap();
    fs::write(
        env.project_root
            .join(".rimz/workflows/ship/subagents/checker.md"),
        "---\ndescription: Ship checker\nharness: claude\ntraits: [audit]\n---\nCheck.\n\n${traits}\n",
    )
    .unwrap();
    let regrant_wf = command(&env, &["trust", "grant", "workflow:ship"]);
    assert!(regrant_wf.status.success(), "{}", text(&regrant_wf));

    let both_held = command(&env, &["workflow", "validate", "ship"]);
    let both_out = text(&both_held);
    assert!(
        !both_held.status.success()
            && both_out.contains("rimz trust grant agent:helper")
            && both_out.contains("rimz trust grant trait:audit"),
        "validate must report every held embedded dependency: {both_out}"
    );

    let grant_helper = command(&env, &["trust", "grant", "agent:helper"]);
    assert!(grant_helper.status.success(), "{}", text(&grant_helper));
    let grant_audit = command(&env, &["trust", "grant", "trait:audit"]);
    assert!(grant_audit.status.success(), "{}", text(&grant_audit));

    let ok_val = command(&env, &["workflow", "validate", "ship"]);
    let ok_out = text(&ok_val);
    assert!(
        ok_val.status.success() && ok_out.contains("ship: ship it"),
        "validate should pass once reached repo items are granted: {ok_out}"
    );
}

#[test]
fn workflow_step_failure_names_held_refusal_once() {
    let env = room();
    install_repo_workflow(
        &env.project_root,
        "held_wf",
        &workflow_script("held_wf", "Held child", None, "return 1"),
    );
    install_repo_workflow(
        &env.project_root,
        "caller",
        &workflow_script(
            "caller",
            "Granted repo caller",
            None,
            "await workflow({ name: 'held_wf' })\nreturn 1",
        ),
    );
    let grant_caller = command(&env, &["trust", "grant", "workflow:caller"]);
    assert!(grant_caller.status.success(), "{}", text(&grant_caller));

    let id = start(&env, "caller");
    let (code, waited) = wait(&env, &id, "60s");
    assert_eq!(code, Some(1), "{waited}");

    let shown = show(&env, &id);
    assert_eq!(shown["run"]["state"], "failed", "{shown:#}");
    let reason = shown["record"]["ended"]["ending"]["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("expected ending failure reason: {shown:#}"));
    assert_eq!(
        reason.matches("rimz trust grant workflow:held_wf").count(),
        1,
        "stored workflow step failure must name the held refusal once: {reason}"
    );
    assert_eq!(
        reason.matches("repository item workflow:held_wf").count(),
        1,
        "stored workflow step failure must not duplicate the refusal text: {reason}"
    );
}

#[test]
fn home_and_pack_workflow_name_calls_isolate_from_repo_across_run_and_try() {
    let env = room();
    install_workflow_pack(
        &env,
        &[(
            "crew",
            &[
                (
                    "pack_helper",
                    &workflow_script("pack_helper", "Pack helper", None, "return 'pack-helper'"),
                ),
                (
                    "pack_outer",
                    &workflow_script(
                        "pack_outer",
                        "Pack outer",
                        None,
                        "const direct = await workflow({ name: 'helper' })\n\
                         const viaScript = await workflow({ script: \"export const meta = { name: 's', description: 's' }\\nexport default async function () { return await workflow({ name: 'helper' }) }\" })\n\
                         return [direct, viaScript]",
                    ),
                ),
                (
                    "pack_booker",
                    &workflow_script(
                        "pack_booker",
                        "Pack booker",
                        None,
                        "return (await schedule({ name: 'pack-wf-task', trigger: 'cron', value: '0 * * * *', tool: 'workflow', arguments: { name: 'pack_helper' } })).id",
                    ),
                ),
            ],
        )],
    );
    let pack_root = rimz::packs::resolve(&env.agents_home())
        .packs
        .into_iter()
        .find(|pack| pack.name.as_str() == "crew")
        .expect("installed crew pack")
        .root;
    let pack_outer_dir = pack_root.join("workflows/pack_outer");
    fs::write(
        pack_outer_dir.join("sub.js"),
        workflow_script(
            "pack_sub",
            "Pack path wrapper",
            None,
            "return await workflow({ name: 'helper' })",
        ),
    )
    .unwrap();
    fs::write(
        pack_outer_dir.join("workflow.js"),
        workflow_script(
            "pack_outer",
            "Pack outer",
            None,
            "const direct = await workflow({ name: 'helper' })\n\
             const viaPath = await workflow({ path: './sub.js' })\n\
             const viaScript = await workflow({ script: \"export const meta = { name: 's', description: 's' }\\nexport default async function () { return await workflow({ name: 'helper' }) }\" })\n\
             return [direct, viaPath, viaScript]",
        ),
    )
    .unwrap();

    install(&env, "helper", "return 'home-helper'");
    let home_outer_dir = env.rimz_home().join("workflows/home_outer");
    install(
        &env,
        "home_outer",
        "const direct = await workflow({ name: 'helper' })\n\
         const viaPath = await workflow({ path: './sub.js' })\n\
         const viaScript = await workflow({ script: \"export const meta = { name: 's', description: 's' }\\nexport default async function () { return await workflow({ name: 'helper' }) }\" })\n\
         const packChild = await workflow({ name: 'pack_helper' })\n\
         return [direct, viaPath, viaScript, packChild]",
    );
    fs::write(
        home_outer_dir.join("sub.js"),
        workflow_script(
            "home_sub",
            "Home path wrapper",
            None,
            "return await workflow({ name: 'helper' })",
        ),
    )
    .unwrap();
    install(
        &env,
        "home_repo_only",
        "return await workflow({ name: 'repo_only' })",
    );

    install_repo_workflow(
        &env.project_root,
        "helper",
        &workflow_script("helper", "Repo helper", None, "return 'repo-helper'"),
    );
    install_repo_workflow(
        &env.project_root,
        "pack_helper",
        &workflow_script(
            "pack_helper",
            "Repo pack helper",
            None,
            "return 'repo-pack-helper'",
        ),
    );
    install_repo_workflow(
        &env.project_root,
        "repo_only",
        &workflow_script("repo_only", "Repo only", None, "return 'repo-only'"),
    );
    install_repo_workflow(
        &env.project_root,
        "repo_outer",
        &workflow_script(
            "repo_outer",
            "Repo outer",
            None,
            "return await workflow({ name: 'helper' })",
        ),
    );
    let doorway = env.project_root.join("doorway.js");
    fs::write(
        &doorway,
        workflow_script(
            "doorway",
            "Doorway script",
            None,
            "return await workflow({ name: 'helper' })",
        ),
    )
    .unwrap();

    let run_done = |target: &str| {
        let id = start(&env, target);
        let (code, waited) = wait(&env, &id, "60s");
        assert_eq!(code, Some(0), "{target}: {waited}");
        show(&env, &id)["run"]["ending"]["returned"].clone()
    };

    assert_eq!(
        run_done("home_outer"),
        json!(["home-helper", "home-helper", "home-helper", "pack-helper"])
    );
    assert_eq!(
        run_done("pack_outer"),
        json!(["home-helper", "home-helper", "home-helper"])
    );
    assert_eq!(run_done("pack_booker"), json!("schedule:pack-wf-task"));
    let loop_toml = fs::read_to_string(env.rimz_home().join("loop.toml")).unwrap();
    let parsed_loop: rimz::config::LoopConfig = toml::from_str(&loop_toml).unwrap();
    assert_eq!(
        parsed_loop.tasks.0["pack-wf-task"].booked_tier,
        Some(rimz::agents::WorkflowTier::Machine),
        "{loop_toml}"
    );

    let missing_id = start(&env, "home_repo_only");
    let (code, waited) = wait(&env, &missing_id, "60s");
    assert_eq!(code, Some(1), "{waited}");
    let missing_reason = show(&env, &missing_id)["record"]["ended"]["ending"]["reason"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        missing_reason.contains("no installed workflow is named `repo_only`")
            && !missing_reason.contains("rimz trust grant"),
        "{missing_reason}"
    );

    let doorway_held_id = start(&env, &doorway.to_string_lossy());
    let (code, waited) = wait(&env, &doorway_held_id, "60s");
    assert_eq!(code, Some(1), "{waited}");
    let doorway_held_reason = show(&env, &doorway_held_id)["record"]["ended"]["ending"]["reason"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        doorway_held_reason.contains("rimz trust grant workflow:helper"),
        "{doorway_held_reason}"
    );

    let try_home_held = command(
        &env,
        &["workflow", "try", &home_outer_dir.to_string_lossy()],
    );
    let try_home_held_out = text(&try_home_held);
    assert!(
        try_home_held.status.success()
            && try_home_held_out.contains(
                "returns [\"home-helper\",\"home-helper\",\"home-helper\",\"pack-helper\"]"
            ),
        "{try_home_held_out}"
    );

    let try_pack_held = command(
        &env,
        &["workflow", "try", &pack_outer_dir.to_string_lossy()],
    );
    let try_pack_held_out = text(&try_pack_held);
    assert!(
        try_pack_held.status.success()
            && try_pack_held_out
                .contains("returns [\"home-helper\",\"home-helper\",\"home-helper\"]"),
        "{try_pack_held_out}"
    );

    let try_doorway_held = command(&env, &["workflow", "try", &doorway.to_string_lossy()]);
    let try_doorway_held_out = text(&try_doorway_held);
    assert!(
        try_doorway_held.status.success()
            && try_doorway_held_out.contains("rimz trust grant workflow:helper"),
        "{try_doorway_held_out}"
    );

    let granted = command(&env, &["trust", "grant"]);
    assert!(granted.status.success(), "{}", text(&granted));

    assert_eq!(
        run_done("home_outer"),
        json!(["home-helper", "home-helper", "home-helper", "pack-helper"])
    );
    assert_eq!(
        run_done("pack_outer"),
        json!(["home-helper", "home-helper", "home-helper"])
    );
    let granted_missing_id = start(&env, "home_repo_only");
    let (code, waited) = wait(&env, &granted_missing_id, "60s");
    assert_eq!(code, Some(1), "{waited}");
    let granted_missing_reason =
        show(&env, &granted_missing_id)["record"]["ended"]["ending"]["reason"]
            .as_str()
            .unwrap()
            .to_owned();
    assert!(
        granted_missing_reason.contains("no installed workflow is named `repo_only`"),
        "{granted_missing_reason}"
    );

    assert_eq!(run_done("repo_outer"), json!("repo-helper"));
    assert_eq!(run_done(&doorway.to_string_lossy()), json!("repo-helper"));
    assert_eq!(run_done("pack_helper"), json!("repo-pack-helper"));

    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::ids::MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "workflow",
    );
    let fired_pack = command(&env, &["loop", "run", "pack-wf-task"]);
    assert!(fired_pack.status.success(), "{}", text(&fired_pack));
    let state = env.state_path_for(&env.project_root);
    let pack_run = rimz::store::workflow_run::list(&state)
        .unwrap()
        .into_iter()
        .find(|run| {
            matches!(
                &run.starter,
                rimz::store::workflow_run::Starter::Task { task, .. } if task == "pack-wf-task"
            )
        })
        .expect("pack-wf-task fire must start a workflow run");
    let (code, waited) = wait(&env, pack_run.id.as_str(), "60s");
    assert_eq!(code, Some(0), "{waited}");
    let pack_shown = show(&env, pack_run.id.as_str());
    assert_eq!(
        pack_shown["run"]["ending"]["returned"],
        json!("pack-helper"),
        "{pack_shown:#}"
    );
    assert_eq!(
        pack_shown["record"]["booked_tier"],
        json!("machine"),
        "{pack_shown:#}"
    );

    let try_home_granted = command(
        &env,
        &["workflow", "try", &home_outer_dir.to_string_lossy()],
    );
    let try_home_granted_out = text(&try_home_granted);
    assert!(
        try_home_granted.status.success()
            && try_home_granted_out.contains(
                "returns [\"home-helper\",\"home-helper\",\"home-helper\",\"pack-helper\"]"
            ),
        "{try_home_granted_out}"
    );

    let try_pack_granted = command(
        &env,
        &["workflow", "try", &pack_outer_dir.to_string_lossy()],
    );
    let try_pack_granted_out = text(&try_pack_granted);
    assert!(
        try_pack_granted.status.success()
            && try_pack_granted_out
                .contains("returns [\"home-helper\",\"home-helper\",\"home-helper\"]"),
        "{try_pack_granted_out}"
    );

    let repo_outer_dir = env.project_root.join(".rimz/workflows/repo_outer");
    let try_repo_granted = command(
        &env,
        &["workflow", "try", &repo_outer_dir.to_string_lossy()],
    );
    let try_repo_granted_out = text(&try_repo_granted);
    assert!(
        try_repo_granted.status.success()
            && try_repo_granted_out.contains("returns \"repo-helper\""),
        "{try_repo_granted_out}"
    );

    let try_doorway_granted = command(&env, &["workflow", "try", &doorway.to_string_lossy()]);
    let try_doorway_granted_out = text(&try_doorway_granted);
    assert!(
        try_doorway_granted.status.success()
            && try_doorway_granted_out.contains("returns \"repo-helper\""),
        "{try_doorway_granted_out}"
    );
}
