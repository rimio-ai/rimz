use super::launch::*;
use super::*;
use clap::{CommandFactory, Parser};
use jiff::Timestamp;
use rimz::agents::PermissionMode;
use rimz::agents::{
    AgentState, AgentStatus, AgentTurnError, LaunchPreset, TurnErrorClass, TurnPhase,
};
use rimz::config::{MachineConfig, Profile, ProfilesConfig, ThemeConfig, ThemeGlyphsConfig};
use rimz::harness::plan::LaunchFinalizeOptions;
use rimz::ids::{AgentKind, AgentSessionId, MessageId, MuxName, PaneId, RunId, WorkspaceId};
use rimz::store::run::{RunRecord, RunStatus};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Parser)]
struct AgentsHarness {
    #[command(flatten)]
    args: AgentsArgs,
}

#[test]
fn launch_chrome_excludes_every_agents_subcommand_and_alias_except_launch() {
    let command = crate::cli::Cli::command();
    let agents = command.find_subcommand("agents").unwrap();
    let cases = agents
        .get_subcommands()
        .flat_map(|subcommand| {
            std::iter::once(subcommand.get_name())
                .chain(subcommand.get_all_aliases())
                .map(move |verb| {
                    (
                        format!("rimz agents {verb} value"),
                        subcommand.get_name() == "launch",
                    )
                })
        })
        .collect::<Vec<_>>();
    assert!(!cases.is_empty());
    assert_eq!(
        cases
            .iter()
            .map(|(command, _)| (command, rimz::pane::command_is_launch_chrome(command)))
            .collect::<Vec<_>>(),
        cases
            .iter()
            .map(|(command, expected)| (command, *expected))
            .collect::<Vec<_>>()
    );
}

#[test]
fn launch_chrome_matches_option_before_subcommand_name_that_clap_parses_as_spec() {
    let parsed = AgentsHarness::try_parse_from(["agents", "-n", "5", "logs"]).unwrap();
    assert!(parsed.args.command.is_none());
    assert_eq!(parsed.args.launch.name.as_deref(), Some("5"));
    assert_eq!(parsed.args.launch.spec.as_deref(), Some("logs"));
    assert!(rimz::pane::command_is_launch_chrome(
        "rimz agents -n 5 logs"
    ));
}

#[test]
fn launch_chrome_handles_every_global_flag_before_and_after_agents() {
    let command = crate::cli::Cli::command();
    let globals: Vec<_> = command
        .get_arguments()
        .filter(|arg| arg.is_global_set())
        .collect();
    assert!(!globals.is_empty());

    for arg in globals {
        let long = arg
            .get_long()
            .expect("global CLI flags must have a long name");
        let takes_value = arg.get_action().takes_values();
        let forms: Vec<Vec<String>> = if takes_value {
            let value = match long {
                "mux" => "zellij",
                "color" => "never",
                _ => "/repo",
            };
            vec![
                vec![format!("--{long}"), value.to_owned()],
                vec![format!("--{long}={value}")],
            ]
        } else {
            vec![vec![format!("--{long}")]]
        };

        for form in forms {
            let mut before_launch = vec!["rimz".to_owned()];
            before_launch.extend(form.iter().cloned());
            before_launch.extend(["agents".to_owned(), "claude".to_owned()]);
            assert!(
                crate::cli::Cli::try_parse_from(&before_launch).is_ok(),
                "{before_launch:?}"
            );
            assert!(
                rimz::pane::command_is_launch_chrome(&before_launch.join(" ")),
                "{before_launch:?}"
            );

            let mut after_launch = vec!["rimz".to_owned(), "agents".to_owned()];
            after_launch.extend(form.iter().cloned());
            after_launch.push("claude".to_owned());
            assert!(
                crate::cli::Cli::try_parse_from(&after_launch).is_ok(),
                "{after_launch:?}"
            );
            assert!(
                rimz::pane::command_is_launch_chrome(&after_launch.join(" ")),
                "{after_launch:?}"
            );

            let mut before_logs = vec!["rimz".to_owned()];
            before_logs.extend(form.iter().cloned());
            before_logs.extend(["agents".to_owned(), "logs".to_owned()]);
            assert!(
                !rimz::pane::command_is_launch_chrome(&before_logs.join(" ")),
                "{before_logs:?}"
            );

            let mut after_logs = vec!["rimz".to_owned(), "agents".to_owned()];
            after_logs.extend(form.iter().cloned());
            after_logs.push("logs".to_owned());
            assert!(
                !rimz::pane::command_is_launch_chrome(&after_logs.join(" ")),
                "{after_logs:?}"
            );

            let mut bare_agents = vec!["rimz".to_owned(), "agents".to_owned()];
            bare_agents.extend(form.iter().cloned());
            assert!(
                !rimz::pane::command_is_launch_chrome(&bare_agents.join(" ")),
                "{bare_agents:?}"
            );
        }
    }
}

#[test]
fn fresh_launch_account_pins_supervised_runs() {
    for verb in [false, true] {
        let mut argv = vec!["agents"];
        if verb {
            argv.push("launch");
        }
        argv.extend(["-p", "claude", "x", "--account", "rimio"]);
        let parsed = AgentsHarness::try_parse_from(&argv);
        assert!(parsed.is_ok(), "{argv:?}: {parsed:?}");
        let mut args = parsed.unwrap().args;
        if let Some(AgentsSubcmd::Launch(launch)) = args.command.take() {
            args.launch = *launch;
        }
        let (request, _) = into_supervised_request(args).unwrap();
        assert_eq!(request.seat.account, Some("rimio".parse().unwrap()));
        assert!(request.loop_task.is_none());
    }
}

#[test]
fn launch_account_conflicts_with_provider_resume() {
    for resume in ["--resume", "--resume=session-id"] {
        let error =
            AgentsHarness::try_parse_from(["agents", "claude", "--account", "rimio", resume])
                .unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{resume}"
        );
    }
}

#[test]
fn subagent_profile_conflicts_with_cohort_and_provider_resume() {
    for resume in ["--continue", "--resume", "--resume=session-id"] {
        let error =
            AgentsHarness::try_parse_from(["agents", "scout", "--subagent-profile", resume])
                .unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{resume}"
        );
    }
}

#[test]
fn launch_account_rejects_a_qualified_name() {
    let error = AgentsHarness::try_parse_from(["agents", "claude", "--account", "claude@rimio"])
        .unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    assert!(error.to_string().contains("invalid account name"));
}

#[test]
fn cohort_resume_accepts_a_launch_account() {
    let parsed =
        AgentsHarness::try_parse_from(["agents", "claude", "--continue", "--account", "rimio"]);
    assert!(parsed.is_ok(), "{parsed:?}");
    let args = parsed.unwrap().args;
    validate_resume_inputs(&args.launch).expect("cohort resume must accept --account");

    // Non-account fresh-only inputs still refuse alongside --continue --account.
    for suffix in [
        vec!["--system-prompt-file", "/prompt"],
        vec!["--append-system-prompt-file", "/prompt"],
        vec!["--", "extra"],
    ] {
        let mut argv = vec!["agents", "claude", "--continue", "--account", "rimio"];
        argv.extend(suffix);
        let args = AgentsHarness::try_parse_from(&argv).unwrap().args;
        assert!(validate_resume_inputs(&args.launch).is_err(), "{argv:?}");
    }
}

#[test]
fn session_resume_accepts_account_and_rejects_qualified_name() {
    let parsed =
        AgentsHarness::try_parse_from(["agents", "resume", "@bright-otter", "--account", "work"]);
    assert!(parsed.is_ok(), "{parsed:?}");
    let Some(AgentsSubcmd::Resume { account, .. }) = parsed.unwrap().args.command else {
        panic!("expected Resume subcommand");
    };
    assert_eq!(account, Some("work".parse().unwrap()));

    let error = AgentsHarness::try_parse_from([
        "agents",
        "resume",
        "@bright-otter",
        "--account",
        "claude@work",
    ])
    .unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    assert!(error.to_string().contains("invalid account name"));
}

#[test]
fn provider_resume_consumes_id_instead_of_prompt() {
    for verb in [false, true] {
        for suffix in [
            vec!["--resume", "session-id"],
            vec!["--resume=session-id"],
            vec!["--resume"],
        ] {
            let mut argv = vec!["agents"];
            if verb {
                argv.push("launch");
            }
            argv.push("claude");
            argv.extend(&suffix);
            let parsed = AgentsHarness::try_parse_from(argv);
            assert!(parsed.is_ok(), "provider resume must parse: {parsed:?}");
            let args = parsed.unwrap().args;
            let launch = match args.command {
                Some(AgentsSubcmd::Launch(args)) => *args,
                _ => args.launch,
            };
            assert_eq!(launch.prompt(), None);
            assert_eq!(
                launch.resume,
                Some((suffix != ["--resume"]).then(|| "session-id".to_owned()))
            );
        }
    }
}

#[test]
fn provider_resume_rejects_launch_inputs() {
    for suffix in [
        vec!["prompt"],
        vec!["-w", "topic"],
        vec!["--continue"],
        vec!["--existing"],
        vec!["--report"],
        vec!["--cwd", "/repo"],
        vec!["-n", "coder"],
        vec!["-p"],
        vec!["--channel", "docs"],
        vec!["--description", "note"],
        vec!["--budget", "5"],
        vec!["--system-prompt-file", "/prompt"],
        vec!["--append-system-prompt-file", "/prompt"],
        vec!["--", "extra"],
    ] {
        let argv = [vec!["agents", "claude", "--resume=id"], suffix].concat();
        let error = AgentsHarness::try_parse_from(&argv).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{argv:?}: {error}"
        );
    }
}

#[test]
fn provider_resume_accepts_launch_overrides_with_or_without_an_id() {
    for resume in ["--resume=id", "--resume"] {
        for suffix in [
            vec!["--model", "opus"],
            vec!["--tier", "senior"],
            vec!["--harness", "claude"],
            vec!["--effort", "high"],
            vec!["--fast"],
            vec!["--no-fast"],
            vec!["--isolation", "host"],
            vec!["--ask"],
            vec!["--yolo"],
        ] {
            let argv = [vec!["agents", "claude", resume], suffix].concat();
            let parsed = AgentsHarness::try_parse_from(&argv);
            assert!(parsed.is_ok(), "{argv:?}: {parsed:?}");
        }
    }
}

#[test]
fn session_resume_accepts_launch_overrides() {
    for suffix in [
        vec![
            "--isolation",
            "host",
            "--model",
            "opus",
            "--effort",
            "low",
            "--fast",
            "--yolo",
        ],
        vec![
            "--harness",
            "claude",
            "--tier",
            "senior",
            "--no-fast",
            "--ask",
        ],
    ] {
        let argv = [vec!["agents", "resume", "@bright-otter"], suffix].concat();
        let parsed = AgentsHarness::try_parse_from(&argv);
        assert!(parsed.is_ok(), "{argv:?}: {parsed:?}");
    }
}

#[test]
fn session_resume_retains_override_conflicts_and_rejects_prompt_files_and_passthrough() {
    for suffix in [
        vec!["--ask", "--yolo"],
        vec!["--model", "opus", "--tier", "senior"],
        vec!["--fast", "--no-fast"],
    ] {
        let argv = [vec!["agents", "resume", "@bright-otter"], suffix].concat();
        let error = AgentsHarness::try_parse_from(&argv).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{error}"
        );
    }
    for suffix in [
        vec!["--system-prompt-file", "/prompt"],
        vec!["--append-system-prompt-file", "/prompt"],
        vec!["--", "extra"],
    ] {
        let argv = [vec!["agents", "resume", "@bright-otter"], suffix].concat();
        assert!(AgentsHarness::try_parse_from(&argv).is_err(), "{argv:?}");
    }
}

#[test]
fn session_resume_help_limits_each_launch_override_to_a_handle() {
    let mut command = AgentsHarness::command();
    let resume = command.find_subcommand_mut("resume").unwrap();
    for flag in [
        "ask",
        "yolo",
        "model",
        "tier",
        "harness",
        "effort",
        "fast",
        "no_fast",
        "isolation",
    ] {
        assert!(
            resume.get_arguments().any(|arg| arg.get_id() == flag
                && arg
                    .get_help()
                    .is_some_and(|help| help.to_string().contains("@handle only"))),
            "{flag}"
        );
    }
    assert!(
        resume
            .render_long_help()
            .to_string()
            .contains("@handle only")
    );
}

#[test]
fn logs_last_and_tail_are_aliases() {
    for flag in ["--last", "--tail"] {
        let parsed = AgentsHarness::try_parse_from(["agents", "logs", "@coder", flag, "2"]);
        assert!(parsed.is_ok(), "{parsed:?}");
        assert!(matches!(
            parsed.unwrap().args.command,
            Some(AgentsSubcmd::Logs { tail: Some(2), .. })
        ));
    }
}

#[test]
fn create_from_worktree_channel_launches_in_place() {
    let args = create_args_for_current_channel("/repo-worktrees/feat-x", None, None);
    assert_eq!(args.launch.cohort.worktree, None);
    assert_eq!(args.launch.cohort.channel, None);
}

#[test]
fn create_from_main_checkout_derived_card_launches_in_place() {
    let mut agent = rimz::testkit::agent_state("claude", "caller", Timestamp::UNIX_EPOCH);
    agent.worktree_path = Some("/repo".to_owned());
    let args = create_args_for_current_channel("/repo", None, Some(agent));
    assert_eq!(args.launch.cohort.worktree, None);
    assert_eq!(args.launch.cohort.channel, None);
}

#[test]
fn create_from_named_channel_preserves_the_lane() {
    let mut agent = rimz::testkit::agent_state("claude", "caller", Timestamp::UNIX_EPOCH);
    agent.worktree_path = Some("/repo".to_owned());
    rimz::testkit::set_lane(&mut agent, "team-lane");
    let args = create_args_for_current_channel("/repo", None, Some(agent));
    assert_eq!(args.launch.cohort.worktree, None);
    assert_eq!(args.launch.cohort.channel.as_deref(), Some("team-lane"));
    let args =
        create_args_for_current_channel("/repo-worktrees/feat-x", Some("explicit-lane"), None);
    assert_eq!(args.launch.cohort.worktree, None);
    assert_eq!(args.launch.cohort.channel.as_deref(), Some("explicit-lane"));
}

#[test]
fn create_from_a_foreign_checkout_launches_in_its_own_lane() {
    let mut agent = rimz::testkit::agent_state("claude", "caller", Timestamp::UNIX_EPOCH);
    agent.worktree_path = Some("/code/other".to_owned());
    agent.lane = Some(rimz::worktree::own_lane(
        std::path::Path::new("/repo"),
        std::path::Path::new("/code/other"),
    ));
    let pinned = agent.lane.as_ref().and_then(rimz::ids::Lane::pin_name);
    assert_eq!(pinned, None, "a foreign own lane exports no RIMZ_CHANNEL");
    let args = create_args_for_current_channel(
        "/code/other",
        pinned.as_ref().map(rimz::ids::LaneName::as_str),
        Some(agent),
    );
    assert_eq!(args.launch.cohort.worktree, None);
    assert_eq!(
        args.launch.cohort.channel, None,
        "no named lane `other` is opened"
    );
}

fn create_args_for_current_channel(
    worktree: &str,
    explicit: Option<&str>,
    agent: Option<rimz::agents::AgentState>,
) -> AgentsArgs {
    let root = PathBuf::from("/repo");
    let workspace = rimz::ResolvedWorkspace {
        workspace_id: WorkspaceId::from_project_root(&root),
        project_root: root,
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Repo,
        worktree_root: PathBuf::from(worktree),
        worktree_branch: None,
        session_name: "test".to_owned(),
        mux_hint: None,
    };
    let current = crate::cli::current_channel_with(&workspace, explicit.map(str::to_owned), || {
        let agent = agent?;
        let caller = rimz::harness::ancestry::CallerIdentity {
            kind: agent.kind.clone(),
            launch_id: Some(agent.agent_id.clone()),
            pane_id: None,
            name: None,
            profile: None,
            role: None,
        };
        Some((caller, vec![agent]))
    });
    let create = rimz::address::create_mention(
        "@codex",
        None,
        current.as_deref().map(rimz::ids::LaneName::as_str),
    )
    .unwrap()
    .unwrap();
    let args = create_launch_args(create, "@codex", None, None, &current, "hi");
    assert_eq!(args.launch.spec.as_deref(), Some("codex"));
    assert_eq!(args.launch.prompt(), Some("hi"));
    args
}

#[test]
fn tier_flag_is_separate_from_the_concrete_model_flag() {
    let parsed = AgentsHarness::try_parse_from(["agents", "claude", "--tier", "senior"]);
    assert!(parsed.is_ok(), "{parsed:?}");
    assert!(
        AgentsHarness::try_parse_from(["agents", "claude", "--tier", "senior", "--model", "opus"])
            .is_err()
    );
}

fn planner_profiles() -> ProfilesConfig {
    let mut profiles = ProfilesConfig::default();
    profiles.0.insert(
        "planner".to_owned(),
        Profile {
            empty_dir: None,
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
            allowed_tools: None,
            env: Default::default(),
        },
    );
    profiles
}

fn parse_agents(argv: &[&str]) -> AgentsArgs {
    AgentsHarness::try_parse_from(argv)
        .expect("parse agents command")
        .args
}

#[test]
fn compact_refuses_unescaped_hyphen_instruction_and_accepts_double_dash_escape() {
    for instruction in ["--keep failing test names", "-x", "-"] {
        for argv in [
            vec![
                "rimz",
                "agents",
                "compact",
                "@coder",
                "--color",
                "never",
                instruction,
            ],
            vec![
                "rimz",
                "agents",
                "compact",
                "@coder",
                instruction,
                "--color",
                "never",
            ],
        ] {
            if instruction == "-" {
                // Lone `-` is not a flag and still parses as plain text.
                let cli = crate::cli::Cli::try_parse_from(argv).expect("parse lone dash");
                let Some(crate::cli::Subcmd::Agents(args)) = cli.subcommand else {
                    panic!("agents")
                };
                let Some(AgentsSubcmd::Compact {
                    instruction: actual,
                    ..
                }) = args.command
                else {
                    panic!("compact")
                };
                assert_eq!(actual.as_deref(), Some("-"));
            } else {
                let err = crate::cli::Cli::try_parse_from(argv)
                    .expect_err("hyphen instruction requires --");
                assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
            }
        }
    }
    let conflict = crate::cli::Cli::try_parse_from([
        "rimz",
        "agents",
        "compact",
        "@coder",
        "--hard",
        "--no-continue",
    ])
    .err()
    .map(|err| err.kind());
    assert_eq!(conflict, Some(clap::error::ErrorKind::ArgumentConflict));
    let args = parse_agents(&["rimz", "compact", "@me", "keep the plan", "--no-continue"]);
    let Some(AgentsSubcmd::Compact {
        instruction,
        no_continue,
        ..
    }) = args.command
    else {
        panic!("compact")
    };
    assert_eq!(
        (instruction.as_deref(), no_continue),
        (Some("keep the plan"), true)
    );
    for instruction in ["--keep failing test names", "-x", "-h", "--help", "--color"] {
        let args = parse_agents(&["rimz", "compact", "@coder", "--", instruction]);
        let Some(AgentsSubcmd::Compact {
            instruction: actual,
            ..
        }) = args.command
        else {
            panic!("compact")
        };
        assert_eq!(actual.as_deref(), Some(instruction));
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
            "--prompt",
            "",
            "   ",
        ] {
            for form in [
                vec!["--prompt".to_owned(), prompt.to_owned()],
                vec![format!("--prompt={prompt}")],
            ] {
                let mut argv = vec!["rimz".to_owned(), "agents".to_owned()];
                if verb {
                    argv.push("launch".to_owned());
                }
                argv.extend(["claude".to_owned(), "--model".to_owned(), "opus".to_owned()]);
                argv.extend(form.clone());
                argv.extend(["--".to_owned(), "--extra".to_owned(), "1".to_owned()]);
                match crate::cli::Cli::try_parse_from(&argv) {
                    Ok(cli) => {
                        let Some(crate::cli::Subcmd::Agents(args)) = cli.subcommand else {
                            failures.push(format!("{argv:?}: not agents"));
                            continue;
                        };
                        let launch = match args.command {
                            Some(AgentsSubcmd::Launch(launch)) => *launch,
                            None => args.launch,
                            other => {
                                failures.push(format!("{argv:?}: unexpected {other:?}"));
                                continue;
                            }
                        };
                        if launch.prompt() != Some(prompt)
                            || launch.overrides.model.as_deref() != Some("opus")
                            || launch.overrides.passthrough != ["--extra", "1"]
                        {
                            failures.push(format!(
                                "{argv:?}: got prompt={:?} model={:?} passthrough={:?}",
                                launch.prompt(),
                                launch.overrides.model,
                                launch.overrides.passthrough,
                            ));
                        }
                    }
                    Err(err) => failures.push(format!("{argv:?}: parse failed: {err}")),
                }
            }
        }
    }
    for conflict in [
        &["rimz", "agents", "claude", "--prompt", "hi", "pos"][..],
        &["rimz", "agents", "claude", "pos", "--prompt", "hi"],
        &[
            "rimz", "agents", "launch", "claude", "--prompt", "hi", "pos",
        ],
        &[
            "rimz", "agents", "claude", "--resume", "sess-1", "--prompt", "hi",
        ],
        &["rimz", "agents", "claude", "--resume", "--prompt", "hi"],
    ] {
        match crate::cli::Cli::try_parse_from(conflict) {
            Err(err) if err.kind() == ErrorKind::ArgumentConflict => {}
            other => failures.push(format!(
                "{conflict:?}: expected ArgumentConflict, got {other:?}"
            )),
        }
    }
    // Modes treat `--prompt` identically to positional PROMPT.
    let parsed_stay_ok =
        AgentsHarness::try_parse_from(["rimz", "claude", "--stay", "false", "--prompt", "go"]);
    match parsed_stay_ok {
        Ok(h) => {
            if let Err(err) = call_options(&h.args.launch) {
                failures.push(format!(
                    "--stay false --prompt go failed call_options: {err}"
                ));
            }
        }
        Err(err) => failures.push(format!("--stay false --prompt go failed parse: {err}")),
    }
    let parsed_stay_blank =
        AgentsHarness::try_parse_from(["rimz", "claude", "--stay", "false", "--prompt", "   "]);
    match parsed_stay_blank {
        Ok(h) => {
            if call_options(&h.args.launch).is_ok() {
                failures.push("--stay false --prompt '   ' should refuse blank prompt".to_owned());
            }
        }
        Err(err) => failures.push(format!("--stay false --prompt '   ' failed parse: {err}")),
    }
    let parsed_report_ok =
        AgentsHarness::try_parse_from(["rimz", "claude", "--report", "--prompt", "go"]);
    match parsed_report_ok {
        Ok(h) => {
            if let Err(err) = validate_report(&h.args.launch) {
                failures.push(format!(
                    "--report --prompt go failed validate_report: {err}"
                ));
            }
        }
        Err(err) => failures.push(format!("--report --prompt go failed parse: {err}")),
    }
    let parsed_stream_json = AgentsHarness::try_parse_from([
        "rimz",
        "claude",
        "-p",
        "--input-format",
        "stream-json",
        "--prompt",
        "go",
    ]);
    match parsed_stream_json {
        Ok(h) => match resolve_print_prompt(&h.args, InputFormat::StreamJson) {
            Err(err) => {
                let text = err.to_string();
                if !text.contains("--prompt") || text.contains("positional PROMPT") {
                    failures.push(format!("stream-json refusal wording wrong: {text}"));
                }
            }
            Ok(p) => failures.push(format!("stream-json accepted --prompt: {p:?}")),
        },
        Err(err) => failures.push(format!("stream-json --prompt failed parse: {err}")),
    }
    let missing_prompt = AgentsHarness::try_parse_from(["rimz", "claude", "-p"]).unwrap();
    let missing_err = resolve_print_prompt(&missing_prompt.args, InputFormat::Text)
        .unwrap_err()
        .to_string();
    if !missing_err.contains("--prompt") {
        failures.push(format!(
            "missing prompt error should name --prompt: {missing_err}"
        ));
    }
    // `rimz loop add`'s check sees `--prompt` right after `Cli::try_parse_from`.
    let dir = tempfile::tempdir().unwrap();
    let place = crate::cli::loop_launch::LoopLaunchPlace {
        project_root: dir.path(),
        each_worktree: false,
        worktree: None,
    };
    let tail = vec!["--stay=false".to_owned(), "--prompt=--neon".to_owned()];
    match crate::cli::loop_launch::check(
        rimz::config::LaunchKind::Agent,
        Some("claude"),
        &tail,
        &place,
    ) {
        Ok(checked) => {
            if !checked.prompt {
                failures.push(format!("loop_launch::check missed --prompt: {checked:?}"));
            }
        }
        Err(err) => failures.push(format!("loop_launch::check rejected --prompt: {err}")),
    }
    // Sibling `agents explain --prompt` remains its boolean flag.
    let explain = parse_agents(&["rimz", "explain", "claude", "--prompt"]);
    assert!(matches!(explain.command, Some(AgentsSubcmd::Explain(_))));
    assert!(
        AgentsHarness::try_parse_from(["rimz", "explain", "claude", "--prompt", "not-a-value"])
            .is_err()
    );
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn launch_refuses_unescaped_hyphen_prompt_and_keeps_passthrough() {
    for prompt in ["--dry-run first", "-x"] {
        for argv in [
            vec!["rimz", "claude", "--model", "opus", prompt],
            vec!["rimz", "claude", prompt, "--model", "opus"],
        ] {
            let err =
                AgentsHarness::try_parse_from(&argv).expect_err("hyphen prompt needs --prompt");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
        }
    }
    for argv in [
        vec!["rimz", "claude", "--model", "opus", "plain prompt"],
        vec!["rimz", "claude", "plain prompt", "--model", "opus"],
    ] {
        let args = parse_agents(&argv);
        assert_eq!(args.launch.spec.as_deref(), Some("claude"));
        assert_eq!(args.launch.prompt(), Some("plain prompt"));
        assert_eq!(args.launch.overrides.model.as_deref(), Some("opus"));
    }
    // Without `allow_hyphen_values`, clap parses attached short options as those flags.
    let attached = parse_agents(&["rimz", "claude", "-wfeat", "-nbob"]);
    assert_eq!(attached.launch.cohort.worktree.as_deref(), Some("feat"));
    assert_eq!(attached.launch.name.as_deref(), Some("bob"));
    assert!(attached.launch.prompt().is_none());
    for prompt in ["--model", "-h", "--help"] {
        let args = parse_agents(&["rimz", "claude", "--", prompt]);
        assert!(args.launch.prompt().is_none());
        assert_eq!(args.launch.overrides.passthrough, [prompt]);
    }
}

#[test]
fn profiles_parse_as_agent_profile_listings_without_legacy_aliases() {
    let args = parse_agents(&["rimz", "profiles", "--json", "--path"]);
    assert!(matches!(
        args.command,
        Some(AgentsSubcmd::Profiles {
            json: true,
            path: true,
            teams: false
        })
    ));
    let args = parse_agents(&["rimz", "profiles", "--teams"]);
    assert!(matches!(
        args.command,
        Some(AgentsSubcmd::Profiles { teams: true, .. })
    ));
    for command in ["specs", "types"] {
        let args = parse_agents(&["rimz", command]);
        assert!(args.command.is_none());
        assert_eq!(args.launch.spec.as_deref(), Some(command));
    }
}

#[test]
fn list_all_widens_to_every_lane() {
    let args = parse_agents(&["rimz", "list", "--all"]);
    assert!(matches!(
        args.command,
        Some(AgentsSubcmd::List { all: true, .. })
    ));

    // A scope and a worktree each already name one lane, so `--all` conflicts.
    for narrowing in [
        vec!["rimz", "--all", "#auth"],
        vec!["rimz", "--all", "-w", "auth"],
        vec!["rimz", "list", "--all", "#auth"],
        vec!["rimz", "list", "--all", "-w", "auth"],
    ] {
        assert!(
            AgentsHarness::try_parse_from(&narrowing).is_err(),
            "`{narrowing:?}` must refuse --all beside a lane"
        );
    }
}

#[test]
fn agent_profiles_list_only_agent_profiles_with_descriptions() {
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "planner".to_owned(),
        Profile {
            empty_dir: None,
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
            description: Some("Plans the root lane".to_owned()),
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
            allowed_tools: None,
            env: Default::default(),
        },
    );
    machine.subagents.profiles.0.insert(
        "child-only".to_owned(),
        Profile {
            empty_dir: None,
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
            agent: "codex".to_owned(),
            description: Some("Child profile".to_owned()),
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
            allowed_tools: None,
            env: Default::default(),
        },
    );

    let profiles = crate::cli::profile_report::available_profiles(
        &machine.agents.profiles,
        &machine.agents.commands,
        &rimz::config::AgentSpecSources::default(),
        rimz::config::effective::ProfileScope::Agents,
    );
    assert!(!profiles.iter().any(|entry| entry.source == "kind"));
    assert!(profiles.iter().any(|entry| {
        entry.name == "planner"
            && entry.source == "profile"
            && entry.description.as_deref() == Some("Plans the root lane")
    }));
    assert!(!profiles.iter().any(|entry| entry.name == "child-only"));
}

#[test]
fn stop_when_idle_takes_an_optional_duration_or_off() {
    use super::stop::WhenIdle;
    let minutes = |minutes: u64| Some(WhenIdle::After(Duration::from_secs(minutes * 60)));
    for (argv, expected) in [
        (&["stop", "@coder"][..], None),
        (&["stop", "@coder", "--when-idle"], minutes(3)),
        (&["stop", "@coder", "--when-idle", "5m"], minutes(5)),
        (&["stop", "@coder", "--when-idle=2h"], minutes(120)),
        (&["stop", "--when-idle", "5m", "@coder"], minutes(5)),
        (
            &["stop", "@coder", "--when-idle", "0s"],
            Some(WhenIdle::After(Duration::ZERO)),
        ),
        (
            &["stop", "@coder", "--when-idle", "off"],
            Some(WhenIdle::Off),
        ),
    ] {
        let argv = [&["rimz"][..], argv].concat();
        let Some(AgentsSubcmd::Stop {
            reference,
            all,
            when_idle,
            ..
        }) = parse_agents(&argv).command
        else {
            panic!("stop")
        };
        assert_eq!(
            (reference.as_deref(), all),
            (Some("@coder"), false),
            "{argv:?}"
        );
        assert_eq!(when_idle, expected, "{argv:?}");
    }

    for argv in [
        vec!["rimz", "stop", "--when-idle", "@me"],
        vec!["rimz", "stop", "--when-idle=@me"],
    ] {
        let Some(AgentsSubcmd::Stop {
            reference,
            when_idle,
            ..
        }) = parse_agents(&argv).command
        else {
            panic!("stop")
        };
        assert_eq!(
            super::stop::normalize_stop(reference, when_idle).unwrap(),
            ("@me".to_owned(), minutes(3))
        );
    }
    for argv in [
        &["rimz", "stop", "@coder", "--when-idle", "soon"][..],
        &["rimz", "stop", "@coder", "--all", "--when-idle"],
        &["rimz", "stop", "@coder", "--when-idle", "5m", "--all"],
    ] {
        assert!(AgentsHarness::try_parse_from(argv).is_err(), "{argv:?}");
    }
}

fn parse_helper_argv(argv: Vec<String>) -> AgentsArgs {
    let argv = std::iter::once("rimz".to_owned()).chain(argv);
    let parsed = crate::cli::Cli::try_parse_from(argv).expect("parse helper argv");
    let Some(crate::cli::Subcmd::Agents(args)) = parsed.subcommand else {
        panic!("expected agents subcommand");
    };
    *args
}

#[test]
fn hidden_helper_requests_round_trip_through_cli() {
    use rimz::agents::LifecycleRefreshRequest;
    use rimz::harness::AutoContinueRequest;
    use rimz::harness::auto_redeem::{AutoRedeemRequest, RedeemReason};
    use rimz::harness::budget::BudgetParkRequest;
    use rimz::harness::idle_compact::IdleCompactRequest;
    use rimz::harness::run_timeout::RunTimeoutRequest;
    use rimz::sidebar::refresh::usage::AccountUsageRefreshRequest;

    let workspace_id = WorkspaceId::from_project_root(Path::new("/workspace with spaces"));
    let kind = AgentKind::new_unchecked("codex");
    let agent_id = AgentSessionId::from("session -- 1");
    let pane_id = PaneId::parse("tmux:%3").unwrap();

    let keepalive = rimz::harness::cache_keepalive::CacheKeepaliveRequest {
        workspace_id: workspace_id.clone(),
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane_id.clone(),
        anchor: "2026-01-02T03:04:05Z".parse().unwrap(),
        label: "@coder".into(),
        forced: true,
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "cache-keepalive",
        &keepalive,
    ));
    let Some(AgentsSubcmd::CacheKeepalive(args)) = parsed.command else {
        panic!("expected cache-keepalive");
    };
    assert_eq!(args.request, keepalive);

    let idle_stop = rimz::harness::idle_stop::IdleStopHelperRequest {
        workspace_id: workspace_id.clone(),
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane_id.clone(),
        label: "@coder # lane".into(),
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "idle-stop",
        &idle_stop,
    ));
    let Some(AgentsSubcmd::IdleStop(args)) = parsed.command else {
        panic!("expected idle-stop");
    };
    assert_eq!(args.request, idle_stop);

    let auto_continue = AutoContinueRequest {
        workspace_id: workspace_id.clone(),
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane_id.clone(),
        message_id: Some(MessageId::parse("msg_0123456789abcdef").unwrap()),
        parked_since: "2026-01-02T03:04:05Z".parse().unwrap(),
        text: "--resume with spaces".to_owned(),
        reason: "overloaded_backoff_retry".to_owned(),
        label: Some("@coder # lane".to_owned()),
        last_prompt_at: None,
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "auto-continue",
        &auto_continue,
    ));
    let Some(AgentsSubcmd::AutoContinue(args)) = parsed.command else {
        panic!("expected auto-continue");
    };
    assert_eq!(args.request, auto_continue);

    let idle_compact = IdleCompactRequest {
        workspace_id: workspace_id.clone(),
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane_id.clone(),
        command: "/compact --keep cache".to_owned(),
        occupied_tokens: 81_234,
        label: "@coder".to_owned(),
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "idle-compact",
        &idle_compact,
    ));
    let Some(AgentsSubcmd::IdleCompact(args)) = parsed.command else {
        panic!("expected idle-compact");
    };
    assert_eq!(args.request, idle_compact);

    let auto_redeem = AutoRedeemRequest {
        workspace_id: workspace_id.clone(),
        login: rimz::ids::LoginKey::default_for(kind.clone()),
        reason: RedeemReason::ScheduledRedeem,
        request_id: "018f7f2e-7b3a-7cc0-8ec1-000000000001".parse().unwrap(),
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "auto-redeem",
        &auto_redeem,
    ));
    let Some(AgentsSubcmd::AutoRedeem(args)) = parsed.command else {
        panic!("expected auto-redeem");
    };
    assert_eq!(args.request, auto_redeem);

    let budget_park = BudgetParkRequest {
        workspace_id: workspace_id.clone(),
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane_id.clone(),
        at_cost: Some(12.75),
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "budget-park",
        &budget_park,
    ));
    let Some(AgentsSubcmd::BudgetPark(args)) = parsed.command else {
        panic!("expected budget-park");
    };
    assert_eq!(args.request, budget_park);

    let run_timeout = RunTimeoutRequest {
        workspace_id: workspace_id.clone(),
        run_id: RunId::parse("run_0123456789abcdef0123456789abcdef").unwrap(),
        interrupted_at: None,
        turn_started_at: None,
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "run-timeout",
        &run_timeout,
    ));
    let Some(AgentsSubcmd::RunTimeout(args)) = parsed.command else {
        panic!("expected run-timeout");
    };
    assert_eq!(args.request, run_timeout);

    let orphan_subagent = OrphanSubagentRequest {
        workspace_id: workspace_id.clone(),
        child_kind: kind.clone(),
        child_agent_id: agent_id.clone(),
        parent_agent_id: AgentSessionId::from("parent -- 1"),
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "orphan-subagent",
        &orphan_subagent,
    ));
    let Some(AgentsSubcmd::OrphanSubagent(args)) = parsed.command else {
        panic!("expected orphan-subagent");
    };
    assert_eq!(args.request, orphan_subagent);

    let refresh_usage = AccountUsageRefreshRequest {
        sub_provider: None,
        workspace_id: workspace_id.clone(),
        login: rimz::ids::LoginKey::default_for(kind.clone()),
        claim_id: "018f7f2e-7b3a-7cc0-8ec1-000000000002".parse().unwrap(),
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "refresh-usage",
        &refresh_usage,
    ));
    let Some(AgentsSubcmd::RefreshUsage(args)) = parsed.command else {
        panic!("expected refresh-usage");
    };
    assert_eq!(args.request, refresh_usage);

    let refresh_context = LifecycleRefreshRequest {
        kind,
        session_id: "session -- 1".to_owned(),
        workspace_id,
        model: Some("gpt 5 -- fast".to_owned()),
        server_url: Some("http://127.0.0.1:4096/path with spaces".to_owned()),
    };
    let parsed = parse_helper_argv(rimz::child_process::agent_helper_argv(
        "refresh-context",
        &refresh_context,
    ));
    assert_eq!(
        parsed.scope(),
        (
            "agents refresh-context",
            Some(refresh_context.session_id.as_str()),
            Some(refresh_context.kind.as_str()),
        )
    );
    let Some(AgentsSubcmd::RefreshContext(args)) = parsed.command else {
        panic!("expected refresh-context");
    };
    assert_eq!(args.request, refresh_context);

    let root = crate::cli::Cli::command();
    let drain = root
        .find_subcommand("hooks")
        .unwrap()
        .find_subcommand("drain")
        .unwrap();
    assert!(drain.is_hide_set());
    for once in [false, true] {
        let mut argv = vec![
            "rimz",
            "hooks",
            "drain",
            "--project-root",
            "/workspace with spaces",
        ];
        if once {
            argv.push("--once");
        }
        let parsed = crate::cli::Cli::try_parse_from(argv).unwrap();
        let Some(crate::cli::Subcmd::Hooks(args)) = parsed.subcommand else {
            panic!("expected hooks drain");
        };
        assert_eq!(args.scope(), ("hooks drain", None));
    }
    let parsed = crate::cli::Cli::try_parse_from([
        "rimz",
        "hooks",
        "apply",
        "--recover-from",
        "{\"generation\":0,\"offset\":0}",
    ])
    .unwrap();
    let Some(crate::cli::Subcmd::Hooks(args)) = parsed.subcommand else {
        panic!("expected hooks apply");
    };
    assert_eq!(args.scope(), ("hooks apply", None));
}

fn assert_clap_error(argv: &[&str], kind: clap::error::ErrorKind) {
    let err = AgentsHarness::try_parse_from(argv).expect_err("invalid form");
    assert_eq!(err.kind(), kind, "{argv:?}");
}

#[test]
fn reserved_agent_words_name_current_verbs() {
    let command = AgentsHarness::command();
    let mut verbs = BTreeSet::new();
    for subcommand in command.get_subcommands() {
        verbs.insert(subcommand.get_name().to_owned());
        verbs.extend(subcommand.get_all_aliases().map(str::to_owned));
    }
    for word in rimz::agents::petname::RESERVED_AGENT_WORDS {
        if *word == "term" {
            continue;
        }
        assert!(
            verbs.contains(*word),
            "reserved word `{word}` is not an agents verb"
        );
    }
}

mod parse {
    use super::*;

    #[test]
    fn global_root_override_remains_and_top_level_flag_is_removed() {
        let parsed =
            crate::cli::Cli::try_parse_from(["rimz", "agents", "--root", "/repo", "claude"])
                .expect("global root override");
        assert_eq!(parsed.global.root.as_deref(), Some(Path::new("/repo")));
        assert!(
            crate::cli::Cli::try_parse_from(["rimz", "agents", "claude", "task", "--top-level"])
                .is_err()
        );
    }

    #[test]
    fn launch_forms_parse_public_contract() {
        let _ = parse_agents(&["rimz", "claude", "task", "--cwd", "/tmp/clean"]);
        let (request, _) = into_supervised_request(parse_agents(&[
            "rimz",
            "claude",
            "task",
            "-p",
            "--cwd",
            "/tmp/clean",
        ]))
        .unwrap();
        assert_eq!(request.cwd.as_deref(), Some(Path::new("/tmp/clean")));
        for flag in ["--worktree=demo", "--continue", "--existing"] {
            let error =
                AgentsHarness::try_parse_from(["rimz", "claude", "--cwd", "/tmp/clean", flag])
                    .unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
        let argv: Vec<_> = "rimz claude,codex+term fix-tests --worktree=docs --bg"
            .split_ascii_whitespace()
            .collect();
        let args = parse_agents(&argv);
        assert_eq!(
            [
                args.launch.spec.as_deref(),
                args.launch.prompt(),
                args.launch.cohort.worktree.as_deref()
            ],
            [Some("claude,codex+term"), Some("fix-tests"), Some("docs")]
        );
        assert!(args.launch.cohort.bg);

        let argv: Vec<_> = "rimz claude fix-auth --worktree review-12 --model opus --description port-auth --effort high --system-prompt-file /abs/prompt.md -p --max-turns 3 --retries 2 --verify true --max-attempts 4 -n swift-otter"
            .split_ascii_whitespace()
            .collect();
        let args = parse_agents(&argv);
        assert_eq!(
            (
                args.launch.spec.as_deref(),
                args.launch.prompt(),
                args.launch.cohort.worktree.as_deref(),
                args.launch.overrides.model.as_deref(),
                args.launch.cohort.description.as_deref(),
                args.launch.overrides.effort.as_deref(),
                args.launch.overrides.system_prompt_file.as_deref(),
                args.launch.max_turns,
            ),
            (
                Some("claude"),
                Some("fix-auth"),
                Some("review-12"),
                Some("opus"),
                Some("port-auth"),
                Some("high"),
                Some(Path::new("/abs/prompt.md")),
                Some(3),
            )
        );
        assert_eq!(
            (
                args.launch.retries,
                args.launch.verify.as_deref(),
                args.launch.max_attempts,
                args.launch.name.as_deref(),
            ),
            (Some(2), Some("true"), Some(4), Some("swift-otter"),)
        );
        for argv in [
            &[
                "rimz",
                "claude",
                "fix-auth",
                "--from-pr",
                "https://gitlab.com/org/repo/-/merge_requests/12",
            ][..],
            &["rimz", "claude", "--from-pr=42"],
            &["rimz", "claude", "--from-pr", "42"],
            &["rimz", "claude", "--from-pr"],
        ] {
            let error =
                AgentsHarness::try_parse_from(argv).expect_err("a launch names a local tree");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
            assert!(
                error
                    .to_string()
                    .contains("rimz worktree new --from-pr <PR>"),
                "{argv:?}: {error}"
            );
        }
        for argv in [
            &["rimz", "claude", "--fresh"][..],
            &["rimz", "claude", "--fresh=1"],
            &["rimz", "claude", "fix-auth", "--fresh"],
            &["rimz", "claude", "--fresh", "fix-auth"],
            &["rimz", "claude", "-w", "demo", "--fresh", "fix-auth"],
            &["rimz", "launch", "claude", "--fresh"],
            &["rimz", "launch", "claude", "fix-auth", "--fresh=x"],
        ] {
            let error = AgentsHarness::try_parse_from(argv)
                .expect_err("retired --fresh must fail with UnknownArgument");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}: {error}"
            );
            assert!(
                error.to_string().contains("--existing"),
                "{argv:?}: {error}"
            );
        }

        let resume = parse_agents(&["rimz", "forge", "--continue"]);
        let scoped = parse_agents(&[
            "rimz",
            "forge",
            "--worktree=restore-living-team",
            "--continue",
        ]);
        assert!(resume.launch.cohort.continue_cohort && scoped.launch.cohort.continue_cohort);
        assert_eq!(
            scoped.launch.cohort.worktree.as_deref(),
            Some("restore-living-team")
        );
    }

    #[test]
    fn launch_verb_and_bare_form_parse_the_same_payload() {
        let bare = parse_agents(&["rimz", "claude", "ship", "-p"]);
        let verb = parse_agents(&["rimz", "launch", "claude", "ship", "-p"]);
        let Some(AgentsSubcmd::Launch(verb)) = verb.command else {
            panic!("launch verb");
        };

        assert_eq!(bare.launch, *verb);
    }

    #[test]
    fn launch_overrides_conflict_with_resume() {
        for override_args in [
            vec!["--ask"],
            vec!["--yolo"],
            vec!["--model", "opus"],
            vec!["--effort", "high"],
            vec!["--fast"],
            vec!["--no-fast"],
            vec!["--isolation", "host"],
            vec!["--harness", "claude"],
            vec!["--tier", "senior"],
            vec!["ship"],
        ] {
            for prefix in [vec!["rimz", "claude"], vec!["rimz", "launch", "claude"]] {
                let mut argv = prefix;
                argv.push("--continue");
                argv.extend_from_slice(&override_args);
                let args = parse_agents(&argv);
                let launch = match &args.command {
                    Some(AgentsSubcmd::Launch(launch)) => launch.as_ref(),
                    _ => &args.launch,
                };
                assert!(launch.cohort.continue_cohort);
                validate_resume_inputs(launch).unwrap();
            }
        }
        for (override_args, message) in [
            (
                vec!["--system-prompt-file", "base.md"],
                "resume takes system-prompt files from the current profile; update the profile or launch fresh instead of passing `--system-prompt-file`",
            ),
            (
                vec!["--append-system-prompt-file", "fragment.md"],
                "resume takes system-prompt files from the current profile; update the profile or launch fresh instead of passing `--append-system-prompt-file`",
            ),
            (
                vec!["--", "--foo"],
                "resume does not accept passthrough arguments after `--`; put supported settings in the profile or launch fresh",
            ),
        ] {
            let mut argv = vec!["rimz", "claude", "--continue"];
            argv.extend_from_slice(&override_args);
            let args = parse_agents(&argv);
            let error =
                validate_resume_inputs(&args.launch).expect_err("resume refuses this input");
            assert_eq!(error.to_string(), message);
        }
        assert_clap_error(
            &["rimz", "claude", "--ask", "--yolo"],
            clap::error::ErrorKind::ArgumentConflict,
        );
        assert_clap_error(
            &["rimz", "claude", "--continue", "--ask", "--yolo"],
            clap::error::ErrorKind::ArgumentConflict,
        );
        assert_clap_error(
            &["rimz", "claude", "--fast", "--no-fast"],
            clap::error::ErrorKind::ArgumentConflict,
        );
    }

    #[test]
    fn existing_launch_parses_and_conflicts_with_resume() {
        for argv in [
            vec!["rimz", "forge", "--existing"],
            vec!["rimz", "forge", "--worktree=topic", "--existing"],
        ] {
            assert!(parse_agents(&argv).launch.cohort.existing);
        }
        assert_clap_error(
            &["rimz", "forge", "-w", "topic", "--existing", "--continue"],
            clap::error::ErrorKind::ArgumentConflict,
        );
        let supervised =
            parse_agents(&["rimz", "claude", "ship", "-w", "topic", "--existing", "-p"]);
        let accepted =
            into_supervised_request(supervised).is_ok_and(|(request, _)| request.existing);
        let refusals = [
            vec!["rimz", "claude", "ship", "--existing", "-p"],
            vec!["rimz", "claude", "ship", "--worktree=", "--existing", "-p"],
        ]
        .map(|argv| {
            into_supervised_request(parse_agents(&argv))
                .err()
                .map(|error| error.to_string())
        });
        assert_eq!(
            (accepted, refusals),
            (
                true,
                ["--existing needs a named worktree (-w NAME)"; 2]
                    .map(|message| Some(message.to_owned()))
            )
        );
    }

    #[test]
    fn from_trunk_needs_a_worktree_and_reaches_both_launch_paths() {
        let bare = parse_agents(&["rimz", "claude", "-w", "--from-trunk", "fix it"]);
        assert_eq!(
            (
                bare.launch.cohort.worktree.as_deref(),
                bare.launch.from_trunk,
                bare.launch.prompt(),
            ),
            (Some(""), true, Some("fix it"))
        );
        let supervised = parse_agents(&[
            "rimz",
            "claude",
            "ship",
            "-w",
            "topic",
            "--from-trunk",
            "-p",
        ]);
        assert!(into_supervised_request(supervised).is_ok_and(|(request, _)| request.from_trunk));
        assert_clap_error(
            &["rimz", "claude", "--from-trunk"],
            clap::error::ErrorKind::MissingRequiredArgument,
        );
        for conflict in [&["--continue"][..], &["--cwd", "/tmp"]] {
            let argv = [
                &["rimz", "claude", "-w", "topic", "--from-trunk"][..],
                conflict,
            ]
            .concat();
            assert_clap_error(&argv, clap::error::ErrorKind::ArgumentConflict);
        }
        assert_clap_error(
            &["rimz", "claude", "--channel", "docs", "--from-trunk"],
            clap::error::ErrorKind::ArgumentConflict,
        );
    }

    #[test]
    fn lane_resume_forms_parse_public_contract() {
        let scoped = parse_agents(&["rimz", "resume", "#docs"]);
        assert!(matches!(
            scoped.command,
            Some(AgentsSubcmd::Resume {
                scope: Some(scope),
                worktree: None,
                bg: false,
                fresh: false,
                account: None,
                overrides,
            })
                if scope == "#docs" && overrides == SessionResumeOverrides::default()
        ));
        assert_clap_error(
            &["rimz", "resume", "--from-pr", "69"],
            clap::error::ErrorKind::UnknownArgument,
        );
    }

    #[test]
    fn lane_resume_fresh_preserves_scope_and_background_options() {
        for argv in [
            vec!["rimz", "resume", "#docs", "--fresh", "--bg"],
            vec!["rimz", "resume", "-w", "docs", "--fresh", "--bg"],
        ] {
            let args = parse_agents(&argv);
            assert!(matches!(
                args.command,
                Some(AgentsSubcmd::Resume {
                    bg: true,
                    fresh: true,
                    ..
                })
            ));
        }
    }

    #[test]
    fn invalid_launch_forms_report_clap_contracts() {
        use clap::error::ErrorKind::{ArgumentConflict, MissingRequiredArgument};

        for (argv, kind) in [
            (&["rimz", "launch"][..], MissingRequiredArgument),
            (&["rimz", "list", "#docs", "--all"][..], ArgumentConflict),
            (&["rimz", "attribution", "--json", "--md"], ArgumentConflict),
            (
                &["rimz", "show", "swift-otter", "--ansi"],
                MissingRequiredArgument,
            ),
            (
                &["rimz", "claude", "hi", "--output-format", "json"],
                MissingRequiredArgument,
            ),
            (
                &["rimz", "claude", "hi", "--retries", "1"],
                MissingRequiredArgument,
            ),
            (
                &["rimz", "claude", "hi", "-p", "--retries", "1", "--bg"],
                ArgumentConflict,
            ),
            (
                &["rimz", "claude", "hi", "-p", "--verify", "true", "--bg"],
                ArgumentConflict,
            ),
            (
                &["rimz", "claude", "hi", "-p", "--max-attempts", "2"],
                MissingRequiredArgument,
            ),
            (
                &["rimz", "wait", "codex", "--from-start"],
                MissingRequiredArgument,
            ),
            (
                &["rimz", "wait", "otter", "--any", "--stream"],
                ArgumentConflict,
            ),
            (&["rimz", "wait"], MissingRequiredArgument),
            (
                &["rimz", "claude", "--new-pane", "--new-tab"],
                ArgumentConflict,
            ),
        ] {
            assert_clap_error(argv, kind);
        }
        for override_args in [
            &["--channel=design"][..],
            &["--name", "swift-otter"],
            &["--description", "work"],
            &["--budget", "5"],
            &["-p"],
        ] {
            let argv = [vec!["rimz", "claude", "--continue"], override_args.to_vec()].concat();
            assert_clap_error(&argv, ArgumentConflict);
        }
    }

    #[test]
    fn invalid_supervised_output_combinations_fail_fast() {
        for (argv, output, fragment) in [
            (
                &["rimz", "claude", "hi", "-p", "--retries", "1"][..],
                OutputFormat::StreamJson,
                "choose text or json",
            ),
            (
                &["rimz", "claude", "hi", "-p", "--verify", "true"],
                OutputFormat::StreamJson,
                "choose text or json",
            ),
            (
                &[
                    "rimz",
                    "claude",
                    "hi",
                    "-p",
                    "--verify",
                    "true",
                    "--max-attempts",
                    "0",
                ],
                OutputFormat::Text,
                "at least 1",
            ),
        ] {
            let args = parse_agents(argv);
            let err = validate_supervised_output(&args, output).expect_err("reject output");
            assert!(err.to_string().contains(fragment), "{argv:?}: {err:#}");
        }
    }

    #[test]
    fn report_flag_parses_three_states_without_eating_prompt_and_retires_detach() {
        let bare = parse_agents(&["rimz", "claude", "--report", "fix the bug"]);
        assert_eq!(bare.launch.cohort.report, Some(true));
        assert_eq!(bare.launch.prompt(), Some("fix the bug"));

        let trailing = parse_agents(&["rimz", "claude", "fix the bug", "--report"]);
        assert_eq!(trailing.launch.cohort.report, Some(true));
        assert_eq!(trailing.launch.prompt(), Some("fix the bug"));

        let eq_true = parse_agents(&["rimz", "claude", "--report=true", "fix the bug"]);
        assert_eq!(eq_true.launch.cohort.report, Some(true));
        assert_eq!(eq_true.launch.prompt(), Some("fix the bug"));

        let eq_false = parse_agents(&["rimz", "claude", "--report=false", "fix the bug"]);
        assert_eq!(eq_false.launch.cohort.report, Some(false));
        assert_eq!(eq_false.launch.prompt(), Some("fix the bug"));

        let absent = parse_agents(&["rimz", "claude", "fix the bug"]);
        assert_eq!(absent.launch.cohort.report, None);

        for argv in [
            &["rimz", "claude", "--detach", "fix"][..],
            &["rimz", "claude", "fix", "--detach"],
            &["rimz", "claude", "fix", "--stay", "false", "--detach"],
            &["rimz", "launch", "claude", "fix", "--detach"],
        ] {
            let err = AgentsHarness::try_parse_from(argv)
                .expect_err("retired --detach must fail with UnknownArgument");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}: {err}"
            );
            let rendered = err.to_string();
            assert!(
                rendered.contains("no report by default") && rendered.contains("--report=false"),
                "{argv:?}: {rendered}"
            );
        }
    }

    #[test]
    fn report_is_refused_where_no_launch_task_exists_to_report_on() {
        for (argv, error) in [
            (
                &["rimz", "claude", "hi", "-p", "--report"][..],
                "--report cannot be combined with `-p`: a foreground print run prints its answer inline; use `--stay false` instead of `-p`, or drop --report",
            ),
            (
                &["rimz", "claude", "hi", "-p", "--report=false"],
                "--report cannot be combined with `-p`: a foreground print run prints its answer inline; use `--stay false` instead of `-p`, or drop --report",
            ),
            (
                &["rimz", "claude", "hi", "-p", "--bg", "--report=false"],
                "--report cannot be combined with `-p`: a foreground print run prints its answer inline; use `--stay false` instead of `-p`, or drop --report",
            ),
            (
                &["rimz", "claude", "--continue", "--report"],
                "--report cannot be combined with --continue: a resumed cohort has no launch task to report on; drop --report",
            ),
            (
                &["rimz", "claude", "--continue", "--report=false"],
                "--report cannot be combined with --continue: a resumed cohort has no launch task to report on; drop --report",
            ),
            (
                &["rimz", "claude", "--report"],
                "--report requires a prompt: without a launch task there is nothing to report on; add a prompt, or drop --report",
            ),
            (
                &["rimz", "claude", "--report=false"],
                "--report requires a prompt: without a launch task there is nothing to report on; add a prompt, or drop --report",
            ),
            (
                &["rimz", "claude", " \t", "--report"],
                "--report requires a prompt: without a launch task there is nothing to report on; add a prompt, or drop --report",
            ),
        ] {
            let args = parse_agents(argv);
            let err = validate_report(&args.launch).expect_err("refuse report");
            assert_eq!(err.to_string(), error, "{argv:?}");
        }
        for argv in [
            &["rimz", "claude", "hi", "--report"][..],
            &["rimz", "claude", "hi", "--report=false"],
            &["rimz", "claude", "hi", "--stay", "false", "--report=false"],
            &[
                "rimz",
                "claude",
                "--stay",
                "false",
                "--stdin",
                "--report=false",
            ],
            &["rimz", "claude", "--continue"],
            &["rimz", "claude", "-p"],
        ] {
            let args = parse_agents(argv);
            validate_report(&args.launch).unwrap_or_else(|err| panic!("{argv:?}: {err:#}"));
        }
    }

    #[test]
    fn call_options_take_their_forms_and_refuse_what_cannot_carry_them() {
        use clap::error::ErrorKind::{ArgumentConflict, ValueValidation};
        use rimz::harness::block::Stay;

        for (argv, kind) in [
            (
                &["rimz", "claude", "hi", "-p", "--stay", "false"][..],
                ArgumentConflict,
            ),
            (
                &["rimz", "claude", "--resume", "sess", "--stay", "10m"],
                ArgumentConflict,
            ),
            (
                &["rimz", "claude", "--continue", "--schema", "{}"],
                ArgumentConflict,
            ),
            (
                &["rimz", "claude", "--continue", "--timeout", "1h"],
                ArgumentConflict,
            ),
            (
                &["rimz", "claude", "--resume", "sess", "--timeout", "1h"],
                ArgumentConflict,
            ),
            (&["rimz", "claude", "hi", "--stay", "soon"], ValueValidation),
        ] {
            assert_clap_error(argv, kind);
        }
        let soon = AgentsHarness::try_parse_from(["rimz", "claude", "hi", "--stay", "soon"])
            .expect_err("a stay no form spells");
        assert!(
            soon.to_string().contains(
                "expected `true`, `false`, or a rest such as `10m`: unknown duration unit `soon`; use s/m/h/d"
            ),
            "{soon}"
        );
        let schema_file = tempfile::NamedTempFile::new().unwrap();
        let file_type = "  {\n    // verdict comment\n    verdict: 'pass' | 'fail',\n  }";
        std::fs::write(schema_file.path(), format!("{file_type}\n\n")).unwrap();
        let schema_path = schema_file.path().to_str().unwrap();
        let blank_lead_bad_file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(blank_lead_bad_file.path(), "\n  bogus\n").unwrap();
        let blank_lead_bad_path = blank_lead_bad_file.path().to_str().unwrap();
        let bad_file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(bad_file.path(), r#"{"type":"string"}"#).unwrap();
        let bad_path = bad_file.path().to_str().unwrap();
        let unreadable_file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(unreadable_file.path(), [0xff, 0xfe]).unwrap();
        let unreadable_path = unreadable_file.path().to_str().unwrap();
        let schema_dir = tempfile::tempdir().unwrap();
        let schema_dir_path = schema_dir.path().to_str().unwrap();
        let json_object_text_msg = "JSON Schema is no longer accepted; write a type string \
                                    such as `{ verdict: 'pass' | 'fail' }` (text that parses \
                                    as a JSON object reads as JSON Schema; use unquoted keys \
                                    such as `{ kind: 'ping' }` for an object type of literals)";
        let bad_file_err = format!("--schema `{bad_path}`: {json_object_text_msg}");
        let blank_lead_bad_err =
            format!("--schema `{blank_lead_bad_path}`: line 2, column 3: unknown type `bogus`");
        let retired_inline_err = format!(
            "--schema `{{\"type\": \"object\"}}` is neither a file nor a valid type: \
             {json_object_text_msg}"
        );
        for (argv, error) in [
            (
                &["rimz", "claude", "hi", "-p", "--bg"][..],
                "`-p --bg` is retired: `--stay false` starts the run that closes once a turn ends \
                 with nothing owed",
            ),
            (
                &["rimz", "claude", "--schema", "object"],
                "--schema needs a prompt: the answer it asks for is the prompt's",
            ),
            (
                &[
                    "rimz",
                    "claude",
                    "hi",
                    "--schema",
                    "/nonexistent/answer.type",
                ],
                "--schema `/nonexistent/answer.type` is neither a file nor a valid type: line 1, \
                 column 1: unexpected `/`; expected a type",
            ),
            (
                &["rimz", "claude", "hi", "--schema", "{ not valid"],
                "--schema `{ not valid` is neither a file nor a valid type: line 1, column 7: \
                 expected `:` after field `not`",
            ),
            (
                &["rimz", "claude", "hi", "--schema", r#"{"type": "object"}"#],
                retired_inline_err.as_str(),
            ),
            (
                &["rimz", "claude", "hi", "--schema", bad_path],
                bad_file_err.as_str(),
            ),
            (
                &["rimz", "claude", "hi", "--schema", blank_lead_bad_path],
                blank_lead_bad_err.as_str(),
            ),
        ] {
            let args = parse_agents(argv);
            let err = call_options(&args.launch).expect_err("refuse the call");
            assert_eq!(err.to_string(), error, "{argv:?}");
            assert!(
                err.downcast_ref::<crate::cli::usage::UsageError>()
                    .is_some(),
                "{argv:?}: a usage error exits 2"
            );
        }
        let unreadable_err = call_options(
            &parse_agents(&["rimz", "claude", "hi", "--schema", unreadable_path]).launch,
        )
        .expect_err("non-utf8 file must be refused as unreadable");
        assert!(
            unreadable_err
                .to_string()
                .starts_with(&format!("--schema `{unreadable_path}` cannot be read:")),
            "{unreadable_err}"
        );
        assert!(
            unreadable_err
                .downcast_ref::<crate::cli::usage::UsageError>()
                .is_some()
        );
        let dir_err = call_options(
            &parse_agents(&["rimz", "claude", "hi", "--schema", schema_dir_path]).launch,
        )
        .expect_err("directory path must be refused");
        assert!(
            dir_err.to_string().starts_with(&format!(
                "--schema `{schema_dir_path}` is neither a file nor a valid type:"
            )),
            "{dir_err}"
        );
        assert!(
            dir_err
                .downcast_ref::<crate::cli::usage::UsageError>()
                .is_some()
        );
        // Inline types longer than NAME_MAX (255 bytes) trigger ENAMETOOLONG on stat and must
        // fall through to inline parsing rather than failing as an unreadable path.
        let long_type = format!("'{}'", "a".repeat(300));
        let long_call =
            call_options(&parse_agents(&["rimz", "claude", "hi", "--schema", &long_type]).launch)
                .unwrap()
                .expect("long inline schema parses");
        assert_eq!(
            long_call.schema.as_ref().map(|s| s.as_str()),
            Some(long_type.as_str())
        );

        let args = parse_agents(&["rimz", "claude", "hi", "--schema", schema_path]);
        let call = call_options(&args.launch).unwrap().expect("a call");
        assert_eq!(
            call.schema.as_ref().map(|schema| schema.as_str()),
            Some(file_type)
        );
        let args = parse_agents(&["rimz", "claude", "hi", "--stay", "10m", "--timeout", "1h"]);
        let call = call_options(&args.launch).unwrap().expect("a call");
        assert_eq!(
            (call.stay, call.timeout),
            (
                Stay::Rest(Duration::from_secs(600)),
                Some(Duration::from_secs(3600))
            )
        );
        for argv in [
            &["rimz", "claude", "hi"][..],
            &["rimz", "claude", "hi", "--stay", "true"],
        ] {
            assert!(
                call_options(&parse_agents(argv).launch).unwrap().is_none(),
                "{argv:?}"
            );
        }

        let args = parse_agents(&[
            "rimz",
            "claude",
            "hi",
            "--stay",
            "false",
            "--schema",
            "object",
            "--timeout",
            "1h",
            "--report=false",
            "--keep",
        ]);
        validate_report(&args.launch)
            .expect("a background run reports, so it can suppress its report");
        let (request, _) = into_supervised_request(args).expect("build the run");
        assert!(request.background && request.self_cleanup_on_completion && request.keep);
        assert_eq!(request.report_to, rimz::store::run::ReportTo::Nobody);
        let call = request.call.expect("the run's call");
        assert_eq!(
            (
                call.stay,
                call.schema.as_ref().map(|schema| schema.as_str()),
                call.timeout
            ),
            (
                Stay::TurnEnd,
                Some("object"),
                Some(Duration::from_secs(3600))
            )
        );
    }

    /// `--stay false` starts the run `-p --bg` started, so it takes the flags that run took; each
    /// refusal on the new spellings names the spelling given, and a value it cannot read is a usage
    /// error.
    #[test]
    fn stay_false_takes_a_one_task_runs_flags_and_refuses_in_its_own_terms() {
        use clap::error::ErrorKind::ArgumentConflict;

        for argv in [
            &["rimz", "claude", "hi", "--stay", "false", "--stdin"][..],
            &[
                "rimz",
                "claude",
                "--stay",
                "false",
                "--input-format",
                "stream-json",
            ],
            &[
                "rimz",
                "claude",
                "-p",
                "--input-format",
                "stream-json",
                "--schema",
                "object",
            ],
        ] {
            call_options(&parse_agents(argv).launch)
                .unwrap_or_else(|error| panic!("{argv:?}: {error}"));
        }
        let args = parse_agents(&[
            "rimz",
            "claude",
            "hi",
            "--stay",
            "false",
            "--max-turns",
            "3",
        ]);
        let (request, _) = into_supervised_request(args).expect("build the run");
        assert_eq!(request.seat.max_turns, Some(3));

        for argv in [
            &["rimz", "claude", "--resume", "sess", "--keep"][..],
            &["rimz", "claude", "--continue", "--keep"],
            &["rimz", "claude", "--resume=sess", "--stdin"],
            &["rimz", "claude", "--continue", "--stdin"],
            &[
                "rimz",
                "claude",
                "--resume=sess",
                "--input-format",
                "stream-json",
            ],
            &[
                "rimz",
                "claude",
                "--continue",
                "--input-format",
                "stream-json",
            ],
            &["rimz", "claude", "--resume=sess", "--max-turns", "3"],
            &["rimz", "claude", "--continue", "--max-turns", "3"],
        ] {
            assert_clap_error(argv, ArgumentConflict);
        }

        for (argv, error) in [
            (
                &["rimz", "claude", "hi", "--stdin"][..],
                "--stdin reads the prompt of a run that closes once a turn ends with nothing \
                 owed; add `-p` or `--stay false`",
            ),
            (
                &["rimz", "claude", "hi", "--stay", "10m", "--max-turns", "3"],
                "--max-turns caps a run that closes once a turn ends with nothing owed; add `-p` \
                 or `--stay false`",
            ),
            (
                &["rimz", "claude", "--input-format", "stream-json"],
                "--input-format reads the prompt of a run that closes once a turn ends with \
                 nothing owed; add `-p` or `--stay false`",
            ),
            (
                &["rimz", "claude", "--stay", "false"],
                "--stay false needs a prompt: the run it starts closes once a turn ends with \
                 nothing owed",
            ),
        ] {
            let refused = call_options(&parse_agents(argv).launch).expect_err("refuse the call");
            assert_eq!(refused.to_string(), error, "{argv:?}");
            assert!(
                refused
                    .downcast_ref::<crate::cli::usage::UsageError>()
                    .is_some(),
                "{argv:?}: a usage error exits 2"
            );
        }

        let mut args = parse_agents(&["rimz", "claude", "hi", "--stay", "false"]);
        args.json = true;
        let Err(error) = into_supervised_request(args) else {
            panic!("--json is for list");
        };
        assert_eq!(
            error.to_string(),
            "--json is only supported with `rimz agents list`; a `--stay false` run prints its \
             agent's name on stdout"
        );
    }

    pub(super) fn fire_env(trigger: Option<&str>) -> rimz::harness::loop_task::FireEnv {
        rimz::harness::loop_task::FireEnv {
            fire: rimz::ids::FireId::new(&rimz::ids::TaskId::new()),
            task: "nightly".to_owned(),
            trigger: trigger.map(str::to_owned),
            booked_by: Vec::new(),
            booked_tier: None,
            on: None,
        }
    }

    #[test]
    fn a_fire_appends_its_trigger_to_any_written_prompt_and_leaves_the_launch_as_typed() {
        let fire = fire_env(Some("Rule `ship` fired here. pr.state: merged"));
        let launch = |argv: &[&str], fire: Option<&rimz::harness::loop_task::FireEnv>| {
            let mut args = parse_agents(argv);
            append_fire_trigger(&mut args.launch, fire);
            validate_report(&args.launch).unwrap();
            (args.launch.take_prompt(), args.launch.print)
        };
        let evidence = Some(
            "fix\n\n<system_reminder>\nRule `ship` fired here. pr.state: merged\n</system_reminder>"
                .to_owned(),
        );
        for argv in [
            &["rimz", "claude", "fix"][..],
            &["rimz", "claude", "fix", "--report=false"],
            &["rimz", "claude", "fix", "--bg"],
        ] {
            let (prompt, print) = launch(argv, Some(&fire));
            assert_eq!(
                (&prompt, print),
                (&evidence, false),
                "{argv:?}: a fire's launch without -p stays a room launch"
            );
            assert_eq!(
                rimz::agents::SanitizedPrompt::new(prompt.as_deref()).as_deref(),
                Some("fix"),
                "{argv:?}: trigger block peels off the user prompt"
            );
        }
        assert_eq!(
            launch(&["rimz", "claude", "fix"], None),
            (Some("fix".to_owned()), false),
            "outside a fire nothing is appended"
        );
        assert_eq!(launch(&["rimz", "claude"], Some(&fire)).0, None);
    }

    #[test]
    fn no_verb_without_a_launch_spec_refuses_with_the_list_command() {
        for (argv, list) in [
            (&["rimz"][..], "rimz agents list"),
            (
                &["rimz", "--all", "--json"],
                "rimz agents list --all --json",
            ),
            (&["rimz", "-w", "feat"], "rimz agents list --worktree feat"),
            (
                &["rimz", "-w", "feat", "--json"],
                "rimz agents list --worktree feat --json",
            ),
            (&["rimz", "-w"], "rimz agents list"),
            (&["rimz", ""], "rimz agents list"),
            (&["rimz", " \t", "--json"], "rimz agents list --json"),
            (&["rimz", "--yolo"], "rimz agents list"),
            (&["rimz", "--channel", "docs"], "rimz agents list"),
            (&["rimz", "--", "term"], "rimz agents list"),
            (&["rimz", "--model", "opus"], "rimz agents list"),
            (&["rimz", "--tier", "senior"], "rimz agents list"),
            (&["rimz", "--existing"], "rimz agents list"),
            (&["rimz", "--isolation", "scoped"], "rimz agents list"),
            (&["rimz", "-p", "--max-turns", "3"], "rimz agents list"),
            (&["rimz", "--report"], "rimz agents list"),
        ] {
            let args = parse_agents(argv);
            let refusal = launch_refusal(&args.launch, args.all, args.json)
                .unwrap_or_else(|| panic!("{argv:?} must refuse"))
                .to_string();
            assert_eq!(
                refusal,
                format!(
                    "`rimz agents` needs a verb or a launch spec; to list agents, run `{list}`\n\n{}",
                    crate::cli::help::scene_orientation(crate::cli::help::Scene::Agents)
                ),
                "{argv:?}"
            );
        }
        for (argv, list) in [
            (&["rimz", "#auth"][..], "rimz agents list '#auth'"),
            (
                &["rimz", "#auth", "hi", "--json"],
                "rimz agents list '#auth' --json",
            ),
            (&["rimz", "#auth", "--yolo"], "rimz agents list '#auth'"),
        ] {
            let args = parse_agents(argv);
            let refusal = launch_refusal(&args.launch, args.all, args.json)
                .unwrap_or_else(|| panic!("{argv:?} must refuse"))
                .to_string();
            assert_eq!(
                refusal,
                format!("`#auth` is a scope, not a launch spec; to list that lane, run `{list}`"),
                "{argv:?}"
            );
        }
        for argv in [
            &["rimz", "claude"][..],
            &["rimz", "claude", "hi", "--yolo"],
            &["rimz", "forge.planner"],
            &["rimz", "@coder"],
        ] {
            let args = parse_agents(argv);
            assert!(
                launch_refusal(&args.launch, args.all, args.json).is_none(),
                "{argv:?} names a launch target"
            );
        }
    }
}

#[test]
fn refresh_targets_honor_channel_filter() {
    let now = Timestamp::from_second(2_000).unwrap();
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let mut auth = rimz::testkit::agent_state("claude", "auth", now);
    auth.worktree_path = Some("/repo/worktrees/auth-refresh".to_owned());
    rimz::testkit::set_lane(&mut auth, "auth-refresh");
    auth.pane = Some(rimz::pane::PaneRef::from_id(pane_id.clone()));
    let mut auth_shadow = rimz::testkit::agent_state("claude", "auth-shadow", now);
    auth_shadow.channel = auth.channel.clone();
    auth_shadow.worktree_path = auth.worktree_path.clone();
    auth_shadow.pane = auth.pane.clone();
    let mut docs = rimz::testkit::agent_state("codex", "docs", now);
    docs.worktree_path = Some("/repo/main".to_owned());
    rimz::testkit::set_lane(&mut docs, "docs");
    let mut child = rimz::testkit::agent_state("claude", "child", now);
    child.channel = auth.channel.clone();
    child.parent_agent_id = Some(AgentSessionId::from("auth"));
    let mut unknown = rimz::testkit::agent_state("ghost", "unknown", now);
    unknown.channel = auth.channel.clone();
    let mut snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(Path::new("/repo/main")),
        vec![auth, auth_shadow, docs, child, unknown],
        now,
    );
    let owner = &snapshot.agents[0];
    let owner_pane = rimz::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: owner.kind.clone(),
        kind_ordinal: owner.kind_ordinal,
        name: owner.name.clone(),
        name_explicit: owner.name_explicit,
        profile: owner.profile.clone(),
        role: owner.role.clone(),
        channel: owner.channel.clone(),
        agent_id: Some(owner.agent_id.clone()),
        pane_id,
        pane_pid: None,
        worktree_path: owner.worktree_path.clone(),
        worktree_branch: owner.worktree_branch.clone(),
    };
    snapshot.agent_panes = vec![owner_pane].into();

    let scoped: Vec<&str> = super::refresh::refresh_targets(&snapshot, Some("auth-refresh"))
        .into_iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert_eq!(scoped, vec!["auth"]);

    let workspace: Vec<&str> = super::refresh::refresh_targets(&snapshot, None)
        .into_iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert_eq!(workspace, vec!["auth", "docs"]);
}

mod launch_options {
    use super::*;
    #[test]
    fn unknown_launch_errors_use_the_scene_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        for bare in [true, false] {
            let args = parse_agents(&["rimz", "never-defined-agent"]);
            let error =
                resolve_and_validate(&args, &MachineConfig::default(), dir.path()).unwrap_err();
            let error = crate::cli::render::launch_suggestions::agents_error(error, bare);
            assert_eq!(
                error.downcast_ref::<UsageError>().is_some(),
                bare,
                "{error:#}"
            );
            assert!(
                error
                    .to_string()
                    .contains("no team, profile, or command named `never-defined-agent`"),
                "{error:#}"
            );
        }
        let error = crate::cli::render::launch_suggestions::agents_error(
            anyhow::anyhow!("room unavailable"),
            true,
        );
        assert!(error.downcast_ref::<UsageError>().is_none());
        assert_eq!(error.to_string(), "room unavailable");
    }

    #[test]
    fn tier_override_changes_the_interactive_launch_runtime() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("agents")).unwrap();
        for kind in ["claude", "codex"] {
            std::fs::write(
                root.path().join(format!("agents/{kind}.md")),
                "---\ndescription: Base\n---\nBase.",
            )
            .unwrap();
        }
        std::fs::write(
            root.path().join("agents/worker.md"),
            "---\ndescription: Worker\nharness: codex\ntier: senior\ntools: [Bash]\n---\nCraft.",
        )
        .unwrap();
        let mut machine = MachineConfig::default();
        let definitions = rimz::config::definitions::load(
            root.path(),
            rimz::config::definitions::SkillCheck::Skip,
            &machine.agents.commands,
            &root.path().join("config.toml"),
            &machine.tiers,
            machine.harness.auto_compact_default(),
        );
        assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
        machine.agents.profiles = definitions.agent_profiles;
        let args = AgentsHarness::try_parse_from(["agents", "worker", "--tier", "principal"])
            .unwrap()
            .args;
        let (resolved, _) = resolve_and_validate(&args, &machine, root.path()).unwrap();
        let cell = resolved.layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), "claude");
        assert_eq!(cell.launch.model.as_deref(), Some("fable"));
        assert!(cell.args.iter().any(|arg| arg == "--tools"));

        // Pinning `--harness codex` refuses when no codex entry exists at `--tier principal`.
        let pinned = AgentsHarness::try_parse_from([
            "agents",
            "worker",
            "--tier",
            "principal",
            "--harness",
            "codex",
        ])
        .unwrap()
        .args;
        let err = resolve_and_validate(&pinned, &machine, root.path())
            .expect_err("pinned codex principal must refuse")
            .to_string();
        assert!(err.contains("codex") && err.contains("principal"), "{err}");
    }

    #[test]
    fn a_subagent_profile_print_run_takes_the_subagent_table_without_child_treatment() {
        let argv = ["rimz", "scout", "--subagent-profile", "-p", "check"];
        let (request, _) = into_supervised_request(parse_agents(&argv)).unwrap();
        assert!(request.subagent_profile);
        assert!(!request.subagent);
        let (plain, _) =
            into_supervised_request(parse_agents(&["rimz", "scout", "-p", "check"])).unwrap();
        assert!(!plain.subagent_profile);
    }

    #[test]
    fn a_print_run_under_a_fire_is_an_ordinary_run_with_the_fire_stamp() {
        for (flags, background) in [(vec!["-p"], false), (vec!["--stay", "false"], true)] {
            let mut argv = vec!["rimz", "claude", "check"];
            argv.extend(flags);
            let (plain, _) = into_supervised_request(parse_agents(&argv)).unwrap();
            let (mut request, _) = into_supervised_request(parse_agents(&argv)).unwrap();
            let fire = parse::fire_env(None);
            stamp_fire(&mut request, Some(fire.clone()));
            assert_eq!(request.loop_fire.as_ref(), Some(&fire.fire));
            assert_eq!(request.loop_task.as_deref(), Some("nightly"));
            // Nothing else changes: no scheduled timeout, own tab or cleanup.
            assert_eq!(request.background, background);
            assert_eq!(request.seat.timeout, plain.seat.timeout);
            assert_eq!(request.keep, plain.keep);
            assert_eq!(
                request.self_cleanup_on_completion,
                plain.self_cleanup_on_completion
            );
            assert_eq!(request.force_new_tab, plain.force_new_tab);
            assert_eq!(request.reminder_section, plain.reminder_section);
        }
    }

    #[test]
    fn supervised_request_carries_profile_base_model_and_effort_overrides() {
        let args = parse_agents(&[
            "rimz",
            "codex",
            "fix-it",
            "--harness",
            " claude ",
            "--model",
            " gpt-5 ",
            "--effort",
            " low ",
            "-p",
        ]);

        let (request, _) = into_supervised_request(args).expect("build supervised request");

        assert_eq!(
            request.seat.harness.map(rimz::agents::Runtime::name),
            Some("claude")
        );
        assert_eq!(request.seat.model.as_deref(), Some("gpt-5"));
        assert_eq!(request.seat.effort.as_deref(), Some("low"));
    }

    #[test]
    fn supervised_request_preserves_internal_launch_posture() {
        for (background, caller_owned, subagent, expected_cleanup) in [
            (false, false, false, false),
            (true, false, false, true),
            (false, true, true, true),
        ] {
            let args = AgentsArgs::from_launch(
                AgentLaunchArgs {
                    spec: Some("codex".to_owned()),
                    print: !background,
                    stay: background.then_some(rimz::harness::block::Stay::TurnEnd),
                    self_cleanup_on_completion: caller_owned,
                    subagent,
                    ..Default::default()
                }
                .with_prompt(Some("fix-it".to_owned())),
            );

            let (request, _) = into_supervised_request(args).expect("build supervised request");

            assert_eq!(
                request.self_cleanup_on_completion, expected_cleanup,
                "background={background}, caller_owned={caller_owned}"
            );
            assert_eq!(request.subagent, subagent);
        }
    }

    #[test]
    fn harness_override_parses_and_unknown_value_lists_choices() {
        let args = parse_agents(&["rimz", "coder", "--harness", "claude"]);
        assert_eq!(
            args.launch
                .overrides
                .harness
                .map(rimz::agents::Runtime::name),
            Some("claude")
        );

        let err = AgentsHarness::try_parse_from(["rimz", "coder", "--harness", "ghost"])
            .expect_err("unknown harness must refuse");
        let message = err.to_string();
        assert!(message.contains("unknown harness `ghost`"), "{message}");
        assert!(message.contains("claude"), "{message}");
        assert!(message.contains("codex"), "{message}");
    }

    fn resolve_and_validate(
        args: &AgentsArgs,
        machine: &MachineConfig,
        root: &Path,
    ) -> Result<(ResolvedLaunch, LaunchPreset)> {
        let effective =
            rimz::config::effective::load_with_roots(machine, root, &root.join("config-home"))?;
        let finalized = resolve_finalized_layout(
            None,
            machine,
            &effective,
            rimz::config::effective::ProfileScope::Agents,
            args.launch.spec.as_deref(),
            args.launch.prompt(),
            &args.launch.overrides,
            args.launch.cohort.budget,
            args.launch.max_turns,
            None,
            args.launch.name.is_some(),
            None,
            rimz::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )?;
        Ok((finalized.resolved, finalized.preset))
    }

    #[test]
    fn finalized_layout_resolves_without_store_and_qualifies_only_the_selected_lane() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut machine = MachineConfig::default();
        machine.agents.profiles = planner_profiles();
        machine.agents.teams.0.insert(
            "forge".to_owned(),
            rimz::config::Team {
                leader: Some("planner".to_owned()),
                roles: vec![rimz::config::RoleBinding {
                    role: "planner".to_owned(),
                    profile: "planner".to_owned(),
                    signals: Vec::new(),
                    owns: Vec::new(),
                    flip_compact: None,
                    idle_compact: None,
                    smart_compact: None,
                    keep_warm: None,
                    mode: None,
                    model: None,
                    effort: None,
                    fast: None,
                    budget: None,
                    auto_compact: None,
                }],
                ..Default::default()
            },
        );
        let effective = rimz::config::effective::load_with_roots(
            &machine,
            dir.path(),
            &dir.path().join("config-home"),
        )
        .expect("effective config");
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(dir.path()),
            vec![agent_in_lane("planner", Some("topic"), None, Some("forge"))],
            Timestamp::from_second(1_000).unwrap(),
        );
        let overrides = LaunchOverrideArgs {
            yolo: true,
            model: Some("chosen".to_owned()),
            ..Default::default()
        };
        for (snapshot, lane, inferred) in [
            (None, Some("topic"), None),
            (Some(&snapshot), None, None),
            (Some(&snapshot), Some("other"), None),
            (Some(&snapshot), Some("topic"), Some("topic")),
        ] {
            let finalized = resolve_finalized_layout(
                snapshot,
                &machine,
                &effective,
                rimz::config::effective::ProfileScope::Agents,
                Some("planner"),
                None,
                &overrides,
                Some("5".parse().expect("budget")),
                None,
                lane.map(|lane| lane.parse::<rimz::ids::LaneName>().unwrap())
                    .as_ref(),
                false,
                None,
                rimz::harness::plan::EmbeddedAdmission::None,
                jiff::Timestamp::now(),
            )
            .expect("finalized layout");
            let cell = finalized.resolved.layout.agent_cells().next().unwrap();
            assert_eq!(cell.kind.as_str(), "claude");
            assert_eq!(cell.launch.role.as_deref(), inferred.map(|_| "planner"));
            assert_eq!(cell.launch.mode, Some(PermissionMode::Yolo));
            assert_eq!(cell.launch.model.as_deref(), Some("chosen"));
            assert_eq!(cell.launch.budget.as_deref(), Some("$5.00"));
            assert_eq!(
                finalized.inferred_lane.as_ref().map(|lane| lane.as_str()),
                inferred
            );
            assert_eq!(
                finalized.qualified_spec.as_deref(),
                inferred.map(|_| "forge.planner")
            );
        }
    }

    #[test]
    fn fast_flags_map_to_the_preset_and_the_supervised_request() {
        for (flag, expected) in [
            (None, None),
            (Some("--fast"), Some(true)),
            (Some("--no-fast"), Some(false)),
        ] {
            let mut argv = vec!["rimz", "codex", "hi"];
            argv.extend(flag);
            let preset = launch_override_preset(&parse_agents(&argv).launch.overrides)
                .expect("build preset");
            assert_eq!(preset.fast, expected, "{flag:?}");
            argv.push("-p");
            let (request, _) =
                into_supervised_request(parse_agents(&argv)).expect("build supervised request");
            assert_eq!(request.seat.fast, expected, "{flag:?}");
        }
    }

    #[test]
    fn prompt_file_flags_resolve_and_reject_bad_paths() {
        let dir = tempfile::tempdir().expect("temp dir");
        let prompt = dir.path().join("prompt.md");
        std::fs::write(&prompt, "be concise").expect("write prompt");
        let system_flag = format!("--system-prompt-file={}", prompt.display());
        let args = parse_agents(&["rimz", "claude", "hi", &system_flag]);
        let preset = launch_override_preset(&args.launch.overrides).expect("resolve prompt files");
        assert_eq!(
            preset.system_prompt_file,
            Some(prompt.canonicalize().unwrap())
        );
        let fragment = dir.path().join("fragment.md");
        std::fs::write(&fragment, "shared rules").expect("write fragment");
        let fragment_path = fragment.to_str().expect("utf8 fragment");
        let args = parse_agents(&[
            "rimz",
            "claude",
            "hi",
            "--append-system-prompt-file",
            fragment_path,
            "--append-system-prompt-file",
            fragment_path,
        ]);
        let preset = launch_override_preset(&args.launch.overrides).expect("resolve fragments");
        assert_eq!(
            preset.append_system_prompt_files,
            [
                fragment.canonicalize().unwrap(),
                fragment.canonicalize().unwrap()
            ]
        );

        let dir_path = dir.path().to_str().expect("utf8 dir path");
        let args = parse_agents(&["rimz", "claude", "hi", "--system-prompt-file", dir_path]);
        let err = launch_override_preset(&args.launch.overrides).expect_err("reject a directory");
        assert!(err.to_string().contains("is not a regular file"), "{err:#}");

        let missing = dir.path().join("missing.md");
        let missing_path = missing.to_str().expect("utf8 missing path");
        let missing_flag = format!("--system-prompt-file={missing_path}");
        let args = parse_agents(&["rimz", "claude", "hi", &missing_flag]);
        let err =
            launch_override_preset(&args.launch.overrides).expect_err("reject missing prompt path");
        assert!(
            err.to_string().contains("reading --system-prompt-file"),
            "{err:#}"
        );
    }

    #[test]
    fn unknown_spec_errors_precede_secondary_launch_validation() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("missing.md");
        let missing_path = missing.to_str().expect("utf8 path");
        let ambiguous = ["rimz", "missing-agent", "claude"];
        let missing_flag = format!("--system-prompt-file={missing_path}");
        let missing_file = ["rimz", "missing-agent", &missing_flag];
        for (argv, secondary_error) in [
            (&ambiguous[..], "looks like another spec"),
            (&missing_file[..], "system-prompt-file"),
        ] {
            let args = parse_agents(argv);
            let err = resolve_and_validate(&args, &MachineConfig::default(), dir.path())
                .expect_err("unknown spec wins");
            let message = err.to_string();
            assert!(message.contains("missing-agent"), "{err:#}");
            assert!(!message.contains(secondary_error), "{err:#}");
        }
    }

    #[test]
    fn spec_like_prompt_fails_before_name_and_prompt_file_validation() {
        let dir = tempfile::tempdir().expect("temp dir");
        let args = parse_agents(&[
            "rimz",
            "claude,codex",
            "claude",
            "--name",
            "one",
            "--system-prompt-file",
            "missing.md",
        ]);
        let err = resolve_and_validate(&args, &MachineConfig::default(), dir.path())
            .expect_err("spec-like prompt wins");
        assert!(
            err.to_string().contains("looks like another spec cell"),
            "{err:#}"
        );
    }

    #[test]
    fn multi_cell_name_fails_before_finalize_warnings() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut machine = MachineConfig::default();
        machine.agents.profiles.0.insert(
            "warn".to_owned(),
            rimz::config::Profile {
                empty_dir: None,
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
                agent: "copilot".to_owned(),
                description: None,
                subagents: None,
                model_reminder: None,
                keep_warm: None,
                headroom: None,
                idle_compact: None,
                smart_compact: None,
                mode: None,
                model: Some("declared".to_owned()),
                inherit_model: false,
                effort: None,
                fast: None,
                code_mode: Some(rimz::agents::Toggle::On),
                budget: None,
                timeout: None,
                system_prompt_file: None,
                append_system_prompt_files: Vec::new(),
                skills: None,
                seat_consensus_skill: false,
                mcps: None,
                allowed_tools: None,
                env: Default::default(),
            },
        );
        let args = parse_agents(&["rimz", "warn,codex", "--name", "one"]);
        let effective = rimz::config::effective::load_with_roots(
            &machine,
            dir.path(),
            &dir.path().join("config-home"),
        )
        .expect("effective config");
        let resolved = rimz::harness::plan::resolve_launch(
            &effective,
            rimz::config::effective::ProfileScope::Agents,
            &machine.agents.commands,
            args.launch.spec.as_deref(),
            &rimz::config::Selection::default(),
            rimz::harness::plan::EmbeddedAdmission::None,
        )
        .expect("resolve warning-capable layout");

        let err = resolve_finalized_layout(
            None,
            &machine,
            &effective,
            rimz::config::effective::ProfileScope::Agents,
            args.launch.spec.as_deref(),
            args.launch.prompt(),
            &args.launch.overrides,
            args.launch.cohort.budget,
            args.launch.max_turns,
            None,
            args.launch.name.is_some(),
            None,
            rimz::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .expect_err("name cardinality wins");
        assert_eq!(
            err.to_string(),
            "--name requires a layout with exactly one agent cell"
        );

        let mut warning_layout = resolved.layout;
        let warnings = rimz::harness::plan::finalize_launch_layout(
            &mut warning_layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &LaunchPreset::default(),
                passthrough: &[],
                budget: None,
                max_turns: None,
                models: &Default::default(),
            },
        )
        .expect("layout can finalize");
        assert!(!warnings.is_empty(), "fixture must be warning-capable");
    }
}

mod render {
    use super::*;

    #[test]
    fn resolution_keeps_ended_child_labels_without_rereading_carryover() {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = WorkspaceId::from_project_root(dir.path());
        let paths = rimz::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let runtime = rimz::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let store = rimz::Store::open(paths, runtime.clone()).unwrap();
        store.paths().ensure_dirs().unwrap();
        let now = Timestamp::now();
        let mut parent = rimz::testkit::agent_state("claude", "parent", now);
        parent.name = Some("parent".to_owned());
        parent.kind_ordinal = Some(1);
        let mut child = rimz::testkit::agent_state("claude", "child", now);
        child.name = Some("child".to_owned());
        child.kind_ordinal = Some(2);
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.launch_depth = Some(1);
        child.ended_at = Some(now);
        child.first_prompt = Some(format!("{}\nsecond line", "full prompt ".repeat(40)));
        child.prompt = Some("latest prompt".to_owned());
        rimz::disk::atomic::write_temp_then_rename(
            &store.paths().agents_carryover,
            &serde_json::json!({"agents": [parent, child]}),
        )
        .unwrap();
        let projection = store
            .runtime_projection(rimz::RuntimeScope::Runtime)
            .unwrap();
        assert_eq!(
            projection.agents.len(),
            2,
            "ended child stays under its visible parent"
        );
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            workspace_id.clone(),
            projection.agents,
            now,
        );
        let workspace = rimz::ResolvedWorkspace {
            workspace_id,
            project_root: dir.path().to_owned(),
            cwd_project_root: None,
            root_class: rimz::workspace::RootClass::Repo,
            worktree_root: dir.path().to_owned(),
            worktree_branch: None,
            session_name: "test".to_owned(),
            mux_hint: None,
        };
        let channel = crate::cli::current_channel_with(&workspace, None, || None).address_context();
        let before = rimz::testkit::carryover_bytes_parsed();
        let (loaded, live) =
            resolve_live_or_audit(&store, &workspace, &runtime, &snapshot, "@parent", &channel)
                .unwrap();
        assert!(live);
        assert_eq!(loaded.first_prompt, parent.first_prompt);
        assert_eq!(rimz::testkit::carryover_bytes_parsed(), before);
        let (loaded, live) =
            resolve_live_or_audit(&store, &workspace, &runtime, &snapshot, "@child", &channel)
                .unwrap();
        assert!(live, "the ended child resolves on the live path");
        assert_eq!(
            loaded.first_prompt,
            Some(format!("{}full", "full prompt ".repeat(13))),
        );
        assert_eq!(loaded.prompt, child.prompt);
        let audit = show::resolve_audit_agent(&store, &workspace, &runtime, "@child", &channel)
            .unwrap()
            .unwrap();
        assert_eq!(audit, loaded);
        assert_eq!(rimz::testkit::carryover_bytes_parsed(), before);
    }

    #[test]
    fn agents_table_addresses_use_the_room_not_the_printed_subset() {
        let now = Timestamp::from_second(2_000).unwrap();
        let agents = [("a", "coder"), ("b", "coder"), ("c", "reviewer")]
            .into_iter()
            .map(|(lane, role)| {
                let mut agent = agent_in_lane(lane, Some(lane), None, None);
                agent.role = Some(role.to_owned());
                agent
            })
            .collect();
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/repo")),
            agents,
            now,
        );
        let text = render_agents_text(&snapshot, now, 180);
        for address in ["@coder#a", "@coder#b", "@reviewer"] {
            assert!(text.contains(address), "{text}");
        }
        let mut out = anstream::StripStream::new(Vec::new());
        render_agents_table(
            &rimz::agents::ParkDemotion::default(),
            &mut out,
            &snapshot,
            &[&snapshot.agents[0]],
            now,
            180,
            &ThemeConfig::default(),
            &crate::cli::CurrentChannel::Unscoped.address_context(),
        )
        .unwrap();
        let text = String::from_utf8(out.into_inner()).unwrap();
        assert!(text.contains("@coder#a"), "{text}");
    }

    #[test]
    fn agents_table_header_shows_the_branch_beside_the_lane_only_when_they_differ() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut agent = agent_in_lane("coder", None, Some("/repo/worktrees/short"), None);
        agent.worktree_branch = Some("feature/long-branch".to_owned());
        let mut same = agent_in_lane("fixer", None, Some("/repo/worktrees/feat"), None);
        same.worktree_branch = Some("feat".to_owned());
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/repo")),
            vec![agent, same],
            now,
        )
        .with_project_root(Some(PathBuf::from("/repo")));
        let text = render_agents_text(&snapshot, now, 180);
        let headers = text
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with('⑂'))
            .collect::<Vec<_>>();
        assert!(headers.contains(&"⑂ short · feature/long-branch"), "{text}");
        assert!(headers.contains(&"⑂ feat"), "{text}");
    }

    #[test]
    fn agents_table_shows_petnames_profiles_and_kinds() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut first =
            agent_with_status("first", AgentStatus::Running, TurnPhase::Reasoning, 1_000);
        first.name = Some("calm-fox".to_owned());
        first.profile = Some("planner".to_owned());
        first.kind_ordinal = Some(1);
        let mut second = first.clone();
        second.agent_id = "second".into();
        second.name = Some("bright-lark".to_owned());
        second.kind_ordinal = Some(2);
        second.login = Some("work".parse().unwrap());
        let mut bare = first.clone();
        bare.agent_id = "bare".into();
        bare.name = Some("swift-otter".to_owned());
        bare.profile = None;
        bare.kind_ordinal = Some(3);
        let mut solo = bare.clone();
        solo.agent_id = "solo".into();
        solo.name = Some("proud-garden".to_owned());
        solo.profile = Some("sol".to_owned());
        solo.kind_ordinal = Some(4);
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-agents-table")),
            vec![first, second, bare, solo],
            now,
        );
        let text = render_agents_text(&snapshot, now, 180);
        assert_eq!(
            text.lines()
                .next()
                .unwrap()
                .split_whitespace()
                .collect::<Vec<_>>(),
            [
                "HANDLE", "NAME", "PROFILE", "AGENT", "STATUS", "MODEL", "CTX", "TOKENS", "AGE"
            ],
            "{text}"
        );
        for (handle, name, profile, kind) in [
            ("@calm-fox", "-", "planner", "claude"),
            ("@bright-lark", "-", "planner", "claude@work"),
            ("@swift-otter", "-", "-", "claude"),
            ("@sol", "@proud-garden", "sol", "claude"),
        ] {
            let row = text
                .lines()
                .find(|line| line.split_whitespace().next() == Some(handle))
                .expect("petname row");
            assert_eq!(
                row.split_whitespace().take(4).collect::<Vec<_>>(),
                [handle, name, profile, kind],
                "{text}"
            );
        }
    }

    #[test]
    fn agents_table_keeps_name_under_a_cap_narrower_than_the_table() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut solo = agent_with_status("solo", AgentStatus::Running, TurnPhase::Reasoning, 1_000);
        solo.name = Some("proud-garden".to_owned());
        solo.profile = Some("sol".to_owned());
        solo.kind_ordinal = Some(1);
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-agents-table")),
            vec![solo],
            now,
        );
        let headers = |text: &str| {
            text.lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let fit = render_agents_text(&snapshot, now, 180)
            .lines()
            .map(unicode_width::UnicodeWidthStr::width)
            .max()
            .unwrap();

        for cap in [fit, fit - 1, 60] {
            let text = render_agents_text(&snapshot, now, cap);
            assert_eq!(headers(&text)[1], "NAME", "{text}");
            assert!(text.contains("@proud-garden"), "{text}");
        }
    }

    #[test]
    fn agents_table_projects_public_row_contract() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut failed = agent_with_turn_error(
            agent_with_status(
                "failed-sess",
                AgentStatus::Running,
                TurnPhase::Reasoning,
                1_000,
            ),
            TurnErrorClass::Failed,
            1_010,
            "API Error: Bad Request",
        );
        failed.name = Some("writer".to_owned());
        failed.name_explicit = true;
        failed.description = Some("fix failing auth flow".to_owned());
        let paused = agent_with_turn_error(
            agent_with_status(
                "paused-sess",
                AgentStatus::Running,
                TurnPhase::Reasoning,
                1_000,
            ),
            TurnErrorClass::PausedOverloaded,
            1_010,
            "API Error: Overloaded",
        );
        let running = agent_with_status(
            "running-sess",
            AgentStatus::Running,
            TurnPhase::Reasoning,
            1_000,
        );
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-agents-table")),
            vec![failed, paused, running],
            now,
        );
        let text = render_agents_text(&snapshot, now, 120);

        let header = text.lines().next().unwrap_or_default();
        assert!(
            text.contains("@writer")
                && !text.contains("@claude")
                && !header.contains("DESC")
                && text.lines().any(|line| line == "  API Error: Bad Request")
                && text.lines().any(|line| line == "  API Error: Overloaded")
                && !text.contains("fix failing auth flow")
                && ["failed", "paused", "running"]
                    .into_iter()
                    .all(|status| text.contains(status))
                && !text.contains(":reasoning"),
            "{text}"
        );
    }

    #[test]
    fn agents_table_wraps_collapsed_description_to_width() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut agent = agent_with_status("long-desc", AgentStatus::Idle, TurnPhase::Idle, 1_000);
        agent.description = Some(
            "this description starts\nwith pasted\tcontent and keeps going across enough words to fill the first line, then the second line, then the third line, and finally more preview text that must be truncated because agent cards only show a bounded activity summary instead of the entire prompt or attached reference content"
                .to_owned(),
        );
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-agents-table")),
            vec![agent],
            now,
        );
        let text = render_agents_text(&snapshot, now, 72);

        let description_lines: Vec<_> =
            text.lines().filter(|line| line.starts_with("  ")).collect();
        assert!(
            text.lines()
                .all(|line| unicode_width::UnicodeWidthStr::width(line) <= 72)
                && !description_lines.is_empty()
                && description_lines.len() <= 3
                && description_lines
                    .join(" ")
                    .contains("this description starts with pasted content")
                && description_lines
                    .last()
                    .is_some_and(|line| line.ends_with('…')),
            "{text}"
        );
    }

    #[test]
    fn agents_table_separates_descriptionless_cards() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut first = agent_with_status("first", AgentStatus::Idle, TurnPhase::Idle, 1_000);
        first.name = Some("alpha".to_owned());
        first.name_explicit = true;
        let mut second = agent_with_status("second", AgentStatus::Idle, TurnPhase::Idle, 1_000);
        second.name = Some("beta".to_owned());
        second.name_explicit = true;
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-agents-table")),
            vec![first, second],
            now,
        );

        let text = render_agents_text(&snapshot, now, 120);
        let lines: Vec<_> = text.lines().collect();
        let first = lines
            .iter()
            .position(|line| line.starts_with("@alpha"))
            .expect("alpha row");
        let second = lines
            .iter()
            .position(|line| line.starts_with("@beta"))
            .expect("beta row");
        let earlier = first.min(second);

        assert_eq!(first.abs_diff(second), 3, "{text}");
        assert_eq!(lines[earlier + 1], "  -", "{text}");
        assert!(lines[earlier + 2].is_empty(), "{text}");
        assert!(!text.ends_with("\n\n"), "{text}");
    }

    #[test]
    fn agents_table_groups_lanes_with_theme_and_team_context() {
        let now = Timestamp::from_second(2_000).unwrap();
        let auth_path = Some("/repo/worktrees/auth-refresh");
        let mut external = agent_in_lane("external", None, None, None);
        external.status = AgentStatus::Failed;
        let mut snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/repo/main")),
            vec![
                agent_in_lane("planner", Some("auth-refresh"), auth_path, Some("forge")),
                agent_in_lane("coder", Some("auth-refresh"), auth_path, Some("forge")),
                agent_in_lane("stray", Some("auth-refresh"), auth_path, None),
                agent_in_lane("docs", Some("docs"), Some("/repo/main"), None),
                external,
                agent_in_lane("repeated", Some("forge"), Some("/repo/main"), Some("forge")),
                agent_in_lane("ops", Some("ops-v2"), Some("/repo/main"), Some("ops v2")),
                agent_in_lane(
                    "mixed-one",
                    Some("mixed"),
                    Some("/repo/main"),
                    Some("forge"),
                ),
                agent_in_lane(
                    "mixed-two",
                    Some("mixed"),
                    Some("/repo/main"),
                    Some("review"),
                ),
                agent_in_lane("dots", None, Some("/home/me/dotfiles"), None),
            ],
            now,
        )
        .with_project_root(Some(PathBuf::from("/repo/main")))
        .with_worktree_roots(
            vec![PathBuf::from("/repo/worktrees/auth-refresh")],
            std::collections::BTreeMap::from([(
                PathBuf::from("/repo/worktrees/auth-refresh"),
                "auth-refresh".to_owned(),
            )]),
        );

        let refs = snapshot.agents.iter().collect::<Vec<_>>();
        let (auth_key, auth_label, auth_kind) = {
            let group = rimz::store::snapshot::group_live_agents_by_worktree(&refs, &snapshot)
                .into_iter()
                .find(|group| group.label == "auth-refresh")
                .unwrap();
            (group.key, group.label, group.kind)
        };
        std::sync::Arc::make_mut(&mut snapshot.worktree_groups).push(
            serde_json::from_value(serde_json::json!({
                "key": auth_key,
                "label": auth_label,
                "kind": auth_kind,
                "status_counts": [],
                "rows": [],
                "pr_number": 91,
                "pr_state": "open",
                "ci": "passing"
            }))
            .unwrap(),
        );

        let text = render_agents_text(&snapshot, now, 120);
        assert!(
            text.contains("⑂ auth-refresh · main · forge team #91 ✓"),
            "{text}"
        );
        // A named lane is homed at its checkout, so it heads with that place.
        assert!(text.contains("⑂ docs · main"), "{text}");
        assert!(text.contains("external"), "{text}");
        // A foreign checkout's lane is its folder, so no qualifier repeats it.
        assert!(
            text.lines().any(|line| line.trim() == "⑂ dotfiles · main"),
            "{text}"
        );
        assert!(!text.contains("· dotfiles"), "{text}");
        assert!(
            !text.lines().next().unwrap_or_default().contains("CHANNEL"),
            "{text}"
        );
        for lane in ["⑂ forge", "⑂ mixed", "⑂ ops-v2"] {
            let header = text.lines().find(|line| line.contains(lane)).unwrap();
            assert!(!header.contains("team"), "{text}");
        }

        let theme = ThemeConfig {
            glyphs: ThemeGlyphsConfig {
                set: Some("nerd_font".to_owned()),
                ..ThemeGlyphsConfig::default()
            },
            ..ThemeConfig::default()
        };
        let text = render_agents_text_with_theme(&snapshot, now, 120, &theme);
        assert!(text.contains("\u{e0a0} auth-refresh"), "{text}");
        assert!(text.contains("#91 \u{f058}"), "{text}");
        assert!(text.contains("\u{e0a0} docs"), "{text}");
    }

    #[test]
    fn agents_table_tells_colliding_foreign_clones_apart() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(Path::new("/repo/main")),
            vec![
                agent_in_lane("left", None, Some("/home/me/a/dotfiles"), None),
                agent_in_lane("right", None, Some("/home/me/b/dotfiles"), None),
            ],
            now,
        )
        .with_project_root(Some(PathBuf::from("/repo/main")));
        let refs = snapshot.agents.iter().collect::<Vec<_>>();
        let keys = rimz::store::snapshot::group_live_agents_by_worktree(&refs, &snapshot)
            .into_iter()
            .map(|group| (group.place.unwrap().path, group.key))
            .collect::<Vec<_>>();
        assert_eq!(keys.len(), 2, "{keys:?}");
        for (path, key) in keys {
            let parent = path
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy();
            // Published by key, as the producer's enrich deepens colliding labels.
            std::sync::Arc::make_mut(&mut snapshot.worktree_groups).push(
                serde_json::from_value(serde_json::json!({
                    "key": key,
                    "label": "dotfiles",
                    "kind": "worktree",
                    "status_counts": [],
                    "rows": [],
                    "label_qualifier": format!("{parent}/dotfiles")
                }))
                .unwrap(),
            );
        }

        let text = render_agents_text(&snapshot, now, 120);
        assert_eq!(
            text.matches("⑂ dotfiles · main · a/dotfiles").count(),
            1,
            "{text}"
        );
        assert_eq!(
            text.matches("⑂ dotfiles · main · b/dotfiles").count(),
            1,
            "{text}"
        );
    }

    #[test]
    fn show_placement_includes_pr_state_and_ci() {
        let agent = agent_in_lane(
            "coder",
            Some("feature"),
            Some("/repo/worktrees/feature"),
            None,
        );
        let peers = [&agent];
        let report = rimz::sidebar::enrich::agents::build_entry(
            &rimz::agents::ParkDemotion::default(),
            &agent,
            None,
            Some(rimz::sidebar::enrich::agents::PrInfo {
                number: Some(91),
                state: rimz::store::snapshot::WorktreePrState::Open,
                ci: Some(rimz::store::snapshot::WorktreeCi::Failing),
            }),
            rimz::address::agent_handle(peers[0], &peers, false),
            None,
            Timestamp::UNIX_EPOCH,
            rimz::sidebar::enrich::agents::ReportOverrides::default(),
        );
        let mut out = anstream::StripStream::new(Vec::new());
        super::show::render_identity_section(&mut out, &report, None, None).unwrap();
        let text = String::from_utf8(out.into_inner()).unwrap();

        assert!(
            text.contains("pr:") && text.contains("#91 open · ci failing"),
            "{text}"
        );
    }

    #[test]
    fn show_activity_projects_phase_only_for_active_turns() {
        let now = Timestamp::from_second(2_000).unwrap();
        let mut active =
            agent_with_status("active", AgentStatus::Running, TurnPhase::Acting, 1_000);
        active.description = Some("ship\nwide\tfix".to_owned());
        let mut idle = agent_with_status("idle", AgentStatus::Idle, TurnPhase::Idle, 1_000);
        let stop = rimz::agents::IdleStop {
            after_secs: 1_200,
            requested_at: Timestamp::from_second(900).unwrap(),
            requested_by: Some("@lead".to_owned()),
        };
        active.idle_stop = Some(rimz::agents::PendingIdleStop {
            stop: stop.clone(),
            due_at: None,
        });
        idle.idle_stop = Some(rimz::agents::PendingIdleStop {
            stop,
            due_at: Some(Timestamp::from_second(2_200).unwrap()),
        });
        let report = |agent: &AgentState| {
            let peers = [agent];
            rimz::sidebar::enrich::agents::build_entry(
                &rimz::agents::ParkDemotion::default(),
                agent,
                None,
                None,
                rimz::address::agent_handle(peers[0], &peers, false),
                None,
                now,
                rimz::sidebar::enrich::agents::ReportOverrides::default(),
            )
        };
        let active = report(&active);
        let idle = report(&idle);

        let mut active_out = anstream::StripStream::new(Vec::new());
        super::show::render_activity_section(
            &mut active_out,
            &active,
            None,
            None,
            None,
            false,
            now,
        )
        .expect("render active activity");
        let active_text = String::from_utf8(active_out.into_inner()).expect("utf8");
        assert!(
            active_text.contains("running (acting)")
                && active_text.lines().any(|line| line == "ship wide fix"),
            "{active_text}"
        );
        assert!(
            active_text
                .lines()
                .any(|line| line.contains("idle_stop:") && line.ends_with("after 20m idle (@lead)")),
            "a busy agent's clock is not running: {active_text}"
        );
        assert!(
            serde_json::to_value(&active).unwrap()["idle_stop"]
                .get("due_at")
                .is_none()
        );

        let mut idle_out = anstream::StripStream::new(Vec::new());
        super::show::render_activity_section(&mut idle_out, &idle, None, None, None, false, now)
            .expect("render idle activity");
        let idle_text = String::from_utf8(idle_out.into_inner()).expect("utf8");
        assert!(idle_text.starts_with("idle ·"), "{idle_text}");
        assert!(!idle_text.contains("(idle)"), "{idle_text}");
        assert!(!idle_text.contains("(acting)"), "{idle_text}");
        assert!(
            idle_text.lines().any(|line| line.contains("idle_stop:")
                && line.ends_with("after 20m idle, in 4m (@lead)")),
            "{idle_text}"
        );
        assert_eq!(
            serde_json::to_value(&idle).unwrap()["idle_stop"],
            serde_json::json!({
                "after_secs": 1_200, "requested_at": "1970-01-01T00:15:00Z",
                "requested_by": "@lead", "due_at": "1970-01-01T00:36:40Z"
            })
        );

        let mut native_wait = agent_with_status(
            "droid-wait",
            AgentStatus::Running,
            TurnPhase::Reasoning,
            1_000,
        );
        let mut context = rimz::agents::AgentContext::new("droid", now);
        context.settle = Some(rimz::agents::TurnSettle::new(
            Timestamp::from_second(1_010).unwrap(),
            rimz::agents::TurnSettleOutcome::NativeWait,
        ));
        native_wait.context = Some(context);
        let native_wait = report(&native_wait);
        let mut native_out = anstream::StripStream::new(Vec::new());
        super::show::render_activity_section(
            &mut native_out,
            &native_wait,
            None,
            None,
            None,
            false,
            now,
        )
        .expect("render native wait activity");
        let native_text = String::from_utf8(native_out.into_inner()).expect("utf8");
        assert!(native_text.contains("waiting"), "{native_text}");
        assert!(!native_text.contains("phase:"), "{native_text}");
    }
}

mod automation {
    use super::*;

    #[test]
    fn create_on_miss_launches_kinds_and_agent_profiles_but_not_commands() {
        let mut profiles = planner_profiles();
        profiles.0.insert(
            "land~triager".to_owned(),
            toml::from_str("agent = 'claude'").unwrap(),
        );

        assert!(!is_launchable_type("land~triager", &profiles));
        assert!(is_launchable_type("codex", &profiles));
        assert!(is_launchable_type("planner", &profiles));
        assert!(!is_launchable_type("vim", &profiles));
        assert!(!is_launchable_type("swift-otter", &profiles));
    }
}

#[test]
fn provider_binding_debug_redacts_account_key() {
    let binding = |key: &str| {
        rimz::agents::ProviderAccountBinding::decode(&format!(
            r#"{{"scope":{{"kind":"sub_provider","provider":"alibaba","variant":"international"}},"account_key":"{key}"}}"#
        ))
        .expect("binding")
    };
    let expected = binding("owner");
    assert!(!format!("{expected:?}").contains("owner"));
}

#[test]
fn wait_style_labels_only_plural_or_any_results() {
    assert!(matches!(
        wait::WaitStyle::new(1, false, true),
        wait::WaitStyle::Single { json: true }
    ));
    assert_eq!(
        wait::WaitStyle::new(2, false, true),
        wait::WaitStyle::All { json: true },
    );
    assert_eq!(
        wait::WaitStyle::new(1, true, false),
        wait::WaitStyle::Any { json: false },
    );
}

#[test]
fn wait_reason_reports_only_changes_and_resets_after_running() {
    use rimz::message::turn_wait::TurnWaitReason;

    let mut err = Vec::new();
    let mut previous = None;
    for reason in [
        TurnWaitReason::Paused,
        TurnWaitReason::Paused,
        TurnWaitReason::Running,
        TurnWaitReason::Paused,
        TurnWaitReason::NoTurnStarted,
        TurnWaitReason::MessageQueued,
    ] {
        wait::report_wait_reason(&mut err, &mut previous, Some(reason), "@coder#a", None).unwrap();
    }
    assert_eq!(
        String::from_utf8(err).unwrap(),
        concat!(
            "waiting on @coder#a: it is paused\n",
            "waiting on @coder#a: it is paused\n",
            "waiting on @coder#a: no turn started\n",
            "waiting on @coder#a: it has a message queued; this rest is not its finish\n",
        )
    );

    // A differing pet name joins the prose; the answer command keeps the bare address.
    let mut err = Vec::new();
    wait::report_wait_reason(
        &mut err,
        &mut None,
        Some(TurnWaitReason::WaitingOnPerson(None)),
        "@coder#a",
        Some("round-binder"),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "waiting on @coder#a (@round-binder): it is waiting on a person; answer: rimz answer '@coder#a'\n"
    );
}

#[test]
fn plural_wait_block_prints_completed_answer() {
    let mut record = RunRecord::new(
        WorkspaceId::from_project_root(Path::new("/tmp/rimz-wait")),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "go".to_owned(),
        PathBuf::from("/tmp/rimz-wait"),
    );
    record.status = RunStatus::Completed;
    record.last_message = Some("child answer\n".to_owned());
    let outcome = wait::TargetOutcome {
        reference: "calm-fox".to_owned(),
        name: "calm-fox".to_owned(),
        payload: wait::TerminalPayload::Run(Box::new(record)),
    };
    let mut out = Vec::new();
    let mut err = Vec::new();

    wait::print_wait_block(
        &mut out,
        &mut err,
        &outcome,
        crate::cli::render::prose::Prose::Raw,
    )
    .unwrap();

    assert_eq!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string(),
        "--- calm-fox (completed) ---\nchild answer\n\n"
    );
    assert!(err.is_empty());
}

#[test]
fn plural_wait_block_marks_failure_and_prints_forensics() {
    let mut record = RunRecord::new(
        WorkspaceId::from_project_root(Path::new("/tmp/rimz-wait")),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "go".to_owned(),
        PathBuf::from("/tmp/rimz-wait"),
    );
    record.status = RunStatus::Failed;
    record.failure_tail = Some("provider failed".to_owned());
    let outcome = wait::TargetOutcome {
        reference: "bright-owl".to_owned(),
        name: "bright-owl".to_owned(),
        payload: wait::TerminalPayload::Run(Box::new(record)),
    };
    let mut out = Vec::new();
    let mut err = Vec::new();

    wait::print_wait_block(
        &mut out,
        &mut err,
        &outcome,
        crate::cli::render::prose::Prose::Raw,
    )
    .unwrap();

    assert_eq!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string(),
        "--- bright-owl (failed) ---\n\n"
    );
    let err = anstream::adapter::strip_str(&String::from_utf8(err).unwrap()).to_string();
    assert!(err.starts_with("--- bright-owl (failed) ---\n"));
    assert!(err.contains("rimz: run failed (exit 1)"));
    assert!(err.contains("provider failed"));
}

#[test]
fn plural_wait_block_for_agent_payload_prints_last_message() {
    let agent = agent_with_status(
        "agent_0123456789abcdef0123456789abcdef",
        AgentStatus::Idle,
        TurnPhase::Idle,
        1_000,
    );
    let outcome = wait::TargetOutcome {
        reference: "quiet-lynx".to_owned(),
        name: "quiet-lynx".to_owned(),
        payload: wait::TerminalPayload::Agent {
            agent: Box::new(agent),
            completion: rimz::agents::TurnCompletion::Completed,
            last_message: Some("reviewed; two findings".to_owned()),
        },
    };
    let mut out = Vec::new();
    let mut err = Vec::new();

    wait::print_wait_block(
        &mut out,
        &mut err,
        &outcome,
        crate::cli::render::prose::Prose::Raw,
    )
    .unwrap();

    assert_eq!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string(),
        "--- quiet-lynx (completed) ---\nreviewed; two findings\n\n"
    );
    assert!(err.is_empty());
    assert_eq!(
        serde_json::to_value(wait::entry(&outcome)).unwrap()["last_message"],
        "reviewed; two findings"
    );
}

#[test]
fn agent_wait_entry_keeps_the_settled_completion_after_status_changes() {
    use rimz::agents::TurnCompletion;

    for (completion, status, exit) in [
        (TurnCompletion::Failed, "failed", 1),
        (TurnCompletion::Completed, "completed", 0),
    ] {
        for later_status in [
            AgentStatus::Running,
            AgentStatus::Success,
            AgentStatus::Failed,
        ] {
            let agent = agent_with_status(
                "agent_0123456789abcdef0123456789abcdef",
                later_status,
                TurnPhase::Idle,
                1_000,
            );
            let outcome = wait::TargetOutcome {
                reference: "quiet-lynx".to_owned(),
                name: "quiet-lynx".to_owned(),
                payload: wait::TerminalPayload::Agent {
                    agent: Box::new(agent),
                    completion,
                    last_message: None,
                },
            };
            let entry = serde_json::to_value(wait::entry(&outcome)).unwrap();
            assert_eq!(
                entry["status"], status,
                "{completion:?} then {later_status:?}"
            );
            assert_eq!(entry["exit"], exit, "{completion:?} then {later_status:?}");
        }
    }
}

#[test]
fn agent_wait_settles_on_this_turns_final_message_or_after_grace() {
    use rimz::agents::TurnCompletion;
    use rimz::transcript::{TranscriptEntry, TranscriptKind};
    use std::time::Instant;

    let started = Timestamp::from_second(1_000).unwrap();
    let entry = |second| {
        TranscriptEntry::new(
            Timestamp::from_second(second).unwrap(),
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("peer"),
            TranscriptKind::Assistant,
            format!("answer at {second}"),
        )
    };
    let now = Instant::now();
    let mut seen = None;

    assert_eq!(
        rimz::launcher::agent_join::settle_agent_turn(
            TurnCompletion::Open,
            Some(started),
            Some(entry(1_001)),
            &mut seen,
            (now, None)
        ),
        None
    );
    assert_eq!(
        rimz::launcher::agent_join::settle_agent_turn(
            TurnCompletion::Completed,
            Some(started),
            Some(entry(999)),
            &mut seen,
            (now, None)
        ),
        None
    );
    assert_eq!(
        rimz::launcher::agent_join::settle_agent_turn(
            TurnCompletion::Completed,
            Some(started),
            Some(entry(1_001)),
            &mut seen,
            (now, None)
        ),
        Some(Some("answer at 1001".to_owned()))
    );
    assert_eq!(
        rimz::launcher::agent_join::settle_agent_turn(
            TurnCompletion::Failed,
            Some(started),
            Some(entry(999)),
            &mut None,
            (now, None)
        ),
        Some(None)
    );

    let mut seen = None;
    assert_eq!(
        rimz::launcher::agent_join::settle_agent_turn(
            TurnCompletion::Completed,
            Some(started),
            None,
            &mut seen,
            (now, None)
        ),
        None
    );
    assert_eq!(
        rimz::launcher::agent_join::settle_agent_turn(
            TurnCompletion::Completed,
            Some(started),
            None,
            &mut seen,
            (now + Duration::from_secs(3), None)
        ),
        Some(None)
    );
    let mut seen = None;
    assert_eq!(
        rimz::launcher::agent_join::settle_agent_turn(
            TurnCompletion::Completed,
            Some(started),
            None,
            &mut seen,
            (now, Some(now))
        ),
        Some(None)
    );
}

#[test]
fn plural_wait_json_entry_includes_last_message() {
    let mut record = RunRecord::new(
        WorkspaceId::from_project_root(Path::new("/tmp/rimz-wait")),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "go".to_owned(),
        PathBuf::from("/tmp/rimz-wait"),
    );
    record.status = RunStatus::Completed;
    record.last_message = Some("finished review".to_owned());
    let outcome = wait::TargetOutcome {
        reference: "calm-fox".to_owned(),
        name: "calm-fox".to_owned(),
        payload: wait::TerminalPayload::Run(Box::new(record)),
    };

    let value = serde_json::to_value(wait::entry(&outcome)).unwrap();

    assert_eq!(value["last_message"], "finished review");
}

fn render_agents_text(
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    now: Timestamp,
    max_width: usize,
) -> String {
    render_agents_text_with_theme(snapshot, now, max_width, &ThemeConfig::default())
}

fn render_agents_text_with_theme(
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    now: Timestamp,
    max_width: usize,
    theme: &ThemeConfig,
) -> String {
    let agents: Vec<&AgentState> = snapshot.agents.iter().collect();
    let mut out = anstream::StripStream::new(Vec::new());
    render_agents_table(
        &rimz::agents::ParkDemotion::default(),
        &mut out,
        snapshot,
        &agents,
        now,
        max_width,
        theme,
        &crate::cli::CurrentChannel::Unscoped.address_context(),
    )
    .expect("render agents table");
    String::from_utf8(out.into_inner()).expect("utf8")
}

fn agent_with_turn_error(
    mut agent: AgentState,
    class: TurnErrorClass,
    at: i64,
    label: &str,
) -> AgentState {
    let at = Timestamp::from_second(at).unwrap();
    let mut context = rimz::agents::AgentContext::new(&agent.kind.to_string(), at);
    context.turn_error = Some(AgentTurnError {
        model: None,
        ended_turn: false,
        class,
        at,
        label: Some(label.to_owned()),
        refill_at: None,
    });
    agent.context = Some(context);
    agent
}

fn agent_in_lane(
    id: &str,
    channel: Option<&str>,
    worktree: Option<&str>,
    team: Option<&str>,
) -> AgentState {
    let mut agent = agent_with_status(id, AgentStatus::Idle, TurnPhase::Idle, 1_000);
    agent.worktree_path = worktree.map(ToOwned::to_owned);
    agent.worktree_branch = worktree.map(|_| "main".to_owned());
    // The render fixtures' project root is `/repo/main`.
    if worktree == Some("/repo/main") {
        rimz::testkit::set_trunk(&mut agent);
    }
    match (channel, worktree) {
        (Some(name), _) => rimz::testkit::set_lane(&mut agent, name),
        (None, Some(path)) if path.starts_with("/home/") => {
            agent.lane = Some(
                serde_json::from_value(serde_json::json!({"home": "foreign", "path": path}))
                    .unwrap(),
            );
        }
        (None, Some(_)) => rimz::testkit::set_own_lane(&mut agent),
        (None, None) => {}
    }
    agent.team = team.map(ToOwned::to_owned);
    agent
}

fn agent_with_status(id: &str, status: AgentStatus, phase: TurnPhase, activity: i64) -> AgentState {
    let at = Timestamp::from_second(activity).unwrap();
    AgentState {
        status,
        phase,
        worktree_path: Some("/tmp/rimz-agents-table".to_owned()),
        worktree_branch: Some("main".to_owned()),
        ..rimz::testkit::agent_state("claude", id, at)
    }
}

#[test]
fn mark_completes_its_three_marks() {
    let mut command = crate::cli::Cli::command();
    let args = ["rimz", "agents", "mark", "@otter", ""]
        .map(std::ffi::OsString::from)
        .to_vec();
    let candidates = clap_complete::engine::complete(&mut command, args, 4, None).unwrap();
    let values = candidates
        .iter()
        .map(|candidate| candidate.get_value().to_string_lossy().into_owned())
        .filter(|value| !value.starts_with('-'))
        .collect::<Vec<_>>();
    assert_eq!(values, ["read", "unread", "alert"]);
}

#[test]
fn idle_stop_receipt_names_the_person_and_prints_the_groups_after_the_booking() {
    use rimz::harness::idle_stop::started::{RowKind, Started, StartedRow};
    let now = jiff::Timestamp::from_second(3_600).unwrap();
    let row = |kind, name: &str| StartedRow {
        kind,
        name: name.to_owned(),
        status: "queued".to_owned(),
        tone: rimz::agents::AgentStatus::Sleeping,
        phase: rimz::agents::TurnPhase::Idle,
        provider: None,
        since: Some(jiff::Timestamp::from_second(3_480).unwrap()),
        due: None,
        detail: Vec::new(),
        key: None,
        command: None,
    };
    let started = Started {
        holding: vec![row(RowKind::Message, "msg_1")],
        closing: vec![row(RowKind::Subagent, "@child")],
        outliving: vec![row(RowKind::Agent, "@peer")],
    };
    // A blank line before each group, its name at column 0, and one alignment for every row.
    let groups = |[holding, closing, outliving]: [&str; 3]| {
        format!(
            "\n{holding}\n  message   msg_1   queued  2m ago\n\
             \n{closing}\n  subagent  @child  queued  2m ago\n\
             \n{outliving}\n  agent     @peer   queued  2m ago\n"
        )
    };
    let receipt = |subject: Option<&str>, replaced: &str, read: anyhow::Result<Started>| {
        let (mut out, mut err) = (anstream::StripStream::new(Vec::new()), Vec::new());
        super::stop::write_idle_receipt(&mut out, &mut err, subject, "3m", replaced, read, now)
            .expect("a receipt never fails the booking");
        (
            String::from_utf8(out.into_inner()).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    };

    assert_eq!(
        receipt(None, "", Ok(started.clone())),
        (
            "stop booked: you close after 3m idle, once nothing holds you. A prompt from the user \
             withdraws it.\n"
                .to_owned()
                + &groups([
                    "holding your stop",
                    "closing with you",
                    "still running after you close",
                ]),
            String::new()
        )
    );
    assert_eq!(
        receipt(
            Some("@coder"),
            " (replaces the pending 5m request)",
            Ok(started.clone())
        ),
        (
            "stop booked: @coder closes after 3m idle (replaces the pending 5m request), once \
             nothing holds it. A prompt from the user withdraws it.\n"
                .to_owned()
                + &groups([
                    "holding its stop",
                    "closing with it",
                    "still running after it closes",
                ]),
            String::new()
        )
    );
    let first_line = "stop booked: @coder closes after 3m idle, once nothing holds it. A prompt \
                      from the user withdraws it.\n";
    assert_eq!(
        receipt(Some("@coder"), "", Ok(Started::default())),
        (first_line.to_owned(), String::new()),
        "empty groups print nothing"
    );
    assert_eq!(
        receipt(Some("@coder"), "", Err(anyhow::anyhow!("runs unreadable"))),
        (
            first_line.to_owned(),
            "warning: the stop is booked, but what it started could not be read: runs unreadable\n"
                .to_owned()
        ),
        "a failed read after the booking keeps the first line and the booking"
    );
}

#[test]
fn supervised_entries_build_seat_requests() {
    use rimz::agents::PermissionMode;
    use rimz::config::Isolation;
    use rimz::harness::budget::BudgetSpec;
    use rimz::harness::seat::SeatRequest;
    use std::time::Duration;

    for (flag, extra) in [("-p", &[][..]), ("--stay", &["false"][..])] {
        let mut argv = vec!["rimz", "coder", "fix it", flag];
        argv.extend_from_slice(extra);
        argv.extend([
            "--harness",
            "claude",
            "--tier",
            "junior",
            "--effort",
            " low ",
            "--account",
            "work",
            "--auto-approve",
            "--isolation",
            "scoped",
            "--budget",
            "5",
            "--max-turns",
            "4",
            "--no-fast",
            "--timeout",
            "5m",
        ]);
        let (request, _) = into_supervised_request(parse_agents(&argv)).unwrap();
        assert_eq!(
            request.seat,
            SeatRequest {
                profile: Some("coder".to_owned()),
                harness: Some(rimz::agents::resolve_harness("claude").unwrap()),
                model: Some("junior".to_owned()),
                effort: Some("low".to_owned()),
                account: Some("work".parse().unwrap()),
                mode: Some(PermissionMode::AutoApprove),
                isolation: Some(Isolation::Scoped),
                budget: Some("5".parse::<BudgetSpec>().unwrap()),
                timeout: None,
                max_turns: Some(4),
                fast: Some(false),
            },
            "{flag}"
        );
    }

    let subagent_launch = AgentLaunchArgs {
        spec: Some("scout".to_owned()),
        print: true,
        subagent: true,
        overrides: LaunchOverrideArgs {
            harness: Some(rimz::agents::resolve_harness("claude").unwrap()),
            tier: Some(rimz::config::tiers::ModelTier::Junior),
            effort: Some(" low ".to_owned()),
            fast: true,
            isolation: Some(Isolation::Sandbox),
            auto_approve: true,
            ..Default::default()
        },
        timeout: Some(Duration::from_secs(12 * 60)),
        max_turns: Some(5),
        ..Default::default()
    }
    .with_prompt(Some("check tests".to_owned()));
    let (subagent_req, _) =
        into_supervised_request(AgentsArgs::from_launch(subagent_launch)).unwrap();
    assert_eq!(
        subagent_req.seat,
        SeatRequest {
            profile: Some("scout".to_owned()),
            harness: Some(rimz::agents::resolve_harness("claude").unwrap()),
            model: Some("junior".to_owned()),
            effort: Some("low".to_owned()),
            account: None,
            mode: Some(PermissionMode::AutoApprove),
            isolation: Some(Isolation::Sandbox),
            budget: None,
            timeout: Some(Duration::from_secs(12 * 60)),
            max_turns: Some(5),
            fast: Some(true),
        }
    );

    let fanout_launch = AgentLaunchArgs {
        spec: Some("scout".to_owned()),
        print: true,
        subagent: true,
        overrides: LaunchOverrideArgs {
            harness: Some(rimz::agents::resolve_harness("claude").unwrap()),
            model: Some(" opus ".to_owned()),
            effort: Some(" high ".to_owned()),
            no_fast: true,
            ..Default::default()
        },
        timeout: Some(Duration::from_secs(7 * 60)),
        max_turns: Some(3),
        ..Default::default()
    }
    .with_prompt(Some("inspect".to_owned()));
    let (fanout_req, _) = into_supervised_request(AgentsArgs::from_launch(fanout_launch)).unwrap();
    assert_eq!(
        fanout_req.seat,
        SeatRequest {
            profile: Some("scout".to_owned()),
            harness: Some(rimz::agents::resolve_harness("claude").unwrap()),
            model: Some("opus".to_owned()),
            effort: Some("high".to_owned()),
            account: None,
            mode: None,
            isolation: None,
            budget: None,
            timeout: Some(Duration::from_secs(7 * 60)),
            max_turns: Some(3),
            fast: Some(false),
        }
    );
}

#[test]
fn exec_cli_accepts_hibernate_hold_and_18c9787075_hold_unloaded_argv() {
    let sample_18c9787075_argv = [
        "agents",
        "exec",
        "claude",
        "--hold-unloaded",
        "/tmp/hold-req.json",
        "--control-sock-fd",
        "7",
    ];
    let parsed_old = AgentsHarness::try_parse_from(sample_18c9787075_argv).unwrap();
    let Some(AgentsSubcmd::Exec(exec_old)) = parsed_old.args.command else {
        panic!("expected Exec subcommand");
    };
    assert_eq!(exec_old.kind, "claude");
    assert_eq!(
        exec_old.hibernate_hold.as_deref(),
        Some(Path::new("/tmp/hold-req.json"))
    );
    assert_eq!(exec_old.control_sock_fd, Some(7));
    assert!(!exec_old.wake);

    let parsed_new = AgentsHarness::try_parse_from([
        "agents",
        "exec",
        "claude",
        "--hibernate-hold",
        "/tmp/hold-req.json",
        "--control-sock-fd",
        "9",
        "--wake",
    ])
    .unwrap();
    let Some(AgentsSubcmd::Exec(exec_new)) = parsed_new.args.command else {
        panic!("expected Exec subcommand");
    };
    assert_eq!(exec_new.kind, "claude");
    assert_eq!(
        exec_new.hibernate_hold.as_deref(),
        Some(Path::new("/tmp/hold-req.json"))
    );
    assert_eq!(exec_new.control_sock_fd, Some(9));
    assert!(exec_new.wake);

    assert!(
        AgentsHarness::try_parse_from(["agents", "exec", "claude", "--control-sock-fd", "7"])
            .is_err()
    );
    assert!(AgentsHarness::try_parse_from(["agents", "exec", "claude", "--wake"]).is_err());
}
