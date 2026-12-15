use super::*;
use clap::FromArgMatches;

fn parse(argv: &[&str]) -> Result<AddArgs, clap::Error> {
    let matches = AddArgs::augment_args(clap::Command::new("add"))
        .try_get_matches_from(["add"].into_iter().chain(argv.iter().copied()))?;
    AddArgs::from_arg_matches(&matches)
}

fn args(argv: &[&str]) -> AddArgs {
    parse(argv).unwrap()
}

#[test]
fn repeat_with_cron_refuses_and_repeat_needs_a_condition() {
    assert_eq!(
        validate_add_args(&args(&["--repeat", "--cron", "0 * * * *", "--", "true"]))
            .unwrap_err()
            .to_string(),
        "--repeat cannot be used with --cron; it repeats already"
    );
    assert_eq!(
        validate_add_args(&args(&["--repeat", "--at", "5m", "--", "true"]))
            .unwrap_err()
            .to_string(),
        "--repeat requires --when"
    );
    let argv = ["--repeat", "--when", "pr=open", "--", "true"];
    assert!(validate_add_args(&args(&argv)).is_ok(), "{argv:?}");
}

#[test]
fn at_and_cron_conflict_in_either_order() {
    for argv in [
        ["--at", "09:00", "--cron", "0 * * * *"],
        ["--cron", "0 * * * *", "--at", "09:00"],
    ] {
        let error = parse(&[&argv[..], &["--", "true"]].concat()).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{argv:?}: {error}"
        );
    }
}

#[test]
fn removed_flags_and_wait_are_unknown_to_loop_add() {
    for flag in [
        "--wait",
        "--prompt",
        "--stay",
        "--takeover",
        "--subscribe",
        "--check",
        "--judge",
        "--verify",
        "--on",
        "--throttle",
        "--capacity-wait",
        "--budget",
        "--once",
    ] {
        let error = parse(&[flag, "x", "--cron", "0 * * * *", "--", "true"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{flag}: {error}"
        );
    }
}

#[test]
fn the_command_is_required_and_kept_word_for_word() {
    assert_eq!(
        validate_add_args(&args(&["--cron", "0 * * * *"]))
            .unwrap_err()
            .to_string(),
        "a shell task needs its command after `--`: `rimz loop add <name> ... -- <command>`"
    );
    let words = ["sh", "-c", "echo 'a b' \"$HOME\" *.rs", "--cron"];
    let argv = [&["nightly", "--cron", "0 * * * *", "--"][..], &words].concat();
    let parsed = args(&argv);
    assert_eq!(parsed.name.as_deref(), Some("nightly"));
    assert_eq!(parsed.args, words);
}

#[test]
fn an_added_row_stores_the_trigger_command_timeout_and_root_only() {
    let root = tempfile::tempdir().unwrap();
    let workspace = rimz::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let argv = [
        "--when",
        "pr[x]=merged",
        "--timeout",
        "45m",
        "--",
        "rimz",
        "teams",
        "launch",
        "forge",
        "-w",
        "y",
        "p",
    ];
    let entry = build_task_entry(&args(&argv), Some("loop-test"), &workspace).unwrap();
    assert_eq!(
        entry,
        TaskEntry {
            root: workspace.project_root.clone(),
            when: Some(vec!["pr[x]=merged".into()]),
            kind: Some(rimz::config::LaunchKind::Shell),
            args: argv[5..].iter().map(|word| (*word).to_owned()).collect(),
            timeout: Some("45m".into()),
            ..TaskEntry::default()
        }
    );
    assert_eq!(
        task_timeout(Some("0s")).unwrap_err().to_string(),
        "--timeout must be greater than zero"
    );
}

#[test]
fn once_per_checkout_is_stored_on_a_repeating_row_and_refused_on_a_one_shot() {
    let root = tempfile::tempdir().unwrap();
    let workspace = rimz::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let entry = |trigger: &[&str]| {
        let argv = [trigger, &["--once-per-checkout", "--", "true"]].concat();
        build_task_entry(&args(&argv), Some("task"), &workspace)
    };
    for trigger in [
        &["--cron", "0 * * * *"][..],
        &["--when", "pr=open", "--repeat"],
        &["--project", "--cron", "0 * * * *"],
    ] {
        assert_eq!(
            entry(trigger).unwrap().once_per_checkout,
            Some(true),
            "{trigger:?}"
        );
    }
    for trigger in [
        &["--at", "5m"][..],
        &["--at", "2099-01-01 09:00"],
        &["--when", "pr=open"],
    ] {
        assert_eq!(
            entry(trigger).unwrap_err().to_string(),
            "--once-per-checkout cannot be used on a one-shot: its first fire removes the task, \
             so launch memory never acts; make it repeat with --cron, or --repeat beside --when",
            "{trigger:?}"
        );
    }
    let plain = build_task_entry(
        &args(&["--cron", "0 * * * *", "--", "true"]),
        Some("task"),
        &workspace,
    );
    assert_eq!(plain.unwrap().once_per_checkout, None);
}

#[test]
fn project_rows_must_repeat() {
    let expected = "--project tasks must repeat: a repository cannot delete its own one-shot row; \
                    set --cron, or --repeat beside --when";
    for one_shot in [
        &["--project", "--at", "5m", "--", "true"][..],
        &["--project", "--when", "pr=open", "--", "true"],
        &[
            "--project",
            "--when",
            "pr=open",
            "--for",
            "5m",
            "--",
            "true",
        ],
    ] {
        assert_eq!(
            validate_add_args(&args(one_shot)).unwrap_err().to_string(),
            expected,
            "{one_shot:?}"
        );
    }
    for repeating in [
        &["--project", "--cron", "0 * * * *", "--", "true"][..],
        &[
            "--project",
            "--cron",
            "0 * * * *",
            "--each-worktree",
            "--",
            "true",
        ],
        &["--project", "--when", "pr=open", "--repeat", "--", "true"],
        &[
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
        &[
            "--project",
            "--when",
            "window.5h.left>=40",
            "--repeat",
            "--provider",
            "claude",
            "--account",
            "work",
            "--",
            "true",
        ],
    ] {
        assert!(validate_add_args(&args(repeating)).is_ok(), "{repeating:?}");
    }
}

#[test]
fn receipts_name_where_each_fire_runs() {
    for (toml, expected) in [
        (
            "args=['cargo', 'test']\ntimeout='10m'\ncron='0 * * * *'\nroot='/repo'",
            "action: runs `cargo test` in /repo · timeout 10m",
        ),
        (
            "args=['true']\ntimeout='1h'\ncron='0 * * * *'\neach-worktree=true",
            "action: runs `true` in each RimZ-owned worktree where the trigger holds · timeout 1h",
        ),
    ] {
        let entry: TaskEntry = toml::from_str(toml).unwrap();
        let shape = schedule::TaskShape::compile("task", &entry);
        let mut out = Vec::new();
        write_add_feedback(
            &mut out,
            &entry,
            shape.action().unwrap(),
            &[],
            shape.trigger().as_ref().unwrap(),
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.lines().any(|line| line == expected), "{text}");
    }
}

#[test]
fn each_worktree_with_when_needs_repeat() {
    assert_eq!(
        validate_add_args(&args(&[
            "--each-worktree",
            "--when",
            "pr=merged",
            "--",
            "true"
        ]))
        .unwrap_err()
        .to_string(),
        "--each-worktree with --when needs --repeat; a one-shot would remove the task after its \
         first checkout"
    );
    for trigger in [
        &["--when", "pr=merged", "--repeat"][..],
        &["--cron", "0 * * * *"],
    ] {
        let argv = [&["--each-worktree"][..], trigger, &["--", "true"]].concat();
        assert!(validate_add_args(&args(&argv)).is_ok(), "{argv:?}");
    }
}

/// `-w` takes the name a launch's own `-w` takes, refuses `--each-worktree` for every kind,
/// and is stored as the row's `worktree`.
#[test]
fn the_loops_worktree_is_validated_like_a_launchs_and_stored_on_the_row() {
    assert_eq!(
        validate_add_args(&args(&["-w", "a b", "--cron", "0 * * * *", "--", "true"]))
            .unwrap_err()
            .to_string(),
        "invalid worktree name `a b`; use letters, numbers, `_`, `-`, with `/` separating \
         branch-style segments; omit the channel's leading `#` (use `feat-a` for `#feat-a`)"
    );
    for kind in [&[][..], &["--agent", "worker"][..]] {
        let argv = [
            &["-w", "deps", "--each-worktree", "--cron", "0 * * * *"][..],
            kind,
            &["--", "true"],
        ]
        .concat();
        assert_eq!(
            validate_add_args(&args(&argv)).unwrap_err().to_string(),
            "-w places every fire, and --each-worktree places each fire; remove one",
            "{argv:?}"
        );
    }
    let root = tempfile::tempdir().unwrap();
    let workspace = rimz::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let entry = build_task_entry(
        &args(&["--worktree", "feat/x", "--cron", "0 * * * *", "--", "true"]),
        Some("t"),
        &workspace,
    )
    .unwrap();
    assert_eq!(entry.worktree.as_deref(), Some("feat/x"));
}

fn launch(worktree: Option<&str>, prompt: bool, print: Option<Option<u64>>) -> LoopLaunch {
    LoopLaunch {
        worktree: worktree.map(str::to_owned),
        prompt,
        print: print.is_some(),
        timeout: print.flatten().map(std::time::Duration::from_secs),
        ..LoopLaunch::default()
    }
}

/// The receipt reads the launch back: the worktree its arguments name, whether a prompt was
/// found, and a time limit where the tail gives `--timeout` (`none` for a `-p` run without
/// one); a workflow names only its worktree, a shell nothing.
#[test]
fn the_launch_line_reads_the_parsed_launch_back() {
    use rimz::config::LaunchKind::{Agent, Shell, Team, Workflow};
    for (kind, parsed, expected) in [
        (
            Agent,
            launch(Some("one-word"), false, None),
            Some("launch: worktree `one-word` · no prompt"),
        ),
        (
            Agent,
            launch(None, true, Some(Some(1_800))),
            Some("launch: prompt found · time limit 30m"),
        ),
        (
            Agent,
            launch(Some(""), true, Some(None)),
            Some("launch: a new worktree each fire · prompt found · time limit none"),
        ),
        (
            Agent,
            LoopLaunch {
                timeout: Some(std::time::Duration::from_secs(3_600)),
                ..launch(None, true, None)
            },
            Some("launch: prompt found · time limit 1h"),
        ),
        (
            Team,
            launch(Some("deps"), true, None),
            Some("launch: worktree `deps` · prompt found"),
        ),
        (
            Team,
            LoopLaunch {
                timeout: Some(std::time::Duration::from_secs(7_200)),
                ..launch(Some("deps"), true, None)
            },
            Some("launch: worktree `deps` · prompt found · time limit 2h"),
        ),
        (
            Workflow,
            launch(Some("deps"), false, None),
            Some("launch: worktree `deps`"),
        ),
        (Workflow, launch(None, false, None), None),
        (Shell, launch(Some("deps"), false, None), None),
    ] {
        assert_eq!(
            launch_line(kind, &parsed).as_deref(),
            expected,
            "{parsed:?}"
        );
    }
}

/// The idle note is owed by a repeating agent or team task that is not a `-p` or `--stay false`
/// run and chose no overlap policy; only an agent task's names `--overlap allow`, which a team task
/// refuses.
#[test]
fn the_idle_note_is_owed_only_where_an_idle_agent_holds_later_fires() {
    for (argv, parsed, owed) in [
        (
            &["--agent", "w", "--cron", "0 * * * *"][..],
            launch(None, true, None),
            Some(AGENT_IDLE_NOTE),
        ),
        (
            &["--team", "t", "--cron", "0 * * * *"],
            launch(None, true, None),
            Some(TEAM_IDLE_NOTE),
        ),
        (
            &["--agent", "w", "--when", "pr=open", "--repeat"],
            launch(None, true, None),
            Some(AGENT_IDLE_NOTE),
        ),
        (
            &["--agent", "w", "--cron", "0 * * * *"],
            launch(None, true, Some(None)),
            None,
        ),
        (
            &["--agent", "w", "--cron", "0 * * * *"],
            LoopLaunch {
                stay: rimz::harness::block::Stay::TurnEnd,
                ..launch(None, true, None)
            },
            None,
        ),
        (
            &["--agent", "w", "--cron", "0 * * * *", "--overlap", "skip"],
            launch(None, true, None),
            None,
        ),
        (
            &["--agent", "w", "--cron", "0 * * * *", "--overlap", "allow"],
            launch(None, true, None),
            None,
        ),
        (
            &["--agent", "w", "--cron", "0 * * * *", "--once-per-checkout"],
            launch(None, true, None),
            None,
        ),
        (
            &["--team", "t", "--cron", "0 * * * *", "--once-per-checkout"],
            launch(None, true, None),
            None,
        ),
        (
            &["--agent", "w", "--at", "5m"],
            launch(None, true, None),
            None,
        ),
        (
            &["--workflow", "w", "--cron", "0 * * * *"],
            launch(None, false, None),
            None,
        ),
        (
            &["--cron", "0 * * * *", "--", "true"],
            launch(None, false, None),
            None,
        ),
    ] {
        assert_eq!(idle_note(&args(argv), &parsed), owed, "{argv:?}");
    }
    assert_eq!(
        AGENT_IDLE_NOTE,
        "note: an agent left idle holds later fires; add `-p` or `--stay false` for a run that ends \
         itself, `--overlap replace` to stop the old agent at each fire, or `--overlap allow` to \
         launch beside it"
    );
    assert_eq!(
        TEAM_IDLE_NOTE,
        "note: an agent left idle holds later fires; add `-p` or `--stay false` for a run that ends \
         itself, or `--overlap replace` to stop the old agent at each fire"
    );
}

/// An agent task's window terms read the kind its launch runs on and the tail's `--account`
/// when the loop names neither; a loop flag always wins, several kinds refuse, and a task
/// whose provider stays unresolved refuses `--account` as before.
#[test]
fn window_terms_default_to_the_launchs_kind_and_account() {
    use rimz::config::LaunchKind::{Agent, Shell, Team};
    let parsed = |kinds: &[&str], account: Option<&str>| LoopLaunch {
        kinds: kinds.iter().map(|kind| (*kind).to_owned()).collect(),
        account: account.map(|name| name.parse().unwrap()),
        ..LoopLaunch::default()
    };
    let name = |raw: &str| Some(raw.parse::<rimz::ids::LoginName>().unwrap());
    let window = ["--when", "window.5h.left>=40"];
    let source = |argv: &[&str], kind, launch: &LoopLaunch| {
        window_source(&args(&[argv, &["--", "go"]].concat()), kind, launch)
    };
    assert_eq!(
        source(&window, Agent, &parsed(&["claude"], Some("work"))).unwrap(),
        WindowSource {
            provider: Some("claude".into()),
            account: name("work"),
            provider_from_launch: true,
            account_from_launch: true,
        }
    );
    assert_eq!(
        source(
            &["--when", "window.7d.left>=80"],
            Agent,
            &parsed(&["claude"], None)
        )
        .unwrap(),
        WindowSource {
            provider: Some("claude".into()),
            provider_from_launch: true,
            ..WindowSource::default()
        }
    );
    assert_eq!(
        source(
            &[&window[..], &["--account", "other"]].concat(),
            Agent,
            &parsed(&["claude"], Some("work"))
        )
        .unwrap(),
        WindowSource {
            provider: Some("claude".into()),
            account: name("other"),
            provider_from_launch: true,
            account_from_launch: false,
        }
    );
    assert_eq!(
        source(
            &[&window[..], &["--provider", "codex"]].concat(),
            Agent,
            &parsed(&["claude"], Some("work"))
        )
        .unwrap(),
        WindowSource {
            provider: Some("codex".into()),
            ..WindowSource::default()
        }
    );
    assert_eq!(
        source(
            &[&window[..], &["--provider", "claude"]].concat(),
            Agent,
            &parsed(&["claude"], Some("work"))
        )
        .unwrap(),
        WindowSource {
            provider: Some("claude".into()),
            account: name("work"),
            provider_from_launch: false,
            account_from_launch: true,
        }
    );
    assert_eq!(
        source(
            &["--cron", "0 * * * *"],
            Agent,
            &parsed(&["claude"], Some("work"))
        )
        .unwrap(),
        WindowSource::default()
    );
    assert_eq!(
        source(&window, Team, &parsed(&[], None)).unwrap(),
        WindowSource::default()
    );
    assert_eq!(
        source(&window, Agent, &parsed(&["claude", "codex"], None))
            .unwrap_err()
            .to_string(),
        "the launch runs claude and codex; name the provider whose windows to read with \
         --provider <kind>"
    );
    for kind in [Shell, Agent] {
        assert_eq!(
            source(
                &["--cron", "0 * * * *", "--account", "work"],
                kind,
                &parsed(&["claude"], None)
            )
            .unwrap_err()
            .to_string(),
            "--account requires --provider; it picks the account whose windows a condition reads"
        );
    }
}

/// The receipt says where a defaulted window reading comes from, and nothing when the loop
/// named both.
#[test]
fn the_window_line_names_what_came_from_the_launch() {
    let line = |provider_from_launch, account: Option<&str>, account_from_launch| {
        window_source_line(&WindowSource {
            provider: Some("claude".into()),
            account: account.map(|name| name.parse().unwrap()),
            provider_from_launch,
            account_from_launch,
        })
    };
    assert_eq!(
        line(true, Some("work"), true).as_deref(),
        Some("windows: claude (from the launch), account `work` (from the launch)")
    );
    assert_eq!(
        line(true, None, false).as_deref(),
        Some("windows: claude (from the launch), the room's account")
    );
    assert_eq!(
        line(false, Some("work"), true).as_deref(),
        Some("windows: claude, account `work` (from the launch)")
    );
    assert_eq!(line(false, Some("work"), false), None);
}

/// A row placed in a worktree names it as the place each fire runs, and the linked-worktree
/// note, printed only for a task its own placement does not move, names `-w`.
#[test]
fn a_placed_row_names_its_worktree_and_the_linked_note_names_w() {
    let entry: TaskEntry = toml::from_str(
        "args=['true']\ntimeout='1h'\ncron='0 * * * *'\nroot='/repo'\nworktree='deps'",
    )
    .unwrap();
    assert_eq!(
        fire_place(&entry),
        "worktree `deps` (created at the first fire if missing)"
    );
    let workspace = rimz::ResolvedWorkspace {
        worktree_root: PathBuf::from("/repo-linked"),
        ..rimz::WorkspaceResolver::resolve(tempfile::tempdir().unwrap().path(), None).unwrap()
    };
    let note = |placed| {
        let mut out = Vec::new();
        write_linked_add_note(&mut out, &workspace, placed).unwrap();
        String::from_utf8(out).unwrap()
    };
    assert_eq!(
        note(false),
        format!(
            "note: runs at the project root {}, not /repo-linked; add -w <name> to run each \
             fire in a RimZ-owned worktree\n",
            workspace.project_root.display()
        )
    );
    assert_eq!(note(true), "");
}

#[test]
fn forwarded_default_root_resolves_caller_workspace_and_explicit_relative_maps_against_view_cwd() {
    let caller_dir = tempfile::tempdir().unwrap();
    let outside_dir = tempfile::tempdir().unwrap();
    let sub_dir = outside_dir.path().join("sub");
    std::fs::create_dir_all(&sub_dir).unwrap();

    std::env::set_current_dir(caller_dir.path()).unwrap();
    rimz::sandbox::install_forwarded_session(rimz::sandbox::ForwardedSession::without_verify(
        rimz::sandbox::CallerView {
            temp_unit_dir: Some(outside_dir.path().to_path_buf()),
            host_bound_paths: Vec::new(),
        },
        Some(PathBuf::from("/tmp")),
    ));

    let caller_root = caller_dir.path().canonicalize().unwrap();
    let sub_root = sub_dir.canonicalize().unwrap();

    let default_ws = resolve_add_workspace(&args(&["--cron", "0 * * * *", "--", "true"]))
        .expect("default --root . must resolve through resolve_caller_workspace");
    assert_eq!(
        default_ws.project_root, caller_root,
        "default --root . must resolve to the caller workspace, not view_cwd"
    );

    let project_ws =
        resolve_add_workspace(&args(&["--project", "--cron", "0 * * * *", "--", "true"]))
            .expect("--project with default --root . must match resolve_caller_workspace");
    assert_eq!(project_ws.project_root, caller_root);

    let explicit_ws = resolve_add_workspace(&args(&[
        "--root",
        "sub",
        "--cron",
        "0 * * * *",
        "--",
        "true",
    ]))
    .expect("explicit relative --root sub must resolve against view_cwd");
    assert_eq!(
        explicit_ws.project_root, sub_root,
        "explicit relative --root sub must map against the caller's view_cwd"
    );
}

#[test]
fn project_task_accepts_auto_approve_and_writes_config() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    for argv in [
        &[
            "aa-flag",
            "--project",
            "--cron",
            "0 * * * *",
            "--agent",
            "claude",
            "--",
            "--auto-approve",
        ][..],
        &[
            "aa-cell",
            "--project",
            "--cron",
            "0 * * * *",
            "--agent",
            "claude-auto-approve",
        ][..],
        &[
            "aa-shell",
            "--project",
            "--cron",
            "0 * * * *",
            "--",
            "rimz",
            "subagents",
            "launch",
            "claude",
            "--auto-approve",
        ][..],
    ] {
        add(args(argv)).unwrap_or_else(|err| panic!("expected add to succeed for {argv:?}: {err}"));
    }
    let written = std::fs::read_to_string(dir.path().join(".rimz/config.toml")).unwrap();
    let parsed: toml::Value = toml::from_str(&written).unwrap();
    let tasks = parsed["tasks"].as_table().unwrap();
    assert!(tasks.contains_key("aa-flag"), "{written}");
    assert!(tasks.contains_key("aa-cell"), "{written}");
    assert!(tasks.contains_key("aa-shell"), "{written}");
}

#[test]
fn finish_project_mutation_reports_reach_hold_instead_of_ready_to_fire() {
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let agents_dir = project.path().join(".rimz/agents");
    let wf_dir = project.path().join(".rimz/workflows/ship");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        agents_dir.join("coder.md"),
        "---\ndescription: Coder\nharness: claude\n---\nBody.\n",
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("broken.md", agents_dir.join("broken.md")).unwrap();
    std::fs::write(wf_dir.join("workflow.js"), "export default () => 1;\n").unwrap();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        "[tasks.run-agent]\nkind = \"agent\"\ntarget = \"coder\"\ncron = \"0 * * * *\"\n\n\
         [tasks.run-wf]\nkind = \"workflow\"\ntarget = \"ship\"\ncron = \"0 * * * *\"\n\n\
         [tasks.run-broken]\nkind = \"agent\"\ntarget = \"broken\"\ncron = \"0 * * * *\"\n\n\
         [tasks.clean]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n",
    )
    .unwrap();
    for task in ["run-agent", "run-wf", "run-broken", "clean"] {
        let id = rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, task);
        rimz::trust::grant_item_with_roots(project.path(), config.path(), &id).unwrap();
    }

    let render = |added: Option<(&Path, &str)>| {
        let mut out = Vec::new();
        finish_project_mutation_with_config_root(
            &mut out,
            &ProjectTrustMutation::Granted,
            added,
            config.path(),
        )
        .unwrap();
        String::from_utf8(out).unwrap()
    };

    let agent_line = render(Some((project.path(), "run-agent")));
    assert!(
        !agent_line.contains("ready to fire")
            && agent_line.contains("trust: granted — task enabled, but ")
            && agent_line.contains("task:run-agent reaches held repository item agent:coder (new)")
            && agent_line.contains("rimz trust grant agent:coder"),
        "{agent_line}"
    );

    let wf_line = render(Some((project.path(), "run-wf")));
    assert!(
        !wf_line.contains("ready to fire")
            && wf_line.contains("trust: granted — task enabled, but ")
            && wf_line.contains("task:run-wf reaches held repository item workflow:ship (new)")
            && wf_line.contains("rimz trust grant workflow:ship"),
        "{wf_line}"
    );

    #[cfg(unix)]
    {
        let broken_line = render(Some((project.path(), "run-broken")));
        assert!(
            !broken_line.contains("ready to fire")
                && broken_line.contains("trust: granted — task enabled, but ")
                && broken_line
                    .contains("task:run-broken reaches unreadable repository item agent:broken")
                && broken_line
                    .contains("fix readability, then run `rimz trust grant agent:broken`"),
            "{broken_line}"
        );
    }

    assert_eq!(
        render(Some((project.path(), "clean"))),
        "trust: granted — task enabled and ready to fire\n"
    );
    assert_eq!(render(None), "trust: granted\n");

    rimz::trust::grant_item_with_roots(
        project.path(),
        config.path(),
        &rimz::trust::ItemId::new(rimz::trust::ItemKind::Agent, "coder"),
    )
    .unwrap();
    assert_eq!(
        render(Some((project.path(), "run-agent"))),
        "trust: granted — task enabled and ready to fire\n"
    );
}

#[test]
fn middleware_note_requires_non_resume_seat_launch_and_readable_non_empty_chain() {
    use rimz::config::LaunchKind;

    let mut enabled = MachineConfig::default();
    enabled.middleware.launch = vec!["route".to_owned()];
    assert!(enabled.require_readable_core_for_launch().is_ok());

    let mut unreadable = enabled.clone();
    unreadable
        .notices
        .unreadable_files
        .insert(MachineConfig::config_path(), "parse error".to_owned());
    assert!(unreadable.require_readable_core_for_launch().is_err());

    let empty = MachineConfig::default();

    let seat = LoopLaunch {
        kinds: vec!["claude".to_owned()],
        ..Default::default()
    };
    let resume = LoopLaunch {
        kinds: vec!["claude".to_owned()],
        resumes_session: true,
        ..Default::default()
    };
    let command_only = LoopLaunch::default();

    assert_eq!(
        middleware_note(LaunchKind::Agent, &seat, &enabled),
        Some(MIDDLEWARE_BOOKING_NOTE)
    );
    assert_eq!(
        middleware_note(LaunchKind::Team, &command_only, &enabled),
        Some(MIDDLEWARE_BOOKING_NOTE)
    );
    assert_eq!(middleware_note(LaunchKind::Agent, &resume, &enabled), None);
    assert_eq!(
        middleware_note(LaunchKind::Agent, &command_only, &enabled),
        None
    );
    assert_eq!(middleware_note(LaunchKind::Shell, &seat, &enabled), None);
    assert_eq!(middleware_note(LaunchKind::Workflow, &seat, &enabled), None);
    assert_eq!(middleware_note(LaunchKind::Agent, &seat, &unreadable), None);
    assert_eq!(
        middleware_note(LaunchKind::Team, &command_only, &unreadable),
        None
    );
    assert_eq!(middleware_note(LaunchKind::Agent, &seat, &empty), None);
    assert_eq!(
        middleware_note(LaunchKind::Team, &command_only, &empty),
        None
    );
}
