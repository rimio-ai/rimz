use super::*;

#[test]
fn only_hook_feeds_need_environment_parsing() {
    for (args, expected) in [
        (vec!["statusline", "feed", "--source", "claude"], false),
        (vec!["hooks", "feed", "--source", "claude"], true),
        (
            vec!["--mux", "tmux", "hooks", "feed", "--source", "claude"],
            true,
        ),
        (vec!["message", "@coder", "feed"], false),
        (vec!["hooks", "apply"], false),
    ] {
        assert_eq!(
            needs_hook_environment(args.iter().map(OsString::from)),
            expected,
            "{args:?}"
        );
    }
}

#[test]
fn hot_cli_preserves_values_and_defers_help_and_errors() {
    for args in [
        vec!["rimz", "hooks", "feed", "--source", "claude"],
        vec![
            "rimz", "--mux", "tmux", "hooks", "feed", "--source", "codex", "--event", "Stop",
        ],
        vec![
            "rimz",
            "hooks",
            "apply",
            "--recover-from",
            "frame",
            "--with-lifetime-lock",
        ],
        vec![
            "rimz",
            "statusline",
            "feed",
            "--source",
            "claude",
            "--color",
            "never",
        ],
        vec![
            "rimz",
            "--root",
            "/project",
            "statusline",
            "feed",
            "--source",
            "qwen",
        ],
        vec!["rimz", "mod", "feed", "--source", "claude"],
    ] {
        let actual = try_hot_cli(args.iter().map(OsString::from).collect());
        assert!(actual.is_some(), "hot path was not parsed: {args:?}");
        let (canonical, actual) = actual.unwrap();
        let expected = Cli::parse_from(&args);
        assert_eq!(canonical, parsed_scope(&args).0);
        assert_eq!(format!("{actual:?}"), format!("{expected:?}"), "{args:?}");
    }
    for args in [
        vec!["rimz", "hooks", "feed", "--source", "claude", "--help"],
        vec!["rimz", "hooks", "feed"],
        vec!["rimz", "hooks", "feed", "--source", "claude", "--unknown"],
        vec!["rimz", "--version", "hooks", "feed"],
        vec!["rimz", "hooks", "install", "feed"],
        vec!["rimz", "message", "@coder", "feed"],
        vec!["rimz", "--attach", "hooks", "feed", "--source", "claude"],
    ] {
        assert!(
            try_hot_cli(args.iter().map(OsString::from).collect()).is_none(),
            "full parse must handle {args:?}"
        );
    }
}

#[test]
fn caller_launch_anchors_at_the_recorded_checkout() {
    use rimz::launcher::checkout::anchor_caller_workspace;

    let checkout = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(checkout.path())
            .status()
            .unwrap()
            .success()
    );
    let globals = Cli::parse_from(["rimz", "agents"]).global;
    let shell = rimz::workspace::WorkspaceResolver::resolve(scratch.path(), None).unwrap();
    let mut caller =
        rimz::agents::AgentState::stub("claude", "parent", rimz::agents::AgentStatus::Idle);
    caller.worktree_path = Some(checkout.path().display().to_string());
    let root = globals.root.as_deref();
    let anchored = anchor_caller_workspace(shell.clone(), Some(&caller), root).unwrap();
    assert_eq!(
        anchored.worktree_root,
        checkout.path().canonicalize().unwrap()
    );
    assert_eq!(
        anchored.cwd_project_root,
        Some(checkout.path().canonicalize().unwrap())
    );
    let subdir = checkout.path().join("packages/web");
    std::fs::create_dir_all(&subdir).unwrap();
    caller.checkout = Some(subdir.display().to_string());
    let anchored = anchor_caller_workspace(shell.clone(), Some(&caller), root).unwrap();
    assert_eq!(anchored.worktree_root, subdir.canonicalize().unwrap());
    let launch = rimz::worktree::resolve_launch_checkout(
        &anchored,
        &Default::default(),
        None,
        None,
        rimz::worktree::LaunchBase::Configured,
    )
    .unwrap();
    assert_eq!(launch.cwd, subdir.canonicalize().unwrap());
    assert_eq!(
        anchored.cwd_project_root,
        Some(checkout.path().canonicalize().unwrap())
    );
    caller.checkout = None;
    caller.worktree_path = None;
    for caller in [Some(&caller), None] {
        let anchored = anchor_caller_workspace(shell.clone(), caller, root).unwrap();
        assert_eq!(anchored.worktree_root, shell.worktree_root);
    }
    let missing = checkout.path().join("gone");
    caller.worktree_path = Some(missing.display().to_string());
    let error = anchor_caller_workspace(shell, Some(&caller), root).unwrap_err();
    assert!(error.to_string().contains(&missing.display().to_string()));
}

#[test]
fn parse_choice_blank_uses_default() {
    for answer in ["", " \t\n"] {
        assert_eq!(
            parse_choice(answer, &["resume", "fresh", "cancel"], 2),
            Some(2)
        );
    }
}

#[test]
fn parse_choice_matches_full_words_and_unique_prefixes() {
    let choices = ["Resume", "fresh", "cancel"];
    for (answer, expected) in [
        ("resume", 0),
        (" FRESH\n", 1),
        ("Cancel", 2),
        ("R", 0),
        ("f", 1),
        ("C", 2),
        ("frE", 1),
    ] {
        assert_eq!(parse_choice(answer, &choices, 0), Some(expected));
    }
}

#[test]
fn parse_choice_rejects_ambiguous_prefixes_and_invalid_answers() {
    for answer in ["r", "RE", "garbage", "fresh extra"] {
        assert_eq!(
            parse_choice(answer, &["resume", "remove", "fresh"], 0),
            None
        );
    }
}

#[test]
fn parse_choice_full_match_wins_over_longer_prefix_match() {
    assert_eq!(parse_choice(" RE ", &["resume", "re"], 0), Some(1));
}

fn parsed_scope(args: &[&str]) -> (String, String, Option<String>, Option<String>) {
    let mut matches = help::customize(<Cli as CommandFactory>::command())
        .try_get_matches_from(args)
        .unwrap();
    let canonical = matches.subcommand_name().unwrap_or("start").to_owned();
    let cli = Cli::from_arg_matches_mut(&mut matches).unwrap();
    let facts = scope_facts(&canonical, cli.subcommand.as_ref());
    let command = facts.command.to_owned();
    let session = facts.session.map(ToOwned::to_owned);
    let agent = facts.agent.map(ToOwned::to_owned);
    (canonical, command, session, agent)
}

fn workspace(
    project_root: &str,
    worktree_root: &str,
    worktree_branch: Option<&str>,
) -> rimz::ResolvedWorkspace {
    let project_root = PathBuf::from(project_root);
    rimz::ResolvedWorkspace {
        workspace_id: rimz::WorkspaceId::from_project_root(&project_root),
        cwd_project_root: Some(project_root.clone()),
        project_root,
        root_class: rimz::workspace::RootClass::Repo,
        worktree_root: PathBuf::from(worktree_root),
        worktree_branch: worktree_branch.map(ToOwned::to_owned),
        session_name: "rimz-test".to_owned(),
        mux_hint: None,
    }
}

#[test]
fn current_channel_uses_callers_card_before_worktree() {
    let root = workspace("/repo", "/repo", None);
    let worktree = workspace("/repo", "/repo-worktrees/other", Some("other"));
    let mut agent = rimz::testkit::agent_state("claude", "caller", jiff::Timestamp::UNIX_EPOCH);
    rimz::testkit::set_lane(&mut agent, "card");
    let caller = rimz::harness::ancestry::CallerIdentity {
        kind: agent.kind.clone(),
        launch_id: Some(agent.agent_id.clone()),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    for workspace in [&root, &worktree] {
        for ended in [false, true] {
            agent.ended_at = ended.then_some(jiff::Timestamp::UNIX_EPOCH);
            assert_eq!(
                current_channel_with(workspace, None, || Some((
                    caller.clone(),
                    vec![agent.clone()]
                )))
                .into_name(),
                Some("card".parse().unwrap()),
            );
        }
    }
    assert_eq!(
        current_channel_with(&root, Some("explicit".to_owned()), || panic!(
            "explicit channel needs no lookup"
        ))
        .into_name(),
        Some("explicit".parse().unwrap())
    );
    assert_eq!(current_channel_with(&root, None, || None).into_name(), None);
    assert_eq!(
        current_channel_with(&worktree, None, || Some((caller.clone(), vec![]))).into_name(),
        Some("other".parse().unwrap())
    );
    agent.channel = None;
    agent.worktree_path = Some("/elsewhere/own-card".to_owned());
    agent.lane = None;
    rimz::testkit::set_own_lane(&mut agent);
    let foreign = current_channel_with(&root, Some(String::new()), || Some((caller, vec![agent])));
    assert!(
        matches!(&foreign, CurrentChannel::Derived(name) if name.as_str() == "own-card"),
        "a foreign checkout's own lane is a derived channel: {:?}",
        foreign.as_deref()
    );
}

#[test]
fn an_explicit_trunk_alias_scopes_the_context_to_trunk() {
    let lane = |value| serde_json::from_value::<rimz::ids::Lane>(value).unwrap();
    let root = workspace("/repo", "/repo", None);
    let mut trunk = rimz::testkit::agent_state("claude", "trunk", jiff::Timestamp::UNIX_EPOCH);
    trunk.worktree_path = Some("/repo".to_owned());
    trunk.lane = Some(lane(serde_json::json!({"home": "trunk", "path": "/repo"})));
    let mut design = trunk.clone();
    design.lane = Some(lane(
        serde_json::json!({"home": "trunk", "path": "/repo", "name": "design"}),
    ));
    let scoped = |alias: &str| {
        current_channel_with(&root, Some(alias.to_owned()), || None)
            .address_context()
            .lane()
    };
    let lane = scoped("root").unwrap();
    assert!(rimz::address::agent_in_lane(&trunk, &lane));
    assert!(!rimz::address::agent_in_lane(&design, &lane));
    // Trunk's lane is `root` alone: `main`, its directory, and its path name no lane of trunk's.
    for alias in ["main", "repo", "/repo"] {
        let lane = scoped(alias);
        assert!(
            lane.as_ref().is_none_or(|lane| {
                !rimz::address::agent_in_lane(&trunk, lane)
                    && !rimz::address::agent_in_lane(&design, lane)
            }),
            "{alias}: {lane:?}"
        );
    }
}

#[test]
fn address_context_preserves_current_channel_provenance() {
    use rimz::address::ChannelOrigin;
    for (current, channel, origin) in [
        (
            CurrentChannel::Named("card".parse().unwrap()),
            Some("card"),
            ChannelOrigin::Stamped,
        ),
        (
            CurrentChannel::Derived("checkout".parse().unwrap()),
            Some("checkout"),
            ChannelOrigin::Directory,
        ),
        (CurrentChannel::Unscoped, None, ChannelOrigin::Stamped),
    ] {
        let context = current.address_context();
        assert_eq!(context.channel.as_ref().map(|lane| lane.as_str()), channel);
        assert_eq!(context.origin, origin);
    }
}

fn workspace_with_roots(room: &str, cwd: Option<&str>) -> rimz::ResolvedWorkspace {
    let project_root = PathBuf::from(room);
    rimz::ResolvedWorkspace {
        workspace_id: rimz::WorkspaceId::from_project_root(&project_root),
        project_root: project_root.clone(),
        cwd_project_root: cwd.map(PathBuf::from),
        root_class: rimz::workspace::RootClass::Repo,
        worktree_root: project_root,
        worktree_branch: Some("main".to_owned()),
        session_name: "rimz-test".to_owned(),
        mux_hint: None,
    }
}

#[test]
fn cross_repo_worktree_requires_explicit_terminal_confirmation() {
    let workspace = workspace_with_roots("/repos/room", Some("/repos/current"));
    let mut output = Vec::new();

    let proceed = confirm_cross_repo_worktree_with(
        &workspace,
        true,
        |question| {
            assert_eq!(
                question,
                "Create the worktree at the current Git root and manage its cleanup from there?"
            );
            Ok(false)
        },
        |message| {
            output.push(message.to_owned());
            Ok(())
        },
    )
    .expect("confirmation");

    assert!(!proceed);
    let output = output.join("\n");
    assert!(output.contains("/repos/room"));
    assert!(output.contains("/repos/current"));
    assert!(output.contains("Launch aborted; nothing changed."));
}

#[test]
fn cross_repo_worktree_refuses_non_terminal_input_with_root_hint() {
    let workspace = workspace_with_roots("/repos/room", Some("/repos/current"));
    let mut output = Vec::new();

    let err = confirm_cross_repo_worktree_with(
        &workspace,
        false,
        |_| -> Result<bool> { panic!("non-terminal input must not prompt") },
        |message| {
            output.push(message.to_owned());
            Ok(())
        },
    )
    .expect_err("non-terminal mismatch must refuse");

    let error = err.to_string();
    assert!(error.contains("/repos/room"));
    assert!(error.contains("/repos/current"));
    assert!(error.contains("--root /repos/current"));
    assert!(matches!(
        err.downcast_ref::<rimz::launcher::UnattendedRefusal>(),
        Some(rimz::launcher::UnattendedRefusal::CrossRepo { .. })
    ));
    assert!(output.join("\n").contains("current Git root"));
}

#[test]
fn explicit_root_avoids_cross_repo_confirmation() {
    let workspace = workspace_with_roots("/repos/current", Some("/repos/current"));

    let proceed = confirm_cross_repo_worktree_with(
        &workspace,
        false,
        |_| -> Result<bool> { panic!("equal roots must not prompt") },
        |_| panic!("equal roots must not warn"),
    )
    .expect("equal roots");

    assert!(proceed);
}

#[test]
fn room_channel_ignores_branch_for_lane_identity() {
    let branch = workspace("/code/project", "/code/project", Some("feat/auth"));
    assert_eq!(
        rimz::harness::lanes::directory_channel(&branch.project_root, &branch.worktree_root),
        None
    );

    let child_worktree = workspace("/code/project", "/code/project-wt/auth", None);
    assert_eq!(
        rimz::harness::lanes::directory_channel(
            &child_worktree.project_root,
            &child_worktree.worktree_root
        )
        .as_ref()
        .map(|lane| lane.as_str()),
        Some("auth")
    );
}

#[test]
fn mux_aliases_normalize_to_mux() {
    let mut cli = Cli::try_parse_from(["rimz", "--zellij"]).unwrap();
    cli.global.normalize().unwrap();
    assert_eq!(cli.global.mux, Some(MuxName::Zellij));

    let mut cli = Cli::try_parse_from(["rimz", "--tmux"]).unwrap();
    cli.global.normalize().unwrap();
    assert_eq!(cli.global.mux, Some(MuxName::Tmux));
}

#[test]
fn message_alias_parses_send_and_subcommands() {
    let cli = Cli::try_parse_from(["rimz", "msg", "@codex", "hi"]).unwrap();
    assert!(matches!(cli.subcommand, Some(Subcmd::Message(_))));

    let cli = Cli::try_parse_from(["rimz", "msg", "list"]).unwrap();
    assert!(matches!(cli.subcommand, Some(Subcmd::Message(_))));
}

#[test]
fn command_scope_uses_canonical_clap_labels() {
    assert_eq!(
        parsed_scope(&["rimz"]),
        ("start".to_owned(), "start".to_owned(), None, None)
    );
    assert_eq!(
        parsed_scope(&["rimz", "list"]),
        ("list".to_owned(), "list".to_owned(), None, None)
    );
    assert_eq!(
        parsed_scope(&["rimz", "msg", "@codex", "hi"]),
        ("message".to_owned(), "message".to_owned(), None, None)
    );
}

#[test]
fn command_scope_keeps_nested_labels_and_agent_identity() {
    for (args, expected) in [
        (vec!["rimz", "remote", "list"], ("remote list", None, None)),
        (vec!["rimz", "hooks", "apply"], ("hooks apply", None, None)),
        (
            vec!["rimz", "sidebar", "snapshot"],
            ("sidebar snapshot", None, None),
        ),
        (
            vec!["rimz", "hooks", "feed", "--source", "codex"],
            ("hooks feed", None, Some("codex")),
        ),
        (
            vec![
                "rimz",
                "hooks",
                "drain",
                "--project-root",
                "/workspace",
                "--once",
            ],
            ("hooks drain", None, None),
        ),
    ] {
        let (_, command, session, agent) = parsed_scope(&args);
        assert_eq!(
            (command.as_str(), session.as_deref(), agent.as_deref()),
            expected,
            "{args:?}"
        );
    }

    let workspace_id = rimz::WorkspaceId::from_project_root(std::path::Path::new("/workspace"));
    let request = rimz::agents::LifecycleRefreshRequest {
        kind: rimz::ids::AgentKind::new_unchecked("codex"),
        session_id: "sess-codex".to_owned(),
        workspace_id,
        model: None,
        server_url: None,
    };
    let mut argv = vec!["rimz".to_owned()];
    argv.extend(rimz::child_process::agent_helper_argv(
        "refresh-context",
        &request,
    ));
    let argv = argv.iter().map(String::as_str).collect::<Vec<_>>();
    let (_, command, session, agent) = parsed_scope(&argv);
    assert_eq!(
        (command.as_str(), session.as_deref(), agent.as_deref()),
        ("agents refresh-context", Some("sess-codex"), Some("codex")),
    );
}

#[test]
fn mux_aliases_are_global_flags() {
    let mut cli = Cli::try_parse_from(["rimz", "list", "--tmux"]).unwrap();
    cli.global.normalize().unwrap();
    assert_eq!(cli.global.mux, Some(MuxName::Tmux));
}

#[test]
fn mux_aliases_conflict_with_each_other_and_mux() {
    let mut cli = Cli::try_parse_from(["rimz", "--zellij", "--tmux"]).unwrap();
    let err = cli.global.normalize().unwrap_err();
    assert_eq!(err.to_string(), "choose one of --mux, --zellij, --tmux");

    let mut cli = Cli::try_parse_from(["rimz", "--mux", "zellij", "--zellij"]).unwrap();
    let err = cli.global.normalize().unwrap_err();
    assert_eq!(err.to_string(), "choose one of --mux, --zellij, --tmux");
}

#[test]
fn mux_option_still_normalizes_unchanged() {
    let mut cli = Cli::try_parse_from(["rimz", "--mux", "tmux"]).unwrap();
    cli.global.normalize().unwrap();
    assert_eq!(cli.global.mux, Some(MuxName::Tmux));
}

#[test]
fn current_channel_is_stable_across_branch_changes() {
    let before = workspace("/code/project", "/code/project-wt/auth", Some("feat/auth"));
    let after = workspace("/code/project", "/code/project-wt/auth", Some("scratch"));

    let before_channel =
        rimz::harness::lanes::directory_channel(&before.project_root, &before.worktree_root);
    let after_channel =
        rimz::harness::lanes::directory_channel(&after.project_root, &after.worktree_root);
    assert_eq!(before_channel, after_channel);
    assert_eq!(
        before_channel.as_ref().map(|lane| lane.as_str()),
        Some("auth")
    );
}

#[test]
fn removed_top_level_command_rejects_before_global_help() {
    assert!(
        reject_removed_top_level_tokens_from([
            OsString::from("autoping"),
            OsString::from("--help")
        ])
        .is_err()
    );
    assert!(
        reject_removed_top_level_tokens_from([
            OsString::from("--root"),
            OsString::from("."),
            OsString::from("autoping"),
            OsString::from("--help"),
        ])
        .is_err()
    );
    assert!(
        reject_removed_top_level_tokens_from([
            OsString::from("--refresh-ms"),
            OsString::from("100"),
            OsString::from("autoping"),
        ])
        .is_err()
    );
    assert!(
        reject_removed_top_level_tokens_from([
            OsString::from("--tmux"),
            OsString::from("autoping"),
        ])
        .is_err()
    );
    assert!(reject_removed_top_level_tokens_from([OsString::from("run")]).is_err());
    assert!(reject_removed_top_level_tokens_from([OsString::from("tab")]).is_ok());
    for args in [
        vec!["channel", "new", "x"],
        vec!["--mux", "tmux", "channel", "list"],
    ] {
        let err = reject_removed_top_level_tokens_from(args.into_iter().map(OsString::from))
            .expect_err("removed channel noun")
            .to_string();
        for replacement in [
            "`rimz channel` has been removed",
            "rimz agents <spec> --channel <name>",
            "rimz agents list --all",
            "rimz worktree list",
        ] {
            assert!(err.contains(replacement), "{err}");
        }
    }
    assert!(reject_removed_top_level_tokens_from([OsString::from("agents")]).is_ok());
    assert!(
        reject_removed_top_level_tokens_from([OsString::from("docs"), OsString::from("autoping"),])
            .is_ok()
    );
}

/// Every launch-option `--timeout` takes the tool's `timeout` grammar, capped at a year.
#[test]
fn every_launch_option_timeout_takes_the_tools_cap() {
    let commands: [&[&str]; 6] = [
        &["agents", "claude", "hi"],
        &["agents", "claude", "hi", "-p"],
        &["teams", "forge", "ship it"],
        &["teams", "launch", "forge"],
        &["watch", "pr=merged"],
        &["shell", "--", "true"],
    ];
    for command in commands {
        for (timeout, refusal) in [
            ("365d", None),
            (
                "400d",
                Some("duration `400d` is longer than the 365d maximum"),
            ),
            (
                "300000000000d",
                Some("duration `300000000000d` is longer than the 365d maximum"),
            ),
        ] {
            let (head, tail) = match command.iter().position(|word| *word == "--") {
                Some(split) => command.split_at(split),
                None => (command, &[][..]),
            };
            let argv = std::iter::once("rimz")
                .chain(head.iter().copied())
                .chain(["--timeout", timeout])
                .chain(tail.iter().copied());
            let parsed = Cli::try_parse_from(argv);
            match refusal {
                None => assert!(parsed.is_ok(), "{command:?} {timeout}: {:?}", parsed.err()),
                Some(refusal) => {
                    let error = parsed
                        .err()
                        .unwrap_or_else(|| panic!("{command:?} took {timeout}"));
                    assert!(error.to_string().contains(refusal), "{command:?}: {error}");
                }
            }
        }
    }
}

#[test]
fn free_text_positionals_refuse_unknown_flags_and_accept_plain_text_and_escapes() {
    use clap::error::ErrorKind;

    struct Case {
        name: &'static str,
        /// Tokens before the free-text slot (`rimz` omitted).
        prefix: &'static [&'static str],
        /// Optional known flag pair to test both before and after plain text.
        flag: &'static [&'static str],
        /// Whether `--` escapes the free-text slot (false on passthrough launches).
        double_dash_escapes: bool,
    }

    let cases = [
        Case {
            name: "agents bare",
            prefix: &["agents", "claude"],
            flag: &["--model", "opus"],
            double_dash_escapes: false,
        },
        Case {
            name: "agents launch",
            prefix: &["agents", "launch", "claude"],
            flag: &["--model", "opus"],
            double_dash_escapes: false,
        },
        Case {
            name: "subagents bare",
            prefix: &["subagents", "claude"],
            flag: &["--model", "opus"],
            double_dash_escapes: false,
        },
        Case {
            name: "subagents launch",
            prefix: &["subagents", "launch", "claude"],
            flag: &["--model", "opus"],
            double_dash_escapes: false,
        },
        Case {
            name: "teams bare",
            prefix: &["teams", "forge"],
            flag: &["--isolation", "host"],
            double_dash_escapes: true,
        },
        Case {
            name: "teams launch",
            prefix: &["teams", "launch", "forge"],
            flag: &["--isolation", "host"],
            double_dash_escapes: true,
        },
        Case {
            name: "teams resume",
            prefix: &["teams", "resume", "forge"],
            flag: &["--bg"],
            double_dash_escapes: true,
        },
        Case {
            name: "agents compact",
            prefix: &["agents", "compact", "@coder"],
            flag: &["--no-continue"],
            double_dash_escapes: true,
        },
        Case {
            name: "agents mark plain",
            prefix: &["agents", "mark", "@coder", "alert"],
            flag: &["--worktree", "feat"],
            double_dash_escapes: true,
        },
        Case {
            name: "agents mark --filter",
            prefix: &["agents", "mark", "--filter", "kind=claude", "alert"],
            flag: &["--all"],
            double_dash_escapes: true,
        },
        Case {
            name: "agents molt",
            prefix: &["agents", "molt"],
            flag: &["--harness", "claude"],
            double_dash_escapes: true,
        },
        Case {
            name: "teams flip plain",
            prefix: &["teams", "flip", "Review"],
            flag: &["--team", "forge"],
            double_dash_escapes: true,
        },
        Case {
            name: "teams flip addressed",
            prefix: &["teams", "flip", "forge#feat", "Review"],
            flag: &[],
            double_dash_escapes: true,
        },
        Case {
            name: "teams record plain",
            prefix: &["teams", "record", "Decisions"],
            flag: &[],
            double_dash_escapes: true,
        },
        Case {
            name: "teams record addressed",
            prefix: &["teams", "record", "forge#feat", "Decisions"],
            flag: &[],
            double_dash_escapes: true,
        },
        Case {
            name: "message plain",
            prefix: &["message", "@coder"],
            flag: &["--steer"],
            double_dash_escapes: true,
        },
        Case {
            name: "message --filter",
            prefix: &["message", "--filter", "kind=claude"],
            flag: &["--all"],
            double_dash_escapes: true,
        },
        Case {
            name: "pane send",
            prefix: &["pane", "send", "@coder"],
            flag: &["--enter"],
            double_dash_escapes: true,
        },
        Case {
            name: "asks raise self",
            prefix: &["asks", "raise"],
            flag: &[],
            double_dash_escapes: true,
        },
        Case {
            name: "asks raise targeted",
            prefix: &["asks", "raise", "@coder"],
            flag: &[],
            double_dash_escapes: true,
        },
        Case {
            name: "notes add",
            prefix: &["notes", "add", "handoff"],
            flag: &["--fence"],
            double_dash_escapes: true,
        },
    ];

    let mut failures = Vec::new();
    for case in cases {
        // 1. Unknown or mistyped flags in the free-text slot fail with UnknownArgument.
        for bad in ["--neon", "-x", "- Review"] {
            let mut argv = vec!["rimz"];
            argv.extend_from_slice(case.prefix);
            argv.push(bad);
            match Cli::try_parse_from(&argv) {
                Err(err) if err.kind() == ErrorKind::UnknownArgument => {}
                other => failures.push(format!(
                    "{} ({argv:?}): expected UnknownArgument, got {other:?}",
                    case.name
                )),
            }
        }
        // 2. Non-hyphen text parses cleanly, with known flags before and after.
        let mut plain = vec!["rimz"];
        plain.extend_from_slice(case.prefix);
        plain.push("plain text");
        if let Err(err) = Cli::try_parse_from(&plain) {
            failures.push(format!("{} plain ({plain:?}): {err}", case.name));
        }
        if !case.flag.is_empty() {
            let mut before = vec!["rimz"];
            before.extend_from_slice(case.prefix);
            before.extend_from_slice(case.flag);
            before.push("plain text");
            if let Err(err) = Cli::try_parse_from(&before) {
                failures.push(format!("{} flag-before ({before:?}): {err}", case.name));
            }
            let mut after = vec!["rimz"];
            after.extend_from_slice(case.prefix);
            after.push("plain text");
            after.extend_from_slice(case.flag);
            if let Err(err) = Cli::try_parse_from(&after) {
                failures.push(format!("{} flag-after ({after:?}): {err}", case.name));
            }
        }
        // 3. On non-passthrough commands, `--` escapes hyphen-led text into the slot.
        if case.double_dash_escapes {
            for escaped in ["--neon", "-x", "- Review", "--help"] {
                let mut argv = vec!["rimz"];
                argv.extend_from_slice(case.prefix);
                argv.extend_from_slice(case.flag);
                argv.push("--");
                argv.push(escaped);
                if let Err(err) = Cli::try_parse_from(&argv) {
                    failures.push(format!("{} escaped ({argv:?}): {err}", case.name));
                }
            }
        }
    }

    // `rimz submit` keeps `allow_hyphen_values = true` for negative JSON numbers.
    for value in ["-1", "-1e-3"] {
        if let Err(err) = Cli::try_parse_from(["rimz", "submit", value]) {
            failures.push(format!("submit {value}: {err}"));
        }
    }

    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn passthrough_launches_replace_the_stock_double_dash_tip_with_prompt() {
    use clap::error::ErrorKind;

    const EXPECTED_TIP: &str = "to pass a prompt starting with '-', use '--prompt <TEXT>' ('--' passes what follows to the provider)";

    let mut failures = Vec::new();

    for prefix in [
        &["rimz", "agents", "claude"][..],
        &["rimz", "agents", "launch", "claude"],
        &["rimz", "subagents", "claude"],
        &["rimz", "subagents", "launch", "claude"],
        &["rimz", "--color", "never", "agents", "claude"],
        &["rimz", "agents", "--color", "never", "launch", "claude"],
    ] {
        for bad in ["--neon", "-x", "- Review"] {
            let mut argv = prefix.to_vec();
            argv.push(bad);
            match try_parse_cli_from(&argv) {
                Err(err) if err.kind() == ErrorKind::UnknownArgument => {
                    let rendered = err.to_string();
                    if !rendered.contains(EXPECTED_TIP)
                        || rendered.contains("as a value, use '-- ")
                        || rendered.contains("--prompt=")
                    {
                        failures.push(format!("{argv:?}: unexpected tip:\n{rendered}"));
                    }
                }
                other => {
                    failures.push(format!("{argv:?}: expected UnknownArgument, got {other:?}"))
                }
            }
        }
        // A typo keeps clap's `similar argument` suggestion alongside the `--prompt` tip.
        let mut typo = prefix.to_vec();
        typo.push("--mdeol");
        match try_parse_cli_from(&typo) {
            Err(err) if err.kind() == ErrorKind::UnknownArgument => {
                let rendered = err.to_string();
                if !rendered.contains("--model")
                    || !rendered.contains(EXPECTED_TIP)
                    || rendered.contains("as a value, use '-- ")
                {
                    failures.push(format!("{typo:?}: unexpected typo tip:\n{rendered}"));
                }
            }
            other => failures.push(format!("{typo:?}: expected UnknownArgument, got {other:?}")),
        }
    }

    // `loop_launch::check` uses the same parser path and carries the rewritten tip.
    let dir = tempfile::tempdir().unwrap();
    let place = loop_launch::LoopLaunchPlace {
        project_root: dir.path(),
        each_worktree: false,
        worktree: None,
    };
    let tail = vec!["--neon".to_owned()];
    match loop_launch::check(
        rimz::config::LaunchKind::Agent,
        Some("claude"),
        &tail,
        &place,
    ) {
        Err(err) => {
            let rendered = err.to_string();
            if !rendered.contains(EXPECTED_TIP) || rendered.contains("as a value, use '-- ") {
                failures.push(format!("loop_launch::check unexpected error:\n{rendered}"));
            }
        }
        Ok(ok) => failures.push(format!("loop_launch::check accepted --neon: {ok:?}")),
    }

    // Retired flags keep their exact replacement text and never receive the `--prompt` tip.
    for (argv, expected) in [
        (
            &["rimz", "agents", "claude", "--from-pr=42"][..],
            "rimz worktree new --from-pr <PR>",
        ),
        (
            &["rimz", "agents", "claude", "--from-pr", "42"],
            "rimz worktree new --from-pr <PR>",
        ),
        (
            &["rimz", "agents", "claude", "--from-pr"],
            "rimz worktree new --from-pr <PR>",
        ),
        (
            &["rimz", "agents", "launch", "claude", "--from-pr=42"],
            "rimz worktree new --from-pr <PR>",
        ),
        (
            &["rimz", "teams", "forge", "--from-pr=42"],
            "rimz worktree new --from-pr <PR>",
        ),
        (
            &["rimz", "teams", "launch", "forge", "--from-pr", "42"],
            "rimz worktree new --from-pr <PR>",
        ),
        (
            &["rimz", "teams", "forge", "--resume"],
            "use --continue to reopen a cohort",
        ),
        (
            &["rimz", "teams", "forge", "--resume=sess-1"],
            "use --continue to reopen a cohort",
        ),
        (
            &["rimz", "teams", "launch", "forge", "--resume"],
            "use --continue to reopen a cohort",
        ),
        (
            &["rimz", "agents", "claude", "--fresh"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "agents", "claude", "--fresh=1"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "agents", "claude", "ship", "--fresh"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "agents", "claude", "--fresh", "ship"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "agents", "launch", "claude", "--fresh"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "teams", "forge", "--fresh"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "teams", "forge", "--fresh=1"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "teams", "forge", "ship", "--fresh"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
        (
            &["rimz", "teams", "launch", "forge", "--fresh", "ship"],
            "use --existing to launch new sessions into an existing worktree that holds work",
        ),
    ] {
        match try_parse_cli_from(argv) {
            Err(err) if err.kind() == ErrorKind::UnknownArgument => {
                let rendered = err.to_string();
                if !rendered.contains(expected) || rendered.contains(EXPECTED_TIP) {
                    failures.push(format!(
                        "{argv:?}: unexpected retired-flag error:\n{rendered}"
                    ));
                }
            }
            other => failures.push(format!("{argv:?}: expected UnknownArgument, got {other:?}")),
        }
    }
    for (kind, target) in [
        (rimz::config::LaunchKind::Agent, "claude"),
        (rimz::config::LaunchKind::Team, "forge"),
    ] {
        for (tail, expected) in [
            (
                vec!["--from-pr=42".to_owned()],
                "rimz worktree new --from-pr <PR>",
            ),
            (
                vec!["--from-pr".to_owned(), "42".to_owned()],
                "rimz worktree new --from-pr <PR>",
            ),
            (vec!["--fresh".to_owned()], "--existing"),
            (vec!["--fresh=1".to_owned()], "--existing"),
        ] {
            match loop_launch::check(kind, Some(target), &tail, &place) {
                Err(err) if err.to_string().contains(expected) => {}
                other => failures.push(format!(
                    "loop_launch retired {kind:?} {tail:?}: got {other:?}"
                )),
            }
        }
    }

    // Real `rimz agents --resume` and `rimz agents resume --fresh` stay untouched.
    for argv in [
        &["rimz", "agents", "claude", "--resume", "sess-1"][..],
        &["rimz", "agents", "claude", "--resume"],
        &["rimz", "agents", "resume", "#docs", "--fresh"],
    ] {
        if let Err(err) = try_parse_cli_from(argv) {
            failures.push(format!("{argv:?} should still parse: {err}"));
        }
    }

    // Commands without passthrough (including `agents explain`, whose `--prompt` is a bool,
    // and `shell`, which has `last = true` but no `--prompt`) keep clap's stock tip.
    for (argv, expect_double_dash_tip) in [
        (&["rimz", "teams", "forge", "--neon"][..], true),
        (&["rimz", "teams", "launch", "forge", "--neon"], true),
        (&["rimz", "message", "@coder", "--neon"], true),
        (&["rimz", "agents", "compact", "@coder", "--neon"], true),
        (&["rimz", "agents", "explain", "claude", "--neon"], true),
        (&["rimz", "agents", "explain", "--prompt", "--neon"], true),
        (&["rimz", "agents", "list", "--neon"], true),
        (&["rimz", "subagents", "list", "--neon"], false),
        (&["rimz", "shell", "--neon"], true),
    ] {
        match try_parse_cli_from(argv) {
            Err(err) if err.kind() == ErrorKind::UnknownArgument => {
                let rendered = err.to_string();
                if rendered.contains(EXPECTED_TIP) {
                    failures.push(format!(
                        "{argv:?}: non-passthrough should not mention --prompt:\n{rendered}"
                    ));
                }
                if expect_double_dash_tip && !rendered.contains("as a value, use '-- --neon'") {
                    failures.push(format!(
                        "{argv:?}: expected stock '-- --neon' tip:\n{rendered}"
                    ));
                }
            }
            other => failures.push(format!("{argv:?}: expected UnknownArgument, got {other:?}")),
        }
    }

    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn forward_spec_matches_closed_cli_table() {
    let parse = |argv: &[&str]| {
        let cli = Cli::try_parse_from(std::iter::once("rimz").chain(argv.iter().copied()))
            .unwrap_or_else(|err| panic!("{argv:?}: {err}"));
        forward_spec(cli.subcommand.as_ref())
    };

    // Commands that must forward.
    for argv in [
        &["agents", "claude"][..],
        &["agents", "claude", "hi", "-p"][..],
        &["agents", "launch", "claude"][..],
        &["agents", "restart", "@coder"][..],
        &["agents", "fork", "@coder"][..],
        &["agents", "molt", "fresh note"][..],
        &["agents", "resume", "@coder"][..],
        &["agents", "explain", "claude"][..],
        &["agents", "validate"][..],
        &["teams", "crew"][..],
        &["teams", "launch", "crew"][..],
        &["teams", "restart", "crew"][..],
        &["teams", "resume", "crew"][..],
        &["subagents", "scout", "check"][..],
        &["subagents", "launch", "scout", "check"][..],
        &["subagents", "fanout"][..],
        &["message", "@coder", "hello"][..],
        &["message", "--filter", "kind=claude", "hello"][..],
        &["workflow", "run", "my-flow"][..],
        &["workflow", "resume", "wf_00000000000000000000000000000001"][..],
        &["workflow", "advance", "wf_00000000000000000000000000000001"][..],
        &["loop", "add", "t", "--cron", "0 * * * *", "--", "true"][..],
        &["loop", "fire", "t"][..],
        &["loop", "run", "t"][..],
        &["loop", "tick"][..],
        &["packs"][..],
        &["packs", "list"][..],
        &["packs", "show", "crew"][..],
        &["packs", "diff", "crew:planner"][..],
    ] {
        assert!(parse(argv).is_some(), "{argv:?} must forward");
    }

    // Hangup immunity on self-closing commands and detached helper tagging.
    assert!(
        parse(&["agents", "restart", "@coder"])
            .unwrap()
            .ignore_hangup
    );
    assert!(parse(&["agents", "molt", "note"]).unwrap().ignore_hangup);
    assert!(parse(&["teams", "restart", "crew"]).unwrap().ignore_hangup);
    assert_eq!(
        parse(&["workflow", "advance", "wf_00000000000000000000000000000001"])
            .unwrap()
            .detached_command,
        Some("workflow advance")
    );
    assert_eq!(
        parse(&["loop", "run", "t"]).unwrap().detached_command,
        Some("loop run")
    );
    assert_eq!(
        parse(&["loop", "tick"]).unwrap().detached_command,
        Some("loop tick")
    );

    // Ignored-stdin warning parity (D4): only commands whose native handler calls
    // `send::warn_ignored_stdin` set `warn_ignored_stdin`, and only when not reading stdin.
    for argv in [
        &["message", "@coder", "hello"][..],
        &["message", "@claude#work:1", "hello"][..],
        &["message", "channel:work", "hello"][..],
        &["agents", "claude", "hi", "-p"][..],
        &["agents", "launch", "claude", "hi", "-p"][..],
        &["agents", "claude", "hi", "--stay", "false"][..],
    ] {
        let spec = parse(argv).unwrap();
        assert!(
            !spec.wants_stdin && spec.warn_ignored_stdin,
            "{argv:?} must warn on ignored stdin: {spec:?}"
        );
    }
    for argv in [
        &["message", "@coder", "--stdin"][..],
        &["message", "claude#work:1", "hello"][..],
        &["message", "-", "hello"][..],
        &["message", "--filter", "kind=claude", "hello"][..],
        &["agents", "claude"][..],
        &["agents", "launch", "claude"][..],
        &["agents", "claude", "-p", "--stdin"][..],
        &["agents", "claude", "-p", "--input-format", "stream-json"][..],
        &["agents", "validate"][..],
        &["subagents", "scout", "check"][..],
    ] {
        let spec = parse(argv).unwrap();
        assert!(
            !spec.warn_ignored_stdin,
            "{argv:?} must not set warn_ignored_stdin: {spec:?}"
        );
    }

    // `workflow run --args -` forwards stdin and refuses a terminal stdin in-view; inline `--args`
    // and omitted `--args` do neither.
    for argv in [
        &["workflow", "run", "my-flow", "--args", "-"][..],
        &["workflow", "run", "my-flow", "--args=-"][..],
    ] {
        let spec = parse(argv).unwrap();
        assert!(
            spec.wants_stdin && spec.refuse_terminal_stdin.is_some(),
            "{argv:?} must forward stdin and refuse a terminal stdin: {spec:?}"
        );
    }
    for argv in [
        &["workflow", "run", "my-flow"][..],
        &["workflow", "run", "my-flow", "--args", r#"{"a":1}"#][..],
        &["workflow", "run", "my-flow", "--args", "-1"][..],
        &["workflow", "run", "my-flow", "--args", r#""-""#][..],
        &["workflow", "run", "my-flow", "--args", " -"][..],
    ] {
        let spec = parse(argv).unwrap();
        assert!(
            !spec.wants_stdin && spec.refuse_terminal_stdin.is_none(),
            "{argv:?} must not forward stdin or refuse terminal stdin: {spec:?}"
        );
    }

    // Commands that must stay in the view.
    for argv in [
        &["agents"][..],
        &["agents", "list"][..],
        &["agents", "show", "@coder"][..],
        &["agents", "stop", "@coder"][..],
        &["agents", "wait", "@coder"][..],
        &["agents", "profiles"][..],
        &["agents", "tune", "@coder"][..],
        &["teams"][..],
        &["teams", "list"][..],
        &["teams", "show", "crew"][..],
        &["teams", "stop", "crew"][..],
        &["teams", "flip", "Build", "done"][..],
        &["teams", "record", "Goal", "ship"][..],
        &["subagents"][..],
        &["subagents", "list"][..],
        &["subagents", "wait", "scout"][..],
        &["subagents", "stop", "--all"][..],
        &["message"][..],
        &["message", "list"][..],
        &["message", "show", "msg_0000000000000001"][..],
        &["message", "cancel", "msg_0000000000000001"][..],
        &["message", "sweep"][..],
        &["workflow", "list"][..],
        &["workflow", "show", "wf_00000000000000000000000000000001"][..],
        &["workflow", "cancel", "wf_00000000000000000000000000000001"][..],
        &["workflow", "validate", "my-flow"][..],
        &["loop", "list"][..],
        &["loop", "show", "t"][..],
        &["loop", "remove", "t"][..],
        &["gc"][..],
        &["reload"][..],
        &["update"][..],
        &["events", "emit", "done"][..],
        &["worktree", "list"][..],
        &["ping"][..],
    ] {
        assert!(parse(argv).is_none(), "{argv:?} must stay in view");
    }
}

#[test]
fn check_forwarded_cli_argv_enforces_closed_table() {
    let as_os = |argv: &[&str]| argv.iter().map(OsString::from).collect::<Vec<_>>();

    assert!(check_forwarded_cli_argv(&as_os(&["rimz", "agents", "explain", "claude"])).is_ok());
    assert!(check_forwarded_cli_argv(&as_os(&["rimz", "agents", "restart", "@coder"])).unwrap());

    for (argv, expected) in [
        (&["rimz", "config", "set", "foo", "bar"][..], "config set"),
        (
            &["rimz", "worktree", "remove", "lane"][..],
            "worktree remove",
        ),
        (&["rimz", "ping"][..], "ping"),
        (&["rimz"][..], "rimz"),
    ] {
        let err = check_forwarded_cli_argv(&as_os(argv)).unwrap_err();
        assert!(
            err.contains(expected) && err.contains("not forwarded"),
            "{argv:?}: {err}"
        );
    }
    let injected = check_forwarded_cli_argv(&as_os(&[
        "rimz",
        "--host-relay-fd",
        "3",
        "agents",
        "explain",
        "claude",
    ]))
    .unwrap_err();
    assert!(injected.contains("--host-relay-fd"), "{injected}");
}

#[test]
fn retired_agent_flag_refuses_on_every_launch_command_family() {
    let cases: &[(&str, &[&str])] = &[
        (
            "agents shorthand value",
            &["rimz", "agents", "claude", "--agent", "codex"],
        ),
        (
            "agents shorthand bare",
            &["rimz", "agents", "claude", "--agent"],
        ),
        (
            "agents launch",
            &["rimz", "agents", "launch", "claude", "--agent", "codex"],
        ),
        (
            "agents explain",
            &["rimz", "agents", "explain", "claude", "--agent", "codex"],
        ),
        (
            "agents molt value",
            &["rimz", "agents", "molt", "note", "--agent", "codex"],
        ),
        (
            "agents molt bare",
            &["rimz", "agents", "molt", "note", "--agent"],
        ),
        (
            "agents resume",
            &["rimz", "agents", "resume", "@coder", "--agent", "codex"],
        ),
        (
            "subagents shorthand",
            &["rimz", "subagents", "coder", "task", "--agent", "codex"],
        ),
        (
            "subagents launch",
            &[
                "rimz",
                "subagents",
                "launch",
                "coder",
                "task",
                "--agent",
                "codex",
            ],
        ),
        (
            "teams resume",
            &["rimz", "teams", "resume", "forge", "--agent", "codex"],
        ),
    ];
    let mut bad = Vec::new();
    for (label, argv) in cases {
        match try_parse_cli_from(*argv) {
            Ok(_) => bad.push(format!("{label}: accepted")),
            Err(err) => {
                let text = err.to_string();
                let ok = err.kind() == clap::error::ErrorKind::ValueValidation
                    && text.contains("`--harness` with `--model`")
                    && text.contains("a fresh harness needs a model");
                if !ok {
                    bad.push(format!("{label}: kind={:?} text={text:?}", err.kind()));
                }
            }
        }
    }
    assert_eq!(bad, Vec::<String>::new());

    // Unchanged commands keep their own `--agent` / `--agents` flags.
    assert!(
        try_parse_cli_from([
            "rimz",
            "loop",
            "add",
            "nightly",
            "--agent",
            "claude",
            "--cron",
            "0 * * * *",
            "--",
            "go",
        ])
        .is_ok()
    );
    assert!(try_parse_cli_from(["rimz", "stats", "--agents"]).is_ok());

    // `rimz trust grant` renamed `--agents` to `--harness`; the new flag keeps
    // bare, comma-delimited, repeated, and `--empty-dir` forms, while every
    // `--agents` form refuses at parse time without the launch `--model` clause.
    for argv in [
        &["rimz", "trust", "grant", "--harness"][..],
        &["rimz", "trust", "grant", "--harness", "claude"][..],
        &["rimz", "trust", "grant", "--harness", "claude,codex"][..],
        &[
            "rimz",
            "trust",
            "grant",
            "--harness",
            "claude",
            "--harness",
            "codex",
        ][..],
        &[
            "rimz",
            "trust",
            "grant",
            "--empty-dir",
            "--harness",
            "claude",
        ][..],
    ] {
        assert!(
            try_parse_cli_from(argv).is_ok(),
            "expected trust grant --harness to parse: {argv:?}"
        );
    }
    let mut bad_trust = Vec::new();
    for (label, argv) in [
        (
            "trust grant bare",
            &["rimz", "trust", "grant", "--agents"][..],
        ),
        (
            "trust grant value",
            &["rimz", "trust", "grant", "--agents", "claude"][..],
        ),
        (
            "trust grant comma list",
            &["rimz", "trust", "grant", "--agents", "claude,codex"][..],
        ),
        (
            "trust grant multiple values",
            &["rimz", "trust", "grant", "--agents", "claude", "codex"][..],
        ),
        (
            "trust grant repeated",
            &[
                "rimz", "trust", "grant", "--agents", "claude", "--agents", "codex",
            ][..],
        ),
        (
            "trust grant empty-dir bare",
            &["rimz", "trust", "grant", "--empty-dir", "--agents"][..],
        ),
        (
            "trust grant empty-dir value",
            &[
                "rimz",
                "trust",
                "grant",
                "--empty-dir",
                "--agents",
                "claude",
            ][..],
        ),
    ] {
        match try_parse_cli_from(argv) {
            Ok(_) => bad_trust.push(format!("{label}: accepted")),
            Err(err) => {
                let text = err.to_string();
                let ok = err.kind() == clap::error::ErrorKind::ValueValidation
                    && text.contains("`--agents` was replaced by `--harness`")
                    && !text.contains("--model");
                if !ok {
                    bad_trust.push(format!("{label}: kind={:?} text={text:?}", err.kind()));
                }
            }
        }
    }
    assert_eq!(bad_trust, Vec::<String>::new());
}

#[test]
fn trust_grant_parses_harness_with_item_selector_and_delimiters() {
    let parse = |argv: &[&str]| -> (Option<String>, Option<Vec<String>>) {
        let cli = try_parse_cli_from(argv)
            .unwrap_or_else(|err| panic!("failed to parse {argv:?}: {err}"));
        let Some(Subcmd::Trust(args)) = cli.subcommand else {
            panic!("expected trust command for {argv:?}");
        };
        let Some((selector, agents)) = args.grant_selector_and_harness() else {
            panic!("expected trust grant subcommand for {argv:?}");
        };
        (
            selector.map(str::to_owned),
            agents.map(|list| list.to_vec()),
        )
    };

    assert_eq!(
        parse(&[
            "rimz",
            "trust",
            "grant",
            "--harness",
            "codex",
            "task:nightly"
        ]),
        (
            Some("task:nightly".to_owned()),
            Some(vec!["codex".to_owned()])
        )
    );
    assert_eq!(
        parse(&[
            "rimz",
            "trust",
            "grant",
            "--harness",
            "codex,claude",
            "task:nightly",
        ]),
        (
            Some("task:nightly".to_owned()),
            Some(vec!["codex".to_owned(), "claude".to_owned()])
        )
    );
    assert_eq!(
        parse(&[
            "rimz",
            "trust",
            "grant",
            "--harness",
            "codex",
            "--harness",
            "claude",
            "task:nightly",
        ]),
        (
            Some("task:nightly".to_owned()),
            Some(vec!["codex".to_owned(), "claude".to_owned()])
        )
    );
    assert_eq!(
        parse(&["rimz", "trust", "grant", "task:nightly", "--harness"]),
        (Some("task:nightly".to_owned()), Some(Vec::new()))
    );
    assert_eq!(
        parse(&["rimz", "trust", "grant", "--harness"]),
        (None, Some(Vec::new()))
    );
}

#[test]
fn check_forwarded_cli_argv_surfaces_retired_agent_and_unknown_harness_only() {
    let as_os = |argv: &[&str]| argv.iter().map(OsString::from).collect::<Vec<_>>();

    let mut bad = Vec::new();
    for (label, argv, needles) in [
        (
            "retired --agent value",
            &["rimz", "agents", "claude", "--agent", "codex"][..],
            &["--harness", "--model"][..],
        ),
        (
            "retired --agent bare",
            &["rimz", "agents", "claude", "--agent"][..],
            &["--harness", "--model"][..],
        ),
        (
            "retired --agent on molt",
            &["rimz", "agents", "molt", "note", "--agent=codex"][..],
            &["--harness", "--model"][..],
        ),
        (
            "unknown --harness",
            &["rimz", "agents", "claude", "--harness", "nosuch"][..],
            &["nosuch", "claude", "codex"][..],
        ),
    ] {
        match check_forwarded_cli_argv(&as_os(argv)) {
            Ok(v) => bad.push(format!("{label}: accepted ({v})")),
            Err(err) => {
                if err.contains("not forwarded") || needles.iter().any(|n| !err.contains(n)) {
                    bad.push(format!("{label}: got {err:?}, wanted {needles:?}"));
                }
            }
        }
    }
    for (label, argv) in [
        (
            "off-table bad value",
            &["rimz", "pane", "capture", "@x", "--lines", "0"][..],
        ),
        (
            "unknown flag on launch",
            &["rimz", "agents", "claude", "--bogus-flag"][..],
        ),
    ] {
        match check_forwarded_cli_argv(&as_os(argv)) {
            Ok(v) => bad.push(format!("{label}: accepted ({v})")),
            Err(err) if !err.contains("not forwarded") => {
                bad.push(format!("{label}: expected 'not forwarded', got {err:?}"));
            }
            Err(_) => {}
        }
    }
    assert_eq!(bad, Vec::<String>::new());
}

#[test]
fn resolve_agent_one_resolves_leader_for_cli_verbs() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = rimz::WorkspaceId::from_project_root(dir.path());
    let store = rimz::Store::open(
        rimz::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        rimz::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let now = jiff::Timestamp::from_second(1_000).unwrap();
    let mut claude = rimz::testkit::agent_state("claude", "sess-claude", now);
    claude.team = Some("peer".to_owned());
    claude.launch_ordinal = Some(0);
    rimz::testkit::set_lane(&mut claude, "pair");
    let mut codex = rimz::testkit::agent_state("codex", "sess-codex", now);
    codex.team = Some("peer".to_owned());
    codex.launch_ordinal = Some(1);
    rimz::testkit::set_lane(&mut codex, "pair");
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        workspace_id,
        vec![claude, codex],
        now,
    );
    let channel = rimz::address::AddressContext {
        channel: Some("pair".parse().unwrap()),
        origin: rimz::address::ChannelOrigin::Stamped,
    };
    let resolved = resolve_agent_one(&store, &snapshot, "@leader", None, &channel)
        .expect("resolve_agent_one must resolve @leader");
    assert_eq!(resolved.agent_id.as_str(), "sess-claude");
}

#[test]
fn auto_approve_flag_parses_across_cli_commands_and_conflicts_with_ask_and_yolo() {
    for argv in [
        &["rimz", "agents", "claude", "--auto-approve"][..],
        &["rimz", "agents", "launch", "claude", "--auto-approve"],
        &["rimz", "agents", "explain", "claude", "--auto-approve"],
        &["rimz", "agents", "resume", "@claude", "--auto-approve"],
        &["rimz", "subagents", "claude", "work", "--auto-approve"],
        &[
            "rimz",
            "subagents",
            "launch",
            "claude",
            "work",
            "--auto-approve",
        ],
        &["rimz", "teams", "resume", "forge", "--auto-approve"],
    ] {
        assert!(
            try_parse_cli_from(argv).is_ok(),
            "{argv:?} must parse --auto-approve"
        );
    }

    for conflicting in [
        &["rimz", "agents", "claude", "--auto-approve", "--ask"][..],
        &["rimz", "agents", "claude", "--auto-approve", "--yolo"],
        &[
            "rimz",
            "agents",
            "resume",
            "@claude",
            "--auto-approve",
            "--ask",
        ],
        &[
            "rimz",
            "agents",
            "resume",
            "@claude",
            "--auto-approve",
            "--yolo",
        ],
        &[
            "rimz",
            "subagents",
            "claude",
            "work",
            "--auto-approve",
            "--yolo",
        ],
        &[
            "rimz",
            "teams",
            "resume",
            "forge",
            "--auto-approve",
            "--ask",
        ],
        &[
            "rimz",
            "teams",
            "resume",
            "forge",
            "--auto-approve",
            "--yolo",
        ],
    ] {
        let err = try_parse_cli_from(conflicting).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{conflicting:?}: {err}"
        );
    }
}
