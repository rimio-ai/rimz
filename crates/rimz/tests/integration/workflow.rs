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
fn embedded_definitions_stay_out_of_listings_and_validate_reports_a_broken_one() {
    let env = room();
    install(&env, "land", "return 1");
    fs::create_dir_all(env.rimz_home().join("agents")).unwrap();
    fs::write(
        env.rimz_home().join("agents/planner.md"),
        "---\ndescription: Planner\nagent: claude\n---\nPlanner.",
    )
    .unwrap();
    let land = env.rimz_home().join("workflows/land");
    fs::create_dir_all(land.join("agents")).unwrap();
    fs::write(
        land.join("agents/triager.md"),
        "---\ndescription: Land triager\nagent: claude\n---\nTriager.",
    )
    .unwrap();
    let broken = land.join("agents/broken.md");
    fs::write(
        &broken,
        "---\ndescription: Broken\nagent: nonexistent_parent\n---\nBroken.",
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
                "{} holds embedded definition tree `agents/`; install this folder under {} or in a \
                 pack and start it by name",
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
        "---\ndescription: Bad stem\nagent: claude\n---\nBad stem.",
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
        "---\ndescription: Unsafe workflow triager\nagent: claude\n---\nTriager.",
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
    #[cfg(unix)]
    if !nix::unistd::getuid().is_root() {
        use std::os::unix::fs::PermissionsExt;

        install(&env, "locked", "return 1");
        let locked_agents = env.rimz_home().join("workflows/locked/agents");
        fs::create_dir_all(&locked_agents).unwrap();
        fs::set_permissions(&locked_agents, fs::Permissions::from_mode(0o000)).unwrap();
        let agents_val = command(&env, &["agents", "validate"]);
        let workflow_val = command(&env, &["workflow", "validate", "locked"]);
        fs::set_permissions(&locked_agents, fs::Permissions::from_mode(0o700)).unwrap();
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
    // A project config that fails `config::effective::load` (`EffectiveConfigErr::ProjectTiers`).
    let project_cfg = env.project_root.join(".rimz/config.toml");
    fs::create_dir_all(project_cfg.parent().unwrap()).unwrap();
    fs::write(&project_cfg, "[tiers]\nfast = ['claude']\n").unwrap();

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
        assert!(
            !output.status.success()
                && text(&output).contains(&format!("unknown workflow run {id}")),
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
        "---\ndescription: Shared only\nagent: claude\n---\nShared only.\n",
    );
    write_def(
        "agents/broken.md",
        "---\ndescription: Shared broken\nagent: shared_bad_parent\n---\nShared broken.\n",
    );
    install(
        &env,
        "caller",
        "const results = {}\n\
         try { await agent({ profile: 'callee~callee_only', prompt: 'p' }) } catch (e) { results.cross_caller = [e.cause, e.reason] }\n\
         results.callee = await workflow({ source: 'name', value: 'callee' })\n\
         return results",
    );
    write_def(
        "workflows/caller/agents/caller_only.md",
        "---\ndescription: Caller only\nagent: claude\n---\nCaller only.\n",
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
             out.inline = await workflow({{ source: 'script', value: {} }})\n\
             return out",
            serde_json::to_string(inline).unwrap()
        ),
    );
    write_def(
        "workflows/callee/agents/callee_only.md",
        "---\ndescription: Callee only\nagent: codex\n---\nCallee only.\n",
    );
    write_def(
        "workflows/callee/agents/broken.md",
        "---\ndescription: Callee broken\nagent: callee_bad_parent\n---\nCallee broken.\n",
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
        "---\ndescription: Shared worker\nagent: claude\n---\nWork.\n",
    )
    .unwrap();

    install(
        &env,
        "caller",
        &format!(
            "return await workflow({{ source: 'name', value: 'callee', cwd: {} }})",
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
         out.wf_default = (await schedule({ name: 'wf-default', trigger: 'at', value: '5m', tool: 'workflow', arguments: { source: 'name', value: 'callee' } })).id\n\
         try {\n\
           await schedule({ name: 'wf-bad', trigger: 'at', value: '5m', tool: 'workflow', arguments: { source: 'name', value: 'callee', cwd: 'sub' } })\n\
         } catch (e) {\n\
           out.wf_bad = [e.cause, e.reason]\n\
         }\n\
         return out",
    );

    let id = start(&env, "caller");
    let (code, waited) = wait(&env, &id, "60s");
    let shown = show(&env, &id);
    assert_eq!(code, Some(0), "{waited}{shown:#}");
    let result = &shown["record"]["ended"]["ending"]["result"];
    assert_eq!(result["wf_bad"][0], "invalid", "{result:#}");
    assert!(
        result["wf_bad"][1].as_str().unwrap_or("").contains("cwd"),
        "{result:#}"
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

    let human = text(&command(&env, &["workflow", "show", &id]));
    let expected = format!(
        "timeout paused since {} (step 1 waits on you)",
        rimz::utils::time::format_local_timestamp(since)
    );
    assert!(
        human.contains(&expected) && !human.contains("times out"),
        "{human}"
    );

    let canceled = command(&env, &["workflow", "cancel", &id]);
    assert!(canceled.status.success(), "{}", text(&canceled));
    let canceled_json = &show(&env, &id)["record"];
    assert!(
        canceled_json["bounds"].get("paused").is_none(),
        "canceled run must clear bounds.paused in --json: {canceled_json:#}"
    );
    let canceled_human = text(&command(&env, &["workflow", "show", &id]));
    let canceled_times_out = format!("times out {}", local(&canceled_json["bounds"]["expires"]));
    assert!(
        canceled_human.contains(&canceled_times_out)
            && !canceled_human.contains("timeout paused")
            && !canceled_human.contains("waits on you"),
        "canceled run must not show paused timeout: {canceled_human}"
    );

    let resumed = command(&env, &["workflow", "resume", &id, "--timeout", "2h"]);
    assert!(resumed.status.success(), "{}", text(&resumed));

    let record = &show(&env, &id)["record"];
    assert!(record["bounds"].get("paused").is_none(), "{record:#}");
    let human = text(&command(&env, &["workflow", "show", &id]));
    let times_out = format!("times out {}", local(&record["bounds"]["expires"]));
    assert!(
        human.contains(&times_out) && !human.contains("timeout paused"),
        "{human}"
    );
    let canceled = command(&env, &["workflow", "cancel", &id]);
    assert!(canceled.status.success(), "{}", text(&canceled));
}
