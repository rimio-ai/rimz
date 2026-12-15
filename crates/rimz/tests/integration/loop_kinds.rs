//! The four kinds of loop task: what `loop add` stores and refuses for each, and how a
//! workflow, agent or team fire launches and ends.

use super::*;

/// A recorded root with a live sidebar, so a scheduled `loop run` opens no room.
fn live_room() -> Env {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "kinds",
    );
    env
}

/// An installed workflow `name` whose script runs `shell` as its one command.
fn deploy_workflow(env: &Env, name: &str, shell: &str) {
    let dir = env.rimz_home().join("workflows").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("workflow.js"),
        format!(
            "export const meta = {{ name: '{name}', description: 'a fixture' }}\n\
             export default async function () {{ return await shell({{ command: {shell:?}, timeout: '5m' }}) }}\n"
        ),
    )
    .unwrap();
}

/// The `worker` agent profile and the `forge` team, and the `smoke` workflow.
fn kinds_fixture(env: &Env) {
    write_team_signal_config(env);
    deploy_workflow(env, "smoke", "true");
}

fn stored_rows(env: &Env) -> toml::Table {
    let text = std::fs::read_to_string(loop_config_path(env)).unwrap();
    toml::from_str::<toml::Table>(&text).unwrap()["tasks"]
        .as_table()
        .unwrap()
        .clone()
}

#[test]
fn loop_add_stores_each_kind_as_its_target_and_tail_unchanged() {
    let env = live_room();
    kinds_fixture(&env);
    let adds: [&[&str]; 4] = [
        &[
            "sh-task",
            "--shell",
            "--cron",
            "0 * * * *",
            "--",
            "sh",
            "-c",
            "echo 'a b'",
        ],
        &["wf-task", "--workflow", "smoke", "--cron", "0 * * * *"],
        &[
            "agent-task",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--",
            "-p",
            "fix it",
            "--timeout",
            "5m",
        ],
        &[
            "team-task",
            "--team",
            "forge#lane",
            "--cron",
            "0 * * * *",
            "--",
            "ship it",
        ],
    ];
    for add in adds {
        loop_ok(&env, &[&["loop", "add"][..], add].concat());
    }
    let rows = stored_rows(&env);
    let shape = |name: &str| {
        let row = rows
            .get(name)
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| panic!("{name}: {rows:?}"));
        (
            row.get("kind")
                .and_then(|kind| kind.as_str())
                .map(str::to_owned),
            row.get("target")
                .and_then(|target| target.as_str())
                .map(str::to_owned),
            // An empty tail writes no `args`.
            row.get("args")
                .cloned()
                .unwrap_or(toml::Value::Array(Vec::new())),
            row.get("timeout").is_some(),
        )
    };
    let words = |words: &[&str]| toml::Value::try_from(words).unwrap();
    assert_eq!(
        shape("sh-task"),
        (
            Some("shell".to_owned()),
            None,
            words(&["sh", "-c", "echo 'a b'"]),
            true
        )
    );
    assert_eq!(
        shape("wf-task"),
        (
            Some("workflow".to_owned()),
            Some("smoke".to_owned()),
            words(&[]),
            false
        )
    );
    assert_eq!(
        shape("agent-task"),
        (
            Some("agent".to_owned()),
            Some("worker".to_owned()),
            words(&["-p", "fix it", "--timeout", "5m"]),
            false
        )
    );
    assert_eq!(
        shape("team-task"),
        (
            Some("team".to_owned()),
            Some("forge#lane".to_owned()),
            words(&["ship it"]),
            false
        )
    );
    let listed: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "agent-task", "--json"])).unwrap();
    assert_eq!(listed["entry"]["kind"], "agent", "{listed}");
}

/// `loop add` resolves an agent target in the lane its fire would launch into, as the launch
/// does: a bare role of the team that holds the tail's `--channel` lane is that team's role,
/// and outside the lane it stays unknown.
#[test]
fn loop_add_resolves_a_bare_role_in_its_team_lane() {
    let env = live_room();
    kinds_fixture(&env);
    env.install_agent_hooks("claude");
    crate::channel::register_idle_lane_agent(&env, "sess-forge-coder", "forge", Some("forge"));
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "inlane",
            "--agent",
            "reviewer",
            "--cron",
            "0 * * * *",
            "--",
            "--channel",
            "forge",
            "go",
        ],
    );
    let outside = env
        .rimz()
        .args([
            "loop",
            "add",
            "outside",
            "--agent",
            "reviewer",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&outside.stderr);
    assert!(
        !outside.status.success()
            && stderr.contains("no team, profile, or command named `reviewer`"),
        "{stderr}"
    );

    // A --subagent-profile tail names the subagent profile even where the lane's team has a
    // role of that name, and it takes one profile, never a team.
    crate::common::write_definition(
        &env,
        "subagents",
        "reviewer",
        "description: Reviewer\nharness: claude\ntools: []",
        "",
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "sub-inlane",
            "--agent",
            "reviewer",
            "--cron",
            "0 * * * *",
            "--",
            "--subagent-profile",
            "--channel",
            "forge",
            "go",
        ],
    );
    let (_, error) = loop_fail(
        &env,
        &[
            "loop",
            "add",
            "sub-team",
            "--agent",
            "forge",
            "--cron",
            "0 * * * *",
            "--",
            "--subagent-profile",
            "go",
        ],
    );
    assert!(
        error.contains(
            "loop task `sub-team`: --agent `forge`: --subagent-profile takes one profile name defined in subagents/, and `forge` is a team\n"
        ),
        "{error}"
    );
}

/// Each tail or flag a task of a launch kind cannot carry is refused at add, naming the task,
/// the kind flag and its target, and the fix; nothing is written.
#[test]
fn loop_add_refuses_what_a_launch_task_cannot_carry() {
    let env = live_room();
    kinds_fixture(&env);
    let cases: [(&[&str], &str); 33] = [
        (
            &["--workflow", "smoke", "--each-worktree", "--", "-w", "x"],
            "loop task `t`: --workflow `smoke`: -w in the tail places the run, and --each-worktree places each fire",
        ),
        (
            &["--agent", "worker", "--", "-p", "go", "--bg"],
            "loop task `t`: --agent `worker`: `-p --bg` is retired: `--stay false` starts the run that closes once a turn ends with nothing owed",
        ),
        (
            &["--workflow", "smoke", "--", "--bogus"],
            "loop task `t`: --workflow `smoke`: the tail does not parse as `rimz workflow run`:",
        ),
        (
            &["--agent", "list"],
            "loop task `t`: --agent `list`: the target reads as a `rimz agents` verb or address, not a launch spec",
        ),
        (
            &["--agent", "worker", "--", "--tmux", "go"],
            "loop task `t`: --agent `worker`: the tail sets the global flag --tmux; a fire launches in its own checkout's room",
        ),
        (&["--agent", "nobody"], "loop task `t`: --agent `nobody`: "),
        (&["--team", "nobody"], "loop task `t`: --team `nobody`: "),
        (
            &["--workflow", "nobody"],
            "loop task `t`: --workflow `nobody`: ",
        ),
        (
            &["--workflow", "./smoke"],
            "loop task `t`: --workflow `./smoke`: `./smoke` is a path; --workflow takes an installed workflow's name",
        ),
        (
            &["--workflow", "."],
            "loop task `t`: --workflow `.`: `.` is a path; --workflow takes an installed workflow's name",
        ),
        (
            &["--workflow", ".."],
            "loop task `t`: --workflow `..`: `..` is a path; --workflow takes an installed workflow's name",
        ),
        (
            &["--agent", "worker", "--", "--report", "go"],
            "loop task `t`: --agent `worker`: --report is not used in a loop task: a fire's launch always reports to its booker; remove it from the tail",
        ),
        (
            &["--agent", "worker", "--", "--report=true", "go"],
            "loop task `t`: --agent `worker`: --report is not used in a loop task: a fire's launch always reports to its booker; remove it from the tail",
        ),
        (
            &["--agent", "worker", "--", "--report=false", "go"],
            "loop task `t`: --agent `worker`: --report is not used in a loop task: a fire's launch always reports to its booker; remove it from the tail",
        ),
        (
            &["--agent", "worker", "--", "--detach", "go"],
            "launches send no report by default: drop --detach, or pass `--report=false` on `--stay false`",
        ),
        (
            &["--agent", "worker", "--", "-p", "--stdin"],
            "loop task `t`: --agent `worker`: --stdin reads a fire's stdin, which is empty; remove it from the tail",
        ),
        (
            &["--agent", "worker", "--", "--resume"],
            "loop task `t`: --agent `worker`: a bare --resume opens a picker no fire can answer; give the session id; remove it from the tail",
        ),
        (
            &["--team", "forge", "--", "--report", "go"],
            "loop task `t`: --team `forge`: --report is not used in a loop task: a fire's launch always reports to its booker; remove it from the tail",
        ),
        (
            &["--team", "forge", "--", "--report=false", "go"],
            "loop task `t`: --team `forge`: --report is not used in a loop task: a fire's launch always reports to its booker; remove it from the tail",
        ),
        (
            &["--team", "forge", "--", "--detach", "go"],
            "launches send no report by default: drop --detach, or pass `--report=false` on `--stay false`",
        ),
        (
            &["--workflow", "smoke", "--", "--detach"],
            "loop task `t`: --workflow `smoke`: --detach drops the report a task's run owes it; remove --detach\n",
        ),
        (
            &["--workflow", "smoke", "--timeout", "1h"],
            "loop task `t`: --workflow `smoke`: --timeout bounds a shell task's command; remove it: a workflow task's run takes `--timeout` in its arguments after `--`\n",
        ),
        (
            &["--agent", "worker", "--timeout", "1h"],
            "loop task `t`: --agent `worker`: --timeout bounds a shell task's command; remove it: an agent task takes `--timeout` in its arguments after `--`\n",
        ),
        (
            &["--team", "forge", "--timeout", "1h"],
            "loop task `t`: --team `forge`: --timeout bounds a shell task's command; remove it: a team task takes `--timeout` in its arguments after `--`\n",
        ),
        (
            &[
                "--agent",
                "worker",
                "--each-worktree",
                "--",
                "-w",
                "x",
                "go",
            ],
            "loop task `t`: --agent `worker`: -w in the tail places the launch, and --each-worktree places each fire",
        ),
        (
            &["--team", "forge#lane", "--each-worktree"],
            "loop task `t`: --team `forge#lane`: a `#lane` on the team places the launch, and --each-worktree places each fire",
        ),
        (
            &["--team", "forge#"],
            "loop task `t`: --team `forge#`: expected a worktree or lane after `#` in `forge#`",
        ),
        (
            &["--team", "forge#lane", "--", "-w", "x"],
            "loop task `t`: --team `forge#lane`: worktree given twice; use either `team#worktree` or `-w/--worktree`",
        ),
        (
            &["--team", "forge#lane", "--", "--channel", "x"],
            "loop task `t`: --team `forge#lane`: --channel cannot be used with team#worktree addressing",
        ),
        (
            &["-w", "deps", "--agent", "worker", "--", "-w", "other", "go"],
            "loop task `t`: --agent `worker`: -w `deps` and the launch's worktree `other` differ; keep one\n",
        ),
        (
            &["-w", "deps", "--team", "forge", "--", "-w"],
            "loop task `t`: --team `forge`: -w `deps` and the launch's worktree (a generated name) differ; keep one\n",
        ),
        (
            &[
                "-w",
                "deps",
                "--agent",
                "worker",
                "--",
                "--channel",
                "x",
                "go",
            ],
            "loop task `t`: --agent `worker`: the tail does not parse as `rimz agents`:",
        ),
        (
            &["--", "rimz", "teams", "launch", "forge", "go"],
            "loop task `t`: the command is a `rimz` launch; declare it with --team <TEAM[#LANE]> and put the rest of its arguments after `--`",
        ),
    ];
    for (flags, expected) in cases {
        let mut argv = vec!["loop", "add", "t", "--cron", "0 * * * *"];
        // `--each-worktree` fans out on a clock already; the rest only need a trigger.
        argv.extend(flags);
        let (_, error) = loop_fail(&env, &argv);
        assert!(error.contains(expected), "{flags:?}: {error}");
    }
    assert!(!loop_config_path(&env).exists(), "nothing was written");
}

#[test]
fn loop_add_isolates_a_machine_team_from_a_failed_repo_subagent_and_refuses_a_repo_team() {
    let env = live_room();
    kinds_fixture(&env);
    for (namespace, name, fields, body) in [
        (
            "subagents",
            "kid",
            "description: Kid\nharness: claude\ntools: []",
            "",
        ),
        (
            "agents",
            "caller",
            "description: Caller\nharness: claude\ntools: []\nsubagents: [kid]",
            "",
        ),
        (
            "teams",
            "crew",
            "leader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: caller, owns: [Build]}",
            "Build.",
        ),
    ] {
        crate::common::write_definition(&env, namespace, name, fields, body);
    }
    let repo_kid =
        crate::common::write_repo_definition(&env, "subagents", "kid", "harness: claude", "");
    let repo_crew = crate::common::write_repo_definition(
        &env,
        "teams",
        "repocrew",
        "leader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build], subagents: [kid]}",
        "Build.",
    );
    loop_ok(&env, &["trust", "grant"]);
    let (_, error) = loop_fail(
        &env,
        &[
            "loop",
            "add",
            "t",
            "--cron",
            "0 * * * *",
            "--team",
            "repocrew",
        ],
    );
    assert!(
        error.starts_with(&format!(
            "error: loop task `t`: --team `repocrew`: {}: allows subagent 'kid', which failed to load\n  \
             caused by: {}: ",
            repo_crew.display(),
            repo_kid.display(),
        )) && error.contains("description"),
        "{error}"
    );
    assert!(!loop_config_path(&env).exists(), "nothing was written");
    loop_ok(
        &env,
        &["loop", "add", "h", "--cron", "0 * * * *", "--team", "crew"],
    );
    loop_ok(
        &env,
        &["loop", "add", "f", "--cron", "0 * * * *", "--team", "forge"],
    );
}

/// A machine team whose layout cell resolves in no machine table fails on its own name, in the
/// trusted project that defines the cell too: `--team` refuses it with its file's error and
/// writes nothing, also when the built-in `peer` or an executable on PATH shares its name, and a
/// healthy agent and team still add.
#[test]
fn loop_add_refuses_a_machine_team_whose_layout_cell_does_not_resolve() {
    let env = live_room();
    kinds_fixture(&env);
    let crew = crate::common::write_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Build]\nlayout: \"lead,proj\"\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Build.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "proj",
        "description: Proj\nharness: codex",
        "",
    );
    loop_ok(&env, &["trust", "grant"]);
    let (_, error) = loop_fail(
        &env,
        &["loop", "add", "t", "--cron", "0 * * * *", "--team", "crew"],
    );
    assert_eq!(
        error,
        format!(
            "error: loop task `t`: --team `crew`: {}: team `crew` layout token `proj` is not a \
             declared role or valid roleless cell\n",
            crew.display(),
        )
    );
    for name in ["peer", "sh"] {
        let file = crate::common::write_definition(
            &env,
            "teams",
            name,
            "leader: lead\nstages: [Build]\nlayout: \"lead,ghost\"\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
            "Build.",
        );
        let (_, error) = loop_fail(
            &env,
            &["loop", "add", "t", "--cron", "0 * * * *", "--team", name],
        );
        assert_eq!(
            error,
            format!(
                "error: loop task `t`: --team `{name}`: {}: team `{name}` layout token `ghost` \
                 is not a declared role or valid roleless cell\n",
                file.display(),
            )
        );
    }
    assert!(!loop_config_path(&env).exists(), "nothing was written");
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "a",
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
        ],
    );
    loop_ok(
        &env,
        &["loop", "add", "f", "--cron", "0 * * * *", "--team", "forge"],
    );
}

/// While a definition-set failure stands (here a home team named like a home subagent profile),
/// `loop add --team` refuses every team with the set's error and writes nothing, matching launches.
#[test]
fn loop_add_team_refuses_while_definition_set_has_failed() {
    let env = live_room();
    kinds_fixture(&env);
    crate::common::write_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Build.",
    );
    crate::common::write_definition(
        &env,
        "subagents",
        "crew",
        "description: Colliding child\nharness: codex\ntools: [Bash]",
        "Help.",
    );
    for team in ["crew", "forge"] {
        let (_, error) = loop_fail(
            &env,
            &["loop", "add", "t", "--cron", "0 * * * *", "--team", team],
        );
        assert_eq!(
            error,
            format!(
                "error: loop task `t`: --team `{team}`: {}: team name `crew` is reserved for an \
                 inline profile/command cell; choose another team name\n",
                env.agents_home().display(),
            )
        );
    }
    assert!(!loop_config_path(&env).exists(), "nothing was written");
}

/// A launch child stand-in behind `RIMZ_BIN`: an `agents`, `teams` or `workflow` launch writes
/// what it was started with to `seen` and exits with the code in `code`, printing `boom`;
/// every other `rimz` helper runs the real binary. Every call's argv is appended to
/// `seen.calls`.
#[cfg(unix)]
fn launch_stand_in(env: &Env) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let seen = env.home_root.join("seen");
    let code = env.home_root.join("code");
    let wrapper = env.home_root.join("rimz-launch");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\necho \"$*\" >> {seen:?}.calls\n\
             case \"$1\" in agents|teams|workflow) ;; *) exec {real:?} \"$@\";; esac\n\
             {{ echo \"argv=$*\"; echo \"cwd=$(pwd -P)\"; echo \"fire=${{RIMZ_LOOP_FIRE-}}\"; \
             echo \"channel=${{RIMZ_CHANNEL-unset}}\"; echo \"agent=${{RIMZ_AGENT_ID-unset}}\"; \
             echo \"stdin=$(cat)\"; }} > {seen:?}\nif [ \"$(cat {code:?})\" = hold ]; then echo $$ > {seen:?}.pid; exec sleep 347; fi\necho boom >&2\nexit \"$(cat {code:?})\"\n",
            real = env.rimz_bin().display().to_string(),
            seen = seen.display().to_string(),
            code = code.display().to_string(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    (wrapper, seen, code)
}

/// An agent or team fire records its launch child's exit at the fire: 0 is `launched` and
/// resets strikes, 125 a neutral budget skip, anything else an `error` strike carrying the
/// child's own error text. The child runs in the checkout with the fire's id and without the
/// room's caller identity or any stdin.
#[cfg(unix)]
#[test]
fn an_agent_or_team_fire_records_its_childs_exit_at_the_fire() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "solo",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "crew",
            "--team",
            "forge",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
    );
    let fire = |task: &str, exit: &str| {
        std::fs::write(&code, exit).unwrap();
        let before = read_loop_run_records(&env).len();
        let output = env
            .rimz()
            .env("RIMZ_BIN", &wrapper)
            .env("RIMZ_CHANNEL", "elsewhere")
            .args(["loop", "run", task])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let records = read_loop_run_records(&env);
        assert_eq!(records.len(), before + 1, "one row per fire: {records:?}");
        records.last().unwrap().clone()
    };
    for task in ["solo", "crew"] {
        let failed = fire(task, "7");
        assert_eq!(failed.result, LoopRunResult::Errored, "{failed:?}");
        assert!(
            failed
                .error
                .as_deref()
                .is_some_and(|error| error.contains("boom")),
            "{failed:?}"
        );
        assert_eq!(
            read_loop_strikes(&env).get(&machine_task_key(task)),
            Some(&1)
        );
        let skipped = fire(task, "125");
        assert_eq!(skipped.result, LoopRunResult::BudgetSkipped, "{skipped:?}");
        assert_eq!(
            read_loop_strikes(&env).get(&machine_task_key(task)),
            Some(&1)
        );
        let launched = fire(task, "0");
        assert_eq!(launched.result, LoopRunResult::Launched, "{launched:?}");
        assert_eq!(read_loop_strikes(&env).get(&machine_task_key(task)), None);

        let seen = std::fs::read_to_string(&seen).unwrap();
        let line = |key: &str| {
            seen.lines()
                .find_map(|line| line.strip_prefix(&format!("{key}=")))
                .unwrap()
                .to_owned()
        };
        let argv = if task == "solo" {
            "agents worker go"
        } else {
            "teams launch forge go"
        };
        assert_eq!(line("argv"), argv);
        assert_eq!(
            std::path::PathBuf::from(line("cwd")),
            canonical(&env.project_root)
        );
        let fire: rimz::ids::FireId = line("fire").parse().unwrap();
        assert_eq!(fire.task(), task_id(&env, task));
        assert_eq!(Some(&fire), launched.fire.as_ref());
        assert_eq!(
            line("channel"),
            "unset",
            "the room's channel is not the launch's"
        );
        assert_eq!(line("agent"), "unset");
        assert_eq!(line("stdin"), "");
    }
}

/// A workflow fire's run is the task's own and its row comes from the run's collection; a
/// hand-started run of the same workflow in the checkout makes the fire a neutral `overlapped`.
#[cfg(unix)]
#[test]
fn a_workflow_fire_publishes_the_tasks_run_and_a_hand_started_run_overlaps_it() {
    let env = live_room();
    let release = env.home_root.join("release");
    deploy_workflow(
        &env,
        "smoke",
        &format!(
            "while [ ! -e {:?} ]; do sleep 0.05; done",
            release.display().to_string()
        ),
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "wf",
            "--workflow",
            "smoke",
            "--cron",
            "0 * * * *",
        ],
    );
    let before = run_mark(&env, "wf");
    loop_ok(&env, &["loop", "run", "wf"]);
    std::fs::write(&release, "").unwrap();
    let report = wait_for_loop_report_after(&env, "wf", before);
    assert_eq!(report.result, LoopRunResult::Completed, "{report:?}");
    // The task's own runs are matched by its fire id, so the run is listed as the task's.
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "wf", "--json"])).unwrap();
    let run = report.run_id.as_deref().unwrap();
    assert!(
        shown["workflow_runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == run),
        "{shown}"
    );
    assert!(report.fire.is_some(), "{report:?}");

    std::fs::remove_file(&release).unwrap();
    let hand = env
        .rimz()
        .args(["workflow", "run", "smoke"])
        .output()
        .unwrap();
    assert!(hand.status.success(), "{hand:?}");
    let rows = read_loop_run_records(&env).len();
    loop_ok(&env, &["loop", "run", "wf"]);
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), rows + 1, "{records:?}");
    let overlapped = records.last().unwrap();
    assert_eq!(
        overlapped.result,
        LoopRunResult::Overlapped,
        "{overlapped:?}"
    );
    assert_eq!(read_loop_strikes(&env).get(&machine_task_key("wf")), None);
    std::fs::write(&release, "").unwrap();
}

/// A hand-started run through one link holds a task of another link to the same directory, and
/// the fire names it as started by hand.
#[cfg(unix)]
#[test]
fn a_workflow_fire_sees_a_hand_started_run_through_another_link() {
    let env = live_room();
    let release = env.home_root.join("release");
    deploy_workflow(
        &env,
        "first",
        &format!(
            "while [ ! -e {:?} ]; do sleep 0.05; done",
            release.display().to_string()
        ),
    );
    let workflows = env.rimz_home().join("workflows");
    std::os::unix::fs::symlink(workflows.join("first"), workflows.join("second")).unwrap();
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "wf",
            "--workflow",
            "second",
            "--cron",
            "0 * * * *",
        ],
    );
    let hand = env
        .rimz()
        .args(["workflow", "run", "first"])
        .output()
        .unwrap();
    assert!(hand.status.success(), "{hand:?}");
    let rows = read_loop_run_records(&env).len();
    loop_ok(&env, &["loop", "run", "wf"]);
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), rows + 1, "{records:?}");
    let overlapped = records.last().unwrap();
    assert_eq!(
        overlapped.result,
        LoopRunResult::Overlapped,
        "{overlapped:?}"
    );
    let detail = format!("{overlapped:?}");
    assert!(
        detail.contains("of `first` was started by hand — skipped"),
        "{detail}"
    );
    std::fs::write(&release, "").unwrap();
}

/// A fire typed in a pane of another room launches into the task's room: the launch child
/// drops the firing shell's room pin, so it resolves the room from the fire's checkout, as a
/// fire from the timer, which carries no pin, does.
#[cfg(unix)]
#[test]
fn a_fire_from_a_shell_pinned_to_another_room_launches_in_the_tasks_room() {
    let env = live_room();
    let release = env.home_root.join("release");
    deploy_workflow(
        &env,
        "smoke",
        &format!(
            "while [ ! -e {:?} ]; do sleep 0.05; done",
            release.display().to_string()
        ),
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "wf",
            "--workflow",
            "smoke",
            "--cron",
            "0 * * * *",
        ],
    );
    let other = env.home_root.join("other");
    env.record(&other);
    let other = canonical(&other);
    let before = run_mark(&env, "wf");
    let output = env
        .rimz()
        .env("RIMZ_PROJECT_ROOT", &other)
        .env(
            "RIMZ_WORKSPACE_ID",
            WorkspaceId::from_project_root(&other).as_str(),
        )
        .args(["loop", "fire", "wf"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let live_runs = |root: &Path| {
        rimz::store::workflow_run::list(&env.state_path_for(root))
            .unwrap()
            .iter()
            .filter(|run| run.ended.is_none())
            .count()
    };
    // The fire returns once its launch child exits, so the held run is published by now.
    let (tasks, pinned) = (live_runs(&env.project_root), live_runs(&other));
    std::fs::write(&release, "").unwrap();
    assert_eq!(
        (tasks, pinned),
        (1, 0),
        "live runs in the task's room and the pinned one: {output:?}"
    );
    let report = wait_for_loop_report_after(&env, "wf", before);
    assert_eq!(report.result, LoopRunResult::Completed, "{report:?}");
}

/// A target written by hand that no longer resolves fails at the fire's launch: an `error`
/// strike carrying the launch's own error text.
#[test]
fn an_unknown_target_written_by_hand_strikes_with_the_launchs_error() {
    let env = live_room();
    write_loop_config(
        &env,
        &format!(
            "[tasks.ghost]\nroot = {:?}\ncron = '0 * * * *'\nkind = 'workflow'\ntarget = 'nowhere'\nargs = []\n",
            env.project_root
        ),
    );
    let before = read_loop_run_records(&env).len();
    loop_ok(&env, &["loop", "run", "ghost"]);
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), before + 1, "{records:?}");
    let row = records.last().unwrap();
    assert_eq!(row.result, LoopRunResult::Errored, "{row:?}");
    assert!(
        row.error
            .as_deref()
            .is_some_and(|error| error.contains("nowhere")),
        "{row:?}"
    );
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("ghost")),
        Some(&1)
    );
}

/// A stored loop row from before `--harness` that still carries `--agent=...` in its tail fails
/// cleanly at fire time with the migration hint and records a strike.
#[test]
fn a_stored_loop_row_with_retired_agent_flag_strikes_with_the_migration_hint() {
    let env = live_room();
    kinds_fixture(&env);
    write_loop_config(
        &env,
        &format!(
            "[tasks.legacy-agent]\nroot = {:?}\ncron = '0 * * * *'\nkind = 'agent'\ntarget = 'worker'\nargs = ['--agent=codex', '--prompt=go']\n",
            env.project_root
        ),
    );
    let before = read_loop_run_records(&env).len();
    loop_ok(&env, &["loop", "run", "legacy-agent"]);
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), before + 1, "{records:?}");
    let row = records.last().unwrap();
    assert_eq!(row.result, LoopRunResult::Errored, "{row:?}");
    let err = row.error.as_deref().unwrap_or("");
    assert!(
        err.contains("--harness") && err.contains("--model"),
        "stored retired --agent row must strike with migration hint: {row:?}"
    );
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("legacy-agent")),
        Some(&1)
    );
}

/// `loop add --agent <SPEC>` keeps its task-kind selector, refuses retired `--agent` inside the
/// launch tail, and accepts `--harness` / `--model` / `--effort` in the tail.
#[test]
fn loop_add_keeps_agent_selector_while_refusing_retired_agent_in_tail() {
    let env = live_room();
    kinds_fixture(&env);
    let bad = env
        .rimz()
        .args([
            "loop",
            "add",
            "bad",
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
            "--",
            "--agent",
            "codex",
            "go",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "{bad:?}");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("--harness") && stderr.contains("--model"),
        "tail --agent must refuse with migration hint: {stderr}"
    );

    // Fresh tail with `--harness` alone refuses at booking in CLI flag terms, whereas a resume
    // tail (`--continue --harness`) stays exempt and books cleanly.
    let harness_alone = env
        .rimz()
        .args([
            "loop",
            "add",
            "fresh-harness-only",
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
            "--",
            "--harness",
            "pi",
            "go",
        ])
        .output()
        .unwrap();
    assert!(!harness_alone.status.success(), "{harness_alone:?}");
    let stderr = String::from_utf8_lossy(&harness_alone.stderr);
    assert!(
        stderr.contains("`--harness` alone does not change the model")
            && stderr.contains("--model")
            && stderr.contains("--tier"),
        "fresh loop tail --harness alone must refuse in CLI flag terms: {stderr}"
    );

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "resume-harness",
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
            "--",
            "--continue",
            "--harness",
            "claude",
            "go",
        ],
    );

    // Resume tails (`--continue`, `--resume`) still refuse an explicit incompatible
    // `--harness` + `--model` pair at booking in CLI flag terms, while a compatible pair books.
    for (name, tail) in [
        (
            "resume-incompat-continue",
            &["--continue", "--harness", "codex", "--model", "opus", "go"][..],
        ),
        (
            "resume-incompat-id",
            &["--resume=sess-1", "--harness", "codex", "--model", "opus"][..],
        ),
    ] {
        let mut args = vec![
            "loop",
            "add",
            name,
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
            "--",
        ];
        args.extend_from_slice(tail);
        let incompat = env.rimz().args(&args).output().unwrap();
        assert!(!incompat.status.success(), "{name}: {incompat:?}");
        let stderr = String::from_utf8_lossy(&incompat.stderr);
        assert!(
            stderr.contains("`opus` is a Claude model, and harness `codex` cannot run it")
                && stderr.contains("pass a Codex `--model` or `--tier`, or drop `--harness`"),
            "{name}: resume tail incompatible pair must refuse at booking: {stderr}"
        );
    }

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "resume-compat",
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
            "--",
            "--continue",
            "--harness",
            "codex",
            "--model",
            "astra",
            "go",
        ],
    );

    // Fresh loop tails pinning a no-model harness (`droid`) refuse at booking in CLI flag terms,
    // alone or with `--model`, while a same-kind `--continue --harness droid` resume tail books.
    for (name, tail) in [
        ("fresh-droid-alone", &["--harness", "droid", "go"][..]),
        (
            "fresh-droid-model",
            &["--harness", "droid", "--model", "opus", "go"][..],
        ),
    ] {
        let mut args = vec![
            "loop",
            "add",
            name,
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
            "--",
        ];
        args.extend_from_slice(tail);
        let refused = env.rimz().args(&args).output().unwrap();
        assert!(!refused.status.success(), "{name}: {refused:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains(
                "Harness `droid` takes no model, so `--harness` cannot pin it; launch `droid` by name instead."
            ),
            "{name}: fresh loop tail pinning droid must refuse in CLI flag terms: {stderr}"
        );
    }
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "resume-droid",
            "--cron",
            "0 * * * *",
            "--agent",
            "droid",
            "--",
            "--continue",
            "--harness",
            "droid",
            "go",
        ],
    );

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "good",
            "--cron",
            "0 * * * *",
            "--agent",
            "worker",
            "--",
            "--harness",
            "pi",
            "--model",
            "opus",
            "--effort",
            "high",
            "go",
        ],
    );
    let rows = stored_rows(&env);
    let good = rows["good"].as_table().unwrap();
    assert_eq!(good["kind"].as_str(), Some("agent"));
    assert_eq!(good["target"].as_str(), Some("worker"));
    assert_eq!(
        good["args"],
        toml::Value::try_from([
            "--harness",
            "pi",
            "--model",
            "opus",
            "--effort",
            "high",
            "go",
        ])
        .unwrap()
    );
}

/// A launch child that is still running is listed by `loop show` as a launch process and
/// stopped by `loop stop`; the stopped fire is recorded once, neutral.
#[cfg(unix)]
#[test]
fn loop_show_lists_a_running_launch_child_and_loop_stop_ends_it() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "solo",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
    );
    std::fs::write(&code, "hold").unwrap();
    let before = read_loop_run_records(&env).len();
    // The fire waits on its launch child, so it runs beside the test.
    let mut fire = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "fire", "solo"])
        .spawn()
        .unwrap();
    let pid = marked_launch_child(&env, "solo", &seen);
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "solo", "--json"])).unwrap();
    let launches = shown["launches"].as_array().unwrap();
    assert_eq!(launches.len(), 1, "{shown}");
    assert_eq!(launches[0]["what"], "launch process", "{shown}");
    assert_eq!(launches[0]["address"], pid.to_string(), "{shown}");
    assert_eq!(launches[0]["state"], "running", "{shown}");

    let stopped = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "stop", "solo"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{stopped:?}");
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while rimz::proc::process_liveness(pid, None) == rimz::proc::ProcessLiveness::Live {
        assert!(
            Instant::now() < deadline,
            "the launch child outlived the stop"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    // The stop's ladder ends the waiting runner itself.
    fire.wait().unwrap();
    // Let any settle pass that could double-record run first.
    loop_ok(&env, &["loop", "settle"]);
    let records = read_loop_run_records(&env);
    assert_eq!(
        records.len(),
        before + 1,
        "one row for the fire: {records:?}"
    );
    assert_eq!(
        records.last().unwrap().result,
        LoopRunResult::Canceled,
        "{records:?}"
    );
    assert_eq!(read_loop_strikes(&env).get(&machine_task_key("solo")), None);
}

/// An agent task's fire launches the agent through `rimz agents` in an unfocused tab, stamped
/// with the fire, and records `launched` once placement returns.
#[cfg(unix)]
#[test]
fn an_agent_fire_launches_unfocused_and_stamped_and_records_launched() {
    use crate::common::CommandTimeoutExt;

    let env = live_room();
    assert!(init_git_repo(&env.project_root));
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    let agent_bin = crate::common::write_failing_agent_shim(&env, "codex", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "solo",
            "--agent",
            "codex",
            "--cron",
            "0 * * * *",
            "--",
            "repair",
        ],
    );
    let trace = env.home_root.join("fire-launch.log");
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let before = read_loop_run_records(&env).len();
    let fired = env
        .rimz()
        .args(["--mux", "zellij", "loop", "run", "solo"])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
        .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        // The launch child picks its multiplexer from its environment, as any `rimz`
        // does; `--mux` reaches the `loop run` alone.
        .env("ZELLIJ", "0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    assert!(
        fired.status.success(),
        "{}",
        String::from_utf8_lossy(&fired.stderr)
    );
    let request = super::row_tests::launched_pane_request(&env, "solo", &trace, "codex");
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), before + 1, "{records:?}");
    let row = records.last().unwrap();
    assert_eq!(row.result, LoopRunResult::Launched, "{row:?}");
    let fire = row.fire.clone().expect("the row names its fire");
    assert_eq!(request.identity.params.loop_fire.as_ref(), Some(&fire));
    assert_eq!(request.identity.params.loop_task.as_deref(), Some("solo"));
    // The receipt and the fire's logs block name the agent it launched.
    let launched = row.target.as_deref().unwrap_or_default();
    assert!(launched.starts_with('@'), "{row:?}");
    let receipt = String::from_utf8_lossy(&fired.stdout);
    assert!(
        receipt.contains(&format!("launched {launched}")),
        "{receipt}"
    );
    let logs = loop_ok(&env, &["loop", "logs", "solo"]);
    assert!(logs.contains(&format!("launched: {launched}")), "{logs}");

    let trace = std::fs::read_to_string(&trace).unwrap();
    let opened = trace
        .lines()
        .find(|line| line.split('\t').any(|arg| arg == "new-tab"))
        .unwrap_or_else(|| panic!("no tab opened: {trace}"));
    assert!(
        opened.split('\t').any(|arg| arg == "--no-focus"),
        "a fire's tab keeps the user's focus: {trace}"
    );
    assert!(
        !trace
            .split_whitespace()
            .any(|arg| matches!(arg, "go-to-tab" | "focus-pane-id" | "move-focus")),
        "{trace}"
    );
}

/// A workflow script booking an agent launch with explicit `harness`, `model`, and `effort`
/// (each differing from the profile's defaults) keeps all three from `WorkflowRoom::book` /
/// `book_for_run` through `rimz loop run` into the fired child's `LaunchRecord` and argv.
#[cfg(unix)]
#[test]
fn script_booked_agent_launch_keeps_harness_model_and_effort_to_fire() {
    use crate::common::CommandTimeoutExt;
    use rimz::harness::launch::ExecAction;

    let env = live_room();
    assert!(init_git_repo(&env.project_root));
    env.install_agent_hooks("pi");
    let agent_bin = crate::common::write_failing_agent_shim(&env, "pi", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);

    // Without overrides, `worker` launches on claude / opus / low; the script books
    // pi / sonnet / high so kind, harness pin, model, and effort all differ from the profile
    // (and `sonnet` alone would route to claude, proving the `--harness=pi` pin survived).
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\nmodel: opus\neffort: low\ntools: []",
        "Work.",
    );
    let wf_dir = env.rimz_home().join("workflows/book-pinned");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("workflow.js"),
        "export const meta = { name: 'book-pinned', description: 'books a pinned agent' }\n\
         export default async function () {\n\
           const booked = (await schedule({\n\
             name: 'pinned-worker',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             tool: 'agent',\n\
             arguments: {\n\
               profile: 'worker',\n\
               prompt: 'run check',\n\
               harness: 'pi',\n\
               model: 'sonnet',\n\
               effort: 'high',\n\
             },\n\
           })).id\n\
           return { booked }\n\
         }\n",
    )
    .unwrap();

    let started = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "book-pinned"])
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "{}{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    let run_id = String::from_utf8_lossy(&started.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| {
            panic!(
                "workflow run receipt must name run id: {}",
                String::from_utf8_lossy(&started.stdout)
            )
        })
        .to_owned();
    let waited = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "wait", &run_id, "--timeout", "60s"])
        .output()
        .unwrap();
    assert!(
        waited.status.success(),
        "{}{}",
        String::from_utf8_lossy(&waited.stdout),
        String::from_utf8_lossy(&waited.stderr)
    );
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &run_id);

    let shown: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "show", &run_id, "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        shown["record"]["ended"]["ending"],
        json!({ "state": "done", "result": { "booked": "schedule:pinned-worker" } }),
        "{shown:#}"
    );

    let rows = stored_rows(&env);
    let booked_args: Vec<&str> = rows["pinned-worker"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(
        booked_args.contains(&"--harness=pi")
            && booked_args.contains(&"--model=sonnet")
            && booked_args.contains(&"--effort=high")
            && !booked_args.iter().any(|arg| arg.starts_with("--agent")),
        "unexpected stored booking tail: {booked_args:?}"
    );

    let trace = env.home_root.join("fire-pinned.log");
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let before = read_loop_run_records(&env).len();
    let fired = env
        .rimz()
        .args(["--mux", "zellij", "loop", "run", "pinned-worker"])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
        .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("ZELLIJ", "0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    assert!(
        fired.status.success(),
        "{}{}",
        String::from_utf8_lossy(&fired.stdout),
        String::from_utf8_lossy(&fired.stderr)
    );

    let request = super::row_tests::launched_pane_request(&env, "pinned-worker", &trace, "pi");
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), before + 1, "{records:?}");
    let row = records.last().unwrap();
    assert_eq!(row.result, LoopRunResult::Launched, "{row:?}");
    let fire = row.fire.clone().expect("the row names its fire");
    assert_eq!(request.kind.as_str(), "pi", "{request:?}");
    assert_eq!(request.identity.params.loop_fire.as_ref(), Some(&fire));
    assert_eq!(
        request.identity.params.loop_task.as_deref(),
        Some("pinned-worker")
    );
    assert_eq!(request.identity.params.profile.as_deref(), Some("worker"));
    assert_eq!(request.identity.params.model.as_deref(), Some("sonnet"));
    assert_eq!(request.identity.params.effort.as_deref(), Some("high"));

    let record = request
        .identity
        .params
        .record
        .as_deref()
        .expect("fired child must carry a LaunchRecord");
    assert_eq!(
        (
            record.harness.as_deref(),
            record.model.as_deref(),
            record.effort.as_deref(),
            record.agent.as_deref(),
        ),
        (Some("pi"), Some("sonnet"), Some("high"), None),
        "{record:?}"
    );
    let ExecAction::Launch { prompt, extra_args } = &request.action else {
        panic!("expected Launch action: {:?}", request.action);
    };
    assert_eq!(prompt.as_deref(), Some("run check"));
    assert!(
        extra_args
            .windows(2)
            .any(|pair| pair == ["--model", "sonnet"])
            && extra_args
                .windows(2)
                .any(|pair| pair == ["--thinking", "high"]),
        "fired launch argv must carry rendered model and effort: {extra_args:?}"
    );
}

#[cfg(unix)]
#[test]
fn home_workflow_booking_fires_home_profile_over_granted_repo_namesake() {
    use crate::common::CommandTimeoutExt;
    use rimz::harness::launch::ExecAction;

    let env = live_room();
    assert!(init_git_repo(&env.project_root));
    env.install_agent_hooks("claude");
    env.install_agent_hooks("pi");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::write_failing_agent_shim(&env, "claude", 1);
    let agent_bin = crate::common::write_failing_agent_shim(&env, "pi", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);

    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Home worker\nharness: claude\nmodel: opus\neffort: low\ntools: []",
        "Home work.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "worker",
        "description: Repo worker\nharness: pi\nmodel: sonnet\neffort: high\ntools: []",
        "Repo work.",
    );
    loop_ok(&env, &["trust", "grant"]);

    let wf_dir = env.rimz_home().join("workflows/book-home-worker");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("workflow.js"),
        "export const meta = { name: 'book-home-worker', description: 'books a home worker' }\n\
         export default async function () {\n\
           const booked = (await schedule({\n\
             name: 'home-worker',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             tool: 'agent',\n\
             arguments: {\n\
               profile: 'worker',\n\
               prompt: 'run check',\n\
             },\n\
           })).id\n\
           return { booked }\n\
         }\n",
    )
    .unwrap();

    let started = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "book-home-worker"])
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "{}{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    let run_id = String::from_utf8_lossy(&started.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| {
            panic!(
                "workflow run receipt must name run id: {}",
                String::from_utf8_lossy(&started.stdout)
            )
        })
        .to_owned();
    let waited = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "wait", &run_id, "--timeout", "60s"])
        .output()
        .unwrap();
    assert!(
        waited.status.success(),
        "{}{}",
        String::from_utf8_lossy(&waited.stdout),
        String::from_utf8_lossy(&waited.stderr)
    );
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &run_id);

    let shown: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "show", &run_id, "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        shown["record"]["ended"]["ending"],
        json!({ "state": "done", "result": { "booked": "schedule:home-worker" } }),
        "{shown:#}"
    );

    let trace = env.home_root.join("fire-home-worker.log");
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let before = read_loop_run_records(&env).len();
    let fired = env
        .rimz()
        .args(["--mux", "zellij", "loop", "run", "home-worker"])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
        .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("ZELLIJ", "0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    assert!(
        fired.status.success(),
        "{}{}",
        String::from_utf8_lossy(&fired.stdout),
        String::from_utf8_lossy(&fired.stderr)
    );

    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), before + 1, "{records:?}");
    let row = records.last().unwrap();
    assert_eq!(row.result, LoopRunResult::Launched, "{row:?}");
    let fire = row.fire.clone().expect("the row names its fire");

    let request = super::row_tests::launched_pane_request_decoded(&env, "home-worker", &trace);
    assert_eq!(request.identity.params.loop_fire.as_ref(), Some(&fire));
    assert_eq!(
        request.identity.params.loop_task.as_deref(),
        Some("home-worker")
    );
    assert_eq!(
        (
            request.kind.as_str(),
            request.identity.params.profile.as_deref(),
            request.identity.params.model.as_deref(),
            request.identity.params.effort.as_deref(),
        ),
        ("claude", Some("worker"), Some("opus"), Some("low")),
        "home workflow booking must fire home profile instead of granted repo namesake: {request:?}"
    );
    let record = request
        .identity
        .params
        .record
        .as_deref()
        .expect("fired child must carry a LaunchRecord");
    assert_eq!(
        (
            record.harness.as_deref(),
            record.model.as_deref(),
            record.effort.as_deref(),
        ),
        (None, Some("opus"), Some("low")),
        "{record:?}"
    );
    let ExecAction::Launch { prompt, .. } = &request.action else {
        panic!("expected Launch action: {:?}", request.action);
    };
    assert_eq!(prompt.as_deref(), Some("run check"));
}

#[cfg(unix)]
#[test]
fn home_workflow_booking_fires_home_profile_for_stay_false_and_timed_agent_over_repo_namesake() {
    use crate::common::CommandTimeoutExt;

    let env = live_room();
    assert!(init_git_repo(&env.project_root));
    env.install_agent_hooks("claude");
    env.install_agent_hooks("pi");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::write_failing_agent_shim(&env, "claude", 1);
    let agent_bin = crate::common::write_failing_agent_shim(&env, "pi", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);

    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Home worker\nharness: claude\nmodel: opus\neffort: low\ntools: []",
        "Home work.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "worker",
        "description: Repo worker\nharness: pi\nmodel: sonnet\neffort: high\ntools: []",
        "Repo work.",
    );
    loop_ok(&env, &["trust", "grant"]);

    let wf_dir = env.rimz_home().join("workflows/book-home-supervised");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("workflow.js"),
        "export const meta = { name: 'book-home-supervised', description: 'books supervised agents' }\n\
         export default async function () {\n\
           await schedule({\n\
             name: 'home-stay-false',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             tool: 'agent',\n\
             arguments: { profile: 'worker', prompt: 'run stay false', stay: false },\n\
           })\n\
           await schedule({\n\
             name: 'home-timed',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             tool: 'agent',\n\
             arguments: { profile: 'worker', prompt: 'run timed', timeout: '20m' },\n\
           })\n\
           return 'booked'\n\
         }\n",
    )
    .unwrap();

    let started = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "book-home-supervised"])
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "{}{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    let run_id = String::from_utf8_lossy(&started.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap()
        .to_owned();
    let waited = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "wait", &run_id, "--timeout", "60s"])
        .output()
        .unwrap();
    assert!(
        waited.status.success(),
        "{}{}",
        String::from_utf8_lossy(&waited.stdout),
        String::from_utf8_lossy(&waited.stderr)
    );
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &run_id);

    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );

    for task in ["home-stay-false", "home-timed"] {
        let trace = env.home_root.join(format!("fire-{task}.log"));
        let fired = env
            .rimz()
            .args(["--mux", "zellij", "loop", "run", task])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("ZELLIJ", "0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        assert!(
            fired.status.success(),
            "{task}: {}{}",
            String::from_utf8_lossy(&fired.stdout),
            String::from_utf8_lossy(&fired.stderr)
        );
        let request = super::row_tests::launched_pane_request_decoded(&env, task, &trace);
        assert_eq!(
            (
                request.kind.as_str(),
                request.identity.params.profile.as_deref(),
                request.identity.params.model.as_deref(),
                request.identity.params.effort.as_deref(),
            ),
            ("claude", Some("worker"), Some("opus"), Some("low")),
            "{task}: {request:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn home_workflow_booking_fires_home_team_over_granted_repo_namesake() {
    use crate::common::CommandTimeoutExt;

    let env = live_room();
    assert!(init_git_repo(&env.project_root));
    env.install_agent_hooks("claude");
    env.install_agent_hooks("codex");
    crate::common::trust_claude_project(&env, &env.project_root);
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "claude_dev",
        "description: Home claude dev\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "codex_dev",
        "description: Codex dev\nharness: codex\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "pair",
        "leader: home_lead\nstages: [Build]\nroles:\n  - {role: home_lead, profile: claude_dev, owns: [Build]}\n  - {role: home_helper, profile: claude_dev}",
        "Home team.",
    );
    crate::common::write_repo_definition(
        &env,
        "teams",
        "pair",
        "leader: repo_lead\nstages: [Build]\nroles:\n  - {role: repo_lead, profile: codex_dev, owns: [Build]}\n  - {role: repo_helper, profile: codex_dev}",
        "Repo team.",
    );

    let wf_dir = env.rimz_home().join("workflows/book-home-team");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("workflow.js"),
        "export const meta = { name: 'book-home-team', description: 'books a home team' }\n\
         export default async function () {\n\
           await schedule({\n\
             name: 'home-pair-held',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             worktree: 'home-pair-held',\n\
             tool: 'team',\n\
             arguments: { team: 'pair', prompt: 'go' },\n\
           })\n\
           return await schedule({\n\
             name: 'home-pair-granted',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             worktree: 'home-pair-granted',\n\
             tool: 'team',\n\
             arguments: { team: 'pair', prompt: 'go' },\n\
           })\n\
         }\n",
    )
    .unwrap();

    let started = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "book-home-team"])
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "{}{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    let run_id = String::from_utf8_lossy(&started.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap()
        .to_owned();
    let waited = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "wait", &run_id, "--timeout", "60s"])
        .output()
        .unwrap();
    assert!(
        waited.status.success(),
        "{}{}",
        String::from_utf8_lossy(&waited.stdout),
        String::from_utf8_lossy(&waited.stderr)
    );
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &run_id);

    crate::common::write_failing_agent_shim(&env, "claude", 1);
    let agent_bin = crate::common::write_failing_agent_shim(&env, "codex", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );

    for (phase, task, grant) in [
        ("held-repo", "home-pair-held", false),
        ("granted-repo", "home-pair-granted", true),
    ] {
        if grant {
            loop_ok(&env, &["trust", "grant"]);
        }
        let trace = env.home_root.join(format!("team-fire-{phase}.log"));
        let fired = env
            .rimz()
            .args(["--mux", "zellij", "loop", "run", task])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("ZELLIJ", "0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        assert!(
            fired.status.success(),
            "{phase}: {}{}",
            String::from_utf8_lossy(&fired.stdout),
            String::from_utf8_lossy(&fired.stderr)
        );
        let row = read_loop_run_records(&env).pop().unwrap();
        assert_eq!(row.result, LoopRunResult::Launched, "{phase}: {row:?}");
        let trace_text = std::fs::read_to_string(&trace).unwrap_or_else(|err| {
            panic!(
                "{phase}: missing trace ({err}); stdout={} stderr={}",
                String::from_utf8_lossy(&fired.stdout),
                String::from_utf8_lossy(&fired.stderr)
            )
        });
        let requests: Vec<_> = trace_text
            .split("--request-file")
            .skip(1)
            .filter_map(|tail| tail.split('"').find(|part| part.ends_with(".json")))
            .map(|path| path.replace("\\\\", "\\"))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|path| {
                let payload = std::fs::read_to_string(&path).unwrap();
                let raw: serde_json::Value = serde_json::from_str(&payload).unwrap();
                let kind = raw["kind"].as_str().unwrap_or("claude");
                let worktree = raw["worktree_path"].as_str().map(std::path::Path::new);
                rimz::harness::launch::decode_exec_request(kind, worktree, &payload).unwrap()
            })
            .collect();
        assert_eq!(requests.len(), 2, "{phase}: {trace_text}");
        let mut roles: Vec<_> = requests
            .iter()
            .map(|req| req.identity.params.role.as_deref().unwrap_or_default())
            .collect();
        roles.sort_unstable();
        assert_eq!(roles, ["home_helper", "home_lead"], "{phase}: {requests:?}");
        for req in &requests {
            assert_eq!(req.kind.as_str(), "claude", "{phase}: {req:?}");
            assert!(req.machine_teams, "{phase}: {req:?}");
            assert_eq!(
                req.identity.params.automation,
                Some(rimz::agents::Automation::Loop),
                "{phase}: {req:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn home_workflow_booking_fires_and_resumes_home_workflow_while_repo_workflow_booking_stays_repo_first()
 {
    let env = live_room();
    let marker = env.home_root.join("resume-marker");

    let home_target = env.rimz_home().join("workflows/target_wf");
    std::fs::create_dir_all(&home_target).unwrap();
    std::fs::write(
        home_target.join("workflow.js"),
        format!(
            "export const meta = {{ name: 'target_wf', description: 'home target' }}\n\
             export default async function () {{\n\
               await shell({{ command: 'test -f {:?}' }})\n\
               return 'home-target'\n\
             }}\n",
            marker.display().to_string()
        ),
    )
    .unwrap();

    let repo_target = env.project_root.join(".rimz/workflows/target_wf");
    std::fs::create_dir_all(&repo_target).unwrap();
    std::fs::write(
        repo_target.join("workflow.js"),
        "export const meta = { name: 'target_wf', description: 'repo target' }\n\
         export default async function () { return 'repo-target' }\n",
    )
    .unwrap();

    let home_booker = env.rimz_home().join("workflows/home_booker");
    std::fs::create_dir_all(&home_booker).unwrap();
    std::fs::write(
        home_booker.join("workflow.js"),
        "export const meta = { name: 'home_booker', description: 'home booker' }\n\
         export default async function () {\n\
           return await schedule({\n\
             name: 'home-wf-task',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             tool: 'workflow',\n\
             arguments: { name: 'target_wf' },\n\
           })\n\
         }\n",
    )
    .unwrap();

    let repo_booker = env.project_root.join(".rimz/workflows/repo_booker");
    std::fs::create_dir_all(&repo_booker).unwrap();
    std::fs::write(
        repo_booker.join("workflow.js"),
        "export const meta = { name: 'repo_booker', description: 'repo booker' }\n\
         export default async function () {\n\
           return await schedule({\n\
             name: 'repo-wf-task',\n\
             trigger: 'cron',\n\
             value: '0 * * * *',\n\
             tool: 'workflow',\n\
             arguments: { name: 'target_wf' },\n\
           })\n\
         }\n",
    )
    .unwrap();

    loop_ok(&env, &["trust", "grant"]);

    for wf in ["home_booker", "repo_booker"] {
        let started = env
            .rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "run", wf])
            .output()
            .unwrap();
        assert!(started.status.success(), "{wf}: {started:?}");
        let run_id = String::from_utf8_lossy(&started.stdout)
            .split_whitespace()
            .find(|word| word.starts_with("wf_"))
            .unwrap()
            .to_owned();
        let waited = env
            .rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "wait", &run_id, "--timeout", "60s"])
            .output()
            .unwrap();
        assert!(waited.status.success(), "{wf}: {waited:?}");
        #[cfg(target_os = "linux")]
        crate::common::wait::wait_for_workflow_run_to_exit(&env, &run_id);
    }

    let loop_toml = std::fs::read_to_string(env.rimz_home().join("loop.toml")).unwrap();
    let parsed: rimz::config::LoopConfig = toml::from_str(&loop_toml).unwrap();
    assert_eq!(
        parsed.tasks.0["home-wf-task"].booked_tier,
        Some(rimz::agents::WorkflowTier::Machine)
    );
    assert_eq!(parsed.tasks.0["repo-wf-task"].booked_tier, None);

    let before_home = run_mark(&env, "home-wf-task");
    loop_ok(&env, &["loop", "run", "home-wf-task"]);
    let home_report = wait_for_loop_report_after(&env, "home-wf-task", before_home);
    assert_eq!(home_report.result, LoopRunResult::Failed, "{home_report:?}");
    let home_run_id = home_report.run_id.as_deref().unwrap();
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, home_run_id);

    let state = env.state_path_for(&env.project_root);
    let read_tier = |run_id: &str| -> Option<rimz::agents::WorkflowTier> {
        let id: rimz::ids::WorkflowRunId = run_id.parse().unwrap();
        let paths = state.workflow_run(&id);
        let record: rimz::store::workflow_run::Record =
            serde_json::from_slice(&std::fs::read(&paths.record).unwrap()).unwrap();
        let sealed: rimz::store::workflow_run::Sealed = serde_json::from_slice(
            &std::fs::read(
                paths
                    .home
                    .join("files")
                    .join(record.files.to_string())
                    .join("root")
                    .join("read.json"),
            )
            .unwrap(),
        )
        .unwrap();
        sealed.tier
    };
    assert_eq!(
        read_tier(home_run_id),
        Some(rimz::agents::WorkflowTier::Machine)
    );

    std::fs::write(&marker, "ok").unwrap();
    let resumed = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "resume", home_run_id])
        .output()
        .unwrap();
    assert!(
        resumed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&resumed.stdout),
        String::from_utf8_lossy(&resumed.stderr)
    );
    let waited = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "wait", home_run_id, "--timeout", "60s"])
        .output()
        .unwrap();
    assert!(waited.status.success(), "{waited:?}");
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, home_run_id);

    let shown: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "show", home_run_id, "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        shown["record"]["ended"]["ending"],
        json!({ "state": "done", "result": "home-target" }),
        "{shown:#}"
    );
    assert_eq!(
        read_tier(home_run_id),
        Some(rimz::agents::WorkflowTier::Machine)
    );

    let before_repo = run_mark(&env, "repo-wf-task");
    loop_ok(&env, &["loop", "run", "repo-wf-task"]);
    let repo_report = wait_for_loop_report_after(&env, "repo-wf-task", before_repo);
    assert_eq!(
        repo_report.result,
        LoopRunResult::Completed,
        "{repo_report:?}"
    );
    let repo_run_id = repo_report.run_id.as_deref().unwrap();
    let repo_shown: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "show", repo_run_id, "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        repo_shown["record"]["ended"]["ending"],
        json!({ "state": "done", "result": "repo-target" }),
        "{repo_shown:#}"
    );
    assert_eq!(
        read_tier(repo_run_id),
        Some(rimz::agents::WorkflowTier::Repo)
    );
}

/// An agent fire with `-p` returns once its supervised run is published and is recorded as any
/// agent fire is: one `launched` row without a run id, written then. The run's own end, a
/// failure included, changes neither the row nor the task's strikes.
#[cfg(unix)]
#[test]
fn an_agent_print_fire_returns_at_its_run_and_records_its_launch_alone() {
    let env = live_room();
    assert!(init_git_repo(&env.project_root));
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    let agent_bin = crate::common::write_failing_agent_shim(&env, "codex", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        Vec::new(),
    );
    let pane_fixture = env.project_root.join("panes.json");
    std::fs::write(&pane_fixture, "[]").unwrap();
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "print",
            "--agent",
            "codex",
            "--cron",
            "0 * * * *",
            "--",
            "-p",
            "fix it",
        ],
    );
    let before = read_loop_run_records(&env).len();
    let fired = env
        .rimz()
        .args(["loop", "fire", "print"])
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join("spawn.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("ZELLIJ", "0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .output()
        .unwrap();
    assert!(fired.status.success(), "{fired:?}");
    let paths = env.state_path_for(&env.project_root);
    let runs = rimz::harness::run::list(&paths).unwrap();
    assert_eq!(
        runs.len(),
        1,
        "the fire returned at its published run: {runs:?}"
    );
    let run = &runs[0];
    assert!(!run.status.is_terminal(), "{run:?}");
    let fire = run.loop_fire.clone().expect("the run carries the fire");
    assert_eq!(fire.task(), task_id(&env, "print"));
    let launched = read_loop_run_records(&env);
    assert_eq!(
        launched.len(),
        before + 1,
        "one row at the fire: {launched:?}"
    );
    let row = launched.last().unwrap().clone();
    assert_eq!(row.result, LoopRunResult::Launched, "{row:?}");
    assert_eq!(row.run_id, None, "the row names no run: {row:?}");
    assert_eq!(row.fire.as_ref(), Some(&fire), "{row:?}");

    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "print", "--json"])).unwrap();
    let child: u32 = shown["launches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|launch| launch["what"] == "launch process")
        .and_then(|launch| launch["address"].as_str())
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("the waiting launch child is listed: {shown}"));
    rimz::harness::run::fail_if_nonterminal(&paths, &env.runtime_paths(), &run.run_id, "boom")
        .unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .ok();
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while rimz::proc::process_liveness(child, None) == rimz::proc::ProcessLiveness::Live {
        assert!(
            Instant::now() < deadline,
            "the launch child outlived SIGKILL"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    loop_ok(&env, &["loop", "settle"]);
    loop_ok(&env, &["loop", "settle"]);
    let records = read_loop_run_records(&env);
    assert_eq!(
        records.len(),
        before + 1,
        "the run's end adds no row: {records:?}"
    );
    assert_eq!(records.last(), Some(&row), "{records:?}");
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("print")),
        None,
        "a failed run strikes nothing"
    );
}

/// A team fire launches every member stamped with its fire, records `launched` at the fire,
/// and writes no supervised run.
#[cfg(unix)]
#[test]
fn a_team_fire_stamps_every_member_and_writes_no_supervised_run() {
    let env = live_room();
    assert!(init_git_repo(&env.project_root));
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "codex",
        "description: Codex base",
        "Follow instructions.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "coderx",
        "description: Coder\nharness: codex\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "pair",
        "leader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: coderx, owns: [Build]}\n  - {role: reviewer, profile: coderx}",
        "Complete the work.",
    );
    let agent_bin = crate::common::write_failing_agent_shim(&env, "codex", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "crew",
            "--team",
            "pair",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
    );
    let trace = env.home_root.join("team-fire.log");
    let before = read_loop_run_records(&env).len();
    let fired = env
        .rimz()
        .args(["loop", "fire", "crew"])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
        .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("ZELLIJ", "0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .output()
        .unwrap();
    assert!(fired.status.success(), "{fired:?}");
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), before + 1, "{records:?}");
    let row = records.last().unwrap();
    assert_eq!(row.result, LoopRunResult::Launched, "{row:?}");
    let fire = row.fire.clone().expect("the row names its fire");

    let trace = std::fs::read_to_string(&trace).unwrap();
    let requests: Vec<_> = trace
        .split("--request-file")
        .skip(1)
        .filter_map(|tail| tail.split('"').find(|part| part.ends_with(".json")))
        .map(|path| path.replace("\\\\", "\\"))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|path| {
            let payload = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("{path}: {err}\n{trace}"));
            rimz::harness::launch::decode_exec_request("codex", None, &payload).unwrap()
        })
        .collect();
    assert_eq!(requests.len(), 2, "one request per member: {trace}");
    for request in &requests {
        assert_eq!(request.identity.params.loop_fire.as_ref(), Some(&fire));
    }
    // The receipt and the fire's logs block name both members it launched.
    let launched = row.target.as_deref().unwrap_or_default();
    assert_eq!(launched.matches('@').count(), 2, "{row:?}");
    let receipt = String::from_utf8_lossy(&fired.stdout);
    assert!(
        receipt.contains(&format!("launched {launched}")),
        "{receipt}"
    );
    let logs = loop_ok(&env, &["loop", "logs", "crew"]);
    assert!(logs.contains(&format!("launched: {launched}")), "{logs}");
    let paths = env.state_path_for(&env.project_root);
    assert!(rimz::harness::run::list(&paths).unwrap().is_empty());
}

/// A fire whose `loop run` died mid-launch, and whose launch child is gone too, is settled by
/// the pass: with nothing stamped by the fire it is one `error` row, and a strike-out sends the
/// same notice a run report's does.
#[cfg(unix)]
#[test]
fn a_dead_fire_with_nothing_stamped_settles_as_an_error() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    let notify_log = env.project_root.join("loop-disabled-notify.log");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[notifications]\ncommand = '''printf '%s|%s\\n' \"$RIMZ_NOTIFY_KIND\" \"$RIMZ_NOTIFY_TITLE\" >> '{}' '''\n",
            notify_log.display()
        ),
    )
    .unwrap();
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "solo",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--max-strikes",
            "1",
            "--",
            "go",
        ],
    );
    std::fs::write(&code, "hold").unwrap();
    let before = read_loop_run_records(&env).len();
    let mut runner = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "run", "solo"])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    let child = marked_launch_child(&env, "solo", &seen);
    runner.kill().unwrap();
    runner.wait().unwrap();
    loop_ok(&env, &["loop", "settle"]);
    assert_eq!(
        read_loop_run_records(&env).len(),
        before,
        "a live launch child keeps the fire open"
    );
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    while rimz::proc::process_liveness(child, None) == rimz::proc::ProcessLiveness::Live {
        assert!(
            Instant::now() < deadline,
            "the launch child outlived SIGKILL"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    loop_ok(&env, &["loop", "settle"]);
    loop_ok(&env, &["loop", "settle"]);
    let records = read_loop_run_records(&env);
    assert_eq!(
        records.len(),
        before + 1,
        "one row for the fire: {records:?}"
    );
    assert_eq!(
        records.last().unwrap().result,
        LoopRunResult::Errored,
        "{records:?}"
    );
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("solo")),
        Some(&1)
    );
    // The handler is spawned detached, so its write trails the settle pass.
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    loop {
        let text = std::fs::read_to_string(&notify_log).unwrap_or_default();
        if text.contains("loop_disabled|RimZ: loop solo disabled") {
            assert_eq!(text.lines().count(), 1, "{text}");
            break;
        }
        assert!(Instant::now() < deadline, "notification missing: {text}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn the_tick_settles_a_dead_fire_in_a_room_nothing_else_names() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "gone",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
    );
    std::fs::write(&code, "hold").unwrap();
    let before = read_loop_run_records(&env).len();
    let mut runner = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "run", "gone"])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    let child = marked_launch_child(&env, "gone", &seen);
    runner.kill().unwrap();
    runner.wait().unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    while rimz::proc::process_liveness(child, None) == rimz::proc::ProcessLiveness::Live {
        assert!(
            Instant::now() < deadline,
            "the launch child outlived SIGKILL"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    // The row is deleted by hand and no sidebar runs: only the open mark names the room.
    std::fs::write(env.rimz_home().join("loop.toml"), "").unwrap();
    std::fs::remove_file(env.runtime_paths().heartbeat_dir.join("sidebar.kinds.json")).unwrap();
    loop_ok(&env, &["loop", "tick"]);
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while read_loop_run_records(&env).len() == before {
        assert!(
            Instant::now() < deadline,
            "the tick never settled the dead fire"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let records = read_loop_run_records(&env);
    assert_eq!(
        records.last().unwrap().result,
        LoopRunResult::Errored,
        "{records:?}"
    );
}

/// Seeds a room agent stamped with `fire`, alive by its durable rows until `end_agent` ends it.
/// Its session id is bound, not a `launch_` reservation: a stop cancels a never-bound
/// reservation, but with no pane and no owner it can confirm nothing here and writes nothing.
fn seed_stamped_agent(env: &Env, name: &str, fire: &rimz::ids::FireId) {
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(format!("session_{name}")),
                launch_id: Some(AgentSessionId::from(format!("launch_{name}"))),
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    loop_fire: Some(fire.clone()),
                    ..Default::default()
                },
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
}

fn end_agent(env: &Env, name: &str) {
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "rimz.agent-ended",
            &rimz::agents::AgentLifecycleObservation::new(
                Some(format!("session_{name}").into()),
                rimz::agents::LifecycleSignal::Ended,
            ),
        ))
        .unwrap();
}

/// An idle agent a fire launched holds a `skip` task: the next fire is `overlapped` and
/// launches nothing. Under `replace` the next fire waits, and its launch starts only once the
/// old agent has ended.
#[cfg(unix)]
#[test]
fn a_launched_agent_holds_skip_and_replace_launches_only_after_it_ends() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    std::fs::write(&code, "0").unwrap();
    for (task, overlap) in [("held", "skip"), ("swap", "replace")] {
        loop_ok(
            &env,
            &[
                "loop",
                "add",
                task,
                "--agent",
                "worker",
                "--cron",
                "0 * * * *",
                "--overlap",
                overlap,
                "--",
                "go",
            ],
        );
    }
    let run = |args: &[&str]| {
        let before = read_loop_run_records(&env).len();
        let output = env
            .rimz()
            .env("RIMZ_BIN", &wrapper)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        read_loop_run_records(&env)[before..].to_vec()
    };

    // Each task's first fire launches; its agent row is what that launch left behind.
    let first_fire = |task: &str| {
        let rows = run(&["loop", "run", task]);
        assert_eq!(rows[0].result, LoopRunResult::Launched, "{rows:?}");
        std::fs::remove_file(&seen).unwrap();
        rows[0].fire.clone().unwrap()
    };
    let (held, swap) = (first_fire("held"), first_fire("swap"));
    seed_stamped_agent(&env, "idle", &held);
    let rows = run(&["loop", "run", "held"]);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, LoopRunResult::Overlapped, "{rows:?}");
    assert!(!seen.exists(), "a held task launches nothing");
    // The overlap names what holds the task as `loop show` lists it, not a fire id.
    let fired = loop_ok(&env, &["loop", "fire", "held"]);
    assert!(
        fired.contains("agent @idle") && !fired.contains("fire_"),
        "{fired}"
    );
    let error = rows[0].error.as_deref().unwrap_or_default();
    assert!(
        error.starts_with("agent @idle") && !error.contains("fire_"),
        "{rows:?}"
    );
    let logs = loop_ok(&env, &["loop", "logs", "held"]);
    assert!(logs.contains("agent @idle"), "{logs}");

    seed_stamped_agent(&env, "old", &swap);
    let rows = run(&["loop", "run", "swap"]);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, LoopRunResult::Deferred, "{rows:?}");
    assert!(
        rows[0]
            .error
            .as_deref()
            .is_some_and(|error| error.starts_with("agent @old")),
        "{rows:?}"
    );
    assert!(!seen.exists(), "the replacement waits for the old launch");
    // The detached stop finds no pane and no owner for the bound fixture agent, so it writes
    // nothing and the durable row stays open.
    let rows = run(&["loop", "run", "swap", "--drain"]);
    assert!(rows.is_empty(), "{rows:?}");
    assert!(!seen.exists(), "the old agent is still alive");

    end_agent(&env, "old");
    let rows = run(&["loop", "run", "swap", "--drain"]);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, LoopRunResult::Launched, "{rows:?}");
    assert!(seen.exists(), "the replacement launched");
}

/// An `allow` task launches at every trigger while earlier fires' agents are alive, a manual
/// fire included: each fire records `launched`, nothing waits, and `loop stop` reaches the
/// agents of every fire.
#[cfg(unix)]
#[test]
fn an_allow_task_launches_beside_its_alive_agents_and_stop_reaches_them_all() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    std::fs::write(&code, "0").unwrap();
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "pile",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--overlap",
            "allow",
            "--",
            "go",
        ],
    );
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "pile", "--json"])).unwrap();
    assert_eq!(shown["entry"]["overlap"], "allow", "{shown}");
    assert!(
        shown["backlog"].is_null(),
        "allow keeps no backlog: {shown}"
    );
    let run = |args: &[&str]| {
        let before = read_loop_run_records(&env).len();
        let output = env
            .rimz()
            .env("RIMZ_BIN", &wrapper)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        read_loop_run_records(&env)[before..].to_vec()
    };
    let mut fires = Vec::new();
    for (args, agent) in [
        (&["loop", "run", "pile"][..], "first"),
        (&["loop", "run", "pile"][..], "second"),
        (&["loop", "fire", "pile"][..], "third"),
    ] {
        let rows = run(args);
        assert_eq!(rows.len(), 1, "{args:?}: {rows:?}");
        assert_eq!(
            rows[0].result,
            LoopRunResult::Launched,
            "{args:?}: {rows:?}"
        );
        assert!(seen.exists(), "{args:?} launched");
        std::fs::remove_file(&seen).unwrap();
        let fire = rows[0].fire.clone().unwrap();
        seed_stamped_agent(&env, agent, &fire);
        fires.push(fire);
    }
    let backlog = env
        .state_path_for(&env.project_root)
        .root
        .join("records/loop-backlog.json");
    assert!(!backlog.exists(), "nothing waits under allow");
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "pile", "--json"])).unwrap();
    let alive: Vec<&str> = shown["launches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|launch| launch["address"].as_str())
        .collect();
    assert_eq!(alive.len(), 3, "every fire's agent is alive: {shown}");
    for (agent, fire) in ["first", "second", "third"].iter().zip(&fires) {
        assert!(
            shown["launches"].as_array().unwrap().iter().any(|launch| {
                launch["address"]
                    .as_str()
                    .is_some_and(|address| address.contains(agent))
                    && launch["fire"] == fire.to_string()
            }),
            "{agent}: {shown}"
        );
    }

    let output = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "stop", "pile"])
        .output()
        .unwrap();
    let calls = stand_in_calls(&seen);
    let mut stopped: Vec<&str> = calls
        .lines()
        .filter_map(|line| line.split_once(" agents stop @").map(|(_, rest)| rest))
        .filter_map(|rest| rest.split(['#', ' ']).next())
        .collect();
    stopped.sort_unstable();
    assert_eq!(stopped, ["first", "second", "third"], "{calls}\n{output:?}");
}

/// `loop add --overlap allow` refuses every shape whose fires cannot run side by side, with the
/// reason true of that shape, and stores nothing.
#[cfg(unix)]
#[test]
fn add_refuses_allow_where_fires_cannot_run_side_by_side() {
    let env = live_room();
    kinds_fixture(&env);
    let side_by_side = "loop task `pile` sets `overlap`; `allow` needs fires that run side by side";
    for (flags, reason) in [
        (
            &["--cron", "0 * * * *", "--", "true"][..],
            format!("{side_by_side}, and a shell task holds one unfinished run per checkout"),
        ),
        (
            &["--workflow", "smoke", "--cron", "0 * * * *"][..],
            format!("{side_by_side}, and a workflow task holds one unfinished run per checkout"),
        ),
        (
            &["--team", "forge", "--cron", "0 * * * *", "--", "go"][..],
            format!("{side_by_side}, and a team task's fires launch the same team into one lane"),
        ),
        (
            &[
                "--agent",
                "worker",
                "--cron",
                "0 * * * *",
                "--each-worktree",
                "--",
                "go",
            ][..],
            "loop task `pile` sets `overlap`; an each-worktree task takes no overlap policy, \
             since it fires per checkout"
                .to_owned(),
        ),
        (
            &["--agent", "worker", "--at", "1h", "--", "go"][..],
            "loop task `pile` sets `overlap`; a one-shot fires once, so no later fire overlaps it"
                .to_owned(),
        ),
    ] {
        let output = env
            .rimz()
            .args([&["loop", "add", "pile", "--overlap", "allow"][..], flags].concat())
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{flags:?}: {output:?}");
        assert!(error.contains(&reason), "{flags:?}: {error}");
        assert!(
            !error.contains("backlog") && !error.contains("drain"),
            "{error}"
        );
        let listed = loop_ok(&env, &["loop", "list", "--all"]);
        assert!(
            !listed.contains("pile"),
            "{flags:?} stored nothing: {listed}"
        );
    }
}

/// `rimz gc` keeps a consumed booking's retired record while anything still shows it: while
/// the agent its fire launched lives, so `loop show` lists it and `loop stop` finds the task,
/// then while a history row names it, so `loop logs` still prints the fire; once nothing shows
/// it, gc deletes it.
#[cfg(unix)]
#[test]
fn gc_keeps_a_retired_task_record_while_anything_still_shows_it() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, _seen, code) = launch_stand_in(&env);
    std::fs::write(&code, "0").unwrap();
    loop_ok(
        &env,
        &[
            "loop", "add", "booked", "--agent", "worker", "--at", "07:00", "--", "go",
        ],
    );
    let id = task_id(&env, "booked");
    let output = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "run", "booked"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let row = read_loop_run_records(&env).last().cloned().unwrap();
    assert_eq!(row.result, LoopRunResult::Launched, "{row:?}");
    assert!(!read_loop_instances(&env).0.contains_key("booked"));
    seed_stamped_agent(&env, "kept", row.fire.as_ref().unwrap());
    let gc = || {
        let output = env.rimz().args(["gc", "--json"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        task_records(&env).get(&id).cloned()
    };

    // The alive agent alone holds the record: no history row names the task.
    let history = std::fs::read(loop_runs_path(&env)).unwrap();
    std::fs::remove_file(loop_runs_path(&env)).unwrap();
    let record = gc().expect("the alive agent keeps the record");
    assert!(!record.is_live() && !record.marks.is_empty(), "{record:?}");
    std::fs::write(loop_runs_path(&env), &history).unwrap();
    let show = loop_ok(&env, &["loop", "show", "booked"]);
    assert!(show.contains("one-shot fired · launched"), "{show}");
    let launches = show.split_once("\nLAUNCHES").map(|(_, rest)| rest);
    assert!(
        launches.is_some_and(|rest| rest.contains("kept")),
        "the consumed booking lists the agent it launched: {show}"
    );
    let stop = env
        .rimz()
        .args(["loop", "stop", "booked"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&stop.stderr);
    assert!(!stderr.contains("no loop task named"), "{stderr}");

    // The agent ended: the history row alone holds it, and `loop logs` reads the fire.
    end_agent(&env, "kept");
    std::fs::write(loop_runs_path(&env), &history).unwrap();
    assert!(gc().is_some(), "the history row keeps the record");
    let logs = loop_ok(&env, &["loop", "logs", "booked"]);
    assert!(logs.contains("launched"), "{logs}");

    // A worktree whose marker carries the fire alone holds it.
    std::fs::remove_file(loop_runs_path(&env)).unwrap();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let tree = env.home_root.join("fired");
    assert!(git_ok(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "fired",
            tree.to_str().unwrap()
        ]
    ));
    let admin = Command::new("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(&tree)
        .output()
        .unwrap();
    let marker =
        Path::new(String::from_utf8(admin.stdout).unwrap().trim()).join("rimz-worktree.json");
    let fired = rimz::worktree::WorktreeMarker {
        version: 4,
        name: "fired".into(),
        branch: "fired".into(),
        base_branch: None,
        from_pr: None,
        base_ref: "HEAD".into(),
        repo_root: canonical(&env.project_root),
        worktree_path: canonical(&tree),
        created_at: Timestamp::now(),
        loop_fire: row.fire.clone(),
        external: None,
        pr_head: None,
    };
    std::fs::write(&marker, serde_json::to_vec(&fired).unwrap()).unwrap();
    assert!(gc().is_some(), "the worktree marker keeps the record");

    // That gc may already have swept the tree, which nothing holds and which has landed.
    if marker.exists() {
        std::fs::remove_file(&marker).unwrap();
    }
    assert!(gc().is_none(), "nothing shows the record, so gc deletes it");
}

/// The pid of `task`'s launch child once the stand-in has written it beside `seen` and the
/// fire has marked it: the runner marks the child after the spawn the pid file shows.
fn marked_launch_child(env: &Env, task: &str, seen: &Path) -> u32 {
    let pid_file = seen.with_extension("pid");
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    loop {
        let pid = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok());
        let marked = pid.filter(|pid| {
            task_records(env)
                .named_in(&env.project_root, task)
                .is_some_and(|(_, record)| {
                    record
                        .marks
                        .values()
                        .any(|mark| mark.child.as_ref().is_some_and(|child| child.pid == *pid))
                })
        });
        if let Some(pid) = marked {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "the fire never marked its launch child"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The argv of every call the stand-in behind `seen` took, one line each.
fn stand_in_calls(seen: &Path) -> String {
    std::fs::read_to_string(seen.with_extension("calls")).unwrap_or_default()
}

/// A supervised run in the project room carrying `fire`, still running.
fn seed_fire_run(env: &Env, fire: &rimz::ids::FireId) -> RunRecord {
    let paths = env.state_path_for(&env.project_root);
    paths.ensure_dirs().unwrap();
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "go".to_owned(),
        env.project_root.clone(),
    );
    run.status = RunStatus::Running;
    run.loop_fire = Some(fire.clone());
    rimz::harness::run::create(&paths, &run).unwrap();
    run
}

/// A workflow fire whose `rimz workflow run` exited 0 published its run, wherever the run's
/// home is by the time the fire reads it: a run collected out of the live directory before the
/// fire looks (finished, or forgotten as quiet) is still the fire's launch, never an `error`,
/// and its one-off is consumed.
#[cfg(unix)]
#[test]
fn a_workflow_fire_whose_run_left_the_live_directory_first_is_launched() {
    use std::os::unix::fs::PermissionsExt;
    let env = live_room();
    deploy_workflow(&env, "smoke", "true");
    deploy_workflow(&env, "loud", "echo out; exit 1");
    let live = env
        .state_path_for(&env.project_root)
        .workflow_run(&rimz::ids::WorkflowRunId::new())
        .home
        .parent()
        .unwrap()
        .to_owned();
    // The launch child returns only once its run's live home is gone.
    let wrapper = env.home_root.join("rimz-collected");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1 $2\" != 'workflow run' ]; then exec {real:?} \"$@\"; fi\n\
             out=$({real:?} \"$@\") || exit $?\nprintf '%s\\n' \"$out\"\n\
             id=$(printf '%s\\n' \"$out\" | head -n 1)\nn=0\n\
             while [ -e {live:?}/\"$id\" ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n",
            real = env.rimz_bin().display().to_string(),
            live = live.display().to_string(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (task, workflow, result) in [
        ("quiet", "smoke", LoopRunResult::Completed),
        ("loud", "loud", LoopRunResult::Failed),
    ] {
        loop_ok(
            &env,
            &["loop", "add", task, "--workflow", workflow, "--at", "07:00"],
        );
        let before = run_mark(&env, task);
        let output = env
            .rimz()
            .env("RIMZ_BIN", &wrapper)
            .args(["loop", "run", task])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let report = wait_for_loop_report_after(&env, task, before.clone());
        assert_eq!(report.result, result, "{report:?}");
        let rows = read_loop_run_records(&env);
        let errored: Vec<_> = rows[before.rows..]
            .iter()
            .filter(|row| row.task == task && row.result == LoopRunResult::Errored)
            .collect();
        assert!(errored.is_empty(), "{task}: {errored:?}");
        assert!(
            !read_loop_instances(&env).0.contains_key(task),
            "{task}: the fire consumed its one-off"
        );
    }
    // A consumed one-off's strikes stay on its retired record, while one is kept.
    let strikes = |task: &str| {
        task_records(&env)
            .named_in(&env.project_root, task)
            .map(|(_, record)| record.strikes)
    };
    assert_eq!(strikes("quiet").unwrap_or_default(), 0);
    assert_eq!(
        strikes("loud"),
        Some(1),
        "only the run's own failure strikes"
    );
}

/// `rimz loop stop` acts on the task it loaded, never on a retired record of the same name
/// another scope left, and each stop it forwards carries `--root <task root>` before its
/// subcommand, so it acts in the task's room whatever room it runs from.
#[cfg(unix)]
#[test]
fn loop_stop_forwards_rooted_stops_to_the_loaded_tasks_launches() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, _code) = launch_stand_in(&env);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "foo",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
    );
    let machine = seed_task(&env, &machine_task_key("foo"));
    let retired = seed_task(&env, &project_task_key(&env.project_root, "foo"));
    edit_task_records(&env, |tasks| {
        tasks.get_mut(retired.as_str()).unwrap()["retired_at"] = json!("2026-01-01T00:00:00Z");
    });
    seed_stamped_agent(&env, "mine", &rimz::ids::FireId::new(&machine));
    seed_stamped_agent(&env, "stale", &rimz::ids::FireId::new(&retired));
    let output = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "stop", "foo"])
        .output()
        .unwrap();
    let calls = stand_in_calls(&seen);
    let stops: Vec<&str> = calls
        .lines()
        .filter(|line| line.contains("agents stop"))
        .collect();
    assert_eq!(stops.len(), 1, "{calls}\n{output:?}");
    let (root, rest) = stops[0]
        .strip_prefix("--root ")
        .and_then(|rest| rest.split_once(" agents stop "))
        .unwrap_or_else(|| panic!("the stop names the task's root first: {calls}"));
    assert_eq!(canonical(Path::new(root)), canonical(&env.project_root));
    assert!(rest.starts_with("@mine"), "{calls}");
}

/// A workflow task's overlap and `replace` see only its own launch: a supervised run left
/// carrying a finished workflow fire neither holds the next fire nor is canceled by it.
#[cfg(unix)]
#[test]
fn a_workflow_fire_is_held_only_by_its_own_run() {
    let env = live_room();
    deploy_workflow(&env, "smoke", "true");
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "wf",
            "--workflow",
            "smoke",
            "--cron",
            "0 * * * *",
            "--overlap",
            "replace",
        ],
    );
    let before = run_mark(&env, "wf");
    loop_ok(&env, &["loop", "run", "wf"]);
    let report = wait_for_loop_report_after(&env, "wf", before);
    let side = seed_fire_run(&env, report.fire.as_ref().unwrap());
    let before = run_mark(&env, "wf");
    loop_ok(&env, &["loop", "run", "wf"]);
    let held: Vec<_> = read_loop_run_records(&env)[before.rows..]
        .iter()
        .filter(|row| {
            matches!(
                row.result,
                LoopRunResult::Deferred | LoopRunResult::Overlapped
            )
        })
        .cloned()
        .collect();
    assert!(held.is_empty(), "{held:?}");
    let report = wait_for_loop_report_after(&env, "wf", before);
    assert_eq!(report.result, LoopRunResult::Completed, "{report:?}");
    let paths = env.state_path_for(&env.project_root);
    let side = rimz::harness::run::list(&paths)
        .unwrap()
        .into_iter()
        .find(|run| run.run_id == side.run_id)
        .unwrap();
    assert!(!side.status.is_terminal(), "{side:?}");
}

/// `replace` on an agent task whose `-p` launch child is gone stops the fire's supervised run
/// through a detached `rimz --root <root> agents stop <run>`, and the replacement waits.
#[cfg(unix)]
#[test]
fn replace_stops_a_print_fires_run_once_its_launch_child_is_gone() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    std::fs::write(&code, "0").unwrap();
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "swap",
            "--agent",
            "worker",
            "--cron",
            "0 * * * *",
            "--overlap",
            "replace",
            "--",
            "-p",
            "go",
        ],
    );
    let run = |args: &[&str]| {
        let before = read_loop_run_records(&env).len();
        let output = env
            .rimz()
            .env("RIMZ_BIN", &wrapper)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        read_loop_run_records(&env)[before..].to_vec()
    };
    let rows = run(&["loop", "run", "swap"]);
    assert_eq!(rows[0].result, LoopRunResult::Launched, "{rows:?}");
    let old = seed_fire_run(&env, rows[0].fire.as_ref().unwrap());
    std::fs::remove_file(&seen).unwrap();
    let rows = run(&["loop", "run", "swap"]);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].result, LoopRunResult::Deferred, "{rows:?}");
    assert!(!seen.exists(), "the replacement waits for the old run");
    let stop = format!(" agents stop {}", old.run_id);
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    loop {
        let calls = stand_in_calls(&seen);
        if let Some(line) = calls.lines().find(|line| line.ends_with(&stop)) {
            assert!(line.starts_with("--root "), "{calls}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the old run was never stopped: {calls}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `rimz loop show` of a consumed `-p` one-off whose run is live, before the settle pass wrote
/// the fire's row, shows the task and the run it launched.
#[cfg(unix)]
#[test]
fn loop_show_finds_a_consumed_print_one_off_by_its_live_run() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, _seen, code) = launch_stand_in(&env);
    std::fs::write(&code, "0").unwrap();
    loop_ok(
        &env,
        &[
            "loop", "add", "booked", "--agent", "worker", "--at", "07:00", "--", "-p", "go",
        ],
    );
    let output = env
        .rimz()
        .env("RIMZ_BIN", &wrapper)
        .args(["loop", "run", "booked"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let fire = read_loop_run_records(&env)
        .last()
        .unwrap()
        .fire
        .clone()
        .unwrap();
    // A `-p` fire's row lands on the settle pass, once its run ends.
    std::fs::remove_file(loop_runs_path(&env)).unwrap();
    let run = seed_fire_run(&env, &fire);
    let show = loop_ok(&env, &["loop", "show", "booked"]);
    let launches = show.split_once("\nLAUNCHES").map(|(_, rest)| rest);
    assert!(
        launches.is_some_and(|rest| rest.contains(run.run_id.as_str())),
        "{show}"
    );
}

/// `loop add -w` places a task of every kind in one RimZ-owned worktree, stored as the row's
/// `worktree` beside an unchanged tail: an agent, team or workflow fire hands it to the launch as
/// one `-w` before the tail, an equal tail `-w` is stored once in the tail, and a shell fire
/// creates the tree and runs its command there.
#[cfg(unix)]
#[test]
fn loop_add_w_places_every_kind_and_each_fire_runs_there() {
    let env = live_room();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    let adds: [&[&str]; 6] = [
        &[
            "sh-task",
            "-w",
            "deps",
            "--cron",
            "0 * * * *",
            "--",
            "sh",
            "-c",
            "pwd -P",
        ],
        // A tail flag that needs `-w` parses beside the loop's own.
        &[
            "trunk-task",
            "--agent",
            "worker",
            "-w",
            "deps",
            "--cron",
            "0 * * * *",
            "--",
            "--from-trunk",
            "go",
        ],
        &[
            "wf-task",
            "--workflow",
            "smoke",
            "-w",
            "deps",
            "--cron",
            "0 * * * *",
        ],
        &[
            "agent-task",
            "--agent",
            "worker",
            "-w",
            "deps",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
        &[
            "team-task",
            "--team",
            "forge",
            "-w",
            "deps",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ],
        &[
            "same-task",
            "--agent",
            "worker",
            "--worktree",
            "deps",
            "--cron",
            "0 * * * *",
            "--",
            "-w",
            "deps",
            "go",
        ],
    ];
    for add in adds {
        loop_ok(&env, &[&["loop", "add"][..], add].concat());
    }
    let rows = stored_rows(&env);
    for name in [
        "sh-task",
        "trunk-task",
        "wf-task",
        "agent-task",
        "team-task",
    ] {
        assert_eq!(
            rows[name].get("worktree").and_then(toml::Value::as_str),
            Some("deps"),
            "{name}: {rows:?}"
        );
    }
    assert_eq!(
        rows["agent-task"]["args"],
        toml::Value::try_from(["go"]).unwrap()
    );
    assert!(rows["same-task"].get("worktree").is_none(), "{rows:?}");

    std::fs::write(&code, "7").unwrap();
    for (task, argv) in [
        ("agent-task", "agents worker -w deps go"),
        ("trunk-task", "agents worker -w deps --from-trunk go"),
        ("team-task", "teams launch forge -w deps go"),
        ("same-task", "agents worker -w deps go"),
        ("wf-task", "workflow run smoke -w deps"),
    ] {
        let output = env
            .rimz()
            .env("RIMZ_BIN", &wrapper)
            .args(["loop", "run", task])
            .output()
            .unwrap();
        assert!(output.status.success(), "{task}: {output:?}");
        let seen = std::fs::read_to_string(&seen).unwrap();
        let line = seen.lines().find_map(|line| line.strip_prefix("argv="));
        assert!(
            line.is_some_and(|line| line == argv || line.starts_with(&format!("{argv} --"))),
            "{task}: {seen}"
        );
    }

    loop_ok(&env, &["loop", "fire", "sh-task"]);
    let report = wait_for_loop_report(&env, "sh-task");
    assert_eq!(report.result, LoopRunResult::Completed, "{report:?}");
    let owned = rimz::worktree::discover_owned(&env.project_root).unwrap();
    let tree = owned
        .iter()
        .find(|tree| tree.marker.name == "deps")
        .unwrap_or_else(|| panic!("{owned:?}"));
    // The tree carries the fire that made it, as an agent fire's tree does.
    assert_eq!(tree.marker.loop_fire, report.fire, "{owned:?}");
    // The fire's history keys at the project root, where its conditions and marks live.
    assert_eq!(
        report.checkout.as_deref().map(canonical),
        Some(canonical(&env.project_root)),
        "{report:?}"
    );
    let journal = loop_run_journal(&env, &env.project_root, &report);
    let path = canonical(&tree.marker.worktree_path);
    assert!(
        journal.contains(&format!("{}\n", path.display())),
        "{path:?}: {journal}"
    );
}

/// A shell task's fire never adopts a directory at its worktree's path that RimZ does not own:
/// the fire fails with the reason and asks nothing.
#[test]
fn a_shell_fire_refuses_a_tree_rimz_does_not_own() {
    let env = live_room();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let config = rimz::config::MachineConfig::default();
    let path =
        rimz::worktree::worktree_path(&env.project_root, &config.agents.worktree, "plain").unwrap();
    std::fs::create_dir_all(&path).unwrap();
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "plain",
            "-w",
            "plain",
            "--cron",
            "0 * * * *",
            "--",
            "true",
        ],
    );
    let _ = env
        .rimz()
        .args(["loop", "run", "plain"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let record = read_loop_run_records(&env)
        .into_iter()
        .rfind(|record| record.task == "plain")
        .expect("the fire records its failure");
    assert_eq!(record.result, LoopRunResult::Errored, "{record:?}");
    assert!(
        record
            .error
            .as_deref()
            .is_some_and(|error| error.contains("worktree `plain` is not a RimZ-managed worktree")),
        "{record:?}"
    );
}

/// A shell task's fire creates its worktree only after the admission an agent launch's `-w`
/// gets: under an unreadable core config the fire records a neutral launch refusal with no tree.
#[test]
fn a_shell_fire_creates_no_tree_under_an_unreadable_core_config() {
    let env = live_room();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "guarded",
            "-w",
            "guarded",
            "--max-strikes",
            "1",
            "--cron",
            "0 * * * *",
            "--",
            "true",
        ],
    );
    std::fs::write(env.rimz_home().join("config.toml"), "[agents\n").unwrap();
    let output = env
        .rimz()
        .args(["loop", "run", "guarded"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "unreadable core refusal on shell -w should exit 0:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let record = read_loop_run_records(&env)
        .into_iter()
        .rfind(|record| record.task == "guarded")
        .expect("the fire records its refusal");
    assert_eq!(record.result, LoopRunResult::LaunchRefused, "{record:?}");
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("guarded")),
        None,
        "unreadable core refusal must stay strike-neutral"
    );
    assert!(
        record
            .error
            .as_deref()
            .is_some_and(|error| error.contains("cannot create a worktree")),
        "{record:?}"
    );
    assert!(
        rimz::worktree::discover_owned(&env.project_root)
            .unwrap()
            .is_empty()
    );
    let config = rimz::config::MachineConfig::default();
    let path = rimz::worktree::worktree_path(&env.project_root, &config.agents.worktree, "guarded")
        .unwrap();
    assert!(!path.exists(), "{path:?}");
}

#[test]
fn an_agent_fire_refuses_under_an_unreadable_core_config() {
    let env = live_room();
    kinds_fixture(&env);
    for add in [
        &[
            "loop",
            "add",
            "agent-guarded",
            "--agent",
            "worker",
            "--max-strikes",
            "1",
            "--cron",
            "0 * * * *",
            "--",
            "-p",
            "check status",
            "--timeout",
            "5m",
        ][..],
        &[
            "loop",
            "add",
            "team-guarded",
            "--team",
            "forge",
            "--max-strikes",
            "1",
            "--cron",
            "0 * * * *",
            "--",
            "check status",
        ][..],
    ] {
        loop_ok(&env, add);
    }
    let config = env.rimz_home().join("config.toml");
    std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();
    for task in ["agent-guarded", "team-guarded"] {
        let output = env
            .rimz()
            .args(["loop", "run", task])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{task} fire under unreadable core must record a neutral refusal:\nstdout: {}\nstderr: {stderr}",
            String::from_utf8_lossy(&output.stdout)
        );
        let record = read_loop_run_records(&env)
            .into_iter()
            .rfind(|record| record.task == task)
            .expect("the fire records its refusal");
        assert_eq!(
            record.result,
            LoopRunResult::LaunchRefused,
            "{task}: {record:?}"
        );
        assert_eq!(
            read_loop_strikes(&env).get(&machine_task_key(task)),
            None,
            "{task}: unreadable core refusal must stay strike-neutral"
        );
        let error = record.error.as_deref().unwrap_or("");
        assert!(
            error.contains("cannot launch:")
                && error.contains(&config.display().to_string())
                && error.contains("rimz config get"),
            "{task}: {record:?}"
        );
    }
    assert!(
        !env.state_path_for(&env.project_root).events_log.exists(),
        "refused agent and team fires must not write store events"
    );
}

#[cfg(unix)]
#[test]
fn an_overlapped_agent_fire_stays_neutral_under_an_unreadable_core_config() {
    let env = live_room();
    kinds_fixture(&env);
    let (wrapper, seen, code) = launch_stand_in(&env);
    std::fs::write(&code, "0").unwrap();
    for (task, overlap) in [("held", "skip"), ("swap", "replace")] {
        loop_ok(
            &env,
            &[
                "loop",
                "add",
                task,
                "--agent",
                "worker",
                "--cron",
                "0 * * * *",
                "--overlap",
                overlap,
                "--",
                "go",
            ],
        );
    }
    let run = |args: &[&str]| {
        let before = read_loop_run_records(&env).len();
        let output = env
            .rimz()
            .env("RIMZ_BIN", &wrapper)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        read_loop_run_records(&env)[before..].to_vec()
    };

    let first_fire = |task: &str| {
        let rows = run(&["loop", "run", task]);
        assert_eq!(rows[0].result, LoopRunResult::Launched, "{rows:?}");
        std::fs::remove_file(&seen).unwrap();
        rows[0].fire.clone().unwrap()
    };
    let (held, swap) = (first_fire("held"), first_fire("swap"));
    seed_stamped_agent(&env, "idle", &held);
    seed_stamped_agent(&env, "old", &swap);

    let config = env.rimz_home().join("config.toml");
    std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();

    for (task, expected) in [
        ("held", LoopRunResult::Overlapped),
        ("swap", LoopRunResult::Deferred),
    ] {
        let rows = run(&["loop", "run", task]);
        assert_eq!(rows.len(), 1, "{task}: {rows:?}");
        assert_eq!(rows[0].result, expected, "{task}: {rows:?}");
        assert!(
            !seen.exists(),
            "{task}: overlapped fire must not launch under broken core"
        );
        assert_eq!(
            read_loop_strikes(&env).get(&machine_task_key(task)),
            None,
            "{task}: overlapped fire must not record a strike"
        );
    }
}

/// The receipt reads the launch back: the worktree its arguments name (a one-word tail after a
/// bare `-w` is that worktree, with no prompt), whether a prompt was found, a `-p` run's time
/// limit, and for a repeating agent left idle, the note that it holds later fires.
#[test]
fn loop_add_reads_each_launch_back_in_its_receipt() {
    let env = live_room();
    kinds_fixture(&env);
    let receipt = |add: &[&str]| loop_ok(&env, &[&["loop", "add"][..], add].concat());
    let idle = "note: an agent left idle holds later fires; add `-p` or `--stay false` for a run that ends itself, `--overlap replace` to stop the old agent at each fire, or `--overlap allow` to launch beside it";
    let team_idle = "note: an agent left idle holds later fires; add `-p` or `--stay false` for a run that ends itself, or `--overlap replace` to stop the old agent at each fire";
    let trap = receipt(&[
        "trap",
        "--agent",
        "worker",
        "--cron",
        "0 * * * *",
        "--",
        "-w",
        "one-word",
    ]);
    assert!(
        trap.lines()
            .any(|line| line == "launch: worktree `one-word` · no prompt"),
        "{trap}"
    );
    assert!(trap.lines().any(|line| line == idle), "{trap}");
    let print = receipt(&[
        "print",
        "--agent",
        "worker",
        "--cron",
        "0 * * * *",
        "--",
        "-p",
        "--timeout",
        "30m",
        "fix it",
    ]);
    assert!(
        print
            .lines()
            .any(|line| line == "launch: prompt found · time limit 30m"),
        "{print}"
    );
    assert!(!print.contains("note: an agent left idle"), "{print}");
    let placed = receipt(&[
        "placed",
        "--agent",
        "worker",
        "-w",
        "deps",
        "--overlap",
        "replace",
        "--cron",
        "0 * * * *",
        "--",
        "go",
    ]);
    for line in [
        "action: launches `rimz agents worker -w deps go` in worktree `deps` (created at the first fire if missing)",
        "launch: worktree `deps` · prompt found",
    ] {
        assert!(placed.lines().any(|seen| seen == line), "{line}: {placed}");
    }
    assert!(!placed.contains("note: an agent left idle"), "{placed}");
    let flow = receipt(&[
        "flow",
        "--workflow",
        "smoke",
        "-w",
        "deps",
        "--cron",
        "0 * * * *",
    ]);
    assert!(
        flow.lines().any(|line| line == "launch: worktree `deps`"),
        "{flow}"
    );
    let crew = receipt(&[
        "crew",
        "--team",
        "forge",
        "--cron",
        "0 * * * *",
        "--",
        "--timeout",
        "2h",
        "-w",
    ]);
    assert!(
        crew.lines()
            .any(|line| line == "launch: a new worktree each fire · no prompt · time limit 2h"),
        "{crew}"
    );
    assert!(crew.lines().any(|line| line == team_idle), "{crew}");
}

/// An agent task's window terms read the kind its launch runs on when the loop names no
/// `--provider`; a team task resolves no kind and a shell task has none, so each refuses with
/// the flag that names one, at exit 1.
#[test]
fn window_terms_default_to_the_kind_an_agent_task_launches() {
    let env = live_room();
    kinds_fixture(&env);
    env.install_agent_hooks("claude");
    crate::common::wait::publish_claude_5h(&env, 10);
    let receipt = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "guard",
            "--agent",
            "worker",
            "--when",
            "window.5h.left >= 40",
            "--",
            "go",
        ],
    );
    assert!(
        receipt
            .lines()
            .any(|line| line == "windows: claude (from the launch), the room's account"),
        "{receipt}"
    );
    assert_eq!(
        read_loop_instances(&env).0["guard"].provider,
        Some(AgentKind::new_unchecked("claude"))
    );
    // A tier route reads the kind every fire can launch: one whose fallbacks span kinds names
    // none, while a route of one kind defaults like a plain profile.
    crate::common::write_definition(&env, "agents", "codex", "description: Codex base", "Base.");
    for (name, tier) in [("spread", "senior"), ("single", "principal")] {
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: Tiered\ntier: {tier}\ntools: [Bash]"),
            "Work.",
        );
    }
    let single = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "single",
            "--agent",
            "single",
            "--when",
            "window.5h.left >= 40",
            "--",
            "go",
        ],
    );
    assert!(
        single
            .lines()
            .any(|line| line == "windows: claude (from the launch), the room's account"),
        "{single}"
    );
    let spread = env
        .rimz()
        .args(["loop", "add", "spread", "--agent", "spread"])
        .args(["--when", "window.5h.left >= 40", "--", "go"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&spread.stderr);
    assert_eq!(spread.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "the launch runs claude and codex; name the provider whose windows to read with \
             --provider <kind>"
        ),
        "{stderr}"
    );
    let refusals: [&[&str]; 2] = [
        &["--team", "forge", "--when", "window.5h.left >= 40"],
        &["--when", "window.7d.left >= 80", "--", "true"],
    ];
    for flags in refusals {
        let output = env
            .rimz()
            .args(["loop", "add", "t"])
            .args(flags)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{flags:?}: {stderr}");
        assert!(
            stderr.contains(
                "a window trigger reads a provider's windows; name it with --provider <kind>"
            ),
            "{flags:?}: {stderr}"
        );
    }
}

#[test]
fn loop_add_workflow_checks_meta_args_at_book_time() {
    let env = live_room();
    let write_workflow = |name: &str, text: &str| {
        let dir = env.rimz_home().join("workflows").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("workflow.js"), text).unwrap();
    };
    write_workflow(
        "strict",
        "export const meta = {\n\
           name: 'strict',\n\
           description: 'Strict args',\n\
           args: '{ base: string }',\n\
         }\n\
         export default async function () { return args }\n",
    );
    write_workflow(
        "triage",
        "export const meta = {\n\
           name: 'triage',\n\
           description: 'Optional args',\n\
           args: '{ notes_dir?: string }',\n\
         }\n\
         export default async function () { return 1 }\n",
    );
    write_workflow(
        "bad-schema",
        "export const meta = {\n\
           name: 'bad-schema',\n\
           description: 'Malformed',\n\
           args: { type: 'object', additionalProperties: false },\n\
         }\n\
         export default async function () { return 1 }\n",
    );

    let refusals: [(&str, &[&str], &str); 7] = [
        (
            "missing required absent",
            &["--workflow", "strict", "--cron", "0 * * * *"],
            "loop task `t`: --workflow `strict`: the workflow's args do not fit its schema: `args` lacks the required `base`",
        ),
        (
            "explicit null on strict object",
            &[
                "--workflow",
                "strict",
                "--cron",
                "0 * * * *",
                "--",
                "--args",
                "null",
            ],
            "loop task `t`: --workflow `strict`: the workflow's args do not fit its schema: `args` is not `object`",
        ),
        (
            "explicit null on all-optional object",
            &[
                "--workflow",
                "triage",
                "--cron",
                "0 * * * *",
                "--",
                "--args",
                "null",
            ],
            "loop task `t`: --workflow `triage`: the workflow's args do not fit its schema: `args` is not `object`",
        ),
        (
            "unknown key",
            &[
                "--workflow",
                "strict",
                "--cron",
                "0 * * * *",
                "--",
                "--args",
                r#"{"base":"main","extra":1}"#,
            ],
            "loop task `t`: --workflow `strict`: the workflow's args do not fit its schema: `args` has unknown key `extra`; expected only `base`",
        ),
        (
            "malformed schema",
            &["--workflow", "bad-schema", "--cron", "0 * * * *"],
            "loop task `t`: --workflow `bad-schema`: the workflow's script does not load: line 1: `meta`: `args`: JSON Schema is no longer accepted; write a type string such as `{ verdict: 'pass' | 'fail' }`",
        ),
        (
            "stdin args --args -",
            &[
                "--workflow",
                "strict",
                "--cron",
                "0 * * * *",
                "--",
                "--args",
                "-",
            ],
            "loop task `t`: --workflow `strict`: `--args -` reads a fire's stdin, which is empty; book the value with `--args \"$(cat job.json)\"`, or pass a path in args and read it in a workflow `shell` step",
        ),
        (
            "inline non-JSON args",
            &[
                "--workflow",
                "strict",
                "--cron",
                "0 * * * *",
                "--",
                "--args",
                "{bad",
            ],
            "loop task `t`: --workflow `strict`: `--args` is not JSON: key must be a string at line 1 column 2",
        ),
    ];
    for (label, flags, expected) in refusals {
        let output = env
            .rimz()
            .args(["loop", "add", "t"])
            .args(flags)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains(expected),
            "{label}: expected {expected:?} in {stderr}"
        );
    }

    // Valid args and all-optional with absent args (including a trailing-slash name) succeed.
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "ok-strict",
            "--workflow",
            "strict",
            "--cron",
            "0 * * * *",
            "--",
            "--args",
            r#"{"base":"main"}"#,
        ],
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "ok-triage",
            "--workflow",
            "triage",
            "--cron",
            "0 * * * *",
        ],
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "ok-triage-slash",
            "--workflow",
            "triage/",
            "--cron",
            "0 * * * *",
        ],
    );
}

#[cfg(unix)]
#[test]
fn loop_launch_middleware_refusals_are_neutral_while_unchanged_resolver_refusals_strike() {
    use crate::common::CommandTimeoutExt as _;
    let env = live_room();
    kinds_fixture(&env);
    env.install_agent_hooks("claude");
    let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let wf_dir = env.rimz_home().join("workflows/mw-agent");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("workflow.js"),
        "export const meta = { name: 'mw-agent', description: 'middleware test' }\n\
         export default async function () { return await agent({ profile: 'worker', prompt: 'p' }); }\n",
    )
    .unwrap();
    for add in [
        &[
            "loop",
            "add",
            "agent-print",
            "--agent",
            "worker",
            "--max-strikes",
            "1",
            "--cron",
            "0 * * * *",
            "--",
            "-p",
            "check status",
            "--timeout",
            "5m",
        ][..],
        &[
            "loop",
            "add",
            "agent-tab",
            "--agent",
            "worker",
            "--max-strikes",
            "1",
            "--cron",
            "0 * * * *",
            "--",
            "check status",
        ][..],
        &[
            "loop",
            "add",
            "team-run",
            "--team",
            "forge",
            "--max-strikes",
            "1",
            "--cron",
            "0 * * * *",
            "--",
            "check status",
        ][..],
        &[
            "loop",
            "add",
            "wf-run",
            "--workflow",
            "mw-agent",
            "--max-strikes",
            "1",
            "--cron",
            "0 * * * *",
        ][..],
    ] {
        loop_ok(&env, add);
    }

    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    let config = env.rimz_home().join("config.toml");
    let trace = env.home_root.join("mw-zellij.log");
    let fire = |task: &str| {
        let before = read_loop_run_records(&env).len();
        let output = env
            .rimz()
            .args(["--mux", "zellij", "loop", "run", task])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("ZELLIJ", "0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .stdin(std::process::Stdio::null())
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{task} loop run failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let records = read_loop_run_records(&env);
        assert_eq!(records.len(), before + 1, "{task}: {records:?}");
        records.last().unwrap().clone()
    };
    let fire_workflow = || {
        let before = run_mark(&env, "wf-run");
        let output = env
            .rimz()
            .args(["--mux", "zellij", "loop", "run", "wf-run"])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("ZELLIJ", "0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .stdin(std::process::Stdio::null())
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "wf-run loop run failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        wait_for_loop_report_after(&env, "wf-run", before)
    };

    for (label, config_body, script, expected_needle, run_wf) in [
        (
            "reject",
            "[middleware]\nlaunch = [\"gate\"]\n",
            "export default function () { return reject('off hours', ['wait for morning']); }\n",
            "off hours",
            true,
        ),
        (
            "fault",
            "[middleware]\nlaunch = [\"gate\"]\n",
            "export default function () { throw new Error('gate boom'); }\n",
            "gate boom",
            true,
        ),
        (
            "hold-timeout",
            "[throttle]\nwait-timeout = \"1s\"\n[middleware]\nlaunch = [\"gate\"]\n",
            "export default function () { return hold('maint window', { key: 'maint' }); }\n",
            "maint window",
            false,
        ),
        (
            "rewrite-refusal",
            "[middleware]\nlaunch = [\"gate\"]\n",
            "export default function (req, _ctx, next) { return next({ ...req, account: 'no-such-account' }); }\n",
            "no-such-account",
            true,
        ),
    ] {
        std::fs::write(&config, config_body).unwrap();
        std::fs::write(mw_dir.join("gate.js"), script).unwrap();
        for task in ["agent-print", "agent-tab", "team-run"] {
            let record = fire(task);
            assert_eq!(
                record.result,
                LoopRunResult::LaunchRefused,
                "{label}/{task}: {record:?}"
            );
            assert!(
                record
                    .error
                    .as_deref()
                    .is_some_and(|err| err.contains(expected_needle) && !err.starts_with("error: ")),
                "{label}/{task}: expected {expected_needle:?} without the child's `error: ` prefix in {:?}",
                record.error
            );
            assert_eq!(
                read_loop_strikes(&env).get(&machine_task_key(task)),
                None,
                "{label}/{task}: middleware refusal must stay strike-neutral"
            );
        }
        if run_wf {
            let wf = fire_workflow();
            assert_eq!(
                wf.result,
                LoopRunResult::LaunchRefused,
                "{label}/wf-run: {wf:?}"
            );
            assert!(
                wf.error
                    .as_deref()
                    .is_some_and(|err| err.contains(expected_needle)),
                "{label}/wf-run: expected {expected_needle:?} in {:?}",
                wf.error
            );
            assert_eq!(
                read_loop_strikes(&env).get(&machine_task_key("wf-run")),
                None,
                "{label}/wf-run: workflow middleware refusal must stay strike-neutral"
            );
        }
    }

    std::fs::remove_file(env.rimz_home().join("agents/worker.md")).unwrap();
    std::fs::write(&config, "[middleware]\nlaunch = [\"gate\"]\n").unwrap();
    std::fs::write(
        mw_dir.join("gate.js"),
        "export default function (req, _ctx, next) { return next(req); }\n",
    )
    .unwrap();
    for task in ["agent-print", "team-run"] {
        let record = fire(task);
        assert_eq!(
            record.result,
            LoopRunResult::Errored,
            "unchanged refusal with passthrough chain must error ({task}): {record:?}"
        );
        assert_eq!(
            read_loop_strikes(&env).get(&machine_task_key(task)),
            Some(&1),
            "unchanged refusal with passthrough chain must strike ({task})"
        );
    }
    let wf = fire_workflow();
    assert_eq!(
        wf.result,
        LoopRunResult::Failed,
        "workflow unchanged resolver refusal must fail: {wf:?}"
    );
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("wf-run")),
        Some(&1),
        "workflow unchanged resolver refusal must strike"
    );

    std::fs::write(&config, "").unwrap();
    let tab_record = fire("agent-tab");
    assert_eq!(
        tab_record.result,
        LoopRunResult::Errored,
        "unchanged refusal without chain must error: {tab_record:?}"
    );
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("agent-tab")),
        Some(&1),
        "unchanged refusal without chain must strike"
    );
}
