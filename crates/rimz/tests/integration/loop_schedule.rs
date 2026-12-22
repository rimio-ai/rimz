//! Integration coverage for `rimz loop` instance-bound delivery.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::json;

use rimz::agents::PermissionMode;
use rimz::config::{LoopConfig, TaskEntry, TaskTarget, Tasks};
use rimz::harness::budget::{BudgetLedger, DayBaseline, write_ledger};
use rimz::harness::schedule::arming::Arming;
use rimz::harness::schedule::run_control::RunLockInfo;
use rimz::harness::schedule::run_log::{LoopRunMode, LoopRunRecord, LoopRunResult};
use rimz::ids::{AgentKind, AgentSessionId, MuxName, WorkspaceId};
use rimz::store::message::MessageStatus;
use rimz::store::run::{RunRecord, RunStatus};
use rimz::store::workflow_run::Ending;

#[cfg(target_os = "linux")]
use crate::common::wait::wait_for_loop_runs_to_exit;
use crate::common::wait::{
    LOOP_RUNNER_DEADLINE, loop_runs_path, publish_claude_5h, read_loop_run_records, reset_minute,
    rewrite_loop_instances, wait_for_loop_run_records,
};
use crate::common::workflow_run as seeded_runs;
use crate::common::{Env, ScrubSessionEnvExt, canonical, retained_runs_refusal};
#[path = "loop_kinds.rs"]
mod kind_tests;
#[path = "loop_list.rs"]
mod list_tests;
#[path = "loop_overlap.rs"]
mod overlap_tests;
#[path = "loop_rows.rs"]
mod row_tests;
#[path = "agents_tune.rs"]
mod tune_tests;

#[test]
fn loop_show_condition_evidence_and_watch_command_are_not_repeated_or_cut() {
    let env = Env::new();
    write_loop_config(
        &env,
        &format!(
            "[tasks.condition]\nroot={:?}\nargs=['true']\ntimeout='1m'\nwhen=['pr=merged && ci=passed']\nrepeat=true\n",
            env.project_root
        ),
    );
    write_loop_fire_state(
        &env,
        BTreeMap::from([("condition".into(), Timestamp::now())]),
    );
    let text = loop_ok(&env, &["loop", "show", "condition"]);
    assert!(text.starts_with("condition · ⊘ no room\n"), "{text}");
    assert!(
        text.contains("when pr=merged && ci=passed · will not fire"),
        "{text}"
    );
    assert!(!text.contains("condition:"), "{text}");
    assert!(
        text.contains("pr=merged   ? readings paused (room closed)"),
        "{text}"
    );
    assert!(!text.contains("try `rimz loop fire"), "{text}");
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "condition", "--json"])).unwrap();
    assert_eq!(value["kind"], "routine");
}

#[test]
fn loop_show_watch_command_is_not_cut_inside_a_token() {
    let env = Env::new();
    let command = format!("echo {} tail", "long-token-".repeat(20));
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "watch".into(),
            TaskEntry {
                root: env.project_root.clone(),
                watch: Some(rimz::config::WatchSpec::Command(command.clone())),
                ..TaskEntry::default()
            },
        )])),
    );
    let text = loop_ok(&env, &["loop", "show", "watch"]);
    assert!(text.starts_with("watch · ✗ invalid\n"), "{text}");
    assert!(text.contains("on command exit · will not fire"), "{text}");
    assert!(text.contains(&"long-token-".repeat(20)), "{text}");
    assert!(text.contains("echo") && text.contains("tail"), "{text}");
    assert!(!text.contains("try `rimz loop fire"), "{text}");
}

#[test]
fn loop_fire_warns_for_unmet_conditions_and_keeps_them_armed() {
    let env = Env::new();
    env.record(&env.project_root);
    write_loop_config(
        &env,
        &format!(
            "[tasks.condition]\nroot={:?}\nargs=['true']\ntimeout='1m'\nwhen=['team.stage=Done']\n",
            env.project_root
        ),
    );
    let text = loop_ok(&env, &["loop", "fire", "condition"]);
    assert!(
        text.contains("condition unknown (0 of 1); running anyway, task stays armed"),
        "{text}"
    );
    assert!(text.contains("launched"), "{text}");
    assert_eq!(
        wait_for_loop_report(&env, "condition").result,
        LoopRunResult::Completed
    );
    assert!(loop_ok(&env, &["loop", "list"]).contains("condition"));
}

#[test]
fn tick_fires_instance_despite_same_named_foreign_machine() {
    let env = Env::new();
    env.record(&env.project_root);
    let other = env.home_root.join("other");
    std::fs::create_dir(&other).unwrap();
    write_loop_config(
        &env,
        &format!("[tasks.same]\nroot={other:?}\nargs=['true']\ntimeout='1m'\ncron='* * * * *'\n"),
    );
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "same".into(),
            TaskEntry {
                root: env.project_root.clone(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                fire_at: Some(Timestamp::now() - SignedDuration::from_mins(1)),
                ..TaskEntry::default()
            },
        )])),
    );
    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    write_loop_fire_state(&env, BTreeMap::from([("same".into(), prior)]));

    loop_ok(&env, &["loop", "tick"]);

    assert!(
        rimz::harness::schedule::last_stamps(&env.runtime_paths())
            .get("same")
            .is_some_and(|stamp| *stamp > prior)
    );
}

#[test]
fn adding_machine_refuses_foreign_root_without_mutation() {
    let env = Env::new();
    env.record(&env.project_root);
    let other = env.home_root.join("other");
    std::fs::create_dir(&other).unwrap();
    env.record(&other);
    let text = format!(
        "# keep this comment\n[tasks.same]\nroot={other:?}\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n"
    );
    write_loop_config(&env, &text);

    let keys = [
        machine_task_key("same"),
        project_task_key(&env.project_root, "same"),
    ];
    write_loop_arming(
        &env,
        &keys
            .iter()
            .map(|key| {
                (
                    key.clone(),
                    Arming {
                        enabled: false,
                        at: None,
                        pause_until: None,
                        strikes: Some(2),
                    },
                )
            })
            .collect(),
    );
    write_loop_strikes(
        &env,
        &BTreeMap::from([(keys[0].clone(), 2), (keys[1].clone(), 3)]),
    );
    let mut paths = vec![loop_config_path(&env), task_records_path(&env)];
    for root in [&env.project_root, &other] {
        let path = env
            .state_path_for(root)
            .root
            .join("records/loop-declines.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"same":{}}"#).unwrap();
        paths.push(path);
    }

    for with_instance in [false, true] {
        if with_instance {
            write_loop_instances(
                &env,
                Tasks(BTreeMap::from([(
                    "same".into(),
                    TaskEntry {
                        root: env.project_root.clone(),
                        args: vec!["true".to_owned()],
                        timeout: Some("1m".to_owned()),
                        signal: Some("ci.failed".into()),
                        team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
                        ..TaskEntry::default()
                    },
                )])),
            );
            paths.push(loop_instances_path(&env));
        }
        let before: Vec<_> = paths
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect();
        let (stdout, error) = loop_fail(
            &env,
            &["loop", "add", "same", "--cron", "0 * * * *", "--", "true"],
        );
        assert!(!stdout.contains("added loop task"), "{stdout}");
        assert!(
            error.contains("same") && error.contains("another project"),
            "{error}"
        );
        assert!(error.contains(other.to_str().unwrap()), "{error}");
        assert!(error.contains("loop remove same"), "{error}");
        for (path, before) in paths.iter().zip(before) {
            assert_eq!(std::fs::read(path).unwrap(), before, "{}", path.display());
        }
    }
}

#[test]
fn adding_machine_replaces_same_root() {
    let env = Env::new();
    write_loop_config(
        &env,
        &format!(
            "[tasks.same]\nroot={:?}\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n",
            env.project_root
        ),
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "same",
            "--cron",
            "0 */2 * * *",
            "--",
            "false",
        ],
    );
    let config: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
    let entry = &config.tasks.0["same"];
    assert_eq!(entry.args, ["false"]);
    assert_eq!(entry.cron.as_deref(), Some("0 */2 * * *"));
    assert_eq!(entry.resolved_root(), env.project_root);
}

#[test]
fn adding_machine_refuses_rootless_row() {
    let env = Env::new();
    env.record(&env.project_root);
    let instances = Tasks(BTreeMap::from([(
        "same".into(),
        TaskEntry {
            root: env.project_root.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["ci=failed".into()]),
            ..TaskEntry::default()
        },
    )]));
    write_loop_instances(&env, instances.clone());
    let text =
        "# no project owns this row\n[tasks.same]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n";
    write_loop_config(&env, text);
    let (stdout, error) = loop_fail(
        &env,
        &[
            "loop",
            "add",
            "same",
            "--cron",
            "0 */2 * * *",
            "--",
            "false",
        ],
    );
    assert!(!stdout.contains("added loop task"), "{stdout}");
    assert!(
        error.contains("same") && error.contains("has no `root` in"),
        "{error}"
    );
    assert!(error.contains("loop remove same"), "{error}");
    assert!(
        error.contains("from a fresh directory outside any repository or RimZ project"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(loop_config_path(&env)).unwrap(),
        text.as_bytes()
    );
    assert_eq!(read_loop_instances(&env), instances);

    let outside = env.home_root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let output = env
        .rimz()
        .current_dir(&outside)
        .args(["loop", "remove", "same"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let config: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
    assert!(!config.tasks.0.contains_key("same"));
    assert_eq!(read_loop_instances(&env), instances);
}

#[test]
fn loop_list_skips_machine_tasks_without_absolute_roots() {
    let env = Env::new();
    write_loop_config(
        &env,
        &format!(
            "[tasks.skip-bare]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.skip-relative]\nroot='nowhere/x'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.skip-dot]\nroot='.'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.rooted]\nroot={:?}\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n",
            env.project_root,
        ),
    );
    for args in [
        vec!["loop", "list", "--all"],
        vec!["loop", "list", "--all", "--json"],
        vec!["loop", "list"],
        vec!["loop", "list", "--json"],
    ] {
        let output = env.rimz().args(&args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stdout.contains("rooted"), "{stdout}");
        for name in ["skip-bare", "skip-relative", "skip-dot"] {
            assert!(!stdout.contains(name), "{stdout}");
            let warnings = stderr
                .lines()
                .filter(|line| line.contains(&format!("loop task `{name}`")))
                .collect::<Vec<_>>();
            assert_eq!(warnings.len(), 1, "{stderr}");
            let warning = warnings[0];
            for text in [
                "warning:",
                "does not run",
                "absolute path",
                &format!("rimz loop remove {name}"),
            ] {
                assert!(warning.contains(text), "{warning}");
            }
        }
        assert!(stderr.contains("no `root`"), "{stderr}");
        assert!(stderr.contains("relative `root` `nowhere/x`"), "{stderr}");
        assert!(stderr.contains("relative `root` `.`"), "{stderr}");
        if args.contains(&"--json") {
            let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
            let rooms = value["rooms"].as_array().unwrap();
            assert_eq!(rooms.len(), 1, "{value}");
            assert_eq!(rooms[0]["root"], json!(env.project_root), "{value}");
            assert_eq!(rooms[0]["tasks"].as_array().unwrap().len(), 1, "{value}");
        }
    }
}

#[test]
fn loop_show_reports_machine_task_root_problem() {
    let env = Env::new();
    write_loop_config(
        &env,
        "[tasks.one]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n",
    );
    let output = env.rimz().args(["loop", "show", "one"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    for text in [
        "loop task `one`",
        "no `root`",
        "does not run",
        "rimz loop remove one",
    ] {
        assert!(stderr.contains(text), "{stderr}");
    }
    assert!(!stderr.contains("no loop task named"), "{stderr}");
}

#[test]
fn loop_tick_skips_machine_tasks_without_absolute_roots() {
    let env = Env::new();
    write_loop_config(
        &env,
        "[tasks.one]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n[tasks.two]\nroot='nowhere/x'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n",
    );
    let output = env.rimz().args(["loop", "tick"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn adding_machine_refuses_relative_row() {
    let env = Env::new();
    let text = "[tasks.same]\nroot='nowhere/x'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n";
    write_loop_config(&env, text);
    let (stdout, error) = loop_fail(
        &env,
        &[
            "loop",
            "add",
            "same",
            "--cron",
            "0 */2 * * *",
            "--",
            "false",
        ],
    );
    assert!(!stdout.contains("added loop task"), "{stdout}");
    let reason = format!(
        "loop task `same` has relative `root` `nowhere/x` in {}; choose another name, or run `rimz loop remove same` from a fresh directory outside any repository or RimZ project to remove it first",
        loop_config_path(&env).display(),
    );
    assert!(error.contains(&reason), "{error}");
    assert!(!error.contains("belongs to another project"), "{error}");
    assert_eq!(
        std::fs::read_to_string(loop_config_path(&env)).unwrap(),
        text
    );
}

#[test]
fn removing_rootless_machine_row_succeeds() {
    for remembers in [false, true] {
        let env = Env::new();
        write_loop_config(
            &env,
            &format!(
                "[tasks.same]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n{}",
                if remembers {
                    "once-per-checkout=true\n"
                } else {
                    ""
                },
            ),
        );
        let output = loop_ok(&env, &["loop", "remove", "same"]);
        assert!(output.contains("removed loop task `same`"), "{output}");
        let config: LoopConfig =
            toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
        assert!(!config.tasks.0.contains_key("same"));
    }
}

#[test]
fn renaming_rootless_machine_row_succeeds() {
    for remembers in [false, true] {
        let env = Env::new();
        write_loop_config(
            &env,
            &format!(
                "[tasks.same]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n{}",
                if remembers {
                    "once-per-checkout=true\n"
                } else {
                    ""
                },
            ),
        );
        let output = loop_ok(&env, &["loop", "rename", "same", "renamed"]);
        assert!(
            output.contains("renamed loop task `same` to `renamed`"),
            "{output}"
        );
        let config: LoopConfig =
            toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
        assert!(!config.tasks.0.contains_key("same"));
        let entry = &config.tasks.0["renamed"];
        assert_eq!(entry.args, ["true"]);
        assert_eq!(entry.once_per_checkout, remembers.then_some(true));
        assert!(entry.root.as_os_str().is_empty());
    }
}

#[test]
fn adding_instance_removes_only_same_root_machine() {
    let env = Env::new();
    env.record(&env.project_root);
    let other = env.home_root.join("other");
    std::fs::create_dir(&other).unwrap();
    for root in [&other, &env.project_root] {
        write_loop_config(
            &env,
            &format!(
                "[tasks.same]\nroot={root:?}\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n"
            ),
        );

        loop_ok(&env, &["loop", "add", "same", "--at", "5m", "--", "true"]);

        let config: LoopConfig =
            toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
        assert_eq!(config.tasks.0.contains_key("same"), root == &other);
        if root == &other {
            assert_eq!(config.tasks.0["same"].resolved_root(), *root);
        }
        assert_eq!(read_loop_instances(&env).0["same"].root, env.project_root);
    }
}

/// A fresh one-off `rimz loop add` writes only to the instance store, never touching `set_entry`,
/// and must still wait on `task-edit.lock` before publishing `loop-instances.json`.
#[test]
fn loop_add_one_off_waits_for_the_edit_lock() {
    let env = Env::new();
    env.record(&env.project_root);
    let lock_path = env.rimz_home().join("loops/task-edit.lock");
    let held = rimz::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
    let mut child = env
        .rimz()
        .args(["loop", "add", "once-locked", "--at", "5m", "--", "true"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let wait = crate::common::wait_for_child_on_lock(
        &mut child,
        &lock_path,
        std::time::Duration::from_secs(15),
    );
    let exited_under_lock = match wait {
        Ok(None) => child.try_wait().unwrap(),
        Ok(Some(status)) => Some(status),
        Err(_) => None,
    };
    let published_under_lock = read_loop_instances(&env).0.contains_key("once-locked");
    drop(held);
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        matches!(wait, Ok(None)) && exited_under_lock.is_none() && !published_under_lock,
        "one-off `loop add` published under a held edit lock (wait={wait:?}, \
         exited={exited_under_lock:?}, published={published_under_lock})\nstdout: {stdout}\nstderr: \
         {stderr}"
    );
    assert!(
        output.status.success(),
        "one-off `loop add` failed after edit lock release\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        read_loop_instances(&env).0.contains_key("once-locked"),
        "one-off `loop add` did not publish after edit lock release: {:?}",
        read_loop_instances(&env)
    );
}

/// `rimz loop add` reads the catalog after acquiring `task-edit.lock`, so a project task
/// committed by the lock holder is observed and refuses the competing machine add.
#[test]
fn loop_add_reads_catalog_under_the_edit_lock() {
    let env = Env::new();
    env.record(&env.project_root);
    let lock_path = env.rimz_home().join("loops/task-edit.lock");
    let held = rimz::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
    let mut child = env
        .rimz()
        .args([
            "loop",
            "add",
            "contested",
            "--cron",
            "0 * * * *",
            "--",
            "true",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let wait = crate::common::wait_for_child_on_lock(
        &mut child,
        &lock_path,
        std::time::Duration::from_secs(15),
    );
    let exited_under_lock = match wait {
        Ok(None) => child.try_wait().unwrap(),
        Ok(Some(status)) => Some(status),
        Err(_) => None,
    };
    let project_config = env.project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(project_config.parent().unwrap()).unwrap();
    std::fs::write(
        &project_config,
        "[tasks.contested]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n",
    )
    .unwrap();
    drop(held);
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        matches!(wait, Ok(None)) && exited_under_lock.is_none(),
        "durable `loop add` finished under a held edit lock (wait={wait:?}, \
         exited={exited_under_lock:?})\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        !output.status.success() && stderr.contains("loop task `contested` is project-owned"),
        "durable `loop add` read a stale catalog before the edit lock and ignored the project \
         task\nstatus: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status
    );
    let loop_toml = std::fs::read_to_string(loop_config_path(&env)).unwrap_or_default();
    assert!(
        !loop_toml.contains("[tasks.contested]"),
        "refused machine add still wrote loop.toml: {loop_toml}"
    );
}

#[cfg(unix)]
use crate::common::{
    path_with_front, trust_codex_preflight_hooks, trust_codex_project, write_fake_login_shell,
    write_path_shim,
};

#[test]
fn condition_tick_observes_board_and_records_evidence() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    let scope = env.home_root.join("condition-scope");
    assert!(git_ok(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "condition-scope",
            scope.to_str().unwrap()
        ]
    ));
    let root_board = env.project_root.join(".rimz/team/blackboard.md");
    let board = scope.join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(root_board.parent().unwrap()).unwrap();
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&root_board, "Stage: Review\n").unwrap();
    std::fs::write(&board, "Stage: Done\n").unwrap();
    let receipt = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "ready",
            "--when",
            "team.stage=Done",
            "--root",
            scope.to_str().unwrap(),
            "--",
            "true",
        ],
    );
    assert!(
        receipt.contains(&format!(
            "scope: {}",
            canonical(&env.project_root).display()
        )),
        "{receipt}"
    );
    assert!(
        receipt.contains(&format!(
            "note: runs at the project root {}, not {}",
            canonical(&env.project_root).display(),
            canonical(&scope).display()
        )),
        "{receipt}"
    );
    assert!(
        receipt.contains("waiting · team.stage: Review"),
        "{receipt}"
    );
    let instances = read_loop_instances(&env);
    assert_eq!(instances.0["ready"].dir, None);
    assert_eq!(instances.0["ready"].run_dir(), canonical(&env.project_root));
    assert!(!instances.0["ready"].repeat);
    loop_ok(&env, &["loop", "tick"]);
    let armed = rimz::harness::schedule::last_stamps(&env.runtime_paths());
    assert!(armed.contains_key(task_id(&env, "ready").as_str()));
    loop_ok(&env, &["loop", "tick"]);
    assert_eq!(
        rimz::harness::schedule::last_stamps(&env.runtime_paths()),
        armed
    );
    assert!(read_loop_run_records(&env).is_empty());
    let listing = loop_ok(&env, &["loop", "list"]);
    assert!(listing.contains("when team.stage=Done"), "{listing}");
    let shown = loop_ok(&env, &["loop", "show", "ready"]);
    assert!(
        shown.contains("ready · ⊘ no room\n")
            && shown.contains("when team.stage=Done")
            && shown.contains("team.stage=Done   · Review"),
        "{shown}"
    );
    std::fs::write(&root_board, "Stage: Done\n").unwrap();
    std::fs::write(&board, "Stage: Review\n").unwrap();
    loop_ok(&env, &["loop", "tick"]);
    wait_for_loop_run_records(&env, "ready record and once-instance removal", |records| {
        !records.is_empty() && !read_loop_instances(&env).0.contains_key("ready")
    });
    assert_eq!(
        wait_for_loop_report(&env, "ready").result,
        LoopRunResult::Completed
    );
    // The spent one-shot's one row is its run's report, which carries the evidence the fire
    // sealed into the run.
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    let condition = records[0].condition.clone().unwrap();
    assert_eq!(condition.when, "team.stage=Done");
    assert_eq!(condition.readings["team.stage"].as_deref(), Some("Done"));
    assert!(!read_loop_instances(&env).0.contains_key("ready"));
}

/// A successful forge probe stamp that no fire stamp in a test postdates, so the room cache's
/// readings stay fresh under the loop condition floor.
fn fresh_probe_ms() -> i64 {
    Timestamp::now().as_millisecond() + 3_600_000
}

#[test]
fn queue_condition_selects_a_dequeued_open_pr_from_the_room_cache() {
    let env = Env::new();
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "queue",
    );
    let write_open = |facts: serde_json::Value| {
        std::fs::create_dir_all(runtime.lane_path("pr-state.json").parent().unwrap()).unwrap();
        std::fs::write(
            runtime.lane_path("pr-state.json"),
            json!({
                "branch_ci": {},
                "path_repos": {env.project_root.to_string_lossy().to_string(): "repo"},
                "repos": {"repo": {"ok": true, "refreshed_at_ms": fresh_probe_ms()}},
                "states": {env.project_root.to_string_lossy().to_string(): {
                    "state": "open", "number": 91, "open": facts,
                }},
            })
            .to_string(),
        )
        .unwrap();
    };
    write_open(json!({"head": "head-a", "base": "main", "queue": {
        "state": "dequeued", "at": "2026-10-03T12:46:03Z",
        "reason": "failed_checks", "commit": "queue-a",
    }}));
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "requeue",
            "--when",
            "pr=open && pr.queue=dequeued",
            "--repeat",
            "--",
            "true",
        ],
    );
    let show = loop_ok(&env, &["loop", "show", "requeue"]);
    for term in ["pr=open", "pr.queue=dequeued"] {
        let line = show
            .lines()
            .find(|line| line.trim_start().starts_with(term))
            .unwrap_or_else(|| panic!("{show}"));
        assert!(line.contains('✓'), "{show}");
    }
    assert!(show.contains("dequeued"), "{show}");

    // A re-armed PR waiting to enter the queue reads armed, not none.
    for (facts, reading) in [
        (
            json!({"head": "head-a", "base": "main", "auto_merge": true,
                "queue": {"state": "queued", "at": "2026-10-03T13:00:00Z"}}),
            "queued",
        ),
        (
            json!({"head": "head-a", "base": "main", "auto_merge": true}),
            "armed",
        ),
    ] {
        write_open(facts);
        let show = loop_ok(&env, &["loop", "show", "requeue"]);
        let line = show
            .lines()
            .find(|line| line.trim_start().starts_with("pr.queue=dequeued"))
            .unwrap_or_else(|| panic!("{show}"));
        assert!(line.ends_with(reading) && !line.contains('✓'), "{show}");
    }
}

#[test]
fn condition_add_refuses_invalid_predicates_and_options() {
    let env = Env::new();
    for (flags, expected) in [
        (
            vec!["--when", "wat=yes"],
            "team.stage, ci, pr, pr.queue, pr.mergeable, pr.review, window.5h.left, window.7d.left",
        ),
        (
            vec!["--when", "window.5h.left>=40"],
            "name it with --provider <kind>",
        ),
        (
            vec!["--when", "team.stage=Missing"],
            "no team defines stage Missing; stages: Done",
        ),
        (vec!["--for", "30m"], "--when"),
        (
            vec!["--project", "--when", "ci=passed"],
            "--project tasks must repeat: a repository cannot delete its own one-shot row; set --cron, or --repeat beside --when",
        ),
    ] {
        let output = env
            .rimz()
            .args(["loop", "add", "bad"])
            .args(flags)
            .args(["--", "true"])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(error.contains(expected), "expected {expected}: {error}");
    }
    let receipt = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "known",
            "--when",
            "ci!=failed",
            "--repeat",
            "--",
            "true",
        ],
    );
    assert!(receipt.contains("trigger: when ci!=failed"), "{receipt}");
}

#[test]
fn paused_fanout_keeps_hold_and_fired_state() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    loop_ok(&env, &["worktree", "new", "lane"]);
    let owned = rimz::worktree::discover_owned(&env.project_root).unwrap();
    assert_eq!(owned.len(), 1);
    std::fs::create_dir_all(owned[0].path.join(".rimz/team")).unwrap();
    std::fs::write(
        owned[0].path.join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    write_loop_config(
        &env,
        &format!(
            "[tasks.resident]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\nonce-per-checkout = true\neach-worktree = true\nwhen = [\"team.stage=Done\"]\nfor = \"30m\"\n",
            env.project_root.to_str().unwrap()
        ),
    );
    // Bound before the first tick, as the pause below would bind it, so its stamps keep their key.
    seed_task(&env, &machine_task_key("resident"));
    loop_ok(&env, &["loop", "tick"]);
    loop_ok(&env, &["loop", "tick"]);
    let runtime = env.runtime_paths();
    let fire_path = runtime.lane_path("loop-fire.json");
    let when_path = runtime.lane_path("loop-when.json");
    let stamps = std::fs::read(&fire_path).unwrap();
    let mut states: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&when_path).unwrap()).unwrap();
    assert_eq!(states.as_object().unwrap().len(), 1);
    for fired in [false, true] {
        for state in states.as_object_mut().unwrap().values_mut() {
            state["fired"] = json!(fired);
        }
        std::fs::write(&when_path, serde_json::to_vec(&states).unwrap()).unwrap();
        loop_ok(&env, &["loop", "pause", "resident", "--for", "2h"]);
        loop_ok(&env, &["loop", "tick"]);
        assert_eq!(std::fs::read(&fire_path).unwrap(), stamps);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&when_path).unwrap())
                .unwrap(),
            states
        );
        loop_ok(&env, &["loop", "enable", "resident"]);
        loop_ok(&env, &["loop", "tick"]);
        assert_eq!(std::fs::read(&fire_path).unwrap(), stamps);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&when_path).unwrap())
                .unwrap(),
            states
        );
    }
}

#[cfg(unix)]
#[test]
fn resident_show_summarizes_worktree_conditions() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    write_loop_config(
        &env,
        &format!(
            "[tasks.resident]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\nonce-per-checkout = true\neach-worktree = true\nwhen = [\"pr=open\"]\n",
            env.project_root
        ),
    );
    let summary = loop_ok(&env, &["loop", "show", "resident"]);
    assert!(summary.contains("WORKTREES (0 owned)"), "{summary}");
    assert!(!summary.contains("SUBSCRIPTIONS"), "{summary}");
}

#[test]
fn resident_show_survives_failed_worktree_discovery() {
    let env = Env::new();
    assert!(rimz::worktree::discover_owned(&env.project_root).is_err());
    write_loop_config(
        &env,
        &format!(
            "[tasks.resident]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\nonce-per-checkout = true\neach-worktree = true\nwhen = [\"team.stage=Done\"]\n",
            env.project_root
        ),
    );
    let shown = loop_ok(&env, &["loop", "show", "resident"]);
    assert!(
        shown.contains("WORKTREES\n  worktrees unavailable:"),
        "{shown}"
    );
    assert!(!shown.contains("0 owned"), "{shown}");
    let json = loop_ok(&env, &["loop", "show", "resident", "--json"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap()["worktrees"],
        json!([])
    );
}

#[test]
fn resident_show_survives_unavailable_worktree_runtime() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    write_loop_config(
        &env,
        &format!(
            "[tasks.resident]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\nonce-per-checkout = true\neach-worktree = true\nwhen = [\"team.stage=Done\"]\n",
            env.project_root
        ),
    );
    let runtime = env.runtime_root.join("x".repeat(120));
    let output = env
        .rimz()
        .args(["loop", "show", "resident"])
        .env("XDG_RUNTIME_DIR", &runtime)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(
        shown.contains("WORKTREES\n  worktrees unavailable:"),
        "{shown}"
    );
    assert!(!shown.contains("0 owned"), "{shown}");
    let output = env
        .rimz()
        .args(["loop", "show", "resident", "--json"])
        .env("XDG_RUNTIME_DIR", runtime)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["worktrees"],
        json!([])
    );
}

#[test]
fn resident_show_keeps_the_screen_on_room_catalog_failure() {
    let env = Env::new();
    let root = env.home_root.join("other-project");
    std::fs::create_dir(&root).unwrap();
    assert!(init_git_repo(&root));
    write_loop_config(
        &env,
        &format!(
            "[tasks.resident]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\nonce-per-checkout = true\neach-worktree = true\nwhen = [\"team.stage=Done\"]\n",
            root
        ),
    );
    let instances = env
        .state_path_for(&root)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(instances.parent().unwrap()).unwrap();
    std::fs::write(instances, "not json").unwrap();
    let json = env
        .rimz()
        .args(["loop", "show", "resident", "--json"])
        .output()
        .unwrap();
    let human = env
        .rimz()
        .args(["loop", "show", "resident"])
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&human.stdout);
    assert!(
        shown.contains("WORKTREES (0 owned)") && shown.contains("from ~/rimz-home/loop.toml"),
        "{human:?}"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap()["worktrees"],
        json!([])
    );
    for output in [&human, &json] {
        assert!(
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr).contains("loop-instances.json"),
            "an unreadable catalog fails both forms after they print: {output:?}"
        );
    }
}

#[test]
fn resident_inspector_reads_the_planners_checkout_clocks_without_writes() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    for name in ["holding", "ready", "waiting"] {
        loop_ok(&env, &["worktree", "new", name]);
    }
    let owned = rimz::worktree::discover_owned(&env.project_root).unwrap();
    for worktree in &owned {
        std::fs::create_dir_all(worktree.path.join(".rimz/team")).unwrap();
        std::fs::write(
            worktree.path.join(".rimz/team/blackboard.md"),
            if worktree.marker.name == "waiting" {
                "Stage: Review\n"
            } else {
                "Stage: Done\n"
            },
        )
        .unwrap();
    }
    let config = format!(
        "[tasks.resident]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\nonce-per-checkout = true\neach-worktree = true\nwhen = [\"team.stage=Done\"]\n",
        env.project_root
    );
    write_loop_config(&env, &format!("{config}for = \"3m\"\n"));
    loop_ok(&env, &["loop", "tick"]);
    loop_ok(&env, &["loop", "tick"]);
    let runtime = env.runtime_paths();
    let when_path = runtime.lane_path("loop-when.json");
    let mut clocks: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&when_path).unwrap()).unwrap();
    let now = jiff::Timestamp::now();
    for worktree in owned
        .iter()
        .filter(|worktree| worktree.marker.name != "waiting")
    {
        let checkout = rimz::utils::path::normalize_path_lexical(&worktree.marker.worktree_path);
        let key = serde_json::to_string(&("resident", checkout.to_string_lossy())).unwrap();
        assert!(clocks[&key].is_object(), "planner clock missing for {key}");
        clocks[&key]["since"] = json!(
            now.checked_sub(jiff::SignedDuration::from_secs(
                if worktree.marker.name == "holding" {
                    120
                } else {
                    180
                }
            ))
            .unwrap()
        );
    }
    let bytes = serde_json::to_vec(&clocks).unwrap();
    std::fs::write(&when_path, &bytes).unwrap();
    let shown = loop_ok(&env, &["loop", "show", "resident", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        shown["worktrees"]
            .as_array()
            .expect("inspected checkout rows")
            .len(),
        3
    );
    assert_eq!(shown["worktrees"][0]["state"], "holding");
    assert_eq!(shown["worktrees"][0]["hold_ms"], 180000);
    assert!(shown["worktrees"][0]["held_ms"].as_u64().unwrap() >= 120000);
    assert_eq!(shown["worktrees"][1]["state"], "ready");
    assert_eq!(shown["worktrees"][2]["short"], json!(["team.stage"]));
    assert_eq!(shown["worktrees"][2]["state"], "waiting");
    assert_eq!(shown["worktrees"][2]["readings"]["team.stage"], "Review");
    assert_eq!(
        std::fs::read(&when_path).unwrap(),
        bytes,
        "inspection must not update clocks"
    );
    std::fs::remove_file(&when_path).unwrap();
    let shown = loop_ok(&env, &["loop", "show", "resident", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        shown["worktrees"][0]["state"], "holding",
        "a true condition without a matching clock must start its hold"
    );
    assert_eq!(shown["worktrees"][0]["hold_ms"], 180000);
    assert_eq!(shown["worktrees"][0]["held_ms"], 0);
    assert!(
        shown["worktrees"][0]["since"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap()
            >= now
    );
    let summary = loop_ok(&env, &["loop", "show", "resident"]);
    assert_eq!(summary.matches("holding 0s/3m").count(), 2, "{summary}");
    assert!(
        !when_path.exists(),
        "inspection must not start a stored clock"
    );
    let mut stale = clocks;
    for clock in stale.as_object_mut().unwrap().values_mut() {
        clock["fingerprint"][0] = json!("team.stage=Review");
    }
    let stale = serde_json::to_vec(&stale).unwrap();
    std::fs::write(&when_path, &stale).unwrap();
    let shown = loop_ok(&env, &["loop", "show", "resident", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(shown["worktrees"][0]["state"], "holding");
    assert_eq!(shown["worktrees"][0]["held_ms"], 0);
    assert_eq!(std::fs::read(&when_path).unwrap(), stale);
    write_loop_config(&env, &config);
    let shown = loop_ok(&env, &["loop", "show", "resident", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(shown["worktrees"][0]["state"], "ready");
    assert_eq!(shown["worktrees"][1]["state"], "ready");
}

#[test]
fn resident_show_json_adds_unfolded_worktrees_and_keeps_existing_keys() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    loop_ok(&env, &["worktree", "new", "waiting"]);
    let owned = rimz::worktree::discover_owned(&env.project_root).unwrap();
    write_loop_config(
        &env,
        &format!(
            "[tasks.resident]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\nonce-per-checkout = true\neach-worktree = true\nwhen = [\"pr=open && ci=passed && team.stage=Done\"]\n",
            env.project_root
        ),
    );
    let raw = loop_ok(&env, &["loop", "show", "resident", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for key in ["task", "entry", "runs", "running"] {
        assert!(shown.get(key).is_some(), "existing key {key} must remain");
    }
    assert_eq!(
        shown["worktrees"]
            .as_array()
            .expect("additive worktrees array")
            .len(),
        1
    );
    assert_eq!(
        shown["worktrees"][0]["checkout"],
        rimz::utils::path::normalize_path_lexical(&owned[0].marker.worktree_path)
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(shown["worktrees"][0]["name"], "waiting");
    assert_eq!(shown["worktrees"][0]["state"], "unknown");
    assert_eq!(
        shown["worktrees"][0]["readings"],
        json!({"pr": null, "ci": null, "team.stage": null})
    );
    assert_eq!(
        shown["worktrees"][0]["short"],
        json!(["pr", "ci", "team.stage"])
    );
    let readings = raw.split("\"readings\"").last().unwrap();
    assert!(
        readings.find("\"pr\"").unwrap() < readings.find("\"ci\"").unwrap(),
        "readings must follow expression order: {raw}"
    );
    let all = loop_ok(&env, &["loop", "show", "resident", "--all"]);
    assert!(
        all.lines().any(|line| line.starts_with("  waiting ")),
        "{all}"
    );
    assert!(!all.contains("… 1 more waiting"), "{all}");
}

#[test]
fn agents_team_cwd_subdirectory_refuses_root_checkout_bindings() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    env.install_agent_hooks("codex");
    crate::common::write_definition(
        &env,
        "agents",
        "codex",
        "description: Codex base\ntools: [Read]",
        "Codex base.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "coder",
        "description: Coder\nharness: codex",
        "",
    );
    crate::common::write_repo_definition(
        &env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: coder, owns: [Build], signals: [{signal: ci.failed}]}",
        "Build.",
    );
    loop_ok(&env, &["trust", "grant"]);
    let cwd = env.project_root.join("docs");
    std::fs::create_dir(&cwd).unwrap();
    let output = env
        .rimz()
        .args(["agents", "forge", "--cwd"])
        .arg(&cwd)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("root checkout needs an explicit scope"),
        "{error}"
    );
}

#[test]
fn window_condition_waits_for_room_in_the_provider_window() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-window", "feature-loop");
    let resets = format!("resets {}", reset_minute(publish_claude_5h(&env, 92)));
    let output = calling_loop(&env, "sess-window")
        .args([
            "loop",
            "add",
            "roomy",
            "--provider",
            "claude",
            "--when",
            "window.5h.left >= 40",
            "--",
            "true",
        ])
        .output()
        .unwrap();
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        receipt.contains(&format!("now: waiting · window.5h.left: 8 ({resets})")),
        "{receipt}"
    );
    let show = loop_ok(&env, &["loop", "show", "roomy"]);
    let term = show
        .lines()
        .find(|line| line.starts_with("    window.5h.left>=40   "))
        .unwrap_or_else(|| panic!("{show}"));
    assert!(term.ends_with(&format!(" 8 ({resets})")), "{show}");
    let explain = env
        .rimz()
        .args([
            "loop",
            "explain",
            "--provider",
            "claude",
            "window.5h.left>=40",
        ])
        .output()
        .unwrap();
    let explain = String::from_utf8_lossy(&explain.stdout);
    assert!(
        explain.contains(&format!("  window.5h.left>=40   · 8 ({resets})\n")),
        "{explain}"
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "refill",
            "--provider",
            "claude",
            "--when",
            "window.5h.left >= 40",
            "--repeat",
            "--",
            "true",
        ],
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "drain",
            "--provider",
            "claude",
            "--when",
            "window.5h.left <= 4",
            "--",
            "true",
        ],
    );
    let list = loop_ok(&env, &["loop", "list"]);
    for (name, trigger) in [
        ("roomy", "when window.5h.left>=40"),
        ("refill", "when window.5h.left>=40"),
        ("drain", "when window.5h.left<=4"),
    ] {
        assert!(
            list.lines()
                .any(|line| line.contains(name) && line.contains(trigger)),
            "{name}: {list}"
        );
    }
    loop_ok(&env, &["loop", "tick"]);
    for name in ["roomy", "refill"] {
        let shown = loop_ok(&env, &["loop", "show", name]);
        assert!(shown.contains(&resets), "{name}: {shown}");
    }
    let drain_show = loop_ok(&env, &["loop", "show", "drain"]);
    assert!(
        !drain_show.contains("resets"),
        "a term waiting for the window to be spent names no reset: {drain_show}"
    );
    // `refill` would fire beside `roomy` once the window refills, and two
    // runners birthing one cold room race on its claim, so only `roomy` stays.
    loop_ok(&env, &["loop", "remove", "refill"]);
    loop_ok(&env, &["loop", "remove", "drain"]);
    let row = &read_loop_instances(&env).0["roomy"];
    assert_eq!(
        row.when.as_deref(),
        Some(&["window.5h.left >= 40".to_owned()][..]),
        "a command row stores its clauses as typed"
    );
    assert_eq!(row.provider, Some(AgentKind::new_unchecked("claude")));
    loop_ok(&env, &["loop", "tick"]);
    loop_ok(&env, &["loop", "tick"]);
    assert!(read_loop_run_records(&env).is_empty());
    publish_claude_5h(&env, 10);
    let explain = loop_ok(
        &env,
        &[
            "loop",
            "explain",
            "--provider",
            "claude",
            "window.5h.left>=40",
        ],
    );
    assert!(
        explain.contains("  window.5h.left>=40   ✓ 90\n"),
        "a met term names no reset: {explain}"
    );
    let list = loop_ok(&env, &["loop", "list"]);
    assert!(
        !list.contains("resets"),
        "a met window names no reset: {list}"
    );
    loop_ok(&env, &["loop", "tick"]);
    wait_for_loop_run_records(&env, "the fire and its spent row", |records| {
        !records.is_empty() && !read_loop_instances(&env).0.contains_key("roomy")
    });
    let condition = last_loop_record(&env).condition.unwrap();
    assert_eq!(condition.when, "window.5h.left>=40");
    assert_eq!(condition.readings["window.5h.left"].as_deref(), Some("90"));
    assert!(!read_loop_instances(&env).0.contains_key("roomy"));
}

#[test]
fn wildcard_team_binding_arms_at_root_and_delivers_across_worktrees() {
    let env = Env::new();
    env.record(&env.project_root);
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let cwd = env.home_root.join("feature-team");
    assert!(git_ok(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature-team",
            cwd.to_str().unwrap()
        ]
    ));
    env.install_agent_hooks("claude");
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ntools: [Read]",
        "Claude base.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "coder",
        "description: Coder\nharness: claude",
        "",
    );
    crate::common::write_repo_definition(
        &env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: coder\n    owns: [Build]\n    signals:\n      - signal: pr.conflicted\n        match: {branch: '*'}\n      - signal: team.stage\n        match: {team: '*', to: Done}",
        "Build.",
    );
    loop_ok(&env, &["trust", "grant"]);
    let launch = env.rimz().args(["teams", "forge"]).output().unwrap();
    let error = String::from_utf8_lossy(&launch.stderr);
    assert!(!error.contains("root checkout"), "{error}");
    assert!(
        !error.contains("no team, profile, or command named"),
        "{error}"
    );
    seed_team_signal_member(&env, &env.project_root, "sess-any", None);
    team_signal_hook(&env, &env.project_root, "sess-any", "SessionStart");
    let armed = read_loop_instances(&env);
    assert_eq!(armed.0.len(), 2, "launch stderr: {error}");
    for (name, matches) in [
        (
            "team-forge-feature-team-coder-pr-conflicted",
            BTreeMap::from([("branch".to_owned(), "*".to_owned())]),
        ),
        (
            "team-forge-feature-team-coder-team-stage",
            BTreeMap::from([
                ("team".to_owned(), "*".to_owned()),
                ("to".to_owned(), "Done".to_owned()),
            ]),
        ),
    ] {
        let entry = &armed.0[name];
        assert_eq!(
            entry.team.as_ref().unwrap().to_string(),
            "forge#feature-team"
        );
        assert_eq!(entry.matches.as_ref(), Some(&matches));
    }
    let listing = loop_ok(&env, &["loop", "list", "--all"]);
    assert_eq!(
        listing.matches("team forge#feature-team ·").count(),
        1,
        "{listing}"
    );
    assert!(
        listing.contains("pr.conflicted") && listing.contains("team.stage"),
        "{listing}"
    );
    team_signal_hook(&env, &env.project_root, "sess-any", "UserPromptSubmit");
    for payload in [
        json!({"path":cwd,"repo":"o/r","number":7}),
        json!({"branch":"feature-team","path":cwd,"repo":"o/r","number":7}),
    ] {
        let output = env
            .rimz()
            .current_dir(&cwd)
            .args([
                "events",
                "emit",
                "pr.conflicted",
                "--source",
                "forge",
                "--json",
                &payload.to_string(),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if payload.get("branch").is_none() {
            assert!(read_loop_run_records(&env).is_empty());
            assert!(env.store().list_pending_messages().unwrap().is_empty());
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(read_loop_run_records(&env).iter().any(|record| record.task
        == "team-forge-feature-team-coder-pr-conflicted"
        && record.result == LoopRunResult::Delivered));
    assert_pending_message(&env, "sess-any", "feature-team");
}

#[test]
fn team_signal_binding_registers_delivers_and_retires() {
    let env = Env::new();
    env.record(&env.project_root);
    let Some(cwd) = team_signal_fixture(&env) else {
        return;
    };
    seed_team_signal_member(&env, &cwd, "sess-team-coder", None);
    team_signal_hook(&env, &cwd, "sess-team-coder", "SessionStart");
    let audit = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let member = audit
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-team-coder")
        .unwrap();
    assert_eq!(
        member.launch_id.as_ref().unwrap().as_str(),
        "launch_sess-team-coder"
    );
    let armed = read_loop_instances(&env);
    assert_eq!(armed.0.len(), 1);
    let entry = &armed.0["team-forge-feature-team-coder-ci-failed"];
    assert_eq!(
        entry.team.as_ref().unwrap().to_string(),
        "forge#feature-team"
    );
    assert_eq!(entry.signal.as_deref(), Some("ci.failed"));
    // A binding's `team` makes it standing; no `repeat` is written.
    assert!(!entry.repeat && entry.deadline.is_none());
    assert_eq!(
        entry.matches.as_ref().unwrap()["path"],
        cwd.display().to_string()
    );
    assert_eq!(
        entry.wait.as_ref().unwrap().session.as_str(),
        "launch_sess-team-coder"
    );
    team_signal_hook(&env, &cwd, "sess-team-coder", "SessionStart");
    assert_eq!(read_loop_instances(&env), armed);
    team_signal_hook(&env, &cwd, "sess-team-coder", "UserPromptSubmit");
    loop_ok(&env, &["events", "emit", "deploy.done"]);
    assert!(env.store().list_pending_messages().unwrap().is_empty());
    assert!(read_loop_run_records(&env).is_empty());
    for (path, matching) in [(&env.project_root, false), (&cwd, true)] {
        loop_ok(
            &env,
            &[
                "events",
                "emit",
                "ci.failed",
                "--source",
                "forge",
                "--json",
                &json!({"path": path}).to_string(),
            ],
        );
        if !matching {
            assert!(env.store().list_pending_messages().unwrap().is_empty());
            assert!(read_loop_run_records(&env).is_empty());
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_pending_message(&env, "sess-team-coder", "ci.failed");
    assert_eq!(
        env.store().list_pending_messages().unwrap()[0].sender,
        rimz::store::message::MessageSender::Harness {
            notice: rimz::store::message::HarnessNotice::Signal,
        }
    );
    assert_eq!(last_loop_record(&env).result, LoopRunResult::Delivered);
    assert_eq!(read_loop_instances(&env), armed);
    team_signal_hook(&env, &cwd, "sess-team-coder", "SessionEnd");
    assert!(read_loop_instances(&env).0.is_empty());
}

#[test]
fn a_team_binding_stored_without_repeat_delivers_on_every_match_and_stays() {
    let env = Env::new();
    env.record(&env.project_root);
    let Some(cwd) = team_signal_fixture(&env) else {
        return;
    };
    seed_team_signal_member(&env, &cwd, "sess-old-binding", None);
    team_signal_hook(&env, &cwd, "sess-old-binding", "SessionStart");
    // The row as an older RimZ stored a standing binding: no `repeat`, no `once`.
    let name = "team-forge-feature-team-coder-ci-failed";
    let stored = rewrite_loop_instances(&env, |stored: &mut Tasks| {
        stored.0.get_mut(name).unwrap().repeat = false;
        stored.clone()
    });
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(loop_instances_path(&env)).unwrap()).unwrap();
    assert_eq!(
        raw[name]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["dir", "match", "root", "signal", "team", "wait"])
    );
    team_signal_hook(&env, &cwd, "sess-old-binding", "SessionStart");
    assert_eq!(read_loop_instances(&env), stored);
    team_signal_hook(&env, &cwd, "sess-old-binding", "UserPromptSubmit");
    for fire in 1..=2 {
        loop_ok(
            &env,
            &[
                "events",
                "emit",
                "ci.failed",
                "--source",
                "forge",
                "--json",
                &json!({"path": &cwd}).to_string(),
            ],
        );
        let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
        while read_loop_run_records(&env).len() < fire && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        // The runner appends its row before it releases its run lock, so the next signal waits
        // for it to exit, or it fires into the held lock and overlaps.
        #[cfg(target_os = "linux")]
        wait_for_loop_runs_to_exit(&env, name);
        let records = read_loop_run_records(&env);
        assert_eq!(
            records
                .iter()
                .map(|record| record.result)
                .collect::<Vec<_>>(),
            vec![LoopRunResult::Delivered; fire],
            "{records:?}"
        );
        assert_eq!(read_loop_instances(&env), stored, "after fire {fire}");
    }
}

#[test]
fn team_signal_registration_preserves_same_named_machine_configuration() {
    let env = Env::new();
    env.record(&env.project_root);
    let Some(cwd) = team_signal_fixture(&env) else {
        return;
    };
    let config = format!(
        "[tasks.team-forge-feature-team-coder-ci-failed]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\nroot = {:?}\n",
        env.project_root.display().to_string()
    );
    write_loop_config(&env, &config);
    seed_team_signal_member(&env, &cwd, "configured-session", None);
    let mut command = env.hook_command("claude");
    command
        .current_dir(&cwd)
        .env(rimz::harness::launch::ENV_AGENT_NAME, "configured-session")
        .env(rimz::workspace::ENV_CHANNEL, "feature-team");
    let output = env.spawn_payload(command, &json!({ "hook_event_name": "SessionStart", "session_id": "configured-session", "cwd": cwd }).to_string()).wait_with_output().unwrap();
    env.drain_hooks();
    assert!(output.status.success());
    assert_eq!(
        std::fs::read_to_string(loop_config_path(&env)).unwrap(),
        config
    );
    assert!(read_loop_instances(&env).0.is_empty());
    assert!(
        std::fs::read_to_string(env.store().paths().hook_drainer_log())
            .unwrap()
            .contains("configuration-owned"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn team_signal_slug_collisions_preserve_distinct_subscriptions() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    write_team_signal_config(&env);
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        r#"leader: coder
stages: [Build]
roles:
  - role: coder
    profile: worker
    owns: [Build]
    signals:
      - deploy.foo-bar
      - deploy.foo_bar
      - {signal: deploy.done, match: {target: first}}
      - {signal: deploy.done, match: {target: second}}
      - deploy.done-2
      - deploy.done-2-2"#,
        "Complete the work.",
    );
    seed_team_signal_member(&env, &env.project_root, "slug-session", None);
    team_signal_hook(&env, &env.project_root, "slug-session", "SessionStart");
    let tasks = read_loop_instances(&env);
    assert_eq!(tasks.0.len(), 6);
    assert_eq!(
        tasks
            .0
            .values()
            .map(|entry| (
                entry.signal.as_deref().unwrap(),
                entry
                    .matches
                    .as_ref()
                    .and_then(|matches| matches.get("target"))
                    .map(String::as_str),
            ))
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            ("deploy.foo-bar", None),
            ("deploy.foo_bar", None),
            ("deploy.done", Some("first")),
            ("deploy.done", Some("second")),
            ("deploy.done-2", None),
            ("deploy.done-2-2", None),
        ])
    );
    team_signal_hook(&env, &env.project_root, "slug-session", "SessionStart");
    assert_eq!(read_loop_instances(&env), tasks);
}

#[test]
fn team_signal_bindings_ignore_child_registration() {
    let env = Env::new();
    env.record(&env.project_root);
    let Some(cwd) = team_signal_fixture(&env) else {
        return;
    };
    seed_team_signal_member(&env, &cwd, "sess-team-child", Some("sess-parent"));
    team_signal_hook(&env, &cwd, "sess-team-child", "SessionStart");
    let audit = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let child = audit
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-team-child")
        .unwrap();
    assert!(child.parent_agent_id.is_some());
    assert!(read_loop_instances(&env).0.is_empty());
}

#[test]
fn team_signal_binding_resume_keeps_session_rows_separate() {
    let env = Env::new();
    env.record(&env.project_root);
    let Some(cwd) = team_signal_fixture(&env) else {
        return;
    };
    seed_team_signal_member(&env, &cwd, "sess-team-old", None);
    team_signal_hook(&env, &cwd, "sess-team-old", "SessionStart");
    seed_team_signal_member(&env, &cwd, "sess-team-new", None);
    team_signal_hook(&env, &cwd, "sess-team-new", "SessionStart");
    team_signal_hook(&env, &cwd, "sess-team-old", "SessionEnd");
    let armed = read_loop_instances(&env);
    assert_eq!(armed.0.len(), 1);
    assert_eq!(
        armed
            .0
            .values()
            .next()
            .unwrap()
            .wait
            .as_ref()
            .unwrap()
            .session
            .as_str(),
        "launch_sess-team-new"
    );
    team_signal_hook(&env, &cwd, "sess-team-new", "UserPromptSubmit");
    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "ci.failed",
            "--source",
            "forge",
            "--json",
            &json!({"path": cwd}).to_string(),
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_pending_message(&env, "sess-team-new", "ci.failed");
}

#[test]
fn team_idle_and_root_end_hooks_deliver_only_to_the_matching_instance() {
    for (signal, hook) in [("team.idle", "Stop"), ("team.ended", "SessionEnd")] {
        let env = Env::new();
        env.record(&env.project_root);
        let Some(cwd) = team_signal_fixture(&env) else {
            return;
        };
        register_running_agent(&env, "sess-team-observer", "main");
        seed_team_signal_member(&env, &cwd, "sess-team-member", None);
        team_signal_hook(&env, &cwd, "sess-team-member", "SessionStart");
        team_signal_hook(&env, &cwd, "sess-team-member", "UserPromptSubmit");
        for (name, instance) in [
            ("matching", "forge#feature-team"),
            ("sibling", "forge#sibling"),
        ] {
            seed_wait(
                &env,
                name,
                "sess-team-observer",
                "@claude#root",
                TaskEntry {
                    signal: Some(signal.to_owned()),
                    team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
                    matches: matching("instance", instance),
                    ..TaskEntry::default()
                },
            );
        }
        team_signal_hook(&env, &cwd, "sess-team-member", hook);
        let deadline = Instant::now() + Duration::from_secs(5);
        while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        let records = read_loop_run_records(&env);
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(records[0].result, LoopRunResult::Delivered);
        let evidence = records[0].signal.as_ref().unwrap();
        assert_eq!(evidence.name.as_str(), signal);
        assert_eq!(evidence.payload["instance"], "forge#feature-team");
        assert_pending_message(&env, "sess-team-observer", signal);
        let instances = read_loop_instances(&env);
        // A team binding stands past its delivery.
        assert!(instances.0.contains_key("matching") && instances.0.contains_key("sibling"));
    }
}

#[test]
fn team_signal_payload_handles_round_trip_beside_teamless_role_rivals() {
    let env = Env::new();
    env.record(&env.project_root);
    let Some(cwd) = team_signal_fixture(&env) else {
        return;
    };
    register_running_agent(&env, "sess-team-observer", "main");
    seed_team_signal_member(&env, &cwd, "sess-team-member", None);
    team_signal_hook(&env, &cwd, "sess-team-member", "SessionStart");
    team_signal_hook(&env, &cwd, "sess-team-member", "UserPromptSubmit");
    seed_agent_launch(
        &env,
        &env.project_root,
        "inline-coder",
        rimz::agents::LaunchParams {
            role: Some("coder".to_owned()),
            channel: Some("feature-team".to_owned()),
            ..Default::default()
        },
        Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "inline-coder",
            env.agent_owner_pid(),
            None,
        )),
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let mut rival = rimz::agents::AgentLifecycleObservation::new(
        Some("sess-inline-coder".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    rival.agent_name = Some("inline-coder".to_owned());
    env.store()
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "test",
            observation: &rival,
            spawned_subagents: &[],
        })
        .unwrap();
    seed_wait(
        &env,
        "matching",
        "sess-team-observer",
        "@claude#root",
        TaskEntry {
            signal: Some("team.idle".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            matches: matching("instance", "forge#feature-team"),
            ..TaskEntry::default()
        },
    );
    team_signal_hook(&env, &cwd, "sess-team-member", "Stop");
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].result, LoopRunResult::Delivered);
    let signal = records[0].signal.as_ref().unwrap();
    assert_eq!(signal.name.as_str(), "team.idle");
    assert_eq!(signal.payload["members"].as_array().unwrap().len(), 1);
    let snapshot = env.store().snapshot_cached().unwrap();
    assert!(
        rimz::address::addressable_agents(&snapshot)
            .iter()
            .any(|agent| agent.agent_id.as_str() == "sess-inline-coder"),
        "{:?}",
        snapshot.agents
    );
    for handle in [
        &signal.payload["member"],
        &signal.payload["members"][0]["handle"],
    ] {
        let handle = handle.as_str().unwrap();
        let resolved = rimz::address::resolve_one(
            &snapshot,
            handle,
            None,
            &rimz::address::AddressContext {
                channel: Some("feature-team".parse().unwrap()),
                origin: rimz::address::ChannelOrigin::Explicit,
            },
        );
        assert_eq!(
            resolved.map(|agent| (agent.kind.as_str(), agent.agent_id.as_str())),
            Ok(("claude", "sess-team-member")),
            "{handle}"
        );
    }
}

#[test]
fn team_signal_launch_refuses_root_before_side_effects() {
    let env = Env::new();
    env.record(&env.project_root);
    write_team_signal_config(&env);
    let before = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let (_, error) = loop_fail(&env, &["teams", "forge"]);
    assert!(
        error.contains("team `forge` role `coder` signal binding 1"),
        "{error}"
    );
    assert!(
        error.contains("root checkout needs an explicit scope"),
        "{error}"
    );
    assert!(error.contains("launch with -w"), "{error}");
    assert_eq!(
        env.store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents,
        before.agents
    );
    assert!(read_loop_instances(&env).0.is_empty());
    assert!(!env.project_root.join(".worktrees").exists());
}

fn write_team_signal_config(env: &Env) {
    crate::common::write_definition(
        env,
        "agents",
        "claude",
        "description: Claude base",
        "Follow instructions.",
    );
    crate::common::write_definition(
        env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: worker, owns: [Build], signals: [ci.failed]}\n  - {role: reviewer, profile: worker, signals: [deploy.done]}",
        "Complete the work.",
    );
}

fn team_signal_fixture(env: &Env) -> Option<std::path::PathBuf> {
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return None;
    }
    let cwd = env.home_root.join("feature-team");
    assert!(git_ok(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature-team",
            cwd.to_str().unwrap()
        ]
    ));
    env.install_agent_hooks("claude");
    write_team_signal_config(env);
    Some(cwd)
}

fn seed_team_signal_member(env: &Env, cwd: &Path, session: &str, parent: Option<&str>) {
    seed_agent_launch(
        env,
        cwd,
        session,
        rimz::agents::LaunchParams {
            team: Some("forge".to_owned()),
            role: Some("coder".to_owned()),
            channel: Some("feature-team".to_owned()),
            parent_agent_id: parent.map(AgentSessionId::from),
            parent_agent_kind: parent.map(|_| AgentKind::new_unchecked("claude")),
            launch_depth: parent.map(|_| 1),
            ..Default::default()
        },
        None,
    );
}

fn seed_agent_launch(
    env: &Env,
    cwd: &Path,
    session: &str,
    mut launch: rimz::agents::LaunchParams,
    runtime_owner: Option<rimz::pane::RuntimeOwner>,
) {
    // A launch event carries the lane its stamp means at `cwd`.
    if let Some(stamp) = launch.channel.take() {
        launch.lane = Some(crate::common::wait::stamped_lane(env, cwd, &stamp));
    }
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(format!("launch_{session}")),
                launch_id: Some(AgentSessionId::from(format!("launch_{session}"))),
                agent_name: session.to_owned(),
                agent_name_explicit: true,
                launch,
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner,
                worktree_path: Some(cwd.display().to_string()),
                worktree_branch: Some("feature-team".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
}

fn team_signal_hook(env: &Env, cwd: &Path, session: &str, event: &str) {
    let mut command = env.hook_command("claude");
    command
        .current_dir(cwd)
        .env(rimz::harness::launch::ENV_AGENT_NAME, session)
        .env(rimz::workspace::ENV_CHANNEL, "feature-team");
    let payload =
        json!({"hook_event_name": event, "session_id": session, "cwd": cwd, "prompt": "work"})
            .to_string();
    let output = env
        .spawn_payload(command, &payload)
        .wait_with_output()
        .unwrap();
    env.drain_hooks();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("failed to arm team"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn loop_one_shots_store_an_absolute_instant() {
    let env = Env::new();
    env.record(&env.project_root);
    let before = jiff::Timestamp::now();
    for (name, trigger) in [
        ("later", ["--at", "3d"]),
        ("weekly", ["--at", "fri 09:30"]),
        ("dated", ["--at", "2099-01-02 03:04"]),
    ] {
        let out = loop_ok(
            &env,
            &["loop", "add", name, trigger[0], trigger[1], "--", "true"],
        );
        let entry = &read_loop_instances(&env).0[name];
        assert!(entry.cron.is_none(), "{name}: {entry:?}");
        let fire_at = entry.fire_at.expect("a one-shot stores fire-at");
        assert!(fire_at > before, "{name}: {fire_at}");
        assert!(out.contains("trigger: fires once at 20"), "{name}: {out}");
    }
    let later = read_loop_instances(&env).0["later"].fire_at.unwrap();
    let three_days = jiff::SignedDuration::from_secs(3 * 86_400);
    assert!(
        later >= before.checked_add(three_days).unwrap() && later.as_second() % 60 == 0,
        "{later}"
    );
    let (_, error) = loop_fail(
        &env,
        &[
            "loop",
            "add",
            "past",
            "--at",
            "2001-01-02 03:04",
            "--",
            "true",
        ],
    );
    assert!(error.contains("in the past"), "{error}");
    let conflict = env
        .rimz()
        .args([
            "loop",
            "add",
            "weekly",
            "--cron",
            "0 * * * *",
            "--at",
            "fri 09:30",
            "--",
            "true",
        ])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&conflict.stderr);
    assert_eq!(conflict.status.code(), Some(2), "{error}");
    assert!(
        error.contains("the argument '--cron <CRON>' cannot be used with '--at <AT>'"),
        "{error}"
    );
}

#[test]
fn signal_siblings_keep_bindings_and_a_match_delivers_to_each() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-signal-lifetimes", "feature-loop");
    seed_wait(
        &env,
        "standing",
        "sess-signal-lifetimes",
        "@claude",
        TaskEntry {
            signal: Some("deploy.done".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            matches: matching("branch", "feature-loop"),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    let instances = rewrite_loop_instances(&env, |instances: &mut Tasks| {
        let mut once = instances.0["standing"].clone();
        once.repeat = false;
        instances.0.insert("once".to_owned(), once);
        instances.clone()
    });
    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "deploy.done",
            "--json",
            r#"{"branch":"sibling"}"#,
        ],
    );
    assert_eq!(read_loop_instances(&env), instances);
    assert!(read_loop_run_records(&env).is_empty());
    assert!(env.store().list_pending_messages().unwrap().is_empty());
    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "deploy.done",
            "--json",
            r#"{"branch":"feature-loop"}"#,
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 2, "{records:?}");
    assert!(
        records
            .iter()
            .all(|record| record.result == LoopRunResult::Delivered)
    );
    // A signal row is a team binding's, which stands past a fire with or without `repeat`.
    assert_eq!(read_loop_instances(&env), instances);
    let messages = env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages.iter().all(|message| message.sender
        == rimz::store::message::MessageSender::Harness {
            notice: rimz::store::message::HarnessNotice::Signal,
        }));
}

#[test]
fn session_end_hook_retires_all_own_deliveries_and_their_overlays() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-retire", "feature-loop");
    for (name, trigger) in [
        (
            "clock",
            TaskEntry {
                cron: Some("*/15 * * * *".to_owned()),
                ..TaskEntry::default()
            },
        ),
        (
            "signal",
            TaskEntry {
                signal: Some("deploy.done".to_owned()),
                team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
                repeat: true,
                ..TaskEntry::default()
            },
        ),
    ] {
        seed_wait(&env, name, "sess-retire", "@claude", trigger);
    }
    loop_ok(&env, &["loop", "disable", "clock"]);
    loop_ok(&env, &["loop", "pause", "signal", "--for", "2h"]);
    let sibling = rewrite_loop_instances(&env, |instances: &mut Tasks| {
        let mut sibling = instances.0["clock"].clone();
        sibling.wait.as_mut().unwrap().session = AgentSessionId::from("sess-retire-sibling");
        instances.0.insert("sibling".to_owned(), sibling.clone());
        sibling
    });
    write_loop_strikes(
        &env,
        &BTreeMap::from([
            (project_task_key(&env.project_root, "clock"), 2_u32),
            (project_task_key(&env.project_root, "signal"), 1),
        ]),
    );
    run_hook(
        &env,
        json!({"hook_event_name": "SessionEnd", "session_id": "sess-retire"}),
        &env.project_root,
    );
    assert_eq!(
        read_loop_instances(&env).0,
        BTreeMap::from([("sibling".to_owned(), sibling)])
    );
    for name in ["clock", "signal"] {
        let key = project_task_key(&env.project_root, name);
        assert!(!read_loop_arming(&env).contains_key(&key));
        assert!(!read_loop_strikes(&env).contains_key(&key));
    }
}

#[test]
fn non_hook_end_retires_matching_subscription_before_delivery() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-ended", "feature-loop");
    seed_wait(
        &env,
        "ended",
        "sess-ended",
        "@claude",
        TaskEntry {
            signal: Some("deploy.done".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            matches: matching("branch", "feature-loop"),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    register_running_agent(&env, "sess-live", "feature-loop");
    let live = rewrite_loop_instances(&env, |instances: &mut Tasks| {
        let mut live = instances.0["ended"].clone();
        live.wait.as_mut().unwrap().session = AgentSessionId::from("sess-live");
        instances.0.insert("live".to_owned(), live.clone());
        live
    });
    loop_ok(&env, &["loop", "enable", "ended"]);
    let key = project_task_key(&env.project_root, "ended");
    write_loop_strikes(&env, &BTreeMap::from([(key.clone(), 1_u32)]));
    stamp_session_ended(&env, "sess-ended");
    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "deploy.done",
            "--json",
            r#"{"branch":"feature-loop"}"#,
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].task, "live");
    assert_eq!(records[0].result, LoopRunResult::Delivered);
    assert_pending_message(&env, "sess-live", "deploy.done");
    assert_eq!(
        read_loop_instances(&env).0,
        BTreeMap::from([("live".to_owned(), live)])
    );
    assert!(!read_loop_arming(&env).contains_key(&key));
    assert!(!read_loop_strikes(&env).contains_key(&key));
}

/// The reported symptom: a listener whose family mostly fires siblings never
/// reaches the delivering path's liveness gate, so the sibling fire itself has
/// to refuse a durably ended target. A live sibling session and a target with no
/// agent row at all still record their skip — the latter stays gc's business.
#[test]
fn sibling_fire_retires_only_the_durably_ended_subscription() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-ended", "feature-loop");
    seed_wait(
        &env,
        "ended",
        "sess-ended",
        "@claude",
        TaskEntry {
            signal: Some("deploy.done".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    register_running_agent(&env, "sess-live", "feature-loop");
    let mut instances = rewrite_loop_instances(&env, |instances: &mut Tasks| {
        let template = instances.0["ended"].clone();
        for (name, session) in [("live", "sess-live"), ("absent", "sess-never-registered")] {
            let mut row = template.clone();
            row.wait.as_mut().unwrap().session = AgentSessionId::from(session);
            instances.0.insert(name.to_owned(), row);
        }
        instances.clone()
    });
    loop_ok(&env, &["loop", "enable", "ended"]);
    let key = project_task_key(&env.project_root, "ended");
    write_loop_strikes(&env, &BTreeMap::from([(key.clone(), 2_u32)]));
    stamp_session_ended(&env, "sess-ended");

    // Same family, different exact name: the skip branch, which returns before
    // the fire path's only liveness gate.
    loop_ok(&env, &["events", "emit", "deploy.started"]);

    let records = read_loop_run_records(&env);
    assert_eq!(
        records
            .iter()
            .map(|record| (record.task.as_str(), record.result))
            .collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            ("live", LoopRunResult::SignalSkipped),
            ("absent", LoopRunResult::SignalSkipped),
        ]),
        "{records:?}"
    );
    instances.0.remove("ended");
    assert_eq!(read_loop_instances(&env), instances);
    assert!(!read_loop_arming(&env).contains_key(&key));
    assert!(!read_loop_strikes(&env).contains_key(&key));
}

#[test]
fn other_session_hook_retires_non_hook_ended_subscription() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-ended", "feature-loop");
    seed_wait(
        &env,
        "ended",
        "sess-ended",
        "@claude",
        TaskEntry {
            signal: Some("deploy.done".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    register_running_agent(&env, "sess-live", "feature-loop");
    let live = rewrite_loop_instances(&env, |instances: &mut Tasks| {
        let mut live = instances.0["ended"].clone();
        live.wait.as_mut().unwrap().session = AgentSessionId::from("sess-live");
        instances.0.insert("live".to_owned(), live.clone());
        live
    });
    stamp_session_ended(&env, "sess-ended");
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-live"}),
        &env.project_root,
    );
    assert_eq!(
        read_loop_instances(&env).0,
        BTreeMap::from([("live".to_owned(), live)])
    );
}

#[test]
fn side_conversation_registration_hook_retires_ended_subscription() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-ended", "feature-loop");
    seed_wait(
        &env,
        "ended",
        "sess-ended",
        "@claude",
        TaskEntry {
            signal: Some("deploy.done".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    assert!(read_loop_instances(&env).0.contains_key("ended"));
    stamp_session_ended(&env, "sess-ended");
    run_agent_hook(
        &env,
        "codex",
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "codex-side",
            "source": "fork",
            "transcript_path": null,
        }),
        &env.project_root,
    );
    assert!(read_loop_instances(&env).0.is_empty());
}

/// The hook reconcile is a price every observation pays, so one whose commit
/// appends nothing must not pay it: nothing was published, the session reaper
/// never ran, and no end appeared that was not already there. A side
/// conversation's repeat hook is that case — the store returns before it stages
/// anything — and the next observation that does append still takes the row.
#[test]
fn repeat_side_conversation_hook_reconciles_nothing() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-ended", "feature-loop");
    seed_wait(
        &env,
        "ended",
        "sess-ended",
        "@claude",
        TaskEntry {
            signal: Some("deploy.done".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    let armed = read_loop_instances(&env);
    // A side conversation's first hook registers it, so that one does append.
    run_agent_hook(
        &env,
        "codex",
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "codex-side",
            "source": "fork",
            "transcript_path": null,
        }),
        &env.project_root,
    );
    stamp_session_ended(&env, "sess-ended");
    run_agent_hook(
        &env,
        "codex",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "codex-side",
            "transcript_path": null,
            "prompt": "a side question",
        }),
        &env.project_root,
    );
    assert_eq!(read_loop_instances(&env), armed);
    register_running_agent(&env, "sess-live", "feature-loop");
    assert!(read_loop_instances(&env).0.is_empty());
}

#[test]
fn revived_session_subscription_survives_matching_signal() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-revived", "feature-loop");
    seed_wait(
        &env,
        "revived",
        "sess-revived",
        "@claude",
        TaskEntry {
            signal: Some("deploy.done".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    let instances = read_loop_instances(&env);
    stamp_session_ended(&env, "sess-revived");
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-revived"}),
        &env.project_root,
    );
    loop_ok(&env, &["events", "emit", "deploy.done"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].task, "revived");
    assert_eq!(records[0].result, LoopRunResult::Delivered);
    assert_pending_message(&env, "sess-revived", "deploy.done");
    assert_eq!(read_loop_instances(&env), instances);
}

#[test]
fn same_task_name_in_two_rooms_does_not_collide() {
    let env = Env::new();
    let other = env.home_root.join("other-project");
    std::fs::create_dir(&other).expect("other project");
    for root in [&env.project_root, &other] {
        env.record(root);
        let output = env
            .rimz()
            .current_dir(root)
            .args(["loop", "add", "same", "--at", "07:00", "--", "true"])
            .output()
            .expect("add instance");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let other_path = env
        .state_path_for(&other)
        .root
        .join("records/loop-instances.json");
    let other_bytes = std::fs::read(&other_path).expect("other instances");
    let other_tasks: Tasks = serde_json::from_slice(&other_bytes).expect("tasks");
    assert_eq!(
        read_loop_instances(&env).0["same"].resolved_root(),
        env.project_root
    );
    assert_eq!(other_tasks.0["same"].resolved_root(), other);
    loop_ok(&env, &["loop", "disable", "same"]);
    let output = env
        .rimz()
        .current_dir(&other)
        .args(["loop", "enable", "same"])
        .output()
        .expect("enable other");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let arming = read_loop_arming(&env);
    assert!(!arming[&project_task_key(&env.project_root, "same")].enabled);
    assert!(
        arming
            .get(&project_task_key(&other, "same"))
            .is_none_or(|state| state.enabled)
    );
    loop_ok(&env, &["loop", "remove", "same"]);
    assert!(!read_loop_instances(&env).0.contains_key("same"));
    assert_eq!(
        std::fs::read(&other_path).expect("other unchanged"),
        other_bytes
    );
}

#[test]
fn loop_launched_logs_show_checkout_and_what_was_launched() {
    let env = Env::new();
    let mut record =
        LoopRunRecord::new("resident", LoopRunResult::Launched, LoopRunMode::Manual, 0);
    record.checkout = Some(env.project_root.join("lane"));
    record.target = Some("@spry-cargo".into());
    write_loop_run_records(&env, &[record]);
    let output = loop_ok(&env, &["loop", "logs", "resident"]);
    assert!(
        output.contains("checkout:") && output.contains("/lane"),
        "{output}"
    );
    assert!(output.contains("launched: @spry-cargo"), "{output}");
}

#[test]
fn loop_history_filters_workspace_and_keeps_legacy_records() {
    let env = Env::new();
    let records = [
        (None, "legacy-room"),
        (Some(env.project_root.clone()), "this-room"),
        (Some(env.home_root.join("other")), "foreign-room"),
    ]
    .map(|(root, message)| {
        let mut record =
            LoopRunRecord::new("history", LoopRunResult::Errored, LoopRunMode::Manual, 0);
        record.root = root;
        record.error = Some(message.to_owned());
        record
    });
    write_loop_run_records(&env, &records);
    {
        let output = loop_ok(&env, &["loop", "logs", "history"]);
        assert!(
            output.contains("legacy-room") && output.contains("this-room"),
            "{output}"
        );
        assert!(!output.contains("foreign-room"), "{output}");
    }
    for flags in [vec![], vec!["--json"]] {
        let output = env
            .rimz()
            .args(["loop", "show", "history"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr, retained_runs_refusal(&stderr, "history", 2));
    }
}

#[test]
fn external_tick_fires_a_machine_task_without_a_workspace_record() {
    if which::which("tmux").is_err() && which::which("zellij").is_err() {
        crate::common::skip("neither tmux nor zellij on PATH");
        return;
    }
    let env = Env::new();
    let marker = env.project_root.join("machine-tick-ran");
    write_loop_config(
        &env,
        &format!(
            "[tasks.machine-tick]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n",
            marker.display(),
            env.project_root.display(),
        ),
    );
    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    write_loop_fire_state(&env, BTreeMap::from([("machine-tick".to_owned(), prior)]));
    assert!(
        !env.state_path_for(&env.project_root)
            .workspace_record
            .exists()
    );
    assert!(!env.runtime_paths().shared_root.exists());

    assert!(tick_without_runner_leaves_state_absent(
        &env,
        &env.project_root
    ));
    loop_ok(&env, &["loop", "tick"]);

    wait_for_path(&marker);
    assert!(env.runtime_paths().shared_root.is_dir());
    assert!(
        env.state_path_for(&env.project_root)
            .workspace_record
            .exists()
    );
}

#[test]
fn external_tick_discovers_a_trusted_project_without_a_workspace_record() {
    if which::which("tmux").is_err() && which::which("zellij").is_err() {
        crate::common::skip("neither tmux nor zellij on PATH");
        return;
    }
    let env = Env::new();
    let project = env.home_root.join("never-roomed-project");
    std::fs::create_dir(&project).expect("project root");
    let marker = project.join("project-tick-ran");
    let output = env
        .rimz()
        .current_dir(&project)
        .args([
            "loop",
            "add",
            "project-tick",
            "--project",
            "--cron",
            "* * * * *",
            "--",
            "sh",
            "-c",
            &format!("touch {}", marker.display()),
        ])
        .output()
        .expect("add project loop");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        rimz::trust::is_item_granted_with_roots(
            &project,
            &env.rimz_home(),
            &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "project-tick"),
        )
        .expect("project trust")
    );
    assert!(!env.state_path_for(&project).workspace_record.exists());
    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    let mut arming = read_loop_arming(&env);
    arming
        .get_mut(&project_task_key(&project, "project-tick"))
        .expect("project arming")
        .at = Some(prior);
    write_loop_arming(&env, &arming);
    write_loop_fire_state_for_root(
        &env,
        &project,
        BTreeMap::from([("project-tick".to_owned(), prior)]),
    );

    assert!(tick_without_runner_leaves_state_absent(&env, &project));
    loop_ok(&env, &["loop", "tick"]);

    wait_for_path(&marker);
    assert!(env.state_path_for(&project).workspace_record.exists());
}

#[test]
fn external_tick_records_and_deduplicates_repo_task_failures_while_firing_healthy_siblings() {
    let env = Env::new();
    let project = env.home_root.join("broken-repo-tasks");
    std::fs::create_dir(&project).expect("project root");
    let healthy_config =
        "[tasks.idle]\ncron = \"0 0 1 1 *\"\nargs = [\"true\"]\ntimeout = \"1m\"\n";
    let with_one_refused = format!(
        "{healthy_config}\n[tasks.bad-one]\nwhen = [\"pr[x]=merged\"]\nargs = [\"true\"]\ntimeout = \"1m\"\n"
    );
    env.write_config(&project, &with_one_refused);
    loop_ok(
        &env,
        &["--root", project.to_str().unwrap(), "trust", "grant"],
    );

    let config_path = project.join(".rimz/config.toml");
    let state = env.state_path_for(&project);
    let diag_path =
        rimz::diag::DiagSink::under(state.root.clone(), state.workspace_id.clone(), "", None)
            .log_path()
            .expect("diag log path");
    let failure_marker = state.cache_dir.join("loop-project-task-failures.toml");

    let status_out = env
        .rimz()
        .args(["loop", "timer", "status"])
        .output()
        .expect("loop timer status");
    assert!(
        status_out.status.success(),
        "{}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    assert!(
        !diag_path.exists() && !failure_marker.exists(),
        "status reads must write neither diagnostic nor failure marker"
    );

    let read_failure_records = |path: &Path| -> Vec<serde_json::Value> {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|record| record["event"]["kind"] == "loop_project_tasks_failed")
            .collect()
    };

    loop_ok(&env, &["loop", "tick"]);

    let first = read_failure_records(&diag_path);
    assert_eq!(
        first.len(),
        1,
        "expected one record after first tick: {first:?}"
    );
    assert_eq!(first[0]["severity"], "warn", "{first:?}");
    assert_eq!(
        first[0]["event"]["project_root"],
        json!(canonical(&project)),
        "{first:?}"
    );
    assert!(
        first[0]["event"]["refused_rows"]["bad-one"]
            .as_str()
            .is_some_and(|detail| detail.contains("must repeat")),
        "{first:?}"
    );
    assert!(
        failure_marker.exists(),
        "expected timer marker at {}",
        failure_marker.display()
    );

    loop_ok(&env, &["loop", "tick"]);
    let second = read_failure_records(&diag_path);
    assert_eq!(
        second.len(),
        1,
        "unchanged failure must not append a second record: {second:?}"
    );

    let with_two_refused = format!(
        "{with_one_refused}\n[tasks.bad-two]\ncron = \"not a cron\"\nargs = [\"true\"]\ntimeout = \"1m\"\n"
    );
    std::fs::write(&config_path, &with_two_refused).expect("write two refused");
    loop_ok(&env, &["loop", "tick"]);
    let changed = read_failure_records(&diag_path);
    assert_eq!(
        changed.len(),
        2,
        "changed failure must append one new record: {changed:?}"
    );
    assert!(
        changed[1]["event"]["refused_rows"]["bad-one"].is_string()
            && changed[1]["event"]["refused_rows"]["bad-two"].is_string(),
        "{changed:?}"
    );

    std::fs::write(&config_path, healthy_config).expect("restore healthy config");
    loop_ok(&env, &["loop", "tick"]);
    assert!(
        !failure_marker.exists(),
        "clean load must clear failure marker"
    );
    assert_eq!(
        read_failure_records(&diag_path).len(),
        2,
        "clean load must not append a record"
    );

    std::fs::write(&config_path, &with_one_refused).expect("re-break config");
    loop_ok(&env, &["loop", "tick"]);
    assert_eq!(
        read_failure_records(&diag_path).len(),
        3,
        "recurrence after clean load must record again"
    );

    let broken_file_project = env.home_root.join("broken-toml-project");
    std::fs::create_dir(&broken_file_project).expect("broken toml project root");
    env.write_config(
        &broken_file_project,
        "[tasks.ok]\ncron = \"0 * * * *\"\nargs = [\"true\"]\ntimeout = \"1m\"\n",
    );
    loop_ok(
        &env,
        &[
            "--root",
            broken_file_project.to_str().unwrap(),
            "trust",
            "grant",
        ],
    );
    std::fs::write(
        broken_file_project.join(".rimz/config.toml"),
        "[tasks\nbroken = true\n",
    )
    .expect("corrupt config");
    let broken_state = env.state_path_for(&broken_file_project);
    let broken_diag = rimz::diag::DiagSink::under(
        broken_state.root.clone(),
        broken_state.workspace_id.clone(),
        "",
        None,
    )
    .log_path()
    .expect("broken diag log path");
    let broken_marker = broken_state
        .cache_dir
        .join("loop-project-task-failures.toml");

    loop_ok(&env, &["loop", "tick"]);
    let whole_file = read_failure_records(&broken_diag);
    assert_eq!(
        whole_file.len(),
        1,
        "whole-file load failure must record once: {whole_file:?}"
    );
    assert_eq!(
        whole_file[0]["event"]["project_root"],
        json!(canonical(&broken_file_project)),
        "{whole_file:?}"
    );
    assert!(
        whole_file[0]["event"]["load_error"]
            .as_str()
            .is_some_and(|detail| !detail.is_empty()),
        "{whole_file:?}"
    );
    assert!(broken_marker.exists());
    assert!(!broken_state.workspace_record.exists());

    loop_ok(&env, &["loop", "tick"]);
    assert_eq!(
        read_failure_records(&broken_diag).len(),
        1,
        "whole-file failure must deduplicate on next tick"
    );

    let doctor_out = env
        .rimz()
        .args([
            "--root",
            broken_file_project.to_str().unwrap(),
            "doctor",
            "--json",
        ])
        .output()
        .expect("doctor on pre-room broken project");
    assert!(
        doctor_out.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor_out.stderr)
    );
    let doctor_report: serde_json::Value =
        serde_json::from_slice(&doctor_out.stdout).expect("doctor json");
    let incidents = doctor_report["diagnostics"]["incidents"]
        .as_array()
        .unwrap_or_else(|| panic!("expected diagnostics incidents: {doctor_report}"));
    assert!(
        incidents
            .iter()
            .any(|incident| incident["kind"] == "loop_project_tasks_failed"),
        "doctor should read pre-room timer diagnostic: {doctor_report}"
    );

    if which::which("tmux").is_ok() || which::which("zellij").is_ok() {
        let sibling_project = env.home_root.join("sibling-fires-project");
        std::fs::create_dir(&sibling_project).expect("sibling project root");
        let ran_marker = sibling_project.join("healthy-sibling-ran");
        let output = env
            .rimz()
            .current_dir(&sibling_project)
            .args([
                "loop",
                "add",
                "good-tick",
                "--project",
                "--cron",
                "* * * * *",
                "--",
                "sh",
                "-c",
                &format!("touch {}", ran_marker.display()),
            ])
            .output()
            .expect("add healthy project task");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let prior = Timestamp::now() - SignedDuration::from_mins(2);
        let mut arming = read_loop_arming(&env);
        arming
            .get_mut(&project_task_key(&sibling_project, "good-tick"))
            .expect("good-tick arming")
            .at = Some(prior);
        write_loop_arming(&env, &arming);
        write_loop_fire_state_for_root(
            &env,
            &sibling_project,
            BTreeMap::from([("good-tick".to_owned(), prior)]),
        );
        let sibling_config = sibling_project.join(".rimz/config.toml");
        let base = std::fs::read_to_string(&sibling_config).expect("read sibling config");
        std::fs::write(
            &sibling_config,
            format!(
                "{base}\n[tasks.bad-sibling]\nwhen = [\"pr[x]=merged\"]\nargs = [\"true\"]\ntimeout = \"1m\"\n\n[tasks.sync]\ncron = \"0 * * * *\"\nargs = [\"true\"]\n"
            ),
        )
        .expect("write sibling refused row");
        loop_ok(
            &env,
            &[
                "--root",
                sibling_project.to_str().unwrap(),
                "trust",
                "grant",
            ],
        );

        loop_ok(&env, &["loop", "tick"]);
        wait_for_path(&ran_marker);
        let sibling_state = env.state_path_for(&sibling_project);
        let sibling_diag = rimz::diag::DiagSink::under(
            sibling_state.root.clone(),
            sibling_state.workspace_id.clone(),
            "",
            None,
        )
        .log_path()
        .expect("sibling diag log path");
        let sibling_records = read_failure_records(&sibling_diag);
        assert_eq!(
            sibling_records.len(),
            1,
            "sibling project should record refused row while firing healthy task: {sibling_records:?}"
        );
        assert!(
            sibling_records[0]["event"]["refused_rows"]["bad-sibling"]
                .as_str()
                .is_some_and(|detail| detail.contains("must repeat")),
            "{sibling_records:?}"
        );
        assert!(
            sibling_records[0]["event"]["refused_rows"]["sync"]
                .as_str()
                .is_some_and(|detail| detail.contains("timeout")),
            "{sibling_records:?}"
        );
    }
}

#[test]
fn malformed_instances_fail_reads_and_survive_adds() {
    let env = Env::new();
    let path = loop_instances_path(&env);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("workspace dir");
    std::fs::write(&path, b"not json").expect("instances");
    let (_, error) = loop_fail(&env, &["loop", "list"]);
    assert!(error.contains("loop-instances.json"), "{error}");
    loop_fail(&env, &["loop", "add", "new", "--at", "07:00", "--", "true"]);
    assert_eq!(std::fs::read(&path).expect("unchanged"), b"not json");
}

#[test]
fn instance_task_in_a_recorded_project_reaches_machine_wide_readers() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &["loop", "add", "nightly", "--at", "07:00", "--", "true"],
    );
    assert!(
        env.state_path_for(&env.project_root)
            .workspace_record
            .exists()
    );

    // Doctor reads instance tasks through the same enumeration the external
    // loop timer fires from.
    let output = env
        .rimz()
        .current_dir("/")
        .args(["doctor", "--json"])
        .output()
        .expect("rimz doctor");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"nightly\""), "{stdout}");
}

#[cfg(unix)]
#[test]
fn loop_birth_saves_shell_lookups_only_for_manual_fires_and_keeps_the_terminal_path() {
    use crate::common::CommandTimeoutExt;

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (kind, prior, verb) in [
        ("check", false, "run"),
        ("check", true, "run"),
        ("check-agent", true, "fire"),
        ("check-agent", true, "print"),
    ] {
        let env = Env::new();
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nshell = 'bash'\n",
        )
        .unwrap();
        env.install_agent_hooks("codex");
        trust_codex_preflight_hooks(&env);
        trust_codex_project(&env, &env.project_root);
        let agent_bin = crate::common::write_failing_agent_shim(&env, "codex", 1);
        let shell = write_fake_login_shell(&env, "bash", &[]);
        let hit = agent_bin.join("bash");
        std::os::unix::fs::symlink(&shell, &hit).unwrap();
        let path = env.state_path_for(&env.project_root).workspace_record;
        // A fire's command step runs on the saved PATH, so it holds the shell the fire must find.
        let terminal_path = path_with_front(&agent_bin).into_string().unwrap();
        if prior {
            env.record(&env.project_root);
            let mut record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            record["agent_shell"] = json!({"name": "bash", "path": "/previous/bash"});
            record["terminal_path"] = json!(terminal_path);
            std::fs::write(&path, record.to_string()).unwrap();
        }
        let effect = match kind {
            "check" => "args = ['true']\n".to_owned(),
            "check-agent" => format!(
                "args = {:?}\n",
                [
                    env.rimz_bin().to_str().unwrap(),
                    "--mux",
                    "zellij",
                    "agents",
                    "-p",
                    "codex",
                    "repair",
                    "--timeout",
                    "1s",
                ]
            ),
            _ => unreachable!(),
        };
        write_loop_config(
            &env,
            &format!(
                "[tasks.lookup]\nroot = {:?}\ncron = '0 * * * *'\ntimeout = '1m'\n{effect}",
                env.project_root,
            ),
        );
        let mut command = env.rimz();
        command.args(["--mux", "zellij"]);
        if verb == "print" {
            command.args(["agents", "-p", "codex", "repair", "--timeout", "1s"]);
        } else {
            command.args(["loop", verb, "lookup"]);
        }
        let output = command
            .env("PATH", path_with_front(&agent_bin))
            .env("SHELL", &shell)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("zellij.log"))
            .bounded_output_within(LOOP_RUNNER_DEADLINE)
            .unwrap();
        // A fire shows as its run in flight, its report, or a quiet fire's summary.
        let fired = !shown_runs(&env, "lookup").is_empty()
            || quiet_fires(&env, "lookup").is_some()
            || !read_loop_run_records(&env).is_empty();
        assert_eq!(fired, verb != "print", "{kind}/{prior}/{verb}: {output:?}");
        // The command runs in the fire's detached run; its own agent launch births the room there.
        if verb != "print" {
            wait_for_loop_report(&env, "lookup");
        }
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&path).unwrap_or_else(|error| panic!("{error}: {output:?}")),
        )
        .unwrap();
        actual.push((
            kind,
            prior,
            verb,
            record.get("agent_shell").cloned(),
            record.get("terminal_path").cloned(),
        ));
        // Neither a scheduled fire's detached start nor a supervised birth is a terminal's
        // entry, so the saved PATH stays as it was.
        expected.push((
            kind,
            prior,
            verb,
            (verb != "run").then(|| json!({"name": "bash", "path": hit})),
            prior.then(|| json!(terminal_path)),
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn external_tick_yields_a_root_with_a_fresh_sidebar() {
    let env = Env::new();
    env.record(&env.project_root);
    let record_path = env.state_path_for(&env.project_root).workspace_record;
    let record = std::fs::read(&record_path).unwrap();
    let marker = env.project_root.join("open-root-tick-ran");
    write_loop_config(
        &env,
        &format!(
            "[tasks.open-root]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n",
            marker.display(),
            env.project_root.display(),
        ),
    );
    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    write_loop_fire_state(&env, BTreeMap::from([("open-root".to_owned(), prior)]));
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(&runtime, MuxName::Tmux, "rimz-test", "sidebar");

    loop_ok(&env, &["loop", "tick"]);

    let stamps: BTreeMap<String, Timestamp> = serde_json::from_slice(
        &std::fs::read(runtime.lane_path("loop-fire.json")).expect("fire state"),
    )
    .expect("fire state json");
    assert_eq!(stamps.get("open-root"), Some(&prior));
    assert!(!marker.exists());

    loop_ok(&env, &["loop", "run", "open-root"]);
    wait_for_path(&marker);
    assert_eq!(std::fs::read(&record_path).unwrap(), record);
}

/// A shell fire's command carries its fire id, which names the task that fired.
#[test]
fn a_shell_fire_carries_a_fire_id_that_names_its_task() {
    let env = Env::new();
    env.record(&env.project_root);
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(&runtime, MuxName::Tmux, "rimz-test", "sidebar");
    let seen = env.project_root.join("fire-id");
    write_loop_config(
        &env,
        &format!(
            "[tasks.fire-env]\nargs = [\"sh\", \"-c\", \"printf %s \\\"$RIMZ_LOOP_FIRE\\\" > {0}.tmp && mv {0}.tmp {0}\"]\ntimeout = \"1m\"\nroot = \"{1}\"\ncron = \"0 * * * *\"\n",
            seen.display(),
            env.project_root.display(),
        ),
    );

    loop_ok(&env, &["loop", "run", "fire-env"]);
    wait_for_path(&seen);
    let fire = rimz::ids::FireId::parse(&std::fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(fire.task(), task_id(&env, "fire-env"));
}

/// An unreadable task record stops a fire with its path and fix, and `rimz doctor` reports
/// it; neither reads it as empty, so the file stays as it was.
#[test]
fn an_unreadable_task_record_stops_a_fire_and_shows_in_doctor() {
    let env = Env::new();
    env.record(&env.project_root);
    let ran = env.project_root.join("ran");
    write_loop_config(
        &env,
        &format!(
            "[tasks.held]\nargs = [\"touch\", \"{}\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"0 * * * *\"\n",
            ran.display(),
            env.project_root.display(),
        ),
    );
    let path = task_records_path(&env);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "not json").unwrap();
    let fix = format!(
        "move {} aside (every task then starts armed with no strikes)",
        path.display()
    );

    let (_, error) = loop_fail(&env, &["loop", "run", "held"]);
    assert!(error.contains(&path.display().to_string()), "{error}");
    assert!(!ran.exists());
    let doctor = env.rimz().args(["doctor"]).output().unwrap();
    let doctor = String::from_utf8_lossy(&doctor.stdout);
    assert!(doctor.contains("task record"), "{doctor}");
    assert!(doctor.contains(&fix), "{doctor}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
}

#[cfg(unix)]
#[test]
fn external_tick_refuses_when_the_systemd_user_manager_is_unreachable() {
    let env = Env::new();
    let shims = env.home_root.join("tick-shims");
    write_path_shim(&shims, "systemd-run", "exit 0");
    write_path_shim(
        &shims,
        "systemctl",
        "echo 'Failed to connect to bus: No medium found' >&2\nexit 1",
    );
    let marker = env.project_root.join("unreachable-bus-tick-ran");
    write_loop_config(
        &env,
        &format!(
            "[tasks.unreachable-bus]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n",
            marker.display(),
            env.project_root.display(),
        ),
    );
    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    write_loop_fire_state(
        &env,
        BTreeMap::from([("unreachable-bus".to_owned(), prior)]),
    );

    let output = env
        .rimz()
        .args(["loop", "tick"])
        .env("INVOCATION_ID", "fixture-timer-unit")
        .env("PATH", path_with_front(&shims))
        .output()
        .expect("rimz loop tick");

    assert!(
        !output.status.success(),
        "an unreachable user manager must refuse the tick"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Failed to connect to bus"), "{stderr}");
    assert!(stderr.contains("rimz loop timer install"), "{stderr}");
    assert!(!marker.exists());
    let stamps: BTreeMap<String, Timestamp> = serde_json::from_slice(
        &std::fs::read(env.runtime_paths().lane_path("loop-fire.json")).expect("fire state"),
    )
    .expect("fire state json");
    assert_eq!(stamps.get("unreachable-bus"), Some(&prior));
    assert!(read_loop_run_records(&env).is_empty());
}

#[test]
fn external_tick_records_a_spawn_failure_without_retrying_or_striking() {
    let env = Env::new();
    env.record(&env.project_root);
    write_loop_config(
        &env,
        &format!(
            "[tasks.missing-runner]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n",
            env.project_root.display(),
        ),
    );
    let prior = Timestamp::now() - SignedDuration::from_hours(2);
    write_loop_fire_state(&env, BTreeMap::from([("missing-runner".to_owned(), prior)]));
    let mut tick = env.rimz();
    tick.args(["loop", "tick"])
        .env("RIMZ_BIN", env.home_root.join("missing-rimz"));
    let output = tick.output().expect("rimz loop tick");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record.task, "missing-runner");
    let root = canonical(&env.project_root);
    assert_eq!(record.root.as_deref(), Some(root.as_path()));
    assert_eq!(record.result, LoopRunResult::StartFailed);
    assert_eq!(record.mode, Some(LoopRunMode::Scheduled));
    assert_eq!(record.duration_ms, None);
    assert!(record.error.as_ref().is_some_and(|error| !error.is_empty()));
    let logs = loop_ok(&env, &["loop", "logs", "missing-runner"]);
    assert!(logs.contains("start failed"), "{logs}");
    let show = loop_ok(&env, &["loop", "show", "missing-runner"]);
    assert!(show.contains("start failed"), "{show}");
    let fire_path = env.runtime_paths().lane_path("loop-fire.json");
    let stamps: BTreeMap<String, Timestamp> =
        serde_json::from_slice(&std::fs::read(&fire_path).expect("fire state"))
            .expect("fire state json");
    assert!(stamps["missing-runner"] > prior);
    assert!(read_loop_strikes(&env).is_empty());
    assert!(read_loop_arming(&env).is_empty());

    // The failed start's row bound the task, so each later pass keys the stamp by its id.
    let id = task_id(&env, "missing-runner").to_string();
    let mut stamp = stamps["missing-runner"];
    // A tick in a later minute than the stamp is the next scheduled fire, not a retry. Each such
    // fire moves the stamp into a later minute, so the loop ends at the first tick inside the
    // stamp's minute, and that tick must leave the rows and the stamp as they were.
    loop {
        let output = tick.output().expect("next rimz loop tick");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(read_loop_strikes(&env).is_empty());
        assert!(read_loop_arming(&env).is_empty());
        let rows = read_loop_run_records(&env);
        let after: BTreeMap<String, Timestamp> =
            serde_json::from_slice(&std::fs::read(&fire_path).expect("fire state"))
                .expect("fire state json");
        assert_eq!(after.keys().collect::<Vec<_>>(), [&id], "{after:?}");
        let fired_at = after[&id];
        if fired_at == stamp {
            assert_eq!(rows, records);
            break;
        }
        assert!(
            fired_at.as_second().div_euclid(60) > stamp.as_second().div_euclid(60),
            "fired again inside the minute of {stamp} at {fired_at}: {rows:?}"
        );
        let (fired, earlier) = rows.split_last().expect("the fire's row");
        assert_eq!(earlier, records.as_slice(), "{rows:?}");
        assert_eq!(
            (fired.task.as_str(), &fired.result, &fired.mode),
            (
                "missing-runner",
                &LoopRunResult::StartFailed,
                &Some(LoopRunMode::Scheduled)
            ),
            "{rows:?}"
        );
        stamp = fired_at;
        records = rows;
    }
}

fn write_fire_at_row(env: &Env, name: &str) {
    write_loop_instances(
        env,
        Tasks(BTreeMap::from([(
            name.into(),
            TaskEntry {
                root: env.project_root.clone(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                fire_at: Some(Timestamp::now() - SignedDuration::from_mins(30)),
                ..TaskEntry::default()
            },
        )])),
    );
}

fn tick_with_missing_runner(env: &Env) {
    let output = env
        .rimz()
        .args(["loop", "tick"])
        .env("RIMZ_BIN", env.home_root.join("missing-rimz"))
        .output()
        .expect("rimz loop tick");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn start_failures(env: &Env, name: &str) -> usize {
    read_loop_run_records(env)
        .iter()
        .filter(|record| record.task == name && record.result == LoopRunResult::StartFailed)
        .count()
}

/// A `fire-at` row whose runner never started keeps its row, is not dispatched
/// again within the five-minute grace, and is retried once the grace passes.
#[test]
fn external_tick_retries_a_fire_at_start_failure_after_the_grace() {
    let env = Env::new();
    env.record(&env.project_root);
    write_fire_at_row(&env, "stranded");

    tick_with_missing_runner(&env);
    assert_eq!(start_failures(&env, "stranded"), 1);
    assert!(read_loop_instances(&env).0.contains_key("stranded"));

    tick_with_missing_runner(&env);
    assert_eq!(start_failures(&env, "stranded"), 1, "within the grace");

    let stale = Timestamp::now() - SignedDuration::from_mins(6);
    write_loop_fire_state(&env, BTreeMap::from([("stranded".to_owned(), stale)]));
    tick_with_missing_runner(&env);
    assert_eq!(
        start_failures(&env, "stranded"),
        2,
        "retried past the grace"
    );
    assert!(read_loop_instances(&env).0.contains_key("stranded"));
    assert!(read_loop_strikes(&env).is_empty());
    assert!(read_loop_arming(&env).is_empty());
}

/// A scheduled runner that finds its `fire-at` row paused exits without a
/// record; the row waits and is dispatched again once live past the grace.
#[test]
fn a_paused_fire_at_runner_records_nothing_and_is_retried_once_live() {
    let env = Env::new();
    env.record(&env.project_root);
    write_fire_at_row(&env, "raced");
    loop_ok(&env, &["loop", "pause", "raced", "--for", "2h"]);

    loop_ok(&env, &["loop", "run", "raced"]);
    assert!(read_loop_run_records(&env).is_empty());
    assert!(read_loop_instances(&env).0.contains_key("raced"));

    let stale = Timestamp::now() - SignedDuration::from_mins(6);
    write_loop_fire_state(&env, BTreeMap::from([("raced".to_owned(), stale)]));
    tick_with_missing_runner(&env);
    assert_eq!(start_failures(&env, "raced"), 0, "carried while paused");

    loop_ok(&env, &["loop", "enable", "raced"]);
    tick_with_missing_runner(&env);
    assert_eq!(start_failures(&env, "raced"), 1, "dispatched once live");
    assert!(read_loop_instances(&env).0.contains_key("raced"));
}

#[cfg(unix)]
#[test]
fn external_tick_records_a_failed_scope_handoff() {
    let env = Env::new();
    env.record(&env.project_root);
    let shims = env.home_root.join("tick-shims");
    write_path_shim(&shims, "systemctl", "exit 0");
    write_path_shim(&shims, "systemd-run", "exit 1");
    write_loop_config(
        &env,
        &format!(
            "[tasks.failed-handoff]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n",
            env.project_root.display(),
        ),
    );
    let prior = Timestamp::now() - SignedDuration::from_hours(2);
    write_loop_fire_state(&env, BTreeMap::from([("failed-handoff".to_owned(), prior)]));

    let output = env
        .rimz()
        .args(["loop", "tick"])
        .env("INVOCATION_ID", "fixture-timer-unit")
        .env("PATH", path_with_front(&shims))
        .output()
        .expect("rimz loop tick");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record.task, "failed-handoff");
    assert_eq!(record.result, LoopRunResult::StartFailed);
    assert_eq!(record.mode, Some(LoopRunMode::Scheduled));
    let error = record.error.as_deref().expect("handoff failure reason");
    assert!(error.contains("scope hand-off"), "{error}");
    assert!(error.contains("no history row"), "{error}");
    let logs = loop_ok(&env, &["loop", "logs", "failed-handoff"]);
    assert!(logs.contains("start failed"), "{logs}");
    let stamps: BTreeMap<String, Timestamp> = serde_json::from_slice(
        &std::fs::read(env.runtime_paths().lane_path("loop-fire.json")).expect("fire state"),
    )
    .expect("fire state json");
    assert!(stamps["failed-handoff"] > prior);
}

#[cfg(unix)]
#[test]
fn external_tick_does_not_record_a_fast_run_as_a_failed_start() {
    let env = Env::new();
    env.record(&env.project_root);
    let shims = env.home_root.join("tick-shims");
    write_path_shim(&shims, "systemctl", "exit 0");
    write_path_shim(
        &shims,
        "systemd-run",
        "while [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = -- ]; then\n    shift\n    exec \"$@\"\n  fi\n  shift\ndone\nexit 1",
    );
    write_loop_config(
        &env,
        &format!(
            "[tasks.fast-run]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\ndeadline = \"1970-01-01T00:00:01Z\"\n",
            env.project_root.display(),
        ),
    );
    let prior = Timestamp::now() - SignedDuration::from_hours(2);
    write_loop_fire_state(&env, BTreeMap::from([("fast-run".to_owned(), prior)]));

    let output = env
        .rimz()
        .args(["loop", "tick"])
        .env("INVOCATION_ID", "fixture-timer-unit")
        .env("PATH", path_with_front(&shims))
        .output()
        .expect("rimz loop tick");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    wait_for_path(&loop_runs_path(&env));
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].task, "fast-run");
    let root = canonical(&env.project_root);
    assert_eq!(records[0].root.as_deref(), Some(root.as_path()));
    assert_eq!(records[0].result, LoopRunResult::Expired);
    assert_eq!(records[0].mode, Some(LoopRunMode::Scheduled));
    let logs = loop_ok(&env, &["loop", "logs", "fast-run"]);
    assert!(logs.contains("expired"), "{logs}");
    assert!(!logs.contains("start failed"), "{logs}");
}

#[cfg(unix)]
#[test]
fn external_tick_backfills_live_workflow_run_without_start_failed_or_redispatch() {
    let env = Env::new();
    env.record(&env.project_root);
    let root = canonical(&env.project_root);
    let outside = tempfile::tempdir().expect("outside dir");
    let outside_dir = canonical(outside.path());
    let shims = env.home_root.join("tick-shims");
    let count_path = env.home_root.join("systemd-run-spawns.log");
    write_path_shim(&shims, "systemctl", "exit 0");
    write_path_shim(
        &shims,
        "systemd-run",
        &format!(
            "printf '1\\n' >> '{}'\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = -- ]; then\n    shift\n    exec \"$@\"\n  fi\n  shift\ndone\nexit 1",
            count_path.display()
        ),
    );
    write_loop_config(
        &env,
        &format!(
            "[tasks.in-room-live]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\nonce-per-checkout = true\n\n[tasks.out-of-room-live]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ndir = \"{}\"\ncron = \"* * * * *\"\nonce-per-checkout = true\n",
            root.display(),
            root.display(),
            outside_dir.display(),
        ),
    );
    let state = env.state_path_for(&root);
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().expect("runtime dirs");
    let now = Timestamp::now();
    let mut expected_runs = BTreeMap::new();
    let mut initial_stamps = BTreeMap::new();
    let mut workflow_ticks = BTreeMap::new();
    let prior = now - SignedDuration::from_hours(2);
    for (name, checkout) in [
        ("in-room-live", root.clone()),
        ("out-of-room-live", outside_dir.clone()),
    ] {
        let task_id = seed_task(&env, &machine_task_key(name));
        let fire_id = rimz::ids::FireId::new(&task_id);
        let run = seeded_runs::record(
            "shell-task",
            &checkout,
            seeded_runs::task_starter(name, fire_id.clone()),
        );
        seeded_runs::seed(&state, &run);
        workflow_ticks.insert(run.id.clone(), now);
        expected_runs.insert(name, (task_id.clone(), checkout.clone(), run.id.clone()));
        initial_stamps.insert(task_id.to_string(), prior);
        let checkout_str = checkout.display().to_string();
        edit_task_records(&env, |tasks| {
            let record = tasks
                .get_mut(task_id.as_str())
                .expect("seeded task")
                .as_object_mut()
                .expect("record object");
            record.insert(
                "marks".to_owned(),
                json!({
                    checkout_str: {
                        "fire": fire_id,
                        "at": prior,
                        "once": true,
                        "scope": "worktree",
                        "kind": "shell",
                        "manual": false
                    }
                }),
            );
        });
    }
    write_loop_fire_state(&env, initial_stamps.clone());
    std::fs::write(
        runtime.lane_path("workflow-tick.json"),
        serde_json::to_vec(&workflow_ticks).expect("workflow tick json"),
    )
    .expect("write workflow-tick.json");
    std::fs::write(
        runtime.lane_path("loop-settle.json"),
        serde_json::to_vec(&Some(now)).expect("loop settle json"),
    )
    .expect("write loop-settle.json");

    let tick = || {
        let output = env
            .rimz()
            .args(["loop", "tick"])
            .env("INVOCATION_ID", "fixture-timer-unit")
            .env("PATH", path_with_front(&shims))
            .output()
            .expect("rimz loop tick");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    tick();
    assert!(
        read_loop_run_records(&env).is_empty(),
        "already-launched dead mark with live workflow run must not record start failed: {:?}",
        read_loop_run_records(&env)
    );
    let records = task_records(&env);
    for (name, (task_id, checkout, run_id)) in &expected_runs {
        let mark = records
            .get(task_id)
            .expect("task record")
            .marks
            .get(checkout)
            .expect("mark");
        assert_eq!(
            mark.run.as_ref(),
            Some(run_id),
            "{name} must backfill mark.run on first tick"
        );
        assert_eq!(
            mark.result, None,
            "{name} mark must stay open while run lives"
        );
    }

    let _ = std::fs::remove_file(&count_path);
    write_loop_fire_state(&env, initial_stamps.clone());
    tick();
    assert!(
        !count_path.exists(),
        "second due tick must not dispatch once mark.run is backfilled: {:?}",
        std::fs::read_to_string(&count_path)
    );
    assert!(read_loop_run_records(&env).is_empty());
    let stamps_after: BTreeMap<String, Timestamp> = serde_json::from_slice(
        &std::fs::read(env.runtime_paths().lane_path("loop-fire.json")).expect("fire state"),
    )
    .expect("fire state json");
    for (task_id, expected_stamp) in &initial_stamps {
        assert_eq!(
            stamps_after.get(task_id),
            Some(expected_stamp),
            "held cron stamp must be carried across the second tick"
        );
    }
}

#[test]
fn loop_watch_requires_a_terminal() {
    let env = Env::new();
    let output = env.rimz().args(["loop", "watch"]).output().unwrap();
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "error: `rimz loop watch` needs a terminal; use `rimz loop list` for one snapshot"
    );
    assert!(output.stdout.is_empty());

    let rejected = env
        .rimz()
        .args(["loop", "watch", "--hold"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("--hold"),
        "{}",
        String::from_utf8_lossy(&rejected.stderr)
    );
}

#[test]
fn loop_watch_refuses_without_an_open_room() {
    let env = Env::new();
    let (output, status) = loop_watch_pty(&env, false, true, &[]);
    let mut plain = anstream::StripStream::new(Vec::new());
    plain.write_all(output.as_bytes()).unwrap();
    assert_eq!(
        String::from_utf8(plain.into_inner()).unwrap().trim(),
        "error: `rimz loop watch` shows an open room's loops; start one with `rimz start`, or use `rimz loop list`"
    );
    assert_eq!(status, 1);
    assert!(!output.contains("\x1b[?1049h"), "{output}");
}

#[test]
fn loop_watch_pinned_room_paints_before_its_first_heartbeat() {
    let env = Env::new();
    let (output, _) = loop_watch_pty(
        &env,
        true,
        false,
        &["no loop tasks; add one with `rimz loop add …`"],
    );
    assert!(
        output.contains("no loop tasks") && output.contains("\x1b[J"),
        "{output}"
    );
    assert!(!output.contains("error:"), "{output}");
}

#[test]
fn loop_watch_reloads_tasks_without_reprobing_workspace() {
    let env = Env::new();
    seed_loop_watch_room(&env);
    let Some(real_git) = find_real_git() else {
        crate::common::skip("git not on PATH");
        return;
    };
    if !Command::new(&real_git)
        .args(["-C", env.project_root.to_str().expect("utf-8 project root")])
        .args(["init", "-q"])
        .status()
        .is_ok_and(|status| status.success())
    {
        crate::common::skip("git unavailable");
        return;
    }

    let bin_dir = env.home_root.join("git-trace-bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir git trace bin");
    std::os::unix::fs::symlink(
        crate::common::cargo_bin("git-trace", env!("CARGO_BIN_EXE_git-trace")),
        bin_dir.join("git"),
    )
    .expect("symlink git trace shim");
    let git_log = env.home_root.join("loop-watch-git.log");

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open loop watch pty");
    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.args(["loop", "watch"]);
    cmd.cwd(env.project_root.as_os_str());
    cmd.env("TERM", "xterm-256color");
    cmd.env("RIMZ_TEST_GIT_LOG", &git_log);
    cmd.env("RIMZ_TEST_REAL_GIT", &real_git);
    cmd.env("PATH", crate::common::path_with_front(&bin_dir));

    let mut child = pair.slave.spawn_command(cmd).expect("spawn loop watch");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("clone pty reader");
    let (startup_tx, startup_rx) = std::sync::mpsc::sync_channel(1);
    let (reload_tx, reload_rx) = std::sync::mpsc::sync_channel(1);
    let reader_thread = std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0; 4096];
        let mut terminal = vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0);
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 {
                break;
            }
            output.extend_from_slice(&buffer[..count]);
            terminal.process(&buffer[..count]);
            let frame = terminal.screen().contents();
            if frame.contains("no loop tasks; add one with `rimz loop add …`") {
                let _ = startup_tx.try_send(());
            }
            if frame.contains("watch-reloaded") && frame.contains("never fired") {
                let _ = reload_tx.try_send(());
            }
        }
        output
    });

    let startup = startup_rx.recv_timeout(Duration::from_secs(30));
    let exited_after_startup = child.try_wait().expect("poll loop watch");
    write_loop_config(
        &env,
        &format!(
            "[tasks.watch-reloaded]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n",
            env.project_root.display()
        ),
    );
    let reloaded = reload_rx.recv_timeout(Duration::from_secs(30));
    let exited_after_reload = child.try_wait().expect("poll loop watch");
    let exited_early = exited_after_startup.or(exited_after_reload);
    if exited_early.is_none() {
        child.kill().expect("terminate loop watch");
        let _ = child.wait().expect("reap loop watch");
    }
    drop(pair.master);
    let output =
        String::from_utf8_lossy(&reader_thread.join().expect("join pty reader")).into_owned();
    assert!(
        startup.is_ok() && reloaded.is_ok() && exited_early.is_none(),
        "loop watch exited or missed config reload: {exited_early:?}\n{output}"
    );

    let git_trace = std::fs::read_to_string(&git_log).expect("read loop watch git trace");
    // The fixture repo is unborn, so the combined probe falls back once.
    for probe in [
        "\trev-parse\t--show-toplevel\t--git-common-dir\t--abbrev-ref\tHEAD",
        "\trev-parse\t--show-toplevel\t--git-common-dir",
    ] {
        assert_eq!(
            git_trace
                .lines()
                .filter(|line| line.starts_with("git\t-C\t") && line.ends_with(probe))
                .count(),
            1,
            "workspace probe should run once: {probe}\n{git_trace}"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn loop_watch_follows_room_build() {
    use crate::common::builds::{RoomBuilds, executable};

    let env = Env::new();
    let builds = RoomBuilds::new(&env);
    seed_loop_watch_room(&env);
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(&builds.first);
    env.pin_pty_command(&mut command);
    command.args(["loop", "watch"]);
    command.cwd(env.project_root.as_os_str());
    command.env("TERM", "xterm-256color");
    command.env("RIMZ_TEST_SIDEBAR_RECORD_POLL_MS", "50");
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let pid = child.process_id().unwrap();
    let mut reader = pair.master.try_clone_reader().unwrap();
    let (startup_tx, startup_rx) = std::sync::mpsc::sync_channel(1);
    let (repaint_tx, repaint_rx) = std::sync::mpsc::sync_channel(1);
    let reader_thread = std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0; 4096];
        let mut terminal = vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0);
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 {
                break;
            }
            output.extend_from_slice(&buffer[..count]);
            terminal.process(&buffer[..count]);
            let frame = terminal.screen().contents();
            if frame.contains("no loop tasks; add one with `rimz loop add …`") {
                let _ = startup_tx.try_send(());
            }
            if frame.contains("after-build-move") && frame.contains("never fired") {
                let _ = repaint_tx.try_send(());
            }
        }
        output
    });
    let startup = startup_rx.recv_timeout(Duration::from_secs(15));
    builds.record(&env, &builds.second);
    let deadline = Instant::now() + Duration::from_secs(10);
    while executable(pid) != builds.second && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let moved = executable(pid) == builds.second;
    write_loop_config(
        &env,
        &format!(
            "[tasks.after-build-move]\nroot = {:?}\nargs = ['true']\ntimeout = '1m'\ncron = '*/15 * * * *'\n",
            env.project_root
        ),
    );
    let repainted = repaint_rx.recv_timeout(Duration::from_secs(15));
    let exited = child.try_wait().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(pair.master);
    let output = String::from_utf8_lossy(&reader_thread.join().unwrap()).into_owned();
    assert!(startup.is_ok(), "loop panel never painted: {output}");
    assert!(
        moved,
        "loop panel did not exec the recorded build: {output}"
    );
    assert!(
        repainted.is_ok() && exited.is_none(),
        "loop panel did not repaint: {output}"
    );
}

#[test]
fn emitted_signal_reaches_the_matching_wait_consumer() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("sess-signal-live"),
                launch_id: None,
                agent_name: "claude".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams::default(),
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("feature-signal".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    for signal in [
        rimz::agents::LifecycleSignal::Registered,
        rimz::agents::LifecycleSignal::TurnStarted { turn_id: None },
    ] {
        let mut observation = rimz::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-signal-live")),
            signal,
        );
        observation.agent_name = Some("claude".to_owned());
        env.store()
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    seed_wait(
        &env,
        "ci-wait",
        "sess-signal-live",
        "@claude",
        TaskEntry {
            signal: Some("deploy.finished".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            matches: matching("outcome", "failure"),
            prompt: Some("Inspect deployment".to_owned()),
            repeat: true,
            ..TaskEntry::default()
        },
    );

    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "deploy.finished",
            "--json",
            r#"{"outcome":"success"}"#,
        ],
    );
    assert!(read_loop_run_records(&env).is_empty());
    assert!(env.store().list_pending_messages().unwrap().is_empty());

    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "deploy.finished",
            "--json",
            r#"{"outcome":"failure"}"#,
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_loop_run_records(&env).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].result, LoopRunResult::Delivered);
    let signal = records[0].signal.as_ref().expect("signal forensics");
    assert_eq!(signal.name.as_str(), "deploy.finished");
    assert_eq!(signal.payload["outcome"], "failure");
    let message = &env.store().list_pending_messages().unwrap()[0];
    assert_eq!(records[0].message_id.as_ref(), Some(&message.message_id));
    assert_eq!(message.agent_id.as_str(), "sess-signal-live");
    assert_eq!(
        message.sender,
        rimz::store::message::MessageSender::Harness {
            notice: rimz::store::message::HarnessNotice::Signal,
        }
    );
    assert!(
        message.text.contains("Inspect deployment"),
        "{}",
        message.text
    );
    assert!(
        message
            .text
            .starts_with("waited on deploy.finished\nfired [ci-wait]\n"),
        "{}",
        message.text
    );
    assert_eq!(message.text.lines().nth(2), Some("outcome: failure"));
    assert!(message.text.ends_with("\n\nInspect deployment"));

    #[cfg(target_os = "linux")]
    wait_for_loop_runs_to_exit(&env, "ci-wait");
    let show = loop_ok(&env, &["loop", "show", "ci-wait"]);
    assert!(
        show.starts_with("ci-wait · ○ waiting\n")
            && show.contains("on deploy.finished [outcome=failure]")
            && show.contains("✓ delivered"),
        "{show}"
    );

    loop_ok(&env, &["loop", "disable", "ci-wait"]);
    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "deploy.finished",
            "--json",
            r#"{"outcome":"failure"}"#,
        ],
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(read_loop_run_records(&env).len(), 1);
    assert_eq!(env.store().list_pending_messages().unwrap().len(), 1);

    // A merge-queue rejection reaches its waiter with the reason and the
    // queue's own checks link; the sibling `pr.queued` is recorded skipped.
    seed_wait(
        &env,
        "queue-wait",
        "sess-signal-live",
        "@claude",
        TaskEntry {
            signal: Some("pr.dequeued".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            matches: matching("branch", "feature-signal"),
            prompt: Some("Fix the queue failure".to_owned()),
            repeat: true,
            ..TaskEntry::default()
        },
    );
    let queue_checks_url = "https://github.com/org/repo/commit/queue-a/checks";
    for (name, payload) in [
        (
            "pr.queued",
            json!({"branch": "feature-signal", "queued_at": "2026-10-03T12:28:46Z"}),
        ),
        (
            "pr.dequeued",
            json!({
                "branch": "feature-signal", "dequeued_at": "2026-10-03T12:46:03Z",
                "reason": "failed_checks", "queue_checks_url": queue_checks_url,
            }),
        ),
    ] {
        loop_ok(
            &env,
            &[
                "events",
                "emit",
                name,
                "--source",
                "forge",
                "--json",
                &payload.to_string(),
            ],
        );
    }
    wait_for_loop_run_records(&env, "queue-wait SignalSkipped then Delivered", |records| {
        records.len() == 3
    });
    let records = read_loop_run_records(&env);
    let queue_results: Vec<_> = records
        .iter()
        .filter(|record| record.task == "queue-wait")
        .map(|record| {
            let signal = record.signal.as_ref().expect("signal forensics");
            (signal.name.as_str(), record.result)
        })
        .collect();
    assert_eq!(
        queue_results,
        vec![
            ("pr.queued", LoopRunResult::SignalSkipped),
            ("pr.dequeued", LoopRunResult::Delivered),
        ],
        "{records:?}"
    );
    let messages = env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    // Substrings only: the body's layout around these two values is not this test's contract.
    let queue_message = messages
        .iter()
        .find(|message| message.text.contains("Fix the queue failure"))
        .unwrap_or_else(|| panic!("{messages:?}"));
    assert_eq!(queue_message.agent_id.as_str(), "sess-signal-live");
    for value in ["failed_checks", queue_checks_url] {
        assert!(queue_message.text.contains(value), "{}", queue_message.text);
    }
}

#[test]
fn lifecycle_signal_wakes_only_for_the_matching_agent_session() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "planner-session", "feature-planner");
    seed_wait(
        &env,
        "review-finished",
        "planner-session",
        "@claude",
        TaskEntry {
            signal: Some("agent.idle".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            matches: matching("session", "reviewer-session"),
            prompt: Some("review finished".to_owned()),
            repeat: true,
            ..TaskEntry::default()
        },
    );

    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "planner-session",
            "last_assistant_message": "planning done",
            "worktree_branch": "feature-planner",
        }),
        &env.project_root,
    );
    assert!(read_loop_run_records(&env).is_empty());
    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "planner-session",
            "prompt": "wait for review",
            "worktree_branch": "feature-planner",
        }),
        &env.project_root,
    );

    register_running_agent(&env, "reviewer-session", "feature-reviewer");
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "reviewer-session",
            "last_assistant_message": "review done",
            "worktree_branch": "feature-reviewer",
        }),
        &env.project_root,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while !read_loop_run_records(&env)
        .iter()
        .any(|record| record.result == LoopRunResult::Delivered)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0].result, LoopRunResult::SignalSkipped);
    assert_eq!(
        records[1]
            .signal
            .as_ref()
            .map(|signal| signal.name.as_str()),
        Some("agent.idle")
    );
    assert_pending_message(&env, "planner-session", "review finished");
}

#[test]
fn agent_budget_edits_and_views_use_local_day() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-budget", "feature-budget");
    let agent_id = AgentSessionId::from("sess-budget");
    let kind = AgentKind::new_unchecked("claude");

    for (value, expected_cap, disabled) in [
        ("10", Some(10.0), false),
        ("+5", Some(15.0), false),
        ("off", None, true),
    ] {
        loop_ok(
            &env,
            &["agents", "budget", "@claude", value, "--no-continue"],
        );
        let ledger = rimz::harness::budget::read_ledger(&env.runtime_paths(), &kind, &agent_id)
            .expect("budget ledger");
        assert_eq!(
            (ledger.effective_cap_usd(), ledger.disabled),
            (expected_cap, disabled)
        );
    }

    let mut context = rimz::agents::AgentContext::new("claude", Timestamp::now());
    context.cost = Some(rimz::agents::AgentCost {
        total_cost_usd: Some(50.0),
        ..rimz::agents::AgentCost::default()
    });
    let record = rimz::agents::context::record::AgentContextRecord::new(
        "claude",
        agent_id.as_str(),
        context,
    );
    rimz::store::agent_context::write_record(&env.runtime_paths(), &record)
        .expect("write cost sidecar");
    let mut ledger = BudgetLedger::new("20/day".parse().expect("budget"));
    ledger.day_baseline = Some(DayBaseline {
        date: jiff::civil::date(2026, 6, 1),
        cost_usd: 40.0,
    });
    write_ledger(&env.runtime_paths(), &kind, &agent_id, &ledger).expect("write budget ledger");

    for args in [
        &["agents", "budget", "@claude"][..],
        &["agents", "show", "@claude"][..],
    ] {
        let output = loop_ok(&env, args);
        assert!(output.contains("$10.00"), "rimz {args:?}: {output}");
    }

    // The budget view names its agent the way every other surface does: by the
    // handle the reader can type back, never by the session id behind it.
    let view = loop_ok(&env, &["agents", "budget", "@claude"]);
    assert!(
        view.contains("@claude#root · $10.00 of $20.00 day"),
        "budget view must print the handle: {view}"
    );
    assert!(
        !view.contains("sess-budget"),
        "budget view must not print the session id: {view}"
    );

    let show: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["agents", "show", "@claude", "--json"]))
            .expect("show JSON");
    let budget = &show["agent"]["budget"];
    assert_eq!(budget["cap"], "$20.00/day");
    assert_eq!(budget["spent_usd"], 10.0);
    assert_eq!(budget["parked"], false);
    assert_eq!(budget["park"], serde_json::Value::Null);
}

#[test]
fn agent_budget_plain_reports_json_and_overflow() {
    use assert_cmd::assert::OutputAssertExt;
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-budget", "feature-budget");
    let text = loop_ok(&env, &["agents", "budget", "@claude"]);
    insta::assert_snapshot!(text, @"@claude#root · no cap · set one: rimz agents tune @claude#root budget 5");
    let json = loop_ok(&env, &["agents", "budget", "@claude", "--json"]);
    insta::assert_json_snapshot!(serde_json::from_str::<serde_json::Value>(&json).unwrap(), @r#"
    {
      "agent": "@claude#root",
      "cap_usd": null,
      "parked": false,
      "source": "none",
      "spend_usd": null,
      "window": null
    }
    "#);
    let text = loop_ok(&env, &["agents", "budget", "@claude", "5"]);
    insta::assert_snapshot!(text, @"@claude#root · unknown spend of $5.00 session · not parked · source override · raise: rimz agents tune @claude#root budget +10 · lift: rimz agents tune @claude#root budget off");
    let kind = AgentKind::new_unchecked("claude");
    let id = AgentSessionId::from("sess-budget");
    let mut ledger = rimz::harness::budget::read_ledger(&env.runtime_paths(), &kind, &id).unwrap();
    ledger.parked = Some(rimz::harness::budget::BudgetParkStamp {
        at_cost: 5.0,
        at: Timestamp::now(),
    });
    write_ledger(&env.runtime_paths(), &kind, &id, &ledger).unwrap();
    let json = loop_ok(&env, &["agents", "budget", "@claude", "--json"]);
    insta::assert_json_snapshot!(serde_json::from_str::<serde_json::Value>(&json).unwrap(), @r#"
    {
      "agent": "@claude#root",
      "cap_usd": 5.0,
      "parked": true,
      "source": "override",
      "spend_usd": null,
      "window": "session"
    }
    "#);
    let text = loop_ok(&env, &["agents", "budget", "@claude"]);
    assert!(text.contains(" · parked · source override"));
    loop_ok(
        &env,
        &["agents", "budget", "@claude", "off", "--no-continue"],
    );
    assert!(
        rimz::harness::budget::read_ledger(&env.runtime_paths(), &kind, &id)
            .unwrap()
            .disabled
    );
    ledger.raised_cap_usd = Some(f64::MAX);
    write_ledger(&env.runtime_paths(), &kind, &id, &ledger).unwrap();
    env.rimz()
        .args(["agents", "budget", "@claude", &format!("+{}", f64::MAX)])
        .assert()
        .failure()
        .stderr(predicates::str::contains("budget raise is too large"));
    assert_eq!(
        rimz::harness::budget::read_ledger(&env.runtime_paths(), &kind, &id).unwrap(),
        ledger
    );
}

#[test]
fn loop_project_trust_controls_visibility_execution_and_precedence() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    write_loop_config(
        &env,
        &format!(
            "[tasks.shared]\nargs = [\"sh\", \"-c\", \"printf machine\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n",
            env.project_root.display()
        ),
    );
    write_project_config(
        &env,
        "[tasks.repo-check]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n\
         [tasks.shared]\nargs = [\"sh\", \"-c\", \"printf project\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n",
    );

    let list = loop_ok(&env, &["loop", "list"]);
    for name in ["repo-check", "shared"] {
        assert!(
            list.lines()
                .any(|line| line.starts_with("⊘ needs trust") && line.contains(name)),
            "{name}: {list}"
        );
    }
    assert!(
        !list.contains("NEEDS YOU") && !list.contains("→ "),
        "{list}"
    );
    let list_json: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let repo_row = list_json["rooms"][0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "repo-check")
        .expect("repo-check row in loop list --json");
    assert_eq!(repo_row["source"], "project", "{repo_row}");
    assert_eq!(repo_row["held"]["item"], "task:repo-check", "{repo_row}");
    assert_eq!(repo_row["held"]["state"], "new", "{repo_row}");
    assert_eq!(
        repo_row["held"]["grant_command"], "rimz trust grant task:repo-check",
        "{repo_row}"
    );
    let show_json: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "repo-check", "--json"])).unwrap();
    assert_eq!(show_json["source"], "project", "{show_json}");
    assert_eq!(show_json["held"]["item"], "task:repo-check", "{show_json}");
    assert_eq!(show_json["held"]["state"], "new", "{show_json}");
    assert_eq!(
        show_json["held"]["grant_command"], "rimz trust grant task:repo-check",
        "{show_json}"
    );
    let (_stdout, error) = loop_fail(&env, &["loop", "run", "repo-check"]);
    assert!(
        error.contains("repository item task:repo-check is held (new)")
            && error.contains("rimz trust grant task:repo-check"),
        "{error}"
    );

    let (_stdout, shared_err) = loop_fail(&env, &["loop", "run", "shared"]);
    assert!(
        shared_err.contains("repository item task:shared is held (new)")
            && shared_err.contains("rimz trust grant task:shared"),
        "{shared_err}"
    );

    loop_ok(&env, &["trust", "grant", "task:shared"]);
    let partial_list = loop_ok(&env, &["loop", "list"]);
    assert!(
        partial_list
            .lines()
            .any(|line| line.starts_with("⊘ needs trust") && line.contains("repo-check"))
            && partial_list
                .lines()
                .any(|line| line.starts_with("○ off") && line.contains("shared")),
        "{partial_list}"
    );

    grant_project_trust(&env);
    let list = loop_ok(&env, &["loop", "list"]);
    assert!(
        list.lines()
            .any(|line| line.starts_with("○ off") && line.contains("repo-check"))
            && list
                .lines()
                .any(|line| line.starts_with("○ off") && line.contains("shared")),
        "{list}"
    );
    let mark = run_mark(&env, "shared");
    loop_ok(&env, &["loop", "run", "shared"]);
    assert_eq!(read_loop_run_records(&env).len(), mark.rows);
    loop_ok(&env, &["loop", "enable", "shared"]);
    loop_ok(&env, &["loop", "run", "shared"]);
    let report = wait_for_loop_report_after(&env, "shared", mark);
    let journal = loop_run_journal(&env, &env.project_root, &report);
    assert!(journal.contains("project"), "{journal}");
}

#[test]
fn project_task_enablement_is_scoped_by_project_root() {
    let env = Env::new();
    let other = env.home_root.join("other-project");
    std::fs::create_dir_all(&other).expect("other project");
    write_project_config_at(
        &env.project_root,
        "[tasks.nightly]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n",
    );
    write_project_config_at(
        &other,
        "[tasks.nightly]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n",
    );
    let open_room = |root: &Path| {
        let runtime =
            rimz::RuntimePaths::for_state_under(&env.state_path_for(root), &env.runtime_root);
        crate::common::room::seed_sidebar_heartbeat(
            &runtime,
            MuxName::Tmux,
            "rimz-test",
            "sidebar",
        );
    };
    open_room(&env.project_root);
    open_room(&other);
    loop_ok_root(&env, &env.project_root, &["trust", "grant"]);
    loop_ok_root(&env, &other, &["trust", "grant"]);

    let list_here = loop_ok_root(&env, &env.project_root, &["loop", "list"]);
    assert!(
        list_here
            .lines()
            .any(|line| line.starts_with("○ off") && line.contains("nightly")),
        "{list_here}"
    );
    let list_other = loop_ok_root(&env, &other, &["loop", "list"]);
    assert!(
        list_other
            .lines()
            .any(|line| line.starts_with("○ off") && line.contains("nightly")),
        "{list_other}"
    );

    loop_ok_root(&env, &env.project_root, &["loop", "enable", "nightly"]);
    let list_here = loop_ok_root(&env, &env.project_root, &["loop", "list"]);
    assert!(
        list_here
            .lines()
            .any(|line| line.starts_with("✓ ok") && line.contains("nightly")),
        "{list_here}"
    );
    let list_other = loop_ok_root(&env, &other, &["loop", "list"]);
    assert!(
        list_other
            .lines()
            .any(|line| line.starts_with("○ off") && line.contains("nightly")),
        "{list_other}"
    );

    let arming = read_loop_arming(&env);
    assert!(arming[&project_task_key(&env.project_root, "nightly")].enabled);
    assert!(!arming.contains_key(&project_task_key(&other, "nightly")));
}

#[test]
fn trusted_project_task_edits_repin_trust() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    write_project_config(
        &env,
        "[tasks.first]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n",
    );
    grant_project_trust(&env);
    let dismissal = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
        .join("folder-trust-prompt.toml");
    let declined = "dismissed_kinds = ['codex']\ndismissed_at = '2026-01-01T00:00:00Z'\n";
    std::fs::write(&dismissal, declined).unwrap();

    let added = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "second",
            "--project",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    assert!(
        added.contains("trust: granted — task enabled and ready to fire")
            && !added.contains("stay inert")
            && !added.contains("grant trust now"),
        "{added}"
    );
    assert!(loop_ok(&env, &["trust"]).contains("trust: 2 granted"));
    assert!(read_loop_arming(&env)[&project_task_key(&env.project_root, "second")].enabled);
    loop_ok(&env, &["loop", "run", "second"]);

    let renamed = loop_ok(&env, &["loop", "rename", "second", "renamed"]);
    assert!(renamed.contains("trust: kept"), "{renamed}");
    assert!(loop_ok(&env, &["trust"]).contains("trust: 2 granted"));
    assert!(read_loop_arming(&env)[&project_task_key(&env.project_root, "renamed")].enabled);
    loop_ok(&env, &["loop", "run", "renamed"]);

    let removed = loop_ok(&env, &["loop", "remove", "renamed"]);
    assert!(removed.contains("trust: kept"), "{removed}");
    assert!(loop_ok(&env, &["trust"]).contains("trust: 1 granted"));
    loop_ok(&env, &["loop", "run", "first"]);
    assert_eq!(
        std::fs::read_to_string(dismissal).ok().as_deref(),
        Some(declined)
    );
}

#[test]
fn first_project_task_grants_fresh_config() {
    let env = Env::new();
    assert!(!env.project_root.join(".rimz/config.toml").exists());

    let added = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "fresh",
            "--project",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    assert!(
        added.contains("trust: granted — task enabled and ready to fire"),
        "{added}"
    );
    assert!(loop_ok(&env, &["trust"]).contains("trust: 1 granted"));
    let arming = read_loop_arming(&env);
    assert!(
        arming
            .get(&project_task_key(&env.project_root, "fresh"))
            .is_some_and(|entry| entry.enabled),
        "{arming:?}"
    );

    // A root whose `.rimz` is the RimZ home holds the machine config, never
    // a project layer, so a project task edit there refuses untouched.
    let config = env.project_root.join(".rimz/config.toml");
    let before = std::fs::read_to_string(&config).unwrap();
    let output = env
        .rimz()
        .env("RIMZ_HOME", env.project_root.join(".rimz"))
        .args([
            "loop",
            "add",
            "home",
            "--project",
            "--cron",
            "0 * * * *",
            "--",
            "true",
        ])
        .output()
        .expect("rimz loop add");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("holds the RimZ home"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
}

#[test]
fn project_task_edit_does_not_grant_foreign_change() {
    let env = Env::new();
    let foreign_env = rimz::trust::ItemId::new(rimz::trust::ItemKind::Env, "claude");
    write_project_config(
        &env,
        "[tasks.remove-me]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n",
    );
    grant_project_trust(&env);
    write_project_config(
        &env,
        "[tasks.remove-me]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n\n\
         [tasks.ungranted]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n\n\
         [[agents]]\nname = \"claude\"\nenv = { FOREIGN = \"1\" }\n",
    );

    let removed = loop_ok(&env, &["loop", "remove", "remove-me"]);
    assert!(removed.contains("trust: kept"), "{removed}");
    assert!(
        !rimz::trust::is_item_granted_with_roots(&env.project_root, &env.rimz_home(), &foreign_env)
            .expect("foreign env status"),
        "removing a granted project task must not grant foreign env:claude"
    );

    let added = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "added",
            "--project",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    assert!(
        added.contains("trust: granted — task enabled and ready to fire"),
        "{added}"
    );
    assert!(
        rimz::trust::is_item_granted_with_roots(
            &env.project_root,
            &env.rimz_home(),
            &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "added"),
        )
        .expect("added granted")
    );
    assert!(
        !rimz::trust::is_item_granted_with_roots(&env.project_root, &env.rimz_home(), &foreign_env)
            .expect("foreign env stays held"),
        "adding a project task must not grant foreign env:claude"
    );

    let renamed = loop_ok(&env, &["loop", "rename", "added", "renamed"]);
    assert!(renamed.contains("trust: kept"), "{renamed}");
    assert!(
        rimz::trust::is_item_granted_with_roots(
            &env.project_root,
            &env.rimz_home(),
            &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "renamed"),
        )
        .expect("renamed granted")
    );
    assert!(
        !rimz::trust::is_item_granted_with_roots(&env.project_root, &env.rimz_home(), &foreign_env)
            .expect("foreign env stays held after rename")
    );

    let held_rename = loop_ok(&env, &["loop", "rename", "ungranted", "still-held"]);
    assert!(
        held_rename.contains("trust: held — task:still-held stays inert"),
        "{held_rename}"
    );
    assert!(
        !rimz::trust::is_item_granted_with_roots(
            &env.project_root,
            &env.rimz_home(),
            &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "still-held"),
        )
        .expect("ungranted task stays held after rename")
    );
}

#[test]
fn rename_held_project_task_onto_matching_removed_grant_reports_granted() {
    let env = Env::new();
    let deploy_id = rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "deploy");
    let other_id = rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "other");
    write_project_config(
        &env,
        "[tasks.deploy]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n\n\
         [tasks.other]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
    );
    grant_project_trust(&env);

    write_project_config(
        &env,
        "[tasks.staged]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n\n\
         [tasks.diverged]\nargs = [\"false\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
    );

    let matched = loop_ok(&env, &["loop", "rename", "staged", "deploy"]);
    assert!(matched.contains("trust: granted"), "{matched}");
    assert!(!matched.contains("trust: held"), "{matched}");
    assert!(!matched.contains("enabled and ready to fire"), "{matched}");
    assert!(
        rimz::trust::is_item_granted_with_roots(&env.project_root, &env.rimz_home(), &deploy_id)
            .expect("deploy granted by matching retained grant record")
    );
    let list = loop_ok(&env, &["loop", "list"]);
    assert!(list.contains("deploy"), "{list}");
    assert!(!list.contains("task:deploy"), "{list}");

    let mismatched = loop_ok(&env, &["loop", "rename", "diverged", "other"]);
    assert!(
        mismatched.contains("trust: held — task:other stays inert"),
        "{mismatched}"
    );
    assert!(
        !rimz::trust::is_item_granted_with_roots(&env.project_root, &env.rimz_home(), &other_id)
            .expect("other stays held when body differs from retained grant record")
    );
}

#[test]
fn loop_task_storage_policy_and_manual_fire_preserve_one_shots() {
    let env = Env::new();
    env.record(&env.project_root);
    write_loop_config(
        &env,
        &format!(
            "# keep unrelated task comment\n[tasks.keep]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"0 * * * *\"\n",
            env.project_root.display()
        ),
    );

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "probe",
            "--at",
            "5m",
            "--",
            "sh",
            "-c",
            "printf ok",
        ],
    );
    assert!(read_loop_instances(&env).0.contains_key("probe"));
    assert!(
        !std::fs::read_to_string(loop_config_path(&env))
            .unwrap()
            .contains("[tasks.probe]")
    );
    loop_ok(&env, &["loop", "fire", "probe"]);
    assert!(read_loop_instances(&env).0.contains_key("probe"));
    loop_ok(&env, &["loop", "run", "probe"]);
    assert!(!read_loop_instances(&env).0.contains_key("probe"));

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "morning",
            "--cron",
            "0 7 * * 1-5",
            "--",
            "true",
        ],
    );
    assert!(!read_loop_instances(&env).0.contains_key("morning"));
    assert!(
        std::fs::read_to_string(loop_config_path(&env))
            .unwrap()
            .contains("[tasks.morning]")
    );

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "swap",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    loop_ok(&env, &["loop", "add", "swap", "--at", "5m", "--", "true"]);
    assert!(read_loop_instances(&env).0.contains_key("swap"));
    assert!(
        !std::fs::read_to_string(loop_config_path(&env))
            .unwrap()
            .contains("[tasks.swap]")
    );
    loop_ok(
        &env,
        &["loop", "add", "swap", "--cron", "0 7 * * 1-5", "--", "true"],
    );
    let text = std::fs::read_to_string(loop_config_path(&env)).expect("read loop config");
    assert!(
        !read_loop_instances(&env).0.contains_key("swap")
            && text.contains("[tasks.swap]")
            && text.contains("# keep unrelated task comment"),
        "{text}"
    );

    let (_stdout, error) = loop_fail(
        &env,
        &[
            "loop",
            "add",
            "project-once",
            "--project",
            "--at",
            "5m",
            "--",
            "true",
        ],
    );
    assert!(
        error.contains(
            "--project tasks must repeat: a repository cannot delete its own one-shot row; set --cron, or --repeat beside --when"
        ),
        "{error}"
    );
}

#[test]
fn loop_multi_name_enable_disable_resolves_before_writing() {
    let env = Env::new();
    for name in ["first", "second"] {
        loop_ok(
            &env,
            &["loop", "add", name, "--cron", "*/15 * * * *", "--", "true"],
        );
    }
    for verb in ["disable", "enable"] {
        let before = read_loop_arming(&env);
        let (out, error) = loop_fail(&env, &["loop", verb, "first", "missing"]);
        assert!(
            error.contains("no loop task named `missing`; see `rimz loop list`"),
            "{error}"
        );
        assert!(out.is_empty(), "{out}");
        assert_eq!(read_loop_arming(&env), before);
        let output = loop_ok(&env, &["loop", verb, "first", "second"]);
        for name in ["first", "second"] {
            assert!(
                output.contains(&format!("loop `{name}`: {verb}d")),
                "{output}"
            );
            assert_eq!(
                read_loop_arming(&env)[&machine_task_key(name)].enabled,
                verb == "enable"
            );
        }
        loop_fail(&env, &["loop", verb, "first", "--all"]);
        loop_fail(&env, &["loop", verb]);
    }
}

#[test]
fn loop_multi_name_remove_reports_each_outcome() {
    let env = Env::new();
    for name in ["first", "second"] {
        loop_ok(
            &env,
            &["loop", "add", name, "--cron", "*/15 * * * *", "--", "true"],
        );
    }
    let output = env
        .rimz()
        .args(["loop", "remove", "first", "missing", "second", "first"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        text,
        "removed loop task `first`\nno loop task named `missing`\nremoved loop task `second`\nno loop task named `first`\n"
    );
    assert!(output.status.success());
    assert!(loop_ok(&env, &["loop", "list"]).contains("no loop tasks"));
    loop_fail(&env, &["loop", "remove"]);
}

#[test]
fn loop_add_new_task_follows_template_and_remove_restores_it() {
    let template = rimz::config::MachineConfig::template_loop();
    let mut rendered = Vec::new();
    let mut expected = Vec::new();
    for initialize in [false, true] {
        let env = Env::new();
        if initialize {
            loop_ok(&env, &["config", "init"]);
        }
        loop_ok(
            &env,
            &[
                "loop",
                "add",
                "first",
                "--cron",
                "*/15 * * * *",
                "--",
                "true",
            ],
        );
        rendered.push(std::fs::read_to_string(loop_config_path(&env)).unwrap());
        expected.push(format!(
            "{template}\n[tasks.first]\nkind = \"shell\"\nargs = [\"true\"]\nroot = {:?}\ntimeout = \"2h\"\ncron = \"*/15 * * * *\"\n",
            env.project_root
        ));
        loop_ok(&env, &["loop", "remove", "first"]);
        rendered.push(std::fs::read_to_string(loop_config_path(&env)).unwrap());
        expected.push(template.to_owned());
    }
    assert_eq!(rendered, expected);
}

#[test]
fn loop_add_keeps_commented_default_timeout_at_root() {
    let env = Env::new();
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "first",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    let path = loop_config_path(&env);
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        path,
        text.replace("# default-timeout = \"2h\"", "default-timeout = \"2h\""),
    )
    .unwrap();
    assert_eq!(
        loop_ok(&env, &["config", "get", "loop.default-timeout"]),
        "2h\n"
    );
}

#[test]
fn loop_add_new_project_task_follows_comments_without_a_leading_blank_line() {
    let mut rendered = Vec::new();
    let mut expected = Vec::new();
    for seed in ["", "# Project loops\n# Keep settings above the tasks\n"] {
        let env = Env::new();
        if !seed.is_empty() {
            write_project_config(&env, seed);
        }
        loop_ok(
            &env,
            &[
                "loop",
                "add",
                "one",
                "--project",
                "--cron",
                "*/15 * * * *",
                "--",
                "true",
            ],
        );
        rendered.push(std::fs::read_to_string(env.project_root.join(".rimz/config.toml")).unwrap());
        let separator = if seed.is_empty() { "" } else { "\n" };
        expected.push(format!(
            "{seed}{separator}[tasks.one]\nkind = \"shell\"\nargs = [\"true\"]\ntimeout = \"2h\"\ncron = \"*/15 * * * *\"\n"
        ));
    }
    assert_eq!(rendered, expected);
}

#[test]
fn loop_add_new_task_follows_root_settings_and_trailing_comments() {
    let env = Env::new();
    let seed = "default-timeout = \"2h\"\n\n# Scheduled loops\n# Keep the default above\n";
    write_loop_config(&env, seed);
    loop_ok(
        &env,
        &["loop", "add", "one", "--cron", "*/15 * * * *", "--", "true"],
    );
    let text = std::fs::read_to_string(loop_config_path(&env)).unwrap();
    assert_eq!(
        text,
        format!(
            "{seed}\n[tasks.one]\nkind = \"shell\"\nargs = [\"true\"]\nroot = {:?}\ntimeout = \"2h\"\ncron = \"*/15 * * * *\"\n",
            env.project_root
        )
    );
    assert_eq!(
        toml::from_str::<LoopConfig>(&text)
            .unwrap()
            .default_timeout
            .as_deref(),
        Some("2h")
    );
}

#[test]
fn loop_add_new_task_keeps_preceding_task_comments_and_following_sections() {
    let comments = "# every = \"30m\"   # faster during release week\n";
    let mut rendered = Vec::new();
    let mut expected = Vec::new();
    for project in [false, true] {
        for following_section in [false, true] {
            let env = Env::new();
            let root = if project {
                String::new()
            } else {
                format!("root = {:?}\n", env.project_root)
            };
            let first = format!(
                "[tasks.one]\n{root}args = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n"
            );
            let next = match (following_section, project) {
                (false, _) => "",
                (true, false) => "\n# Throttle settings\n[throttle]\nstagger = \"10s\"\n",
                (true, true) => "\n# Agent settings\n[agents]\n",
            };
            let seed = format!("{first}{comments}{next}");
            let mut args = vec!["loop", "add", "two", "--cron", "0 */2 * * *"];
            let path = if project {
                write_project_config(&env, &seed);
                args.push("--project");
                env.project_root.join(".rimz/config.toml")
            } else {
                write_loop_config(&env, &seed);
                loop_config_path(&env)
            };
            args.extend(["--", "false"]);
            loop_ok(&env, &args);
            rendered.push(std::fs::read_to_string(path).unwrap());
            expected.push(format!(
                "{first}{comments}\n[tasks.two]\nkind = \"shell\"\nargs = [\"false\"]\n{root}timeout = \"2h\"\ncron = \"0 */2 * * *\"\n{next}"
            ));
        }
    }
    assert_eq!(rendered, expected);
}

#[test]
fn loop_add_replacing_first_machine_task_keeps_header_comments() {
    let env = Env::new();
    let heading = "# Machine loops\n\n# One note\n[tasks.one] # header note\n";
    let next = format!(
        "\n# Two note\n[tasks.two]\nroot = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 0 * * 0\"\n",
        env.project_root
    );
    write_loop_config(
        &env,
        &format!(
            "{heading}root = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n{next}",
            env.project_root
        ),
    );

    loop_ok(
        &env,
        &["loop", "add", "one", "--cron", "0 */2 * * *", "--", "false"],
    );
    assert_eq!(
        std::fs::read_to_string(loop_config_path(&env)).unwrap(),
        format!(
            "{heading}kind = \"shell\"\nargs = [\"false\"]\nroot = {:?}\ntimeout = \"2h\"\ncron = \"0 */2 * * *\"\n{next}",
            env.project_root
        )
    );
}

#[test]
fn loop_add_replacing_first_project_task_keeps_header_comments() {
    let env = Env::new();
    let heading = "# Project loops\n\n# One note\n[tasks.one] # header note\n";
    let next =
        "\n# Two note\n[tasks.two]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 0 * * 0\"\n";
    write_project_config(
        &env,
        &format!("{heading}args = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n{next}"),
    );

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "one",
            "--project",
            "--cron",
            "0 */2 * * *",
            "--",
            "false",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(env.project_root.join(".rimz/config.toml")).unwrap(),
        format!(
            "{heading}kind = \"shell\"\nargs = [\"false\"]\ntimeout = \"2h\"\ncron = \"0 */2 * * *\"\n{next}"
        )
    );
}

#[test]
fn loop_add_new_task_keeps_explicit_tasks_header_comments() {
    let env = Env::new();
    let original = format!(
        "# lead\n[tasks]\n\n# One note\n[tasks.one]\n\
         root = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
        env.project_root
    );
    write_loop_config(&env, &original);

    loop_ok(
        &env,
        &["loop", "add", "two", "--cron", "0 */2 * * *", "--", "false"],
    );
    assert_eq!(
        std::fs::read_to_string(loop_config_path(&env)).unwrap(),
        format!(
            "{original}\n[tasks.two]\nkind = \"shell\"\nargs = [\"false\"]\nroot = {:?}\ntimeout = \"2h\"\ncron = \"0 */2 * * *\"\n",
            env.project_root
        )
    );
}

#[test]
fn loop_add_replacing_task_keeps_explicit_tasks_header_comments() {
    let env = Env::new();
    let heading = "# lead\n[tasks]\n\n# One note\n[tasks.one]\n";
    write_loop_config(
        &env,
        &format!(
            "{heading}root = {:?}\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
            env.project_root
        ),
    );

    loop_ok(
        &env,
        &["loop", "add", "one", "--cron", "0 */2 * * *", "--", "false"],
    );
    assert_eq!(
        std::fs::read_to_string(loop_config_path(&env)).unwrap(),
        format!(
            "{heading}kind = \"shell\"\nargs = [\"false\"]\nroot = {:?}\ntimeout = \"2h\"\ncron = \"0 */2 * * *\"\n",
            env.project_root
        )
    );
}

#[test]
fn loop_remove_first_task_keeps_template_comments() {
    let env = Env::new();
    write_loop_config(
        &env,
        "# Supervised scheduled turns without a task-specific timeout use two hours.\n\
         # default-timeout = \"2h\"\n\n\
         [tasks.one]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n\n\
         [tasks.two]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 0 * * 0\"\n",
    );

    let output = loop_ok(&env, &["loop", "remove", "one"]);
    assert_eq!(output, "removed loop task `one`\n");
    assert_eq!(
        std::fs::read_to_string(loop_config_path(&env)).unwrap(),
        "# Supervised scheduled turns without a task-specific timeout use two hours.\n\
         # default-timeout = \"2h\"\n\n\
         [tasks.two]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 0 * * 0\"\n"
    );
}

#[test]
fn loop_remove_last_task_keeps_preceding_task_comments() {
    let env = Env::new();
    write_loop_config(
        &env,
        "[tasks.one]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n\
         # every = \"30m\"   # faster cadence during release week\n\
         # Weekly cleanup\n[tasks.two]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 0 * * 0\"\n",
    );

    let output = loop_ok(&env, &["loop", "remove", "two"]);
    assert_eq!(output, "removed loop task `two`\n");
    assert_eq!(
        std::fs::read_to_string(loop_config_path(&env)).unwrap(),
        "[tasks.one]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n\
         # every = \"30m\"   # faster cadence during release week\n\
         # Weekly cleanup\n"
    );
}

#[test]
fn loop_enable_disable_pause_workflow() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "probe",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    let (_stdout, error) = loop_fail(&env, &["loop", "pause", "probe"]);
    assert!(
        error.contains("--for") && error.contains("required"),
        "{error}"
    );
    assert!(loop_ok(&env, &["loop", "disable", "probe"]).contains("disabled"));
    assert!(loop_ok(&env, &["loop", "list"]).contains("off"));
    let fired = loop_ok(&env, &["loop", "fire", "probe"]);
    assert!(fired.contains("task is disabled; firing anyway") && fired.contains("launched"));
    wait_for_loop_report(&env, "probe");
    assert!(loop_ok(&env, &["loop", "enable", "probe"]).contains("enabled"));

    let timed = loop_ok(&env, &["loop", "pause", "probe", "--for", "2h"]);
    assert!(
        timed.contains("resumes in 2h")
            && read_loop_arming(&env)
                .get(&machine_task_key("probe"))
                .is_some_and(|entry| entry.pause_until.is_some()),
        "{timed}"
    );
    assert!(loop_ok(&env, &["loop", "show", "probe"]).contains("· ○ paused"));
    // Both fires are quiet, so only the quiet summary's run tells this fire's report from the
    // first one's; until it lands, the report's settle can still rewrite the task record.
    let mark = run_mark(&env, "probe");
    let fired = loop_ok(&env, &["loop", "fire", "probe"]);
    assert!(fired.contains("task is paused; firing anyway") && fired.contains("launched"));
    wait_for_loop_report_after(&env, "probe", mark);
    assert!(loop_ok(&env, &["loop", "enable", "probe"]).contains("enabled"));
    assert!(!loop_ok(&env, &["loop", "list"]).contains("paused, resumes"));
    assert!(loop_ok(&env, &["loop", "enable", "probe"]).contains("already enabled"));

    let key = machine_task_key("probe");
    let prior_enable = Timestamp::now() - SignedDuration::from_hours(3);
    let expired_pause_end = Timestamp::now() - SignedDuration::from_mins(1);
    let expired = BTreeMap::from([(
        key.clone(),
        Arming {
            enabled: true,
            at: Some(prior_enable),
            pause_until: Some(expired_pause_end),
            strikes: None,
        },
    )]);
    write_loop_arming(&env, &expired);
    write_loop_strikes(&env, &BTreeMap::from([(key.clone(), 2_u32)]));
    assert!(loop_ok(&env, &["loop", "enable", "probe"]).contains("already enabled"));
    let enabled = read_loop_arming(&env)[&key];
    assert_eq!(enabled.at, Some(prior_enable));
    assert_eq!(enabled.pause_until, Some(expired_pause_end));
    assert!(!read_loop_strikes(&env).contains_key(&key));

    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "second",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    let disabled = loop_ok(&env, &["loop", "disable", "--all"]);
    assert!(
        disabled.contains("loop `probe`: disabled") && disabled.contains("loop `second`: disabled"),
        "{disabled}"
    );
    let enabled = loop_ok(&env, &["loop", "enable", "--all"]);
    assert!(
        enabled.contains("loop `probe`: enabled") && enabled.contains("loop `second`: enabled"),
        "{enabled}"
    );
}

#[test]
fn loop_repeated_failures_auto_disable_notify_once_and_enable() {
    let env = Env::new();
    env.record(&env.project_root);
    let notify_log = env.project_root.join("loop-disabled-notify.log");
    let config_path = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(config_path.parent().expect("config parent")).expect("mkdir config");
    std::fs::write(
        config_path,
        format!(
            "[notifications]\ncommand = '''printf '%s|%s\\n' \"$RIMZ_NOTIFY_KIND\" \"$RIMZ_NOTIFY_TITLE\" >> '{}' '''\n",
            notify_log.display()
        ),
    )
    .expect("write notification config");
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "watchdog",
            "--cron",
            "*/15 * * * *",
            "--",
            "sh",
            "-c",
            "printf broken; exit 1",
        ],
    );

    // Each run's report strikes; the third strikes the task out.
    for _ in 0..3 {
        let before = run_mark(&env, "watchdog");
        loop_ok(&env, &["loop", "run", "watchdog"]);
        let report = wait_for_loop_report_after(&env, "watchdog", before);
        assert_eq!(report.result, LoopRunResult::Failed);
    }
    wait_for_loop_reports_sent(&env, "watchdog", 3);
    assert_eq!(
        read_loop_arming(&env)
            .get(&machine_task_key("watchdog"))
            .and_then(|arming| arming.strikes),
        Some(3)
    );

    let before = run_mark(&env, "watchdog");
    let fire = loop_ok(&env, &["loop", "fire", "watchdog"]);
    assert!(fire.contains("task is disabled; firing anyway"), "{fire}");
    wait_for_loop_report_after(&env, "watchdog", before);
    wait_for_loop_reports_sent(&env, "watchdog", 4);
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("watchdog")),
        Some(&4)
    );
    assert_eq!(
        read_loop_arming(&env)
            .get(&machine_task_key("watchdog"))
            .and_then(|arming| arming.strikes),
        Some(3),
        "manual fire must not replace an existing disable"
    );

    // The strike-out report spawned the handler detached, so its write trails the report.
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    let notification = loop {
        let text = std::fs::read_to_string(&notify_log).unwrap_or_default();
        if text.contains("loop_disabled|RimZ: loop watchdog disabled") {
            break text;
        }
        assert!(Instant::now() < deadline, "notification missing: {text}");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(notification.lines().count(), 1, "{notification}");

    loop_ok(&env, &["loop", "enable", "watchdog"]);
    assert!(!read_loop_strikes(&env).contains_key(&machine_task_key("watchdog")));
    assert!(
        read_loop_arming(&env)
            .get(&machine_task_key("watchdog"))
            .is_some_and(|arming| arming.enabled
                && arming.pause_until.is_none()
                && arming.strikes.is_none())
    );
}

#[test]
fn loop_task_mutations_move_and_clear_overlays() {
    let env = Env::new();
    env.record(&env.project_root);
    write_loop_config(
        &env,
        &format!(
            "# keep unrelated task comment\n[tasks.keep]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"0 * * * *\"\n\
             [tasks.old]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n",
            env.project_root.display(),
            env.project_root.display()
        ),
    );
    loop_ok(&env, &["loop", "pause", "old", "--for", "2h"]);
    write_loop_strikes(&env, &BTreeMap::from([(machine_task_key("old"), 2)]));
    loop_ok(&env, &["loop", "rename", "old", "new"]);
    let text = std::fs::read_to_string(loop_config_path(&env)).expect("read loop config");
    assert!(
        text.contains("# keep unrelated task comment")
            && text.contains("[tasks.new]")
            && !text.contains("[tasks.old]")
    );
    assert!(read_loop_arming(&env).contains_key(&machine_task_key("new")));
    assert_eq!(
        read_loop_strikes(&env).get(&machine_task_key("new")),
        Some(&2)
    );

    loop_ok(
        &env,
        &["loop", "add", "old-state", "--at", "07:00", "--", "true"],
    );
    loop_ok(&env, &["loop", "pause", "old-state", "--for", "2h"]);
    loop_ok(&env, &["loop", "rename", "old-state", "new-state"]);
    let instances = read_loop_instances(&env);
    assert!(
        !instances.0.contains_key("old-state")
            && instances.0.contains_key("new-state")
            && read_loop_arming(&env)
                .contains_key(&project_task_key(&env.project_root, "new-state"))
    );

    loop_ok(&env, &["loop", "remove", "new"]);
    assert!(!read_loop_arming(&env).contains_key(&machine_task_key("new")));
    assert!(!read_loop_strikes(&env).contains_key(&machine_task_key("new")));
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "swap",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    loop_ok(&env, &["loop", "pause", "swap", "--for", "2h"]);
    let replaced = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "swap",
            "--cron",
            "*/30 * * * *",
            "--",
            "true",
        ],
    );
    assert!(
        replaced.contains("arming: reset")
            && !read_loop_arming(&env).contains_key(&machine_task_key("swap"))
    );
    assert!(
        std::fs::read_to_string(loop_config_path(&env))
            .unwrap()
            .contains("# keep unrelated task comment")
    );
}

/// A rename moves the task's binding, not its runs: a run is the task's own by the fire id it
/// carries, so every run record stays as written and the renamed task still shows its own.
#[test]
fn loop_rename_keeps_the_tasks_runs_by_their_fire_id() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &["loop", "add", "old", "--cron", "*/15 * * * *", "--", "true"],
    );
    let own = task_id(&env, "old");
    let other = rimz::ids::TaskId::new();
    let paths = env.state_path_for(&env.project_root);
    let records: Vec<(rimz::store::workflow_run::Record, Vec<u8>)> = [
        (None, &own),
        (None, &own),
        (
            Some(Ending::Done {
                result: json!(null),
            }),
            &own,
        ),
        (
            Some(Ending::Failed {
                reason: "no".into(),
                step: None,
                failure: None,
                launch_refused: false,
            }),
            &own,
        ),
        (Some(Ending::Canceled), &own),
        (None, &other),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (ending, task))| {
        let starter = seeded_runs::task_starter("old", rimz::ids::FireId::new(task));
        let record =
            seeded_runs::record("review", &env.project_root.join(index.to_string()), starter);
        let record = match ending {
            Some(ending) => seeded_runs::ended(record, ending),
            None => record,
        };
        seeded_runs::seed(&paths, &record);
        let bytes = std::fs::read(paths.workflow_run(&record.id).record).unwrap();
        (record, bytes)
    })
    .collect();

    let receipt = loop_ok(&env, &["loop", "rename", "old", "new"]);
    assert_eq!(receipt.trim(), "renamed loop task `old` to `new`");
    assert_eq!(task_id(&env, "new"), own, "the rename keeps the task's id");
    for (record, bytes) in &records {
        assert_eq!(
            &std::fs::read(paths.workflow_run(&record.id).record).unwrap(),
            bytes
        );
    }
    let shown = loop_ok(&env, &["loop", "show", "new"]);
    assert!(shown.contains("HISTORY (newest first)"), "{shown}");
    let json: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "new", "--json"])).unwrap();
    for (record, _) in &records[..5] {
        let id = record.id.as_str();
        let short = format!("wf_…{}", &id[id.len() - 4..]);
        assert!(shown.contains(&short), "{shown}");
        assert!(
            json["workflow_runs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == json!(record.id)),
            "{json:#}"
        );
    }
    let ids: Vec<_> = json["workflow_runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    for (record, _) in &records[5..] {
        assert!(!ids.contains(&json!(record.id)), "{json:#}");
    }
    let listed = loop_ok(&env, &["loop", "list"]);
    assert!(
        listed.split_whitespace().any(|word| word == "new"),
        "{listed}"
    );
    assert!(
        !listed.split_whitespace().any(|word| word == "old"),
        "{listed}"
    );
    let (_, error) = loop_fail(&env, &["loop", "show", "old"]);
    assert!(error.contains("no loop task named `old`"), "{error}");
}

/// Strikes, arming and history follow the task's id through a rename; a task removed and added
/// again under the same name is a new task and inherits none of them.
#[test]
fn a_renamed_task_keeps_its_state_and_a_re_added_name_inherits_none() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &["loop", "add", "old", "--cron", "*/15 * * * *", "--", "true"],
    );
    let id = task_id(&env, "old");
    loop_ok(&env, &["loop", "disable", "old"]);
    write_loop_strikes(
        &env,
        &BTreeMap::from([(task_key(&env, &env.project_root, "old"), 2)]),
    );
    let mut failed = LoopRunRecord::new("old", LoopRunResult::Failed, LoopRunMode::Manual, 0);
    failed.root = Some(env.project_root.clone());
    write_loop_run_records(&env, &[failed]);

    loop_ok(&env, &["loop", "rename", "old", "new"]);
    let key = task_key(&env, &env.project_root, "new");
    assert_eq!(task_id(&env, "new"), id);
    assert_eq!(read_loop_strikes(&env).get(&key), Some(&2));
    assert_eq!(
        read_loop_arming(&env)
            .get(&key)
            .map(|arming| arming.enabled),
        Some(false)
    );
    let logs = loop_ok(&env, &["loop", "logs", "new", "--failed"]);
    assert!(!logs.contains("no failed runs recorded"), "{logs}");

    loop_ok(&env, &["loop", "remove", "new"]);
    loop_ok(
        &env,
        &["loop", "add", "new", "--cron", "*/15 * * * *", "--", "true"],
    );
    assert_ne!(task_id(&env, "new"), id);
    assert_eq!(read_loop_strikes(&env).get(&key), None);
    assert!(
        read_loop_arming(&env)
            .get(&key)
            .is_none_or(|arming| arming.enabled)
    );
    let logs = loop_ok(&env, &["loop", "logs", "new", "--failed"]);
    assert_eq!(logs.trim(), "no failed runs recorded");
}

#[test]
fn loop_rename_without_a_room_does_not_create_state() {
    for definition in [
        "args = ['true']\ntimeout = '1m'\ncron = '*/15 * * * *'",
        "args = ['true']\ntimeout = '1m'\nwhen = ['pr=open']",
    ] {
        let env = Env::new();
        write_loop_config(
            &env,
            &format!("[tasks.old]\nroot = {:?}\n{definition}\n", env.project_root),
        );
        let paths = env.state_path_for(&env.project_root);
        assert!(!paths.root.exists());

        let receipt = loop_ok(&env, &["loop", "rename", "old", "new"]);
        assert_eq!(receipt.trim(), "renamed loop task `old` to `new`");
        assert!(!paths.root.exists(), "rename must not create room state");
    }
}

#[test]
fn loop_remove_workflow_without_a_room_does_not_create_state() {
    let env = Env::new();
    write_loop_config(
        &env,
        &format!(
            "[tasks.review]\nroot = {:?}\nargs = ['true']\ntimeout = '1m'\nwhen = ['pr=open']\n",
            env.project_root
        ),
    );
    let paths = env.state_path_for(&env.project_root);
    assert!(!paths.root.exists());

    let receipt = loop_ok(&env, &["loop", "remove", "review"]);
    assert_eq!(receipt.trim(), "removed loop task `review`");
    assert!(!paths.root.exists(), "remove must not create room state");
}

#[test]
fn loop_rename_rejects_collisions_and_reports_missing() {
    let env = Env::new();
    env.record(&env.project_root);
    write_loop_config(
        &env,
        &format!(
            "[tasks.old]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n\
             [tasks.existing]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n",
            env.project_root.display(),
            env.project_root.display()
        ),
    );
    loop_ok(
        &env,
        &["loop", "add", "state", "--at", "07:00", "--", "true"],
    );

    for (old, new, expected) in [
        ("old", "old", "must differ"),
        ("old", "existing", "already exists"),
        ("old", "state", "already exists"),
        ("state", "existing", "already exists"),
    ] {
        let (_stdout, error) = loop_fail(&env, &["loop", "rename", old, new]);
        assert!(error.contains(expected), "rename {old} -> {new}: {error}");
    }
    let output = loop_ok(&env, &["loop", "rename", "missing", "free"]);
    assert!(output.contains("no loop task named `missing`"), "{output}");
}

#[test]
fn loop_check_added_from_a_worktree_runs_at_the_root_and_legacy_dir_rows_keep_their_dir() {
    let env = Env::new();
    env.record(&env.project_root);
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let linked = env.home_root.join("linked");
    let add = Command::new("git")
        .args(["worktree", "add", "-q", "-b", "linked"])
        .arg(&linked)
        .current_dir(&env.project_root)
        .status()
        .expect("run git worktree add");
    assert!(add.success(), "git worktree add failed");
    let linked = canonical(&linked);
    let root = canonical(&env.project_root);
    let probe = "pwd -P; printf '%s\\n' \"$RIMZ_WORKTREE_PATH\" \"$RIMZ_PROJECT_ROOT\" \"$RIMZ_WORKSPACE_ID\"";
    let output = env
        .rimz()
        .current_dir(&linked)
        .args([
            "loop",
            "add",
            "where",
            "--cron",
            "*/15 * * * *",
            "--",
            "sh",
            "-c",
            probe,
        ])
        .output()
        .expect("add check from linked worktree");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        receipt.contains(&format!(" in {} · timeout 2h", root.display())),
        "{receipt}"
    );
    assert!(
        receipt.lines().any(|line| line
            == format!(
                "note: runs at the project root {}, not {}; add -w <name> to run each fire in a RimZ-owned worktree",
                root.display(),
                linked.display()
            )),
        "{receipt}"
    );
    let stored: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
    let entry = &stored.tasks.0["where"];
    assert_eq!(entry.root, root);
    assert_eq!(entry.dir, None);

    loop_ok(&env, &["loop", "fire", "where"]);
    let report = wait_for_loop_report(&env, "where");
    assert_eq!(report.result, LoopRunResult::Completed);
    assert_eq!(report.checkout.as_deref(), Some(root.as_path()));
    assert!(
        read_loop_run_records(&env).is_empty(),
        "a quiet fire logs no row"
    );
    assert_eq!(report.root.as_deref(), Some(root.as_path()));
    let workspace_id = WorkspaceId::from_project_root(&root);
    let journal = loop_run_journal(&env, &env.project_root, &report);
    // A quiet fire stores its output tail as the check printed it, final newline included.
    let output = format!("{0}\n{0}\n{0}\n{workspace_id}\n", root.display());
    assert!(journal.contains(&output), "{output}: {journal}");

    let mut config = std::fs::read_to_string(loop_config_path(&env)).unwrap();
    config.push_str(&format!(
        "\n[tasks.legacy]\nroot = {root:?}\ndir = {linked:?}\nargs = [\"sh\", \"-c\", {probe:?}]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n"
    ));
    std::fs::write(loop_config_path(&env), config).unwrap();
    loop_ok(&env, &["loop", "fire", "legacy"]);
    let report = wait_for_loop_report(&env, "legacy");
    assert_eq!(report.result, LoopRunResult::Completed);
    assert_eq!(report.checkout.as_deref(), Some(linked.as_path()));
    assert_eq!(report.root.as_deref(), Some(root.as_path()));
    let journal = loop_run_journal(&env, &env.project_root, &report);
    let output = format!(
        "{0}\n{0}\n{1}\n{workspace_id}",
        linked.display(),
        root.display()
    );
    assert!(journal.contains(&output), "{output}: {journal}");
    let shown = loop_ok(&env, &["loop", "show", "legacy"]);
    assert!(
        shown
            .lines()
            .any(|line| line.contains("dir") && line.contains("~/linked")),
        "{shown}"
    );

    let output = env
        .rimz()
        .current_dir(&linked)
        .args([
            "loop",
            "add",
            "project-where",
            "--project",
            "--cron",
            "*/15 * * * *",
            "--",
            "sh",
            "-c",
            "pwd -P; printf '%s\\n' \"$RIMZ_WORKTREE_PATH\"",
        ])
        .output()
        .expect("add project check from linked worktree");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains(&format!(" in {} · timeout 2h", root.display()))
    );
    let project: toml::Value = toml::from_str(
        &std::fs::read_to_string(env.project_root.join(".rimz/config.toml")).unwrap(),
    )
    .unwrap();
    let entry = project["tasks"]["project-where"].as_table().unwrap();
    assert!(!entry.contains_key("root"));
    assert!(!entry.contains_key("dir"));
    let output = env
        .rimz()
        .current_dir(&linked)
        .env(rimz::workspace::ENV_WORKTREE_PATH, &linked)
        .args(["loop", "fire", "project-where"])
        .output()
        .expect("fire project check with inherited worktree context");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = wait_for_loop_report(&env, "project-where");
    assert_eq!(report.root.as_deref(), Some(root.as_path()));
    let journal = loop_run_journal(&env, &env.project_root, &report);
    let output = format!("{0}\n{0}", root.display());
    assert!(journal.contains(&output), "{output}: {journal}");
}

/// The stored quiet streak of `task`, read from its task record.
fn quiet_streak(env: &Env, task: &str) -> u64 {
    let records = task_records(env);
    records
        .named_in(&env.project_root, task)
        .and_then(|(_, record)| record.quiet.as_ref())
        .map(|quiet| quiet.streak)
        .unwrap_or_else(|| panic!("{task} has no quiet summary: {records:?}"))
}

fn workflow_assists(env: &Env) -> Vec<serde_json::Value> {
    rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
        .iter()
        .map(|record| serde_json::to_value(record).unwrap())
        .filter(|assist| assist["assist"].as_str().unwrap().starts_with("workflow_"))
        .collect()
}

/// Whether the run a row names still has a home, live or finished.
fn has_home(env: &Env, record: &LoopRunRecord) -> bool {
    let state = env.state_path_for(&env.project_root);
    let id = record.run_id.as_deref().expect("run id").parse().unwrap();
    state.workflow_run(&id).home.exists()
}

/// Wait until the quiet run a row names has no home: its collection writes the task's quiet
/// summary, which the report wait sees, before it deletes the home.
fn wait_until_forgotten(env: &Env, record: &LoopRunRecord) {
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while has_home(env, record) {
        assert!(
            Instant::now() < deadline,
            "the quiet run kept its home: {record:?} {}",
            String::from_utf8_lossy(
                &env.rimz()
                    .args([
                        "workflow",
                        "show",
                        record.run_id.as_deref().unwrap(),
                        "--history"
                    ])
                    .output()
                    .unwrap()
                    .stdout
            )
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn quiet_fires_leave_only_their_summary_until_a_failure_or_a_one_shot_keeps_them() {
    let env = Env::new();
    env.record(&env.project_root);
    let counter = env.home_root.join("quiet-counter");
    let fail = env.home_root.join("quiet-fail");
    let command = format!(
        "n=$(cat {c} 2>/dev/null || echo 0); n=$((n+1)); echo $n > {c}; printf pass-$n; \
         test ! -e {f}",
        c = counter.display(),
        f = fail.display()
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "steady",
            "--cron",
            "*/15 * * * *",
            "--timeout",
            "1m",
            "--",
            "sh",
            "-c",
            &command,
        ],
    );
    let fire = |env: &Env, task: &str| {
        let before = run_mark(env, task);
        loop_ok(env, &["loop", "fire", task]);
        wait_for_loop_report_after(env, task, before)
    };
    let first = fire(&env, "steady");
    let second = fire(&env, "steady");
    assert_ne!(first.run_id, second.run_id);
    // Both commands that exit 0 are forgotten: no row, no home, no assist; the summary keeps the
    // newest output and counts both.
    assert!(read_loop_run_records(&env).is_empty());
    wait_until_forgotten(&env, &first);
    wait_until_forgotten(&env, &second);
    assert_eq!(workflow_assists(&env), Vec::<serde_json::Value>::new());
    let (count, last) = quiet_fires(&env, "steady").unwrap();
    assert_eq!((count, quiet_streak(&env, "steady")), (2, 2));
    assert_eq!(last.run_id, second.run_id);
    let output = last.check.as_ref().expect("quiet check");
    assert_eq!((output.output.as_str(), output.code), ("pass-2", Some(0)));
    let list: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let row = list["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|room| room["tasks"].as_array().unwrap())
        .find(|row| row["name"] == "steady")
        .unwrap();
    assert_eq!(row["quiet"]["count"], 2, "{row}");
    let shown = |env: &Env| -> serde_json::Value {
        serde_json::from_str(&loop_ok(env, &["loop", "show", "steady", "--json"])).unwrap()
    };
    let quiet_only = shown(&env);
    assert_eq!(
        (
            &quiet_only["quiet"]["count"],
            &quiet_only["quiet"]["streak"]
        ),
        (&json!(2), &json!(2)),
        "{quiet_only}"
    );
    assert_eq!(quiet_only["runs"], json!([]), "{quiet_only}");
    let logs = loop_ok(&env, &["loop", "logs", "steady"]);
    assert_eq!(
        logs.matches("2 quiet fires · 2 in a row").count(),
        1,
        "{logs}"
    );

    // A failure resets the streak and keeps the count and the last quiet output.
    std::fs::write(&fail, "").unwrap();
    let failed = fire(&env, "steady");
    assert_eq!(failed.result, LoopRunResult::Failed);
    assert!(has_home(&env, &failed));
    // The report appends its row first and resets the stored streak after it.
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while quiet_streak(&env, "steady") != 0 {
        assert!(
            Instant::now() < deadline,
            "the failure never reset the streak"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let (count, last) = quiet_fires(&env, "steady").unwrap();
    assert_eq!(count, 2);
    assert_eq!(last.run_id, second.run_id);
    // A failed command that launched nothing records the run's start and its end, and no step.
    let failed_run = failed.run_id.as_deref().unwrap();
    let assists: Vec<_> = workflow_assists(&env)
        .iter()
        .map(|assist| {
            (
                assist["assist"].clone(),
                assist["run"].clone(),
                assist["task"].clone(),
                assist["state"].clone(),
            )
        })
        .collect();
    assert_eq!(
        assists,
        [
            (
                json!("workflow_start"),
                json!(failed_run),
                json!("steady"),
                serde_json::Value::Null
            ),
            (
                json!("workflow_end"),
                json!(failed_run),
                serde_json::Value::Null,
                json!("failed")
            ),
        ]
    );
    let show = loop_ok(&env, &["loop", "show", "steady"]);
    assert!(
        show.contains("HISTORY (newest first)")
            && show.contains("quiet successes: 2, newest")
            && show.contains("✗ exit 1")
            && show.contains("last output: pass-3"),
        "{show}"
    );
    let quiet_then_failure = shown(&env);
    assert_eq!(
        (
            &quiet_then_failure["quiet"]["count"],
            &quiet_then_failure["quiet"]["streak"],
            &quiet_then_failure["runs"][0]["result"],
        ),
        (&json!(2), &json!(0), &json!("failed")),
        "{quiet_then_failure}"
    );
    // The failed row carries the command's exit and output.
    let check = quiet_then_failure["runs"][0]["check"].clone();
    assert_eq!(
        (&check["code"], &check["output"]),
        (&json!(1), &json!("pass-3")),
        "{quiet_then_failure}"
    );
    // Its log path names the finished home the report releases the run to.
    let log = std::path::PathBuf::from(check["output_path"].as_str().unwrap());
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while !log.is_file() {
        assert!(Instant::now() < deadline, "no log at {}", log.display());
        std::thread::sleep(Duration::from_millis(25));
    }
    // The next quiet fire reads healthy again.
    std::fs::remove_file(&fail).unwrap();
    fire(&env, "steady");
    let show = loop_ok(&env, &["loop", "show", "steady"]);
    assert!(
        show.contains("quiet successes: 1 since the failure")
            && show.contains("last output: pass-4"),
        "{show}"
    );
    let failure_then_quiet = shown(&env);
    assert_eq!(
        (
            &failure_then_quiet["quiet"]["count"],
            &failure_then_quiet["quiet"]["streak"],
            failure_then_quiet["runs"].as_array().map(Vec::len),
        ),
        (&json!(3), &json!(1), Some(1)),
        "{failure_then_quiet}"
    );
    assert_eq!(read_loop_run_records(&env).len(), 1);

    // A one-shot's quiet success has no task row left to summarize it: it keeps its row and home.
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "solo",
            "--at",
            "07:00",
            "--timeout",
            "1m",
            "--",
            "printf",
            "once",
        ],
    );
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "solo",
    );
    loop_ok(&env, &["loop", "run", "solo"]);
    let solo = wait_for_loop_report(&env, "solo");
    assert_eq!(solo.result, LoopRunResult::Completed);
    assert!(quiet_fires(&env, "solo").is_none());
    let rows: Vec<_> = read_loop_run_records(&env)
        .into_iter()
        .filter(|row| row.task == "solo")
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    // The run strikes its report after the row lands.
    wait_until_finished(&env, &solo);
}

#[cfg(unix)]
#[test]
fn a_run_collected_before_its_launch_memory_is_remembered_only_when_it_succeeded() {
    for succeeded in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        crate::common::room::seed_sidebar_heartbeat(
            &env.runtime_paths(),
            MuxName::Zellij,
            &env.resolve_workspace(&env.project_root).session_name,
            "quick",
        );
        let command = if succeeded { "true" } else { "false" };
        write_loop_config(
            &env,
            &format!(
                "[tasks.quick]\nargs = ['{command}']\ntimeout = '1m'\nroot = {:?}\n\
                 when = [\"pr=open\"]\nrepeat = true\nonce-per-checkout = true\n",
                env.project_root
            ),
        );
        let evidence =
            json!({"when":"pr=open", "hold":null, "held_ms":0, "readings":{"pr":"open"}})
                .to_string();
        let fire = || {
            let mut fire = env.rimz();
            fire.args(["loop", "run", "quick", "--condition-json", &evidence]);
            fire
        };
        // A quiet success leaves its summary; a failure keeps its own row.
        let collected = || {
            if succeeded {
                quiet_fires(&env, "quick").map_or(0, |(count, _)| count)
            } else {
                read_loop_run_records(&env).len() as u64
            }
        };
        let remembered = || holds_a_checkout(&env, "quick");

        // Hold the launcher before it writes launch memory until the run's collection is done.
        let hold = crate::common::DeliveryRendezvous::new(&env, "launch-memory");
        let launcher = fire()
            .env("RIMZ_TEST_LOOP_BEFORE_LAUNCH_MEMORY", &hold.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut release = hold.arrive();
        let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
        while collected() != 1 {
            assert!(
                Instant::now() < deadline,
                "the held run was never collected"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        release.write_all(&[1]).unwrap();
        let output = launcher.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(remembered(), succeeded, "{command}: launch memory");

        // The same condition stretch fires again: only a forgotten run lets it start another.
        let output = fire().output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let expected = if succeeded { 1 } else { 2 };
        let deadline = Instant::now() + Duration::from_secs(if succeeded { 2 } else { 60 });
        while collected() != expected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            collected(),
            expected,
            "{command}: runs after the second fire"
        );
    }
}

#[test]
fn loop_check_outcomes_report_once_and_render_from_their_runs() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "history",
            "--cron",
            "*/15 * * * *",
            "--",
            "sh",
            "-c",
            "printf healthy",
        ],
    );
    loop_ok(&env, &["loop", "fire", "history"]);
    let healthy = wait_for_loop_report(&env, "history");
    assert_eq!(healthy.result, LoopRunResult::Completed);
    let journal = loop_run_journal(&env, &env.project_root, &healthy);
    assert!(journal.contains("healthy"), "{journal}");
    // The passing check is a quiet fire: no row, and one block from its task's quiet summary.
    assert!(read_loop_run_records(&env).is_empty());
    let logs = loop_ok(&env, &["loop", "logs", "history"]);
    assert!(
        logs.contains("1 quiet fire · 1 in a row") && logs.contains("healthy"),
        "{logs}"
    );
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "history",
            "--cron",
            "*/15 * * * *",
            "--",
            "sh",
            "-c",
            "printf broken; definitely-missing-rimz-loop-command",
        ],
    );
    let before = run_mark(&env, "history");
    loop_ok(&env, &["loop", "fire", "history"]);
    let broken = wait_for_loop_report_after(&env, "history", before);
    assert_eq!(broken.result, LoopRunResult::Failed);
    let journal = loop_run_journal(&env, &env.project_root, &broken);
    assert!(journal.contains("broken"), "{journal}");
    assert_eq!(read_loop_run_records(&env).len(), 1);

    // The views read each fire's command output from its run's journal.
    let show = loop_ok(&env, &["loop", "show", "history"]);
    assert!(
        show.contains("HISTORY (newest first)")
            && show.contains("✗ exit 127")
            && show.contains("broken"),
        "{show}"
    );
    let logs = loop_ok(&env, &["loop", "logs", "history"]);
    assert!(
        logs.contains("broken") && logs.contains(broken.run_id.as_deref().unwrap()),
        "{logs}"
    );
    let failed = loop_ok(&env, &["loop", "logs", "history", "--failed"]);
    assert!(
        failed.contains("broken") && !failed.contains("healthy"),
        "{failed}"
    );
}

#[cfg(unix)]
#[test]
fn loop_scheduled_one_shot_consumption_follows_preflight_boundary() {
    let dispatch = Env::new();
    dispatch.record(&dispatch.project_root);
    dispatch.install_agent_hooks("claude");
    crate::common::trust_claude_project(&dispatch, &dispatch.project_root);
    loop_ok(
        &dispatch,
        &[
            "loop",
            "add",
            "dispatch-fails",
            "--at",
            "07:00",
            "--",
            "true",
        ],
    );
    let empty_path = dispatch.home_root.join("empty-path");
    std::fs::create_dir_all(&empty_path).expect("empty PATH");
    let shell = write_fake_login_shell(&dispatch, "loop-preflight-test-sh", &[]);
    // A live room: the fire births none, so nothing before the run needs a multiplexer.
    crate::common::room::seed_sidebar_heartbeat(
        &dispatch.runtime_paths(),
        MuxName::Zellij,
        &dispatch
            .resolve_workspace(&dispatch.project_root)
            .session_name,
        "dispatch",
    );
    let output = dispatch
        .rimz()
        .env("SHELL", shell)
        .env("PATH", &empty_path)
        .args(["loop", "run", "dispatch-fails"])
        .output()
        .expect("run scheduled spawn");
    // The run started, so the one-shot is spent, whatever its step then meets.
    assert!(output.status.success(), "{output:?}");
    assert!(
        !read_loop_instances(&dispatch)
            .0
            .contains_key("dispatch-fails")
    );
    // The spent one-shot's row is gone; the run it started holds the fire until it reports. The
    // detached run may already have ended, so a live run counts in any state. Its report row is
    // written before its home leaves the live directory, so reading the row second misses neither.
    let state = dispatch.state_path_for(&dispatch.project_root);
    let runs = rimz::store::workflow_run::list(&state).unwrap();
    let task = task_id(&dispatch, "dispatch-fails");
    assert!(
        runs.iter()
            .any(|run| rimz::harness::schedule::attention::started_by(run, &task))
            || read_loop_run_records(&dispatch)
                .iter()
                .any(|row| row.task == "dispatch-fails" && row.run_id.is_some()),
        "no run for the spent one-shot: {runs:?}"
    );
}

#[test]
fn loop_poll_until_delivers_once_or_expires() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-loop-until", "feature-loop");
    // `loop add --until` refuses; a stored `--until` row still runs, one run per fire.
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "green".to_owned(),
            TaskEntry {
                wait: Some(TaskTarget {
                    kind: AgentKind::new_unchecked("claude"),
                    session: AgentSessionId::from("sess-loop-until"),
                    handle: "@claude".to_owned(),
                }),
                prompt: Some("merge now".to_owned()),
                root: env.project_root.clone(),
                cron: Some("*/2 * * * *".to_owned()),
                deadline: Some(Timestamp::now() + SignedDuration::from_mins(30)),
                ..TaskEntry::default()
            },
        )])),
    );
    loop_ok(&env, &["loop", "run", "green"]);
    // The delivery consumes the row.
    wait_for_loop_run_records(&env, "green's delivery", |records| {
        records
            .iter()
            .any(|record| record.task == "green" && record.result == LoopRunResult::Delivered)
    });
    assert_pending_message(&env, "sess-loop-until", "merge now");
    wait_for_loop_run_records(&env, "the acted --until row's removal", |_| {
        !read_loop_instances(&env).0.contains_key("green")
    });

    let expired = Env::new();
    expired.record(&expired.project_root);
    write_loop_instances(
        &expired,
        Tasks(BTreeMap::from([(
            "expired".to_owned(),
            TaskEntry {
                wait: Some(TaskTarget {
                    kind: AgentKind::new_unchecked("claude"),
                    session: AgentSessionId::from("sess-expired"),
                    handle: "@claude".to_owned(),
                }),
                prompt: Some("too late".to_owned()),
                root: expired.project_root.clone(),
                cron: Some("*/2 * * * *".to_owned()),
                deadline: Some(Timestamp::from_second(1).unwrap()),
                ..TaskEntry::default()
            },
        )])),
    );
    loop_ok(&expired, &["loop", "run", "expired"]);
    assert!(read_loop_instances(&expired).0.is_empty());
    let records = read_loop_run_records(&expired);
    assert_eq!(
        records.len(),
        1,
        "a prepare-time Done result must append exactly one terminal row"
    );
    assert_eq!(records[0].result, LoopRunResult::Expired);
    assert!(
        expired
            .store()
            .list_pending_messages()
            .expect("messages")
            .is_empty()
    );
}

#[test]
fn loop_list_uses_room_arm_stamp_for_next_fire() {
    let env = Env::new();
    write_loop_config(
        &env,
        &format!(
            "[tasks.next]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n",
            env.project_root.display()
        ),
    );
    let list = loop_ok(&env, &["loop", "list"]);
    assert!(
        list.lines().any(|line| {
            line.starts_with("⊘ no room") && line.contains("next") && line.contains("every minute")
        }),
        "{list}"
    );
    write_loop_fire_state(
        &env,
        BTreeMap::from([(
            "next".to_owned(),
            Timestamp::now() - SignedDuration::from_secs(16 * 60),
        )]),
    );
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    let list = loop_ok(&env, &["loop", "list"]);
    assert!(
        list.lines().any(|line| line.starts_with("! late")
            && line.contains("next")
            && line.contains("due")),
        "{list}"
    );
}

#[test]
fn malformed_schedule_stays_visible_and_manual_action_remains_runnable() {
    let env = Env::new();
    env.record(&env.project_root);
    write_loop_config(
        &env,
        &format!(
            "[tasks.invalid]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"0 7 * *\"\n",
            env.project_root.display()
        ),
    );

    let list = loop_ok(&env, &["loop", "list"]);
    let show = loop_ok(&env, &["loop", "show", "invalid"]);
    let fire = loop_ok(&env, &["loop", "fire", "invalid"]);

    assert!(
        list.lines().any(|line| {
            line.starts_with("✗ invalid")
                && line.contains("invalid")
                && line.contains("invalid trigger")
        }) && show.contains("invalid · ✗ invalid\n")
            && show.contains("✗ invalid: schedule `invalid`")
            && fire.contains("launched"),
        "{list}\n{show}\n{fire}"
    );
    wait_for_loop_report(&env, "invalid");

    env.install_agent_hooks("claude");
    register_running_agent(&env, "manual-invalid-session", "feature-manual");
    let mut config: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
    let entry = config.tasks.0.get_mut("invalid").unwrap();
    entry.args.clear();
    entry.timeout = None;
    entry.wait = Some(TaskTarget {
        kind: AgentKind::new_unchecked("claude"),
        session: AgentSessionId::from("manual-invalid-session"),
        handle: "@claude#feature-manual".to_owned(),
    });
    write_loop_config(&env, &toml::to_string(&config).unwrap());
    let fire = loop_ok(&env, &["loop", "fire", "invalid"]);
    assert!(fire.contains("delivered"), "{fire}");
}

#[test]
fn loop_legacy_run_record_renders_through_list_and_show() {
    let env = Env::new();
    write_loop_config(
        &env,
        &format!(
            "[tasks.legacy]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n",
            env.project_root.display()
        ),
    );
    append_legacy_loop_record(&env, "legacy", LoopRunResult::Completed);
    let list = loop_ok(&env, &["loop", "list"]);
    let show = loop_ok(&env, &["loop", "show", "legacy"]);
    assert!(
        list.lines().any(|line| {
            line.contains("legacy") && line.contains("ago") && line.contains("every 15m")
        }) && show.contains("legacy · ⊘ no room\n")
            && show.contains("HISTORY (newest first)")
            && show.contains("✓ ok")
            && !show.contains("LAST RUN")
            && !show.contains("RECENT RUNS")
            && !show.contains("MODE")
            && !show.contains("last failure"),
        "{list}\n{show}"
    );
    assert!(show.contains("  runs true\n"), "{show}");
    assert!(
        show.lines()
            .any(|line| line.trim_start().starts_with("from "))
            && !show.contains("throttle:")
            && !show.contains("THROTTLE"),
        "{show}"
    );
}

#[cfg(unix)]
#[test]
fn loop_show_wait_survives_unavailable_workspace_enrichment() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let git_bin = env.home_root.join("git-bin");
    let git = write_path_shim(&git_bin, "git", "exit 1");
    std::fs::set_permissions(git, std::fs::Permissions::from_mode(0o644)).unwrap();
    write_loop_config(
        &env,
        &format!(
            "[tasks.wake]\nroot = {:?}\ncron = \"0 * * * *\"\n\
             wait = {{ kind = \"claude\", session = \"session\", handle = \"@reader\" }}\n",
            env.project_root,
        ),
    );
    let output = env
        .rimz()
        .env("PATH", git_bin)
        .args(["loop", "show", "wake"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "workspace enrichment must not prevent showing the task: {output:?}"
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("@reader") && !text.contains(" (you)"),
        "{text}"
    );
}

#[test]
fn loop_show_wait_survives_unreadable_store_enrichment() {
    let env = Env::new();
    write_loop_config(
        &env,
        &format!(
            "[tasks.wake]\nroot = {:?}\ncron = \"0 * * * *\"\n\
             wait = {{ kind = \"claude\", session = \"session\", handle = \"@reader\" }}\n",
            env.project_root,
        ),
    );
    let store = env.store();
    let events = rimz::StatePaths::history_paths(&store.paths().root).events_log;
    std::fs::create_dir_all(events).unwrap();
    assert!(store.snapshot_cached().is_err());
    let output = env.rimz().args(["loop", "show", "wake"]).output().unwrap();
    assert!(
        output.status.success(),
        "store enrichment must not prevent showing the task: {output:?}"
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("@reader") && !text.contains(" (you)"),
        "{text}"
    );
}

#[test]
fn loop_overlap_records_the_holder_and_keeps_the_task() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "overlap",
    );
    loop_ok(
        &env,
        &["loop", "add", "busy", "--cron", "0 * * * *", "--", "true"],
    );
    let holder = RunLockInfo {
        pid: 42_424,
        started_at: Timestamp::now() - SignedDuration::from_secs(25 * 60),
    };
    let lock_file = hold_loop_run_lock(&task_run_lock_path(&env, "busy"), &holder);

    let run = loop_ok(&env, &["loop", "run", "busy"]);
    assert!(
        run.contains("previous run still active (pid 42424, started 25m ago) — skipped"),
        "{run}"
    );
    let config: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
    assert!(config.tasks.0.contains_key("busy"));
    let record = last_loop_record(&env);
    assert_eq!(record.result, LoopRunResult::Overlapped);
    let show = loop_ok(&env, &["loop", "show", "busy"]);
    assert!(
        show.starts_with("busy · ▸ running\n")
            && show.contains("hourly · running 25m of 2h timeout\n")
            && show.contains("  → stop it: rimz loop stop busy\n")
            && show.contains("○ overlapped")
            && show.contains("waited on pid 42424")
            && !show.contains("LAST RUN"),
        "{show}"
    );
    let logs = loop_ok(&env, &["loop", "logs", "busy"]);
    assert!(
        logs.contains("○ overlapped") && logs.ends_with("\n\n▸ running 25m · pid 42424\n"),
        "{logs}"
    );
    let failed = loop_ok(&env, &["loop", "logs", "busy", "--failed"]);
    assert!(!failed.contains("▸ running"), "{failed}");
    let json = loop_ok(&env, &["loop", "show", "busy", "--json"]);
    assert!(json.contains("\"result\": \"overlapped\""), "{json}");
    let json: serde_json::Value = serde_json::from_str(&json).expect("show json");
    assert_eq!(
        (
            record.error.as_deref(),
            logs.contains("previous run still active — skipped"),
            logs.contains("holder: pid 42424 · started 25m before this fire"),
            &json["runs"][0]["holder"]["pid"],
        ),
        (
            Some("previous run still active — skipped"),
            true,
            true,
            &json!(42424),
        ),
        "{logs}\n{json}"
    );
    assert_eq!(
        json["running"],
        json!({ "pid": 42_424, "started_at": holder.started_at, "run_id": null })
    );
    lock_file.unlock().expect("unlock loop run lock");
    let json = loop_ok(&env, &["loop", "show", "busy", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&json).expect("show json");
    assert!(json["running"].is_null(), "{json}");
    assert!(
        json.as_object()
            .is_some_and(|keys| keys.contains_key("running")
                && !keys.contains_key("held")
                && !keys.contains_key("waiting")),
        "{json}"
    );
}

#[test]
fn loop_list_shows_a_running_task_beside_its_last_result() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    loop_ok(
        &env,
        &["loop", "add", "busy", "--cron", "0 * * * *", "--", "true"],
    );
    loop_ok(&env, &["loop", "fire", "busy"]);
    // The fire returns once its run starts; LAST reads the run's report.
    wait_for_loop_report(&env, "busy");
    let row = |list: &str, needle: &str| -> Vec<String> {
        list.lines()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("no `{needle}` line: {list}"))
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    };

    let list = loop_ok(&env, &["loop", "list"]);
    assert_eq!(
        row(&list, "STATUS"),
        ["STATUS", "NAME", "LAST", "NEXT", "TRIGGER"]
    );
    let idle = row(&list, "busy");
    assert_eq!(&idle[..3], ["✓", "ok", "busy"], "{list}");
    assert!(!list.contains("▸ running"), "{list}");

    let holder = RunLockInfo {
        pid: 42_424,
        started_at: Timestamp::now() - SignedDuration::from_secs(3 * 60),
    };
    let lock_file = hold_loop_run_lock(&task_run_lock_path(&env, "busy"), &holder);
    let list = loop_ok(&env, &["loop", "list"]);
    let running = row(&list, "busy");
    assert_eq!(&running[..3], ["▸", "running", "busy"], "{list}");
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    assert_eq!(value["rooms"][0]["tasks"][0]["last"]["result"], "completed");
    assert_eq!(
        value["rooms"][0]["tasks"][0]["running_since"],
        json!(holder.started_at)
    );
    lock_file.unlock().expect("unlock loop run lock");
}

#[test]
fn loop_list_adds_one_row_per_held_lock_no_task_claims() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    loop_ok(
        &env,
        &["loop", "add", "fan", "--cron", "0 * * * *", "--", "true"],
    );
    let holder = RunLockInfo {
        pid: 42_424,
        started_at: Timestamp::now() - SignedDuration::from_secs(3 * 60),
    };
    let _locks = ["fan", "fan-ws_0123456789abcdef01234567", "later"]
        .map(|name| hold_loop_run_lock(&loop_run_lock_path(&env, name), &holder));

    let list = loop_ok(&env, &["loop", "list"]);
    assert!(
        list.lines().any(|line| {
            line.starts_with("▸ running")
                && line.contains("fan")
                && line.contains("3m ago")
                && line.contains("hourly")
        }),
        "{list}"
    );
    assert!(
        list.lines().any(|line| {
            line.starts_with("▸ running")
                && line.contains("later")
                && line.contains("3m ago")
                && line.contains("one-shot fired")
        }),
        "{list}"
    );
    assert!(!list.contains("ONE-OFFS"), "{list}");
    assert!(!list.contains("fan-ws_0123456789abcdef01234567"), "{list}");
    let expanded = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        !expanded.contains("fan-ws_0123456789abcdef01234567"),
        "{expanded}"
    );
}

#[test]
fn loop_list_warns_once_when_the_run_locks_cannot_be_listed() {
    let env = Env::new();
    env.record(&env.project_root);
    for name in ["first", "second"] {
        loop_ok(
            &env,
            &["loop", "add", name, "--cron", "0 * * * *", "--", "true"],
        );
    }
    // A file where the locks directory belongs makes listing it fail.
    let locks = loop_run_lock_path(&env, "first");
    let locks = locks.parent().expect("locks directory");
    let _ = std::fs::remove_dir_all(locks);
    std::fs::create_dir_all(locks.parent().expect("runtime root")).unwrap();
    std::fs::write(locks, "").unwrap();

    let list = env.rimz().args(["loop", "list"]).output().unwrap();
    let stderr = String::from_utf8(list.stderr).unwrap();
    let stdout = String::from_utf8(list.stdout).unwrap();
    assert!(list.status.success(), "loop list: {stderr}");
    assert!(
        stderr.matches("warning:").count() == 1
            && stderr.contains(locks.to_str().expect("utf-8 locks path"))
            && stderr.contains("no active run is shown"),
        "loop list: {stderr}"
    );
    assert!(
        stdout.contains("first") && stdout.contains("second") && !stdout.contains("▸ running"),
        "{stdout}"
    );
}

#[test]
fn loop_watch_keeps_acting_results_after_skipped_signals() {
    use rimz::harness::schedule::run_log::SignalRecord;

    let env = Env::new();
    seed_loop_watch_room(&env);
    write_loop_config(
        &env,
        &toml::to_string(&LoopConfig {
            tasks: Tasks(
                ["good", "bad", "heard"]
                    .map(|name| {
                        (
                            name.into(),
                            TaskEntry {
                                root: env.project_root.clone(),
                                args: vec!["true".to_owned()],
                                timeout: Some("1m".to_owned()),
                                when: Some(vec!["ci=failed".into()]),
                                repeat: true,
                                ..TaskEntry::default()
                            },
                        )
                    })
                    .into(),
            ),
            ..LoopConfig::default()
        })
        .unwrap(),
    );
    let mut records = Vec::new();
    for (name, result) in [
        ("good", LoopRunResult::Completed),
        ("bad", LoopRunResult::Failed),
    ] {
        let mut record = LoopRunRecord::new(name, result, LoopRunMode::Manual, 0);
        record.root = Some(env.project_root.clone());
        record.at = Timestamp::now() - SignedDuration::from_mins(10);
        records.push(record);
    }
    for minutes in [7, 6, 5] {
        for name in ["good", "bad", "heard"] {
            let mut record =
                LoopRunRecord::new(name, LoopRunResult::SignalSkipped, LoopRunMode::Manual, 0);
            record.root = Some(env.project_root.clone());
            record.at = Timestamp::now() - SignedDuration::from_mins(minutes);
            record.signal = Some(SignalRecord {
                name: "ci.passed".parse().unwrap(),
                payload: serde_json::Map::new(),
            });
            records.push(record);
        }
    }
    write_loop_run_records(&env, &records);

    let output = loop_watch_frames(
        &env,
        &[
            "✓ 10m ago",
            "✗ failed 10m ago",
            "✗ 1 needs you",
            "heard ci.passed 5m ago",
        ],
    );
    let good = output.lines().find(|line| line.contains("good")).unwrap();
    assert!(good.contains("✓ 10m ago"), "{output}");
    let bad = output.lines().find(|line| line.contains("bad")).unwrap();
    assert!(bad.contains("✗ failed 10m ago"), "{output}");
    assert!(output.contains("✗ 1 needs you"), "{output}");
    assert!(output.contains("heard ci.passed 5m ago"), "{output}");
    assert!(!output.contains("skipped"), "{output}");
}

#[test]
fn loop_watch_picks_up_a_quiet_fire_that_appends_nothing_to_the_log() {
    let env = Env::new();
    env.record(&env.project_root);
    seed_loop_watch_room(&env);
    loop_ok(
        &env,
        &["loop", "add", "hushed", "--cron", "0 * * * *", "--", "true"],
    );
    let frame = loop_watch_across(
        &env,
        &["hushed", "never fired"],
        || {
            let before = run_mark(&env, "hushed");
            loop_ok(&env, &["loop", "fire", "hushed"]);
            wait_for_loop_report_after(&env, "hushed", before);
        },
        // Any age: under load the watch may first repaint seconds after the fire.
        &["hushed", "✓ ", " ago"],
    );
    let hushed = frame.lines().find(|line| line.contains("hushed")).unwrap();
    assert!(hushed.contains('✓'), "{frame}");
    assert!(!frame.contains("never fired"), "{frame}");
    assert!(read_loop_run_records(&env).is_empty());
}

#[test]
fn loop_watch_scopes_to_the_whole_callers_room() {
    let env = Env::new();
    seed_loop_watch_room(&env);
    let checkout = env.home_root.join("checkout");
    let elsewhere = env.home_root.join("elsewhere");
    std::fs::create_dir(&checkout).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    // Opening another room's instances would block the first repaint.
    let remote_instances = env
        .state_path_for(&elsewhere)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(remote_instances.parent().unwrap()).unwrap();
    nix::unistd::mkfifo(&remote_instances, nix::sys::stat::Mode::S_IRWXU).unwrap();
    write_loop_config(
        &env,
        &toml::to_string(&LoopConfig {
            tasks: Tasks(BTreeMap::from([
                (
                    "local".into(),
                    TaskEntry {
                        root: env.project_root.clone(),
                        args: vec!["true".to_owned()],
                        timeout: Some("1m".to_owned()),
                        cron: Some("0 * * * *".into()),
                        ..TaskEntry::default()
                    },
                ),
                (
                    "bound".into(),
                    TaskEntry {
                        root: env.project_root.clone(),
                        dir: Some(checkout),
                        args: vec!["true".to_owned()],
                        timeout: Some("1m".to_owned()),
                        cron: Some("0 * * * *".into()),
                        ..TaskEntry::default()
                    },
                ),
                (
                    "remote-task".into(),
                    TaskEntry {
                        root: elsewhere,
                        args: vec!["true".to_owned()],
                        timeout: Some("1m".to_owned()),
                        cron: Some("0 * * * *".into()),
                        ..TaskEntry::default()
                    },
                ),
            ])),
            ..LoopConfig::default()
        })
        .unwrap(),
    );

    let output = loop_watch_frames(&env, &["local", "bound"]);
    assert!(
        output.contains("local") && output.contains("bound"),
        "{output}"
    );
    assert!(
        !output.contains("remote-task") && !output.contains("~/elsewhere"),
        "{output}"
    );
}

#[test]
fn loop_watch_shows_a_run_whose_task_row_is_gone() {
    let env = Env::new();
    seed_loop_watch_room(&env);
    env.record(&env.project_root);
    let holder = RunLockInfo {
        pid: 42_424,
        started_at: Timestamp::now() - SignedDuration::from_secs(3 * 60),
    };
    let _lock = hold_loop_run_lock(&loop_run_lock_path(&env, "later"), &holder);

    let output = loop_watch_frames(&env, &["▸ 1 running", "later", "▸ running 3m"]);

    assert!(
        output.contains("▸ 1 running")
            && output.contains("later")
            && output.contains("▸ running 3m")
            && !output.contains("next:")
            && !output.contains("no loop tasks"),
        "{output}"
    );
}

#[test]
fn loop_watch_stays_silent_when_a_task_run_lock_cannot_be_read() {
    let env = Env::new();
    seed_loop_watch_room(&env);
    loop_ok(
        &env,
        &["loop", "add", "probe", "--cron", "0 * * * *", "--", "true"],
    );
    // A directory where the run lock file belongs makes opening the lock fail.
    std::fs::create_dir_all(loop_run_lock_path(&env, "probe")).unwrap();

    let output = loop_watch_frames(&env, &["probe", "never fired"]);

    assert!(
        output.contains("probe")
            && !output.contains("▸ running")
            && !output.contains("warning")
            && !output.contains("cannot read"),
        "{output}"
    );
}

#[test]
fn loop_watch_stays_silent_when_the_locks_directory_cannot_be_listed() {
    let env = Env::new();
    seed_loop_watch_room(&env);
    let elsewhere = env.home_root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    write_loop_config(
        &env,
        &format!(
            "[tasks.remote-task]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n",
            elsewhere.display()
        ),
    );
    // A file where the project's locks directory belongs makes listing it fail.
    let locks = loop_run_lock_path(&env, "any");
    let locks = locks.parent().expect("locks directory");
    let _ = std::fs::remove_dir_all(locks);
    std::fs::create_dir_all(locks.parent().expect("runtime root")).unwrap();
    std::fs::write(locks, "").unwrap();

    let output = loop_watch_frames(&env, &["no loop tasks; add one with `rimz loop add …`"]);

    assert!(
        output.starts_with("loop · q quit\n\nno loop tasks")
            && !output.contains("~/elsewhere")
            && !output.contains("remote-task")
            && !output.contains("~/project")
            && !output.contains("warning")
            && !output.contains("listing loop run locks"),
        "{output}"
    );
}

#[cfg(unix)]
#[test]
fn loop_stop_reaches_a_run_holding_only_a_per_checkout_lock() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &["loop", "add", "fan", "--cron", "0 * * * *", "--", "true"],
    );
    let mut runner = Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn holder");
    let holder = RunLockInfo {
        pid: runner.id(),
        started_at: Timestamp::now(),
    };
    let lock_file = hold_loop_run_lock(
        &loop_run_lock_path(&env, "fan-ws_0123456789abcdef01234567"),
        &holder,
    );

    let stop = env
        .rimz()
        .args(["loop", "stop", "fan"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn loop stop");
    // `loop stop` signals the holder only for a lock it found held.
    runner.wait().expect("holder stopped by loop stop");
    lock_file.unlock().expect("unlock loop run lock");
    let stop = stop.wait_with_output().expect("loop stop");
    let stdout = String::from_utf8_lossy(&stop.stdout);
    assert!(
        stop.status.success() && stdout.contains("loop `fan`: stopped · SIGTERM"),
        "{stdout}{}",
        String::from_utf8_lossy(&stop.stderr)
    );
}

/// `rimz loop show` lists what the task's fires launched while it is alive, by the fire stamp
/// alone: a room agent of one fire and each cell of a later fire's team. `rimz loop stop`
/// forwards a stop to each. A launch handed off by dropping `RIMZ_LOOP_FIRE` carries no
/// stamp, and another task's launch carries another task's fire: neither is listed or stopped.
#[test]
fn loop_stop_ends_and_loop_show_lists_each_alive_launch_of_the_tasks_fires() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "stamped",
            "--cron",
            "0 * * * *",
            "--timeout",
            "1m",
            "--",
            "true",
        ],
    );
    let task = task_id(&env, "stamped");
    let (first, later) = (rimz::ids::FireId::new(&task), rimz::ids::FireId::new(&task));
    let stamped = |fire: &rimz::ids::FireId, team: Option<&str>| rimz::agents::LaunchParams {
        loop_fire: Some(fire.clone()),
        team: team.map(str::to_owned),
        ..Default::default()
    };
    // Each agent sits in its own listed pane with a live process, as `agents stop` needs.
    let workspace = env.resolve_workspace(&env.project_root);
    let mut processes = Vec::new();
    let mut seed = |name: &str, pane: u64, launch: rimz::agents::LaunchParams| {
        let process = Command::new("sleep").arg("347").spawn().unwrap();
        let id = format!("launch_{name}");
        let owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            &id,
            process.id(),
        );
        processes.push(process);
        env.store()
            .append_event(&rimz::store::event::EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                rimz::store::event::AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(id.as_str()),
                    launch_id: Some(AgentSessionId::from(id.as_str())),
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch,
                    state: rimz::store::event::AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(rimz::ids::PaneId::from_parts(
                        MuxName::Zellij,
                        format!("terminal_{pane}"),
                    )),
                    runtime_owner: Some(owner),
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
    };
    seed("solo", 3, stamped(&first, None));
    seed("lead", 4, stamped(&later, Some("crew")));
    seed("member", 5, stamped(&later, Some("crew")));
    seed("handed", 6, Default::default());
    let stranger = rimz::ids::FireId::new(&rimz::ids::TaskId::new());
    seed("stranger", 7, stamped(&stranger, None));
    let panes = env.project_root.join("stop-panes.json");
    let rows = (3..=7)
        .map(|id| json!({"id": id, "is_plugin": false, "tab_id": 1, "pane_command": "claude"}))
        .collect::<Vec<_>>();
    std::fs::write(&panes, serde_json::to_vec(&rows).unwrap()).unwrap();
    let trace = env.project_root.join("stop-trace.log");

    let launches = |env: &Env| {
        let show: serde_json::Value =
            serde_json::from_str(&loop_ok(env, &["loop", "show", "stamped", "--json"])).unwrap();
        show["launches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|launch| {
                (
                    launch["address"].as_str().unwrap().to_owned(),
                    launch["what"].as_str().unwrap().to_owned(),
                    launch["fire"].as_str().unwrap().to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let listed = launches(&env);
    let names = listed
        .iter()
        .map(|(address, what, fire)| {
            assert_eq!(what, "agent", "{listed:?}");
            let name = address.trim_start_matches('@').split('#').next().unwrap();
            let expected = if name == "solo" { &first } else { &later };
            assert_eq!(fire, expected.as_str(), "{listed:?}");
            name.to_owned()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        names,
        BTreeSet::from(["solo".to_owned(), "lead".to_owned(), "member".to_owned()]),
        "{listed:?}"
    );
    let text = loop_ok(&env, &["loop", "show", "stamped"]);
    assert!(text.contains("LAUNCHES"), "{text}");
    assert!(!text.contains("rimz loop stop stamped"), "{text}");
    for (address, ..) in &listed {
        assert_eq!(text.matches(address.as_str()).count(), 1, "{text}");
    }

    let stop = env
        .rimz()
        .args(["--mux", "zellij", "loop", "stop", "stamped"])
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes)
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "2000")
        .output()
        .unwrap();
    assert!(
        stop.status.success(),
        "{}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let stopped = String::from_utf8_lossy(&stop.stdout);
    let closed = std::fs::read_to_string(&trace)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("\tclose-pane\t"))
        .filter_map(|line| {
            line.split('\t')
                .skip_while(|arg| *arg != "--pane-id")
                .nth(1)
        })
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        closed,
        BTreeSet::from(["terminal_3", "terminal_4", "terminal_5"].map(str::to_owned)),
        "only the task's launches are stopped"
    );
    for (address, ..) in &listed {
        assert!(
            stopped.contains(&format!("loop `stamped`: stopped · {address}")),
            "{stopped}"
        );
    }
    // The stop ends each stamped agent's process; its end is then the wrapper's to record.
    let deadline = Instant::now() + Duration::from_secs(10);
    let exited = |process: &mut std::process::Child| process.try_wait().unwrap().is_some();
    while !processes[..3].iter_mut().all(exited) {
        assert!(
            Instant::now() < deadline,
            "a stamped agent's process outlived the stop"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !processes[3..].iter_mut().any(exited),
        "a handed-off or other task's agent was stopped"
    );
    for mut process in processes {
        let _ = process.kill();
        let _ = process.wait();
    }
}

/// `rimz loop stop` of a task whose fire's supervised run is live stops the run's agent in
/// the pane that hosts it, not the pane the run saved. When the agent outlives its SIGTERM,
/// the stop fails with a line naming the task, the reason, and the command that finishes it,
/// which does once the process is gone. That command names the task's room with `--root`,
/// whether the stop named it so or ran from a shell pinned to another room.
#[test]
fn loop_stop_ends_a_fire_runs_agent_in_whatever_pane_hosts_it() {
    for case in [
        "ends",
        "ignores term, --root",
        "ignores term, pinned elsewhere",
    ] {
        let ignores_term = case != "ends";
        let env = Env::new();
        env.record(&env.project_root);
        let elsewhere = env.home_root.join("elsewhere");
        env.record(&elsewhere);
        let pin = env.resolve_workspace(&elsewhere);
        loop_ok(
            &env,
            &[
                "loop",
                "add",
                "printed",
                "--cron",
                "0 * * * *",
                "--",
                "true",
            ],
        );
        let fire = rimz::ids::FireId::new(&task_id(&env, "printed"));
        let ready = env.project_root.join("agent.ready");
        let mut process = Command::new("sh")
            .args([
                "-c",
                r#"[ "$1" = 1 ] && trap "" TERM; : > "$0"; exec sleep 349"#,
            ])
            .arg(&ready)
            .arg(if ignores_term { "1" } else { "0" })
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "the agent never got ready");
            std::thread::sleep(Duration::from_millis(10));
        }
        let workspace = env.resolve_workspace(&env.project_root);
        env.store()
            .append_event(&rimz::store::event::EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                rimz::store::event::AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "printed-session".into(),
                    launch_id: Some("launch_printed".into()),
                    agent_name: "printed".to_owned(),
                    agent_name_explicit: true,
                    launch: Default::default(),
                    state: rimz::store::event::AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(rimz::ids::PaneId::from_parts(MuxName::Zellij, "terminal_3")),
                    runtime_owner: Some(rimz::store::runtime::process_owner(
                        rimz::pane::RuntimeOwnerKind::Agent,
                        "printed-session",
                        process.id(),
                    )),
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let mut run = RunRecord::new(
            env.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "go".to_owned(),
            env.project_root.clone(),
        );
        run.status = RunStatus::Running;
        run.loop_fire = Some(fire);
        run.launch_id = Some("launch_printed".into());
        run.agent_id = Some("printed-session".into());
        run.agent_name = Some("printed".to_owned());
        run.pane_id = Some(rimz::ids::PaneId::from_parts(MuxName::Zellij, "terminal_9"));
        rimz::harness::run::create(env.store().paths(), &run).unwrap();
        let panes = env.project_root.join("stop-panes.json");
        std::fs::write(
            &panes,
            serde_json::to_vec(&[json!({
                "id": 3, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": "claude"
            })])
            .unwrap(),
        )
        .unwrap();
        let trace = env.project_root.join("stop-trace.log");
        let stop = |args: &[&str]| {
            let mut command = env.rimz();
            if case == "ignores term, pinned elsewhere" {
                command
                    .env("RIMZ_PROJECT_ROOT", &pin.project_root)
                    .env("RIMZ_WORKSPACE_ID", pin.workspace_id.as_str());
            }
            command
                .args(["--mux", "zellij"])
                .args(args)
                .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
                .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
                .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes)
                .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "1000")
                .output()
                .unwrap()
        };
        let root = workspace.project_root.display().to_string();
        let output = if case == "ignores term, --root" {
            stop(&["--root", &root, "loop", "stop", "printed"])
        } else {
            stop(&["loop", "stop", "printed"])
        };
        let closed = std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("\tclose-pane\t"))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(closed.len(), 1, "{output:?}");
        assert!(closed[0].contains("\t--pane-id\tterminal_3"), "{closed:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(&format!("loop `printed`: stopped · run {}", run.run_id)),
            "{output:?}"
        );
        assert_eq!(
            rimz::harness::run::load(env.store().paths(), &run.run_id)
                .unwrap()
                .status,
            RunStatus::Canceled
        );
        if !ignores_term {
            assert!(output.status.success(), "{output:?}");
            assert!(process.try_wait().unwrap().is_some(), "its process is gone");
            continue;
        }
        assert!(!output.status.success(), "{output:?}");
        let finish = format!("rimz --root {root} agents stop {}", run.run_id);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "loop `printed`: printed was not stopped: @printed: its process {} is still \
                 running after RimZ sent it SIGTERM; run `{finish}` to finish the stop",
                process.id()
            )),
            "{stderr}"
        );
        process.kill().unwrap();
        process.wait().unwrap();
        let finished = stop(&finish.split(' ').skip(1).collect::<Vec<_>>());
        assert!(finished.status.success(), "{finished:?}");
    }
}

#[test]
fn loop_stop_without_active_run_reports_no_active_run() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "idle",
            "--cron",
            "*/15 * * * *",
            "--",
            "true",
        ],
    );
    let stopped = loop_ok(&env, &["loop", "stop", "idle"]);
    assert!(stopped.contains("loop `idle`: no active run"), "{stopped}");
}

#[cfg(unix)]
#[test]
fn terminal_check_runs_interactive_shell_to_completion() {
    if which::which("bash").is_err() {
        crate::common::skip("bash not on PATH");
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "shell-probe",
            "--cron",
            "*/15 * * * *", // A bound on the failure only: the check exits on its own, and a
            // shell stopped by terminal job control is what runs into it.
            "--timeout",
            "60s",
            "--",
            "sh",
            "-c",
            "bash -i -c 'printf shell-ready'",
        ],
    );
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.args(["loop", "fire", "shell-probe"]);
    command.cwd(&env.project_root);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        bytes
    });
    child.wait().unwrap();
    drop(pair.master);
    output.join().unwrap();
    let report = wait_for_loop_report(&env, "shell-probe");
    let journal = loop_run_journal(&env, &env.project_root, &report);
    assert_eq!(report.result, LoopRunResult::Completed, "{journal}");
    assert!(journal.contains("shell-ready"), "{journal}");
}

/// The fire returns at run start while the terminal's session leader lives on, as a user's
/// shell does, so the check's terminal job control must not reach it.
#[cfg(unix)]
#[test]
fn terminal_check_outlived_by_its_session_leader_runs_to_completion() {
    if which::which("bash").is_err() {
        crate::common::skip("bash not on PATH");
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "shell-probe",
            "--cron",
            "*/15 * * * *",
            "--timeout",
            "20s",
            "--",
            "sh",
            "-c",
            "bash -i -c 'printf shell-ready'",
        ],
    );
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new("sh");
    env.pin_pty_command(&mut command);
    command.args(["-c", "\"$1\" loop fire shell-probe; sleep 90", "leader"]);
    command.arg(env.rimz_bin());
    command.cwd(&env.project_root);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        bytes
    });
    let report = wait_for_loop_report(&env, "shell-probe");
    let leader_alive = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    child.wait().unwrap();
    drop(pair.master);
    output.join().unwrap();
    let journal = loop_run_journal(&env, &env.project_root, &report);
    assert!(leader_alive, "the session leader outlives the run");
    assert_eq!(report.result, LoopRunResult::Completed, "{journal}");
    assert!(journal.contains("shell-ready"), "{journal}");
}

#[cfg(unix)]
#[test]
fn manual_check_clears_the_agent_identity_overlay() {
    let env = Env::new();
    env.record(&env.project_root);
    let host_ns =
        rimz::config::Isolation::current_mount_namespace().unwrap_or_else(|| "0:0".to_owned());
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "identity",
            "--cron",
            "*/15 * * * *",
            "--",
            "sh",
            "-c",
            "test -z \"${RIMZ_AGENT_ID+x}${RIMZ_AGENT_KIND+x}${RIMZ_AGENT_NAME+x}${RIMZ_AGENT_PROFILE+x}${RIMZ_AGENT_ROLE+x}${RIMZ_AGENT_MODEL+x}${RIMZ_AGENT_EFFORT+x}${RIMZ_AGENT_BUDGET+x}${RIMZ_AGENT_PID+x}${RIMZ_RUN_ID+x}${RIMZ_TEAM+x}${RIMZ_LAUNCH_GROUP+x}${RIMZ_LAUNCH_ORDINAL+x}${RIMZ_WORKFLOW_STEP+x}${RIMZ_ISOLATION+x}${RIMZ_SANDBOX_HOST_PATHS+x}${RIMZ_HOST_MNT_NS+x}${RIMZ_HOST_RELAY+x}${RIMZ_LOOP_TRIGGER+x}${RIMZ_LOOP_BOOKED_BY+x}${RIMZ_LOOP_ON+x}${ZELLIJ_PANE_ID+x}${TMUX_PANE+x}\" && printf 'clean %s wt=%s' \"${RIMZ_CHANNEL-unset}\" \"${RIMZ_WORKTREE_PATH-unset}\"",
        ],
    );
    let output = env
        .rimz()
        .args(["loop", "fire", "identity"])
        .envs([
            ("RIMZ_CHANNEL", "probe"),
            ("RIMZ_WORKTREE_PATH", "/foreign/checkout"),
            ("RIMZ_AGENT_ID", "stale-launch"),
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_NAME", "old-name"),
            ("RIMZ_AGENT_PROFILE", "old-profile"),
            ("RIMZ_AGENT_ROLE", "old-role"),
            ("RIMZ_AGENT_MODEL", "old-model"),
            ("RIMZ_AGENT_EFFORT", "old-effort"),
            ("RIMZ_AGENT_BUDGET", "99"),
            ("RIMZ_AGENT_PID", "1"),
            ("RIMZ_RUN_ID", "run_stale"),
            ("RIMZ_TEAM", "forge"),
            ("RIMZ_LAUNCH_GROUP", "group-1"),
            ("RIMZ_LAUNCH_ORDINAL", "2"),
            ("RIMZ_WORKFLOW_STEP", "4.1"),
            ("RIMZ_ISOLATION", "scoped"),
            ("RIMZ_SANDBOX_HOST_PATHS", "[]"),
            ("RIMZ_HOST_MNT_NS", host_ns.as_str()),
            ("RIMZ_HOST_RELAY", "/tmp/fake-relay.sock"),
            ("RIMZ_LOOP_TRIGGER", "foreign trigger"),
            ("RIMZ_LOOP_BOOKED_BY", "[]"),
            ("RIMZ_LOOP_ON", "{}"),
            ("ZELLIJ_PANE_ID", "7"),
            ("TMUX_PANE", "%7"),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = wait_for_loop_report(&env, "identity");
    let journal = loop_run_journal(&env, &env.project_root, &report);
    assert_eq!(report.result, LoopRunResult::Completed, "{journal}");
    let expected = format!("clean unset wt={}", env.project_root.display());
    assert!(journal.contains(&expected), "{journal}");
}

#[cfg(unix)]
#[test]
fn loop_stop_terminates_holder_and_records_cancellation() {
    let env = Env::new();
    env.record(&env.project_root);
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "stuck",
            "--at",
            "23:59",
            "--",
            "sh",
            "-c",
            "touch check-ready; parent=$PPID; while kill -0 \"$parent\" 2>/dev/null; do sleep 1; done",
        ],
    );
    loop_ok(&env, &["loop", "run", "stuck"]);
    wait_for_path(&env.project_root.join("check-ready"));
    loop_ok(&env, &["loop", "remove", "stuck"]);
    let stopped = loop_ok(&env, &["loop", "stop", "stuck"]);
    assert!(stopped.contains("stopped · run"), "{stopped}");
    let record = wait_for_loop_report(&env, "stuck");
    assert_eq!(record.result, LoopRunResult::Canceled);
    let list = loop_ok(&env, &["loop", "list"]);
    assert!(
        list.contains("ONE-OFFS  1 fired") && list.contains("rimz loop list --all"),
        "{list}"
    );
    let expanded = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        expanded.contains("ONE-OFFS")
            && expanded.contains("stuck")
            && expanded.contains("canceled"),
        "{expanded}"
    );
}

#[test]
fn loop_commands_reject_an_unknown_name_with_a_free_lock() {
    let env = Env::new();
    env.record(&env.project_root);
    for command in ["show", "logs", "stop"] {
        let (_stdout, error) = loop_fail(&env, &["loop", command, "ghost"]);
        assert!(error.contains("no loop task named `ghost`"), "{error}");
    }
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
    run.loop_task = Some("ghost".to_owned());
    rimz::harness::run::create(&paths, &run).unwrap();
    for command in ["show", "logs", "stop"] {
        let (_stdout, error) = loop_fail(&env, &["loop", command, "ghost"]);
        assert!(error.contains("no loop task named `ghost`"), "{error}");
    }
}

#[test]
fn loop_show_and_logs_drop_only_the_active_run_when_the_lock_lookup_fails() {
    let env = Env::new();
    env.record(&env.project_root);
    // A failing check keeps its run's row, which `loop logs` still reads once the task is gone.
    loop_ok(
        &env,
        &["loop", "add", "probe", "--cron", "0 * * * *", "--", "false"],
    );
    let before = run_mark(&env, "probe");
    loop_ok(&env, &["loop", "fire", "probe"]);
    // The fire returns once its run starts; the views below read the run's report.
    wait_for_loop_report_after(&env, "probe", before);
    // A directory where the run lock file belongs makes opening the lock fail.
    for name in ["probe", "ghost"] {
        let lock = loop_run_lock_path(&env, name);
        let _ = std::fs::remove_file(&lock);
        std::fs::create_dir_all(&lock).unwrap();
    }
    let display = |command: &str| {
        let output = env
            .rimz()
            .args(["loop", command, "probe"])
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "loop {command}: {stderr}");
        assert_eq!(
            stderr.matches("cannot read the loop run lock").count(),
            1,
            "loop {command}: {stderr}"
        );
        assert!(!stdout.contains("▸ running"), "{stdout}");
        stdout
    };
    let list = env.rimz().args(["loop", "list"]).output().unwrap();
    let stderr = String::from_utf8(list.stderr).unwrap();
    let stdout = String::from_utf8(list.stdout).unwrap();
    assert!(list.status.success(), "loop list: {stderr}");
    assert_eq!(
        stderr
            .matches("cannot read the loop run lock of `probe`")
            .count(),
        1,
        "loop list: {stderr}"
    );
    assert!(
        stdout.contains("probe") && !stdout.contains("▸ running"),
        "{stdout}"
    );

    let show = display("show");
    assert!(
        show.contains("hourly") && show.contains("✗ exit 1"),
        "{show}"
    );
    loop_ok(&env, &["loop", "remove", "probe"]);
    let history = display("logs");
    assert!(history.contains("manual"), "{history}");
    let (stdout, stderr) = loop_fail(&env, &["loop", "show", "probe"]);
    assert!(stdout.is_empty(), "{stdout}");
    assert_eq!(
        stderr
            .matches("cannot read the loop run lock of `probe`")
            .count(),
        1,
        "{stderr}"
    );
    assert_eq!(
        &stderr[stderr.find("error: ").unwrap()..],
        retained_runs_refusal(&stderr, "probe", 1)
    );
    let (_stdout, error) = loop_fail(&env, &["loop", "logs", "ghost"]);
    assert!(
        error.contains("cannot read the loop run lock")
            && error.contains("no loop task named `ghost`"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn loop_add_from_an_empty_dir_caller_anchors_at_its_checkout() {
    let env = Env::new();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    let caller_cwd = env.store().paths().empty_agent_dir("caller");
    std::fs::create_dir_all(&caller_cwd).unwrap();
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some("caller".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    observation.worktree_path = Some(caller_cwd.display().to_string());
    observation.launch.checkout = Some(env.project_root.display().to_string());
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let output = calling_loop(&env, "caller")
        .current_dir(&caller_cwd)
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &env.project_root,
        ))
        .args([
            "loop",
            "add",
            "from-empty",
            "--cron",
            "0 * * * *",
            "--",
            "true",
        ])
        .output()
        .expect("rimz loop add");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let machine: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).expect("read loop config"))
            .expect("parse loop config");
    let task = &machine.tasks.0["from-empty"];
    assert_eq!(
        canonical(&task.resolved_root()),
        canonical(&env.project_root)
    );
    assert_eq!(
        task.dir, None,
        "the task must not run in the caller's empty dir"
    );
}

#[test]
fn loop_add_rejects_invalid_action_shapes() {
    let env = Env::new();
    env.record(&env.project_root);
    let cases = [
        (
            vec!["loop", "add", "missing", "--cron", "*/15 * * * *"],
            "a shell task needs its command after `--`: `rimz loop add <name> ... -- <command>`",
        ),
        (
            vec![
                "loop",
                "add",
                "wait",
                "--wait",
                "--cron",
                "*/15 * * * *",
                "--",
                "true",
            ],
            "unexpected argument '--wait'",
        ),
        (
            vec![
                "loop",
                "add",
                "repeat-clock",
                "--cron",
                "*/15 * * * *",
                "--repeat",
                "--",
                "true",
            ],
            "--repeat cannot be used with --cron; it repeats already",
        ),
        (
            vec![
                "loop",
                "add",
                "until",
                "--until",
                "1h",
                "--cron",
                "*/15 * * * *",
                "--",
                "true",
            ],
            "--until is no longer accepted; fire on a condition with --when",
        ),
        (
            vec![
                "loop",
                "add",
                "project-once",
                "--project",
                "--at",
                "12:00",
                "--",
                "true",
            ],
            "--project tasks must repeat: a repository cannot delete its own one-shot row; set --cron, or --repeat beside --when",
        ),
    ];
    for (args, expected) in cases {
        let (_stdout, error) = loop_fail(&env, &args);
        assert!(error.contains(expected), "rimz {args:?}: {error}");
    }
    for value in ["soon", "0m"] {
        let (_stdout, error) =
            loop_fail(&env, &["loop", "add", "once", "--at", value, "--", "true"]);
        assert!(
            error.contains(&format!(
                "schedule `once` has an invalid one-shot time `{value}`; use a delay above zero \
                 (`30m`, `2h`) or a clock time (`HH:MM`, `YYYY-MM-DD HH:MM`, or `<weekday> HH:MM`)"
            )),
            "--at {value}: {error}"
        );
    }
    for flag in ["--every", "--in", "--signal", "--match"] {
        let (_stdout, error) = loop_fail(&env, &["loop", "add", "old", flag, "x", "--", "true"]);
        assert!(
            error.contains(&format!("unexpected argument '{flag}' found")),
            "{flag}: {error}"
        );
    }
    assert!(read_loop_instances(&env).0.is_empty());
}

fn loop_ok(env: &Env, args: &[&str]) -> String {
    loop_ok_with_stderr(env, args).0
}

fn loop_ok_with_stderr(env: &Env, args: &[&str]) -> (String, String) {
    let output = env.rimz().args(args).output().expect("rimz loop");
    assert!(
        output.status.success(),
        "rimz {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        String::from_utf8(output.stdout).expect("stdout"),
        String::from_utf8(output.stderr).expect("stderr"),
    )
}

fn calling_loop(env: &Env, session: &str) -> Command {
    let mut command = env.rimz();
    command
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", session);
    command
}

fn loop_ok_root(env: &Env, root: &Path, args: &[&str]) -> String {
    let output = env
        .rimz()
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("rimz loop at root");
    assert!(
        output.status.success(),
        "rimz --root {} {args:?} failed: {}",
        root.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout")
}

fn loop_fail(env: &Env, args: &[&str]) -> (String, String) {
    let output = env.rimz().args(args).output().expect("rimz loop");
    assert!(
        !output.status.success(),
        "rimz {args:?} should fail: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    (
        String::from_utf8(output.stdout).expect("stdout"),
        String::from_utf8(output.stderr).expect("stderr"),
    )
}

fn loop_fail_root(env: &Env, root: &Path, args: &[&str]) -> (String, String) {
    let output = env
        .rimz()
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("rimz loop at root");
    assert!(
        !output.status.success(),
        "rimz --root {} {args:?} should fail: {}",
        root.display(),
        String::from_utf8_lossy(&output.stdout)
    );
    (
        String::from_utf8(output.stdout).expect("stdout"),
        String::from_utf8(output.stderr).expect("stderr"),
    )
}

/// Wait for the terminal report of `task`'s latest started run, and return it.
fn wait_for_loop_report(env: &Env, task: &str) -> LoopRunRecord {
    wait_for_loop_report_after(env, task, RunMark::default())
}

/// How much of a task's history a test has seen: its log rows and its last quiet fire's run.
#[derive(Clone, Debug, Default)]
pub(crate) struct RunMark {
    rows: usize,
    quiet: Option<String>,
}

pub(crate) fn run_mark(env: &Env, task: &str) -> RunMark {
    RunMark {
        rows: read_loop_run_records(env).len(),
        quiet: quiet_fires(env, task).and_then(|(_, last)| last.run_id),
    }
}

/// The quiet summary of `task` in the fixture's machine fire record: how many of its fires'
/// commands exited 0, and the newest one's row.
fn quiet_fires(env: &Env, task: &str) -> Option<(u64, LoopRunRecord)> {
    let records = task_records(env);
    let (_, record) = records.named_in(&env.project_root, task)?;
    let quiet = record.quiet.clone()?;
    Some((quiet.count, quiet.last))
}

/// The task records `env`'s home holds: none before the first task is added.
fn task_records(env: &Env) -> rimz::harness::schedule::task_record::TaskRecords {
    std::fs::read(env.rimz_home().join("loops/tasks.json")).map_or_else(
        |_| Default::default(),
        |bytes| serde_json::from_slice(&bytes).unwrap(),
    )
}

/// The id of the record `task` of `env`'s project is bound to, or was last.
fn task_id(env: &Env, task: &str) -> rimz::ids::TaskId {
    task_records(env)
        .named_in(&env.project_root, task)
        .unwrap_or_else(|| panic!("{task} has no task record"))
        .0
        .clone()
}

/// Whether a fire of `task` holds a checkout for `once-per-checkout`.
fn holds_a_checkout(env: &Env, task: &str) -> bool {
    task_records(env)
        .named_in(&env.project_root, task)
        .is_some_and(|(_, record)| record.marks.values().any(|mark| mark.holds_checkout()))
}

/// Wait for a terminal run report of `task` past `mark`: a history row, or a quiet fire, whose
/// summary row stands in for the report it no longer logs.
pub(crate) fn wait_for_loop_report_after(env: &Env, task: &str, mark: RunMark) -> LoopRunRecord {
    let report = |record: &LoopRunRecord| {
        record.task == task && record.run_id.is_some() && record.result != LoopRunResult::Launched
    };
    let found = || {
        let rows = read_loop_run_records(env);
        rows.iter()
            .skip(mark.rows)
            .rfind(|row| report(row))
            .cloned()
            .or_else(|| {
                quiet_fires(env, task)
                    .map(|(_, last)| last)
                    .filter(|last| last.run_id != mark.quiet)
            })
    };
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {task}'s run report: {:?} quiet {:?}",
            read_loop_run_records(env),
            quiet_fires(env, task)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The fires of `task` as `loop show --json` lists them: its history rows, and a `launched` row
/// for each of its runs still in flight, which the log no longer holds.
fn shown_runs(env: &Env, task: &str) -> Vec<LoopRunRecord> {
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(env, &["loop", "show", task, "--json"])).unwrap();
    serde_json::from_value(shown["runs"].clone()).unwrap()
}

/// The newest fire of `task` that names a run, as `loop show --json` lists it (the run's report,
/// or the `launched` row it shows for a run still in flight), or the task's last quiet fire.
fn fired_record(env: &Env, task: &str) -> LoopRunRecord {
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(env, &["loop", "show", task, "--json"])).unwrap();
    serde_json::from_value::<Vec<LoopRunRecord>>(shown["runs"].clone())
        .unwrap()
        .into_iter()
        .filter(|row| row.run_id.is_some())
        .chain(quiet_fires(env, task).map(|(_, last)| last))
        .max_by_key(|row| row.at)
        .unwrap_or_else(|| panic!("{task} fired no run: {shown}"))
}

/// Wait until `task`'s workflow runs number `runs` and every report has landed: a reporter marks
/// its run `Sent` only after the history row, the strike, any auto-disable, and the strike-out
/// notice, so the row alone can be read before the state that follows it.
fn wait_for_loop_reports_sent(env: &Env, task: &str, runs: usize) {
    let task = &task_id(env, task);
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    loop {
        let store = env.store();
        let reports: Vec<_> = rimz::store::workflow_run::list(store.paths())
            .unwrap_or_default()
            .into_iter()
            .filter(|run| rimz::harness::schedule::attention::started_by(run, task))
            .map(|run| (run.ended.is_some(), run.report))
            .collect();
        if reports.len() == runs && reports.iter().all(|&(ended, owed)| ended && !owed) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {runs} sent reports of {task}: {reports:?}; strikes: {:?}; \
             arming: {:?}",
            read_loop_strikes(env),
            read_loop_arming(env)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A workflow run's home.
fn run_paths(
    env: &Env,
    root: &Path,
    id: &rimz::ids::WorkflowRunId,
) -> rimz::disk::paths::WorkflowRunPaths {
    env.state_path_for(root).workflow_run(id)
}

/// Wait until the run a report names has struck its report: the report row lands before the
/// record says so.
fn wait_until_finished(env: &Env, record: &LoopRunRecord) {
    let id = record.run_id.as_deref().expect("run id");
    let paths = run_paths(env, &env.project_root, &id.parse().unwrap());
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while !rimz::store::workflow_run::load(&paths)
        .ok()
        .flatten()
        .is_some_and(|run| run.ended.is_some() && !run.report)
    {
        assert!(Instant::now() < deadline, "run {id} never finished");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A run's record and journal; for a quiet run, which left no home, the output its task's quiet
/// summary stored. A home caught mid-write is read again.
fn loop_run_journal(env: &Env, root: &Path, record: &LoopRunRecord) -> String {
    let id = record.run_id.as_deref().expect("run id").parse().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let quiet =
            quiet_fires(env, &record.task).is_some_and(|(_, last)| last.run_id == record.run_id);
        if quiet {
            let output = record
                .check
                .as_ref()
                .map_or("", |check| check.output.as_str());
            return format!("quiet {:?}\n{output}", record.result);
        }
        match read_run_home(&run_paths(env, root, &id)) {
            Ok(read) => return read,
            Err(error) => assert!(Instant::now() < deadline, "{error:#}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A run home's record, journal and answers, read whole or not at all.
fn read_run_home(paths: &rimz::disk::paths::WorkflowRunPaths) -> anyhow::Result<String> {
    let run = rimz::store::workflow_run::load(paths)?
        .ok_or_else(|| anyhow::anyhow!("no record at {}", paths.record.display()))?;
    let journal = rimz::store::workflow_run::journal(paths, &run)?;
    let answers = rimz::store::workflow_run::answers(paths, &run)?;
    Ok(format!("{run:?}\n{journal:?}\n{answers:?}"))
}

fn last_loop_record(env: &Env) -> LoopRunRecord {
    read_loop_run_records(env)
        .pop()
        .expect("last loop run record")
}

fn grant_project_trust(env: &Env) {
    loop_ok(env, &["trust", "grant"]);
}

fn assert_pending_message(env: &Env, session: &str, text_fragment: &str) {
    let messages = env
        .store()
        .list_pending_messages()
        .expect("pending messages");
    assert_eq!(messages.len(), 1, "{messages:?}");
    let message = &messages[0];
    assert_eq!(message.kind.as_str(), "claude");
    assert_eq!(message.agent_id.as_str(), session);
    assert_eq!(message.status, MessageStatus::Queued);
    assert!(message.text.contains(text_fragment), "{}", message.text);
}

fn stamp_session_ended(env: &Env, session_id: &str) {
    let workspace = env.resolve_workspace(&env.project_root);
    let observation = rimz::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from(session_id)),
        rimz::agents::LifecycleSignal::Ended,
    );
    env.store()
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "rimz.agent-ended",
            &observation,
        ))
        .expect("stamp session ended without a hook");
}

fn register_running_agent(env: &Env, session_id: &str, branch: &str) {
    register_running_agent_at(env, session_id, branch, &env.project_root);
}

fn register_running_agent_at(env: &Env, session_id: &str, branch: &str, cwd: &Path) {
    run_hook(
        env,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
        }),
        cwd,
    );
    run_hook(
        env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": "work",
            "worktree_branch": branch,
        }),
        cwd,
    );
}

fn run_hook(env: &Env, payload: serde_json::Value, cwd: &Path) {
    run_agent_hook(env, "claude", payload, cwd);
}

fn run_agent_hook(env: &Env, source: &str, payload: serde_json::Value, cwd: &Path) {
    let payload = serde_json::to_string(&payload).expect("payload");
    let owner = dummy_agent_process();
    let owner_pid = owner.id();
    reap_later(owner);
    let mut cmd = env.hook_command(source);
    cmd.current_dir(cwd)
        .env("RIMZ_AGENT_PID", owner_pid.to_string());
    let output = env
        .spawn_payload(cmd, &payload)
        .wait_with_output()
        .expect("wait hook");
    env.drain_hooks();
    assert!(
        output.status.success(),
        "hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn dummy_agent_process() -> std::process::Child {
    let mut cmd = Command::new("sleep");
    cmd.scrub_session_env();
    // ponytail: bounded sleeper keeps hook-owned agents live for test snapshots;
    // add a per-test owner guard if tests start lasting longer than this window.
    cmd.arg("30").spawn().expect("spawn dummy agent process")
}

fn reap_later(mut child: std::process::Child) {
    let _ = std::thread::spawn(move || {
        let _ = child.wait();
    });
}

fn write_loop_config(env: &Env, text: &str) {
    let path = loop_config_path(env);
    std::fs::create_dir_all(path.parent().expect("config dir")).expect("mkdir config");
    std::fs::write(path, text).expect("write loop config");
}

fn write_project_config(env: &Env, text: &str) {
    write_project_config_at(&env.project_root, text);
}

fn write_project_config_at(project_root: &Path, text: &str) {
    let path = project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(path.parent().expect("project config dir"))
        .expect("mkdir project config");
    std::fs::write(path, text).expect("write project config");
}

fn task_records_path(env: &Env) -> std::path::PathBuf {
    env.rimz_home().join("loops/tasks.json")
}

/// Edits the task record file as a hand edit would: `edit` gets its records by task id.
fn edit_task_records(
    env: &Env,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) {
    let path = task_records_path(env);
    let mut file: serde_json::Value = std::fs::read(&path).map_or_else(
        |_| json!({"version": 1, "tasks": {}}),
        |bytes| serde_json::from_slice(&bytes).expect("task records"),
    );
    edit(file["tasks"].as_object_mut().expect("tasks map"));
    std::fs::create_dir_all(path.parent().expect("loops dir")).expect("mkdir loops");
    std::fs::write(path, serde_json::to_vec_pretty(&file).expect("json")).expect("write records");
}

/// The id of the live record bound to `key` (a `machine_task_key` or a `project_task_key`),
/// bound now when none is, as the task's first state write would bind it.
fn seed_task(env: &Env, key: &str) -> rimz::ids::TaskId {
    if let Some((id, _)) = task_records(env).live(key) {
        return id.clone();
    }
    let (scope, name) = key.split_once("::").expect("task key");
    let scope = if scope == "machine" {
        json!("machine")
    } else {
        json!({ "workspace": scope })
    };
    let id = rimz::ids::TaskId::new();
    edit_task_records(env, |tasks| {
        tasks.insert(
            id.to_string(),
            json!({"binding": {"scope": scope, "name": name}}),
        );
    });
    id
}

/// Sets `field` of each live record whose key `values` names, binding the missing ones, and
/// clears it on every other live record.
fn write_live_field<T: serde::Serialize>(env: &Env, field: &str, values: &BTreeMap<String, T>) {
    for key in values.keys() {
        seed_task(env, key);
    }
    edit_task_records(env, |tasks| {
        for record in tasks.values_mut() {
            let task: rimz::harness::schedule::task_record::TaskRecord =
                serde_json::from_value(record.clone()).expect("task record");
            if !task.is_live() {
                continue;
            }
            let fields = record.as_object_mut().expect("record object");
            match values.get(&task.binding.key()) {
                Some(value) => fields.insert(field.to_owned(), json!(value)),
                None => fields.remove(field),
            };
        }
    });
}

fn loop_instances_path(env: &Env) -> std::path::PathBuf {
    env.state_path_for(&env.project_root)
        .root
        .join("records/loop-instances.json")
}

/// Writes `records` as history, each row without a task id stamped with the id of the task it
/// names in its root, bound now when it is not yet: a row with no id belongs to no task.
fn write_loop_run_records(env: &Env, records: &[LoopRunRecord]) {
    let records: Vec<_> = records
        .iter()
        .cloned()
        .map(|mut record| {
            if record.task_id.is_none() {
                let root = record
                    .root
                    .clone()
                    .unwrap_or_else(|| env.project_root.clone());
                record.task_id = Some(seed_task(env, &task_key(env, &root, &record.task)));
            }
            record
        })
        .collect();
    write_unbound_loop_run_records(env, &records);
}

/// The binding key of task `name` as a catalog of the room at `root` loads it: the machine
/// config's row when it has one, else the workspace's.
fn task_key(env: &Env, root: &Path, name: &str) -> String {
    let machine = std::fs::read_to_string(loop_config_path(env))
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .is_some_and(|config| {
            config
                .get("tasks")
                .and_then(|tasks| tasks.get(name))
                .is_some()
        });
    if machine {
        machine_task_key(name)
    } else {
        project_task_key(root, name)
    }
}

/// Writes `records` as history as they are: a row with no task id belongs to no task.
fn write_unbound_loop_run_records(env: &Env, records: &[LoopRunRecord]) {
    let path = loop_runs_path(env);
    std::fs::create_dir_all(path.parent().expect("log parent")).expect("mkdir log parent");
    let mut text = String::new();
    for record in records {
        text.push_str(&serde_json::to_string(record).expect("loop record json"));
        text.push('\n');
    }
    std::fs::write(path, text).expect("write loop run records");
}

fn read_loop_instances(env: &Env) -> Tasks {
    let path = loop_instances_path(env);
    let Ok(text) = std::fs::read_to_string(path) else {
        return Tasks::default();
    };
    serde_json::from_str(&text).expect("loop instances")
}

fn read_loop_arming(env: &Env) -> BTreeMap<String, Arming> {
    task_records(env)
        .by_key()
        .into_iter()
        .filter_map(|(key, (_, record))| Some((key, record.arming?)))
        .collect()
}

fn write_loop_arming(env: &Env, entries: &BTreeMap<String, Arming>) {
    write_live_field(env, "arming", entries);
}

fn machine_task_key(name: &str) -> String {
    format!("machine::{name}")
}

fn project_task_key(project_root: &Path, name: &str) -> String {
    format!(
        "{}::{name}",
        rimz::ids::WorkspaceId::from_project_root(project_root)
    )
}

fn read_loop_strikes(env: &Env) -> BTreeMap<String, u32> {
    task_records(env)
        .by_key()
        .into_iter()
        .filter(|(_, (_, record))| record.strikes > 0)
        .map(|(key, (_, record))| (key, record.strikes))
        .collect()
}

fn write_loop_strikes(env: &Env, strikes: &BTreeMap<String, u32>) {
    write_live_field(env, "strikes", strikes);
}

/// Stores the delivery row a standing wait for `session` keeps on `entry`'s trigger, at the
/// project root: `loop add` no longer writes one, and `rimz watch` and team bindings arm
/// their rows the same way.
fn seed_wait(env: &Env, name: &str, session: &str, handle: &str, entry: TaskEntry) {
    rewrite_loop_instances(env, |instances: &mut Tasks| {
        instances.0.insert(
            name.to_owned(),
            TaskEntry {
                root: env.project_root.clone(),
                wait: Some(TaskTarget {
                    kind: AgentKind::new_unchecked("claude"),
                    session: AgentSessionId::from(session),
                    handle: handle.to_owned(),
                }),
                ..entry
            },
        );
    });
}

fn matching(key: &str, value: &str) -> Option<BTreeMap<String, String>> {
    Some(BTreeMap::from([(key.to_owned(), value.to_owned())]))
}

/// Writes the room's instance rows. A row on a signal is a team binding's, the one writer of
/// such a row, so a fixture row that sets `signal` without `team` gets a binding's `team`.
fn write_loop_instances(env: &Env, mut tasks: Tasks) {
    for entry in tasks.0.values_mut() {
        if entry.signal.is_some() && entry.team.is_none() {
            entry.team =
                Some(rimz::ids::TeamInstanceId::new("binding", None).expect("team instance"));
        }
    }
    rewrite_loop_instances(env, |rows: &mut Tasks| *rows = tasks);
}

fn write_loop_fire_state(env: &Env, stamps: BTreeMap<String, Timestamp>) {
    write_loop_fire_state_for_root(env, &env.project_root, stamps);
}

fn write_loop_fire_state_for_root(env: &Env, root: &Path, stamps: BTreeMap<String, Timestamp>) {
    let state = env.state_path_for(root);
    let path =
        rimz::RuntimePaths::for_state_under(&state, &env.runtime_root).lane_path("loop-fire.json");
    std::fs::create_dir_all(path.parent().expect("loop fire parent")).expect("mkdir runtime");
    std::fs::write(path, serde_json::to_vec_pretty(&stamps).expect("json"))
        .expect("write loop fire state");
}

fn tick_without_runner_leaves_state_absent(env: &Env, root: &Path) -> bool {
    let state = env.state_path_for(root);
    let fire_path =
        rimz::RuntimePaths::for_state_under(&state, &env.runtime_root).lane_path("loop-fire.json");
    let before = std::fs::read(&fire_path).expect("fire state before probe");
    let output = env
        .rimz()
        .args(["loop", "tick"])
        .env("RIMZ_BIN", env.home_root.join("missing-rimz"))
        .output()
        .expect("tick without a runner");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let root = canonical(root);
    let fired = read_loop_run_records(env).iter().any(|record| {
        record.root.as_deref() == Some(root.as_path())
            && record.result == LoopRunResult::StartFailed
    });
    let absent = !env.rimz_home().join("ws").exists();
    // No child can birth a room; restore the due stamp for the real-run assertion.
    std::fs::write(fire_path, before).expect("restore fire state after probe");
    fired && absent
}

fn wait_for_path(path: &Path) {
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    while !path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(path.exists(), "timed out waiting for {}", path.display());
}

fn seed_loop_watch_room(env: &Env) {
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "watch",
        "watch",
    );
}

/// Run `loop watch` in a pty until the expected content and a frame's closing clear
/// paint, and return the visible frame.
fn loop_watch_frames(env: &Env, expected: &'static [&'static str]) -> String {
    let (output, _) = loop_watch_pty(env, false, false, expected);
    assert!(
        output.contains("\x1b[J"),
        "loop watch did not repaint:\n{output}"
    );
    let mut terminal = vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0);
    terminal.process(output.as_bytes());
    terminal.screen().contents()
}

fn loop_watch_pty(
    env: &Env,
    pinned: bool,
    refusal: bool,
    expected: &'static [&'static str],
) -> (String, u32) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open loop watch pty");
    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.env_remove("RIMZ_WORKSPACE_ID");
    cmd.env_remove("RIMZ_PROJECT_ROOT");
    if pinned {
        cmd.env(
            "RIMZ_WORKSPACE_ID",
            WorkspaceId::from_project_root(&env.project_root).as_str(),
        );
        cmd.env("RIMZ_PROJECT_ROOT", &env.project_root);
    }
    cmd.args(["loop", "watch"]);
    cmd.cwd(env.project_root.as_os_str());
    cmd.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(cmd).expect("spawn loop watch");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("clone pty reader");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let reader_thread = std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0; 4096];
        let mut terminal = vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0);
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 {
                break;
            }
            output.extend_from_slice(&buffer[..count]);
            terminal.process(&buffer[..count]);
            let ready = if refusal {
                let marker = b"or use `rimz loop list`";
                output.windows(marker.len()).any(|bytes| bytes == marker)
            } else {
                // The screen writes its clear just before a frame's last line, so text in
                // the middle of a frame can paint before it: wait for both.
                let frame = terminal.screen().contents();
                output.windows(3).any(|bytes| bytes == b"\x1b[J")
                    && expected.iter().all(|text| frame.contains(*text))
            };
            if ready {
                let _ = ready_tx.send(());
                break;
            }
        }
        output
    });
    let ready = ready_rx.recv_timeout(Duration::from_secs(15));
    if !refusal || ready.is_err() {
        child.kill().expect("terminate loop watch");
    }
    let status = child.wait().expect("reap loop watch").exit_code();
    drop(pair.master);
    let output = reader_thread.join().expect("join pty reader");
    let output = String::from_utf8_lossy(&output).into_owned();
    (output, status)
}

/// Run `loop watch` in a pty until `before` paints, run `act` while it keeps refreshing,
/// and return the visible frame once `after` paints.
fn loop_watch_across(
    env: &Env,
    before: &'static [&'static str],
    act: impl FnOnce(),
    after: &'static [&'static str],
) -> String {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open loop watch pty");
    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.env_remove("RIMZ_WORKSPACE_ID");
    cmd.env_remove("RIMZ_PROJECT_ROOT");
    cmd.args(["loop", "watch"]);
    cmd.cwd(env.project_root.as_os_str());
    cmd.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(cmd).expect("spawn loop watch");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("clone pty reader");
    let (stage_tx, stage_rx) = std::sync::mpsc::channel();
    let reader_thread = std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        let mut terminal = vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0);
        let mut stages = [before, after].into_iter().peekable();
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 {
                break;
            }
            terminal.process(&buffer[..count]);
            let frame = terminal.screen().contents();
            if stages
                .next_if(|stage| stage.iter().all(|text| frame.contains(*text)))
                .is_some()
            {
                let _ = stage_tx.send(());
                if stages.peek().is_none() {
                    break;
                }
            }
        }
        terminal.screen().contents()
    });
    let before_painted = stage_rx.recv_timeout(Duration::from_secs(15));
    if before_painted.is_ok() {
        act();
    }
    let after_painted =
        before_painted.and_then(|()| stage_rx.recv_timeout(Duration::from_secs(15)));
    child.kill().expect("terminate loop watch");
    child.wait().expect("reap loop watch");
    drop(pair.master);
    let frame = reader_thread.join().expect("join pty reader");
    assert!(
        after_painted.is_ok(),
        "loop watch never painted its stages:\n{frame}"
    );
    frame
}

fn loop_run_lock_path(env: &Env, name: &str) -> std::path::PathBuf {
    env.runtime_paths()
        .lock_path(format!("loop-run-{name}.lock"))
}

/// The bare run lock of task `name` under its task id, as a runner takes it; a task not bound
/// yet is bound now as a machine row.
fn task_run_lock_path(env: &Env, name: &str) -> std::path::PathBuf {
    let id = task_records(env)
        .named_in(&env.project_root, name)
        .map(|(id, _)| id.clone())
        .unwrap_or_else(|| seed_task(env, &machine_task_key(name)));
    loop_run_lock_path(env, id.as_str())
}

/// Hold a run lock as a runner would, with `holder` as its payload.
fn hold_loop_run_lock(path: &Path, holder: &RunLockInfo) -> std::fs::File {
    std::fs::create_dir_all(path.parent().expect("lock parent")).expect("mkdir runtime");
    std::fs::write(path, serde_json::to_vec(holder).unwrap()).expect("write lock holder");
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("open lock");
    lock_file.try_lock().expect("hold loop run lock");
    lock_file
}

/// A row with only the fields the oldest rows carry, plus the task id that ties it to the
/// machine task `task`: a row with no id belongs to no task.
fn append_legacy_loop_record(env: &Env, task: &str, result: LoopRunResult) {
    let id = seed_task(env, &machine_task_key(task));
    let path = loop_runs_path(env);
    std::fs::create_dir_all(path.parent().expect("log parent")).expect("mkdir log parent");
    let result = serde_json::to_string(&result).expect("result json");
    let line = format!(
        "{{\"task\":\"{task}\",\"task_id\":\"{id}\",\"at\":\"1970-01-01T00:00:10Z\",\"result\":{result}}}\n"
    );
    std::fs::write(path, line).expect("write legacy loop run record");
}

fn loop_config_path(env: &Env) -> std::path::PathBuf {
    env.rimz_home().join("loop.toml")
}

fn init_git_repo(root: &Path) -> bool {
    if !git_ok(root, &["init", "-q", "-b", "main"]) {
        return false;
    }
    let _ = git_ok(root, &["config", "user.email", "test@example.com"]);
    let _ = git_ok(root, &["config", "user.name", "Test User"]);
    std::fs::write(root.join("README.md"), "base\n").expect("write README");
    git_ok(root, &["add", "README.md"]) && git_ok(root, &["commit", "-q", "-m", "base"])
}

fn git_ok(cwd: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .status()
        .is_ok_and(|status| status.success())
}

fn find_real_git() -> Option<std::path::PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
}

#[test]
fn branch_conditions_show_distinct_live_readings() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "branches",
    );
    std::fs::create_dir_all(runtime.lane_path("pr-state.json").parent().unwrap()).unwrap();
    std::fs::write(
        runtime.lane_path("pr-state.json"),
        json!({
            "branch_ci": {},
            "path_repos": {env.project_root.to_string_lossy().to_string(): "repo"},
            "repos": {"repo": {"ok": true, "refreshed_at_ms": fresh_probe_ms()}},
            "branches": {"repo": {"a": {"pr": {"state": "merged"}}, "b": {"pr": {"state": "open"}}}}
        })
        .to_string(),
    )
    .unwrap();
    let receipt = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "branches",
            "--when",
            "pr[a]=merged && pr[b]=merged",
            "--",
            "true",
        ],
    );
    assert!(receipt.contains("pr[a]: merged, pr[b]: open"), "{receipt}");
    let show = loop_ok(&env, &["loop", "show", "branches"]);
    for (term, glyph, reading) in [
        ("pr[a]=merged", '✓', "merged"),
        ("pr[b]=merged", '·', "open"),
    ] {
        let line = show
            .lines()
            .find(|line| line.trim_start().starts_with(term))
            .unwrap_or_else(|| panic!("{show}"));
        assert!(line.contains(glyph) && line.ends_with(reading), "{line}");
    }
}

#[test]
fn explain_reports_live_terms_truth_and_leaves_inputs_unchanged() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "explain",
    );
    let cache = runtime.lane_path("pr-state.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let bytes = json!({"branch_ci": {env.project_root.to_string_lossy().to_string(): "passing"}, "path_repos": {env.project_root.to_string_lossy().to_string(): "repo"}, "repos": {"repo": {"ok": true, "refreshed_at_ms": fresh_probe_ms()}}, "branches": {"repo": {"a": {"pr": {"state": "merged"}}}}}).to_string();
    std::fs::write(&cache, &bytes).unwrap();
    for (condition, code, truth) in [
        ("pr[a]=merged && ci=passed", 0, "true"),
        ("pr[a]=open && ci=passed", 1, "false"),
    ] {
        let output = env
            .rimz()
            .args(["loop", "explain", condition])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.starts_with(&format!(
                "when: {condition}\nscope: {}\n",
                env.project_root.display()
            )),
            "{text}"
        );
        assert!(text.contains("  ci=passed   ✓ passed"), "{text}");
        assert!(text.contains(&format!("now: {truth}\n")), "{text}");
        let term = text
            .lines()
            .find(|line| line.starts_with("  pr[a]"))
            .unwrap();
        assert!(term.ends_with("merged"), "{text}");
    }
    assert_eq!(std::fs::read_to_string(cache).unwrap(), bytes);
    assert!(!runtime.lane_path("loop-when.json").exists());
    assert!(loop_ok(&env, &["loop", "list", "--json"]).contains("[]"));
}

#[test]
fn explain_outside_a_room_reports_unknown_and_the_missing_inputs() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["loop", "explain", "ci=passed", "window.5h.left>=40"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("when: ci=passed && window.5h.left>=40"),
        "{text}"
    );
    assert!(
        text.contains("  ci=passed   ? readings paused (room closed)"),
        "{text}"
    );
    assert!(text.contains("  window.5h.left>=40   ? not read"), "{text}");
    assert!(
        text.contains(
            "ci and pr readings come from the room's sidebar; the loop timer alone never sees them"
        ),
        "{text}"
    );
    assert!(text.contains("--provider"), "{text}");
    assert!(text.contains("now: unknown"), "{text}");
    let output = env
        .rimz()
        .args(["loop", "explain", "ci=pased"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("clause 1, position") && error.contains("did you mean passed?"),
        "{error}"
    );
    let output = env
        .rimz()
        .args(["loop", "explain", "ci=unknown"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(
            "clause 1, position 11: unknown is not a value: a term over an unread key is \
             unknown by itself; match a value the key reads"
        ),
        "{error}"
    );
}

#[test]
fn explain_json_reports_live_terms_truth_and_leaves_inputs_unchanged() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "explain-json",
    );
    let cache = runtime.lane_path("pr-state.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let bytes = json!({
        "branch_ci": {env.project_root.to_string_lossy().to_string(): "passing"},
        "path_repos": {env.project_root.to_string_lossy().to_string(): "repo"},
        "repos": {"repo": {"refreshed_at_ms": 1_700_000_000_123_u64, "ok": true}},
        "branches": {"repo": {"a": {"pr": {"state": "merged"}}, "missing": {}}}
    })
    .to_string();
    std::fs::write(&cache, &bytes).unwrap();
    for (ci, truth, code) in [("passed", true, 0), ("pending", false, 1)] {
        let condition = format!("!(pr[a]=open || ci=failed) && ci={ci} && pr[missing]=none");
        let output = env
            .rimz()
            .args(["loop", "explain", "--json", &condition])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code));
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value = serde_json::from_slice::<serde_json::Value>(&output.stdout);
        assert!(value.is_ok(), "{}", String::from_utf8_lossy(&output.stdout));
        assert_eq!(
            value.unwrap(),
            json!({
                "when": condition,
                "scope": env.project_root,
                "room_open": true,
                "now": truth,
                "checked_at": "2023-11-14T22:13:20.123Z",
                "terms": [
                    {"term": "pr[a]=open", "key": "pr[a]", "negated": true,
                     "reading": "merged", "met": true, "unread": null},
                    {"term": "ci=failed", "key": "ci", "negated": true,
                     "reading": "passed", "met": true, "unread": null},
                    {"term": format!("ci={ci}"), "key": "ci", "negated": false,
                     "reading": "passed", "met": truth, "unread": null},
                    {"term": "pr[missing]=none", "key": "pr[missing]", "negated": false,
                     "reading": "none", "met": true, "unread": null}
                ]
            })
        );
    }
    let output = env
        .rimz()
        .args(["loop", "explain", "--json", "team.stage=Done"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        json!({
            "when": "team.stage=Done",
            "scope": env.project_root,
            "room_open": true,
            "now": null,
            "checked_at": null,
            "terms": [{"term": "team.stage=Done", "key": "team.stage", "negated": false,
                       "reading": null, "met": null, "unread": "not read"}]
        })
    );
    assert_eq!(std::fs::read_to_string(cache).unwrap(), bytes);
    assert!(!runtime.lane_path("loop-when.json").exists());
    assert!(loop_ok(&env, &["loop", "list", "--json"]).contains("[]"));
}

#[test]
fn explain_json_outside_a_room_reports_unknown_and_usage_errors() {
    let env = Env::new();
    let output = env
        .rimz()
        .args([
            "loop",
            "explain",
            "--json",
            "ci=passed",
            "window.5h.left>=40",
            "!pr=open",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = serde_json::from_slice::<serde_json::Value>(&output.stdout);
    assert!(value.is_ok(), "{}", String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        value.unwrap(),
        json!({
            "when": "ci=passed && window.5h.left>=40 && !pr=open",
            "scope": env.project_root,
            "room_open": false,
            "now": null,
            "checked_at": null,
            "terms": [
                {"term": "ci=passed", "key": "ci", "negated": false,
                 "reading": null, "met": null, "unread": "readings paused (room closed)"},
                {"term": "window.5h.left>=40", "key": "window.5h.left", "negated": false,
                 "reading": null, "met": null, "unread": "not read"},
                {"term": "pr=open", "key": "pr", "negated": true,
                 "reading": null, "met": null, "unread": "readings paused (room closed)"}
            ]
        })
    );
    let output = env
        .rimz()
        .args(["loop", "explain", "--json", "ci=pased"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("clause 1, position") && error.contains("did you mean passed?"),
        "{error}"
    );
}

#[test]
fn explain_from_a_linked_worktree_reads_that_checkout() {
    let env = Env::new();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let linked = env.home_root.join("linked");
    assert!(git_ok(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            linked.to_str().unwrap()
        ]
    ));
    for (checkout, stage) in [(&env.project_root, "Plan"), (&linked, "Done")] {
        std::fs::create_dir_all(checkout.join(".rimz/team")).unwrap();
        std::fs::write(
            checkout.join(".rimz/team/blackboard.md"),
            format!("Stage: {stage}\n"),
        )
        .unwrap();
    }
    let scope = canonical(&linked);
    let linked_root = linked.to_str().unwrap();
    for (cwd, root) in [(&linked, "."), (&env.project_root, linked_root)] {
        let explain = |json: &[&str]| {
            let output = env
                .rimz()
                .current_dir(cwd)
                .args(["loop", "explain", "team.stage=Done", "--root", root])
                .args(json)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            (output.status.success(), text)
        };
        let (met, text) = explain(&[]);
        assert!(
            text.contains(&format!("scope: {}\n", scope.display())),
            "{root}: {text}"
        );
        assert!(met && text.contains("now: true"), "{root}: {text}");
        let (_, json) = explain(&["--json"]);
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            (json["scope"].as_str(), &json["now"]),
            (scope.to_str(), &json!(true)),
            "{root}: {json}"
        );
    }
}

#[test]
fn explain_root_and_account_select_the_same_readings_as_tasks() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    let other = env.project_root.join("checkout");
    std::fs::create_dir(&other).unwrap();
    assert!(init_git_repo(&other));
    std::fs::create_dir_all(other.join(".rimz/team")).unwrap();
    std::fs::write(other.join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
    let text = loop_ok(
        &env,
        &[
            "loop",
            "explain",
            "team.stage=Done",
            "--root",
            other.to_str().unwrap(),
        ],
    );
    assert!(
        text.contains(&format!("scope: {}", other.display())),
        "{text}"
    );
    assert!(text.contains("now: true"), "{text}");
    let output = env
        .rimz()
        .args([
            "loop",
            "explain",
            "window.5h.left>=40",
            "--provider",
            "claude",
            "--account",
            "work",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("now: unknown") && !text.contains("need --provider"),
        "{text}"
    );
}

#[test]
fn project_condition_add_round_trips_and_closed_room_notices_cover_enable_and_list() {
    let env = Env::new();
    let hint =
        "ci and pr readings come from the room's sidebar; the loop timer alone never sees them";

    let added = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "review",
            "--project",
            "--when",
            "pr=open",
            "--repeat",
            "--for",
            "5m",
            "--each-worktree",
            "--",
            "true",
        ],
    );
    assert!(added.contains(hint), "{added}");

    let stage = loop_ok(
        &env,
        &[
            "loop",
            "add",
            "stage",
            "--project",
            "--when",
            "team.stage=Done",
            "--repeat",
            "--",
            "true",
        ],
    );
    assert!(!stage.contains(hint), "{stage}");

    // Written `.rimz/config.toml` rows round-trip through the project task loader.
    let loaded = rimz::config::effective::project_tasks(&env.project_root, &env.rimz_home())
        .expect("project tasks load")
        .expect("project tasks present");
    assert!(loaded.held.is_empty(), "{:?}", loaded.held);
    let review = &loaded.tasks.0["review"];
    assert_eq!(review.when.as_deref(), Some(&["pr=open".to_owned()][..]));
    assert_eq!(review.hold.as_deref(), Some("5m"));
    assert!(review.repeat);
    assert!(review.each_worktree);
    let raw_toml = std::fs::read_to_string(env.project_root.join(".rimz/config.toml")).unwrap();
    assert!(
        !raw_toml.contains("root =") && !raw_toml.contains("booked-by"),
        "{raw_toml}"
    );

    // Closed room: already-enabled receipt prints the forge sidebar hint.
    let already = loop_ok(&env, &["loop", "enable", "review"]);
    assert!(
        already.contains("loop `review`: already enabled") && already.contains(hint),
        "{already}"
    );

    // Closed room: fresh enable receipt prints the forge sidebar hint.
    loop_ok(&env, &["loop", "disable", "review"]);
    let fresh = loop_ok(&env, &["loop", "enable", "review"]);
    assert!(
        fresh.contains("loop `review`: enabled") && fresh.contains(hint),
        "{fresh}"
    );

    // Closed room: non-forge condition prints no forge sidebar hint.
    let non_forge = loop_ok(&env, &["loop", "enable", "stage"]);
    assert!(
        non_forge.contains("loop `stage`: already enabled") && !non_forge.contains(hint),
        "{non_forge}"
    );

    let listing = loop_ok(&env, &["loop", "list"]);
    assert!(
        listing.contains("room closed · loop timer off")
            && !listing.contains(hint)
            && listing.lines().any(|line| {
                line.starts_with("⊘ no room")
                    && line.contains("review")
                    && line.contains("each worktree: pr=open, for 5m")
            })
            && listing.lines().any(|line| {
                line.starts_with("⊘ no room")
                    && line.contains("stage")
                    && line.contains("when team.stage=Done")
            }),
        "{listing}"
    );
    let listed_json: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let review_json = listed_json["rooms"][0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "review")
        .unwrap();
    assert_eq!(
        review_json["trigger"],
        "when pr=open · for 5m · each worktree"
    );
    assert!(
        !review_json.to_string().contains("room's sidebar"),
        "{review_json}"
    );

    // Open room: neither `loop enable` (already-enabled or fresh) nor `loop list` prints the hint.
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "notice",
    );
    let open_already = loop_ok(&env, &["loop", "enable", "review"]);
    assert!(!open_already.contains(hint), "{open_already}");
    loop_ok(&env, &["loop", "disable", "review"]);
    let open_fresh = loop_ok(&env, &["loop", "enable", "review"]);
    assert!(!open_fresh.contains(hint), "{open_fresh}");
    let open_list = loop_ok(&env, &["loop", "list"]);
    assert!(!open_list.contains(hint), "{open_list}");
}

#[test]
fn project_window_condition_add_persists_explicit_provider_and_account_with_auto_grant() {
    use rimz::agents::{AgentRateLimits, RateLimitCacheEntry, RateLimitWindow, RateLimitsCache};

    let env = Env::new();
    let work_home = env.home_root.join("claude-work");
    let added_account = crate::common::hermetic_providers(&env, &mut env.rimz())
        .args([
            "accounts",
            "add",
            "claude",
            "work",
            "--home",
            work_home.to_str().unwrap(),
        ])
        .output()
        .expect("run rimz accounts add");
    assert!(
        added_account.status.success(),
        "rimz accounts add failed: {}",
        String::from_utf8_lossy(&added_account.stderr)
    );

    let resets_at = Timestamp::now() + SignedDuration::from_hours(2);
    let resets = format!("resets {}", reset_minute(resets_at));
    env.publish_rate_limits(&RateLimitsCache {
        entries: BTreeMap::from([(
            "claude@work".parse().unwrap(),
            RateLimitCacheEntry {
                limits: AgentRateLimits {
                    windows: vec![RateLimitWindow {
                        used_percentage: Some(75),
                        resets_at: Some(resets_at),
                        duration_mins: Some(rimz::agents::WindowSpan::FiveHour.minutes()),
                        ..RateLimitWindow::default()
                    }],
                },
                ..Default::default()
            },
        )]),
        ..Default::default()
    });

    let output = env
        .rimz()
        .args([
            "loop",
            "add",
            "budgeted",
            "--project",
            "--provider",
            "claude",
            "--account",
            "work",
            "--when",
            "window.5h.left>=40",
            "--repeat",
            "--",
            "true",
        ])
        .output()
        .expect("run rimz loop add");
    let receipt = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "loop add --project --provider claude --account work failed ({:?}):\nstdout:\n{receipt}\nstderr:\n{stderr}",
        output.status.code()
    );
    assert!(
        receipt.contains("added loop task `budgeted`"),
        "expected added receipt:\n{receipt}"
    );
    assert!(
        receipt.contains("trust: granted — task enabled and ready to fire"),
        "expected project auto-grant receipt:\n{receipt}"
    );
    assert!(
        receipt.contains(&format!("now: waiting · window.5h.left: 25 ({resets})")),
        "expected window reading from claude@work:\n{receipt}"
    );
    assert!(
        !receipt.contains("windows:"),
        "explicit --provider and --account must not print a launch-defaulted windows line:\n{receipt}"
    );

    let raw_toml = std::fs::read_to_string(env.project_root.join(".rimz/config.toml")).unwrap();
    let parsed_toml: toml::Value = toml::from_str(&raw_toml).expect("parse .rimz/config.toml");
    let row = parsed_toml["tasks"]["budgeted"]
        .as_table()
        .unwrap_or_else(|| panic!("missing [tasks.budgeted] table:\n{raw_toml}"));
    assert_eq!(
        row.get("provider").and_then(toml::Value::as_str),
        Some("claude"),
        "stored project row must carry provider:\n{raw_toml}"
    );
    assert_eq!(
        row.get("account").and_then(toml::Value::as_str),
        Some("work"),
        "stored project row must carry account:\n{raw_toml}"
    );
    assert_eq!(
        row.get("repeat").and_then(toml::Value::as_bool),
        Some(true),
        "stored project row must carry repeat = true:\n{raw_toml}"
    );
    assert_eq!(
        row.get("when").and_then(toml::Value::as_array),
        Some(&vec![toml::Value::String("window.5h.left>=40".to_owned())]),
        "stored project row must carry when clause:\n{raw_toml}"
    );
    assert!(
        !row.contains_key("root") && !row.contains_key("dir") && !row.contains_key("booked-by"),
        "project row must not store machine-local keys:\n{raw_toml}"
    );

    let loaded = rimz::config::effective::project_tasks(&env.project_root, &env.rimz_home())
        .expect("project tasks load")
        .expect("project tasks present");
    assert!(
        loaded.held.is_empty(),
        "auto-granted project task must not be held: {:?}",
        loaded.held
    );
    let entry = &loaded.tasks.0["budgeted"];
    assert_eq!(entry.provider, Some(AgentKind::new_unchecked("claude")));
    assert_eq!(entry.account, Some("work".parse().unwrap()));
    assert!(entry.repeat);
    assert_eq!(
        entry.when.as_deref(),
        Some(&["window.5h.left>=40".to_owned()][..])
    );

    let task_item = rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "budgeted");
    assert!(
        rimz::trust::is_item_granted_with_roots(&env.project_root, &env.rimz_home(), &task_item)
            .expect("trust grant lookup"),
        "project task must be auto-granted in trust records"
    );

    let key = project_task_key(&env.project_root, "budgeted");
    let arming = read_loop_arming(&env);
    assert!(
        arming.get(&key).is_some_and(|record| record.enabled),
        "project task record must be enabled: {arming:?}"
    );

    let listing = loop_ok(&env, &["loop", "list"]);
    assert!(
        listing.lines().any(|line| {
            line.starts_with("⊘ no room")
                && line.contains("budgeted")
                && line.contains("when window.5h.left>=40")
        }),
        "loop list must show budgeted as no room:\n{listing}"
    );
    let listed_json: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let task_json = listed_json["rooms"][0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "budgeted")
        .unwrap_or_else(|| panic!("missing budgeted in loop list --json:\n{listed_json}"));
    assert_eq!(task_json["source"], "project", "{task_json}");
    assert_eq!(task_json["state"], "live", "{task_json}");
    assert!(task_json.get("held").is_none(), "{task_json}");

    let shown = loop_ok(&env, &["loop", "show", "budgeted"]);
    assert!(
        shown.contains("runs true · account work")
            && shown.contains("window.5h.left>=40")
            && shown.contains(&format!(" 25 ({resets})")),
        "loop show must read persisted provider and account window:\n{shown}"
    );
}

#[test]
fn repo_condition_task_keeps_enablement_across_edit_change_and_regrant() {
    if which::which("tmux").is_err() && which::which("zellij").is_err() {
        crate::common::skip("neither tmux nor zellij on PATH");
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let board = env.project_root.join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "Stage: Review\n").unwrap();

    let marker = env.project_root.join("r2-fired");
    let config_for = |when: &str| {
        format!(
            "[tasks.watch-stage]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\nwhen = [{when:?}]\nrepeat = true\n",
            marker.display()
        )
    };
    env.write_config(&env.project_root, &config_for("team.stage=Done"));
    loop_ok(&env, &["trust", "grant"]);
    loop_ok(&env, &["loop", "enable", "watch-stage"]);
    let key = project_task_key(&env.project_root, "watch-stage");
    assert!(read_loop_arming(&env)[&key].enabled);

    // Arm under the initial trusted definition (`Stage: Review` does not match `Done`).
    loop_ok(&env, &["loop", "tick"]);
    loop_ok(&env, &["loop", "tick"]);
    assert!(!marker.exists(), "unmet condition must not fire");

    env.write_config(&env.project_root, &config_for("team.stage=Review"));
    let watch_stage = rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "watch-stage");
    let status = rimz::trust::status_with_roots(&env.project_root, &env.rimz_home()).unwrap();
    assert_eq!(
        status
            .items
            .iter()
            .find(|item| item.id == watch_stage)
            .map(|item| item.state),
        Some(rimz::trust::ItemState::Changed)
    );
    loop_ok(&env, &["loop", "tick"]);
    loop_ok(&env, &["loop", "tick"]);
    assert!(
        !marker.exists(),
        "changed repo condition task must stay held"
    );
    assert!(read_loop_run_records(&env).is_empty());

    loop_ok(&env, &["trust", "grant"]);
    assert!(
        read_loop_arming(&env)[&key].enabled,
        "enablement must survive re-grant"
    );
    loop_ok(&env, &["loop", "tick"]);
    loop_ok(&env, &["loop", "tick"]);
    wait_for_path(&marker);
    let report = wait_for_loop_report(&env, "watch-stage");
    assert_eq!(report.result, LoopRunResult::Completed);
    let condition = report.condition.expect("condition evidence");
    assert_eq!(condition.when, "team.stage=Review");
    assert_eq!(condition.readings["team.stage"].as_deref(), Some("Review"));
}

#[test]
fn repo_each_worktree_condition_fans_out_from_closed_room_tick_without_workspace_record() {
    if which::which("tmux").is_err() && which::which("zellij").is_err() {
        crate::common::skip("neither tmux nor zellij on PATH");
        return;
    }
    let env = Env::new();
    let project = env.home_root.join("fanout-repo");
    std::fs::create_dir(&project).expect("project root");
    assert!(init_git_repo(&project));
    assert!(
        !env.state_path_for(&project).workspace_record.exists(),
        "precondition: no workspace record"
    );

    let alpha = rimz::worktree::create(
        &project,
        &rimz::config::WorktreeConfig::default(),
        Some("alpha"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .expect("create alpha worktree")
    .marker
    .worktree_path;
    let beta = rimz::worktree::create(
        &project,
        &rimz::config::WorktreeConfig::default(),
        Some("beta"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .expect("create beta worktree")
    .marker
    .worktree_path;
    assert!(
        !env.state_path_for(&project).workspace_record.exists(),
        "creating owned worktrees must not require a workspace record"
    );

    for (dir, stage) in [(&project, "Done"), (&alpha, "Done"), (&beta, "Review")] {
        let board = dir.join(".rimz/team/blackboard.md");
        std::fs::create_dir_all(board.parent().unwrap()).unwrap();
        std::fs::write(board, format!("Stage: {stage}\n")).unwrap();
    }

    env.write_config(
        &project,
        "[tasks.fanout]\nargs = [\"sh\", \"-c\", \"pwd > fired-cwd\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Done\"]\nrepeat = true\neach-worktree = true\n",
    );
    loop_ok_root(&env, &project, &["trust", "grant"]);
    loop_ok_root(&env, &project, &["loop", "enable", "fanout"]);
    assert!(
        !env.state_path_for(&project).workspace_record.exists(),
        "grant and enable must leave workspace record absent"
    );

    // Tick 1 (run from another directory so `loop_timer::task_roots` discovers `project` through
    // trust records): `discover_owned_cached` fans out across both owned worktrees and stamps both
    // without a workspace record.
    loop_ok(&env, &["loop", "tick"]);
    assert!(
        !env.state_path_for(&project).workspace_record.exists(),
        "arming tick must discover owned worktrees without a workspace record"
    );
    let runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&project), &env.runtime_root);
    let stamps = rimz::harness::schedule::last_stamps(&runtime);
    assert_eq!(
        stamps.len(),
        2,
        "expected one arming stamp per owned worktree: {stamps:?}"
    );
    assert!(!alpha.join("fired-cwd").exists());
    assert!(!beta.join("fired-cwd").exists());
    assert!(!project.join("fired-cwd").exists());

    // Tick 2 evaluates each owned worktree and fires only `alpha` (never `beta` or project root).
    loop_ok(&env, &["loop", "tick"]);
    let alpha_marker = alpha.join("fired-cwd");
    wait_for_path(&alpha_marker);
    let recorded_cwd =
        std::path::PathBuf::from(std::fs::read_to_string(&alpha_marker).unwrap().trim());
    assert_eq!(
        canonical(&recorded_cwd),
        canonical(&alpha),
        "fire must run in the matching owned worktree"
    );
    assert!(
        !beta.join("fired-cwd").exists(),
        "unmet owned worktree must not fire"
    );
    assert!(
        !project.join("fired-cwd").exists(),
        "each-worktree task must not fire at the project root"
    );
    assert!(env.state_path_for(&project).workspace_record.exists());
}

#[test]
fn durable_condition_latch_survives_deleted_runtime_lanes_for_machine_and_repo_fanout() {
    if which::which("tmux").is_err() && which::which("zellij").is_err() {
        crate::common::skip("neither tmux nor zellij on PATH");
        return;
    }
    let env = Env::new();
    // Separate project roots keep the two initial closed-room fires from racing each other on a
    // single cold-room birth claim while one `rimz loop tick` drives both roots together.
    let machine_root = env.project_root.clone();
    let fanout_root = env.home_root.join("fanout-repo");
    std::fs::create_dir(&fanout_root).expect("fanout project root");
    assert!(init_git_repo(&fanout_root));

    let alpha = rimz::worktree::create(
        &fanout_root,
        &rimz::config::WorktreeConfig::default(),
        Some("alpha"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .expect("create alpha worktree")
    .marker
    .worktree_path;
    let beta = rimz::worktree::create(
        &fanout_root,
        &rimz::config::WorktreeConfig::default(),
        Some("beta"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .expect("create beta worktree")
    .marker
    .worktree_path;

    let set_stage = |dir: &std::path::Path, stage: &str| {
        let board = dir.join(".rimz/team/blackboard.md");
        std::fs::create_dir_all(board.parent().unwrap()).unwrap();
        std::fs::write(board, format!("Stage: {stage}\n")).unwrap();
    };
    set_stage(&machine_root, "Done");
    set_stage(&alpha, "Done");
    set_stage(&beta, "Review");

    let machine_log = machine_root.join("machine-fires.log");
    let fanout_log = fanout_root.join("fanout-fires.log");
    write_loop_config(
        &env,
        &format!(
            "[tasks.machine-cond]\nroot = {:?}\nargs = [\"sh\", \"-c\", \"echo fired >> {}\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Done\"]\nrepeat = true\n",
            machine_root.to_str().unwrap(),
            machine_log.display(),
        ),
    );
    env.write_config(
        &fanout_root,
        &format!(
            "[tasks.repo-fanout]\nargs = [\"sh\", \"-c\", \"pwd >> {}\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Done\"]\nrepeat = true\neach-worktree = true\n",
            fanout_log.display(),
        ),
    );
    loop_ok_root(&env, &fanout_root, &["trust", "grant"]);
    loop_ok_root(&env, &fanout_root, &["loop", "enable", "repo-fanout"]);

    let line_count = |path: &std::path::Path| -> usize {
        std::fs::read_to_string(path)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    };
    let wait_for_lines = |path: &std::path::Path, expected: usize| {
        let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
        while line_count(path) < expected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            line_count(path),
            expected,
            "expected {expected} fire line(s) in {}: {:?}; run records: {:?}",
            path.display(),
            std::fs::read_to_string(path),
            read_loop_run_records(&env)
        );
    };

    let machine_runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&machine_root), &env.runtime_root);
    let fanout_runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&fanout_root), &env.runtime_root);
    let machine_key = machine_task_key("machine-cond");
    let fanout_key = project_task_key(&fanout_root, "repo-fanout");
    let alpha_key = rimz::utils::path::normalize_path_lexical(&alpha)
        .display()
        .to_string();

    // Tick 1 arms both tasks; Tick 2 fires machine-cond once and repo-fanout once in alpha.
    loop_ok(&env, &["loop", "tick"]);
    loop_ok(&env, &["loop", "tick"]);
    wait_for_lines(&machine_log, 1);
    wait_for_lines(&fanout_log, 1);
    assert_eq!(
        canonical(std::path::Path::new(
            std::fs::read_to_string(&fanout_log).unwrap().trim()
        )),
        canonical(&alpha),
        "repo-fanout must fire in alpha"
    );

    let records = task_records(&env);
    assert!(
        records
            .live(&machine_key)
            .expect("machine record bound")
            .1
            .condition_latches
            .contains_key(""),
        "machine durable latch must be stored"
    );
    assert!(
        records
            .live(&fanout_key)
            .expect("fanout record bound")
            .1
            .condition_latches
            .contains_key(&alpha_key),
        "fanout alpha durable latch must be stored"
    );

    // Tear down both born rooms (ending their sidebars so `loop tick` owns the roots again) and
    // delete both runtime lanes to simulate a reboot while both conditions remain true.
    for (root, runtime) in [
        (&machine_root, &machine_runtime),
        (&fanout_root, &fanout_runtime),
    ] {
        loop_ok_root(&env, root, &["reset", "--yes", "--no-start"]);
        for lane in ["loop-fire.json", "loop-when.json"] {
            let path = runtime.lane_path(lane);
            if path.exists() {
                std::fs::remove_file(&path).unwrap();
            }
            assert!(
                !path.exists(),
                "runtime lane {} must be gone before post-reboot ticks",
                path.display()
            );
        }
    }

    // Post-reboot ticks with both conditions still true must re-arm and restore fired state
    // without spawning a second fire for either task.
    let before_reboot_ticks = std::fs::read(task_records_path(&env)).unwrap();
    for _ in 0..3 {
        loop_ok(&env, &["loop", "tick"]);
    }
    assert_eq!(
        std::fs::read(task_records_path(&env)).unwrap(),
        before_reboot_ticks,
        "steady post-reboot true ticks must not rewrite tasks.json"
    );
    for runtime in [&machine_runtime, &fanout_runtime] {
        let when_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(runtime.lane_path("loop-when.json")).unwrap())
                .unwrap();
        let map = when_json.as_object().expect("when state map");
        assert_eq!(map.len(), 1, "expected restored fired cache entry: {map:?}");
        assert!(
            map.values().all(|entry| entry["fired"] == json!(true)),
            "expected fired: true restored from durable latch: {map:?}"
        );
    }
    assert_eq!(
        line_count(&machine_log),
        1,
        "machine-cond must not refire after reboot while still true"
    );
    assert_eq!(
        line_count(&fanout_log),
        1,
        "repo-fanout alpha must not refire after reboot while still true"
    );

    // A false reading clears both durable latches and drops runtime hold state.
    set_stage(&machine_root, "Review");
    set_stage(&alpha, "Review");
    loop_ok(&env, &["loop", "tick"]);
    let cleared = task_records(&env);
    assert!(
        cleared
            .live(&machine_key)
            .expect("machine record")
            .1
            .condition_latches
            .is_empty(),
        "false tick must clear machine durable latch"
    );
    assert!(
        cleared
            .live(&fanout_key)
            .expect("fanout record")
            .1
            .condition_latches
            .is_empty(),
        "false tick must clear fanout alpha durable latch"
    );
    assert_eq!(line_count(&machine_log), 1);
    assert_eq!(line_count(&fanout_log), 1);

    // Returning to true fires each task once more (and beta, still Review, never fires).
    set_stage(&machine_root, "Done");
    set_stage(&alpha, "Done");
    loop_ok(&env, &["loop", "tick"]);
    wait_for_lines(&machine_log, 2);
    wait_for_lines(&fanout_log, 2);
    let fanout_lines = std::fs::read_to_string(&fanout_log).unwrap();
    for line in fanout_lines.lines() {
        assert_eq!(
            canonical(std::path::Path::new(line.trim())),
            canonical(&alpha),
            "beta stayed Review and must never fire: {fanout_lines}"
        );
    }
    let relatch = task_records(&env);
    assert!(
        relatch
            .live(&machine_key)
            .expect("machine record")
            .1
            .condition_latches
            .contains_key(""),
        "second fire must re-set machine durable latch"
    );
    assert!(
        relatch
            .live(&fanout_key)
            .expect("fanout record")
            .1
            .condition_latches
            .contains_key(&alpha_key),
        "second fire must re-set fanout alpha durable latch"
    );
}

#[test]
fn repo_condition_task_keeps_fired_latch_across_non_trigger_edit_and_regrant() {
    if which::which("tmux").is_err() && which::which("zellij").is_err() {
        crate::common::skip("neither tmux nor zellij on PATH");
        return;
    }
    for (case, edited_label, edited_token) in [
        ("label", "updated-non-trigger-label", "v1"),
        ("args", "initial-label", "v2-updated"),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let board = env.project_root.join(".rimz/team/blackboard.md");
        std::fs::create_dir_all(board.parent().unwrap()).unwrap();
        let set_stage = |stage: &str| {
            std::fs::write(&board, format!("Stage: {stage}\n")).unwrap();
        };
        set_stage("Done");

        let fire_log = env.project_root.join("fires.log");
        let config_for = |label: &str, token: &str| {
            format!(
                "[tasks.watch-stage]\nlabel = {label:?}\nargs = [\"sh\", \"-c\", \"echo {token} >> {}\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Done\"]\nrepeat = true\n\n\
                 [tasks.anchor]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Never\"]\nrepeat = true\n",
                fire_log.display()
            )
        };
        env.write_config(&env.project_root, &config_for("initial-label", "v1"));
        loop_ok(&env, &["trust", "grant"]);
        loop_ok(&env, &["loop", "enable", "watch-stage"]);

        let key = project_task_key(&env.project_root, "watch-stage");
        let watch_id = task_id(&env, "watch-stage");
        let watch_stamp_key = watch_id.to_string();
        let runtime = env.runtime_paths();
        let read_lines = || -> Vec<String> {
            std::fs::read_to_string(&fire_log)
                .map(|text| {
                    text.split_inclusive('\n')
                        .filter_map(|line| line.strip_suffix('\n'))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let wait_for_lines = |expected: usize| {
            let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
            while read_lines().len() < expected && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            let lines = read_lines();
            assert_eq!(
                lines.len(),
                expected,
                "{case}: expected {expected} fire line(s) in {}: {lines:?}; run records: {:?}",
                fire_log.display(),
                read_loop_run_records(&env)
            );
        };
        let read_when_map = || -> serde_json::Map<String, serde_json::Value> {
            let path = runtime.lane_path("loop-when.json");
            let Ok(bytes) = std::fs::read(&path) else {
                return serde_json::Map::new();
            };
            serde_json::from_slice::<serde_json::Value>(&bytes)
                .expect("when state json")
                .as_object()
                .expect("when state map")
                .clone()
        };

        loop_ok(&env, &["loop", "tick"]);
        loop_ok(&env, &["loop", "tick"]);
        wait_for_lines(1);
        let first_report = wait_for_loop_report(&env, "watch-stage");
        assert_eq!(
            first_report.result,
            LoopRunResult::Completed,
            "{case}: {first_report:?}"
        );
        #[cfg(target_os = "linux")]
        {
            wait_for_loop_runs_to_exit(&env, "watch-stage");
            if let Some(run_id) = first_report.run_id.as_deref() {
                crate::common::wait::wait_for_workflow_run_to_exit(&env, run_id);
            }
        }
        assert_eq!(read_lines(), vec!["v1".to_owned()], "{case}");

        let initial_records = task_records(&env);
        let (live_id, live_record) = initial_records
            .live(&key)
            .expect("watch-stage record bound");
        assert_eq!(live_id, &watch_id, "{case}");
        assert!(
            live_record.condition_latches.contains_key(""),
            "{case}: durable latch must be stored after first fire: {:?}",
            live_record.condition_latches
        );
        assert!(
            live_record.marks.values().all(|mark| !mark.once),
            "{case}: once-per-checkout must stay off: {:?}",
            live_record.marks
        );

        loop_ok(&env, &["reset", "--yes", "--no-start"]);
        assert!(
            !rimz::sidebar::fresh_sidebar_present(&runtime),
            "{case}: room must be closed so external loop tick owns the root"
        );

        env.write_config(&env.project_root, &config_for(edited_label, edited_token));
        let watch_item = rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "watch-stage");
        let anchor_item = rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "anchor");
        let status = rimz::trust::status_with_roots(&env.project_root, &env.rimz_home()).unwrap();
        assert_eq!(
            status
                .items
                .iter()
                .find(|item| item.id == watch_item)
                .map(|item| item.state),
            Some(rimz::trust::ItemState::Changed),
            "{case}: edited task must be held as Changed: {:?}",
            status.items
        );
        assert_eq!(
            status
                .items
                .iter()
                .find(|item| item.id == anchor_item)
                .map(|item| item.state),
            Some(rimz::trust::ItemState::Granted),
            "{case}: sibling anchor must remain Granted: {:?}",
            status.items
        );

        loop_ok(&env, &["loop", "tick"]);
        loop_ok(&env, &["gc"]);
        let stamps_while_held = rimz::harness::schedule::last_stamps(&runtime);
        assert!(
            stamps_while_held.contains_key("anchor")
                && !stamps_while_held.contains_key(&watch_stamp_key),
            "{case}: held tick must evaluate the root and exclude held task from loop-fire.json: {stamps_while_held:?}"
        );
        let when_while_held = read_when_map();
        assert!(
            !when_while_held.contains_key(&watch_stamp_key),
            "{case}: held tick must leave held task absent from loop-when.json: {when_while_held:?}"
        );
        let held_records = task_records(&env);
        let (held_id, held_record) = held_records.live(&key).expect("record kept while held");
        assert_eq!(held_id, &watch_id, "{case}");
        assert!(
            held_record.arming.is_some_and(|arming| arming.enabled),
            "{case}: enablement must survive hold and gc: {:?}",
            held_record.arming
        );
        assert!(
            held_record.condition_latches.contains_key(""),
            "{case}: durable latch must survive hold and gc: {:?}",
            held_record.condition_latches
        );
        assert_eq!(read_lines(), vec!["v1".to_owned()], "{case}");

        loop_ok(&env, &["trust", "grant", "task:watch-stage"]);
        let regranted_records = task_records(&env);
        let (regranted_id, regranted_record) = regranted_records
            .live(&key)
            .expect("record kept across re-grant");
        assert_eq!(
            regranted_id, &watch_id,
            "{case}: re-grant must keep the same task record"
        );
        assert!(
            regranted_record.arming.is_some_and(|arming| arming.enabled),
            "{case}: enablement must survive re-grant: {:?}",
            regranted_record.arming
        );
        assert!(
            regranted_record.condition_latches.contains_key(""),
            "{case}: durable latch must survive re-grant: {:?}",
            regranted_record.condition_latches
        );

        let before_regrant_ticks = std::fs::read(task_records_path(&env)).unwrap();
        loop_ok(&env, &["loop", "tick"]);
        let stamps_after_rearm = rimz::harness::schedule::last_stamps(&runtime);
        let rearm_stamp = *stamps_after_rearm.get(&watch_stamp_key).unwrap_or_else(|| {
            panic!(
                "{case}: first tick after re-grant must re-arm watch-stage: {stamps_after_rearm:?}"
            )
        });

        loop_ok(&env, &["loop", "tick"]);
        let stamps_after_eval = rimz::harness::schedule::last_stamps(&runtime);
        assert_eq!(
            stamps_after_eval.get(&watch_stamp_key).copied(),
            Some(rearm_stamp),
            "{case}: post-regrant evaluation tick must not advance fire stamp: {stamps_after_eval:?}"
        );
        let when_after_eval = read_when_map();
        assert_eq!(
            when_after_eval
                .get(&watch_stamp_key)
                .and_then(|entry| entry.get("fired")),
            Some(&json!(true)),
            "{case}: post-regrant tick must evaluate watch-stage and restore fired=true from durable latch: {when_after_eval:?}"
        );
        assert_eq!(
            std::fs::read(task_records_path(&env)).unwrap(),
            before_regrant_ticks,
            "{case}: post-regrant latched tick must not rewrite tasks.json"
        );

        loop_ok(&env, &["loop", "tick"]);
        assert_eq!(
            rimz::harness::schedule::last_stamps(&runtime)
                .get(&watch_stamp_key)
                .copied(),
            Some(rearm_stamp),
            "{case}: steady post-regrant true tick must not refire"
        );
        #[cfg(target_os = "linux")]
        wait_for_loop_runs_to_exit(&env, "watch-stage");
        assert_eq!(
            read_lines(),
            vec!["v1".to_owned()],
            "{case}: re-granted task must not refire while condition stays true"
        );

        set_stage("Review");
        loop_ok(&env, &["loop", "tick"]);
        let cleared_records = task_records(&env);
        assert!(
            cleared_records
                .live(&key)
                .expect("record live after false tick")
                .1
                .condition_latches
                .is_empty(),
            "{case}: false tick must clear durable latch: {:?}",
            cleared_records.live(&key)
        );
        assert!(
            !read_when_map().contains_key(&watch_stamp_key),
            "{case}: false tick must drop runtime when state"
        );
        assert_eq!(read_lines(), vec!["v1".to_owned()], "{case}");

        let before_second_fire = run_mark(&env, "watch-stage");
        set_stage("Done");
        loop_ok(&env, &["loop", "tick"]);
        wait_for_lines(2);
        let second_report = wait_for_loop_report_after(&env, "watch-stage", before_second_fire);
        assert_eq!(
            second_report.result,
            LoopRunResult::Completed,
            "{case}: {second_report:?}"
        );
        #[cfg(target_os = "linux")]
        {
            wait_for_loop_runs_to_exit(&env, "watch-stage");
            if let Some(run_id) = second_report.run_id.as_deref() {
                crate::common::wait::wait_for_workflow_run_to_exit(&env, run_id);
            }
        }
        assert_eq!(
            read_lines(),
            vec!["v1".to_owned(), edited_token.to_owned()],
            "{case}: false->true control must fire again under the edited definition"
        );
        let loaded = rimz::config::effective::project_tasks(&env.project_root, &env.rimz_home())
            .expect("project tasks load")
            .expect("project tasks present");
        assert_eq!(
            loaded.tasks.0["watch-stage"].label.as_deref(),
            Some(edited_label),
            "{case}: edited label must be active"
        );
        assert!(
            task_records(&env)
                .live(&key)
                .expect("record live after second fire")
                .1
                .condition_latches
                .contains_key(""),
            "{case}: second fire must re-set durable latch"
        );
    }
}

#[test]
fn t7_upgrade_legacy_trust_toml_keeps_enablement_across_grant_all_and_selector_grant() {
    let env = Env::new();

    let all_project = env.home_root.join("upgrade-all");
    std::fs::create_dir_all(&all_project).expect("all project");
    let all_marker = all_project.join("fired-all");
    write_project_config_at(
        &all_project,
        &format!(
            "[tasks.nightly]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
            all_marker.display()
        ),
    );
    loop_ok_root(&env, &all_project, &["trust", "grant"]);
    loop_ok_root(&env, &all_project, &["loop", "enable", "nightly"]);
    loop_ok_root(&env, &all_project, &["trust", "revoke"]);
    let all_ws = rimz::WorkspaceId::from_project_root(&all_project);
    let legacy_all = env
        .rimz_home()
        .join("trust")
        .join(all_ws.as_str())
        .join("trust.toml");
    std::fs::create_dir_all(legacy_all.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_all,
        format!(
            "project_root = {:?}\nsurface_hash = 'sha256:legacy'\nsurface_json = '{{}}'\ngranted_at = '2026-01-01T00:00:00Z'\n",
            all_project.display().to_string()
        ),
    )
    .unwrap();
    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    let mut arming = read_loop_arming(&env);
    arming
        .get_mut(&project_task_key(&all_project, "nightly"))
        .expect("nightly arming")
        .at = Some(prior);
    write_loop_arming(&env, &arming);
    write_loop_fire_state_for_root(
        &env,
        &all_project,
        BTreeMap::from([("nightly".to_owned(), prior)]),
    );

    loop_ok(&env, &["loop", "tick"]);
    assert!(!all_marker.exists(), "held task must not fire before grant");
    assert!(legacy_all.exists());

    let (_out, first_err) = loop_fail_root(&env, &all_project, &["loop", "run", "nightly"]);
    assert!(
        first_err.contains("repository item task:nightly is held (new)")
            && first_err.contains("this RimZ version trusts per item"),
        "{first_err}"
    );
    assert!(!legacy_all.exists(), "legacy notice must clear trust.toml");

    let (_out, second_err) = loop_fail_root(&env, &all_project, &["loop", "run", "nightly"]);
    assert!(
        second_err.contains("repository item task:nightly is held (new)")
            && !second_err.contains("this RimZ version trusts per item"),
        "{second_err}"
    );

    loop_ok_root(&env, &all_project, &["trust", "grant"]);
    assert!(read_loop_arming(&env)[&project_task_key(&all_project, "nightly")].enabled);
    loop_ok(&env, &["loop", "tick"]);
    wait_for_path(&all_marker);

    let sel_project = env.home_root.join("upgrade-selector");
    std::fs::create_dir_all(&sel_project).expect("selector project");
    let sel_marker = sel_project.join("fired-sel");
    write_project_config_at(
        &sel_project,
        &format!(
            "[tasks.keep]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n\
             [tasks.other]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
            sel_marker.display()
        ),
    );
    loop_ok_root(&env, &sel_project, &["trust", "grant"]);
    loop_ok_root(&env, &sel_project, &["loop", "enable", "keep"]);
    loop_ok_root(&env, &sel_project, &["trust", "revoke"]);
    let sel_ws = rimz::WorkspaceId::from_project_root(&sel_project);
    let legacy_sel = env
        .rimz_home()
        .join("trust")
        .join(sel_ws.as_str())
        .join("trust.toml");
    std::fs::create_dir_all(legacy_sel.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_sel,
        format!(
            "project_root = {:?}\nsurface_hash = 'sha256:legacy'\nsurface_json = '{{}}'\ngranted_at = '2026-01-01T00:00:00Z'\n",
            sel_project.display().to_string()
        ),
    )
    .unwrap();
    let mut arming = read_loop_arming(&env);
    arming
        .get_mut(&project_task_key(&sel_project, "keep"))
        .expect("keep arming")
        .at = Some(prior);
    write_loop_arming(&env, &arming);
    write_loop_fire_state_for_root(
        &env,
        &sel_project,
        BTreeMap::from([("keep".to_owned(), prior)]),
    );

    loop_ok(&env, &["loop", "tick"]);
    assert!(!sel_marker.exists());

    loop_ok_root(&env, &sel_project, &["trust", "grant", "task:keep"]);
    assert!(read_loop_arming(&env)[&project_task_key(&sel_project, "keep")].enabled);
    assert!(
        !rimz::trust::is_item_granted_with_roots(
            &sel_project,
            &env.rimz_home(),
            &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "other"),
        )
        .expect("other stays held")
    );
    loop_ok(&env, &["loop", "tick"]);
    wait_for_path(&sel_marker);
}

#[test]
fn t7_gc_keeps_enablement_when_repo_task_is_held_or_project_config_is_unparseable() {
    let env = Env::new();
    env.record(&env.project_root);
    let marker = env.project_root.join("gc-survived");
    let config_v1 = format!(
        "[tasks.nightly]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
        marker.display()
    );
    let config_v2 = format!(
        "[tasks.nightly]\nargs = [\"sh\", \"-c\", \"true && touch {}\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
        marker.display()
    );
    write_project_config(&env, &config_v1);
    grant_project_trust(&env);
    loop_ok(&env, &["loop", "enable", "nightly"]);
    let key = project_task_key(&env.project_root, "nightly");
    assert!(read_loop_arming(&env)[&key].enabled);

    write_project_config(&env, &config_v2);
    loop_ok(&env, &["gc"]);
    assert!(
        read_loop_arming(&env)
            .get(&key)
            .is_some_and(|arming| arming.enabled),
        "gc must keep arming while repo task is held (changed)"
    );

    write_project_config(&env, "[tasks.nightly\nnot valid toml\n");
    loop_ok(&env, &["gc"]);
    let listed = loop_ok(&env, &["loop", "list"]);
    assert!(
        listed.lines().any(|line| {
            line.starts_with("⊘ needs trust")
                && line.contains("nightly")
                && line.contains("unreadable")
        }),
        "unparseable config must hold previously granted task unreadable:\n{listed}"
    );
    assert!(
        read_loop_arming(&env)
            .get(&key)
            .is_some_and(|arming| arming.enabled),
        "gc must keep arming while .rimz/config.toml is unparseable"
    );

    write_project_config(&env, &config_v2);
    loop_ok(&env, &["trust", "grant", "task:nightly"]);
    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    let mut arming = read_loop_arming(&env);
    arming.get_mut(&key).expect("arming kept").at = Some(prior);
    write_loop_arming(&env, &arming);
    write_loop_fire_state_for_root(
        &env,
        &env.project_root,
        BTreeMap::from([("nightly".to_owned(), prior)]),
    );
    loop_ok(&env, &["loop", "tick"]);
    wait_for_path(&marker);

    let legacy_env = Env::new();
    legacy_env.record(&legacy_env.project_root);
    let legacy_marker = legacy_env.project_root.join("gc-legacy-survived");
    let legacy_config = format!(
        "[tasks.nightly]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
        legacy_marker.display()
    );
    write_project_config(&legacy_env, &legacy_config);
    grant_project_trust(&legacy_env);
    loop_ok(&legacy_env, &["loop", "enable", "nightly"]);
    loop_ok(&legacy_env, &["trust", "revoke"]);
    let legacy_ws = rimz::WorkspaceId::from_project_root(&legacy_env.project_root);
    let legacy_trust = legacy_env
        .rimz_home()
        .join("trust")
        .join(legacy_ws.as_str())
        .join("trust.toml");
    std::fs::create_dir_all(legacy_trust.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_trust,
        format!(
            "project_root = {:?}\nsurface_hash = 'sha256:legacy'\nsurface_json = '{{}}'\ngranted_at = '2026-01-01T00:00:00Z'\n",
            legacy_env.project_root.display().to_string()
        ),
    )
    .unwrap();
    let legacy_key = project_task_key(&legacy_env.project_root, "nightly");
    assert!(read_loop_arming(&legacy_env)[&legacy_key].enabled);

    write_project_config(&legacy_env, "[tasks.nightly\nnot valid toml\n");
    loop_ok(&legacy_env, &["gc"]);
    assert!(
        read_loop_arming(&legacy_env)
            .get(&legacy_key)
            .is_some_and(|arming| arming.enabled),
        "gc must keep ungranted legacy-record arming while .rimz/config.toml is unparseable"
    );

    write_project_config(&legacy_env, "tasks = \"bad\"\n");
    loop_ok(&legacy_env, &["gc"]);
    assert!(
        read_loop_arming(&legacy_env)
            .get(&legacy_key)
            .is_some_and(|arming| arming.enabled),
        "gc must keep ungranted legacy-record arming when tasks has the wrong type"
    );

    let legacy_config_path = legacy_env.project_root.join(".rimz/config.toml");
    std::fs::remove_file(&legacy_config_path).unwrap();
    std::fs::create_dir(&legacy_config_path).unwrap();
    loop_ok(&legacy_env, &["gc"]);
    assert!(
        read_loop_arming(&legacy_env)
            .get(&legacy_key)
            .is_some_and(|arming| arming.enabled),
        "gc must keep ungranted legacy-record arming while .rimz/config.toml is unreadable"
    );

    std::fs::remove_dir(&legacy_config_path).unwrap();
    write_project_config(&legacy_env, &legacy_config);
    loop_ok(&legacy_env, &["trust", "grant", "task:nightly"]);
    let mut legacy_arming = read_loop_arming(&legacy_env);
    assert!(
        legacy_arming
            .get(&legacy_key)
            .is_some_and(|arming| arming.enabled),
        "arming must still be enabled after config recovery and re-grant"
    );
    legacy_arming.get_mut(&legacy_key).expect("arming kept").at = Some(prior);
    write_loop_arming(&legacy_env, &legacy_arming);
    write_loop_fire_state_for_root(
        &legacy_env,
        &legacy_env.project_root,
        BTreeMap::from([("nightly".to_owned(), prior)]),
    );
    loop_ok(&legacy_env, &["loop", "tick"]);
    wait_for_path(&legacy_marker);
}

#[test]
fn t6_granted_repo_task_targeting_held_repo_workflow_and_agent_stays_held_until_target_granted() {
    let env = Env::new();
    env.record(&env.project_root);
    let wf_file = env.project_root.join(".rimz/workflows/ship/workflow.js");
    std::fs::create_dir_all(wf_file.parent().unwrap()).unwrap();
    std::fs::write(&wf_file, "export default () => 1;\n").unwrap();
    let agent_file = env.project_root.join(".rimz/agents/coder.md");
    std::fs::create_dir_all(agent_file.parent().unwrap()).unwrap();
    std::fs::write(
        &agent_file,
        "---\ndescription: Coder\nharness: claude\n---\nBody.\n",
    )
    .unwrap();
    write_project_config(
        &env,
        "[tasks.run-wf]\nkind = \"workflow\"\ntarget = \"ship\"\ncron = \"0 * * * *\"\n\
         [tasks.run-agent]\nkind = \"agent\"\ntarget = \"coder\"\ncron = \"0 * * * *\"\n",
    );

    loop_ok(&env, &["trust", "grant", "task:run-wf"]);
    loop_ok(&env, &["trust", "grant", "task:run-agent"]);

    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    let list = loop_ok(&env, &["loop", "list"]);
    assert!(
        list.lines()
            .any(|line| line.starts_with("⊘ needs trust") && line.contains("run-wf"))
            && list
                .lines()
                .any(|line| line.starts_with("⊘ needs trust") && line.contains("run-agent")),
        "{list}"
    );
    let (_out, wf_err) = loop_fail(&env, &["loop", "run", "run-wf"]);
    assert!(
        wf_err.contains("task:run-wf reaches held repository item workflow:ship (new)")
            && wf_err.contains("rimz trust grant workflow:ship"),
        "{wf_err}"
    );
    let (_out, agent_err) = loop_fail(&env, &["loop", "run", "run-agent"]);
    assert!(
        agent_err.contains("task:run-agent reaches held repository item agent:coder (new)")
            && agent_err.contains("rimz trust grant agent:coder"),
        "{agent_err}"
    );

    loop_ok(&env, &["trust", "grant", "workflow:ship"]);
    let after_wf = loop_ok(&env, &["loop", "list"]);
    assert!(
        after_wf
            .lines()
            .any(|line| line.starts_with("○ off") && line.contains("run-wf"))
            && after_wf
                .lines()
                .any(|line| line.starts_with("⊘ needs trust") && line.contains("run-agent")),
        "{after_wf}"
    );
}

#[test]
fn d4_in_flight_machine_fire_finishes_and_stops_after_held_repo_namesake_appears() {
    let env = Env::new();
    env.record(&env.project_root);
    let started = env.project_root.join("machine-started");
    write_loop_config(
        &env,
        &format!(
            "[tasks.shared]\nargs = [\"sh\", \"-c\", \"touch {} && sleep 30\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"*/15 * * * *\"\n",
            started.display(),
            env.project_root.display()
        ),
    );

    loop_ok(&env, &["loop", "run", "shared"]);
    wait_for_path(&started);

    write_project_config(
        &env,
        "[tasks.shared]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"*/15 * * * *\"\n",
    );

    let (_out, err) = loop_fail(&env, &["loop", "run", "shared"]);
    assert!(
        err.contains("repository item task:shared is held (new)"),
        "{err}"
    );

    let stopped = loop_ok(&env, &["loop", "stop", "shared"]);
    assert!(stopped.contains("stopped"), "{stopped}");
    let report = wait_for_loop_report(&env, "shared");
    assert_eq!(report.result, LoopRunResult::Canceled);
}

#[test]
fn t8_closed_room_tick_and_list_all_discover_only_roots_with_task_grants() {
    let env = Env::new();
    let task_proj = env.home_root.join("t8-task-proj");
    let env_only_proj = env.home_root.join("t8-env-only-proj");
    std::fs::create_dir_all(&task_proj).unwrap();
    std::fs::create_dir_all(&env_only_proj).unwrap();
    let marker = task_proj.join("t8-fired");

    write_project_config_at(
        &task_proj,
        &format!(
            "[tasks.bg-job]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
            marker.display()
        ),
    );
    write_project_config_at(
        &env_only_proj,
        "[[agents]]\nname = \"claude\"\nenv = { FOO = \"1\" }\n\n\
         [tasks.ungranted]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
    );

    loop_ok_root(&env, &task_proj, &["trust", "grant", "task:bg-job"]);
    loop_ok_root(&env, &task_proj, &["loop", "enable", "bg-job"]);
    loop_ok_root(&env, &env_only_proj, &["trust", "grant", "env:claude"]);

    assert!(!env.state_path_for(&task_proj).workspace_record.exists());
    assert!(!env.state_path_for(&env_only_proj).workspace_record.exists());

    let listed = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        listed.contains("bg-job") && !listed.contains("ungranted"),
        "{listed}"
    );

    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    let mut arming = read_loop_arming(&env);
    arming
        .get_mut(&project_task_key(&task_proj, "bg-job"))
        .expect("bg-job arming")
        .at = Some(prior);
    write_loop_arming(&env, &arming);
    write_loop_fire_state_for_root(
        &env,
        &task_proj,
        BTreeMap::from([("bg-job".to_owned(), prior)]),
    );

    loop_ok(&env, &["loop", "tick"]);
    wait_for_path(&marker);
    assert!(!env.state_path_for(&env_only_proj).workspace_record.exists());
}

#[test]
fn t8_closed_room_with_only_held_project_tasks_is_not_discovered_as_active() {
    let env = Env::new();
    let changed_proj = env.home_root.join("t8-changed-proj");
    let removed_proj = env.home_root.join("t8-removed-proj");
    std::fs::create_dir_all(&changed_proj).unwrap();
    std::fs::create_dir_all(&removed_proj).unwrap();

    write_project_config_at(
        &changed_proj,
        "[tasks.changed-job]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
    );
    write_project_config_at(
        &removed_proj,
        "[tasks.retired]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
    );
    loop_ok_root(&env, &changed_proj, &["trust", "grant", "task:changed-job"]);
    loop_ok_root(&env, &removed_proj, &["trust", "grant", "task:retired"]);

    write_project_config_at(
        &changed_proj,
        "[tasks.changed-job]\nargs = [\"false\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
    );
    write_project_config_at(
        &removed_proj,
        "[tasks.new-only]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
    );

    let listed = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        !listed.contains("changed-job") && !listed.contains("new-only"),
        "{listed}"
    );

    loop_ok(&env, &["loop", "tick"]);
    let changed_runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&changed_proj), &env.runtime_root);
    let removed_runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&removed_proj), &env.runtime_root);
    assert!(
        !changed_runtime.root.exists(),
        "tick must not prepare runtime dirs for a closed room with only held tasks: {}",
        changed_runtime.root.display()
    );
    assert!(
        !removed_runtime.root.exists(),
        "tick must not prepare runtime dirs for a closed room with only removed grant + ungranted task: {}",
        removed_runtime.root.display()
    );

    loop_ok_root(&env, &changed_proj, &["trust", "grant", "task:changed-job"]);
    let relisted = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        relisted.contains("changed-job") && !relisted.contains("new-only"),
        "{relisted}"
    );
}

#[test]
fn unparseable_project_config_keeps_previously_granted_task_shadowing_machine_and_lists_blocked() {
    let env = Env::new();
    env.record(&env.project_root);
    let nightly_machine_marker = env.project_root.join("machine-nightly-fired");
    let other_machine_marker = env.project_root.join("machine-other-fired");
    write_loop_config(
        &env,
        &format!(
            "[tasks.nightly]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n\
             [tasks.other]\nargs = [\"sh\", \"-c\", \"touch {}\"]\ntimeout = \"1m\"\nroot = \"{}\"\ncron = \"* * * * *\"\n",
            nightly_machine_marker.display(),
            env.project_root.display(),
            other_machine_marker.display(),
            env.project_root.display(),
        ),
    );
    write_project_config(
        &env,
        "[tasks.nightly]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"* * * * *\"\n",
    );
    loop_ok(&env, &["trust", "grant", "task:nightly"]);

    write_project_config(&env, "[tasks.nightly\nnot valid toml\n");

    let listed = loop_ok(&env, &["loop", "list"]);
    assert!(
        listed.lines().any(|line| {
            line.starts_with("⊘ needs trust")
                && line.contains("nightly")
                && line.contains("unreadable")
        }) && listed.lines().any(|line| line.contains("other")),
        "{listed}"
    );

    let listed_json: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let tasks = listed_json["rooms"][0]["tasks"].as_array().unwrap();
    let nightly_row = tasks
        .iter()
        .find(|row| row["name"] == "nightly")
        .expect("nightly row present");
    assert_eq!(nightly_row["attention"], "blocked");
    assert_eq!(nightly_row["held"]["item"], "task:nightly");
    assert_eq!(nightly_row["held"]["state"], "unreadable");
    assert!(
        nightly_row["held"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("cannot parse")),
        "{nightly_row}"
    );
    assert!(nightly_row["held"].get("grant_command").is_none());
    assert!(tasks.iter().any(|row| row["name"] == "other"), "{tasks:?}");

    let (_out, err) = loop_fail(&env, &["loop", "fire", "nightly"]);
    assert!(
        err.contains("repository item task:nightly is unreadable"),
        "{err}"
    );
    assert!(!nightly_machine_marker.exists());

    let prior = Timestamp::now() - SignedDuration::from_mins(2);
    write_loop_fire_state_for_root(
        &env,
        &env.project_root,
        BTreeMap::from([("nightly".to_owned(), prior), ("other".to_owned(), prior)]),
    );
    loop_ok(&env, &["loop", "tick"]);
    wait_for_path(&other_machine_marker);
    assert!(
        !nightly_machine_marker.exists(),
        "machine namesake must stay shadowed while repo config is unreadable"
    );
}

#[test]
fn loop_deliver_fire_does_not_run_middleware() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("deny.js"),
        "export default function () { return reject('must not run on loop deliver'); }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("sess-deliver-mw"),
                launch_id: None,
                agent_name: "claude".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams::default(),
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("feature-deliver-mw".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    for signal in [
        rimz::agents::LifecycleSignal::Registered,
        rimz::agents::LifecycleSignal::TurnStarted { turn_id: None },
    ] {
        let mut observation = rimz::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-deliver-mw")),
            signal,
        );
        observation.agent_name = Some("claude".to_owned());
        env.store()
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    seed_wait(
        &env,
        "deliver-mw-wait",
        "sess-deliver-mw",
        "@claude",
        TaskEntry {
            signal: Some("deploy.finished".to_owned()),
            team: Some(rimz::ids::TeamInstanceId::new("binding", None).unwrap()),
            matches: matching("outcome", "failure"),
            prompt: Some("Inspect deployment".to_owned()),
            repeat: true,
            ..TaskEntry::default()
        },
    );

    loop_ok(
        &env,
        &[
            "events",
            "emit",
            "deploy.finished",
            "--json",
            r#"{"outcome":"failure"}"#,
        ],
    );
    wait_for_loop_run_records(&env, "deliver-mw-wait", |rows| !rows.is_empty());
    let records = read_loop_run_records(&env);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0].result,
        LoopRunResult::Delivered,
        "loop deliver must skip middleware: {records:?}"
    );
    let pending = env.store().list_pending_messages().unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].agent_id.as_str(), "sess-deliver-mw");
}
