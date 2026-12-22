use std::path::PathBuf;

use clap::Parser;
use jiff::Timestamp;

use super::*;
use rimz::launcher::stop::prepare_children_for_stop;

fn address_context() -> rimz::address::AddressContext {
    rimz::address::AddressContext {
        channel: None,
        origin: rimz::address::ChannelOrigin::Stamped,
    }
}

#[derive(Debug, Parser)]
struct Harness {
    #[command(flatten)]
    args: SubagentsArgs,
}

#[test]
fn added_directories_are_accepted_in_both_launch_forms_and_fanout() {
    let actual = [false, true].map(|explicit| {
        let mut argv = vec!["subagents"];
        if explicit {
            argv.push("launch");
        }
        argv.extend(["claude", "Task", "--add-dir", "/one", "--add-dir", "/two"]);
        Harness::try_parse_from(argv).is_ok()
    });
    let task = serde_json::from_str::<FanoutTask>(
        r#"{"profile":"claude","prompt":"Task","add_dirs":["/one","/two"]}"#,
    );
    assert_eq!((actual, task.is_ok()), ([true, true], true), "{task:?}");
}

#[test]
fn tier_flag_and_fanout_field_are_accepted() {
    let parsed = Harness::try_parse_from(["subagents", "claude", "Task", "--tier", "senior"]);
    assert!(parsed.is_ok(), "{parsed:?}");
    assert!(
        Harness::try_parse_from([
            "subagents",
            "claude",
            "Task",
            "--tier",
            "senior",
            "--model",
            "opus"
        ])
        .is_err()
    );
    let task = serde_json::from_str::<FanoutTask>(
        r#"{"profile":"claude","prompt":"Task","tier":"senior"}"#,
    );
    assert!(task.is_ok(), "{task:?}");
}

#[test]
fn empty_directory_is_accepted_in_both_launch_forms_and_fanout() {
    let actual = [false, true].map(|explicit| {
        let mut argv = vec!["subagents"];
        if explicit {
            argv.push("launch");
        }
        argv.extend(["claude", "Task", "--cwd", "/target", "--empty-dir"]);
        Harness::try_parse_from(argv).is_ok()
    });
    let task = serde_json::from_str::<FanoutTask>(
        r#"{"profile":"claude","prompt":"Task","cwd":"/target","empty_dir":true}"#,
    );
    assert_eq!((actual, task.is_ok()), ([true, true], true), "{task:?}");
}

#[derive(Debug, Parser)]
struct AgentsHarness {
    #[command(flatten)]
    args: agents_cmd::AgentsArgs,
}

fn parse(argv: &[&str]) -> SubagentsArgs {
    Harness::try_parse_from(argv)
        .expect("parse subagents command")
        .args
}

#[test]
fn detach_refuses_every_launch_form_with_a_peer_run_pointer() {
    for argv in [
        &["subagents", "--detach"][..],
        &["subagents", "claude", "Task", "--detach", "--keep"],
        &["subagents", "launch", "claude", "Task", "--detach"],
        &["subagents", "launch", "--detach"],
        &["subagents", "fanout", "--detach"],
        &["subagents", "fanout", "--detach", "--wait"],
    ] {
        let error = reject_detach(&parse(argv)).expect_err("refuse the retired flag");
        assert!(error.downcast_ref::<UsageError>().is_some(), "{argv:?}");
        assert_eq!(
            error.to_string(),
            "--detach was removed from `rimz subagents`: a subagent ends with its parent. For a run that outlives you, launch a peer: `rimz agents <spec> \"<prompt>\" --stay false --report=false`",
            "{argv:?}"
        );
    }
    for argv in [
        &["subagents", "claude", "Task"][..],
        &["subagents", "fanout", "--wait"],
    ] {
        reject_detach(&parse(argv)).expect("ordinary launch");
    }
}

#[test]
fn prompt_flag_carries_hyphen_text_and_respects_conflicts() {
    use clap::error::ErrorKind;

    let mut failures = Vec::new();
    for verb in [false, true] {
        for prompt in [
            "-x",
            "--dry-run first",
            "- bullet",
            "--model",
            "-h",
            "--help",
        ] {
            for form in [
                vec!["--prompt".to_owned(), prompt.to_owned()],
                vec![format!("--prompt={prompt}")],
            ] {
                let mut argv = vec!["rimz".to_owned()];
                if verb {
                    argv.push("launch".to_owned());
                }
                argv.extend(["claude".to_owned(), "--model".to_owned(), "opus".to_owned()]);
                argv.extend(form);
                argv.extend(["--".to_owned(), "--extra".to_owned()]);
                match Harness::try_parse_from(&argv) {
                    Ok(parsed) => {
                        let launch_args = match parsed.args.command {
                            Some(SubagentsSubcmd::Launch(args)) => args.launch,
                            None => parsed.args.launch,
                            other => {
                                failures.push(format!("{argv:?}: unexpected {other:?}"));
                                continue;
                            }
                        };
                        match launch_args.into_agent_launch() {
                            Ok(launch) => {
                                if launch.prompt() != Some(prompt)
                                    || launch.overrides.model.as_deref() != Some("opus")
                                    || launch.overrides.passthrough != ["--extra"]
                                {
                                    failures.push(format!(
                                        "{argv:?}: got prompt={:?} model={:?} passthrough={:?}",
                                        launch.prompt(),
                                        launch.overrides.model,
                                        launch.overrides.passthrough,
                                    ));
                                }
                            }
                            Err(err) => {
                                failures.push(format!("{argv:?}: into_agent_launch: {err}"))
                            }
                        }
                    }
                    Err(err) => failures.push(format!("{argv:?}: parse failed: {err}")),
                }
            }
        }
    }
    for conflict in [
        &["rimz", "claude", "--prompt", "hi", "pos"][..],
        &["rimz", "claude", "pos", "--prompt", "hi"],
        &["rimz", "launch", "claude", "--prompt", "hi", "pos"],
        &["rimz", "claude", "--prompt-file", "p.md", "--prompt", "hi"],
        &["rimz", "claude", "--prompt", "hi", "--prompt-file", "p.md"],
    ] {
        match Harness::try_parse_from(conflict) {
            Err(err) if err.kind() == ErrorKind::ArgumentConflict => {}
            other => failures.push(format!(
                "{conflict:?}: expected ArgumentConflict, got {other:?}"
            )),
        }
    }
    match Harness::try_parse_from(["rimz", "claude", "--prompt", "   "]) {
        Ok(parsed) => match parsed.args.launch.into_agent_launch() {
            Err(err) => {
                let text = err.to_string();
                if !text.contains("--prompt") {
                    failures.push(format!("blank --prompt error should name --prompt: {text}"));
                }
            }
            Ok(_) => failures.push("blank --prompt should be refused".to_owned()),
        },
        Err(err) => failures.push(format!("blank --prompt failed parse: {err}")),
    }
    match Harness::try_parse_from(["rimz", "claude", "--wait", "--prompt", "5m"]) {
        Ok(parsed) => match parsed.args.launch.into_agent_launch() {
            Ok(launch) => {
                if launch.prompt() != Some("5m") {
                    failures.push(format!("--wait --prompt 5m got {:?}", launch.prompt()));
                }
            }
            Err(err) => failures.push(format!("--wait --prompt 5m refused: {err}")),
        },
        Err(err) => failures.push(format!("--wait --prompt 5m failed parse: {err}")),
    }
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn launch_refuses_unescaped_hyphen_prompt_and_keeps_passthrough() {
    for verb in [false, true] {
        for prompt in ["--dry-run first", "-x"] {
            for tail in [
                vec!["claude", "--model", "opus", prompt],
                vec!["claude", prompt, "--model", "opus"],
            ] {
                let mut argv = vec!["rimz"];
                if verb {
                    argv.push("launch");
                }
                argv.extend(tail);
                let err = Harness::try_parse_from(&argv).expect_err("hyphen prompt requires flag");
                assert_eq!(
                    err.kind(),
                    clap::error::ErrorKind::UnknownArgument,
                    "{argv:?}"
                );
            }
        }
        for tail in [
            vec!["claude", "--model", "opus", "plain prompt"],
            vec!["claude", "plain prompt", "--model", "opus"],
        ] {
            let mut argv = vec!["rimz"];
            if verb {
                argv.push("launch");
            }
            argv.extend(tail);
            let args = parse(&argv);
            let launch = if verb {
                let Some(SubagentsSubcmd::Launch(args)) = args.command else {
                    panic!("launch verb");
                };
                args.launch
            } else {
                args.launch
            };
            assert_eq!(launch.profile.as_deref(), Some("claude"));
            assert_eq!(launch.prompt.as_deref(), Some("plain prompt"));
            assert_eq!(launch.model.as_deref(), Some("opus"));
        }
    }
    for prompt in ["--model", "-h", "--help"] {
        let args = parse(&["rimz", "claude", "--", prompt]);
        assert!(args.launch.prompt.is_none());
        assert_eq!(args.launch.passthrough, [prompt]);
    }
}

#[test]
fn launch_implies_supervised_background_defaults() {
    let args = parse(&[
        "rimz",
        "claude",
        "review this",
        "--effort",
        "high",
        "--fast",
        "--isolation",
        "scoped",
    ]);
    let launch = args.launch.into_agent_launch().expect("launch payload");
    assert!(launch.self_cleanup_on_completion);
    let agents = AgentsHarness::try_parse_from([
        "rimz",
        "claude",
        "review this",
        "--effort",
        "high",
        "--fast",
        "--isolation",
        "scoped",
        "-p",
        "--bg",
    ])
    .expect("parse equivalent agents launch")
    .args;
    let mut agents = agents;
    agents.launch.self_cleanup_on_completion = true;
    assert!(launch.subagent);
    assert_eq!(launch.prompt(), Some("review this"));
    agents.launch.subagent = true;
    assert_eq!(launch, agents.launch);
}

#[test]
fn waited_launch_still_desugars_to_a_background_run() {
    let args = parse(&["rimz", "claude", "review this", "--wait"]);
    assert_eq!(args.launch.wait, Some(None));
    let launch = args.launch.into_agent_launch().expect("launch payload");
    let agents = AgentsHarness::try_parse_from(["rimz", "claude", "review this", "-p", "--bg"])
        .expect("parse equivalent agents launch")
        .args;
    let mut agents = agents;
    agents.launch.self_cleanup_on_completion = true;
    assert!(launch.subagent);
    assert_eq!(launch.prompt(), Some("review this"));
    agents.launch.subagent = true;
    assert_eq!(launch, agents.launch);
}

#[test]
fn wait_uses_an_optional_equals_duration() {
    let args = parse(&["rimz", "claude", "review this", "--wait=5m"]);
    assert_eq!(args.launch.wait, Some(Some(Duration::from_secs(5 * 60))));
    assert!(Harness::try_parse_from(["rimz", "claude", "review this", "--wait", "5m"]).is_err());

    let swallowed = parse(&["rimz", "claude", "--wait", "5m"]);
    assert_eq!(swallowed.launch.prompt.as_deref(), Some("5m"));
    let error = swallowed
        .launch
        .into_agent_launch()
        .expect_err("space-form duration must not become the prompt");
    assert!(error.to_string().contains("did you mean `--wait=5m`?"));
}

#[test]
fn waited_single_launch_accepts_json_in_both_forms() {
    let bare = parse(&["rimz", "claude", "review this", "--wait", "--json"]);
    assert_eq!(bare.launch.wait, Some(None));
    assert!(bare.json);

    let explicit = parse(&[
        "rimz",
        "launch",
        "claude",
        "review this",
        "--wait",
        "--json",
    ]);
    let Some(SubagentsSubcmd::Launch(explicit)) = explicit.command else {
        panic!("explicit launch");
    };
    assert_eq!(explicit.launch.wait, Some(None));
    assert!(explicit.json);
}

#[test]
fn fanout_task_matches_the_single_launch_surface() {
    let single = parse(&[
        "rimz",
        "claude",
        "review this",
        "--cwd",
        "/tmp/clean",
        "--empty-dir",
        "--add-dir",
        "/one",
        "--add-dir",
        "/two",
    ]);
    assert_eq!(
        single.launch.add_dirs,
        [PathBuf::from("/one"), PathBuf::from("/two")]
    );
    assert_eq!(
        single.launch.cwd.as_deref(),
        Some(std::path::Path::new("/tmp/clean"))
    );
    assert!(single.launch.empty_dir);
    let fanout = parse(&[
        "rimz",
        "fanout",
        "tasks.json",
        "--timeout",
        "10m",
        "--keep",
        "--wait=2m",
        "--json",
    ]);
    let Some(SubagentsSubcmd::Fanout(fanout)) = fanout.command else {
        panic!("fanout command");
    };
    assert_eq!(fanout.file, Some(PathBuf::from("tasks.json")));
    assert_eq!(fanout.wait, Some(Some(Duration::from_secs(2 * 60))));
    assert!(fanout.json);
    let launches = parse_fanout_launches(
        r#"[{
            "profile": "claude",
            "prompt": "review this",
            "cwd": "/tmp/clean",
            "add_dirs": ["/one", "/two"],
            "empty_dir": true,
            "model": "opus",
            "harness": "claude",
            "effort": "high",
            "fast": true,
            "timeout": "5m",
            "max_turns": 4,
            "description": "checks auth"
        }]"#,
        &fanout,
    )
    .expect("fanout launch");
    let agents = AgentsHarness::try_parse_from([
        "rimz",
        "claude",
        "review this",
        "--cwd",
        "/tmp/clean",
        "--model",
        "opus",
        "--harness",
        "claude",
        "--effort",
        "high",
        "--fast",
        "--timeout",
        "5m",
        "--max-turns",
        "4",
        "--description",
        "checks auth",
        "--keep",
        "-p",
        "--bg",
    ])
    .expect("parse equivalent agents launch")
    .args;
    let mut agents = agents;
    agents.launch.self_cleanup_on_completion = true;
    agents.launch.add_dirs = vec!["/one".into(), "/two".into()];
    agents.launch.empty_dir = true;
    assert!(launches[0].subagent);
    assert_eq!(launches[0].prompt(), Some("review this"));
    agents.launch.subagent = true;
    assert_eq!(launches, vec![agents.launch]);
}

#[test]
fn fanout_validates_the_whole_task_list_before_launch() {
    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout command");
    };

    let empty = parse_fanout_launches("[]", &fanout).expect_err("empty task list");
    assert!(empty.to_string().contains("at least one task"));

    let missing_prompt =
        parse_fanout_launches(r#"[{"profile":"codex"}]"#, &fanout).expect_err("missing prompt");
    assert!(format!("{missing_prompt:#}").contains("task 1"));
    assert!(format!("{missing_prompt:#}").contains("prompt from the parent"));

    let conflicting_prompt = parse_fanout_launches(
        r#"[{"profile":"codex","prompt":"inline","prompt_file":"prompt.md"}]"#,
        &fanout,
    )
    .expect_err("conflicting prompt sources");
    assert!(format!("{conflicting_prompt:#}").contains("both `prompt` and `prompt_file`"));
}

#[test]
fn deadline_task_values_win_over_fanout_flags_and_unset_stays_unset() {
    let Some(SubagentsSubcmd::Fanout(flagged)) = parse(&[
        "rimz",
        "fanout",
        "--timeout",
        "10m",
        "--warn",
        "6m,3m",
        "--grace",
        "2m",
    ])
    .command
    else {
        panic!("fanout")
    };
    let task = parse_fanout_launches(
        r#"[{"profile":"codex","prompt":"one","timeout":"5m","warn":["1m"],"grace":"1m"}]"#,
        &flagged,
    )
    .unwrap();
    assert_eq!(task[0].timeout, Some(Duration::from_secs(300)));
    assert_eq!(task[0].warn, Some(vec![Duration::from_secs(60)]));
    assert_eq!(task[0].grace, Some(Duration::from_secs(60)));
    let flag = parse_fanout_launches(r#"[{"profile":"codex","prompt":"one"}]"#, &flagged).unwrap();
    assert_eq!(flag[0].timeout, Some(Duration::from_secs(600)));
    assert_eq!(
        flag[0].warn,
        Some(vec![Duration::from_secs(360), Duration::from_secs(180)])
    );
    assert_eq!(flag[0].grace, Some(Duration::from_secs(120)));
    let Some(SubagentsSubcmd::Fanout(unflagged)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout")
    };
    // Unset reaches the launcher as unset, where the definition and
    // `[agents.subagents]` fill it.
    let unset =
        parse_fanout_launches(r#"[{"profile":"codex","prompt":"one"}]"#, &unflagged).unwrap();
    assert_eq!(
        (unset[0].timeout, unset[0].warn.clone(), unset[0].grace),
        (None, None, None)
    );
    let disabled = parse_fanout_launches(
        r#"[{"profile":"codex","prompt":"one","warn":[],"grace":"0s"}]"#,
        &flagged,
    )
    .unwrap();
    assert_eq!(disabled[0].warn, Some(Vec::new()));
    assert_eq!(disabled[0].grace, Some(Duration::ZERO));
    let Some(SubagentsSubcmd::Fanout(disabled)) =
        parse(&["rimz", "fanout", "--warn", "none", "--grace", "0s"]).command
    else {
        panic!("fanout")
    };
    let disabled =
        parse_fanout_launches(r#"[{"profile":"codex","prompt":"one"}]"#, &disabled).unwrap();
    assert_eq!(disabled[0].warn, Some(Vec::new()));
    assert_eq!(disabled[0].grace, Some(Duration::ZERO));
}

#[test]
fn ladder_flags_reach_the_launch_as_given() {
    let launch = parse(&[
        "rimz",
        "claude",
        "task",
        "--timeout",
        "5m",
        "--warn",
        "0s,5m,6m,3m,1m,3m",
        "--grace",
        "0s",
    ])
    .launch
    .into_agent_launch()
    .unwrap();
    assert_eq!(launch.timeout, Some(Duration::from_secs(300)));
    assert_eq!(
        launch.warn,
        Some(
            [0, 300, 360, 180, 60, 180]
                .map(Duration::from_secs)
                .to_vec()
        )
    );
    assert_eq!(launch.grace, Some(Duration::ZERO));
    assert!(
        AgentsHarness::try_parse_from(["rimz", "claude", "task", "-p", "--warn", "1m"]).is_err()
    );
    assert!(
        AgentsHarness::try_parse_from(["rimz", "claude", "task", "-p", "--grace", "1m"]).is_err()
    );
}

#[test]
fn invalid_deadline_durations_fail_before_any_launch() {
    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout")
    };
    for invalid in [
        r#""grace":"0""#,
        r#""warn":["bad"]"#,
        r#""timeout":"1h30m""#,
    ] {
        let tasks = format!(
            r#"[{{"profile":"codex","prompt":"one"}},{{"profile":"codex","prompt":"two",{invalid}}}]"#
        );
        let result = parse_fanout_launches(&tasks, &fanout);
        assert!(result.is_err(), "{invalid}");
        assert!(format!("{:#}", result.unwrap_err()).contains("task 2"));
    }
}

#[test]
fn caller_chosen_subagent_names_are_rejected() {
    assert!(Harness::try_parse_from(["rimz", "claude", "review this", "-n", "auth"]).is_err());

    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout command");
    };
    let error = parse_fanout_launches(
        r#"[{"profile":"codex","prompt":"one","name":"auth"}]"#,
        &fanout,
    )
    .expect_err("caller-chosen fanout name");
    assert!(format!("{error:#}").contains("unknown field `name`"));
}

#[test]
fn fanout_rejects_the_retired_spec_key() {
    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout command");
    };
    let error = parse_fanout_launches(r#"[{"spec":"codex","prompt":"one"}]"#, &fanout)
        .expect_err("retired spec key");
    let error = format!("{error:#}");

    assert!(error.contains("unknown field `spec`"));
    assert!(error.contains("`profile`"));
}

#[test]
fn unattended_launch_flags_are_rejected() {
    for args in [
        &["rimz", "claude", "review this", "--ask"][..],
        &["rimz", "claude", "review this", "--budget", "5"],
    ] {
        assert!(
            Harness::try_parse_from(args).is_err(),
            "{args:?} must not be accepted"
        );
    }
}

#[test]
fn yolo_launch_flag_maps_to_the_supervised_permission_override() {
    for verb in [false, true] {
        let mut argv = vec!["rimz"];
        if verb {
            argv.push("launch");
        }
        argv.extend(["codex", "work", "--yolo", "--", "--search"]);
        let parsed = Harness::try_parse_from(argv);
        assert!(
            parsed.is_ok(),
            "--yolo must parse before passthrough: {parsed:?}"
        );
        let args = parsed.unwrap().args;
        let launch = match args.command {
            Some(SubagentsSubcmd::Launch(args)) => args.launch,
            None => args.launch,
            _ => panic!("launch command"),
        }
        .into_agent_launch()
        .unwrap();
        assert!(launch.overrides.yolo);
        assert!(!launch.overrides.ask);
        assert_eq!(launch.overrides.passthrough, ["--search"]);
    }
    let launch = parse(&["rimz", "codex", "work", "--", "--yolo"])
        .launch
        .into_agent_launch()
        .unwrap();
    assert!(!launch.overrides.yolo);
    assert_eq!(launch.overrides.passthrough, ["--yolo"]);
    assert!(Harness::try_parse_from(["rimz", "fanout", "--yolo"]).is_err());
    assert!(
        serde_json::from_str::<FanoutTask>(r#"{"profile":"codex","prompt":"work","yolo":true}"#)
            .is_err()
    );
}

#[test]
fn prompt_files_resolve_for_single_launch_and_fanout() {
    let dir = tempfile::tempdir().expect("prompt tempdir");
    let prompt_path = dir.path().join("review.md");
    std::fs::write(&prompt_path, "review the parser\n").expect("write prompt");
    let prompt_path = prompt_path.to_string_lossy();

    let args = parse(&["rimz", "codex", "--prompt-file", &prompt_path]);
    let launch = args.launch.into_agent_launch().expect("file-backed launch");
    assert_eq!(launch.prompt(), Some("review the parser"));

    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout command");
    };
    let raw = format!(
        r#"[{{"profile":"codex","prompt_file":{}}}]"#,
        serde_json::to_string(prompt_path.as_ref()).expect("json path")
    );
    let launches = parse_fanout_launches(&raw, &fanout).expect("file-backed fanout");
    assert_eq!(launches[0].prompt(), Some("review the parser"));

    assert!(
        Harness::try_parse_from([
            "rimz",
            "codex",
            "inline prompt",
            "--prompt-file",
            prompt_path.as_ref(),
        ])
        .is_err()
    );
}

#[test]
fn subagent_reports_exclude_agent_profiles_and_built_in_kinds() {
    let mut config = rimz::config::MachineConfig::default();
    config.agents.profiles.0.insert(
        "agent-only".to_owned(),
        rimz::config::Profile {
            empty_dir: None,
            allowed_tools: None,
            variant: None,
            definition: None,
            kind_defaults: false,
            kind_base: false,
            built_in_base: false,
            base_native_wins: Vec::new(),
            tools: None,
            auto_compact_default: None,
            model_tier: None,
            tier_stamp: None,
            isolation: None,
            auto_compact: None,
            agent: "claude".to_owned(),
            description: None,
            subagents: None,
            model_reminder: None,
            keep_warm: None,
            headroom: None,
            idle_compact: None,
            smart_compact: None,
            mode: None,
            model: None,
            inherit_model: false,
            effort: None,
            fast: None,
            code_mode: None,
            budget: None,
            timeout: None,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            env: Default::default(),
        },
    );
    config.subagents.profiles.0.insert(
        "planner".to_owned(),
        rimz::config::Profile {
            empty_dir: None,
            allowed_tools: None,
            variant: None,
            definition: None,
            kind_defaults: false,
            kind_base: false,
            built_in_base: false,
            base_native_wins: Vec::new(),
            tools: None,
            auto_compact_default: None,
            model_tier: None,
            tier_stamp: None,
            isolation: None,
            auto_compact: None,
            agent: "claude".to_owned(),
            description: Some("Plans supervised work".to_owned()),
            subagents: None,
            model_reminder: None,
            keep_warm: None,
            headroom: None,
            idle_compact: None,
            smart_compact: None,
            mode: None,
            model: Some("fable".to_owned()),
            inherit_model: false,
            effort: Some("high".to_owned()),
            fast: None,
            code_mode: None,
            budget: None,
            timeout: None,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            env: Default::default(),
        },
    );
    config.subagents.profiles.0.insert(
        "claude".to_owned(),
        rimz::config::Profile {
            empty_dir: None,
            allowed_tools: None,
            variant: None,
            definition: None,
            kind_defaults: false,
            kind_base: false,
            built_in_base: false,
            base_native_wins: Vec::new(),
            tools: None,
            auto_compact_default: None,
            model_tier: None,
            tier_stamp: None,
            isolation: None,
            auto_compact: None,
            agent: "claude".to_owned(),
            description: None,
            subagents: None,
            model_reminder: None,
            keep_warm: None,
            headroom: None,
            idle_compact: None,
            smart_compact: None,
            mode: None,
            model: None,
            inherit_model: false,
            effort: None,
            fast: None,
            code_mode: None,
            budget: None,
            timeout: None,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            env: Default::default(),
        },
    );

    let catalog = rimz::harness::subagent_policy::catalog(
        None,
        None,
        rimz::config::effective::ProfileScope::Agents,
        &config.agents.profiles,
        &config.subagents.profiles,
        |_| false,
        |_| false,
    );
    let profiles = crate::cli::profile_report::subagent_reports(
        catalog,
        &config.subagents.profiles,
        &rimz::config::AgentSpecSources::default(),
    );

    assert!(!profiles.iter().any(|entry| entry.source == "kind"));
    assert!(profiles.iter().any(|entry| {
        entry.name == "planner"
            && entry.source == "profile"
            && entry.harness.as_deref() == Some("claude")
            && entry.model.as_deref() == Some("fable")
            && entry.effort.as_deref() == Some("high")
            && entry.description.as_deref() == Some("Plans supervised work")
    }));
    assert!(!profiles.iter().any(|entry| entry.name == "agent-only"));
    assert_eq!(
        profiles
            .iter()
            .filter(|entry| entry.name == "claude")
            .count(),
        1
    );
    assert!(
        profiles
            .iter()
            .any(|entry| entry.name == "claude" && entry.source == "profile")
    );
}

#[test]
fn launch_requires_parent_prompt() {
    let args = parse(&["rimz", "claude"]);
    let error = args.launch.into_agent_launch().expect_err("missing prompt");
    assert!(error.to_string().contains("prompt from the parent"));
}

#[test]
fn list_and_profiles_are_the_user_shell_subcommands() {
    let error = require_agent_caller(false).expect_err("human caller");
    assert!(error.to_string().contains("rimz subagents list"));
    assert!(error.to_string().contains("rimz agents <spec>"));

    for argv in [
        &["rimz", "launch", "codex", "review"][..],
        &["rimz", "fanout"],
        &["rimz", "wait"],
        &["rimz", "stop", "--all"],
    ] {
        let args = parse(argv);
        assert!(command_is_agent_only(&args), "{argv:?}");
    }
    for argv in [
        &["rimz", "list"][..],
        &["rimz", "list", "--json"],
        &["rimz"],
        &["rimz", ""],
        &["rimz", " \t", "--json"],
        &["rimz", "--detach"],
    ] {
        let args = parse(argv);
        assert!(!command_is_agent_only(&args), "{argv:?}");
    }
    let args = parse(&["rimz", "profiles", "--path"]);
    assert!(!command_is_agent_only(&args));
    assert!(matches!(
        args.command,
        Some(SubagentsSubcmd::Profiles {
            json: false,
            path: true
        })
    ));
    for command in ["specs", "types"] {
        let args = parse(&["rimz", command]);
        assert!(args.command.is_none());
        assert_eq!(args.launch.profile.as_deref(), Some(command));
        assert!(command_is_agent_only(&args));
    }
}

#[test]
fn bare_wait_lists_the_children_instead_of_joining() {
    let mut finished =
        rimz::agents::AgentState::stub("codex", "finished", rimz::agents::AgentStatus::Success);
    finished.name = Some("swift-otter".to_owned());
    finished.ended_at = Some(Timestamp::now());
    let mut running =
        rimz::agents::AgentState::stub("codex", "running", rimz::agents::AgentStatus::Running);
    running.name = Some("bright-owl".to_owned());
    let mut untracked =
        rimz::agents::AgentState::stub("claude", "interactive", rimz::agents::AgentStatus::Idle);
    untracked.name = None;
    let children = vec![&finished, &running, &untracked];

    assert_eq!(
        wait_references(&children, &[], &address_context())
            .expect_err("names required")
            .to_string(),
        "`rimz subagents wait` needs at least one child name; this agent's subagents: swift-otter, bright-owl, interactive (see `rimz subagents list`)"
    );
    assert_eq!(
        wait_references(&[], &[], &address_context())
            .expect_err("no children")
            .to_string(),
        "this agent has no supervised subagents to wait for"
    );
    assert_eq!(
        wait_references(&children, &["bright-owl".into()], &address_context()).expect("named join"),
        vec![("bright-owl".to_owned(), "bright-owl".to_owned())]
    );
}

#[test]
fn stop_preparation_stamps_entire_selected_fleet_before_cancellation() {
    let dir = tempfile::tempdir().expect("state tempdir");
    let workspace_id = rimz::WorkspaceId::from_project_root(dir.path());
    let state =
        rimz::disk::paths::StatePaths::under(workspace_id.clone(), &dir.path().join("state"))
            .expect("state paths");
    let runtime =
        rimz::disk::paths::RuntimePaths::under(workspace_id.clone(), &dir.path().join("runtime"))
            .expect("runtime paths");
    let store = rimz::Store::open(state, runtime).expect("store");
    let mut first =
        rimz::agents::AgentState::stub("codex", "first", rimz::agents::AgentStatus::Running);
    first.name = Some("first".to_owned());
    let mut second =
        rimz::agents::AgentState::stub("codex", "second", rimz::agents::AgentStatus::Success);
    second.name = Some("second".to_owned());
    let runs = [
        ("first", &first, rimz::store::run::RunStatus::Running),
        ("second", &second, rimz::store::run::RunStatus::Completed),
    ]
    .map(|(name, child, status)| {
        let mut run = rimz::store::run::RunRecord::new(
            workspace_id.clone(),
            child.kind.clone(),
            rimz::agents::PermissionMode::Auto,
            format!("{name} task"),
            dir.path().to_path_buf(),
        );
        run.agent_id = Some(child.agent_id.clone());
        run.agent_name = child.name.clone();
        run.status = status;
        rimz::harness::run::create(store.paths(), &run).expect("create run");
        run
    });

    let (prepared, errors) =
        prepare_children_for_stop(&store, "stop-test", &runs, vec![&first, &second]);

    assert!(errors.is_empty());
    assert_eq!(prepared, vec![&first, &second]);
    for run in &runs {
        let stored = rimz::harness::run::load(store.paths(), &run.run_id).expect("load run");
        assert!(
            stored.joined_at.is_some(),
            "{} was not dismissed",
            run.prompt
        );
    }
    rimz::harness::run::cancel(store.paths(), store.runtime_paths(), &runs[0].run_id)
        .expect("cancel first");
    assert!(
        rimz::harness::run::load(store.paths(), &runs[1].run_id)
            .expect("load second")
            .joined_at
            .is_some(),
        "the settled sibling must already be dismissed when cancellation begins"
    );
}

#[test]
fn child_reports_name_each_parent_and_channel() {
    let mut planner =
        rimz::agents::AgentState::stub("claude", "planner", rimz::agents::AgentStatus::Idle);
    planner.name = Some("planner".to_owned());
    planner.name_explicit = true;
    rimz::testkit::set_lane(&mut planner, "feat-x");
    let mut coder =
        rimz::agents::AgentState::stub("codex", "coder", rimz::agents::AgentStatus::Idle);
    coder.name = Some("coder".to_owned());
    coder.name_explicit = true;
    rimz::testkit::set_lane(&mut coder, "feat-x");
    let mut first =
        rimz::agents::AgentState::stub("codex", "child-a", rimz::agents::AgentStatus::Success);
    first.name = Some("swift-otter".to_owned());
    first.parent_agent_id = Some(planner.agent_id.clone());
    first.parent_agent_kind = Some(planner.kind.clone());
    first.launch_depth = Some(1);
    rimz::testkit::set_lane(&mut first, "feat-x");
    first.pending_waits.push(rimz::agents::PendingWait {
        class: rimz::agents::PendingWaitClass::Working,
        name: "wait-command".to_owned(),
        trigger: rimz::agents::PendingWaitTrigger::Command {
            command: "cargo test".to_owned(),
            label: None,
        },
        armed_at: None,
    });
    let mut second =
        rimz::agents::AgentState::stub("claude", "child-b", rimz::agents::AgentStatus::Running);
    second.name = Some("bright-owl".to_owned());
    second.parent_agent_id = Some(coder.agent_id.clone());
    second.parent_agent_kind = Some(coder.kind.clone());
    second.launch_depth = Some(1);
    rimz::testkit::set_lane(&mut second, "feat-x");
    let mut orphan = second.clone();
    orphan.agent_id = "child-orphan".into();
    orphan.parent_agent_id = Some("missing-parent".into());
    let mut run = rimz::store::run::RunRecord::new(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/subagent-list")),
        first.kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "review".to_owned(),
        PathBuf::from("/tmp/subagent-list"),
    );
    run.agent_id = Some(first.agent_id.clone());
    run.status = rimz::store::run::RunStatus::Completed;
    let agents = [planner, coder, first, second, orphan];

    let reports = reports_for(
        &rimz::agents::ParkDemotion::default(),
        &agents,
        &[run],
        Timestamp::now(),
    );

    assert_eq!(reports[0].parent, "@planner");
    assert_eq!(reports[1].parent, "@coder");
    assert_eq!(reports[2].parent, "@missing-parent");
    assert_eq!(reports[0].channel.as_deref(), Some("feat-x"));
    assert_eq!(reports[0].run_status.as_deref(), Some("completed"));
    assert_eq!(reports[0].status, "running");
    assert!(reports[1].run_status.is_none());
    let value = serde_json::to_value(&reports[0]).expect("serialize child report");
    assert_eq!(value["parent"], "@planner");
    assert_eq!(value["channel"], "feat-x");
}

#[test]
fn child_report_json_includes_parent_and_omits_an_unknown_channel() {
    let report = ChildReport {
        name: "swift-otter".to_owned(),
        agent_name: Some("swift-otter".to_owned()),
        handle: "@swift-otter".to_owned(),
        parent: "@planner".to_owned(),
        channel: None,
        kind: "codex".to_owned(),
        status: "running".to_owned(),
        description: None,
        turn_error: None,
        turn_error_label: None,
        run_id: None,
        run_status: None,
        cancel_reason: None,
        started_at: None,
        elapsed_secs: None,
        row: serde_json::Map::new(),
    };

    let value = report.json().expect("serialize child report");

    assert_eq!(value["parent"], "@planner");
    assert!(value.get("channel").is_none());
    assert!(value.get("turn_error").is_none());
}

#[test]
fn a_nameless_child_shows_a_dash_in_the_name_column() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut child = AgentState::stub("claude", "child", rimz::agents::AgentStatus::Running);
    child.name = None;
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    let report = reports_for(
        &rimz::agents::ParkDemotion::default(),
        std::slice::from_ref(&child),
        &[],
        now,
    )
    .remove(0);

    assert_eq!(
        report.name,
        child.agent_id.to_string(),
        "JSON keeps its fallback"
    );
    assert_eq!(report.agent_name, None);
    assert_eq!(
        rimz::address::name_column(&report.handle, report.agent_name.as_deref()),
        "-"
    );
}

#[test]
fn child_report_json_carries_the_rows_effort() {
    let at = Timestamp::from_second(1_700_000_000).expect("valid timestamp");
    let planner =
        rimz::agents::AgentState::stub("claude", "planner", rimz::agents::AgentStatus::Idle);
    let mut child = launched_child(&planner, "thinker");
    child.effort = Some("xhigh".to_owned());
    let agents = [planner.clone(), child, launched_child(&planner, "plain")];

    let reports = reports_for(&rimz::agents::ParkDemotion::default(), &agents, &[], at);

    let effort = |name: &str| {
        let report = reports.iter().find(|report| report.name == name).unwrap();
        report.json().expect("serialize child report")["effort"].clone()
    };
    assert_eq!(effort("thinker"), "xhigh");
    assert_eq!(effort("plain"), serde_json::Value::Null);
}

/// The reports `subagents list` builds for every launched child of a room
/// holding `agents`.
fn reports_for(
    demotion: &rimz::agents::ParkDemotion,
    agents: &[AgentState],
    runs: &[rimz::store::run::RunRecord],
    now: Timestamp,
) -> Vec<ChildReport> {
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/subagent-list")),
        agents.to_vec(),
        now,
    );
    snapshot_reports(&snapshot, demotion, runs, now)
}

fn snapshot_reports(
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    demotion: &rimz::agents::ParkDemotion,
    runs: &[rimz::store::run::RunRecord],
    now: Timestamp,
) -> Vec<ChildReport> {
    let rows = selector::live_rows(snapshot, demotion, &address_context(), now);
    let rows = preset_rows(
        rows,
        &snapshot.agents,
        ListScope::Channel,
        None,
        &Query::default(),
        &address_context(),
    );
    child_reports(&rows, runs, demotion, now).expect("serialize the rows")
}

fn launched_child(parent: &AgentState, id: &str) -> AgentState {
    let mut child = rimz::agents::AgentState::stub("codex", id, rimz::agents::AgentStatus::Running);
    child.name = Some(id.to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child
}

fn child_run(
    child: &AgentState,
    status: rimz::store::run::RunStatus,
    started_at: Timestamp,
) -> rimz::store::run::RunRecord {
    let mut run = rimz::store::run::RunRecord::new(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/subagent-list")),
        child.kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "task".to_owned(),
        PathBuf::from("/tmp/subagent-list"),
    );
    run.agent_id = Some(child.agent_id.clone());
    run.status = status;
    run.started_at = started_at;
    run.updated_at = started_at;
    run
}

#[test]
fn child_reports_list_live_children_first_then_settled_then_runless() {
    use rimz::store::run::RunStatus;
    let at = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).expect("valid timestamp");
    let planner =
        rimz::agents::AgentState::stub("claude", "planner", rimz::agents::AgentStatus::Idle);
    let mut agents = [
        planner.clone(),
        launched_child(&planner, "runless"),
        launched_child(&planner, "settled"),
        launched_child(&planner, "early-live"),
        launched_child(&planner, "late-pending"),
        launched_child(&planner, "zz-runless-registered-first"),
    ];
    agents[1].registered_at = Some(at(20));
    agents[5].registered_at = Some(at(10));
    let mut settled = child_run(&agents[2], RunStatus::Completed, at(300));
    settled.completed_at = Some(at(400));
    let runs = [
        settled,
        child_run(&agents[3], RunStatus::Running, at(100)),
        child_run(&agents[4], RunStatus::Pending, at(200)),
    ];
    let reports = reports_for(
        &rimz::agents::ParkDemotion::default(),
        &agents,
        &runs,
        at(1_000),
    );

    let order = reports
        .iter()
        .map(|report| report.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            "late-pending",
            "early-live",
            "settled",
            "zz-runless-registered-first",
            "runless"
        ]
    );
}

#[test]
fn a_child_canceled_because_its_parent_ended_says_so_in_the_list() {
    use rimz::store::run::{CancelReason, RunStatus};
    let at = Timestamp::from_second(1_700_000_000).expect("valid timestamp");
    let planner =
        rimz::agents::AgentState::stub("claude", "planner", rimz::agents::AgentStatus::Idle);
    let agents = [
        planner.clone(),
        launched_child(&planner, "orphan"),
        launched_child(&planner, "stopped"),
    ];
    let mut orphan = child_run(&agents[1], RunStatus::Canceled, at);
    orphan.cancel_reason = Some(CancelReason::ParentEnded);
    let runs = [orphan, child_run(&agents[2], RunStatus::Canceled, at)];

    let reports = reports_for(&rimz::agents::ParkDemotion::default(), &agents, &runs, at);

    let by_name = |name: &str| reports.iter().find(|report| report.name == name).unwrap();
    assert_eq!(
        by_name("orphan").detail().as_deref(),
        Some("canceled: its parent agent ended")
    );
    assert_eq!(by_name("stopped").detail(), None);
    let json = serde_json::to_value(by_name("orphan")).unwrap();
    assert_eq!(json["cancel_reason"], "parent_ended");
    assert!(
        serde_json::to_value(by_name("stopped"))
            .unwrap()
            .get("cancel_reason")
            .is_none()
    );
}

#[test]
fn child_reports_measure_the_current_answer() {
    use rimz::store::run::{FollowUpTurn, RunStatus};
    let at = |secs: i64| Timestamp::from_second(1_700_000_000 + secs).expect("valid timestamp");
    let planner =
        rimz::agents::AgentState::stub("claude", "planner", rimz::agents::AgentStatus::Idle);
    let agents = [
        planner.clone(),
        launched_child(&planner, "live"),
        launched_child(&planner, "settled"),
        launched_child(&planner, "unstamped"),
        launched_child(&planner, "followed"),
        launched_child(&planner, "runless"),
    ];
    let mut settled = child_run(&agents[2], RunStatus::Completed, at(0));
    settled.completed_at = Some(at(252));
    settled.updated_at = at(900);
    let mut unstamped = child_run(&agents[3], RunStatus::Failed, at(0));
    unstamped.updated_at = at(42);
    let mut followed = child_run(&agents[4], RunStatus::Running, at(0));
    followed.follow_up = Some(FollowUpTurn {
        started_at: at(3_000),
        prompt: None,
    });
    let runs = [
        child_run(&agents[1], RunStatus::Running, at(10)),
        settled,
        unstamped,
        followed,
    ];
    let reports = reports_for(
        &rimz::agents::ParkDemotion::default(),
        &agents,
        &runs,
        at(3_790),
    );
    let report = |name: &str| {
        reports
            .iter()
            .find(|report| report.name == name)
            .expect("report for child")
    };

    assert_eq!(report("live").elapsed_secs, Some(3_780));
    assert_eq!(report("settled").elapsed_secs, Some(252));
    assert_eq!(report("unstamped").elapsed_secs, Some(42));
    assert_eq!(report("followed").elapsed_secs, Some(790));
    assert_eq!(report("followed").started_at, Some(at(3_000)));
    assert_eq!(report("runless").elapsed_secs, None);
    let value = serde_json::to_value(report("followed")).expect("serialize child report");
    assert_eq!(value["started_at"], at(3_000).to_string());
    assert_eq!(value["status"], "running");
    assert_eq!(value["run_status"], "running");
    assert!(value.get("elapsed_secs").is_none());
    let value = serde_json::to_value(report("runless")).expect("serialize child report");
    assert!(value.get("started_at").is_none());
    assert!(value.get("status").is_some());
}

#[test]
fn child_reports_show_a_limit_parked_child_as_paused_beside_its_open_run() {
    let planner =
        rimz::agents::AgentState::stub("claude", "planner", rimz::agents::AgentStatus::Idle);
    let mut child =
        rimz::agents::AgentState::stub("codex", "child", rimz::agents::AgentStatus::Running);
    child.name = Some("still-silver".to_owned());
    child.description = Some("gating the release".to_owned());
    child.parent_agent_id = Some(planner.agent_id.clone());
    child.parent_agent_kind = Some(planner.kind.clone());
    child.launch_depth = Some(1);
    let mut run = rimz::store::run::RunRecord::new(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/subagent-list")),
        child.kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "gate".to_owned(),
        PathBuf::from("/tmp/subagent-list"),
    );
    run.agent_id = Some(child.agent_id.clone());
    run.status = rimz::store::run::RunStatus::Running;
    let mut parked = child.clone();
    let at = parked.last_activity + Duration::from_secs(1);
    let mut context = rimz::agents::AgentContext::new("codex", at);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedRateLimit,
        at,
        label: Some("Usage limit reached".to_owned()),
        refill_at: None,
    });
    parked.context = Some(context);
    let mut unlabelled = parked.clone();
    if let Some(error) = unlabelled
        .context
        .as_mut()
        .and_then(|context| context.turn_error.as_mut())
    {
        error.label = None;
    }

    let report = |child: rimz::agents::AgentState| {
        let agents = [planner.clone(), child];
        reports_for(
            &rimz::agents::ParkDemotion::default(),
            &agents,
            std::slice::from_ref(&run),
            Timestamp::now(),
        )
        .remove(0)
    };
    let live = report(child);
    let parked = report(parked);
    let unlabelled = report(unlabelled);

    assert_eq!(live.status, "running");
    assert!(live.turn_error.is_none());
    assert_eq!(live.detail().as_deref(), Some("gating the release"));
    assert_eq!(parked.status, "paused");
    assert_eq!(parked.run_status.as_deref(), Some("running"));
    assert_eq!(parked.description.as_deref(), Some("gating the release"));
    assert_eq!(parked.detail().as_deref(), Some("Usage limit reached"));
    let value = serde_json::to_value(&parked).expect("serialize child report");
    assert_eq!(value["turn_error"]["class"], "paused_rate_limit");
    assert_eq!(value["turn_error"]["label"], "Usage limit reached");
    assert_eq!(unlabelled.status, "paused");
    assert_eq!(unlabelled.detail().as_deref(), Some("rate limit"));
    let value = serde_json::to_value(&unlabelled).expect("serialize child report");
    assert!(value["turn_error"]["label"].is_null());
}

#[test]
fn nested_child_agrees_with_list_status_and_detail() {
    use rimz::agents::{AgentStatus, TurnErrorClass};

    for status in [AgentStatus::Running, AgentStatus::Failed] {
        for label in [Some("Usage limit reached"), None] {
            let (report, entry) = child_list_and_nested_entry(
                status,
                false,
                Some((TurnErrorClass::PausedRateLimit, label)),
            );
            assert_eq!(report.status, "paused", "stored status: {status:?}");
            assert_eq!(entry.status.as_str(), report.status);
            assert_eq!(
                report.detail().as_deref(),
                Some(label.unwrap_or("rate limit"))
            );
            assert_eq!(entry.turn_error_label, report.detail());
            assert_eq!(report.run_status.as_deref(), Some("running"));
            let value = serde_json::to_value(report).expect("serialize child report");
            assert_eq!(value["status"], "paused");
            assert_eq!(value["turn_error"]["class"], "paused_rate_limit");
            assert_eq!(value["turn_error"]["label"], serde_json::json!(label));
        }
    }
}

fn parked_child_report(demotion: &rimz::agents::ParkDemotion) -> ChildReport {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut child = AgentState::stub("claude", "child", rimz::agents::AgentStatus::Running);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    child.last_activity = now - Duration::from_secs(1);
    let mut context = rimz::agents::AgentContext::new("claude", now);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedRateLimit,
        at: now,
        label: Some("Usage limit reached".to_owned()),
        refill_at: None,
    });
    child.context = Some(context);
    let run = child_run(&child, rimz::store::run::RunStatus::Running, now);
    reports_for(demotion, std::slice::from_ref(&child), &[run], now).remove(0)
}

fn assert_spent_child_report(demotion: &rimz::agents::ParkDemotion) {
    let report = parked_child_report(demotion);
    assert_eq!(report.status, "failed");
    assert_eq!(report.run_status.as_deref(), Some("running"));
    assert_eq!(report.detail().as_deref(), Some("Usage limit reached"));
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["status"], "failed");
    assert_eq!(json["run_status"], "running");
    assert_eq!(json["turn_error"]["class"], "paused_rate_limit");
    assert_eq!(json["turn_error"]["label"], "Usage limit reached");
    assert_eq!(
        parked_child_report(&rimz::agents::ParkDemotion::default()).status,
        "paused"
    );
}

#[test]
fn exhausted_child_report_reads_failed_with_its_open_run() {
    let demotion = rimz::agents::ParkDemotion::new(
        &Default::default(),
        [(
            rimz::ids::AgentKind::new_unchecked("claude"),
            "child".into(),
        )]
        .into(),
        Timestamp::from_second(1_000).unwrap(),
    );
    assert_spent_child_report(&demotion);
}

#[test]
fn reset_child_report_reads_failed_with_its_open_run() {
    let now = Timestamp::from_second(1_000).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        rimz::RuntimePaths::under(rimz::WorkspaceId::from_project_root(dir.path()), dir.path())
            .unwrap();
    let login = rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("claude"));
    let cache = rimz::agents::RateLimitsCache {
        entries: [(
            login.clone().into(),
            rimz::agents::RateLimitCacheEntry {
                limits: rimz::agents::AgentRateLimits {
                    windows: vec![rimz::agents::RateLimitWindow {
                        used_percentage: Some(100),
                        resets_at: Some(now - Duration::from_secs(1)),
                        ..Default::default()
                    }],
                },
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::RateLimitsCache::shared_path(&runtime),
        &cache,
    )
    .unwrap();
    let capacities = [(
        login.clone(),
        rimz::agents::ProviderCapacity::read(&runtime, &login).unwrap(),
    )]
    .into();
    assert_spent_child_report(&rimz::agents::ParkDemotion::new(
        &capacities,
        Default::default(),
        now,
    ));
}

#[test]
fn ended_child_keeps_its_settled_status_in_list_and_nested_entry() {
    use rimz::agents::{AgentStatus, TurnErrorClass};

    let (report, entry) = child_list_and_nested_entry(
        AgentStatus::Failed,
        true,
        Some((TurnErrorClass::PausedRateLimit, Some("Usage limit reached"))),
    );
    assert_eq!(report.status, "failed");
    assert_eq!(entry.status.as_str(), report.status);
    // The nested card drops an ended child's error; the row keeps its last
    // one from the context sidecar, as `agents list` reads it.
    assert!(entry.turn_error_label.is_none());
    assert_eq!(report.detail().as_deref(), Some("Usage limit reached"));
    let value = report.json().expect("serialize child report");
    assert_eq!(value["turn_error"]["class"], "paused_rate_limit");
    assert_eq!(value["error"], "rate-limit");
    assert_eq!(report.run_status.as_deref(), Some("running"));
}

#[test]
fn failed_child_without_sidecar_stays_failed_in_list_and_nested_entry() {
    let (report, entry) =
        child_list_and_nested_entry(rimz::agents::AgentStatus::Failed, false, None);
    assert_eq!(report.status, "failed");
    assert_eq!(entry.status.as_str(), report.status);
    assert!(report.turn_error.is_none());
    assert!(entry.turn_error_label.is_none());
    assert_eq!(report.run_status.as_deref(), Some("running"));
}

#[test]
fn failed_child_with_non_pausing_error_shows_its_provider_label() {
    use rimz::agents::{AgentStatus, TurnErrorClass};

    let (report, entry) = child_list_and_nested_entry(
        AgentStatus::Failed,
        false,
        Some((TurnErrorClass::Failed, Some("Provider failed"))),
    );
    assert_eq!(report.status, "failed");
    assert_eq!(report.detail().as_deref(), Some("Provider failed"));
    assert_eq!(entry.status.as_str(), report.status);
    assert_eq!(entry.turn_error_label, report.detail());
    assert_eq!(report.run_status.as_deref(), Some("running"));
    let value = serde_json::to_value(report).expect("serialize child report");
    assert_eq!(value["turn_error"]["class"], "failed");
    assert_eq!(value["turn_error"]["label"], "Provider failed");
}

#[test]
fn silent_child_reads_failed_with_its_silence_as_the_detail() {
    let now = Timestamp::from_second(1_700_000_000).expect("valid timestamp");
    let mut parent =
        rimz::agents::AgentState::stub("claude", "parent", rimz::agents::AgentStatus::Idle);
    parent.worktree_path = Some("/repo/main".to_owned());
    let pane: rimz::pane::PaneRef = serde_json::from_value(serde_json::json!({
        "pane_id": "tmux:%1", "session_name": "test", "command": "claude", "cwd": "/repo/main"
    }))
    .unwrap();
    parent.pane = Some(pane.clone());
    let mut child = launched_child(&parent, "quiet");
    child.phase = rimz::agents::TurnPhase::Reasoning;
    child.description = Some("reviewing the diff".to_owned());
    child.registered_at = Some(now - Duration::from_secs(2_000));
    child.turn_started_at = Some(now - Duration::from_secs(2_000));
    child.last_activity = now - Duration::from_secs(1_920);
    let run = child_run(
        &child,
        rimz::store::run::RunStatus::Running,
        now - Duration::from_secs(2_000),
    );
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo/main")),
        vec![parent, child],
        now,
    )
    .with_live_panes(vec![pane], None);

    let report = snapshot_reports(
        &snapshot,
        &rimz::agents::ParkDemotion::default(),
        &[run],
        now,
    )
    .remove(0);

    assert_eq!(report.status, "failed");
    assert_eq!(report.detail().as_deref(), Some("silent 32m"));
    assert_eq!(report.run_status.as_deref(), Some("running"));
    let value = report.json().expect("serialize child report");
    assert_eq!(value["status"], "failed");
}

#[test]
fn a_live_child_lists_the_reason_its_status_rests_on() {
    use rimz::agents::{AgentStatus, BudgetPark, BudgetScope, BudgetWindow, TurnSettleOutcome};

    let now = Timestamp::from_second(1_700_000_000).expect("valid timestamp");
    let mut parent = AgentState::stub("claude", "parent", AgentStatus::Idle);
    parent.worktree_path = Some("/repo/main".to_owned());
    let pane: rimz::pane::PaneRef = serde_json::from_value(serde_json::json!({
        "pane_id": "tmux:%1", "session_name": "test", "command": "claude", "cwd": "/repo/main"
    }))
    .unwrap();
    parent.pane = Some(pane.clone());
    let mut limited = launched_child(&parent, "child");
    limited.description = Some("reviewing the diff".to_owned());
    limited.last_activity = now - Duration::from_secs(10);
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedRateLimit,
        at: now - Duration::from_secs(5),
        label: Some("provider parked".to_owned()),
        refill_at: None,
    });
    limited.context = Some(context);
    let mut waiting = limited.clone();
    waiting.context.as_mut().unwrap().settle = Some(rimz::agents::TurnSettle::new(
        now - Duration::from_secs(5),
        TurnSettleOutcome::NativeWait,
    ));
    let park = BudgetPark {
        cap_usd: 5.0,
        spend_usd: 6.0,
        window: BudgetWindow::Day,
        at: limited.last_activity,
        scope: BudgetScope::Fleet,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    };
    let mut budget = limited;
    budget.budget_park = Some(park.clone());

    for (child, status, detail) in [
        (waiting, "waiting", "reviewing the diff".to_owned()),
        (budget, "paused", park.label()),
    ] {
        let agents = vec![parent.clone(), child];
        let nested = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo/main")),
            agents.clone(),
            now,
        )
        .with_live_panes(vec![pane.clone()], None);
        let demotion = rimz::agents::ParkDemotion::default();
        for (place, report) in [
            (
                "under its parent's card",
                snapshot_reports(&nested, &demotion, &[], now).remove(0),
            ),
            (
                "with no card",
                reports_for(&demotion, &agents, &[], now).remove(0),
            ),
        ] {
            assert_eq!(
                (report.status.as_str(), report.detail()),
                (status, Some(detail.clone())),
                "{place}"
            );
        }
    }
}

#[test]
fn list_json_keeps_todays_keys_beside_the_row_keys() {
    use rimz::agents::{AgentStatus, TurnErrorClass};

    let (report, _) = child_list_and_nested_entry(
        AgentStatus::Running,
        false,
        Some((TurnErrorClass::PausedRateLimit, Some("Usage limit reached"))),
    );
    let value = report.json().expect("serialize child report");
    for key in [
        "name",
        "handle",
        "parent",
        "kind",
        "status",
        "turn_error",
        "run_id",
        "run_status",
        "started_at",
    ] {
        assert!(value.get(key).is_some(), "{key} in {value:#}");
    }
    for field in Field::ALL {
        assert!(
            value.get(field.name()).is_some(),
            "{} in {value:#}",
            field.name()
        );
    }
    assert_eq!(value["handle"], report.handle.as_str());
    assert_eq!(value["parent"], report.parent.as_str());
    assert!(report.parent.starts_with('@'), "{}", report.parent);
    assert_eq!(value["status"], "paused");
    assert_eq!(value["turn_error"]["class"], "paused_rate_limit");
    assert_eq!(value["error"], "rate-limit");
    assert_eq!(value["live"], false, "a paneless child is not pane-bound");
}

#[test]
fn preset_scopes_to_own_children_or_the_lane_and_never_admits_a_non_child() {
    let lane_of = |name: &str| rimz::address::LaneSelector::parse(Some(name));
    // Each row is homed in its worktree's own lane, named by its directory.
    let homed = |mut agent: AgentState, worktree: &str| {
        agent.lane = serde_json::from_value(serde_json::json!({
            "home": "worktree", "path": format!("/repo/{worktree}"),
        }))
        .expect("lane");
        agent
    };
    let mut planner = homed(
        rimz::agents::AgentState::stub("claude", "planner", rimz::agents::AgentStatus::Idle),
        "feat-x",
    );
    planner.name = Some("planner".to_owned());
    let mut other = homed(
        rimz::agents::AgentState::stub("claude", "other", rimz::agents::AgentStatus::Idle),
        "other",
    );
    other.name = Some("other".to_owned());
    let mut kid = homed(launched_child(&planner, "kid"), "feat-x");
    let mut done = homed(launched_child(&planner, "done"), "feat-x");
    done.ended_at = Some(Timestamp::now());
    let mut stranger = homed(launched_child(&other, "stranger"), "other");
    let mut lead = homed(
        rimz::agents::AgentState::stub("codex", "lead", rimz::agents::AgentStatus::Idle),
        "feat-x",
    );
    // No channel stamp: the lane alone puts it in `feat-x`.
    let mut cousin = homed(launched_child(&lead, "cousin"), "feat-x");
    cousin.worktree_path = Some("/repo/feat-x".to_owned());
    cousin.worktree_branch = Some("feat-x".to_owned());
    // A provider-native child carries a parent but no launch depth.
    let mut native = homed(launched_child(&planner, "native"), "feat-x");
    native.launch_depth = None;
    let panes = ["%2", "%3", "%1", "%4", "%5", "%6", "%7"].map(|pane| {
        serde_json::from_value::<rimz::pane::PaneRef>(serde_json::json!({
            "pane_id": format!("tmux:{pane}"), "session_name": "test", "command": "codex",
            "cwd": "/tmp/subagent-list"
        }))
        .unwrap()
    });
    kid.pane = Some(panes[0].clone());
    stranger.pane = Some(panes[1].clone());
    planner.pane = Some(panes[2].clone());
    other.pane = Some(panes[3].clone());
    lead.pane = Some(panes[4].clone());
    cousin.pane = Some(panes[5].clone());
    native.pane = Some(panes[6].clone());
    let now = Timestamp::now();
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/tmp/subagent-list")),
        vec![
            planner.clone(),
            other,
            kid,
            done,
            stranger,
            lead,
            cousin,
            native,
        ],
        now,
    )
    .with_live_panes(panes.to_vec(), None);
    let ids = |caller: Option<&AgentState>, lane: Option<&str>, filters: &[&str]| {
        let query = Query::parse(filters).expect("query");
        let rows = selector::live_rows(
            &snapshot,
            &rimz::agents::ParkDemotion::default(),
            &address_context(),
            now,
        );
        let mut ids = preset_rows(
            rows,
            &snapshot.agents,
            list_scope(caller, &query),
            lane.map(lane_of).as_ref(),
            &query,
            &address_context(),
        )
        .iter()
        .map(|row| row.agent().agent_id.to_string())
        .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    };

    assert_eq!(ids(Some(&planner), Some("other"), &[]), ["done", "kid"]);
    assert!(ids(Some(&planner), None, &["lane=other"]).is_empty());
    assert_eq!(ids(None, Some("feat-x"), &[]), ["cousin", "done", "kid"]);
    assert_eq!(ids(None, None, &[]), ["cousin", "done", "kid", "stranger"]);
    assert_eq!(
        ids(Some(&planner), Some("other"), &["parent=*"]),
        ["stranger"],
        "a parent term scopes an agent caller like a shell"
    );
    assert_eq!(
        ids(None, Some("feat-x"), &["lane=*"]),
        ["cousin", "done", "kid", "stranger"]
    );
    assert_eq!(
        ids(Some(&planner), Some("other"), &["launcher=*"]),
        ["cousin", "done", "kid", "stranger"],
        "a launcher term replaces both the caller's children and the lane"
    );
    assert_eq!(
        ids(None, Some("feat-x"), &["launcher=*"]),
        ["cousin", "done", "kid", "stranger"]
    );
    assert_eq!(ids(None, None, &["live=no"]), ["done"]);
    assert!(ids(None, None, &["parent=none"]).is_empty());
    assert!(ids(Some(&planner), None, &["parent=none"]).is_empty());
    assert_eq!(
        ids(None, None, &["parent=*,none", "live=*"]),
        ["cousin", "done", "kid", "stranger"]
    );
}

#[test]
fn list_takes_repeatable_filters_and_quiet_but_not_quiet_json() {
    let args = parse(&[
        "rimz",
        "list",
        "--filter",
        "status=idle",
        "--filter",
        "live=*",
        "-q",
    ]);
    assert!(matches!(
        args.command,
        Some(SubagentsSubcmd::List { json: false, quiet: true, ref filters }) if filters.len() == 2
    ));
    assert!(Harness::try_parse_from(["rimz", "list", "-q", "--json"]).is_err());
    let mut out = anstream::StripStream::new(Vec::new());
    render::filter_help(&mut out, FILTER_DEFAULTS).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    assert!(text.starts_with("FIELD"), "{text}");
    assert_eq!(text.lines().last(), Some(FILTER_DEFAULTS));
}

fn child_list_and_nested_entry(
    status: rimz::agents::AgentStatus,
    ended: bool,
    error: Option<(rimz::agents::TurnErrorClass, Option<&str>)>,
) -> (ChildReport, rimz::store::snapshot::SidebarSubAgent) {
    let now = Timestamp::from_second(1_700_000_000).expect("valid timestamp");
    let dir = tempfile::tempdir().expect("context tempdir");
    let workspace_id = rimz::WorkspaceId::from_project_root(dir.path());
    let runtime =
        rimz::disk::paths::RuntimePaths::under(workspace_id.clone(), &dir.path().join("runtime"))
            .expect("runtime paths");
    let mut parent =
        rimz::agents::AgentState::stub("claude", "parent", rimz::agents::AgentStatus::Idle);
    parent.worktree_path = Some("/repo/main".to_owned());
    let pane: rimz::pane::PaneRef = serde_json::from_value(serde_json::json!({
        "pane_id": "tmux:%1", "session_name": "test", "command": "claude", "cwd": "/repo/main"
    }))
    .unwrap();
    parent.pane = Some(pane.clone());
    let mut child = rimz::agents::AgentState::stub("claude", "child", status);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.turn_started_at = Some(now - Duration::from_secs(10));
    child.last_activity = now - Duration::from_secs(1);
    child.ended_at = ended.then_some(now);
    if let Some((class, label)) = error {
        let mut context = rimz::agents::AgentContext::new("claude", now);
        context.turn_error = Some(rimz::agents::AgentTurnError {
            model: None,
            ended_turn: false,
            class,
            at: now,
            label: label.map(str::to_owned),
            refill_at: None,
        });
        let record =
            rimz::agents::context::record::AgentContextRecord::new("claude", "child", context);
        rimz::store::agent_context::write_record(&runtime, &record).expect("context sidecar");
    }
    let run = child_run(&child, rimz::store::run::RunStatus::Running, now);
    let agents = vec![parent, child];
    let snapshot =
        rimz::store::snapshot::SidebarSnapshot::build_with_agents(workspace_id, agents, now)
            .with_agent_context(rimz::store::agent_context::read_all(&runtime))
            .with_live_panes(vec![pane], None);
    let report = snapshot_reports(
        &snapshot,
        &rimz::agents::ParkDemotion::default(),
        &[run],
        now,
    )
    .remove(0);
    let entry = snapshot.worktree_groups[0].rows[0].sub_agents()[0].clone();
    (report, entry)
}

#[test]
fn explicit_child_resolution_uses_the_shared_address_grammar() {
    let mut child =
        rimz::agents::AgentState::stub("codex", "child", rimz::agents::AgentStatus::Running);
    child.name = Some("swift-otter".to_owned());
    rimz::testkit::set_lane(&mut child, "review");

    assert_eq!(
        resolve_child_names(
            &[&child],
            &["@swift-otter#review".to_owned()],
            &address_context()
        )
        .expect("qualified child"),
        vec![&child]
    );
    assert!(
        resolve_child_names(
            &[&child],
            &["@swift-otter#other".to_owned()],
            &address_context()
        )
        .is_err(),
        "wrong-channel child must not resolve"
    );
}

#[test]
fn lifecycle_verbs_parse() {
    assert!(matches!(
        parse(&["rimz", "fanout", "tasks.json", "--wait"]).command,
        Some(SubagentsSubcmd::Fanout(FanoutArgs {
            wait: Some(None),
            file: Some(_),
            ..
        }))
    ));
    assert!(matches!(
        parse(&["rimz", "wait", "swift-otter", "--any"]).command,
        Some(SubagentsSubcmd::Wait { any: true, .. })
    ));
    assert!(matches!(
        parse(&["rimz", "stop", "--all"]).command,
        Some(SubagentsSubcmd::Stop { all: true, .. })
    ));
}

#[test]
fn fanout_accepts_harness_and_refuses_retired_agent_key() {
    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout command");
    };
    let mut problems = Vec::new();
    match parse_fanout_launches(
        r#"[{"profile":"claude","prompt":"go","harness":"pi"}]"#,
        &fanout,
    ) {
        Ok(launches) => {
            if launches[0]
                .overrides
                .harness
                .map(rimz::agents::Runtime::name)
                != Some("pi")
            {
                problems.push(format!(
                    "expected harness=pi, got {:?}",
                    launches[0].overrides.harness
                ));
            }
        }
        Err(err) => problems.push(format!("fanout rejected `harness`: {err:#}")),
    }

    for (label, raw) in [
        (
            "string",
            r#"[{"profile":"claude","prompt":"go","agent":"pi"}]"#,
        ),
        (
            "null",
            r#"[{"profile":"claude","prompt":"go","agent":null}]"#,
        ),
        (
            "number",
            r#"[{"profile":"claude","prompt":"go","agent":7}]"#,
        ),
    ] {
        match parse_fanout_launches(raw, &fanout) {
            Ok(_) => problems.push(format!("fanout accepted agent={label}")),
            Err(err) => {
                let text = format!("{err:#}");
                if !text.contains("harness") || text.contains("unknown field") {
                    problems.push(format!("fanout agent={label}: unexpected err {text:?}"));
                }
            }
        }
    }
    assert_eq!(problems, Vec::<String>::new());
}

#[test]
fn fanout_preflight_refuses_harness_alone_and_incompatible_model_before_any_launch() {
    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout command");
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("subagents")).unwrap();
    std::fs::write(
        dir.path().join("subagents/advisor.md"),
        "---\ndescription: Advisor\nharness: antigravity\nmodel: neon\n---\nAdvise.\n",
    )
    .unwrap();
    let machine =
        rimz::config::MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path())
            .unwrap();
    let effective = rimz::config::effective::load(&machine, dir.path()).unwrap();

    // Task 1 is valid; task 2 passes harness alone (or with blank model). Preflight refuses task 2
    // before task 1 would launch, rendering in fanout task JSON field vocabulary (`harness`,
    // `model`, `tier`), never CLI `--` flags.
    for raw in [
        r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"claude"}]"#,
        r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"claude","model":"   "}]"#,
    ] {
        let launches = parse_fanout_launches(raw, &fanout).unwrap();
        let err = preflight_fanout_harnesses_with(&launches, &machine, Some(&effective))
            .expect_err("task 2 with harness alone must refuse upfront");
        let rendered =
            crate::cli::render::format_report_for_test(&err, &["rimz", "subagents", "fanout"]);
        assert!(
            rendered.contains("task 2")
                && rendered
                    .contains("Subagent profile `advisor` runs `neon`, an Antigravity model")
                && rendered.contains("`harness` alone does not change the model")
                && rendered.contains("Pass the `model` or `tier` you want")
                && !rendered.contains("--harness")
                && !rendered.contains("--model")
                && !rendered.contains("--tier"),
            "{rendered}"
        );
    }

    // Explicit incompatible harness + model on task 2 also refuses upfront in fanout JSON field
    // terms.
    let incompat = parse_fanout_launches(
        r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"codex","model":"opus"}]"#,
        &fanout,
    )
    .unwrap();
    let err = preflight_fanout_harnesses_with(&incompat, &machine, Some(&effective))
        .expect_err("incompatible harness+model must refuse upfront");
    let rendered =
        crate::cli::render::format_report_for_test(&err, &["rimz", "subagents", "fanout"]);
    assert!(
        rendered.contains("task 2")
            && rendered.contains("`opus` is a Claude model, and harness `codex` cannot run it")
            && rendered.contains("pass a Codex `model` or `tier`, or drop `harness`")
            && !rendered.contains("--harness")
            && !rendered.contains("--model")
            && !rendered.contains("--tier"),
        "{rendered}"
    );

    // When effective config did not load (`None`), preflight still refuses both harness-alone and
    // explicit incompatible `harness` + `model` pairs upfront in fanout JSON field terms.
    let plain_alone = parse_fanout_launches(
        r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"claude"}]"#,
        &fanout,
    )
    .unwrap();
    let err = preflight_fanout_harnesses_with(&plain_alone, &machine, None)
        .expect_err("harness alone with effective=None must refuse upfront");
    let rendered =
        crate::cli::render::format_report_for_test(&err, &["rimz", "subagents", "fanout"]);
    assert!(
        rendered.contains("task 2")
            && rendered.contains(
                "Harness `claude` alone does not change the model; pass the `model` or `tier` you \
                 want with it, or drop `harness`."
            )
            && !rendered.contains("--harness")
            && !rendered.contains("--model")
            && !rendered.contains("--tier"),
        "{rendered}"
    );

    let err = preflight_fanout_harnesses_with(&incompat, &machine, None)
        .expect_err("incompatible harness+model with effective=None must refuse upfront");
    let rendered =
        crate::cli::render::format_report_for_test(&err, &["rimz", "subagents", "fanout"]);
    assert!(
        rendered.contains("task 2")
            && rendered.contains("`opus` is a Claude model, and harness `codex` cannot run it")
            && rendered.contains("pass a Codex `model` or `tier`, or drop `harness`")
            && !rendered.contains("--harness")
            && !rendered.contains("--model")
            && !rendered.contains("--tier"),
        "{rendered}"
    );

    // A harness whose adapter takes no per-launch model (`droid`, `deepseek`) refuses upfront
    // whether paired with `model`, `tier`, or neither, with or without loaded effective config, in
    // fanout JSON field terms.
    for (raw, name) in [
        (
            r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"droid"}]"#,
            "droid",
        ),
        (
            r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"droid","model":"opus"}]"#,
            "droid",
        ),
        (
            r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"droid","model":"custom"}]"#,
            "droid",
        ),
        (
            r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"droid","tier":"senior"}]"#,
            "droid",
        ),
        (
            r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"deepseek","model":"deepseek-v4-pro"}]"#,
            "deepseek",
        ),
    ] {
        let launches = parse_fanout_launches(raw, &fanout).unwrap();
        let expected = format!(
            "Harness `{name}` takes no model, so `harness` cannot pin it; launch `{name}` by name \
             instead."
        );
        for (label, eff) in [
            ("with effective", Some(&effective)),
            ("without effective", None),
        ] {
            let err = preflight_fanout_harnesses_with(&launches, &machine, eff)
                .expect_err("no-model harness pin must refuse upfront");
            let rendered =
                crate::cli::render::format_report_for_test(&err, &["rimz", "subagents", "fanout"]);
            assert!(
                rendered.contains("task 2")
                    && rendered.contains(&expected)
                    && !rendered.contains("--harness")
                    && !rendered.contains("--model")
                    && !rendered.contains("--tier"),
                "{label} ({raw}): {rendered}"
            );
        }
    }

    // Compatible harness + model passes preflight with or without loaded effective config.
    let valid = parse_fanout_launches(
        r#"[{"profile":"claude","prompt":"first"},{"profile":"advisor","prompt":"second","harness":"pi","model":"opus"}]"#,
        &fanout,
    )
    .unwrap();
    preflight_fanout_harnesses_with(&valid, &machine, Some(&effective))
        .expect("compatible harness + model passes preflight");
    preflight_fanout_harnesses_with(&valid, &machine, None)
        .expect("compatible harness + model passes preflight without effective config");
}

#[test]
fn fanout_preflight_admits_workflow_embedded_profile_in_layout_spec() {
    let Some(SubagentsSubcmd::Fanout(fanout)) = parse(&["rimz", "fanout"]).command else {
        panic!("fanout command");
    };
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("workflows/ship/subagents")).unwrap();
    std::fs::write(
        home.path().join("workflows/ship/workflow.js"),
        "export default () => 1;\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("workflows/ship/subagents/advisor.md"),
        "---\ndescription: Embedded advisor\nharness: antigravity\nmodel: neon\n---\nAdvise.\n",
    )
    .unwrap();
    let machine =
        rimz::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let effective = rimz::config::effective::load(&machine, project.path()).unwrap();

    let launches = parse_fanout_launches(
        r#"[{"profile":"ship~advisor:lead","prompt":"go","harness":"claude"}]"#,
        &fanout,
    )
    .unwrap();
    let err = preflight_fanout_harnesses_with(&launches, &machine, Some(&effective))
        .expect_err("layout spec with embedded profile and harness alone must refuse upfront");
    let rendered =
        crate::cli::render::format_report_for_test(&err, &["rimz", "subagents", "fanout"]);
    assert!(
        rendered.contains("task 1")
            && rendered.contains("`neon`, an Antigravity model")
            && rendered.contains("`harness` alone does not change the model"),
        "{rendered}"
    );
}

#[test]
fn subagents_launch_and_fanout_populate_agent_launch_args() {
    use rimz::config::Isolation;

    let args = parse(&[
        "rimz",
        "launch",
        "scout",
        "check tests",
        "--harness",
        "claude",
        "--tier",
        "junior",
        "--effort",
        " low ",
        "--fast",
        "--isolation",
        "sandbox",
        "--auto-approve",
        "--timeout",
        "12m",
        "--max-turns",
        "5",
    ]);
    let Some(SubagentsSubcmd::Launch(launch)) = args.command else {
        panic!("expected launch subcmd");
    };
    let agent_launch = launch.launch.into_agent_launch().unwrap();
    assert!(agent_launch.subagent);
    assert_eq!(agent_launch.spec.as_deref(), Some("scout"));
    assert_eq!(agent_launch.prompt(), Some("check tests"));
    assert_eq!(
        agent_launch.overrides.harness,
        Some(rimz::agents::resolve_harness("claude").unwrap())
    );
    assert_eq!(
        agent_launch.overrides.tier,
        Some(rimz::config::tiers::ModelTier::Junior)
    );
    assert_eq!(agent_launch.overrides.effort.as_deref(), Some(" low "));
    assert!(agent_launch.overrides.fast);
    assert!(!agent_launch.overrides.no_fast);
    assert_eq!(agent_launch.overrides.isolation, Some(Isolation::Sandbox));
    assert!(agent_launch.overrides.auto_approve);
    assert_eq!(agent_launch.timeout, Some(Duration::from_secs(12 * 60)));
    assert_eq!(agent_launch.max_turns, Some(5));

    let Some(SubagentsSubcmd::Fanout(fanout)) =
        parse(&["rimz", "fanout", "--timeout", "10m"]).command
    else {
        panic!("expected fanout subcmd");
    };
    let launches = parse_fanout_launches(
        r#"[{
            "profile": "scout",
            "prompt": "inspect",
            "harness": "claude",
            "model": " opus ",
            "effort": " high ",
            "fast": false,
            "timeout": "7m",
            "max_turns": 3
        }]"#,
        &fanout,
    )
    .unwrap();
    let fanout_launch = launches.into_iter().next().unwrap();
    assert!(fanout_launch.subagent);
    assert_eq!(fanout_launch.spec.as_deref(), Some("scout"));
    assert_eq!(fanout_launch.prompt(), Some("inspect"));
    assert_eq!(
        fanout_launch.overrides.harness,
        Some(rimz::agents::resolve_harness("claude").unwrap())
    );
    assert_eq!(fanout_launch.overrides.model.as_deref(), Some(" opus "));
    assert_eq!(fanout_launch.overrides.effort.as_deref(), Some(" high "));
    assert!(!fanout_launch.overrides.fast);
    assert!(fanout_launch.overrides.no_fast);
    assert_eq!(fanout_launch.timeout, Some(Duration::from_secs(7 * 60)));
    assert_eq!(fanout_launch.max_turns, Some(3));
}
