//! Room-list behavior at the CLI boundary.

use super::*;
use rimz::harness::schedule::TaskKind;
use rimz::harness::schedule::run_log::SignalRecord;
use std::path::PathBuf;

fn task(root: &Path) -> TaskEntry {
    TaskEntry {
        root: root.to_owned(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        cron: Some("0 * * * *".into()),
        ..TaskEntry::default()
    }
}

fn cron_away_from_now() -> String {
    let hour = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .hour();
    format!("0 {} * * *", (hour + 12) % 24)
}

fn config(env: &Env, tasks: BTreeMap<String, TaskEntry>) {
    write_loop_config(
        env,
        &toml::to_string(&LoopConfig {
            tasks: Tasks(tasks),
            ..LoopConfig::default()
        })
        .unwrap(),
    );
}

fn record(name: &str, root: &Path, result: LoopRunResult, minutes: i64) -> LoopRunRecord {
    let mut record = LoopRunRecord::new(name, result, LoopRunMode::Manual, 0);
    record.root = Some(root.to_owned());
    record.at = Timestamp::now() - SignedDuration::from_mins(minutes);
    if result == LoopRunResult::SignalSkipped {
        record.signal = Some(SignalRecord {
            name: "ci.passed".parse().unwrap(),
            payload: serde_json::Map::new(),
        });
    }
    record
}

/// Seed a live run of loop task `task` at `checkout`, its agent step waiting on `work` when
/// given; returns its record's path.
fn seed_task_run(
    env: &Env,
    task: &str,
    checkout: &Path,
    work: Option<rimz::store::workflow_run::Work>,
) -> PathBuf {
    seed_fired_run(
        env,
        &env.project_root,
        checkout,
        task,
        Timestamp::now(),
        work,
    )
}

/// Seed a live run of loop task `task` of the room at `root` in `checkout`, created at
/// `created_at`, its agent step waiting on `work` when given; returns its record's path.
fn seed_fired_run(
    env: &Env,
    root: &Path,
    checkout: &Path,
    task: &str,
    created_at: Timestamp,
    work: Option<rimz::store::workflow_run::Work>,
) -> PathBuf {
    let fire = rimz::ids::FireId::new(&seed_task(env, &task_key(env, root, task)));
    let mut record = seeded_runs::record("review", checkout, seeded_runs::task_starter(task, fire));
    record.created_at = created_at;
    if let Some(work) = work {
        seeded_runs::open_agent_step(&mut record, created_at, work);
    }
    let state = env.state_path_for(root);
    seeded_runs::seed(&state, &record);
    state.workflow_run(&record.id).record
}

#[test]
fn capacity_waits_reach_list_and_show_as_text_and_json() {
    let env = Env::new();
    env.record(&env.project_root);
    config(
        &env,
        BTreeMap::from([(
            "owed".into(),
            TaskEntry {
                root: env.project_root.clone(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                when: Some(vec!["team.stage=Done".into()]),
                ..Default::default()
            },
        )]),
    );
    let since: Timestamp = "2026-06-01T15:02:00Z".parse().unwrap();
    let path = seed_task_run(
        &env,
        "owed",
        &env.project_root,
        Some(seeded_runs::room_hold(
            since,
            "claude: no capacity (your check)",
            Some(rimz::ids::HoldKind::Capacity),
        )),
    );
    let phrase = rimz::theme::fmt::held_start(since, None, jiff::Timestamp::now());
    let listed: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let task = &listed["rooms"][0]["tasks"][0];
    assert_eq!(
        task["capacity_wait"],
        json!({"since": since, "gives_up_at": null, "reason": "claude: no capacity (your check)", "hold": "capacity"})
    );
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "owed", "--json"])).unwrap();
    assert_eq!(shown["capacity_wait"], task["capacity_wait"]);
    let output = loop_ok(&env, &["loop", "show", "owed"]);
    assert!(output.contains(&phrase), "{output}");
    let output = loop_ok(&env, &["loop", "list"]);
    assert!(
        output
            .lines()
            .any(|line| line.starts_with("⊘ no room") && line.contains("owed"))
            && !output.contains("⊘ needs fix")
            && !output.contains("HELD")
            && !output.contains("NEEDS YOU"),
        "{output}"
    );
    let mut run: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    run["open"]["1"]["work"]["hold"]["kind"] = json!("disk");
    run["open"]["1"]["work"]["hold"]["reason"] = json!("free disk low at checkout");
    rimz::disk::atomic::write_temp_then_rename(&path, &run).unwrap();
    let needs_fix = loop_ok(&env, &["loop", "list"]);
    assert!(
        needs_fix
            .lines()
            .any(|line| line.starts_with("⊘ needs fix") && line.contains("owed"))
            && !needs_fix.contains("NEEDS YOU")
            && !needs_fix.contains("→ rimz doctor"),
        "{needs_fix}"
    );
    let needs_fix_show = loop_ok(&env, &["loop", "show", "owed"]);
    assert!(
        needs_fix_show.starts_with("owed · ⊘ needs fix\n")
            && needs_fix_show.contains("free disk low at checkout")
            && needs_fix_show.contains("→ rimz doctor"),
        "{needs_fix_show}"
    );
    let listed: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    assert_eq!(listed["rooms"][0]["tasks"][0]["attention"], "held");
}

#[test]
fn capacity_other_checkouts_stay_visible_while_one_checkout_runs() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    for name in ["capacity-running", "capacity-waiting"] {
        loop_ok(&env, &["worktree", "new", name]);
    }
    let owned = rimz::worktree::discover_owned(&env.project_root).unwrap();
    let running = owned[0].marker.worktree_path.canonicalize().unwrap();
    let waiting = owned[1].marker.worktree_path.canonicalize().unwrap();
    config(
        &env,
        BTreeMap::from([(
            "owed".into(),
            TaskEntry {
                root: env.project_root.clone(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                when: Some(vec!["team.stage=Done".into()]),
                repeat: true,
                each_worktree: true,
                ..Default::default()
            },
        )]),
    );
    let since: Timestamp = "2026-06-01T15:02:00Z".parse().unwrap();
    seed_task_run(&env, "owed", &running, None);
    seed_task_run(
        &env,
        "owed",
        &waiting,
        Some(seeded_runs::room_hold(since, "no capacity", None)),
    );
    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "owed", "--json"])).unwrap();
    let waits = shown["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| !row["capacity_wait"].is_null())
        .map(|row| row["checkout"].clone())
        .collect::<Vec<_>>();
    assert_eq!(waits, [json!(waiting)], "{shown:#}");
    let text = loop_ok(&env, &["loop", "show", "owed"]);
    assert!(
        text.contains("held ") && text.contains("no capacity"),
        "{text}"
    );
}

#[test]
fn expanded_wakes_nest_live_children_and_fall_back_without_agent_rows() {
    use crate::common::wait::{register_agent, register_calling_agent};
    use rimz::agents::LaunchParams;

    let env = Env::new();
    env.record(&env.project_root);
    register_calling_agent(&env);
    register_agent(
        &env,
        "child-session",
        "child-launch",
        "modern-notch",
        LaunchParams {
            profile: Some("gatekeeper".into()),
            parent_agent_id: Some("launch-session".into()),
            launch_depth: Some(1),
            ..Default::default()
        },
    );
    let wait = |session: &str, handle: &str| TaskEntry {
        root: env.project_root.clone(),
        fire_at: Some("2099-06-15T12:00:00Z".parse().unwrap()),
        wait: Some(TaskTarget {
            kind: AgentKind::new_unchecked("claude"),
            session: session.into(),
            handle: handle.into(),
        }),
        wait_meta: Some(
            serde_json::from_value(json!({"armed_at": Timestamp::now(), "delay": "5m"})).unwrap(),
        ),
        ..Default::default()
    };
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([
            ("child-wait".into(), wait("child-session", "@stale-child")),
            ("root-wait".into(), wait("provider-session", "@stale-root")),
            ("orphan-wait".into(), wait("missing", "@stored")),
        ])),
    );
    let output = crate::common::wait::agent_wait(&env)
        .args(["loop", "list", "--all"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("  @planner#root › @gatekeeper (@modern-notch)\n"),
        "{text}"
    );
    assert!(text.contains("  @planner#root (you)\n"), "{text}");
    assert!(text.contains("  @stored\n"), "{text}");
    assert!(!text.contains("@stale"), "{text}");
    assert!(text.contains("3 waits · all healthy"), "{text}");
}

#[test]
fn expanded_waits_tolerate_an_unreadable_room_store() {
    let env = Env::new();
    env.record(&env.project_root);
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "orphan-wait".into(),
            TaskEntry {
                root: env.project_root.clone(),
                fire_at: Some("2099-06-15T12:00:00Z".parse().unwrap()),
                wait: Some(TaskTarget {
                    kind: AgentKind::new_unchecked("claude"),
                    session: "missing".into(),
                    handle: "@stored".into(),
                }),
                wait_meta: Some(
                    serde_json::from_value(json!({"armed_at": Timestamp::now(), "delay": "5m"}))
                        .unwrap(),
                ),
                ..Default::default()
            },
        )])),
    );
    let paths = env.state_path_for(&env.project_root);
    std::fs::remove_file(&paths.workspace_record).unwrap();
    std::fs::create_dir(&paths.workspace_record).unwrap();
    let text = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        text.contains("  @stored\n") && text.contains("orphan-wait"),
        "{text}"
    );
    let json = loop_ok(&env, &["loop", "list", "--json"]);
    assert!(json.contains("orphan-wait"), "{json}");
}

#[test]
fn show_resolves_other_rooms_and_retired_names_but_mutations_stay_local() {
    let env = Env::new();
    let other = env.home_root.join("other-room");
    std::fs::create_dir(&other).unwrap();
    config(&env, BTreeMap::from([("remote".into(), task(&other))]));
    let outside = env.home_root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let output = env
        .rimz()
        .current_dir(&outside)
        .args(["loop", "show", "remote"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains(&format!("other commands need --root {}", other.display())),
        "{text}"
    );
    write_loop_run_records(
        &env,
        &[record("retired", &other, LoopRunResult::Completed, 1440)],
    );
    for flags in [vec![], vec!["--json"]] {
        let output = env
            .rimz()
            .args(["loop", "show", "retired"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!(
                "error: no loop task named `retired`; see `rimz loop list`\n  1 retained run, last 1d ago: `rimz --root {} loop logs retired`\n",
                other.display()
            )
        );
    }
}

fn assert_gone_task_refuses(kind: Option<TaskKind>) {
    let env = Env::new();
    let mut run = record("gone", &env.project_root, LoopRunResult::Completed, 1440);
    run.kind = kind;
    write_loop_run_records(&env, &[run]);
    for flags in [vec![], vec!["--json"]] {
        let output = env
            .rimz()
            .args(["loop", "show", "gone"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "error: no loop task named `gone`; see `rimz loop list`\n  1 retained run, last 1d ago: `rimz loop logs gone`\n"
        );
    }
}

#[test]
fn show_refuses_legacy_history_without_a_definition() {
    assert_gone_task_refuses(None);
}

#[test]
fn show_refuses_routine_history_without_a_definition() {
    assert_gone_task_refuses(Some(TaskKind::Routine));
}

#[test]
fn show_history_hints_use_known_rooms_and_prefer_the_caller() {
    let env = Env::new();
    let roots = [
        env.home_root.join("first-room"),
        env.home_root.join("second-room"),
    ];
    for root in &roots {
        std::fs::create_dir(root).unwrap();
    }
    config(
        &env,
        roots
            .iter()
            .enumerate()
            .map(|(index, root)| (format!("remote-{index}"), task(root)))
            .collect(),
    );
    let mut records = roots
        .iter()
        .map(|root| record("gone", root, LoopRunResult::Completed, 1440))
        .collect::<Vec<_>>();
    write_loop_run_records(&env, &records);
    let (stdout, stderr) = loop_fail(&env, &["loop", "show", "gone"]);
    assert!(stdout.is_empty(), "{stdout}");
    assert_eq!(
        stderr,
        format!(
            "error: no loop task named `gone`; see `rimz loop list`\n  1 retained run, last 1d ago: `rimz --root {} loop logs gone`\n  1 retained run, last 1d ago: `rimz --root {} loop logs gone`\n",
            roots[0].display(),
            roots[1].display()
        )
    );
    records.extend(std::iter::repeat_n(
        record("gone", &env.project_root, LoopRunResult::Completed, 1440),
        1001,
    ));
    records.push(record(
        "gone",
        &env.project_root,
        LoopRunResult::SignalSkipped,
        0,
    ));
    write_loop_run_records(&env, &records);
    let (stdout, stderr) = loop_fail(&env, &["loop", "show", "gone"]);
    assert!(stdout.is_empty(), "{stdout}");
    assert_eq!(
        stderr,
        "error: no loop task named `gone`; see `rimz loop list`\n  1,001 retained runs, last 1d ago: `rimz loop logs gone`\n"
    );
}

#[test]
fn show_ignores_unrelated_unknown_room_and_heard_only_history() {
    let env = Env::new();
    for records in [
        vec![],
        vec![record(
            "other",
            &env.project_root,
            LoopRunResult::Completed,
            1440,
        )],
        vec![record(
            "gone",
            &env.home_root.join("unknown-room"),
            LoopRunResult::Completed,
            1440,
        )],
        vec![record(
            "gone",
            &env.project_root,
            LoopRunResult::SignalSkipped,
            1440,
        )],
    ] {
        write_loop_run_records(&env, &records);
        for flags in [vec![], vec!["--json"]] {
            let output = env
                .rimz()
                .args(["loop", "show", "gone"])
                .args(flags)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stderr).unwrap(),
                "error: no loop task named `gone`; see `rimz loop list`\n"
            );
        }
    }
}

#[test]
fn show_reads_a_consumed_one_shots_live_workflow_run_after_its_runner_exits() {
    let env = Env::new();
    let home = seed_task_run(&env, "once", &env.project_root, None);
    let id = home
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy();
    let mut fire = record("once", &env.project_root, LoopRunResult::Launched, 1);
    fire.kind = Some(TaskKind::OneOff);
    // The launcher seals its fire's facts into the run; the consumed row's kind lives there.
    let mut run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&home).unwrap()).unwrap();
    run["starter"]["facts"] = serde_json::to_value(&fire).unwrap();
    std::fs::write(&home, run.to_string()).unwrap();
    // An older binary's own launch row names the run, and is not a second fire.
    fire.run_id = Some(id.clone().into_owned());
    write_loop_run_records(&env, &[fire]);
    let shown = loop_ok(&env, &["loop", "show", "once"]);
    assert!(
        shown.lines().next().is_some_and(|head| head
            .starts_with("once — one-shot fired · ▸ running ")
            && !head.contains("pid")),
        "{shown}"
    );
    assert!(
        shown.contains(id.as_ref()),
        "the fire names its run: {shown}"
    );
}

#[test]
fn show_names_retired_one_offs_and_limits_their_fires() {
    let env = Env::new();
    let other = env.home_root.join("other-room");
    std::fs::create_dir(&other).unwrap();
    config(&env, BTreeMap::from([("remote".into(), task(&other))]));
    for root in [&env.project_root, &other] {
        let mut older = record("once", root, LoopRunResult::Completed, 2880);
        older.kind = Some(TaskKind::OneOff);
        older.last_message = Some("older fire".into());
        let mut newer = record("once", root, LoopRunResult::StartFailed, 1440);
        newer.error = Some("newer fire".into());
        write_loop_run_records(&env, &[older, newer]);
        let room = if root == &env.project_root {
            String::new()
        } else {
            format!(
                "room ~/other-room · other commands need --root {}\n",
                root.display()
            )
        };
        let shown = loop_ok(&env, &["loop", "show", "once", "--runs", "1"]);
        assert!(
            shown.starts_with(&format!("{room}once — one-shot fired · finished\n\n")),
            "{shown}"
        );
        assert!(
            shown.contains("newer fire") && !shown.contains("older fire"),
            "{shown}"
        );
        let shown = loop_ok(&env, &["loop", "show", "once"]);
        assert!(
            shown.find("older fire").unwrap() < shown.find("newer fire").unwrap(),
            "{shown}"
        );
        let (stdout, stderr) = loop_fail(&env, &["loop", "show", "once", "--json"]);
        assert!(stdout.is_empty(), "{stdout}");
        let command = if root == &env.project_root {
            "rimz loop logs once".to_owned()
        } else {
            format!("rimz --root {} loop logs once", root.display())
        };
        assert_eq!(
            stderr,
            format!(
                "error: no loop task named `once`; see `rimz loop list`\n  2 retained runs, last 1d ago: `{command}`\n"
            )
        );
    }
}

#[test]
fn show_resolves_worktree_names_and_lists_ambiguous_tasks_and_wakeups() {
    let env = Env::new();
    let checkout = env.home_root.join("card-ux");
    let bound = TaskEntry {
        dir: Some(checkout.clone()),
        ..task(&env.project_root)
    };
    config(
        &env,
        BTreeMap::from([("card-ux-merged".into(), bound.clone())]),
    );
    let mut removed = record("card-ux", &env.project_root, LoopRunResult::Completed, 1);
    removed.kind = Some(TaskKind::Routine);
    write_loop_run_records(&env, &[removed]);
    let text = loop_ok(&env, &["loop", "show", "card-ux"]);
    assert!(
        text.starts_with("worktree card-ux → card-ux-merged\n"),
        "{text}"
    );
    loop_ok(&env, &["loop", "remove", "card-ux"]);
    let listed: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    assert!(
        listed["rooms"][0]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["name"] == "card-ux-merged"),
        "mutations must not accept worktree aliases"
    );
    config(
        &env,
        BTreeMap::from([
            ("card-ux-merged".into(), bound.clone()),
            ("review".into(), bound.clone()),
        ]),
    );
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "wake".into(),
            TaskEntry {
                args: Vec::new(),
                timeout: None,
                wait: Some(TaskTarget {
                    kind: AgentKind::new_unchecked("claude"),
                    session: "session".into(),
                    handle: "@coder#card-ux".into(),
                }),
                ..bound
            },
        )])),
    );
    let output = env
        .rimz()
        .args(["loop", "show", "card-ux"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    for fragment in [
        "rimz loop show card-ux-merged",
        "rimz loop show review",
        "+ 1 wake-ups",
        "cron `0 * * * *`",
    ] {
        assert!(text.contains(fragment), "missing {fragment}: {text}");
    }
    let output = env
        .rimz()
        .args(["loop", "show", "card-ux", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("rimz loop show review"),
        "{output:?}"
    );
}

#[test]
fn worktree_ambiguity_commands_select_the_matching_room() {
    let env = Env::new();
    let other = env.home_root.join("other-room");
    std::fs::create_dir(&other).unwrap();
    let mut tasks = BTreeMap::new();
    for (name, root) in [("local", &env.project_root), ("remote", &other)] {
        let dir = root.join("lane");
        std::fs::create_dir(&dir).unwrap();
        tasks.insert(
            name.into(),
            TaskEntry {
                dir: Some(dir),
                ..task(root)
            },
        );
    }
    config(&env, tasks);
    let output = env.rimz().args(["loop", "show", "lane"]).output().unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("rimz loop show local"), "{text}");
    assert!(
        text.contains(&format!("rimz --root {} loop show remote", other.display())),
        "{text}"
    );
}

#[test]
fn show_resolves_team_owners_and_disambiguates_exact_names_by_room() {
    let env = Env::new();
    let wake = TaskEntry {
        team: Some("forge#lane".parse().unwrap()),
        wait: Some(TaskTarget {
            kind: AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@coder#lane".into(),
        }),
        args: Vec::new(),
        timeout: None,
        ..task(&env.project_root)
    };
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "generated-subscription".into(),
            wake.clone(),
        )])),
    );
    let history = ["forge", "forge#lane"].map(|name| {
        let mut run = record(name, &env.project_root, LoopRunResult::Completed, 1440);
        run.kind = Some(TaskKind::Routine);
        run
    });
    write_loop_run_records(&env, &history);
    for owner in ["forge", "forge#lane"] {
        let text = loop_ok(&env, &["loop", "show", owner]);
        assert!(text.contains("SUBSCRIPTIONS"), "{text}");
        assert!(text.contains("generated-subscription"), "{text}");
    }
    loop_ok(&env, &["loop", "remove", "generated-subscription"]);
    for name in ["first-room", "second-room"] {
        let root = env.home_root.join(name);
        std::fs::create_dir(&root).unwrap();
        let path = env
            .state_path_for(&root)
            .root
            .join("records/loop-instances.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            serde_json::to_vec(&Tasks(BTreeMap::from([(
                "same".into(),
                TaskEntry {
                    root,
                    ..wake.clone()
                },
            )])))
            .unwrap(),
        )
        .unwrap();
    }
    let output = env.rimz().args(["loop", "show", "same"]).output().unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    for room in ["first-room", "second-room"] {
        assert!(
            text.contains(&format!(
                "rimz --root {} loop show same",
                env.home_root.join(room).display()
            )),
            "{text}"
        );
    }
    let output = env
        .rimz()
        .args(["loop", "show", "same", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("loop show same"),
        "{output:?}"
    );
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([("same".into(), task(&env.project_root))])),
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "same", "--json"])).unwrap();
    assert_eq!(
        value["entry"]["root"],
        env.project_root.to_string_lossy().as_ref()
    );
}

#[test]
fn lifecycle_sections_and_retired_one_offs_are_explicit() {
    let env = Env::new();
    let clock = task(&env.project_root);
    let one_off = TaskEntry {
        cron: None,
        fire_at: Some("2099-06-15T12:00:00Z".parse().unwrap()),
        ..clock.clone()
    };
    let resident = TaskEntry {
        cron: None,
        when: Some(vec!["pr=merged".into()]),
        ..clock.clone()
    };
    config(
        &env,
        BTreeMap::from([
            ("clock".into(), clock.clone()),
            ("once".into(), one_off),
            ("resident".into(), resident.clone()),
            (
                "fleet".into(),
                TaskEntry {
                    repeat: true,
                    each_worktree: true,
                    ..resident
                },
            ),
        ]),
    );
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([
            (
                "wake".into(),
                TaskEntry {
                    wait: Some(TaskTarget {
                        kind: AgentKind::new_unchecked("claude"),
                        session: "session".into(),
                        handle: "@coder".into(),
                    }),
                    args: Vec::new(),
                    timeout: None,
                    ..clock.clone()
                },
            ),
            (
                "owned".into(),
                TaskEntry {
                    team: Some("forge#lane".parse().unwrap()),
                    wait: Some(TaskTarget {
                        kind: AgentKind::new_unchecked("claude"),
                        session: "session".into(),
                        handle: "@coder".into(),
                    }),
                    args: Vec::new(),
                    timeout: None,
                    ..clock
                },
            ),
        ])),
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    for (name, kind, section) in [
        ("clock", "routine", "routine"),
        ("fleet", "routine", "routine"),
        ("once", "one_off", "waiting"),
        ("resident", "one_off", "waiting"),
        ("wake", "wake_up", "wake_ups"),
        ("owned", "wake_up", "wake_ups"),
    ] {
        let row = value["rooms"][0]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        assert_eq!(row["kind"], kind, "{row}");
        assert_eq!(row["section"], section, "{row}");
    }
    let mut history = (0..7)
        .map(|index| {
            let mut run = record(
                &format!("retired-{index}"),
                &env.project_root,
                LoopRunResult::Completed,
                index + 1,
            );
            run.kind = Some(TaskKind::OneOff);
            run
        })
        .collect::<Vec<_>>();
    let mut routine = record(
        "removed-routine",
        &env.project_root,
        LoopRunResult::Completed,
        1,
    );
    routine.kind = Some(TaskKind::Routine);
    history.push(routine);
    let mut old = record("legacy", &env.project_root, LoopRunResult::Completed, 1);
    old.kind = None;
    history.push(old);
    history.push(record(
        "retired-0",
        &env.project_root,
        LoopRunResult::Completed,
        0,
    ));
    let mut changed = record(
        "formerly-once",
        &env.project_root,
        LoopRunResult::Completed,
        2,
    );
    changed.kind = Some(TaskKind::OneOff);
    history.push(changed.clone());
    changed.at = Timestamp::now();
    changed.kind = Some(TaskKind::Routine);
    history.push(changed);
    write_loop_run_records(&env, &history);
    let text = loop_ok(&env, &["loop", "list"]);
    for expected in [
        "STATUS", "clock", "fleet", "once", "resident", "ONE-OFFS", "WAKE-UPS",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(
        text.contains("ONE-OFFS  7 fired in the last") && text.contains("rimz loop list --all"),
        "{text}"
    );
    assert!(text.contains("2 subscriptions · all healthy"), "{text}");
    assert!(
        !text.contains("retired-0")
            && !text.contains("retired-6")
            && !text.contains("removed-routine")
            && !text.contains("legacy")
            && !text.contains("formerly-once"),
        "{text}"
    );
    let all = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        all.find("retired-0").unwrap() < all.find("retired-1").unwrap(),
        "{all}"
    );
    assert!(
        all.contains("retired-6") && all.contains("team forge#lane") && all.contains("wake"),
        "{all}"
    );
    for index in 0..7 {
        let name = format!("retired-{index}");
        let shown = loop_ok(&env, &["loop", "show", &name]);
        assert!(
            shown.starts_with(&format!("{name} — one-shot fired · finished\n")),
            "{shown}"
        );
    }
    for name in ["removed-routine", "legacy", "formerly-once"] {
        let (stdout, stderr) = loop_fail(&env, &["loop", "show", name]);
        assert!(stdout.is_empty(), "{stdout}");
        let count = history.iter().filter(|run| run.task == name).count();
        assert_eq!(stderr, retained_runs_refusal(&stderr, name, count));
    }
    let outside = tempfile::tempdir().unwrap();
    let output = env
        .rimz()
        .current_dir(outside.path())
        .args(["loop", "list"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outside_text = String::from_utf8(output.stdout).unwrap();
    assert!(
        outside_text.contains("WAKE-UPS")
            && !outside_text.contains("retired-6")
            && !outside_text.contains("team forge#lane ·"),
        "{outside_text}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    assert_eq!(
        value["rooms"][0]["retired"].as_array().unwrap().len(),
        7,
        "{value}"
    );
}

/// `loop list` read in UTC, so a one-shot's local time is the fixture's.
fn list_in_utc(env: &Env) -> String {
    let output = env
        .rimz()
        .args(["loop", "list"])
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn disabled_one_off_displays_its_state() {
    let env = Env::new();
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "disabled".into(),
            TaskEntry {
                cron: None,
                fire_at: Some("2099-06-15T12:00:00Z".parse().unwrap()),
                ..task(&env.project_root)
            },
        )])),
    );
    loop_ok(&env, &["loop", "disable", "disabled"]);
    let text = list_in_utc(&env);
    assert!(
        text.lines().any(|line| {
            line.starts_with("○ off")
                && line.contains("disabled")
                && line.contains("once at 2099-06-15 12:00")
        }),
        "{text}"
    );
}

#[test]
fn plain_one_off_ignores_a_former_resident_launch() {
    let env = Env::new();
    let entry = TaskEntry {
        cron: None,
        fire_at: Some("2099-06-15T12:00:00Z".parse().unwrap()),
        ..task(&env.project_root)
    };
    write_loop_instances(&env, Tasks(BTreeMap::from([("reused".into(), entry)])));
    let paths = env.state_path_for(&env.project_root);
    let ledger = paths.root.join("records/loop-launches.json");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    std::fs::write(ledger, serde_json::to_vec(&json!({"reused": {env.project_root.to_str().unwrap(): {"at": Timestamp::now(), "leader": "@old"}}})).unwrap()).unwrap();
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    assert_eq!(
        value["rooms"][0]["tasks"][0]["section"], "waiting",
        "{value}"
    );
    let text = list_in_utc(&env);
    assert!(text.contains("once at 2099-06-15 12:00"), "{text}");
    assert!(!text.contains("launched"), "{text}");
}

#[test]
fn condition_counts_and_unhealthy_wake_ups_are_visible() {
    let env = Env::new();
    config(
        &env,
        BTreeMap::from([
            (
                "and".into(),
                TaskEntry {
                    cron: None,
                    when: Some(vec!["pr=merged && ci=passed && pr.queue=queued".into()]),
                    ..task(&env.project_root)
                },
            ),
            (
                "or".into(),
                TaskEntry {
                    cron: None,
                    when: Some(vec!["pr=merged || ci=passed".into()]),
                    ..task(&env.project_root)
                },
            ),
        ]),
    );
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "wake".into(),
            TaskEntry {
                wait: Some(TaskTarget {
                    kind: AgentKind::new_unchecked("claude"),
                    session: "session".into(),
                    handle: "@coder".into(),
                }),
                args: Vec::new(),
                timeout: None,
                ..task(&env.project_root)
            },
        )])),
    );
    write_loop_run_records(
        &env,
        &[record("wake", &env.project_root, LoopRunResult::Failed, 1)],
    );
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(!text.contains("of 3 met"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.starts_with("✗ failing") && line.contains("wake")),
        "{text}"
    );
    assert!(text.contains("1 subscription · 1 need you"), "{text}");
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let rows = value["rooms"][0]["tasks"].as_array().unwrap();
    assert!(
        rows.iter()
            .find(|row| row["name"] == "and")
            .unwrap()
            .get("condition")
            .is_none()
    );
    assert!(
        rows.iter()
            .find(|row| row["name"] == "or")
            .unwrap()
            .get("condition")
            .is_none()
    );
}

#[test]
fn acting_history_and_heard_are_not_skips() {
    let env = Env::new();
    config(
        &env,
        ["acted", "heard"]
            .map(|name| (name.into(), task(&env.project_root)))
            .into(),
    );
    let mut acted = record("acted", &env.project_root, LoopRunResult::Completed, 10);
    acted.check = Some(
        serde_json::from_value(json!({
            "code": 0, "timed_out": false, "output": "1\n2\n3\n4\n5\n6\n7\n"
        }))
        .unwrap(),
    );
    write_loop_run_records(
        &env,
        &[
            acted,
            record("acted", &env.project_root, LoopRunResult::SignalSkipped, 7),
            record("acted", &env.project_root, LoopRunResult::SignalSkipped, 6),
            record("acted", &env.project_root, LoopRunResult::SignalSkipped, 5),
            record("heard", &env.project_root, LoopRunResult::SignalSkipped, 3),
            record(
                "retired",
                &env.project_root,
                LoopRunResult::SignalSkipped,
                2,
            ),
        ],
    );
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(
        text.lines()
            .any(|line| line.contains("acted") && line.contains("10m ago")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.contains("heard") && !line.contains("3m ago"))
            && !text.contains("skipped"),
        "{text}"
    );
    let show = loop_ok(&env, &["loop", "show", "acted"]);
    assert!(
        show.contains("last 10m ago") && show.contains("last output: 7"),
        "{show}"
    );
    assert!(
        show.contains("heard 3 other ci.* signals since, latest ci.passed 5m ago"),
        "{show}"
    );
    assert!(
        show.contains("HISTORY (newest first)") && show.contains("✓ ok"),
        "{show}"
    );
    assert!(show.contains("full output: rimz loop logs acted"), "{show}");
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "acted", "--json"])).unwrap();
    assert_eq!(value["runs"].as_array().unwrap().len(), 1);
    assert_eq!(value["heard"]["count"], 3);
    assert_eq!(value["heard"]["latest"], "ci.passed");
    assert_eq!(value["heard"]["since"], value["runs"][0]["at"]);
    let logs = loop_ok(&env, &["loop", "logs", "acted"]);
    assert!(!logs.contains("ci.passed"), "{logs}");
    let logs = loop_ok(&env, &["loop", "logs", "acted", "--heard", "-n", "2"]);
    assert_eq!(logs.matches("○ heard").count(), 2, "{logs}");
    let logs = loop_ok(&env, &["loop", "logs", "retired"]);
    assert!(
        logs.contains("rimz loop logs retired --heard") && !logs.contains("loop fire"),
        "{logs}"
    );
    let show = loop_ok(&env, &["loop", "show", "heard"]);
    assert!(
        show.contains("heard 1 other ci.* signal, latest ci.passed 3m ago"),
        "{show}"
    );
}

#[test]
fn show_reused_wait_names_ignore_history_before_arming() {
    let env = Env::new();
    let armed_at = Timestamp::now() - SignedDuration::from_mins(12);
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "wait-reused".into(),
            TaskEntry {
                root: env.project_root.clone(),
                wait: Some(TaskTarget {
                    kind: AgentKind::new_unchecked("claude"),
                    session: "current".into(),
                    handle: "@coder".into(),
                }),
                watch: Some(rimz::config::WatchSpec::Command("true".into())),
                wait_meta: Some(serde_json::from_value(json!({"armed_at": armed_at})).unwrap()),
                ..TaskEntry::default()
            },
        )])),
    );
    write_loop_run_records(
        &env,
        &[
            record(
                "wait-reused",
                &env.project_root,
                LoopRunResult::Delivered,
                30,
            ),
            record(
                "wait-reused",
                &env.project_root,
                LoopRunResult::SignalSkipped,
                20,
            ),
        ],
    );
    let text = loop_ok(&env, &["loop", "show", "wait-reused"]);
    assert!(
        text.contains("wakes @coder; not fired yet")
            && !text.contains("loop fire")
            && !text.contains("LAST RUN"),
        "{text}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "wait-reused", "--json"])).unwrap();
    assert!(value["runs"].as_array().unwrap().is_empty(), "{value}");
    let logs = loop_ok(&env, &["loop", "logs", "wait-reused", "--heard"]);
    assert!(
        logs.contains("wakes @coder; not fired yet") && !logs.contains("loop fire"),
        "{logs}"
    );
    let mut current = record(
        "wait-reused",
        &env.project_root,
        LoopRunResult::Delivered,
        0,
    );
    current.at = armed_at;
    write_loop_run_records(&env, &[current]);
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "wait-reused", "--json"])).unwrap();
    assert_eq!(value["runs"].as_array().unwrap().len(), 1);
    assert_eq!(value["runs"][0]["result"], "delivered");
}

#[test]
fn gone_checkout_recovers_without_mutating_definition() {
    let env = Env::new();
    let checkout = env.home_root.join("returning");
    let mut entry = task(&env.project_root);
    entry.dir = Some(checkout.clone());
    config(&env, BTreeMap::from([("bound".into(), entry)]));
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    let before = std::fs::read(loop_config_path(&env)).unwrap();
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(
        text.lines().any(|line| {
            line.starts_with("✗ checkout gone")
                && line.contains("bound")
                && line.contains("in returning")
        }),
        "{text}"
    );
    assert!(!text.contains("→ rimz loop remove"), "{text}");
    std::fs::create_dir(&checkout).unwrap();
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(
        text.lines()
            .any(|line| line.starts_with("✓ ok") && line.contains("bound"))
            && !text.contains("checkout gone"),
        "{text}"
    );
    assert_eq!(std::fs::read(loop_config_path(&env)).unwrap(), before);
}

#[test]
fn checkout_path_forms_share_resolved_group_and_json_dir() {
    let env = Env::new();
    let checkout = env.project_root.join("feature");
    std::fs::create_dir(&checkout).unwrap();
    let home_relative = PathBuf::from("~").join(checkout.strip_prefix(&env.home_root).unwrap());
    let entries = [home_relative, PathBuf::from("feature"), checkout.clone()]
        .into_iter()
        .enumerate()
        .map(|(index, dir)| {
            (
                format!("bound-{index}"),
                TaskEntry {
                    dir: Some(dir),
                    ..task(&env.project_root)
                },
            )
        })
        .collect();
    config(&env, entries);
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(!text.contains("NEEDS YOU"), "{text}");
    assert_eq!(text.matches("feature").count(), 3, "{text}");
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    for row in value["rooms"][0]["tasks"].as_array().unwrap() {
        assert_eq!(row["dir"], checkout.to_str().unwrap(), "{row}");
        assert_eq!(row["section"], "routine", "{row}");
    }
}

#[test]
fn default_scope_only_names_other_rooms_attention() {
    let env = Env::new();
    let other = env.home_root.join("elsewhere");
    std::fs::create_dir(&other).unwrap();
    config(
        &env,
        BTreeMap::from([
            ("local".into(), task(&env.project_root)),
            ("remote-healthy".into(), task(&other)),
            ("remote-disabled".into(), task(&other)),
        ]),
    );
    let mut arming = read_loop_arming(&env);
    arming.insert(
        machine_task_key("remote-disabled"),
        Arming {
            enabled: false,
            strikes: Some(3),
            at: None,
            pause_until: None,
        },
    );
    write_loop_arming(&env, &arming);
    let closed_other = loop_ok(&env, &["loop", "list"]);
    assert!(
        closed_other.lines().any(|line| {
            line.starts_with("✗ elsewhere: remote-disabled disabled")
                && line.contains("rimz loop list --all")
        }),
        "{closed_other}"
    );
    assert!(!closed_other.contains("remote-healthy"), "{closed_other}");
    let other_runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&other), &env.runtime_root);
    crate::common::room::seed_sidebar_heartbeat(
        &other_runtime,
        MuxName::Tmux,
        "rimz-other",
        "sidebar",
    );
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(!text.contains("remote-healthy"), "{text}");
    assert!(
        text.lines().any(|line| {
            line.starts_with("✗ elsewhere: remote-disabled disabled")
                && line.contains("rimz loop list --all")
        }),
        "{text}"
    );
    let all = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        all.contains("remote-healthy") && !all.contains("elsewhere:"),
        "{all}"
    );
}

#[test]
fn other_room_hints_act_on_that_room() {
    let env = Env::new();
    let other = env.home_root.join("other ' room");
    std::fs::create_dir(&other).unwrap();
    env.record(&other);
    config(&env, BTreeMap::from([("discover".into(), task(&other))]));
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([(
            "missing".into(),
            task(&env.project_root),
        )])),
    );
    write_project_config(
        &env,
        "[tasks.local]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
    );
    write_project_config_at(
        &other,
        "[tasks.blocked]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
    );
    let instances = env
        .state_path_for(&other)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(instances.parent().unwrap()).unwrap();
    std::fs::write(
        &instances,
        serde_json::to_vec(&Tasks(BTreeMap::from([
            (
                "missing".into(),
                TaskEntry {
                    dir: Some(other.join("gone")),
                    ..task(&other)
                },
            ),
            (
                "failed".into(),
                TaskEntry {
                    cron: Some(cron_away_from_now()),
                    ..task(&other)
                },
            ),
        ])))
        .unwrap(),
    )
    .unwrap();
    write_loop_run_records(&env, &[record("failed", &other, LoopRunResult::Failed, 2)]);
    let other_runtime =
        rimz::RuntimePaths::for_state_under(&env.state_path_for(&other), &env.runtime_root);
    crate::common::room::seed_sidebar_heartbeat(
        &other_runtime,
        MuxName::Tmux,
        "rimz-other",
        "sidebar",
    );
    let text = loop_ok(&env, &["loop", "list", "--all"]);
    let remote_text = text.split("other ' room · ").nth(1).unwrap();
    assert!(!remote_text.contains("→ "), "{text}");
    for (status, name) in [
        ("⊘ needs trust", "blocked"),
        ("✗ checkout gone", "missing"),
        ("✗ failing", "failed"),
    ] {
        assert!(
            remote_text
                .lines()
                .any(|line| line.starts_with(status) && line.contains(name)),
            "{name}: {remote_text}"
        );
    }
    let other_root = other.to_str().unwrap();
    let rimz_bin = env.rimz().get_program().to_owned();
    let quoted_bin = shlex::try_quote(rimz_bin.to_str().unwrap()).unwrap();
    let extract_cmd = |show: &str, marker: &str| {
        let raw = show
            .lines()
            .find_map(|line| line.split_once(marker).map(|(_, cmd)| cmd.trim()))
            .unwrap_or_else(|| panic!("missing `{marker}` in:\n{show}"));
        let argv = shlex::split(raw).unwrap_or_else(|| panic!("invalid shell quoting: {raw}"));
        assert_eq!(argv.first().map(String::as_str), Some("rimz"), "{raw}");
        assert!(
            argv.windows(2).any(|pair| {
                pair[0] == "--root" && (pair[1] == other_root || pair[1] == "~/other ' room")
            }),
            "expected quoted `--root` for `{other_root}` in `{raw}` -> {argv:?}"
        );
        format!("{quoted_bin}{}", raw.strip_prefix("rimz").unwrap())
    };
    let blocked_show = loop_ok(&env, &["loop", "show", "blocked"]);
    let grant_cmd = extract_cmd(&blocked_show, "then: ");
    let failed_show = loop_ok(&env, &["loop", "show", "failed"]);
    let logs_cmd = extract_cmd(&failed_show, "→ ");
    let missing_show = loop_ok(&env, &["--root", other_root, "loop", "show", "missing"]);
    let remove_cmd = extract_cmd(&missing_show, "remove it: ");
    for cmd in [grant_cmd, logs_cmd, remove_cmd] {
        let output = env
            .rimz_at(Path::new("/bin/sh"))
            .args(["-c", &cmd])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{cmd}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let remote: serde_json::Value = serde_json::from_str(&loop_ok(
        &env,
        &["--root", other_root, "loop", "list", "--json"],
    ))
    .unwrap();
    assert!(
        remote["rooms"][0]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "blocked" && row.get("attention").is_none()),
        "{remote}"
    );
    let local = loop_ok(&env, &["loop", "list"]);
    assert!(
        local
            .lines()
            .any(|line| line.starts_with("⊘ needs trust") && line.contains("local"))
            && local.contains("missing"),
        "{local}"
    );
    let remaining: Tasks = serde_json::from_slice(&std::fs::read(instances).unwrap()).unwrap();
    assert!(!remaining.0.contains_key("missing"));
}

#[test]
fn all_json_loads_instances_and_history_per_room() {
    let env = Env::new();
    let other = env.home_root.join("other");
    std::fs::create_dir(&other).unwrap();
    config(
        &env,
        BTreeMap::from([("same".into(), task(&env.project_root))]),
    );
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([("same".into(), task(&env.project_root))])),
    );
    let other_paths = env.state_path_for(&other);
    let path = other_paths.root.join("records/loop-instances.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        serde_json::to_vec(&Tasks(BTreeMap::from([("same".into(), task(&other))]))).unwrap(),
    )
    .unwrap();
    write_loop_run_records(
        &env,
        &[
            record("same", &env.project_root, LoopRunResult::Completed, 10),
            record("same", &other, LoopRunResult::Failed, 2),
        ],
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--all", "--json"])).unwrap();
    assert_eq!(value["rooms"].as_array().unwrap().len(), 2, "{value}");
    assert_eq!(value["rooms"][0]["tasks"][0]["last"]["result"], "completed");
    assert_eq!(value["rooms"][1]["tasks"][0]["last"]["result"], "failed");
    assert!(value["rooms"][0]["tasks"][0].get("heard").is_none());
    let local: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    assert_eq!(local["rooms"].as_array().unwrap().len(), 1);
}

#[test]
fn show_uses_the_selected_tasks_room_history() {
    let env = Env::new();
    let other = env.home_root.join("other");
    std::fs::create_dir(&other).unwrap();
    let remote = TaskEntry {
        cron: Some(cron_away_from_now()),
        ..task(&other)
    };
    config(&env, BTreeMap::from([("remote".into(), remote)]));
    write_loop_run_records(
        &env,
        &[
            record("remote", &env.project_root, LoopRunResult::Failed, 1),
            record("remote", &other, LoopRunResult::Completed, 2),
        ],
    );
    let text = loop_ok(&env, &["loop", "show", "remote"]);
    assert!(
        text.contains("✓ ok") && !text.contains("failing") && !text.contains("✗"),
        "{text}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "remote", "--json"])).unwrap();
    assert_eq!(value["runs"].as_array().unwrap().len(), 1, "{value}");
    assert_eq!(value["runs"][0]["root"], other.to_str().unwrap());
    assert_eq!(value["runs"][0]["result"], "completed");
}

#[test]
fn subscriptions_collapse_but_json_keeps_real_names() {
    let env = Env::new();
    let checkout = env.home_root.join("feature");
    std::fs::create_dir(&checkout).unwrap();
    let entries = ["ci.failed", "pr.conflicted", "pr.dequeued", "pr.merged"]
        .into_iter()
        .enumerate()
        .map(|(index, signal)| {
            (
                format!("generated-{index}"),
                TaskEntry {
                    root: env.project_root.clone(),
                    dir: Some(checkout.clone()),
                    loop_task: Some("sweep".into()),
                    wait: Some(TaskTarget {
                        kind: AgentKind::new_unchecked("claude"),
                        session: "session".into(),
                        handle: "@coder#feature".into(),
                    }),
                    signal: Some(signal.into()),
                    team: Some("forge#root".parse().unwrap()),
                    matches: Some(BTreeMap::from([(
                        "path".into(),
                        checkout.to_string_lossy().into_owned(),
                    )])),
                    ..TaskEntry::default()
                },
            )
        })
        .collect();
    write_loop_instances(&env, Tasks(entries));
    write_loop_run_records(
        &env,
        &[
            record(
                "generated-0",
                &env.project_root,
                LoopRunResult::Delivered,
                10,
            ),
            record(
                "generated-1",
                &env.project_root,
                LoopRunResult::Delivered,
                5,
            ),
            record(
                "generated-2",
                &env.project_root,
                LoopRunResult::SignalSkipped,
                1,
            ),
        ],
    );
    let folded = loop_ok(&env, &["loop", "list"]);
    assert!(folded.contains("4 subscriptions · all healthy"), "{folded}");
    assert!(
        !folded.contains("generated-") && !folded.contains("sweep"),
        "{folded}"
    );
    let text = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        text.contains("ci.failed pr.{conflicted,dequeued,merged}"),
        "{text}"
    );
    assert_eq!(text.matches("team forge#root ·").count(), 1, "{text}");
    assert!(text.contains("in 1 worktree\n"), "{text}");
    assert!(!text.contains("rimz loop list --all"), "{text}");
    assert!(
        text.contains("4 subscriptions")
            && !text.contains("generated-")
            && !text.contains("[path=")
            && !text.contains(checkout.to_str().unwrap()),
        "{text}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    assert_eq!(value["rooms"][0]["tasks"].as_array().unwrap().len(), 4);
    assert_eq!(value["rooms"][0]["tasks"][0]["name"], "generated-0");
}

#[test]
fn wake_ups_group_each_owner_once_across_states_and_suffixes() {
    let env = Env::new();
    let checkout = env.home_root.join("feature");
    std::fs::create_dir(&checkout).unwrap();
    let entries = ["off", "live", "paused", "labelled"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            (
                name.into(),
                TaskEntry {
                    root: env.project_root.clone(),
                    dir: Some(checkout.clone()),
                    loop_task: Some("sweep".into()),
                    wait: Some(TaskTarget {
                        kind: AgentKind::new_unchecked("claude"),
                        session: "current".into(),
                        handle: "@coder#feature".into(),
                    }),
                    signal: Some(format!("ci.signal{index}")),
                    team: Some("forge#root".parse().unwrap()),
                    label: (name == "labelled").then(|| "gate docs".into()),
                    ..TaskEntry::default()
                },
            )
        })
        .collect();
    write_loop_instances(&env, Tasks(entries));
    let now = Timestamp::now();
    write_loop_arming(
        &env,
        &BTreeMap::from([
            (
                project_task_key(&env.project_root, "off"),
                Arming {
                    enabled: false,
                    at: Some(now),
                    pause_until: None,
                    strikes: None,
                },
            ),
            (
                project_task_key(&env.project_root, "paused"),
                Arming {
                    enabled: true,
                    at: Some(now),
                    pause_until: Some(now + SignedDuration::from_mins(20)),
                    strikes: None,
                },
            ),
        ]),
    );
    let text = loop_ok(&env, &["loop", "list", "--all"]);
    assert_eq!(text.matches("team forge#root ·").count(), 1, "{text}");
    assert!(
        text.contains("ci.{signal0,signal1,signal2,signal3}"),
        "{text}"
    );
}

#[test]
fn empty_room_read_leaves_state_absent() {
    let env = Env::new();
    let other = env.home_root.join("other");
    std::fs::create_dir(&other).unwrap();
    config(&env, BTreeMap::from([("remote".into(), task(&other))]));
    let paths = env.state_path_for(&env.project_root);
    assert!(!paths.root.exists());
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(text.contains("STATUS") && text.contains("remote"), "{text}");
    let scoped = loop_ok(
        &env,
        &["--root", env.project_root.to_str().unwrap(), "loop", "list"],
    );
    assert!(scoped.contains("no loop tasks in"), "{scoped}");
    assert!(!paths.root.exists());
}

#[test]
fn inactive_tasks_do_not_request_attention_for_old_failures() {
    let env = Env::new();
    config(
        &env,
        BTreeMap::from([("off".into(), task(&env.project_root))]),
    );
    write_loop_arming(
        &env,
        &BTreeMap::from([(
            machine_task_key("off"),
            Arming {
                enabled: false,
                at: None,
                pause_until: None,
                strikes: None,
            },
        )]),
    );
    write_project_config(
        &env,
        "[tasks.not-enabled]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
    );
    loop_ok(&env, &["trust", "grant"]);
    write_loop_run_records(
        &env,
        &[
            record("off", &env.project_root, LoopRunResult::Failed, 2),
            record("not-enabled", &env.project_root, LoopRunResult::Failed, 2),
        ],
    );
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(!text.contains("✗ failing"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.starts_with("○ off") && line.contains("off"))
            && text
                .lines()
                .any(|line| line.starts_with("○ off") && line.contains("not-enabled")),
        "{text}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    for row in value["rooms"][0]["tasks"].as_array().unwrap() {
        assert!(row.get("attention").is_none(), "{row}");
        assert_eq!(row["section"], "routine");
    }
}

#[test]
fn remote_malformed_instances_warn_and_skip_only_remote_room() {
    let env = Env::new();
    let other = env.home_root.join("broken");
    std::fs::create_dir(&other).unwrap();
    config(
        &env,
        BTreeMap::from([
            ("local".into(), task(&env.project_root)),
            ("remote".into(), task(&other)),
        ]),
    );
    let path = env
        .state_path_for(&other)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "not json").unwrap();
    let output = env.rimz().args(["loop", "list", "--all"]).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{error}");
    assert!(text.contains("local") && !text.contains("remote"), "{text}");
    assert!(
        error.contains(other.to_str().unwrap()) && error.contains("loop-instances.json"),
        "{error}"
    );
}

#[test]
fn malformed_task_record_warns_without_hiding_local_or_remote_tasks() {
    for remote in [false, true] {
        let env = Env::new();
        let other = env.home_root.join("other-room");
        std::fs::create_dir(&other).unwrap();
        let root = if remote { &other } else { &env.project_root };
        let entry = TaskEntry {
            root: root.clone(),
            when: Some(vec!["pr=open".into()]),
            repeat: true,
            each_worktree: true,
            once_per_checkout: Some(true),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            ..TaskEntry::default()
        };
        config(
            &env,
            BTreeMap::from([("review".into(), entry), ("ordinary".into(), task(root))]),
        );
        let path = task_records_path(&env);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not json").unwrap();
        for flags in [vec!["--all"], vec!["--all", "--json"]] {
            let output = env
                .rimz()
                .args(["loop", "list"])
                .args(flags)
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "remote={remote}: {error}");
            assert!(
                text.contains("review") && text.contains("ordinary"),
                "{text}"
            );
            assert!(
                error.contains("warning:")
                    && error.contains("loop task record")
                    && error.contains(path.to_str().unwrap())
                    && error.contains("do not fire"),
                "{error}"
            );
        }
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"not json",
            "never rewritten as empty"
        );
    }
}

#[test]
fn each_worktree_uses_acting_history_and_launch_count() {
    let env = Env::new();
    let mut entry = task(&env.project_root);
    entry.cron = None;
    entry.once_per_checkout = Some(true);
    entry.each_worktree = true;
    entry.when = Some(vec!["pr=merged".into()]);
    entry.hold = Some("3m".into());
    entry.repeat = true;
    config(&env, BTreeMap::from([("sweep".into(), entry)]));
    let mut launched = record("sweep", &env.project_root, LoopRunResult::Launched, 30);
    launched.checkout = Some(env.home_root.join("one"));
    write_loop_run_records(&env, &[launched]);
    let task = seed_task(&env, &machine_task_key("sweep"));
    edit_task_records(&env, |tasks| {
        tasks[task.as_str()]["marks"] = ["one", "two"]
            .map(|checkout| {
                (
                    env.home_root.join(checkout).to_str().unwrap().to_owned(),
                    json!({
                        "fire": rimz::ids::FireId::new(&task), "at": Timestamp::now(),
                        "once": true, "scope": "worktree",
                    }),
                )
            })
            .into_iter()
            .collect();
    });
    let text = loop_ok(&env, &["loop", "list"]);
    assert!(
        text.lines().any(|line| {
            line.contains("sweep")
                && line.contains("30m ago")
                && line.contains("each worktree: pr=merged, for 3m")
        }),
        "{text}"
    );
}

#[test]
fn lost_watch_needs_attention_and_keeps_caller_markers() {
    let env = Env::new();
    assert!(init_git_repo(&env.project_root));
    env.record(&env.project_root);
    let checkout = env.home_root.join("feature");
    assert!(git_ok(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            checkout.to_str().unwrap()
        ]
    ));
    seed_agent_launch(&env, &checkout, "coder", Default::default(), None);
    let mut hook = env.hook_command("claude");
    hook.current_dir(&checkout)
        .env("RIMZ_AGENT_ID", "launch_coder")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "coder");
    let output = env
        .spawn_payload(
            hook,
            &json!({"hook_event_name": "SessionStart", "session_id": "caller", "cwd": checkout})
                .to_string(),
        )
        .wait_with_output()
        .unwrap();
    env.drain_hooks();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let entry = TaskEntry {
        root: env.project_root.clone(), dir: Some(checkout.clone()),
        label: Some("gate docs".into()),
        wait: Some(TaskTarget { kind: AgentKind::new_unchecked("claude"), session: "caller".into(), handle: "@coder#feature".into() }),
        watch: Some(rimz::config::WatchSpec::Command("private command preview".into())),
        wait_meta: Some(serde_json::from_value(json!({"armed_at": Timestamp::now() - SignedDuration::from_mins(12), "reader": "coder"})).unwrap()),
        ..TaskEntry::default()
    };
    write_loop_instances(&env, Tasks(BTreeMap::from([("wait-docs".into(), entry)])));
    let output = env
        .rimz()
        .current_dir(&checkout)
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch_coder")
        .args(["loop", "list"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        text.lines().any(|line| {
            line.starts_with("✗ lost")
                && line.contains("wait-docs")
                && line.contains("on command exit · in feature · gate docs")
        }),
        "{text}"
    );
    assert!(
        text.contains("WAKE-UPS  1 wait · 1 need you · rimz loop list --all")
            && !text.contains("NEEDS YOU")
            && !text.contains("→ rimz loop remove")
            && !text.contains("private command"),
        "{text}"
    );
    let expanded = env
        .rimz()
        .current_dir(&checkout)
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch_coder")
        .args(["loop", "list", "--all"])
        .output()
        .unwrap();
    assert!(expanded.status.success());
    let expanded = String::from_utf8(expanded.stdout).unwrap();
    assert!(expanded.contains("  @coder#feature (you)\n"), "{expanded}");
    assert!(expanded.contains("lost · armed 12m ago"), "{expanded}");
    let runtime = env.runtime_paths();
    let holder = RunLockInfo {
        pid: 42_424,
        started_at: Timestamp::now() - SignedDuration::from_mins(12),
    };
    let _watcher = hold_loop_run_lock(&runtime.lock_path("loop-watch-wait-docs.lock"), &holder);
    let text = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        text.contains("watching 12m") && !text.contains("lost"),
        "{text}"
    );
}

#[test]
fn reused_wait_names_ignore_history_before_arming() {
    let env = Env::new();
    let armed_at = Timestamp::now() - SignedDuration::from_mins(12);
    let entry = TaskEntry {
        root: env.project_root.clone(),
        wait: Some(TaskTarget {
            kind: AgentKind::new_unchecked("claude"),
            session: "current".into(),
            handle: "@coder".into(),
        }),
        watch: Some(rimz::config::WatchSpec::Command("true".into())),
        wait_meta: Some(serde_json::from_value(json!({"armed_at": armed_at})).unwrap()),
        ..TaskEntry::default()
    };
    write_loop_instances(
        &env,
        Tasks(BTreeMap::from([
            ("wait-reused".into(), entry.clone()),
            ("wait-failed".into(), entry),
        ])),
    );
    write_loop_run_records(
        &env,
        &[
            record(
                "wait-reused",
                &env.project_root,
                LoopRunResult::Delivered,
                30,
            ),
            record(
                "wait-reused",
                &env.project_root,
                LoopRunResult::SignalSkipped,
                20,
            ),
            record("wait-failed", &env.project_root, LoopRunResult::Failed, 30),
        ],
    );
    let runtime = env.runtime_paths();
    let holder = RunLockInfo {
        pid: 42_424,
        started_at: armed_at,
    };
    let _watcher = hold_loop_run_lock(&runtime.lock_path("loop-watch-wait-reused.lock"), &holder);
    let text = loop_ok(&env, &["loop", "list", "--all"]);
    assert!(
        text.lines()
            .any(|line| line.starts_with("✗ lost") && line.contains("wait-failed"))
            && text.contains("watching 12m")
            && text.contains("lost · armed 12m ago")
            && !text.contains("failing"),
        "{text}"
    );
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    for row in value["rooms"][0]["tasks"].as_array().unwrap() {
        assert!(
            row.get("last").is_none() && row.get("heard").is_none(),
            "{row}"
        );
    }
    let mut current = record(
        "wait-reused",
        &env.project_root,
        LoopRunResult::Delivered,
        0,
    );
    current.at = armed_at;
    write_loop_run_records(&env, &[current]);
    let value: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let row = value["rooms"][0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "wait-reused")
        .unwrap();
    assert_eq!(row["last"]["result"], "delivered");
}

#[cfg(unix)]
#[test]
fn stop_cancels_every_live_run_before_failing_on_one_that_would_not_cancel() {
    let env = Env::new();
    env.record(&env.project_root);
    let runs = [
        seed_task_run(&env, "dup", &env.project_root, None),
        seed_task_run(&env, "dup", &env.project_root, None),
    ];
    let id = |home: &PathBuf| {
        home.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    // A directory in place of its journal fails the first run's cancel for any uid.
    let journal = run_paths(&env, &env.project_root, &id(&runs[0]).parse().unwrap()).journal;
    std::fs::create_dir(&journal).unwrap();
    let output = env.rimz().args(["loop", "stop", "dup"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}{stderr}");
    let state = |home: &PathBuf| {
        let run = run_paths(&env, &env.project_root, &id(home).parse().unwrap());
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(run.record).unwrap()).unwrap();
        record["ended"]["ending"].clone()
    };
    let (stuck, other) = (id(&runs[0]), &runs[1]);
    assert_eq!(state(&runs[0]), serde_json::Value::Null, "{stdout}{stderr}");
    assert_eq!(
        state(other),
        serde_json::to_value(Ending::Canceled).unwrap(),
        "the run after the refusal is still canceled: {stdout}{stderr}"
    );
    assert!(
        stdout.contains(&format!("loop `dup`: stopped · run {}", id(other))),
        "{stdout}"
    );
    assert!(
        stderr.contains(&format!("loop `dup`: workflow run {stuck} not canceled: "))
            && stderr.contains("Is a directory"),
        "{stderr}"
    );
}

/// A no-room project with a routine clock, a one-off clock, and a signal task,
/// and a `systemctl` stand-in that exits `code` and logs each call. The timer's
/// unit files exist when `units` holds.
#[cfg(target_os = "linux")]
fn timer_fixture(code: i32, units: bool) -> (Env, PathBuf, PathBuf) {
    let env = Env::new();
    env.record(&env.project_root);
    let clock = task(&env.project_root);
    config(
        &env,
        BTreeMap::from([
            ("nightly".into(), clock.clone()),
            (
                "once".into(),
                TaskEntry {
                    cron: None,
                    fire_at: Some("2099-06-15T12:00:00Z".parse().unwrap()),
                    ..clock.clone()
                },
            ),
            (
                "merged".into(),
                TaskEntry {
                    cron: None,
                    when: Some(vec!["pr=merged".into()]),
                    repeat: true,
                    ..clock
                },
            ),
        ]),
    );
    write_loop_fire_state(
        &env,
        BTreeMap::from([("nightly".to_owned(), Timestamp::now())]),
    );
    let shims = env.home_root.join("timer-shims");
    let log = env.home_root.join("systemctl.log");
    write_path_shim(
        &shims,
        "systemctl",
        &format!("echo \"$@\" >> '{}'\nexit {code}", log.display()),
    );
    if units {
        let dir = env.config_root().join("systemd/user");
        std::fs::create_dir_all(&dir).unwrap();
        for unit in ["rimz-loop.timer", "rimz-loop.service"] {
            std::fs::write(dir.join(unit), "").unwrap();
        }
    }
    (env, shims, log)
}

/// Run `loop list` with the stand-in first on `PATH`; return stdout and the
/// number of timer status reads the invocation made.
#[cfg(target_os = "linux")]
fn list_with_timer(env: &Env, shims: &Path, log: &Path, args: &[&str]) -> (String, usize) {
    std::fs::write(log, "").unwrap();
    let output = env
        .rimz()
        .args(["loop", "list"])
        .args(args)
        .env("PATH", path_with_front(shims))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reads = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| *line == "--user is-active rimz-loop.timer")
        .count();
    (String::from_utf8(output.stdout).unwrap(), reads)
}

#[cfg(target_os = "linux")]
fn json_tasks(stdout: &str) -> (serde_json::Value, BTreeMap<String, serde_json::Value>) {
    let listed: serde_json::Value = serde_json::from_str(stdout).unwrap();
    let room = listed["rooms"][0].clone();
    let tasks = room["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| (task["name"].as_str().unwrap().to_owned(), task.clone()))
        .collect();
    (room, tasks)
}

/// Names the file the reader re-exec reads its rooms from and writes its readings to.
#[cfg(target_os = "linux")]
const CAUSE_READS: &str = "RIMZ_TEST_ATTENTION_CAUSE_READS";

/// Seed a live workflow run of loop task `task` in the room at `root`, its agent step waiting
/// on `work` when given.
#[cfg(target_os = "linux")]
fn seed_room_run(
    env: &Env,
    root: &Path,
    task: &str,
    work: Option<rimz::store::workflow_run::Work>,
) {
    seed_fired_run(env, root, root, task, Timestamp::now(), work);
}

/// Seed a workflow run of loop task `task` in the room at `root`, created at `created_at`,
/// live or, for `failed`, ended failed with its report owed; returns its record's path.
#[cfg(target_os = "linux")]
fn seed_room_run_at(
    env: &Env,
    root: &Path,
    task: &str,
    (failed, created_at): (bool, Timestamp),
    work: Option<rimz::store::workflow_run::Work>,
) -> PathBuf {
    let path = seed_fired_run(env, root, root, task, created_at, work);
    if failed {
        let state = env.state_path_for(root);
        let record: rimz::store::workflow_run::Record =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let ending = Ending::Failed {
            reason: "the agent step failed".to_owned(),
            step: None,
            failure: None,
            launch_refused: false,
        };
        // Its report is still owed: the run's collection has not read it yet.
        let ended = rimz::store::workflow_run::Record {
            report: true,
            ..seeded_runs::ended(record, ending)
        };
        seeded_runs::seed(&state, &ended);
    }
    path
}

/// A step's start held by its run's own parallel cap, since `since`: a run that waits, not one
/// the room holds.
#[cfg(target_os = "linux")]
fn parallel_hold(since: Timestamp) -> rimz::store::workflow_run::Work {
    rimz::store::workflow_run::Work::Held {
        since,
        hold: rimz::store::workflow_run::Hold::Parallel,
    }
}

/// Every cause the D9 test leaves out, each in a room of its own, read by `loop list` and
/// by the library reader: both name the same cause with the same reason, and a running
/// task whose last fire failed has none on either, whether its run lock is held or a run
/// it started after the failure is still active. A newer run that executes reads running in
/// the list; one that waits keeps the failure in LAST. The reader runs in a re-exec of this
/// test under the fixture's home, since the machine records it reads (strikes, arming, the
/// start queue, the run log) resolve from the process's home.
#[cfg(target_os = "linux")]
#[test]
fn every_cause_reads_alike_in_list_and_reader() {
    if let Some(path) = std::env::var_os(CAUSE_READS) {
        return read_causes_in_child(Path::new(&path));
    }
    let env = Env::new();
    let old: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    let wake = |root: &Path| TaskEntry {
        root: root.to_owned(),
        wait: Some(TaskTarget {
            kind: AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@coder".into(),
        }),
        watch: Some(rimz::config::WatchSpec::Command("true".into())),
        ..TaskEntry::default()
    };
    let rooms = [
        "failing",
        "failing-strikes",
        "failing-exit",
        "strikes",
        "held-wait",
        "parked-one",
        "parked-two",
        "parked-lost",
        "parked-failing",
        "lost",
        "blocked",
        "invalid",
        "running-failed",
        "running-each",
        "retrying",
        "retry-waiting",
        "retried",
        "retry-sibling",
        "retry-struck",
        "first-fire",
        "first-wait",
    ]
    .into_iter()
    .map(|name| {
        let root = env.home_root.join(name);
        env.record(&root);
        (name.to_owned(), root)
    })
    .collect::<BTreeMap<_, _>>();
    let safe_cron = cron_away_from_now();
    let mut runs = Vec::new();
    for (name, root) in &rooms {
        let state = env.state_path_for(root);
        let runtime = rimz::RuntimePaths::for_state_under(&state, &env.runtime_root);
        crate::common::room::seed_sidebar_heartbeat(
            &runtime,
            MuxName::Tmux,
            &format!("rimz-{name}"),
            "sidebar",
        );
        let mut entry = match name.as_str() {
            "lost" | "parked-lost" => wake(root),
            "invalid" => TaskEntry {
                cron: Some("soon".into()),
                ..task(root)
            },
            "running-each" => TaskEntry {
                root: root.clone(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                each_worktree: true,
                when: Some(vec!["pr=merged".into()]),
                hold: Some("3m".into()),
                repeat: true,
                ..TaskEntry::default()
            },
            _ => TaskEntry {
                cron: Some(safe_cron.clone()),
                ..task(root)
            },
        };
        if matches!(name.as_str(), "failing" | "parked-failing") {
            entry.max_strikes = Some(0);
        }
        if name == "blocked" {
            write_project_config_at(
                root,
                &format!(
                    "[tasks.blocked]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"{safe_cron}\"\n"
                ),
            );
            continue;
        }
        let path = env
            .state_path_for(root)
            .root
            .join("records/loop-instances.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            serde_json::to_vec(&Tasks(BTreeMap::from([(name.clone(), entry)]))).unwrap(),
        )
        .unwrap();
        if name.starts_with("failing")
            || name.starts_with("running")
            || name.starts_with("retr")
            || name == "parked-failing"
        {
            let mut failed = record(name, root, LoopRunResult::Failed, 5);
            if name == "failing-exit" {
                failed.check = Some(
                    serde_json::from_value(json!({"code": 2, "timed_out": false, "output": ""}))
                        .unwrap(),
                );
            }
            runs.push(failed);
        }
        if name.starts_with("parked") {
            let asking = seeded_runs::asking_agent(&env, root);
            if name == "parked-two" {
                seed_room_run_at(&env, root, name, (false, old), Some(asking.clone()));
            }
            seed_room_run_at(&env, root, name, (false, old), Some(asking));
        }
        if name.starts_with("first") {
            // A first fire's only row is its launch, which is no result.
            let mut launched = record(name, root, LoopRunResult::Launched, 2);
            launched.run_id = Some(rimz::ids::WorkflowRunId::new().to_string());
            runs.push(launched);
        }
    }
    let minutes_ago = |minutes| Timestamp::now() - SignedDuration::from_mins(minutes);
    let mut created_at = BTreeMap::new();
    for (name, failed, created) in [
        ("retrying", false, 2),
        ("retry-waiting", false, 2),
        ("retried", true, 3),
        ("retry-sibling", false, 7),
        ("retry-struck", false, 2),
        ("first-fire", false, 2),
        ("first-wait", false, 2),
    ] {
        let created = (failed, minutes_ago(created));
        created_at.insert(name, created.1);
        let wait = matches!(name, "retry-waiting" | "first-wait").then(|| parallel_hold(created.1));
        seed_room_run_at(&env, &rooms[name], name, created, wait);
    }
    // The retry that ended failed reported its own failure after the first.
    runs.push(record(
        "retried",
        &rooms["retried"],
        LoopRunResult::Failed,
        1,
    ));
    write_loop_run_records(&env, &runs);
    let key = |name: &str| project_task_key(&rooms[name], name);
    write_loop_strikes(
        &env,
        &BTreeMap::from([
            (key("failing-strikes"), 1_u32),
            (key("failing-exit"), 2),
            (key("retrying"), 1),
            (key("retried"), 2),
        ]),
    );
    let struck = || Arming {
        enabled: false,
        at: Some(old),
        pause_until: None,
        strikes: Some(3),
    };
    write_loop_arming(
        &env,
        &BTreeMap::from([(key("strikes"), struck()), (key("retry-struck"), struck())]),
    );
    seed_room_run(
        &env,
        &rooms["held-wait"],
        "held-wait",
        Some(seeded_runs::room_hold(
            old,
            "free disk low at the wait",
            Some(rimz::ids::HoldKind::Disk),
        )),
    );
    let holder = RunLockInfo {
        pid: 42_424,
        started_at: Timestamp::now(),
    };
    let lock = |name: &str, file: String| {
        let state = env.state_path_for(&rooms[name]);
        let runtime = rimz::RuntimePaths::for_state_under(&state, &env.runtime_root);
        hold_loop_run_lock(&runtime.lock_path(file), &holder)
    };
    let _bare = lock("running-failed", "loop-run-running-failed.lock".into());
    let checkout = WorkspaceId::from_project_root(&env.home_root.join("one"));
    let _each = lock(
        "running-each",
        format!("loop-run-running-each-{checkout}.lock"),
    );

    let reads = env.home_root.join("cause-reads.json");
    std::fs::write(&reads, serde_json::to_vec(&rooms).unwrap()).unwrap();
    let output = env
        .rimz_at(&std::env::current_exe().unwrap())
        .args([
            "--exact",
            "loop_schedule::list_tests::every_cause_reads_alike_in_list_and_reader",
            "--nocapture",
        ])
        .env(CAUSE_READS, &reads)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "the child must run exactly this test:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let read: BTreeMap<String, Option<(serde_json::Value, String)>> =
        serde_json::from_slice(&std::fs::read(&reads).unwrap()).unwrap();
    // `--all` finds a room by its loop rows, which a project task's room has none of.
    let blocked = ["--root", rooms["blocked"].to_str().unwrap()];
    let all = ["loop", "list", "--all"];
    let blocked = [&blocked[..], &["loop", "list"][..]].concat();
    let mut listed = BTreeMap::new();
    let mut text = String::new();
    for args in [&all[..], &blocked[..]] {
        let json: serde_json::Value =
            serde_json::from_str(&loop_ok(&env, &[args, &["--json"][..]].concat())).unwrap();
        listed.extend(
            json["rooms"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|room| room["tasks"].as_array().unwrap())
                .map(|row| (row["name"].as_str().unwrap().to_owned(), row.clone())),
        );
        text.push_str(&loop_ok(&env, args));
    }

    let expected: [(&str, Option<&str>, Option<&str>); 21] = [
        ("failing", Some("failing"), Some("✗ failing")),
        (
            "failing-strikes",
            Some("failing"),
            Some("✗ failing · 1/3 strikes"),
        ),
        (
            "failing-exit",
            Some("failing"),
            Some("✗ failing · 2/3 strikes · exit 2"),
        ),
        ("strikes", Some("strikes"), Some("disabled after 3 strikes")),
        ("held-wait", Some("held"), Some("free disk low at the wait")),
        ("parked-one", Some("parked"), None),
        ("parked-two", Some("parked"), None),
        ("parked-lost", Some("parked"), None),
        ("parked-failing", Some("failing"), Some("✗ failing")),
        (
            "lost",
            Some("lost"),
            Some("watcher gone · will not wake @coder"),
        ),
        (
            "blocked",
            Some("blocked"),
            Some("blocked · task:blocked new"),
        ),
        ("invalid", Some("invalid"), None),
        ("running-failed", None, None),
        ("running-each", None, None),
        ("retrying", None, None),
        ("retry-waiting", None, None),
        ("retried", Some("failing"), Some("✗ failing · 2/3 strikes")),
        (
            "retry-sibling",
            Some("failing"),
            Some("✗ failing · 0/3 strikes"),
        ),
        (
            "retry-struck",
            Some("strikes"),
            Some("disabled after 3 strikes"),
        ),
        ("first-fire", None, None),
        ("first-wait", None, None),
    ];
    for (name, cause, reason) in expected {
        let row = listed
            .get(name)
            .unwrap_or_else(|| panic!("{name}: not listed\n{text}"));
        assert_eq!(row["attention"].as_str(), cause, "{name}: {row}");
        let (read_cause, read_reason) = match &read[name] {
            Some((cause, reason)) => (cause.as_str(), reason.as_str()),
            None => (None, ""),
        };
        assert_eq!(read_cause, cause, "{name}: the reader and the list agree");
        if let Some(reason) = reason {
            assert_eq!(read_reason, reason, "{name}");
        }
        let expected_cell = match name {
            "failing" | "failing-strikes" | "failing-exit" | "retried" | "retry-sibling" => {
                "✗ failing"
            }
            "strikes" | "retry-struck" => "✗ disabled",
            "held-wait" => "⊘ needs fix",
            "parked-one" | "parked-two" | "parked-lost" | "parked-failing" => "! asking",
            "lost" => "✗ lost",
            "blocked" => "⊘ needs trust",
            "invalid" => "✗ invalid",
            "running-failed" | "running-each" | "retrying" | "first-fire" => "▸ running",
            "retry-waiting" | "first-wait" => "○ waiting",
            other => panic!("unexpected cause fixture {other}"),
        };
        assert!(
            text.lines().any(|line| {
                line.starts_with(expected_cell) && line.contains(&format!(" {name} "))
            }),
            "{name}: list prints `{expected_cell}`\n{text}"
        );
    }
    for (name, running, last) in [
        ("retrying", true, "2m ago"),
        ("retry-waiting", false, "2m ago"),
        ("first-fire", true, "2m ago"),
        ("first-wait", false, "2m ago"),
    ] {
        let row = &listed[name];
        assert_eq!(
            row["state"].as_str(),
            Some(if running { "running" } else { "live" }),
            "{name}: {row}"
        );
        assert_eq!(
            row["running_since"],
            if running {
                json!(created_at[name])
            } else {
                serde_json::Value::Null
            },
            "{name}: {row}"
        );
        let expected_status = if running {
            "▸ running"
        } else {
            "○ waiting"
        };
        assert!(
            text.lines().any(|line| {
                line.starts_with(expected_status)
                    && line.contains(&format!(" {name} "))
                    && line.contains(last)
            }),
            "{name}: STATUS reads `{expected_status}` and LAST reads `{last}`\n{text}"
        );
    }
    for (name, more) in [
        ("parked-one", ""),
        ("parked-two", " (+1 more)"),
        ("parked-lost", ""),
    ] {
        let reason = read[name]
            .as_ref()
            .map(|(_, reason)| reason.as_str())
            .unwrap();
        assert!(
            reason.starts_with(if more.is_empty() {
                "1 run(s) waiting on you: "
            } else {
                "2 run(s) waiting on you: "
            }) && reason.contains(" step 1 asking: needs a look")
                && reason.ends_with(more),
            "{name}: {reason}"
        );
    }
    assert!(
        read["invalid"].as_ref().unwrap().1.starts_with("invalid: "),
        "{:?}",
        read["invalid"]
    );
}

/// `loop show`, `loop logs`, and `loop watch` read lock-free runs as `loop list` does: an
/// executing retry or first fire reads running from creation, a capacity-held run reads running in
/// human `loop show` while `--json`, `logs`, and `watch` keep timing state, and a consumed
/// one-shot whose run executes reads running in `ONE-OFFS` (`--all`), watch, and rowless show.
#[cfg(target_os = "linux")]
#[test]
fn show_logs_and_watch_read_a_lock_free_run_as_list_does() {
    let env = Env::new();
    let root = env.project_root.clone();
    env.record(&root);
    seed_loop_watch_room(&env);
    let names = ["retry", "first", "first-wait", "sibling"];
    let entry = TaskEntry {
        cron: Some(cron_away_from_now()),
        ..task(&root)
    };
    config(
        &env,
        names
            .into_iter()
            .map(|name| (name.to_owned(), entry.clone()))
            .collect(),
    );
    let minutes_ago = |minutes| Timestamp::now() - SignedDuration::from_mins(minutes);
    let launched = |name: &str, minutes| {
        let mut launched = record(name, &root, LoopRunResult::Launched, minutes);
        launched.run_id = Some(rimz::ids::WorkflowRunId::new().to_string());
        launched
    };
    let mut consumed = launched("consumed", 4);
    consumed.kind = Some(TaskKind::OneOff);
    let mut ended = launched("consumed-ended", 6);
    ended.kind = Some(TaskKind::OneOff);
    // The launcher seals its fire's facts into the run; a consumed row's kind lives there.
    let sealed = BTreeMap::from([
        ("consumed", consumed.clone()),
        ("consumed-ended", ended.clone()),
    ]);
    write_loop_run_records(
        &env,
        &[
            record("retry", &root, LoopRunResult::Failed, 5),
            record("sibling", &root, LoopRunResult::Failed, 5),
            launched("first", 2),
            launched("first-wait", 2),
            consumed,
            ended,
        ],
    );
    let mut created_at = BTreeMap::new();
    for (name, failed, minutes, waits) in [
        ("retry", false, 2, false),
        ("first", false, 2, false),
        ("first-wait", false, 2, true),
        ("sibling", false, 7, false),
        ("consumed", false, 4, false),
        ("consumed-ended", true, 6, false),
    ] {
        let created = minutes_ago(minutes);
        created_at.insert(name, created);
        let wait = waits.then(|| parallel_hold(created));
        let home = seed_room_run_at(&env, &root, name, (failed, created), wait);
        if let Some(fire) = sealed.get(name) {
            let mut run: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&home).unwrap()).unwrap();
            run["starter"]["facts"] = serde_json::to_value(fire).unwrap();
            std::fs::write(&home, run.to_string()).unwrap();
        }
    }

    let list: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--all", "--json"])).unwrap();
    let listed = list["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|room| room["tasks"].as_array().unwrap())
        .map(|row| (row["name"].as_str().unwrap().to_owned(), row.clone()))
        .collect::<BTreeMap<_, _>>();
    let text = loop_ok(&env, &["loop", "list", "--all"]);
    for name in ["retry", "first", "first-wait", "sibling", "consumed"] {
        let running = matches!(name, "retry" | "first" | "consumed");
        let row = listed
            .get(name)
            .unwrap_or_else(|| panic!("{name}: not listed\n{list:#}"));
        assert_eq!(row["state"] == "running", running, "{name}: {row}");
        let show: serde_json::Value = if name == "consumed" {
            serde_json::Value::Null
        } else {
            serde_json::from_str(&loop_ok(&env, &["loop", "show", name, "--json"])).unwrap()
        };
        if running {
            assert_eq!(
                row["running_since"],
                json!(created_at[name]),
                "{name}: {row}"
            );
            if name != "consumed" {
                assert_eq!(
                    show["running"],
                    json!({"pid": null, "started_at": row["running_since"], "run_id": null}),
                    "{name}"
                );
            }
        } else {
            assert_eq!(
                row["running_since"],
                serde_json::Value::Null,
                "{name}: {row}"
            );
            assert_eq!(show["running"], serde_json::Value::Null, "{name}");
        }
        if name == "consumed" {
            continue;
        }
        let show = loop_ok(&env, &["loop", "show", name]);
        let lines = show.lines().collect::<Vec<_>>();
        let status_running = running;
        let expected_suffix = if status_running {
            " · ▸ running"
        } else if name == "first-wait" {
            " · ○ waiting"
        } else {
            ""
        };
        if !expected_suffix.is_empty() {
            assert!(
                lines[0].ends_with(expected_suffix),
                "{name} expected suffix `{expected_suffix}`:\n{show}"
            );
        } else {
            assert!(!lines[0].ends_with(" · ▸ running"), "{name}:\n{show}");
        }
        assert!(!lines[0].contains("pid"), "{name}:\n{show}");
        assert_eq!(
            show.contains(&format!("→ stop it: rimz loop stop {name}")),
            status_running,
            "{name}:\n{show}"
        );
        match name {
            "retry" => {
                assert!(
                    show.contains("running 2m of 1m timeout · previous 5m ago"),
                    "{name}:\n{show}"
                );
                assert!(!show.contains("✗ failing"), "{name}:\n{show}");
            }
            "sibling" => {
                assert!(lines[0] == "sibling · ✗ failing", "{name}:\n{show}");
            }
            "first" => {
                assert!(
                    show.contains("running 2m of 1m timeout\n"),
                    "{name}:\n{show}"
                );
                assert!(!show.contains("previous "), "{name}:\n{show}");
            }
            _ => {
                assert!(!show.contains("failing"), "{name}:\n{show}");
            }
        }
        assert_eq!(
            show.contains("failing"),
            name == "sibling",
            "{name}:\n{show}"
        );
        let logs = loop_ok(&env, &["loop", "logs", name]);
        assert_eq!(
            logs.trim_end().ends_with("▸ running 2m"),
            running,
            "{name}:\n{logs}"
        );
    }
    assert!(
        text.lines().any(|line| {
            line.trim_start().starts_with("▸ running")
                && line.contains(" consumed ")
                && line.contains("4m ago")
        }),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| { line.contains(" consumed-ended ") && !line.contains("▸ running") }),
        "{text}"
    );
    let show = loop_ok(&env, &["loop", "show", "consumed"]);
    assert!(
        show.starts_with(
            "consumed — one-shot fired · ▸ running 4m\n  stop with `rimz loop stop consumed`\n\n"
        ),
        "{show}"
    );
    let show = loop_ok(&env, &["loop", "show", "consumed-ended"]);
    assert!(
        show.lines().next().is_some_and(|line| line
            .starts_with("consumed-ended — one-shot fired · ")
            && !line.contains("▸ running")),
        "{show}"
    );
    let watch = loop_watch_frames(&env, &["consumed", "▸ running 4m"]);
    assert!(
        watch
            .lines()
            .any(|line| line.contains("consumed") && line.contains("▸ running 4m")),
        "{watch}"
    );
}

/// A row edited mid-run so it no longer compiles to a workflow (here a command row without
/// its `timeout`, or a delivery row) still has the run it started: `loop list --json`,
/// `loop show --json`, and `loop logs` read it as running while human `loop show` keeps the
/// higher-precedence `invalid` or `no room` headline and still lists the live run under `LAUNCHES`.
#[cfg(target_os = "linux")]
#[test]
fn a_row_edited_mid_run_reads_its_run_alike_in_list_show_and_logs() {
    let env = Env::new();
    let root = env.project_root.clone();
    env.record(&root);
    let invalid = TaskEntry {
        timeout: None,
        ..task(&root)
    };
    let wait = TaskEntry {
        args: Vec::new(),
        timeout: None,
        wait: Some(TaskTarget {
            kind: AgentKind::new_unchecked("codex"),
            session: "session".into(),
            handle: "coder".into(),
        }),
        ..task(&root)
    };
    config(
        &env,
        BTreeMap::from([("invalid".to_owned(), invalid), ("wait".to_owned(), wait)]),
    );
    let created = Timestamp::now() - SignedDuration::from_mins(2);
    write_loop_run_records(
        &env,
        &["invalid", "wait"].map(|name| record(name, &root, LoopRunResult::Failed, 5)),
    );
    for name in ["invalid", "wait"] {
        seed_room_run_at(&env, &root, name, (false, created), None);
    }
    let list: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--all", "--json"])).unwrap();
    for name in ["invalid", "wait"] {
        let row = list["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|room| room["tasks"].as_array().unwrap())
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("{name}: not listed\n{list:#}"));
        assert_eq!(row["state"], "running", "{name}: {row}");
        let show: serde_json::Value =
            serde_json::from_str(&loop_ok(&env, &["loop", "show", name, "--json"])).unwrap();
        assert_eq!(
            show["running"],
            json!({"pid": null, "started_at": row["running_since"], "run_id": null}),
            "{name}: {row}"
        );
        let text = loop_ok(&env, &["loop", "show", name]);
        let expected_head = match name {
            "invalid" => "invalid · ✗ invalid",
            "wait" => "wait · ⊘ no room",
            other => panic!("unexpected row {other}"),
        };
        assert_eq!(text.lines().next(), Some(expected_head), "{name}:\n{text}");
        assert!(
            text.contains("LAUNCHES") && text.contains("workflow run") && text.contains("running"),
            "{name}:\n{text}"
        );
        assert!(!text.contains("failing"), "{name}:\n{text}");
        let logs = loop_ok(&env, &["loop", "logs", name]);
        assert!(logs.trim_end().ends_with("▸ running 2m"), "{name}:\n{logs}");
    }
}

/// The re-exec half: read each room's task through the library reader, with the run-log
/// stats of the library's own fold over the same log.
#[cfg(target_os = "linux")]
fn read_causes_in_child(path: &Path) {
    use rimz::harness::schedule::{attention, run_log};
    let rooms: BTreeMap<String, PathBuf> =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let home = PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap());
    let runtime_root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let reads = rooms
        .iter()
        .map(|(name, root)| {
            let state = rimz::StatePaths::for_project_root_under(root, &home).unwrap();
            let runtime = rimz::RuntimePaths::for_state_under(&state, &runtime_root);
            let stats = run_log::stats(&home.join("logs"), &now, Some(root));
            let read = attention::read_room(
                root,
                &state,
                &runtime,
                attention::ReadContext {
                    open: true,
                    stats: &stats,
                    now: &now,
                },
            )
            .remove(name)
            .unwrap_or_else(|| panic!("the reader finds {name}"));
            let cause = read
                .attention
                .map(|(cause, reason)| (serde_json::to_value(cause).unwrap(), reason));
            (name.clone(), cause)
        })
        .collect::<BTreeMap<_, _>>();
    std::fs::write(path, serde_json::to_vec(&reads).unwrap()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn active_timer_shows_closed_room_clocks_as_live() {
    let (env, shims, log) = timer_fixture(0, true);
    let (text, text_reads) = list_with_timer(&env, &shims, &log, &[]);
    assert!(text.contains("room closed · loop timer on"), "{text}");
    assert!(!text.contains("rimz loop timer install"), "{text}");
    assert!(
        text.lines().any(|line| {
            line.starts_with("✓ ok")
                && line.contains("nightly")
                && line.contains("in ")
                && line.contains("hourly")
        }),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.starts_with("○ waiting")
            && line.contains("once")
            && line.contains("in ")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("⊘ no room") && line.contains("merged")),
        "{text}"
    );
    let (json, json_reads) = list_with_timer(&env, &shims, &log, &["--json"]);
    let (room, tasks) = json_tasks(&json);
    assert_eq!(room["open"], false, "{json}");
    for name in ["nightly", "once", "merged"] {
        let task = &tasks[name];
        assert_eq!(task["state"], "live", "{json}");
        assert!(
            !task["trigger"].as_str().unwrap().contains("waits for room"),
            "{json}"
        );
    }
    assert!(tasks["nightly"]["next_at"].is_string(), "{json}");
    assert_eq!((text_reads, json_reads), (1, 1));
}

#[cfg(target_os = "linux")]
#[test]
fn clocks_wait_for_the_room_without_an_active_timer() {
    for (code, units) in [(3, true), (0, false)] {
        let (env, shims, log) = timer_fixture(code, units);
        let (text, text_reads) = list_with_timer(&env, &shims, &log, &[]);
        if !units {
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "", "{text}");
        }
        assert!(
            text.contains("room closed · loop timer off")
                && text
                    .contains("→ tasks fire only with the room open or: rimz loop timer install"),
            "{text}"
        );
        for name in ["nightly", "once", "merged"] {
            assert!(
                text.lines().any(|line| {
                    line.starts_with("⊘ no room") && line.contains(name) && !line.contains(" in ")
                }),
                "{name}: {text}"
            );
        }
        let (json, json_reads) = list_with_timer(&env, &shims, &log, &["--json"]);
        assert_eq!(
            (text_reads, json_reads),
            (usize::from(units), usize::from(units))
        );
        let (_, tasks) = json_tasks(&json);
        assert_eq!(tasks["nightly"]["state"], "waits_for_room", "{json}");
        assert_eq!(tasks["once"]["state"], "waits_for_room", "{json}");
        assert_eq!(tasks["merged"]["state"], "live", "{json}");
        if !units {
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn open_room_lists_clocks_without_reading_the_timer() {
    let (env, shims, log) = timer_fixture(0, true);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "list-timer",
    );
    let (text, reads) = list_with_timer(&env, &shims, &log, &[]);
    assert!(
        text.contains("room open") && !text.contains("no room open"),
        "{text}"
    );
    assert_eq!(reads, 0, "{text}");
    let (json, reads) = list_with_timer(&env, &shims, &log, &["--json"]);
    let (room, tasks) = json_tasks(&json);
    assert_eq!(room["open"], true, "{json}");
    assert_eq!(tasks["nightly"]["state"], "live", "{json}");
    assert_eq!(tasks["once"]["state"], "live", "{json}");
    assert_eq!(reads, 0);
}

#[cfg(target_os = "linux")]
const D9_READS: &str = "RIMZ_TEST_ATTENTION_D9_READS";

/// D9's two rules, read by `loop list` and by the library reader on the same room: a
/// booking waiting on a closed pull request needs you, and a fired booking whose checkout
/// is gone is done. The reader runs in a re-exec of this test under the fixture's home, since
/// the fire marks it reads resolve from the process's home.
#[cfg(target_os = "linux")]
#[test]
fn closed_pull_requests_and_fired_gone_checkouts_read_alike_in_list_and_reader() {
    if let Some(path) = std::env::var_os(D9_READS) {
        return read_d9_in_child(Path::new(&path));
    }
    let env = Env::new();
    env.record(&env.project_root);
    let state = env.state_path_for(&env.project_root);
    let runtime = env.runtime_paths();
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "list-d9",
    );
    let booking = |when: &str, dir: Option<PathBuf>| TaskEntry {
        root: env.project_root.clone(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec![when.into()]),
        // Launch memory, which marks a booking fired, is kept only for once-per-checkout rows.
        once_per_checkout: Some(true),
        dir,
        ..TaskEntry::default()
    };
    let fired_checkout = env.home_root.join("fired-checkout");
    let tasks = BTreeMap::from([
        ("closed-x".to_owned(), booking("pr[x]=merged", None)),
        (
            "either-xy".to_owned(),
            booking("pr[x]=merged || pr[y]=merged", None),
        ),
        (
            "fired-gone".to_owned(),
            booking("pr[y]=merged", Some(fired_checkout.clone())),
        ),
        (
            "unfired-gone".to_owned(),
            booking("pr[y]=merged", Some(env.home_root.join("never-made"))),
        ),
    ]);
    let records = state.root.join("records");
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(
        records.join("loop-instances.json"),
        serde_json::to_vec(&tasks).unwrap(),
    )
    .unwrap();
    let fired = seed_task(&env, &project_task_key(&env.project_root, "fired-gone"));
    edit_task_records(&env, |tasks| {
        tasks[fired.as_str()]["marks"] = json!({fired_checkout.to_str().unwrap(): {
            "fire": rimz::ids::FireId::new(&fired), "at": Timestamp::now(), "once": true,
            "scope": "worktree",
        }});
    });
    let stamps = runtime.lane_path("loop-fire.json");
    std::fs::create_dir_all(stamps.parent().unwrap()).unwrap();
    std::fs::write(
        &stamps,
        serde_json::to_vec(
            &tasks
                .keys()
                .map(|name| (name.clone(), Timestamp::UNIX_EPOCH))
                .collect::<BTreeMap<_, _>>(),
        )
        .unwrap(),
    )
    .unwrap();
    let pr = |state: &str| json!({"pr": {"state": state, "number": 1640}});
    std::fs::create_dir_all(runtime.lane_path("pr-state.json").parent().unwrap()).unwrap();
    std::fs::write(
        runtime.lane_path("pr-state.json"),
        serde_json::to_vec(&json!({
            "branch_ci": {},
            "path_repos": {env.project_root.to_str().unwrap(): "repo"},
            "repos": {"repo": {"ok": true, "refreshed_at_ms": 1_000}},
            "branches": {"repo": {"x": pr("closed"), "y": pr("open")}},
        }))
        .unwrap(),
    )
    .unwrap();

    let (_, listed) = json_tasks(&loop_ok(&env, &["loop", "list", "--json"]));
    let text = loop_ok(&env, &["loop", "list"]);

    let expected = [
        ("closed-x", Some("pr_closed"), "needs_you"),
        ("either-xy", None, "waiting"),
        ("fired-gone", None, "done"),
        ("unfired-gone", Some("checkout_gone"), "needs_you"),
    ];
    let reads = env.home_root.join("d9-reads.json");
    std::fs::write(&reads, serde_json::to_vec(&env.project_root).unwrap()).unwrap();
    let output = env
        .rimz_at(&std::env::current_exe().unwrap())
        .args([
            "--exact",
            "loop_schedule::list_tests::closed_pull_requests_and_fired_gone_checkouts_read_alike_in_list_and_reader",
            "--nocapture",
        ])
        .env(D9_READS, &reads)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "the child must run exactly this test:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut reads: BTreeMap<String, (Option<serde_json::Value>, bool)> =
        serde_json::from_slice(&std::fs::read(&reads).unwrap()).unwrap();
    for (name, attention, section) in expected {
        let row = &listed[name];
        assert_eq!(
            (row["attention"].as_str(), row["section"].as_str()),
            (attention, Some(section)),
            "{name}: {row}"
        );
        let (cause, fired) = reads.remove(name).expect("the reader finds the task");
        assert_eq!(
            cause,
            attention.map(|cause| json!(cause)),
            "{name}: the reader and the list agree"
        );
        assert_eq!(fired, name == "fired-gone", "{name}");
    }
    assert!(
        text.lines()
            .any(|line| line.starts_with("✗ checkout gone") && line.contains("unfired-gone"))
            && text
                .lines()
                .any(|line| line.starts_with("✗ PR closed") && line.contains("closed-x"))
            && text
                .lines()
                .any(|line| line.starts_with("○ waiting") && line.contains("either-xy"))
            && text.contains("ONE-OFFS  1 fired"),
        "{text}"
    );
    assert!(!text.contains(" fired-gone "), "{text}");
}

/// A loop condition on the forge refuses at `loop add` only when the room's reading already
/// says its checkout has no supported forge; an armed one then needs you, with the reason, in
/// `loop list` and the library reader alike, and a detached HEAD needs nothing.
#[cfg(target_os = "linux")]
#[test]
fn forge_conditions_refuse_and_need_you_without_a_supported_forge() {
    const NO_FORGE: &str = "no supported forge for this checkout";
    const NO_FORGE_FIX: &str = "RimZ reads a git checkout whose `origin` remote is on github.com (through `gh`) or on a host whose name contains gitea, forgejo or codeberg (through `gt`), so wait on something else here";
    let env = Env::new();
    env.record(&env.project_root);
    let state = env.state_path_for(&env.project_root);
    let runtime = env.runtime_paths();
    let root = env.project_root.to_string_lossy().to_string();
    let publish = |detached: bool| {
        let cache = runtime.lane_path("pr-state.json");
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        std::fs::write(
            cache,
            serde_json::to_vec(&json!({
                "branch_ci": {},
                "path_repos": {&root: "<unsupported>"},
                "repos": {"<unsupported>": {"ok": true, "refreshed_at_ms": 1_000}},
                "detached": if detached { vec![root.clone()] } else { Vec::new() },
            }))
            .unwrap(),
        )
        .unwrap();
    };
    let add = |name: &str, when: &str| {
        env.rimz()
            .args(["loop", "add", name, "--when", when, "--", "true"])
            .output()
            .unwrap()
    };
    // The clock pass's first sight, which a condition reads from.
    let sight = || {
        let stamps = runtime.lane_path("loop-fire.json");
        std::fs::create_dir_all(stamps.parent().unwrap()).unwrap();
        let names = ["closed-room", "unprobed", "detached", "fan-out"]
            .map(|name| (name, Timestamp::UNIX_EPOCH))
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        std::fs::write(stamps, serde_json::to_vec(&names).unwrap()).unwrap();
    };
    // Closed room, then an open room whose scope was never probed: both arm.
    assert!(add("closed-room", "pr=merged").status.success());
    crate::common::room::seed_sidebar_heartbeat(
        &runtime,
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "no-forge",
    );
    assert!(add("unprobed", "pr=merged || ci=passed").status.success());
    // A fan-out task reads its worktrees, never the root, so the root's reading is not its.
    let fan_out = env
        .rimz()
        .args([
            "loop",
            "add",
            "fan-out",
            "--each-worktree",
            "--when",
            "pr=open",
        ])
        .args(["--repeat", "--", "true"])
        .output()
        .unwrap();
    assert!(
        fan_out.status.success(),
        "{}",
        String::from_utf8_lossy(&fan_out.stderr)
    );
    let fan_out_row = || {
        sight();
        let (_, listed) = json_tasks(&loop_ok(&env, &["loop", "list", "--json"]));
        listed["fan-out"].clone()
    };
    let unprobed_fan_out = fan_out_row();

    publish(false);
    let refused = add("refused", "ci=passed");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{stderr}");
    assert!(
        stderr.contains("`ci` cannot be read in ")
            && stderr.contains(&format!("{NO_FORGE}; {NO_FORGE_FIX}")),
        "{stderr}"
    );

    sight();
    let (_, listed) = json_tasks(&loop_ok(&env, &["loop", "list", "--json"]));
    assert!(!listed.contains_key("refused"), "nothing was stored");
    let text = loop_ok(&env, &["loop", "list"]);
    let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let read = |name: &str| {
        rimz::harness::schedule::attention::read_room(
            &env.project_root,
            &state,
            &runtime,
            rimz::harness::schedule::attention::ReadContext {
                open: true,
                stats: &BTreeMap::new(),
                now: &now,
            },
        )
        .remove(name)
        .expect("the reader finds the task")
        .attention
        .map(|(cause, _)| serde_json::to_value(cause).unwrap())
    };
    for (name, key) in [("closed-room", "pr"), ("unprobed", "pr")] {
        let row = &listed[name];
        assert_eq!(
            (row["attention"].as_str(), row["section"].as_str()),
            (Some("no_forge"), Some("needs_you")),
            "{name}: {row}"
        );
        assert_eq!(row["unread"][key], NO_FORGE, "{name}: {row}");
        assert_eq!(read(name), Some(json!("no_forge")), "{name}: reader agrees");
    }
    assert!(
        text.lines()
            .any(|line| line.starts_with("✗ no forge") && line.contains("closed-room"))
            && text
                .lines()
                .any(|line| line.starts_with("✗ no forge") && line.contains("unprobed"))
            && text
                .lines()
                .any(|line| line.starts_with("✓ ok") && line.contains("fan-out")),
        "{text}"
    );
    for row in [unprobed_fan_out, fan_out_row()] {
        assert!(
            row.get("unread").is_none() && row.get("attention").is_none(),
            "a fan-out row carries no root reading: {row}"
        );
    }

    publish(true);
    assert!(add("detached", "ci=passed").status.success());
    let (_, listed) = json_tasks(&loop_ok(&env, &["loop", "list", "--json"]));
    for name in ["closed-room", "unprobed", "detached"] {
        assert!(
            listed[name].get("attention").is_none(),
            "{name}: {listed:?}"
        );
        assert_eq!(read(name), None, "{name}");
    }
    assert_eq!(
        listed["detached"]["unread"]["ci"],
        "the checkout's HEAD is detached, so it has no branch to read"
    );
}

/// The re-exec half: read the room's tasks through the library reader, each as its cause and
/// whether it fired.
#[cfg(target_os = "linux")]
fn read_d9_in_child(path: &Path) {
    use rimz::harness::schedule::attention;
    let root: PathBuf = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let home = PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap());
    let runtime_root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let state = rimz::StatePaths::for_project_root_under(&root, &home).unwrap();
    let runtime = rimz::RuntimePaths::for_state_under(&state, &runtime_root);
    let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let reads = attention::read_room(
        &root,
        &state,
        &runtime,
        attention::ReadContext {
            open: true,
            stats: &BTreeMap::new(),
            now: &now,
        },
    )
    .into_iter()
    .map(|(name, read)| {
        let cause = read
            .attention
            .map(|(cause, _)| serde_json::to_value(cause).unwrap());
        (name, (cause, read.fired))
    })
    .collect::<BTreeMap<_, _>>();
    std::fs::write(path, serde_json::to_vec(&reads).unwrap()).unwrap();
}

/// The booking chain `loop add` stored for `name`, or `None` with no row.
fn stored_chain(env: &Env, name: &str) -> Option<Vec<String>> {
    let config: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(env)).unwrap()).unwrap();
    let entry = config.tasks.0.get(name)?;
    assert_eq!(entry.resolved_root(), env.project_root, "{name}: workspace");
    Some(
        entry
            .booked_by
            .iter()
            .map(|link| link.agent_id.to_string())
            .collect(),
    )
}

fn add_as(env: &Env, caller: Option<&str>, args: &[&str]) {
    let mut command = match caller {
        Some(id) => calling_loop(env, id),
        None => env.rimz(),
    };
    let output = command.args(["loop", "add"]).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_agent_booking_records_its_chain_and_shows_its_booker() {
    let env = Env::new();
    env.record(&env.project_root);
    seed_agent_launch(&env, &env.project_root, "lead", Default::default(), None);
    let coder = rimz::agents::LaunchParams {
        launched_by: Some(Box::new(rimz::agents::LaunchedBy {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("launch_lead"),
        })),
        ..Default::default()
    };
    seed_agent_launch(&env, &env.project_root, "coder", coder, None);
    let check = ["--cron", "0 * * * *", "--", "true"];
    let booking = |name: &'static str| [&[name][..], &check[..]].concat();

    add_as(&env, Some("launch_coder"), &booking("booked"));
    add_as(&env, None, &booking("shell"));
    add_as(&env, Some("launch_ghost"), &booking("stale"));
    add_as(&env, Some("launch_coder"), &booking("readded"));
    add_as(&env, None, &booking("readded"));
    let mut hook = env.hook_command("claude");
    hook.current_dir(&env.project_root)
        .env("RIMZ_AGENT_ID", "launch_coder")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "coder");
    let registered = env
        .spawn_payload(
            hook,
            &json!({"hook_event_name": "SessionStart", "session_id": "coder", "cwd": env.project_root})
                .to_string(),
        )
        .wait_with_output()
        .unwrap();
    env.drain_hooks();
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    add_as(
        &env,
        Some("launch_coder"),
        &["shared", "--project", "--cron", "0 * * * *", "--", "true"],
    );

    let project: toml::Value = toml::from_str(
        &std::fs::read_to_string(env.project_root.join(".rimz/config.toml")).unwrap(),
    )
    .unwrap();
    let shared = &project["tasks"]["shared"];
    assert!(
        shared.get("args").is_some() && shared.get("booked-by").is_none(),
        "a project task is not stamped: {project}"
    );
    assert_eq!(stored_chain(&env, "shared"), None, "{project}");

    assert_eq!(
        stored_chain(&env, "booked"),
        Some(vec!["launch_coder".to_owned(), "launch_lead".to_owned()])
    );
    for name in ["shell", "stale", "readded"] {
        assert_eq!(stored_chain(&env, name), Some(Vec::new()), "{name}");
    }
    let text = loop_ok(&env, &["loop", "show", "booked"]);
    let booker = text
        .lines()
        .find(|line| line.contains("booked by "))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(booker.contains("@coder"), "{text}");
    assert!(
        !loop_ok(&env, &["loop", "show", "shell"]).contains("booked by"),
        "a shell booking has no booker"
    );
    let chain = json!([
        {"kind": "claude", "agent_id": "launch_coder"},
        {"kind": "claude", "agent_id": "launch_lead"},
    ]);
    let show: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "booked", "--json"])).unwrap();
    assert_eq!(show["booked_by"], chain);
    let list: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let rows = list["rooms"][0]["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("{list}"));
    for row in rows {
        let expected = if row["name"] == "booked" {
            &chain
        } else {
            &serde_json::Value::Null
        };
        assert_eq!(&row["booked_by"], expected, "{row}");
    }

    let other = env.home_root.join("other");
    env.record(&other);
    let other_root = other.to_str().unwrap();
    add_as(
        &env,
        Some("launch_coder"),
        &[
            "elsewhere",
            "--root",
            other_root,
            "--cron",
            "0 * * * *",
            "--",
            "true",
        ],
    );
    let config: LoopConfig =
        toml::from_str(&std::fs::read_to_string(loop_config_path(&env)).unwrap()).unwrap();
    assert_eq!(
        config.tasks.0["elsewhere"].booked_by,
        Vec::new(),
        "a booking in another room is not stamped"
    );
}

#[test]
fn asking_step_reads_through_trailing_checkpoint_in_list_show_and_logs() {
    use rimz::store::workflow_run::Work;

    let env = Env::new();
    let root = env.project_root.clone();
    env.record(&root);
    config(&env, BTreeMap::from([("ask-task".into(), task(&root))]));

    let asking = seeded_runs::asking_agent(&env, &root);
    let store = env.store_for(&root);
    let latest = store.paths().latest_snapshot().unwrap();
    if latest.exists() {
        std::fs::remove_file(&latest).unwrap();
    }
    assert!(
        rimz::store::snapshot::read_fresh_latest(store.paths()).is_none(),
        "removing latest.json must force a checkpoint miss"
    );

    let fire = rimz::ids::FireId::new(&seed_task(&env, &task_key(&env, &root, "ask-task")));
    let earlier = Timestamp::now() - SignedDuration::from_mins(5);
    let later = Timestamp::now() - SignedDuration::from_mins(1);
    let mut workflow =
        seeded_runs::record("review", &root, seeded_runs::task_starter("ask-task", fire));
    workflow.created_at = earlier;
    seeded_runs::open_agent_step(
        &mut workflow,
        earlier,
        Work::Launch {
            launches: Vec::new(),
            handle: None,
        },
    );
    let mut step2 = workflow.open[&1].clone();
    step2.number = 2;
    step2.opened = later;
    step2.work = asking;
    workflow.open.insert(step2.number, step2);
    seeded_runs::seed(store.paths(), &workflow);

    let listed: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "list", "--json"])).unwrap();
    let list_task = &listed["rooms"][0]["tasks"][0];
    let list_run = &list_task["workflow_runs"][0];

    let shown: serde_json::Value =
        serde_json::from_str(&loop_ok(&env, &["loop", "show", "ask-task", "--json"])).unwrap();
    let show_run = &shown["workflow_runs"][0];

    let logs = loop_ok(&env, &["loop", "logs", "ask-task"]);
    let logs_at_asking_step = logs.contains(&format!("{} · running at step 2", workflow.id));

    assert_eq!(
        (
            list_task["attention"].as_str(),
            list_run["reason"].as_str(),
            list_run["step"].as_str(),
            show_run["reason"].as_str(),
            show_run["step"].as_str(),
            logs_at_asking_step,
        ),
        (
            Some("parked"),
            Some("asking"),
            Some("step 2"),
            Some("asking"),
            Some("step 2"),
            true,
        ),
        "list={list_task}\nshow={shown}\nlogs={logs}"
    );
}

#[test]
fn show_and_logs_skip_snapshot_assembly_when_only_ended_runs_are_listed() {
    let env = Env::new();
    let root = env.project_root.clone();
    env.record(&root);
    config(&env, BTreeMap::from([("ended-task".into(), task(&root))]));

    let asking = seeded_runs::asking_agent(&env, &root);
    let store = env.store_for(&root);
    let latest = store.paths().latest_snapshot().unwrap();
    if latest.exists() {
        std::fs::remove_file(&latest).unwrap();
    }
    assert!(
        rimz::store::snapshot::read_fresh_latest(store.paths()).is_none(),
        "removing latest.json must force a checkpoint miss"
    );

    let fire = rimz::ids::FireId::new(&seed_task(&env, &task_key(&env, &root, "ended-task")));
    let ended = seeded_runs::ended(
        seeded_runs::record(
            "review",
            &root,
            seeded_runs::task_starter("ended-task", fire),
        ),
        Ending::Done {
            result: serde_json::Value::Null,
        },
    );
    seeded_runs::seed(store.paths(), &ended);
    let mut logged = record("ended-task", &root, LoopRunResult::Completed, 1);
    logged.run_id = Some(ended.id.to_string());
    write_loop_run_records(&env, &[logged]);
    seed_task_run(&env, "other-task", &root, Some(asking));

    let log = env.home_root.join("work.jsonl");
    let run = |args: &[&str]| {
        let output = env
            .rimz()
            .args(args)
            .env("RIMZ_TEST_WORK_LOG", &log)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let shown: serde_json::Value =
        serde_json::from_str(&run(&["loop", "show", "ended-task", "--json"])).unwrap();
    let logs = run(&["loop", "logs", "ended-task"]);
    assert_eq!(shown["workflow_runs"][0]["id"], json!(ended.id), "{shown}");
    assert_eq!(shown["workflow_runs"][0]["state"], "done", "{shown}");
    assert!(
        logs.contains(&format!("{} · done", ended.id)),
        "logs={logs}"
    );

    let rows: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let counts: Vec<_> = rows
        .iter()
        .map(|row| (row["command"].as_str(), row["snapshot_assemblies"].as_u64()))
        .collect();
    assert_eq!(
        counts,
        [(Some("loop show"), Some(0)), (Some("loop logs"), Some(0))],
        "{rows:?}"
    );
}

#[test]
fn loop_list_and_show_surface_refused_repo_rows_and_ignored_task_keys() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(
        &env.project_root,
        r#"[tiers]
fast = "claude"

[tasks.bad-row]
when = ["pr[x]=merged"]
args = ["true"]
timeout = "1m"

[tasks.sync]
cron = "0 * * * *"
args = ["true"]

[tasks.bad-prompt]
cron = "0 * * * *"
args = ["true"]
timeout = "1m"
prompt = "hi"

[tasks.bad-window]
when = ["window.5h.left>=50"]
repeat = true
args = ["true"]
timeout = "1m"

[tasks.shell-target]
cron = "0 * * * *"
kind = "shell"
target = "x"
args = ["true"]
timeout = "1m"

[tasks.alpha]
cron = "0 * * * *"
args = ["true"]
timeout = "1m"
expires = "2026-01-01T00:00:00Z"

[tasks.beta]
cron = "0 * * * *"
args = ["true"]
timeout = "1m"
dir = "/tmp"
"#,
    );

    let run = |args: &[&str]| {
        let output = env.rimz().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };

    for trusted in [false, true] {
        if trusted {
            loop_ok(&env, &["trust", "grant"]);
        }

        let (list_out, list_err) = run(&["loop", "list"]);
        for name in [
            "bad-row",
            "sync",
            "bad-prompt",
            "bad-window",
            "shell-target",
        ] {
            assert!(
                list_out.lines().any(|line| {
                    line.starts_with("✗ invalid")
                        && line.contains(name)
                        && line.contains("refused row")
                }),
                "trusted={trusted} missing refused row `{name}` in list stdout:\n{list_out}"
            );
        }
        assert!(
            list_err.contains("warning:")
                && list_err.contains("tasks.alpha.expires")
                && list_err.contains("tasks.beta.dir"),
            "trusted={trusted} list stderr:\n{list_err}"
        );
        assert!(
            !list_err.contains("tiers"),
            "trusted={trusted} list stderr must omit non-task ignored keys:\n{list_err}"
        );

        let (json_out, json_err) = run(&["loop", "list", "--json"]);
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        let top_keys: Vec<&str> = parsed
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(top_keys, ["rooms"], "trusted={trusted}: {parsed}");
        let room = &parsed["rooms"][0];
        let room_keys: Vec<&str> = room
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            room_keys,
            [
                "here",
                "open",
                "retired",
                "root",
                "spend_today_usd",
                "tasks"
            ],
            "trusted={trusted}: {room}"
        );
        let tasks = room["tasks"].as_array().unwrap();
        let bad = tasks
            .iter()
            .find(|row| row["name"] == "bad-row")
            .unwrap_or_else(|| panic!("missing bad-row in {parsed}"));
        assert_eq!(bad["attention"], "invalid", "trusted={trusted}: {bad}");
        assert_eq!(bad["section"], "needs_you", "trusted={trusted}: {bad}");
        assert_eq!(bad["trigger"], "refused row", "trusted={trusted}: {bad}");
        let sync = tasks
            .iter()
            .find(|row| row["name"] == "sync")
            .unwrap_or_else(|| panic!("missing sync in {parsed}"));
        assert_eq!(sync["attention"], "invalid", "trusted={trusted}: {sync}");
        assert_eq!(sync["section"], "needs_you", "trusted={trusted}: {sync}");
        assert_eq!(sync["trigger"], "refused row", "trusted={trusted}: {sync}");
        assert!(
            json_err.contains("warning:")
                && json_err.contains("tasks.alpha.expires")
                && json_err.contains("tasks.beta.dir")
                && !json_err.contains("tiers"),
            "trusted={trusted} list --json stderr:\n{json_err}"
        );

        let repo_advice =
            "edit the task in `.rimz/config.toml`, or rewrite it with `rimz loop add --project`";
        let machine_readd = "delete the task and re-add it with `rimz loop add`";

        let (bad_show_out, bad_show_err) = run(&["loop", "show", "bad-row"]);
        for (name, expected_detail) in [
            (
                "bad-row",
                "task `bad-row` must repeat: a repository cannot delete its own one-shot row; set `cron`, or `repeat = true` beside `when`",
            ),
            (
                "sync",
                "loop task `sync` is a shell row without `timeout`; set `timeout = \"2h\"`",
            ),
            ("bad-prompt", "`prompt` belongs to a delivery row"),
            (
                "bad-window",
                "schedule `bad-window` reads a provider window without `provider`; set `provider = \"<agent kind>\"`",
            ),
            (
                "shell-target",
                "loop task `shell-target` of kind `shell` sets `target`; a shell row runs `args` alone",
            ),
        ] {
            let show_out = if name == "bad-row" {
                bad_show_out.clone()
            } else {
                run(&["loop", "show", name]).0
            };
            let expected_message = format!(
                "invalid: loop task `{name}` is not a row this RimZ takes ({expected_detail}); {repo_advice}"
            );
            assert!(
                show_out.contains(&expected_message)
                    && show_out.contains("· ✗ invalid")
                    && !show_out.contains("next blocked · trust")
                    && !show_out.contains("enable here with"),
                "trusted={trusted} show {name} expected `{expected_message}` in stdout:\n{show_out}"
            );
            assert_eq!(
                show_out.matches(repo_advice).count(),
                1,
                "trusted={trusted} show {name} must carry repo advice once:\n{show_out}"
            );
            assert_eq!(
                show_out.matches("is not a row this RimZ takes").count(),
                1,
                "trusted={trusted} show {name} must not double-wrap refusal:\n{show_out}"
            );
            assert!(
                !show_out.contains(machine_readd) && !show_out.contains("re-add"),
                "trusted={trusted} show {name} must not carry machine re-add text:\n{show_out}"
            );
        }
        assert!(
            !list_out.contains(machine_readd) && !list_out.contains("re-add"),
            "trusted={trusted} list stdout must not carry machine re-add text:\n{list_out}"
        );
        assert!(
            !bad_show_err.contains("tasks.alpha.expires")
                && !bad_show_err.contains("tasks.beta.dir")
                && !bad_show_err.contains("tiers"),
            "trusted={trusted} show bad-row stderr should be scoped:\n{bad_show_err}"
        );

        let (_alpha_out, alpha_err) = run(&["loop", "show", "alpha"]);
        assert!(
            alpha_err.contains("warning:") && alpha_err.contains("tasks.alpha.expires"),
            "trusted={trusted} show alpha stderr:\n{alpha_err}"
        );
        assert!(
            !alpha_err.contains("tasks.beta.dir") && !alpha_err.contains("tiers"),
            "trusted={trusted} show alpha stderr must show alpha only:\n{alpha_err}"
        );

        let (alpha_json_out, alpha_json_err) = run(&["loop", "show", "alpha", "--json"]);
        let alpha_json: serde_json::Value = serde_json::from_str(&alpha_json_out).unwrap();
        assert_eq!(alpha_json["task"], "alpha", "{alpha_json}");
        assert!(
            alpha_json_err.contains("warning:")
                && alpha_json_err.contains("tasks.alpha.expires")
                && !alpha_json_err.contains("tasks.beta.dir"),
            "trusted={trusted} show alpha --json stderr:\n{alpha_json_err}"
        );
    }
}

#[test]
fn loop_list_and_show_escape_control_chars_in_refused_repo_task_name() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(
        &env.project_root,
        "[tasks.\"x\\u001b[2J\\nFAKE\"]\ncron = \"0 * * * *\"\nargs = [\"true\"]\ntimeout = \"1m\"\n",
    );

    let raw_name = "x\u{1b}[2J\nFAKE";
    let escaped = r"x\u{1b}[2J\nFAKE";

    let list = env
        .rimz()
        .args(["--color", "always", "loop", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list_out = String::from_utf8(list.stdout).unwrap();
    assert!(
        !list_out.contains("\u{1b}[2J"),
        "raw ESC sequence leaked into loop list:\n{list_out:?}"
    );
    assert!(
        !list_out.lines().any(|line| line.starts_with("FAKE")),
        "forged newline line leaked into loop list:\n{list_out}"
    );
    assert!(
        list_out.contains(escaped),
        "loop list missing escaped task name:\n{list_out}"
    );
    assert!(
        list_out.lines().any(|line| {
            let plain = anstream::adapter::strip_str(line).to_string();
            plain.starts_with("✗ invalid")
                && plain.contains(escaped)
                && plain.contains("refused row")
        }),
        "loop list missing invalid row for escaped task name:\n{list_out}"
    );

    let show = env
        .rimz()
        .args(["--color", "always", "loop", "show", raw_name])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let show_out = String::from_utf8(show.stdout).unwrap();
    assert!(
        !show_out.contains("\u{1b}[2J"),
        "raw ESC sequence leaked into loop show:\n{show_out:?}"
    );
    assert!(
        !show_out.lines().any(|line| line.starts_with("FAKE")),
        "forged newline line leaked into loop show:\n{show_out}"
    );
    let headline = show_out.lines().next().unwrap_or_default();
    assert!(
        headline.contains(escaped)
            && headline.contains("✗ invalid")
            && show_out.contains("✗ invalid:"),
        "loop show headline missing escaped task name:\n{show_out}"
    );
}
