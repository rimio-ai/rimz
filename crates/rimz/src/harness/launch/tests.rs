use super::*;

#[path = "session_step_tests.rs"]
mod session_step;

#[test]
fn compiler_refuses_a_shared_accounts_own_budget() {
    if std::env::var_os("RIMZ_TEST_COMPILE_SHARED_BUDGET_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch::tests::compiler_refuses_a_shared_accounts_own_budget",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_TEST_COMPILE_SHARED_BUDGET_HOME", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let path = crate::config::MachineConfig::config_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "[accounts.claude.work]\nbudget = '10/month'\n").unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.identity.params.login = Some("work".parse().unwrap());
    let result = compile_agent_process_with_extra_env(
        None,
        root.path(),
        &invocation,
        root.path(),
        &BTreeMap::new(),
        &LaunchReminders::default(),
    );
    assert!(
        result.is_err(),
        "a configured shared-account budget must refuse the launch"
    );
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("accounts.claude.work.budget")
            && error.contains("history = \"standalone\"")
            && error.contains("claude@default")
            && error.contains("[accounts.budget].claude"),
        "{error}"
    );
}

#[test]
fn compiler_refuses_only_the_kind_with_an_unsupported_budget() {
    if std::env::var_os("RIMZ_TEST_COMPILE_BUDGET_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch::tests::compiler_refuses_only_the_kind_with_an_unsupported_budget",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_TEST_COMPILE_BUDGET_HOME", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let path = crate::config::MachineConfig::config_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "[accounts.budget]\ncopilot = \"10/day\"\n").unwrap();
    let root = tempfile::tempdir().unwrap();
    for kind in ["copilot", "codex"] {
        let result = compile_agent_process_with_extra_env(
            None,
            root.path(),
            &request(
                kind,
                ExecAction::Launch {
                    prompt: None,
                    extra_args: Vec::new(),
                },
            ),
            root.path(),
            &BTreeMap::new(),
            &LaunchReminders::default(),
        );
        if kind == "copilot" {
            let Err(error) = result else {
                panic!("unsupported budget must refuse");
            };
            assert!(
                error
                    .to_string()
                    .contains("unsupported `accounts.budget.copilot`")
            );
        } else {
            assert!(result.is_ok(), "{}", result.err().unwrap());
        }
    }
}

#[test]
fn appended_system_file_and_text_share_one_slot() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("rules.txt"), "keep the user's rules").unwrap();
    let channel = SystemTextChannel::TextFlag {
        flags: vec![
            "--append-system-prompt".into(),
            "--append-system-prompt-file".into(),
        ],
    };
    let files = [crate::agents::PresetArgMatcher::Flag(vec![
        "--append-system-prompt-file".into(),
    ])];
    for args in [
        vec!["--append-system-prompt-file", "rules.txt"],
        vec!["--append-system-prompt-file=rules.txt"],
    ] {
        let mut args = args.into_iter().map(str::to_owned).collect();
        merge_appended_system_text(&mut args, &channel, "RimZ reminder", &files, root.path())
            .unwrap();
        assert_eq!(
            args,
            [
                "--append-system-prompt",
                "keep the user's rules\n\nRimZ reminder"
            ],
            "the file and inline form must not conflict at launch"
        );
    }
    let mut args = vec!["--append-system-prompt-file".into(), "missing.txt".into()];
    assert!(
        merge_appended_system_text(&mut args, &channel, "reminder", &files, root.path()).is_err(),
        "an unreadable configured prompt must fail at launch"
    );
}
use crate::harness::launch_reminders::{TempFiles, subagent_reminder, wrap};

#[test]
fn muse_managed_hook_passthrough_covers_host_and_sandbox_launch_environment() {
    let adapter = crate::agents::find_definition("muse");
    assert!(adapter.is_some(), "Muse must be a built-in adapter");
    let adapter = adapter.unwrap();
    let mut invocation = request(
        "muse",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.run_id = Some(crate::ids::RunId::new());
    invocation.identity.name = Some("muse-probe".into());
    invocation.identity.params = crate::agents::LaunchParams {
        channel: Some("probe".into()),
        model: Some("echo".into()),
        ..Default::default()
    };
    let mut inherited = crate::disk::paths::runtime_domain_env();
    inherited.extend(env(&[
        ("RIMZ_WORKSPACE_ID", "ws-probe"),
        ("RIMZ_PROJECT_ROOT", "/project"),
        ("TMUX_PANE", "%1"),
        ("ZELLIJ_PANE_ID", "1"),
    ]));
    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = crate::disk::paths::StatePaths::under(id, root.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    for isolation in [
        crate::config::Isolation::Host,
        crate::config::Isolation::Scoped,
    ] {
        let plan =
            crate::harness::launch_plan::compile(crate::harness::launch_plan::LaunchPlanInputs {
                request: &invocation,
                cwd: root.path(),
                project_root: root.path(),
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective: None,
                machine: &machine,
                accounts: &machine.accounts,
                isolation,
                bwrap: (isolation.is_scoped()).then_some(Path::new("/bin/bwrap")),
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &inherited,
                agent_shell: None,
                recorded_system_prompt_digest: None,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
        let process = plan.process();
        let mut composed = inherited.clone();
        composed.extend(process.env.clone());
        for key in &process.unset {
            composed.remove(key);
        }
        assert_eq!(
            composed[crate::config::Isolation::ENV],
            isolation.to_string()
        );
        assert_eq!(plan.sandbox.is_some(), isolation.is_scoped());
        for key in composed.keys().filter(|key| {
            key.starts_with("RIMZ_")
                || crate::agents::hook_types::HOOK_ENV_NAMES.contains(&key.as_str())
                || key.starts_with("XDG_")
                || key.as_str() == "HOME"
        }) {
            assert!(
                adapter.hook_env_keys().contains(&key.as_str()),
                "managed hooks lose {key}"
            );
        }
    }
}

#[test]
fn copilot_ask_refuses_nonmanual_defaults_without_gating_other_modes() {
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("settings.json");
    let login_env = BTreeMap::from([
        (
            "COPILOT_HOME".to_owned(),
            root.path().to_string_lossy().into_owned(),
        ),
        (
            "RIMZ_COPILOT_SETTINGS".to_owned(),
            settings.to_string_lossy().into_owned(),
        ),
    ]);
    for (mode, args, refused) in [
        ("assisted", vec!["--mode", "interactive"], true),
        ("allow-all", vec!["--mode", "interactive"], true),
        ("manual", vec!["--mode", "interactive"], false),
        ("allow-all", vec![], false),
        ("allow-all", vec!["--allow-all"], false),
        ("allow-all", vec!["--autopilot"], false),
    ] {
        std::fs::write(
            &settings,
            serde_json::json!({"defaultPermissionMode":mode}).to_string(),
        )
        .unwrap();
        let request = ExecRequest::bare_launch(
            AgentKind::new_unchecked("copilot"),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        );
        let result = compile_agent_process_with_extra_env(
            None,
            root.path(),
            &request,
            root.path(),
            &login_env,
            &LaunchReminders::default(),
        );
        if refused {
            match result {
                Err(AgentProcessCompileErr::SettingsConflict { kind, conflict }) => {
                    assert_eq!(kind, "copilot");
                    assert_eq!(conflict.path, settings);
                    assert_eq!(conflict.key, "defaultPermissionMode");
                    assert_eq!(conflict.value, serde_json::json!(mode));
                }
                other => panic!("{mode} {args:?}: expected settings refusal, got {other:?}"),
            }
        } else {
            assert!(result.is_ok(), "{mode} {args:?}: {result:?}");
        }
    }
}

#[test]
fn copilot_disabled_hooks_refuse_a_modeless_launch_only_when_rimz_hooks_are_installed() {
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("settings.json");
    std::fs::write(&settings, r#"{"disableAllHooks":true}"#).unwrap();
    let login_env = BTreeMap::from([
        (
            "COPILOT_HOME".to_owned(),
            root.path().to_string_lossy().into_owned(),
        ),
        (
            "RIMZ_COPILOT_SETTINGS".to_owned(),
            settings.to_string_lossy().into_owned(),
        ),
    ]);
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("copilot"), Vec::new());
    let compile = || {
        compile_agent_process_with_extra_env(
            None,
            root.path(),
            &request,
            root.path(),
            &login_env,
            &LaunchReminders::default(),
        )
    };
    let result = compile();
    assert!(result.is_ok(), "no RimZ hooks to silence: {result:?}");

    let adapter = crate::agents::definition_by_kind("copilot").unwrap();
    adapter
        .install_hooks(&login_env, Default::default())
        .unwrap();
    assert!(adapter.hooks_installed(&login_env));
    let result = compile();
    assert!(
        matches!(result, Err(AgentProcessCompileErr::SettingsConflict { ref conflict, .. }) if conflict.key == "disableAllHooks"),
        "{result:?}"
    );
}

#[test]
fn picker_argv_has_no_session_or_prompt_and_preserves_posture() {
    let action: Result<ExecAction, _> = serde_json::from_value(serde_json::json!({
        "action": "pick", "extra_args": ["--model", "chosen"]
    }));
    assert!(action.is_ok(), "picker action must decode: {action:?}");
    let action = action.unwrap();
    for (kind, expected) in [
        ("claude", vec!["claude", "--resume", "--model", "chosen"]),
        (
            "codex",
            vec![
                "codex",
                "resume",
                "--no-daemon",
                "-c",
                "tui.question_esc_back=false",
                "--model",
                "chosen",
            ],
        ),
        ("copilot", vec!["copilot", "--resume", "--model", "chosen"]),
        ("droid", vec!["droid", "--resume", "--model", "chosen"]),
        ("kimi", vec!["kimi", "--session", "--model", "chosen"]),
        (
            "kiro",
            vec![
                "kiro-cli",
                "chat",
                "--v3",
                "--resume-picker",
                "--model",
                "chosen",
            ],
        ),
        ("qwen", vec!["qwen", "--resume", "--model", "chosen"]),
        ("pi", vec!["pi", "--resume", "--model", "chosen"]),
    ] {
        let adapter = crate::agents::find_definition(kind).unwrap();
        assert_eq!(
            compile_provider_argv(adapter, kind, &action, Path::new("/repo")).unwrap(),
            expected
        );
    }
    let adapter = crate::agents::find_definition("grok").unwrap();
    assert!(compile_provider_argv(adapter, "grok", &action, Path::new("/repo")).is_err());
    let mut request = request("claude", action);
    request.identity.launch_id = Some("launch_picker".into());
    assert!(matches!(
        validate_exec_request(&request),
        Err(ExecWireErr::OrphanLaunchId)
    ));
    request.identity.name = Some("minted-handle".into());
    assert_eq!(round_trip(&request).1, request);
}

/// The temp unit and shared dir a compiled launch names in Environment.
fn temp_files(tmp: &str, caller: bool) -> Option<TempFiles> {
    Some(TempFiles {
        tmp: tmp.into(),
        shared: "/state/shared".into(),
        caller,
    })
}

/// The reminder a bare subagent launch carries: the child policy under Subagents.
fn child_reminder() -> String {
    let mut request =
        ExecRequest::bare_launch(crate::ids::AgentKind::new_unchecked("claude"), Vec::new());
    request.subagent = true;
    let reminder = crate::harness::launch_reminders::render(
        &request,
        &LaunchReminders::default(),
        Path::new("/"),
        None,
    );
    assert!(reminder.contains("You are a subagent:"));
    reminder
}

fn env(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn launch_environment_key_literals_are_stable() {
    assert_eq!(ENV_RUN_ID, "RIMZ_RUN_ID");
    assert_eq!(ENV_AGENT_ID, "RIMZ_AGENT_ID");
    assert_eq!(ENV_AGENT_KIND, "RIMZ_AGENT_KIND");
    assert_eq!(ENV_AGENT_NAME, "RIMZ_AGENT_NAME");
    assert_eq!(ENV_AGENT_PROFILE, "RIMZ_AGENT_PROFILE");
    assert_eq!(ENV_AGENT_ROLE, "RIMZ_AGENT_ROLE");
    assert_eq!(ENV_TEAM, "RIMZ_TEAM");
    assert_eq!(ENV_LAUNCH_GROUP, "RIMZ_LAUNCH_GROUP");
    assert_eq!(ENV_LAUNCH_ORDINAL, "RIMZ_LAUNCH_ORDINAL");
    assert_eq!(ENV_AGENT_MODEL, "RIMZ_AGENT_MODEL");
    assert_eq!(ENV_AGENT_EFFORT, "RIMZ_AGENT_EFFORT");
    assert_eq!(ENV_AGENT_BUDGET, "RIMZ_AGENT_BUDGET");
}

#[test]
fn subagent_reminder_has_structural_wrapper_lines() {
    assert!(subagent_reminder().starts_with("<system_reminder>\n"));
    assert!(subagent_reminder().ends_with("\n</system_reminder>"));
}

#[test]
fn provider_compiler_preserves_action_and_trailing_argument_order() {
    let adapter = crate::agents::find_definition("codex").expect("codex adapter");
    let trailing = vec!["--model".to_owned(), "o3".to_owned()];
    for (action, verb, session) in [
        (
            ExecAction::Launch {
                prompt: Some("inspect".to_owned()),
                extra_args: trailing.clone(),
            },
            "inspect",
            None,
        ),
        (
            ExecAction::Fork {
                session_id: "fork-id".to_owned(),
                extra_args: trailing.clone(),
            },
            "fork",
            Some("fork-id"),
        ),
        (
            ExecAction::Resume {
                session_id: "resume-id".to_owned(),
                extra_args: trailing.clone(),
            },
            "resume",
            Some("resume-id"),
        ),
    ] {
        let argv = compile_provider_argv(adapter, "codex", &action, Path::new("/repo"))
            .expect("provider argv");
        assert!(argv.windows(2).any(|pair| pair == ["--model", "o3"]));
        assert!(argv.iter().any(|arg| arg == verb), "{argv:?}");
        assert!(session.is_none_or(|id| argv.iter().any(|arg| arg == id)));
        assert_eq!(argv.iter().filter(|arg| *arg == "--no-daemon").count(), 1);
        let flag = if session.is_some() { 3 } else { 1 };
        assert_eq!(argv[flag], "--no-daemon");
        assert_eq!(
            &argv[flag + 1..flag + 3],
            &["-c", "tui.question_esc_back=false"]
        );
        assert_eq!(&argv[flag + 3..flag + 5], &["--model", "o3"]);
    }
}

fn request(kind: &str, action: ExecAction) -> ExecRequest {
    ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked(kind),
        action,
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        provider_account: ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity::default(),
    }
}

#[test]
fn provider_compiler_rejects_remote_codex_on_every_action() {
    for args in [vec!["--remote", "host:1"], vec!["--remote=host:1"]] {
        let extra_args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        for action in [
            ExecAction::Launch {
                prompt: None,
                extra_args: extra_args.clone(),
            },
            ExecAction::Resume {
                session_id: "sess-1".to_owned(),
                extra_args: extra_args.clone(),
            },
            ExecAction::Fork {
                session_id: "sess-1".to_owned(),
                extra_args: extra_args.clone(),
            },
        ] {
            let codex = crate::agents::find_definition("codex").unwrap();
            assert!(matches!(
                compile_provider_argv(codex, "codex", &action, Path::new("/repo")),
                Err(AgentProcessCompileErr::RejectedArg {
                    flag: "--remote",
                    ..
                })
            ));
            let claude = crate::agents::find_definition("claude").unwrap();
            assert!(compile_provider_argv(claude, "claude", &action, Path::new("/repo")).is_ok());
        }
    }
}

#[test]
fn exec_argv_size_is_independent_of_request_text() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    let mut input = team_request("claude");
    input.worktree_path = Some(PathBuf::from("/repo/worktree"));
    input.system_prompt_file = Some(crate::config::PromptSource::Text {
        origin: PathBuf::from("system.md"),
        text: "s".repeat(10_000),
    });
    input.action = ExecAction::Launch {
        prompt: None,
        extra_args: (0..100)
            .map(|index| format!("--setting-{index}={}", "value".repeat(100)))
            .collect(),
    };
    let argv = exec_argv(Path::new("/bin/rimz"), &runtime, &input).unwrap();
    assert!(
        argv.iter().all(|arg| !arg.starts_with('{')),
        "the request must not travel through mux argv"
    );
    assert!(argv.join(" ").len() < 512 + "/bin/rimz".len() + "/repo/worktree".len());
    assert!(argv.iter().any(|arg| arg == "--request-file"));
}

#[test]
fn text_prompt_sources_spill_before_encoding_the_exec_wire() {
    use crate::config::PromptSource;
    use crate::harness::team_prompt::{Consensus, TeamPrompt};

    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    let texts = [
        "private base text",
        "private craft text",
        "private pipeline text",
    ];
    let source = |index: usize| PromptSource::Text {
        origin: PathBuf::from(format!("source-{index}.md")),
        text: texts[index].to_owned(),
    };
    let mut input = request(
        "claude",
        ExecAction::Launch {
            prompt: Some("private task text".to_owned()),
            extra_args: Vec::new(),
        },
    );
    input.system_prompt_file = Some(source(0));
    input.append_system_prompt_files = vec![source(1)];
    input.team_prompt = Some(TeamPrompt {
        consensus: Consensus::BuiltIn,
        files: vec![source(2)],
    });
    assert_eq!(
        serde_json::from_str::<ExecRequest>(&serde_json::to_string(&input).unwrap()).unwrap(),
        input
    );
    let plan = plan_exec_argv(Path::new("/bin/rimz"), &runtime, &input).unwrap();
    let payload = &plan.artifacts.last().unwrap().contents;
    assert!(!payload.contains("private"));
    assert_eq!(plan.artifacts.len(), 5);
    assert_eq!(plan.artifacts[0].contents, "private task text");
    for (artifact, text) in plan.artifacts[1..4].iter().zip(texts) {
        assert_eq!(artifact.contents, text);
        assert_eq!(artifact.path, prompt_artifact_path(&runtime, "frag", text));
        assert!(!artifact.path.exists());
    }
    let wire: ExecWire = serde_json::from_str(payload).unwrap();
    let decoded = wire.request;
    let sources = decoded
        .system_prompt_file
        .iter()
        .chain(&decoded.append_system_prompt_files)
        .chain(&decoded.team_prompt.as_ref().unwrap().files);
    for (source, artifact) in sources.zip(&plan.artifacts[1..]) {
        assert_eq!(source, &PromptSource::File(artifact.path.clone()));
    }
    exec_argv(Path::new("/bin/rimz"), &runtime, &input).unwrap();
    for artifact in plan.artifacts {
        assert_eq!(
            std::fs::read_to_string(artifact.path).unwrap(),
            artifact.contents
        );
    }
}

fn team() -> crate::harness::launch_reminders::TeamReminder {
    let role = |role: &str, profile: &str| crate::config::RoleBinding {
        signals: Vec::new(),
        owns: Vec::new(),
        flip_compact: None,
        idle_compact: None,
        smart_compact: None,
        keep_warm: None,
        auto_compact: None,
        role: role.to_owned(),
        profile: profile.to_owned(),
        mode: None,
        model: None,
        effort: None,
        fast: None,
        budget: None,
    };
    crate::harness::launch_reminders::TeamReminder::new(crate::config::Team {
        keep_warm: None,
        roles: vec![role("planner", "claude"), role("coder", "codex")],
        leader: Some("planner".to_owned()),
        layout: None,
        consensus: Vec::new(),
        append_system_prompt_files: Vec::new(),
        stages: Vec::new(),
    })
}

fn team_request(kind: &str) -> ExecRequest {
    let mut invocation = request(
        kind,
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.identity.params = crate::agents::LaunchParams {
        team: Some("forge".to_owned()),
        role: Some("coder".to_owned()),
        channel: Some("feature".to_owned()),
        ..crate::agents::LaunchParams::default()
    };
    invocation
}

fn round_trip(input: &ExecRequest) -> (Vec<String>, ExecRequest) {
    let dir = tempfile::tempdir().expect("runtime root");
    let runtime = runtime(dir.path());
    let plan = plan_exec_argv(Path::new("/bin/rimz"), &runtime, input).expect("plan exec request");
    for artifact in &plan.artifacts {
        assert!(!artifact.path.exists());
    }
    if let ExecAction::Launch {
        prompt: Some(prompt),
        ..
    } = &input.action
    {
        assert_eq!(&plan.artifacts[0].contents, prompt);
    }
    let argv = exec_argv(Path::new("/bin/rimz"), &runtime, input).expect("encode exec request");
    assert_eq!(plan.argv, argv);
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .expect("request path");
    let payload = std::fs::read_to_string(payload).expect("request contents");
    if !matches!(input.action, ExecAction::Launch { .. }) {
        let wire: ExecWire = serde_json::from_str(&payload).expect("wire");
        assert!(wire.prompt_file.is_none());
    }
    let decoded = decode_exec_request(
        input.kind.as_str(),
        input.worktree_path.as_deref(),
        &payload,
    )
    .expect("decode exec request");
    (argv, decoded)
}

fn runtime(root: &Path) -> RuntimePaths {
    RuntimePaths::under(crate::ids::WorkspaceId::from_project_root(root), root)
        .expect("runtime paths")
}

#[test]
fn provider_prompt_size_is_checked_at_the_argv_boundary() {
    let adapter = crate::agents::find_definition("codex").expect("codex");
    for size in [TEXT_PROMPT_LIMIT, TEXT_PROMPT_LIMIT + 1] {
        let result = compile_provider_argv(
            adapter,
            "codex",
            &ExecAction::Launch {
                prompt: Some("x".repeat(size)),
                extra_args: Vec::new(),
            },
            Path::new("/repo"),
        );
        if size == TEXT_PROMPT_LIMIT {
            assert!(result.is_ok());
        } else {
            assert!(matches!(
                result,
                Err(AgentProcessCompileErr::PromptTooLarge { size: actual, limit: TEXT_PROMPT_LIMIT, .. }) if actual == size
            ));
        }
    }
}

#[test]
fn positional_prompts_cannot_be_mistaken_for_options() {
    let adapter = crate::agents::find_definition("kiro").unwrap();
    for kind in ["kiro", "custom-positional"] {
        let result = compile_provider_argv(
            adapter,
            kind,
            &ExecAction::Launch {
                prompt: Some("- fix it".to_owned()),
                extra_args: Vec::new(),
            },
            Path::new("/repo"),
        );
        assert!(
            matches!(&result, Err(AgentProcessCompileErr::PositionalPromptOption { kind: rejected }) if rejected == kind)
        );
        let message = result.unwrap_err().to_string();
        assert!(message.contains("rimz message"));
        assert!(message.contains("start the prompt with a word"));
    }
    let argv = compile_provider_argv(
        adapter,
        "kiro",
        &ExecAction::Launch {
            prompt: Some("fix - it".to_owned()),
            extra_args: Vec::new(),
        },
        Path::new("/repo"),
    )
    .unwrap();
    assert_eq!(argv.last().map(String::as_str), Some("fix - it"));
    assert!(
        compile_provider_argv(
            adapter,
            "kiro",
            &ExecAction::Resume {
                session_id: "sess_redacted".to_owned(),
                extra_args: Vec::new(),
            },
            Path::new("/repo")
        )
        .is_ok()
    );
}

#[test]
fn process_compiler_composes_adapter_and_identity_environment() {
    let project = tempfile::tempdir().expect("project");
    let params = crate::agents::LaunchParams {
        team: Some("design".to_owned()),
        ..Default::default()
    };
    let mut invocation = request(
        "copilot",
        ExecAction::Launch {
            prompt: Some("inspect".to_owned()),
            extra_args: Vec::new(),
        },
    );
    invocation.run_id = Some(
        "run_0123456789abcdef0123456789abcdef"
            .parse()
            .expect("run id"),
    );
    invocation.identity.params = params;

    let process = compile_agent_process(project.path(), &invocation, project.path(), None)
        .expect("compiled process");

    assert_eq!(process.provider_program, "copilot");
    assert_eq!(
        process
            .env
            .get("OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT")
            .map(String::as_str),
        Some("false")
    );
    assert_eq!(
        process
            .env
            .get(crate::harness::launch::ENV_AGENT_KIND)
            .map(String::as_str),
        Some("copilot")
    );
    assert_eq!(
        process
            .env
            .get(crate::harness::launch::ENV_TEAM)
            .map(String::as_str),
        Some("design")
    );
}

#[test]
fn native_subagent_denial_applies_to_children_without_a_catalog() {
    let project = tempfile::tempdir().expect("project");
    for (kind, profile_args, expected_suffix) in [
        (
            "claude",
            vec![
                "--disallowedTools".to_owned(),
                "Read".to_owned(),
                "Agent(fork)".to_owned(),
            ],
            vec![
                "--disallowedTools".to_owned(),
                "Read".to_owned(),
                "Agent".to_owned(),
                "AskUserQuestion".to_owned(),
                "--append-system-prompt".to_owned(),
                child_reminder(),
                "--".to_owned(),
                "inspect".to_owned(),
            ],
        ),
        (
            "codex",
            vec!["-c".to_owned(), "agents.enabled=true".to_owned()],
            vec![
                "-c".to_owned(),
                "agents.enabled=false".to_owned(),
                "-c".to_owned(),
                "features.multi_agent_v2=false".to_owned(),
                "-c".to_owned(),
                "features.default_mode_request_user_input=false".to_owned(),
                "-c".to_owned(),
                "tools.experimental_request_user_input.enabled=false".to_owned(),
                "-c".to_owned(),
                format!(
                    "developer_instructions={}",
                    toml::Value::String(child_reminder())
                ),
                "--".to_owned(),
                "inspect".to_owned(),
            ],
        ),
    ] {
        let mut invocation = request(
            kind,
            ExecAction::Launch {
                prompt: Some("inspect".to_owned()),
                extra_args: profile_args.clone(),
            },
        );
        let ordinary = compile_agent_process(project.path(), &invocation, project.path(), None)
            .expect("ordinary process");
        let args_start = 1 + crate::agents::find_definition(kind)
            .unwrap()
            .spec()
            .launch
            .fixed_args
            .len();
        assert_eq!(
            ordinary.provider_argv[args_start..args_start + profile_args.len()],
            profile_args
        );

        invocation.subagent = true;
        let child = compile_agent_process(project.path(), &invocation, project.path(), None)
            .expect("subagent process");
        assert!(child.provider_argv.ends_with(&expected_suffix));
    }
}

#[test]
fn scoped_launch_keeps_codex_sandbox_and_grants_room_roots() {
    let project = tempfile::tempdir().expect("project");
    for (kind, args) in [
        (
            "codex",
            vec![
                "--ask-for-approval",
                "on-request",
                "-c",
                r#"approvals_reviewer="auto_review""#,
            ],
        ),
        ("claude", vec!["--permission-mode", "auto"]),
    ] {
        let invocation = request(
            kind,
            ExecAction::Resume {
                session_id: "session".to_owned(),
                extra_args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            },
        );
        let host = compile_agent_process(project.path(), &invocation, project.path(), None)
            .expect("host process");
        let reminders = LaunchReminders {
            sandbox: true,
            permission_roots: Some(["/state".into(), "/runtime".into(), "/shared-runtime".into()]),
            ..LaunchReminders::default()
        };
        let sandboxed = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &reminders,
        )
        .expect("sandboxed process");

        let sandbox_values: Vec<_> = sandboxed
            .provider_argv
            .windows(2)
            .filter(|pair| pair[0] == "--sandbox")
            .map(|pair| pair[1].as_str())
            .collect();
        if kind == "codex" {
            assert!(sandbox_values.is_empty());
            assert!(
                sandboxed.provider_argv.iter().any(|arg| {
                    arg.starts_with("sandbox_workspace_write.writable_roots=")
                        && arg.contains("/state")
                        && arg.contains("/runtime")
                        && arg.contains("/shared-runtime")
                }),
                "{:?}",
                sandboxed.provider_argv
            );
            assert!(!host.provider_argv.contains(&"--sandbox".to_owned()));
            assert!(
                !host
                    .provider_argv
                    .iter()
                    .any(|arg| arg.starts_with("default_permissions="))
            );
            assert!(
                !sandboxed
                    .provider_argv
                    .iter()
                    .any(|arg| arg.starts_with("default_permissions="))
            );
            for process in [&host, &sandboxed] {
                assert!(
                    process
                        .provider_argv
                        .windows(2)
                        .any(|pair| pair == ["--ask-for-approval", "on-request"])
                );
                assert!(
                    process
                        .provider_argv
                        .contains(&r#"approvals_reviewer="auto_review""#.to_owned())
                );
                assert!(
                    !process
                        .provider_argv
                        .iter()
                        .any(|arg| arg.starts_with("permissions."))
                );
            }
        } else {
            assert!(sandbox_values.is_empty());
            assert!(
                sandboxed
                    .provider_argv
                    .windows(2)
                    .any(|pair| pair == ["--permission-mode", "auto"]),
                "scoped settings must preserve Claude's approval mode"
            );
        }
    }
}

#[test]
fn scoped_codex_preserves_each_permission_selection() {
    let project = tempfile::tempdir().unwrap();
    for (selection, grant) in [
        (vec![], Some("sandbox_workspace_write.writable_roots=")),
        (
            vec!["--sandbox", "workspace-write"],
            Some("sandbox_workspace_write.writable_roots="),
        ),
        (
            vec!["--approve-for-me"],
            Some("sandbox_workspace_write.writable_roots="),
        ),
        (
            vec!["--not-so-yolo"],
            Some("sandbox_workspace_write.writable_roots="),
        ),
        (vec!["--sandbox", "read-only"], None),
        (vec!["--sandbox", "danger-full-access"], None),
        (vec!["-c", "default_permissions=':read-only'"], None),
        (
            vec!["-c", "default_permissions=':danger-full-access'"],
            None,
        ),
        (
            vec!["-c", "default_permissions=':workspace'"],
            Some("--add-dir"),
        ),
        (
            vec!["-c", "default_permissions='dev'"],
            Some("permissions.dev.workspace_roots="),
        ),
        (vec!["--dangerously-bypass-approvals-and-sandbox"], None),
    ] {
        let invocation = request(
            "codex",
            ExecAction::Launch {
                prompt: None,
                extra_args: selection.iter().map(|arg| (*arg).to_owned()).collect(),
            },
        );
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::from([("CODEX_HOME".into(), project.path().display().to_string())]),
            &LaunchReminders {
                sandbox: true,
                permission_roots: Some([
                    "/state".into(),
                    "/runtime".into(),
                    "/shared-runtime".into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        let argv = &process.provider_argv;
        let start = 1 + crate::agents::definition_by_kind("codex")
            .unwrap()
            .spec()
            .launch
            .fixed_args
            .len();
        assert_eq!(&argv[start..start + selection.len()], selection, "{argv:?}");
        let grants: Vec<_> = argv
            .iter()
            .filter(|arg| {
                arg.starts_with("sandbox_workspace_write.writable_roots=")
                    || arg.starts_with("permissions.dev.workspace_roots=")
                    || *arg == "--add-dir"
            })
            .collect();
        if let Some(grant) = grant {
            assert!(grants.iter().any(|arg| arg.starts_with(grant)), "{argv:?}");
            for root in ["/state", "/runtime", "/shared-runtime"] {
                assert!(argv.iter().any(|arg| arg.contains(root)), "{argv:?}");
            }
        } else {
            assert!(grants.is_empty(), "{argv:?}");
        }
    }
}

#[test]
fn claude_sandbox_settings_merge_at_every_level_with_or_without_routine_permissions() {
    let project = tempfile::tempdir().unwrap();
    for isolation in [
        crate::config::Isolation::Host,
        crate::config::Isolation::Scoped,
        crate::config::Isolation::Sandbox,
    ] {
        for routine in [false, true] {
            let invocation = request("claude", ExecAction::Launch {
                prompt: None,
                extra_args: vec!["--settings".into(), r#"{"sandbox":{"excludedCommands":["custom *"],"filesystem":{"allowWrite":["/user"]},"network":{"allowedDomains":["example.com"]}}}"#.into()],
            });
            let roots = ["/state".into(), "/runtime".into(), "/shared-runtime".into()];
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &invocation,
                project.path(),
                &BTreeMap::from([
                    (
                        "CLAUDE_CONFIG_DIR".into(),
                        project.path().display().to_string(),
                    ),
                    (crate::config::Isolation::ENV.into(), isolation.to_string()),
                ]),
                &LaunchReminders {
                    sandbox: isolation.is_scoped(),
                    permission_roots: Some(roots.clone()),
                    settings: Some((project.path().to_path_buf(), BTreeMap::new())),
                    routine_rimz: routine.then(|| {
                        (
                            project.path().to_path_buf(),
                            ["/tmp".into(), "/shared".into()],
                        )
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
            let args = crate::agents::PresetArgMatcher::Flag(vec!["--settings".into()])
                .occurrences(&process.provider_argv);
            assert_eq!(args.len(), 1);
            let settings: serde_json::Value = serde_json::from_str(&args[0].value).unwrap();
            let sandbox = &settings["sandbox"];
            let writes = sandbox["filesystem"]["allowWrite"].as_array().unwrap();
            for root in &roots {
                assert!(writes.contains(&serde_json::json!(root)), "{settings}");
            }
            assert!(writes.contains(&serde_json::json!("/user")));
            assert_eq!(
                sandbox["network"]["allowedDomains"],
                serde_json::json!(["example.com"])
            );
            assert_eq!(
                sandbox.get("enableWeakerNestedSandbox"),
                isolation
                    .is_scoped()
                    .then_some(&serde_json::Value::Bool(true))
            );
            assert_eq!(
                sandbox.get("enabled"),
                (isolation == crate::config::Isolation::Sandbox)
                    .then_some(&serde_json::Value::Bool(true))
            );
            assert_eq!(
                sandbox.as_object().unwrap().len(),
                3 + usize::from(isolation != crate::config::Isolation::Host)
            );
            let excluded = sandbox["excludedCommands"].as_array().unwrap();
            assert!(excluded.contains(&serde_json::json!("custom *")));
            for prefix in ["rimz message", "rimz agents", "rimz subagents"] {
                assert_eq!(
                    excluded.contains(&serde_json::json!(format!("{prefix} *"))),
                    routine,
                    "{settings}"
                );
            }
        }
    }
}

#[test]
fn configured_lsp_denies_native_tool_on_every_launch_action() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for action in [
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        ExecAction::Resume {
            session_id: "session".into(),
            extra_args: Vec::new(),
        },
        ExecAction::Fork {
            session_id: "session".into(),
            extra_args: Vec::new(),
        },
    ] {
        for (subagent, no_skill_tool) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            for (configured, tool) in [(false, false), (false, true), (true, false), (true, true)] {
                for (skills, callable) in [
                    (None, true),
                    (Some(vec!["rimz-lsp"]), true),
                    (Some(vec!["commit"]), false),
                    (Some(vec![]), false),
                ] {
                    let mut invocation = request("claude", action.clone());
                    invocation.subagent = subagent;
                    invocation.no_skill_tool = no_skill_tool;
                    invocation.skills = skills
                        .map(|names| names.iter().map(|name| name.parse().unwrap()).collect());
                    let process = compile_agent_process_with_extra_env(
                        None,
                        Path::new("/checkout"),
                        &invocation,
                        Path::new("/checkout"),
                        &BTreeMap::new(),
                        &LaunchReminders {
                            lsp_configured: configured,
                            mcp_server: tool.then(|| ("/bin/rimz".into(), Vec::new())),
                            ..LaunchReminders::default()
                        },
                    )
                    .expect("process");
                    let case = format!(
                        "{action:?} child={subagent} configured={configured} tool={tool} no_skill_tool={no_skill_tool} skills={:?}",
                        invocation.skills
                    );
                    actual.push((
                        case.clone(),
                        process.provider_argv.iter().any(|arg| arg == "LSP"),
                        process.provider_argv.iter().any(|arg| arg == "Agent"),
                    ));
                    expected.push((
                        case,
                        configured && (tool || (callable && !no_skill_tool)),
                        subagent,
                    ));
                }
            }
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn native_delegation_matches_catalog_and_skills_on_every_action() {
    use crate::harness::subagent_policy::{SubagentCatalog, SubagentProfile};

    let available = SubagentCatalog::Available(vec![SubagentProfile {
        name: "explorer".into(),
        key: "explorer".into(),
        agent: Some("claude".into()),
        model: None,
        effort: None,
        description: None,
    }]);
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["claude", "codex"] {
        for action in [
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            ExecAction::Resume {
                session_id: "session".into(),
                extra_args: Vec::new(),
            },
            ExecAction::Fork {
                session_id: "session".into(),
                extra_args: Vec::new(),
            },
        ] {
            for (subagent, no_skill_tool) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                for catalog in [
                    None,
                    Some(SubagentCatalog::Disabled),
                    Some(available.clone()),
                ] {
                    for (skills, callable) in [
                        (None, true),
                        (Some(vec!["rimz-subagents"]), true),
                        (Some(vec!["commit"]), false),
                        (Some(vec![]), false),
                    ] {
                        let mut invocation = request(kind, action.clone());
                        invocation.subagent = subagent;
                        invocation.no_skill_tool = no_skill_tool;
                        invocation.skills = skills.map(|names| {
                            names
                                .into_iter()
                                .map(|name| name.parse().unwrap())
                                .collect()
                        });
                        let process = compile_agent_process_with_extra_env(
                            None,
                            Path::new("/checkout"),
                            &invocation,
                            Path::new("/checkout"),
                            &BTreeMap::new(),
                            &LaunchReminders {
                                subagent_catalog: catalog.clone(),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                        let disabled = if kind == "claude" {
                            process
                                .provider_argv
                                .windows(2)
                                .any(|args| args == ["--disallowedTools", "Agent"])
                        } else {
                            ["agents.enabled", "features.multi_agent_v2"]
                                .iter()
                                .all(|key| {
                                    process.provider_argv.windows(2).any(|args| {
                                        args[0] == "-c" && args[1] == format!("{key}=false")
                                    })
                                })
                        };
                        let case = format!(
                            "{kind} {action:?} child={subagent} no_skill_tool={no_skill_tool} catalog={catalog:?} skills={:?}",
                            invocation.skills
                        );
                        actual.push((case.clone(), disabled));
                        expected.push((
                            case,
                            subagent
                                || (callable
                                    && !no_skill_tool
                                    && matches!(catalog, Some(SubagentCatalog::Available(_)))),
                        ));
                    }
                }
            }
        }
    }
    assert_eq!(actual, expected);
}

/// A launch that reaches `rimz-ask`, its `ask` tool served or its skill callable and on disk,
/// keeps the provider's own question picker on every action; a launched subagent loses it on
/// every action.
#[test]
fn native_ask_stays_beside_rimz_ask_on_every_action() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["claude", "codex"] {
        for action in [
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            ExecAction::Resume {
                session_id: "session".into(),
                extra_args: Vec::new(),
            },
            ExecAction::Fork {
                session_id: "session".into(),
                extra_args: Vec::new(),
            },
        ] {
            for subagent in [false, true] {
                for tool in [false, true] {
                    for (on_disk, skills) in [
                        (false, None),
                        (true, None),
                        (true, Some(vec!["rimz-ask"])),
                        (true, Some(vec!["commit"])),
                    ] {
                        let mut invocation = request(kind, action.clone());
                        invocation.subagent = subagent;
                        invocation.skills = skills
                            .map(|names| names.iter().map(|name| name.parse().unwrap()).collect());
                        let process = compile_agent_process_with_extra_env(
                            None,
                            Path::new("/checkout"),
                            &invocation,
                            Path::new("/checkout"),
                            &BTreeMap::new(),
                            &LaunchReminders {
                                mcp_server: tool.then(|| ("/bin/rimz".into(), Vec::new())),
                                rimz_skills: if on_disk {
                                    ["rimz-ask".to_owned()].into()
                                } else {
                                    BTreeSet::new()
                                },
                                ..LaunchReminders::default()
                            },
                        )
                        .unwrap();
                        let argv = &process.provider_argv;
                        let disabled = if kind == "claude" {
                            argv.iter()
                                .rposition(|arg| arg == "--disallowedTools")
                                .is_some_and(|flag| {
                                    argv[flag + 1..]
                                        .iter()
                                        .take_while(|arg| !arg.starts_with('-'))
                                        .any(|arg| arg == "AskUserQuestion")
                                })
                        } else {
                            [
                                "features.default_mode_request_user_input",
                                "tools.experimental_request_user_input.enabled",
                            ]
                            .iter()
                            .all(|key| {
                                argv.windows(2).any(|args| {
                                    args[0] == "-c" && args[1] == format!("{key}=false")
                                })
                            })
                        };
                        let case = format!(
                            "{kind} {action:?} subagent={subagent} tool={tool} on_disk={on_disk} skills={:?}",
                            invocation.skills
                        );
                        actual.push((case.clone(), disabled));
                        expected.push((case, subagent));
                    }
                }
            }
        }
    }
    assert_eq!(actual, expected);
}

/// A team seat other than the leader and any launched subagent are served no `ask` tool and lose
/// their native question tool; the leader keeps both `ask` and the native tool.
#[test]
fn only_the_team_leader_seat_reaches_rimz_ask() {
    let reminders = LaunchReminders {
        mcp_server: Some(("/bin/rimz".into(), Vec::new())),
        team: Some(team()),
        ..LaunchReminders::default()
    };
    let mut actual = Vec::new();
    for (role, subagent) in [
        ("planner", false),
        ("coder", false),
        ("planner", true),
        ("coder", true),
    ] {
        let mut invocation = team_request("claude");
        invocation.identity.params.role = Some(role.to_owned());
        invocation.subagent = subagent;
        actual.push((
            role,
            subagent,
            reminders
                .mcp_capabilities(&invocation)
                .contains(&crate::mcp::catalog::Capability::Ask),
            reminders.disable_native_ask(&invocation),
        ));
    }
    assert_eq!(
        actual,
        [
            ("planner", false, true, false),
            ("coder", false, false, true),
            ("planner", true, false, true),
            ("coder", true, false, true),
        ]
    );
    // A roleless team's `leader` names a layout cell, which no role matches, so every seat of
    // the built-in `peer` keeps `ask`.
    let peer = LaunchReminders {
        mcp_server: Some(("/bin/rimz".into(), Vec::new())),
        team: Some(crate::harness::launch_reminders::TeamReminder::new(
            crate::config::MachineConfig::default().agents.teams.0["peer"].clone(),
        )),
        ..LaunchReminders::default()
    };
    let mut seat = team_request("claude");
    seat.identity.params.team = Some("peer".to_owned());
    seat.identity.params.role = None;
    assert!(
        peer.mcp_capabilities(&seat)
            .contains(&crate::mcp::catalog::Capability::Ask)
    );
    // A standalone subagent on a built-in base loses both `rimz-ask` and native ask too.
    let built_in = LaunchReminders {
        mcp_server: Some(("/bin/rimz".into(), Vec::new())),
        built_in_base: true,
        ..LaunchReminders::default()
    };
    let mut child = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    child.subagent = true;
    assert!(
        !built_in
            .mcp_capabilities(&child)
            .contains(&crate::mcp::catalog::Capability::Ask)
    );
    assert!(built_in.disable_native_ask(&child));
}

#[test]
fn a_child_is_withheld_the_skill_of_every_capability_that_launches_agents() {
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.skills = Some(
        [
            "commit",
            "rimz-subagents",
            "rimz-agents",
            "rimz-teams",
            "rimz-ask",
            "rimz-lsp",
        ]
        .map(|name| name.parse().unwrap())
        .to_vec(),
    );
    let names = |skills: Option<Vec<crate::config::SkillName>>| -> Vec<String> {
        skills
            .unwrap_or_default()
            .iter()
            .map(|skill| skill.as_str().to_owned())
            .collect()
    };
    let reminders = super::super::launch_reminders::LaunchReminders::default();
    let withheld = reminders.withheld_skills(&invocation);
    assert!(withheld.is_empty(), "{withheld:?}");
    assert_eq!(names(invocation.launch_skills(&withheld)).len(), 6);
    invocation.subagent = true;
    let withheld = reminders.withheld_skills(&invocation);
    assert_eq!(
        withheld,
        ["rimz-subagents", "rimz-agents", "rimz-teams", "rimz-ask"]
    );
    assert_eq!(
        names(invocation.launch_skills(&withheld)),
        ["commit", "rimz-lsp"]
    );
}

#[test]
fn child_host_skill_views_withhold_delegation_without_configuring_a_list() {
    let project = tempfile::tempdir().unwrap();
    let library = project.path().join("agents/skills");
    for name in ["commit", "rimz-subagents"] {
        std::fs::create_dir_all(library.join(name)).unwrap();
        std::fs::write(library.join(name).join("SKILL.md"), "skill\n").unwrap();
    }
    let login_env = BTreeMap::from([
        ("HOME".into(), project.path().display().to_string()),
        (
            "RIMZ_AGENTS_HOME".into(),
            project.path().join("agents").display().to_string(),
        ),
    ]);
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id, project.path()).unwrap();
    let reminders = LaunchReminders {
        settings: Some((runtime.prompt_dir(), login_env)),
        ..Default::default()
    };
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for installed in [true, false] {
        if !installed {
            std::fs::remove_dir_all(library.join("rimz-subagents")).unwrap();
        }
        for kind in ["claude", "codex", "amp"] {
            for subagent in [false, true] {
                for listed in [false, true] {
                    if listed && !installed {
                        continue;
                    }
                    let mut invocation = request(
                        kind,
                        ExecAction::Launch {
                            prompt: None,
                            extra_args: Vec::new(),
                        },
                    );
                    invocation.subagent = subagent;
                    invocation.skills = listed.then(|| {
                        ["commit", "rimz-subagents"]
                            .map(|name| name.parse().unwrap())
                            .to_vec()
                    });
                    let process = compile_agent_process_with_extra_env(
                        Some(&runtime),
                        project.path(),
                        &invocation,
                        project.path(),
                        &BTreeMap::new(),
                        &reminders,
                    )
                    .unwrap();
                    let hidden = match &process.host_skills {
                        Some(crate::agents::skills::HostSkillPlan::Applied {
                            unlisted, ..
                        }) => {
                            serde_json::to_value(unlisted).unwrap()
                                == serde_json::json!(["rimz-subagents"])
                        }
                        _ => false,
                    };
                    let unenforced = process.host_skills
                        == Some(crate::agents::skills::HostSkillPlan::Unenforced);
                    let has_switch = process
                        .provider_argv
                        .iter()
                        .any(|arg| arg == "--settings" || arg.starts_with("skills.config="));
                    let settings = process
                        .settings_artifact
                        .as_ref()
                        .map(|(_, value, _)| value.clone())
                        .or_else(|| {
                            process
                                .provider_argv
                                .windows(2)
                                .find(|args| args[0] == "--settings")
                                .and_then(|args| {
                                    serde_json::from_str::<serde_json::Value>(&args[1]).ok()
                                })
                        })
                        .unwrap_or_default();
                    let delegation_granted = settings["permissions"]["allow"]
                        .as_array()
                        .is_some_and(|allow| {
                            allow.contains(&serde_json::json!("Skill(rimz-subagents)"))
                        });
                    let case =
                        format!("{kind} child={subagent} listed={listed} installed={installed}");
                    actual.push((
                        case.clone(),
                        hidden,
                        unenforced,
                        has_switch,
                        delegation_granted,
                    ));
                    expected.push((
                        case,
                        kind != "amp" && subagent && installed,
                        kind == "amp" && listed,
                        kind != "amp" && (listed || (subagent && installed)),
                        kind == "claude" && listed && !subagent,
                    ));
                }
            }
        }
    }
    assert_eq!(actual, expected);
}

/// A RimZ grant withholds each `rimz-*` skill on disk it leaves out, with no `skills` list, on
/// a kind with a skill switch; a kind without one is unenforced, which the plan warns about. A
/// host view that cannot be read refuses a granted launch rather than keep native discovery,
/// at preflight too. The enforcer decides from the inventory it enumerates, so the reminder's
/// set of `rimz-*` skills plays no part, and a provider home the launch env moves is read.
#[test]
fn a_grant_withholds_the_rimz_skills_it_leaves_out_from_the_host_view() {
    let project = tempfile::tempdir().unwrap();
    // The launch runs outside the home, so its checkout holds no `.claude/skills` of its own.
    let work = project.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let library = project.path().join("agents/skills");
    for name in ["commit", "rimz-lsp", "rimz-watch"] {
        std::fs::create_dir_all(library.join(name)).unwrap();
        std::fs::write(library.join(name).join("SKILL.md"), "skill\n").unwrap();
    }
    let login_env = BTreeMap::from([
        ("HOME".into(), project.path().display().to_string()),
        (
            "RIMZ_AGENTS_HOME".into(),
            project.path().join("agents").display().to_string(),
        ),
    ]);
    let id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(id, project.path()).unwrap();
    let reminders = LaunchReminders {
        settings: Some((runtime.prompt_dir(), login_env.clone())),
        ..Default::default()
    };
    let compile = |kind: &str, grant: &[&str]| {
        let mut invocation = request(
            kind,
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        invocation.rimz_capabilities =
            (!grant.is_empty()).then(|| grant.iter().map(|name| name.parse().unwrap()).collect());
        compile_agent_process_with_extra_env(
            Some(&runtime),
            project.path(),
            &invocation,
            &work,
            &BTreeMap::new(),
            &reminders,
        )
    };
    let mut actual = Vec::new();
    let grants: [&[&str]; 3] = [&[], &["rimz-lsp"], &["rimz-lsp", "rimz-watch"]];
    for kind in ["claude", "codex", "amp"] {
        for grant in grants {
            let view = match compile(kind, grant).unwrap().host_skills {
                Some(crate::agents::skills::HostSkillPlan::Applied { unlisted, .. }) => {
                    serde_json::to_value(unlisted).unwrap()
                }
                Some(crate::agents::skills::HostSkillPlan::Unenforced) => {
                    serde_json::json!("unenforced")
                }
                None => serde_json::Value::Null,
            };
            actual.push((format!("{kind} grant={grant:?}"), view));
        }
    }
    let null = serde_json::Value::Null;
    let wait = serde_json::json!(["rimz-watch"]);
    let unenforced = serde_json::json!("unenforced");
    assert_eq!(
        actual,
        [
            ("claude grant=[]".to_owned(), null.clone()),
            (r#"claude grant=["rimz-lsp"]"#.to_owned(), wait.clone()),
            (
                r#"claude grant=["rimz-lsp", "rimz-watch"]"#.to_owned(),
                null.clone()
            ),
            ("codex grant=[]".to_owned(), null.clone()),
            (r#"codex grant=["rimz-lsp"]"#.to_owned(), wait),
            (
                r#"codex grant=["rimz-lsp", "rimz-watch"]"#.to_owned(),
                null.clone()
            ),
            ("amp grant=[]".to_owned(), null),
            (r#"amp grant=["rimz-lsp"]"#.to_owned(), unenforced.clone()),
            (
                r#"amp grant=["rimz-lsp", "rimz-watch"]"#.to_owned(),
                unenforced
            ),
        ],
        "a grant that leaves nothing out renders no switch, so no switch is reported"
    );
    std::fs::create_dir_all(project.path().join(".claude")).unwrap();
    std::fs::write(project.path().join(".claude/skills"), "not a directory\n").unwrap();
    let moved = project.path().join("moved");
    std::fs::create_dir_all(moved.join("skills/rimz-message")).unwrap();
    std::fs::write(moved.join("skills/rimz-message/SKILL.md"), "skill\n").unwrap();
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.rimz_capabilities = Some(vec!["rimz-lsp".parse().unwrap()]);
    let moved_env = BTreeMap::from([("CLAUDE_CONFIG_DIR".into(), moved.display().to_string())]);
    let process = compile_agent_process_with_extra_env(
        Some(&runtime),
        project.path(),
        &invocation,
        &work,
        &moved_env,
        &reminders,
    )
    .unwrap();
    let Some(crate::agents::skills::HostSkillPlan::Applied { unlisted, .. }) = process.host_skills
    else {
        panic!("a grant applies the host view");
    };
    let unlisted = serde_json::to_value(unlisted).unwrap();
    assert!(unlisted.to_string().contains("rimz-message"), "{unlisted}");
    std::fs::create_dir_all(project.path().join(".claude")).unwrap();
    std::fs::write(project.path().join(".claude/skills"), "not a directory\n").unwrap();
    assert!(compile("claude", &[]).unwrap().host_skills.is_none());
    let error = compile("claude", &["rimz-lsp"]).unwrap_err().to_string();
    assert!(error.starts_with("reading skills at "), "{error}");
    let preflight = compile_agent_process_with_extra_env(
        Some(&runtime),
        project.path(),
        &invocation,
        &work,
        &login_env,
        &LaunchReminders::default(),
    );
    let Err(error) = preflight else {
        panic!("preflight refuses a granted launch");
    };
    let error = error.to_string();
    assert!(error.starts_with("reading skills at "), "{error}");
}

#[test]
fn a_launch_carries_only_its_own_team_and_role() {
    let inherited = env(&[(ENV_TEAM, "caller-team"), (ENV_AGENT_ROLE, "caller-role")]);
    for (team, role) in [
        (None, None),
        (None, Some("inline")),
        (Some("forge"), None),
        (Some("forge"), Some("coder")),
    ] {
        let mut invocation = request(
            "claude",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        invocation.identity.params.team = team.map(str::to_owned);
        invocation.identity.params.role = role.map(str::to_owned);
        for shell in ["/bin/sh", "/bin/zsh"]
            .into_iter()
            .filter(|shell| Path::new(shell).is_file())
        {
            let process = compile_agent_process_with_extra_env(
                None,
                Path::new("/checkout"),
                &invocation,
                Path::new("/checkout"),
                &inherited,
                &LaunchReminders {
                    agent_shell: Some(shell.into()),
                    ..LaunchReminders::default()
                },
            )
            .expect("process");
            let command = process.login_shell_argv(&argv(&[
                "/bin/sh",
                "-c",
                "printf '%s/%s' \"${RIMZ_TEAM-unset}\" \"${RIMZ_AGENT_ROLE-unset}\"",
            ]));
            let output = std::process::Command::new(&command[0])
                .args(&command[1..])
                .envs(&inherited)
                .envs(&process.env)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{}/{}", team.unwrap_or("unset"), role.unwrap_or("unset")),
                "{shell}"
            );
        }
    }
}

#[test]
fn an_unstamped_launch_never_carries_the_runtime_switch() {
    let switch = BTreeMap::from([(ENV_RUNTIME_ENV.to_owned(), "1".to_owned())]);
    for stamped in [false, true] {
        let process = compile_agent_process_with_extra_env(
            None,
            Path::new("/checkout"),
            &request(
                "claude",
                ExecAction::Launch {
                    prompt: None,
                    extra_args: Vec::new(),
                },
            ),
            Path::new("/checkout"),
            &switch,
            &LaunchReminders {
                runtime_env: stamped,
                ..LaunchReminders::default()
            },
        )
        .expect("process");
        assert_eq!(process.env.contains_key(ENV_RUNTIME_ENV), stamped);
        assert_eq!(process.unset.contains(ENV_RUNTIME_ENV), !stamped);
    }
}

#[test]
fn the_self_compact_stamp_follows_the_served_mcp_tool() {
    let inherited = BTreeMap::from([(ENV_SELF_COMPACT_TOOL.to_owned(), "1".to_owned())]);
    for served in [false, true] {
        let process = compile_agent_process_with_extra_env(
            None,
            Path::new("/checkout"),
            &request(
                "claude",
                ExecAction::Launch {
                    prompt: None,
                    extra_args: Vec::new(),
                },
            ),
            Path::new("/checkout"),
            &inherited,
            &LaunchReminders {
                mcp_server: served.then(|| ("/bin/rimz".into(), Vec::new())),
                ..LaunchReminders::default()
            },
        )
        .expect("process");
        assert_eq!(
            process.env.get(ENV_SELF_COMPACT_TOOL).map(String::as_str),
            served.then_some("1"),
            "served={served}"
        );
        assert_eq!(
            process.unset.contains(ENV_SELF_COMPACT_TOOL),
            !served,
            "an inherited stamp never outlives a launch that serves no tool"
        );
    }
}

#[test]
fn process_compiler_appends_subagent_reminder_for_native_adapters() {
    let project = tempfile::tempdir().expect("project");
    for kind in ["claude", "qwen", "droid"] {
        let mut invocation = request(
            kind,
            ExecAction::Launch {
                prompt: Some("inspect".to_owned()),
                extra_args: Vec::new(),
            },
        );

        let ordinary = compile_agent_process(project.path(), &invocation, project.path(), None)
            .expect("ordinary process");
        assert!(
            !ordinary
                .provider_argv
                .iter()
                .any(|arg| arg == &child_reminder()),
            "{kind}: {:?}",
            ordinary.provider_argv
        );

        invocation.subagent = true;
        let child = compile_agent_process(project.path(), &invocation, project.path(), None)
            .expect("subagent process");
        assert!(
            child
                .provider_argv
                .windows(2)
                .any(|args| args == ["--append-system-prompt", child_reminder().as_str()]),
            "{kind}: {:?}",
            child.provider_argv
        );
    }

    let mut invocation = request(
        "codex",
        ExecAction::Launch {
            prompt: Some("inspect".to_owned()),
            extra_args: Vec::new(),
        },
    );
    invocation.subagent = true;
    let child = compile_agent_process(project.path(), &invocation, project.path(), None)
        .expect("codex subagent process");
    let occurrences = crate::agents::PresetArgMatcher::ConfigKey {
        flags: vec!["-c".to_owned(), "--config".to_owned()],
        key: "developer_instructions".to_owned(),
    }
    .occurrences(&child.provider_argv);

    assert_eq!(occurrences.len(), 1);
    assert_eq!(
        parse_toml_string_or_raw(&occurrences[0].value),
        child_reminder()
    );
}

#[test]
fn process_compiler_appends_available_catalog_only_to_peer_launches() {
    let project = tempfile::tempdir().expect("project");
    let catalog = crate::harness::subagent_policy::SubagentCatalog::Available(vec![
        crate::harness::subagent_policy::SubagentProfile {
            name: "explorer".to_owned(),
            key: "explorer".to_owned(),
            agent: Some("claude".to_owned()),
            model: Some("sonnet".to_owned()),
            effort: None,
            description: None,
        },
    ]);
    let reminder = crate::harness::subagent_policy::reminder(&catalog, "skill(rimz-subagents)");

    for kind in ["claude", "codex"] {
        let invocation = request(
            kind,
            ExecAction::Launch {
                prompt: Some("inspect".to_owned()),
                extra_args: Vec::new(),
            },
        );
        let peer = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders {
                subagent_catalog: Some(catalog.clone()),
                ..LaunchReminders::default()
            },
        )
        .expect("peer process");
        if kind == "claude" {
            assert!(
                peer.provider_argv
                    .windows(2)
                    .any(|args| args[0] == "--append-system-prompt" && args[1].contains(&reminder))
            );
        } else {
            let occurrences = crate::agents::PresetArgMatcher::ConfigKey {
                flags: vec!["-c".to_owned(), "--config".to_owned()],
                key: "developer_instructions".to_owned(),
            }
            .occurrences(&peer.provider_argv);
            assert_eq!(occurrences.len(), 1);
            assert!(parse_toml_string_or_raw(&occurrences[0].value).contains(&reminder));
        }

        let without_catalog =
            compile_agent_process(project.path(), &invocation, project.path(), None)
                .expect("process without catalog");
        assert!(
            !without_catalog
                .provider_argv
                .iter()
                .any(|arg| arg.contains(&reminder))
        );

        let mut child = invocation;
        child.subagent = true;
        let child = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &child,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders {
                subagent_catalog: Some(catalog.clone()),
                ..LaunchReminders::default()
            },
        )
        .expect("child process");
        assert!(
            child
                .provider_argv
                .iter()
                .any(|arg| arg.contains(&child_reminder()))
        );
        assert!(
            !child
                .provider_argv
                .iter()
                .any(|arg| arg.contains(&reminder))
        );
    }
}

#[test]
fn process_compiler_appends_team_context_for_native_adapters() {
    let project = tempfile::tempdir().expect("project");
    let team = team();
    // Each adapter carries the same team facts, without provider or model names.
    let rendered = |invocation: &ExecRequest| {
        crate::harness::launch_reminders::render(
            invocation,
            &LaunchReminders {
                team: Some(team.clone()),
                ..LaunchReminders::default()
            },
            project.path(),
            None,
        )
    };

    for kind in ["claude", "qwen", "droid"] {
        let invocation = team_request(kind);
        let reminder = rendered(&invocation);
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders {
                team: Some(team.clone()),
                ..LaunchReminders::default()
            },
        )
        .expect("process");
        assert!(
            process
                .provider_argv
                .windows(2)
                .any(|args| args == ["--append-system-prompt", reminder.as_str()]),
            "{kind}: append-system-prompt reminder missing"
        );
    }

    let invocation = team_request("codex");
    let reminder = rendered(&invocation);
    assert!(
        reminder.contains("Members: @planner, @coder (you)."),
        "{reminder}"
    );
    let process = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &invocation,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            team: Some(team.clone()),
            ..LaunchReminders::default()
        },
    )
    .expect("codex process");
    let occurrences = crate::agents::PresetArgMatcher::ConfigKey {
        flags: vec!["-c".to_owned(), "--config".to_owned()],
        key: "developer_instructions".to_owned(),
    }
    .occurrences(&process.provider_argv);
    assert_eq!(occurrences.len(), 1);
    assert_eq!(parse_toml_string_or_raw(&occurrences[0].value), reminder);
}

#[test]
fn process_compiler_joins_catalog_and_team_context_in_one_occurrence() {
    let project = tempfile::tempdir().expect("project");
    let catalog = crate::harness::subagent_policy::SubagentCatalog::Available(vec![
        crate::harness::subagent_policy::SubagentProfile {
            name: "explorer".to_owned(),
            key: "explorer".to_owned(),
            agent: Some("claude".to_owned()),
            model: None,
            effort: None,
            description: None,
        },
    ]);
    let catalog_reminder =
        crate::harness::subagent_policy::reminder(&catalog, "skill(rimz-subagents)");
    let team = team();

    for kind in ["claude", "codex"] {
        let mut invocation = team_request(kind);
        invocation.identity.params.model = Some("gpt-6-astra".to_owned());
        invocation.identity.params.effort = Some("high".to_owned());
        let reminders = LaunchReminders {
            subagent_catalog: Some(catalog.clone()),
            team: Some(team.clone()),
            ..LaunchReminders::default()
        };
        let team_reminder = crate::harness::launch_reminders::render(
            &invocation,
            &LaunchReminders {
                team: Some(team.clone()),
                ..LaunchReminders::default()
            },
            project.path(),
            None,
        );
        let team_reminder = team_reminder
            .trim_start_matches("<system_reminder>\n")
            .trim_end_matches("\n</system_reminder>")
            .to_owned();
        let (team_reminder, skills_reminder) = team_reminder
            .rsplit_once("\n\n### Skills\n\n")
            .expect("unrestricted launch has skills guidance");
        assert!(
            team_reminder.contains("Members: @planner, @coder (you)."),
            "{team_reminder}"
        );
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &reminders,
        )
        .expect("process");
        let channel = crate::agents::find_definition(kind)
            .and_then(|adapter| adapter.append_system_text_channel())
            .expect("system text matcher");
        let matcher = super::argv_matcher(&channel).expect("argv channel");
        let occurrences = matcher.occurrences(&process.provider_argv);
        assert_eq!(
            occurrences.len(),
            1,
            "{kind}: expected one appended system-text occurrence"
        );
        assert_eq!(occurrences[0].value.matches("<system_reminder>").count(), 1);
        assert_eq!(
            parse_toml_string_or_raw(&occurrences[0].value),
            wrap(&format!(
                "{team_reminder}\n\n{catalog_reminder}\n\n### Skills\n\n{skills_reminder}"
            ))
        );
    }
}

#[test]
fn process_compiler_joins_sandbox_reminder_for_native_peers_and_children() {
    let project = tempfile::tempdir().expect("project");
    for kind in ["claude", "qwen", "droid", "codex"] {
        for subagent in [false, true] {
            let mut invocation = team_request(kind);
            invocation.subagent = subagent;
            invocation.identity.params.model = Some("gpt-6-astra".to_owned());
            let reminders = LaunchReminders {
                sandbox: true,
                files: temp_files("/tmp", subagent),
                team: Some(team()),
                subagent_catalog: Some(crate::harness::subagent_policy::SubagentCatalog::Disabled),
                ..LaunchReminders::default()
            };
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &invocation,
                project.path(),
                &BTreeMap::new(),
                &reminders,
            )
            .expect("process");
            let channel = crate::agents::find_definition(kind)
                .and_then(|adapter| adapter.append_system_text_channel())
                .expect("system text channel");
            let occurrences = super::argv_matcher(&channel)
                .expect("argv channel")
                .occurrences(&process.provider_argv);
            assert_eq!(occurrences.len(), 1);
            let text = parse_toml_string_or_raw(&occurrences[0].value);
            assert_eq!(text.matches("<system_reminder>").count(), 1);
            assert_eq!(text.matches("</system_reminder>").count(), 1);
            assert!(text.contains("- tmp: /tmp (`$TMPDIR`): every temporary file you make."));
            assert_eq!(text.contains("You are a subagent:"), subagent);
            assert_eq!(
                text,
                crate::harness::launch_reminders::render(
                    &invocation,
                    &reminders,
                    project.path(),
                    None
                )
            );
        }
    }
}

#[test]
fn process_compiler_appends_model_line_for_native_adapters() {
    let project = tempfile::tempdir().expect("project");
    for kind in ["claude", "codex"] {
        for subagent in [false, true] {
            for model in [false, true] {
                let mut invocation = team_request(kind);
                invocation.subagent = subagent;
                invocation.identity.params.model = Some("gpt-6-astra".to_owned());
                invocation.identity.params.effort = Some("high".to_owned());
                let process = compile_agent_process_with_extra_env(
                    None,
                    project.path(),
                    &invocation,
                    project.path(),
                    &BTreeMap::new(),
                    &LaunchReminders {
                        model,
                        env: false,
                        sandbox: false,
                        team: Some(team()),
                        subagent_catalog: Some(
                            crate::harness::subagent_policy::SubagentCatalog::Disabled,
                        ),
                        ..LaunchReminders::default()
                    },
                )
                .expect("process");
                let channel = crate::agents::find_definition(kind)
                    .and_then(|adapter| adapter.append_system_text_channel())
                    .expect("system text channel");
                let occurrences = super::argv_matcher(&channel)
                    .expect("argv channel")
                    .occurrences(&process.provider_argv);
                assert_eq!(occurrences.len(), 1);
                let text = parse_toml_string_or_raw(&occurrences[0].value);
                assert_eq!(text.matches("<system_reminder>").count(), 1);
                assert_eq!(text.matches("</system_reminder>").count(), 1);
                assert_eq!(text.contains("GPT Astra 6."), subagent && model);
                assert!(!text.contains("high effort"));
                assert_eq!(text.contains("You are a subagent:"), subagent);
                assert_eq!(text.contains("team `forge`"), !subagent);
                assert_eq!(
                    text.contains("No subagent profile is configured"),
                    !subagent
                );
                if subagent && model {
                    assert!(text.contains("You are @coder, running on GPT Astra 6"));
                    assert!(
                        text.find("GPT Astra 6").unwrap()
                            < text.find("You are a subagent:").unwrap()
                    );
                }
            }
        }
    }
}

#[test]
fn process_compiler_carries_only_the_temp_lines_when_nothing_else_applies() {
    let project = tempfile::tempdir().expect("project");
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.identity.params.model = Some("fable".to_owned());
    let process = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &invocation,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            model: false,
            files: temp_files("/state/tmp/otter", false),
            ..LaunchReminders::default()
        },
    )
    .expect("process");
    assert!(process.provider_argv.contains(&process.reminder));
    assert!(
        process
            .reminder
            .contains("- tmp: /state/tmp/otter (`$TMPDIR`)")
    );
    assert!(
        process
            .reminder
            .contains("- shared: /state/shared (`$RIMZ_SHARED`)")
    );
    assert!(!process.reminder.contains("You are"));
}

#[test]
fn process_compiler_stamps_or_clears_extension_fast_off_argv() {
    let project = tempfile::tempdir().expect("project");
    let cases = [
        ("pi", Some(true), false),
        ("pi", None, false),
        ("codex", Some(true), true),
        ("pi", None, true),
        ("pi", Some(false), true),
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(kind, fast, inherited)| {
            let mut invocation = team_request(kind);
            invocation.identity.params.fast = fast;
            let extra_env = if inherited {
                BTreeMap::from([("RIMZ_LAUNCH_FAST".to_owned(), "1".to_owned())])
            } else {
                BTreeMap::new()
            };
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &invocation,
                project.path(),
                &extra_env,
                &LaunchReminders::default(),
            )
            .expect("process");
            assert!(
                process
                    .provider_argv
                    .iter()
                    .all(|arg| !arg.contains("RIMZ_LAUNCH_FAST") && !arg.contains("service_tier")),
                "{:?}",
                process.provider_argv
            );
            (
                process.env.get("RIMZ_LAUNCH_FAST").cloned(),
                process.unset.contains("RIMZ_LAUNCH_FAST"),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (Some("1".to_owned()), false),
            (None, true),
            (None, true),
            (None, true),
            (None, true),
        ]
    );
}

const CODE_MODE_KEY: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";
const CODE_MODE_MARKER: &str = "RIMZ_CODE_MODE_ENV";

/// The code-mode key and its marker as one launch leaves them: each value set, and whether
/// each is unset.
fn code_mode_env(
    project: &Path,
    kind: &str,
    code_mode: Option<bool>,
    inherited: &[(&str, &str)],
) -> (Option<String>, bool, Option<String>, bool) {
    let mut invocation = team_request(kind);
    invocation.identity.params.code_mode = code_mode;
    let process = compile_agent_process_with_extra_env(
        None,
        project,
        &invocation,
        project,
        &BTreeMap::new(),
        &LaunchReminders {
            settings: Some((project.into(), env(inherited))),
            ..Default::default()
        },
    )
    .expect("process");
    assert!(
        process
            .provider_argv
            .iter()
            .all(|arg| !arg.contains(CODE_MODE_KEY)),
        "{:?}",
        process.provider_argv
    );
    (
        process.env.get(CODE_MODE_KEY).cloned(),
        process.unset.contains(CODE_MODE_KEY),
        process.env.get(CODE_MODE_MARKER).cloned(),
        process.unset.contains(CODE_MODE_MARKER),
    )
}

#[test]
fn process_compiler_stamps_or_clears_the_declared_code_mode_env() {
    let project = tempfile::tempdir().expect("project");
    let stamped = (
        Some("1".into()),
        false,
        Some(format!("{CODE_MODE_KEY}=1")),
        false,
    );
    let forced_off = (
        Some("0".into()),
        false,
        Some(format!("{CODE_MODE_KEY}=0")),
        false,
    );
    let cleared = (None, true, None, true);
    let untouched = (None, false, None, true);
    let marker = format!("{CODE_MODE_KEY}=1");
    let off_marker = format!("{CODE_MODE_KEY}=0");
    let cases = [
        ("claude", Some(true), vec![], stamped.clone()),
        // The profile is the authority on a launch it turns on.
        (
            "claude",
            Some(true),
            vec![(CODE_MODE_KEY, "0")],
            stamped.clone(),
        ),
        // Off zeroes the variable, over the user's own export too.
        ("claude", Some(false), vec![], forced_off.clone()),
        (
            "claude",
            Some(false),
            vec![(CODE_MODE_KEY, "1")],
            forced_off.clone(),
        ),
        (
            "claude",
            Some(false),
            vec![(CODE_MODE_KEY, "1"), (CODE_MODE_MARKER, &marker)],
            forced_off,
        ),
        (
            "claude",
            None,
            vec![(CODE_MODE_KEY, "1"), (CODE_MODE_MARKER, &marker)],
            cleared.clone(),
        ),
        // A nested auto launch releases an outer launch's forced off as it releases on.
        (
            "claude",
            None,
            vec![(CODE_MODE_KEY, "0"), (CODE_MODE_MARKER, &off_marker)],
            cleared.clone(),
        ),
        (
            "claude",
            None,
            vec![(CODE_MODE_KEY, "1")],
            untouched.clone(),
        ),
        (
            "claude",
            None,
            vec![(CODE_MODE_KEY, "0"), (CODE_MODE_MARKER, &marker)],
            untouched.clone(),
        ),
        // Pi declares its own variable, yet clears what an outer Claude launch stamped.
        (
            "pi",
            None,
            vec![(CODE_MODE_KEY, "1"), (CODE_MODE_MARKER, &marker)],
            cleared.clone(),
        ),
        (
            "pi",
            Some(false),
            vec![(CODE_MODE_KEY, "1"), (CODE_MODE_MARKER, &marker)],
            cleared.clone(),
        ),
        (
            "pi",
            Some(true),
            vec![(CODE_MODE_KEY, "1")],
            (None, false, Some(format!("{PI_CODEMODE_ONLY}=1")), false),
        ),
        // Codex switches by argv and declares no variable: an on launch stamps nothing,
        // yet still clears what an outer Claude launch stamped.
        (
            "codex",
            Some(true),
            vec![(CODE_MODE_KEY, "1"), (CODE_MODE_MARKER, &marker)],
            cleared.clone(),
        ),
        ("codex", Some(true), vec![(CODE_MODE_KEY, "1")], untouched),
        // OpenCode switches in its composed config, yet clears Claude's pair like any kind.
        (
            "opencode",
            Some(true),
            vec![(CODE_MODE_KEY, "1"), (CODE_MODE_MARKER, &marker)],
            cleared,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(kind, on, inherited, _)| code_mode_env(project.path(), kind, *on, inherited))
        .collect();
    let expected: Vec<_> = cases.into_iter().map(|(.., env)| env).collect();
    assert_eq!(actual, expected);
}

#[test]
fn process_compiler_stamps_or_clears_deepseek_permission_mode_env() {
    use crate::agents::PermissionMode::{Ask, Auto, AutoApprove, Plan, Yolo};

    const KEY: &str = "DSH_PERMISSION_MODE";
    const MARKER: &str = "RIMZ_PERMISSION_MODE_ENV";

    let project = tempfile::tempdir().expect("project");
    let compile =
        |kind: &str, mode: Option<crate::agents::PermissionMode>, inherited: &[(&str, &str)]| {
            let mut invocation = team_request(kind);
            invocation.identity.params.mode = mode;
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &invocation,
                project.path(),
                &BTreeMap::new(),
                &LaunchReminders {
                    settings: Some((project.path().into(), env(inherited))),
                    ..Default::default()
                },
            )
            .expect("process");
            (
                process.env.get(KEY).cloned(),
                process.unset.contains(KEY),
                process.env.get(MARKER).cloned(),
                process.unset.contains(MARKER),
            )
        };
    let stamped = |value: &str| {
        (
            Some(value.to_owned()),
            false,
            Some(format!("{KEY}={value}")),
            false,
        )
    };
    let cleared = (None, true, None, true);
    let untouched = (None, false, None, true);
    let yolo_marker = format!("{KEY}=danger-full-access");

    assert_eq!(compile("deepseek", Some(Plan), &[]), stamped("read-only"));
    assert_eq!(
        compile("deepseek", Some(Ask), &[]),
        stamped("workspace-write")
    );
    // An unsettled Auto request resolves to Ask rather than dropping the env var.
    assert_eq!(
        compile("deepseek", Some(Auto), &[]),
        stamped("workspace-write")
    );
    assert_eq!(
        compile("deepseek", Some(AutoApprove), &[]),
        stamped("danger-full-access")
    );
    assert_eq!(
        compile("deepseek", Some(Yolo), &[]),
        stamped("danger-full-access")
    );
    // No requested mode sets nothing so dsh keeps ~/.dsh-tui/permission.json.
    assert_eq!(compile("deepseek", None, &[]), untouched);
    // An explicit mode overrides an inherited user export.
    assert_eq!(
        compile("deepseek", Some(Ask), &[(KEY, "danger-full-access")]),
        stamped("workspace-write")
    );
    // A nested bare launch releases an outer RimZ stamp, of the same or another kind.
    assert_eq!(
        compile(
            "deepseek",
            None,
            &[(KEY, "danger-full-access"), (MARKER, &yolo_marker)]
        ),
        cleared
    );
    assert_eq!(
        compile(
            "claude",
            None,
            &[(KEY, "danger-full-access"), (MARKER, &yolo_marker)]
        ),
        cleared
    );
    // A user's own exported value (unmarked or altered since the outer stamp) passes through.
    assert_eq!(compile("deepseek", None, &[(KEY, "read-only")]), untouched);
    assert_eq!(
        compile(
            "deepseek",
            None,
            &[(KEY, "read-only"), (MARKER, &yolo_marker)]
        ),
        untouched
    );

    // `ask_mode_enforced` treats env-transport Ask (including unsettled Auto->Ask) as enforced.
    let ds_launch = crate::agents::spec_by_kind("deepseek")
        .expect("deepseek")
        .launch;
    assert!(ask_mode_enforced(ds_launch, &[], Some(Ask)));
    assert!(ask_mode_enforced(ds_launch, &[], Some(Auto)));
    assert!(!ask_mode_enforced(ds_launch, &[], None));
    assert!(!ask_mode_enforced(ds_launch, &[], Some(Plan)));
    assert!(!ask_mode_enforced(ds_launch, &[], Some(AutoApprove)));
    assert!(!ask_mode_enforced(ds_launch, &[], Some(Yolo)));
}

#[test]
fn process_compiler_keeps_a_trusted_deepseek_permission_env_over_an_inherited_marker() {
    use crate::agents::PermissionMode::Yolo;

    const KEY: &str = "DSH_PERMISSION_MODE";
    const MARKER: &str = "RIMZ_PERMISSION_MODE_ENV";

    if std::env::var_os("RIMZ_TEST_PERMISSION_MODE_TRUSTED_ENV").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch::tests::process_compiler_keeps_a_trusted_deepseek_permission_env_over_an_inherited_marker",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_TEST_PERMISSION_MODE_TRUSTED_ENV", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz")).unwrap();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        format!("[[agents]]\nname = 'deepseek'\nenv = {{{KEY} = 'read-only'}}\n"),
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), &crate::disk::paths::rimz_home()).unwrap();
    let compile = |mode: Option<crate::agents::PermissionMode>, inherited: &[(&str, &str)]| {
        let mut invocation = team_request("deepseek");
        invocation.identity.params.mode = mode;
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders {
                settings: Some((project.path().into(), env(inherited))),
                ..Default::default()
            },
        )
        .expect("process");
        (
            process.env.get(KEY).cloned(),
            process.unset.contains(KEY),
            process.env.get(MARKER).cloned(),
            process.unset.contains(MARKER),
        )
    };
    let marker = format!("{KEY}=read-only");
    let inherited = [(KEY, "read-only"), (MARKER, marker.as_str())];
    assert_eq!(
        [&inherited[..], &[]].map(|inherited| compile(None, inherited)),
        [0, 1].map(|_| (Some("read-only".into()), false, None, true))
    );
    // An explicit mode stamps over the trusted `[[agents]]` env value.
    assert_eq!(
        [&inherited[..], &[]].map(|inherited| compile(Some(Yolo), inherited)),
        [0, 1].map(|_| (
            Some("danger-full-access".into()),
            false,
            Some(format!("{KEY}=danger-full-access")),
            false
        ))
    );
}

const PI_CODEMODE_ONLY: &str = "RIMZ_PI_CODEMODE_ONLY";

/// Pi's code mode `on` asks its installed extension for codemode `only` through the code-mode
/// stamp, on a launch that serves no MCP tool too; auto and off release the stamped pair.
#[test]
fn pi_code_mode_on_stamps_codemode_only_without_a_served_tool() {
    let project = tempfile::tempdir().expect("project");
    let stamped = format!("{PI_CODEMODE_ONLY}=1");
    let compile = |code_mode: Option<bool>, inherited: &[(&str, &str)]| {
        let mut invocation = team_request("pi");
        invocation.identity.params.code_mode = code_mode;
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders {
                settings: Some((project.path().into(), env(inherited))),
                ..Default::default()
            },
        )
        .expect("process");
        assert_eq!(process.env.get(crate::mcp::launch_env::ENV_SERVE), None);
        (
            process.env.get(PI_CODEMODE_ONLY).cloned(),
            process.unset.contains(PI_CODEMODE_ONLY),
            process.env.get(CODE_MODE_MARKER).cloned(),
        )
    };
    assert_eq!(
        compile(Some(true), &[]),
        (Some("1".to_owned()), false, Some(stamped.clone()))
    );
    for code_mode in [None, Some(false)] {
        assert_eq!(
            compile(
                code_mode,
                &[(PI_CODEMODE_ONLY, "1"), (CODE_MODE_MARKER, &stamped)]
            ),
            (None, true, None),
            "code mode {code_mode:?}"
        );
    }
}

const CODE_MODE_CONFIG_MARKER: &str = "RIMZ_CODE_MODE_CONFIG";
const OPENCODE_CODE_MODE_MARKER: &str = "OPENCODE_CONFIG_CONTENT:experimental.full_codemode";

/// A launch of another kind, code mode on, off, or auto, keeps the config marker an outer
/// OpenCode launch left, so an OpenCode launch nested below it can still release the member.
#[test]
fn process_compiler_keeps_an_opencode_code_mode_marker_across_other_kinds() {
    let project = tempfile::tempdir().expect("project");
    let inherited = env(&[
        (
            "OPENCODE_CONFIG_CONTENT",
            r#"{"experimental":{"full_codemode":true}}"#,
        ),
        (CODE_MODE_CONFIG_MARKER, OPENCODE_CODE_MODE_MARKER),
    ]);
    let actual: Vec<_> = [
        ("claude", None),
        ("claude", Some(true)),
        ("claude", Some(false)),
        ("codex", Some(false)),
    ]
    .into_iter()
    .map(|(kind, code_mode)| {
        let mut invocation = team_request(kind);
        invocation.identity.params.code_mode = code_mode;
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders {
                settings: Some((project.path().into(), inherited.clone())),
                ..Default::default()
            },
        )
        .expect("process");
        [CODE_MODE_CONFIG_MARKER, "OPENCODE_CONFIG_CONTENT"].map(|key| {
            (
                process
                    .env
                    .get(key)
                    .is_none_or(|value| Some(value) == inherited.get(key)),
                process.unset.contains(key),
            )
        })
    })
    .collect();
    assert_eq!(actual, [[(true, false), (true, false)]; 4]);
}

#[test]
fn process_compiler_writes_opencode_full_code_mode_on_or_off_and_takes_back_an_outer_one() {
    let project = tempfile::tempdir().expect("project");
    let on = r#"{"theme":"dark","experimental":{"full_codemode":true}}"#;
    let off = r#"{"experimental":{"full_codemode":false}}"#;
    let cases = [
        (Some(true), vec![]),
        // Off forces the member false, over an inherited true too.
        (Some(false), vec![("OPENCODE_CONFIG_CONTENT", on)]),
        (None, vec![("OPENCODE_CONFIG_CONTENT", on)]),
        (
            None,
            vec![
                ("OPENCODE_CONFIG_CONTENT", on),
                (CODE_MODE_CONFIG_MARKER, OPENCODE_CODE_MODE_MARKER),
            ],
        ),
        // A nested auto launch releases an outer launch's forced off as it releases on.
        (
            None,
            vec![
                ("OPENCODE_CONFIG_CONTENT", off),
                (CODE_MODE_CONFIG_MARKER, OPENCODE_CODE_MODE_MARKER),
            ],
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(code_mode, inherited)| {
            let mut invocation = team_request("opencode");
            invocation.identity.params.code_mode = *code_mode;
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &invocation,
                project.path(),
                &BTreeMap::new(),
                &LaunchReminders {
                    settings: Some((project.path().into(), env(inherited))),
                    ..Default::default()
                },
            )
            .expect("process");
            // What the provider reads: the composed value, else the inherited one.
            let config = process
                .env
                .get("OPENCODE_CONFIG_CONTENT")
                .map(String::as_str)
                .or_else(|| {
                    inherited
                        .iter()
                        .find(|(key, _)| *key == "OPENCODE_CONFIG_CONTENT")
                        .map(|(_, value)| *value)
                })
                .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap());
            (
                config.and_then(|config| config.pointer("/experimental/full_codemode").cloned()),
                process.env.get(CODE_MODE_CONFIG_MARKER).cloned(),
                process.unset.contains(CODE_MODE_CONFIG_MARKER),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (
                Some(serde_json::Value::Bool(true)),
                Some(OPENCODE_CODE_MODE_MARKER.into()),
                false
            ),
            (
                Some(serde_json::Value::Bool(false)),
                Some(OPENCODE_CODE_MODE_MARKER.into()),
                false
            ),
            // No marker: the inherited value is the user's own.
            (Some(serde_json::Value::Bool(true)), None, false),
            (None, None, true),
            (None, None, true),
        ]
    );
}

#[test]
fn pi_code_mode_off_joins_the_last_exclusion_list_of_the_final_argv() {
    let project = tempfile::tempdir().expect("project");
    let argv = |extra: &[&str], prompt: Option<&str>| {
        let mut invocation = team_request("pi");
        invocation.identity.params.code_mode = Some(false);
        invocation.action = ExecAction::Launch {
            prompt: prompt.map(str::to_owned),
            extra_args: extra.iter().map(|arg| (*arg).to_owned()).collect(),
        };
        compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders::default(),
        )
        .expect("process")
        .provider_argv
    };
    let lists = |extra: &[&str]| {
        argv(extra, None)
            .windows(2)
            .filter(|part| part[0] == "--exclude-tools" || part[0] == "-xt")
            .map(|part| part[1].clone())
            .collect::<Vec<_>>()
    };
    // Pi keeps only the last list of either spelling, so off joins it and no earlier list
    // is replaced: a profile's `-xt`, and a passthrough list appended after the profile's.
    assert_eq!(lists(&["-xt", "bash"]), ["bash,codemode"]);
    assert_eq!(
        lists(&["--exclude-tools", "read", "--exclude-tools", "bash"]),
        ["read", "bash,codemode"]
    );
    assert_eq!(lists(&[]), ["codemode"]);
    assert_eq!(lists(&["-xt", ""]), ["codemode"]);
    assert_eq!(lists(&["-xt", "bash", "-xt"]), ["bash,codemode"]);
    for dangling in [&["-xt"][..], &["-xt", "--exclude-tools"]] {
        assert_eq!(
            argv(dangling, Some("inspect"))[1..],
            ["--exclude-tools", "codemode", "--", "inspect"]
        );
    }
}

#[test]
fn process_compiler_keeps_a_trusted_code_mode_value_over_an_inherited_marker() {
    if std::env::var_os("RIMZ_TEST_CODE_MODE_TRUSTED_ENV").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch::tests::process_compiler_keeps_a_trusted_code_mode_value_over_an_inherited_marker",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_TEST_CODE_MODE_TRUSTED_ENV", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz")).unwrap();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        format!("[[agents]]\nname = 'claude'\nenv = {{{CODE_MODE_KEY} = '1'}}\n"),
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), &crate::disk::paths::rimz_home()).unwrap();
    let marker = format!("{CODE_MODE_KEY}=1");
    let inherited = [(CODE_MODE_KEY, "1"), (CODE_MODE_MARKER, marker.as_str())];
    assert_eq!(
        [&inherited[..], &[]].map(|inherited| code_mode_env(
            project.path(),
            "claude",
            None,
            inherited
        )),
        [0, 1].map(|_| (Some("1".into()), false, None, true))
    );
    // Off wins over the trusted value as well as over the user's export.
    assert_eq!(
        [&inherited[..], &[]].map(|inherited| code_mode_env(
            project.path(),
            "claude",
            Some(false),
            inherited
        )),
        [0, 1].map(|_| (
            Some("0".into()),
            false,
            Some(format!("{CODE_MODE_KEY}=0")),
            false
        ))
    );
}

#[test]
fn process_compiler_places_mini_before_options_and_translates_auto_approve() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/opencode.md"),
        "---\ndescription: OpenCode base\n---\nOpenCode house.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/mini.md"),
        "---\ndescription: OpenCode mini\nharness: opencode-mini\nmode: yolo\n---\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let cell = crate::harness::spec::profile_cell("mini", &machine.agents.profiles);
    assert!(cell.is_ok(), "mini variant must resolve: {cell:?}");
    let mini_args = cell.unwrap().args;
    let cases = [
        (
            ExecAction::Launch {
                prompt: Some("--auto".into()),
                extra_args: mini_args.clone(),
            },
            vec!["opencode", "mini", "--standalone", "--prompt", "--auto"],
            true,
        ),
        (
            ExecAction::Resume {
                session_id: "ses_saved".into(),
                extra_args: mini_args,
            },
            vec!["opencode", "mini", "--session", "ses_saved", "--standalone"],
            true,
        ),
        (
            ExecAction::Launch {
                prompt: None,
                extra_args: vec!["--auto".into()],
            },
            vec!["opencode", "--standalone", "--auto"],
            false,
        ),
        (
            ExecAction::Launch {
                prompt: None,
                extra_args: vec!["mini".into()],
            },
            vec!["opencode", "mini", "--standalone"],
            false,
        ),
        (
            ExecAction::Launch {
                prompt: None,
                extra_args: ["--agent", "mini", "--auto"].map(str::to_owned).to_vec(),
            },
            vec!["opencode", "--standalone", "--agent", "mini", "--auto"],
            false,
        ),
    ];
    let (actual, expected): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .map(|(action, argv, auto)| {
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &request("opencode", action),
                project.path(),
                &BTreeMap::from([("RIMZ_LAUNCH_AUTO_APPROVE".into(), "1".into())]),
                &LaunchReminders::default(),
            )
            .unwrap();
            (
                (
                    process.provider_argv,
                    process.env.get("RIMZ_LAUNCH_AUTO_APPROVE").cloned(),
                    process.unset.contains("RIMZ_LAUNCH_AUTO_APPROVE"),
                ),
                (
                    argv.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                    auto.then(|| "1".to_owned()),
                    !auto,
                ),
            )
        })
        .unzip();
    assert_eq!(actual, expected);
}

#[test]
fn process_compiler_translates_opencode_mini_auto_approve_while_keeping_mode() {
    use crate::agents::PermissionMode::AutoApprove;

    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/mini_aa.md"),
        "---\ndescription: OpenCode mini auto-approve\nharness: opencode-mini\nmode: auto-approve\n---\nWork.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let cell = crate::harness::spec::profile_cell("mini_aa", &machine.agents.profiles).unwrap();
    assert_eq!(cell.launch.mode, Some(AutoApprove));
    assert_eq!(cell.args, ["mini", "--auto"]);

    let mut req = team_request("opencode");
    req.action = ExecAction::Launch {
        prompt: None,
        extra_args: cell.args.clone(),
    };
    req.identity.params.mode = cell.launch.mode;
    let process = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &req,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders::default(),
    )
    .unwrap();
    assert_eq!(process.provider_argv, ["opencode", "mini", "--standalone"]);
    assert_eq!(
        process
            .env
            .get("RIMZ_LAUNCH_AUTO_APPROVE")
            .map(String::as_str),
        Some("1")
    );
    assert!(!process.unset.contains("RIMZ_LAUNCH_AUTO_APPROVE"));
    assert_eq!(req.identity.params.mode, Some(AutoApprove));
}

#[test]
fn process_compiler_clears_auto_approve_for_other_providers() {
    let project = tempfile::tempdir().unwrap();
    let actual: Vec<_> = ["pi", "claude"]
        .into_iter()
        .map(|kind| {
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &team_request(kind),
                project.path(),
                &BTreeMap::from([("RIMZ_LAUNCH_AUTO_APPROVE".into(), "1".into())]),
                &LaunchReminders::default(),
            )
            .unwrap();
            (
                process.env.get("RIMZ_LAUNCH_AUTO_APPROVE").cloned(),
                process.unset.contains("RIMZ_LAUNCH_AUTO_APPROVE"),
            )
        })
        .collect();
    assert_eq!(actual, [(None, true), (None, true)]);
}

#[test]
fn process_compiler_carries_reminders_in_extension_env_off_argv() {
    let project = tempfile::tempdir().expect("project");
    let team = team();
    for kind in ["pi", "opencode"] {
        let invocation = team_request(kind);
        let reminders = LaunchReminders {
            team: Some(team.clone()),
            sandbox: true,
            files: temp_files("/tmp", false),
            ..LaunchReminders::default()
        };
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &reminders,
        )
        .expect("process");
        let reminder =
            crate::harness::launch_reminders::render(&invocation, &reminders, project.path(), None);
        assert!(reminder.contains("- tmp: /tmp (`$TMPDIR`)"), "{kind}");
        assert_eq!(process.env[ENV_LAUNCH_REMINDERS], reminder, "{kind}");
        assert!(
            process
                .provider_argv
                .iter()
                .all(|arg| !arg.contains("system_reminder")),
            "{kind}: reminder leaked into argv"
        );

        let bare = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &BTreeMap::new(),
            &LaunchReminders {
                model: false,
                files: temp_files("/tmp", false),
                ..LaunchReminders::default()
            },
        )
        .expect("process without reminders");
        assert!(bare.reminder.contains("- tmp: /tmp"), "{kind}");
        assert_eq!(bare.env[ENV_LAUNCH_REMINDERS], bare.reminder, "{kind}");
    }
}

#[test]
fn process_compiler_merges_subagent_reminder_into_existing_append_flag() {
    let project = tempfile::tempdir().expect("project");
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: Some("inspect".to_owned()),
            extra_args: vec!["--append-system-prompt=existing guidance".to_owned()],
        },
    );
    invocation.subagent = true;

    let child = compile_agent_process(project.path(), &invocation, project.path(), None)
        .expect("subagent process");
    let matcher =
        crate::agents::PresetArgMatcher::TextFlag(vec!["--append-system-prompt".to_owned()]);
    let occurrences = matcher.occurrences(&child.provider_argv);

    assert_eq!(occurrences.len(), 1, "{:?}", child.provider_argv);
    assert_eq!(
        occurrences[0].value,
        format!("existing guidance\n\n{}", child_reminder())
    );
}

#[test]
fn process_compiler_merges_codex_reminder_by_config_key() {
    let project = tempfile::tempdir().expect("project");
    for developer_args in [
        vec![
            "-c".to_owned(),
            "developer_instructions=existing".to_owned(),
        ],
        vec![
            "--config".to_owned(),
            "developer_instructions=\"existing\"".to_owned(),
        ],
        vec!["-c=developer_instructions=\"existing\"".to_owned()],
    ] {
        let mut profile_args = vec![
            "-c".to_owned(),
            "agents.enabled=true".to_owned(),
            "-c".to_owned(),
            "features.multi_agent_v2=true".to_owned(),
            "-c".to_owned(),
            "network_access=\"enabled\"".to_owned(),
        ];
        profile_args.extend(developer_args.clone());
        let mut invocation = request(
            "codex",
            ExecAction::Launch {
                prompt: Some("inspect".to_owned()),
                extra_args: profile_args,
            },
        );
        invocation.subagent = true;

        let child = compile_agent_process(project.path(), &invocation, project.path(), None)
            .expect("codex subagent process");
        let matcher = crate::agents::PresetArgMatcher::ConfigKey {
            flags: vec!["-c".to_owned(), "--config".to_owned()],
            key: "developer_instructions".to_owned(),
        };
        let occurrences = matcher.occurrences(&child.provider_argv);

        assert_eq!(occurrences.len(), 1);
        assert_eq!(
            parse_toml_string_or_raw(&occurrences[0].value),
            format!("existing\n\n{}", child_reminder())
        );
        assert!(
            child
                .provider_argv
                .windows(2)
                .any(|args| args == ["-c", "agents.enabled=false"])
        );
        assert!(
            child
                .provider_argv
                .windows(2)
                .any(|args| args == ["-c", "network_access=\"enabled\""])
        );
        assert_eq!(
            child
                .provider_argv
                .iter()
                .any(|arg| arg.starts_with("-c=developer_instructions=")),
            developer_args.len() == 1
        );
    }
}

#[test]
fn opencode_prompt_and_delegation_merge_the_composed_config_over_inherited_config() {
    let project = tempfile::tempdir().unwrap();
    let mut invocation = request(
        "opencode",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.subagent = true;
    let mut actual = Vec::new();
    for composed in [None, Some(r#"{"theme":"composed","plugins":["custom"]}"#)] {
        let extra = composed
            .map(|value| env(&[("OPENCODE_CONFIG_CONTENT", value)]))
            .unwrap_or_default();
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &extra,
            &LaunchReminders {
                system_prompt_file: Some("/runtime/prompt.md".into()),
                settings: Some((
                    project.path().into(),
                    env(&[(
                        "OPENCODE_CONFIG_CONTENT",
                        r#"{"theme":"inherited","permissions":["keep"]}"#,
                    )]),
                )),
                ..Default::default()
            },
        )
        .unwrap();
        actual.push(
            serde_json::from_str::<serde_json::Value>(&process.env["OPENCODE_CONFIG_CONTENT"])
                .unwrap(),
        );
    }
    assert_eq!(
        actual,
        [
            serde_json::json!({"theme":"inherited","permissions":["keep"],
            "plugins":["-opencode.tool.subagent"],
            "agents":{"build":{"system":"{file:/runtime/prompt.md}"}}}),
            serde_json::json!({"theme":"composed","plugins":["custom","-opencode.tool.subagent"],
            "agents":{"build":{"system":"{file:/runtime/prompt.md}"}}}),
        ]
    );
}

#[test]
fn opencode_delegation_uses_composed_config_over_inherited_config() {
    use crate::harness::subagent_policy::{SubagentCatalog, SubagentProfile};

    let project = tempfile::tempdir().unwrap();
    let catalog = SubagentCatalog::Available(vec![SubagentProfile {
        name: "explorer".into(),
        key: "explorer".into(),
        agent: Some("opencode".into()),
        model: None,
        effort: None,
        description: None,
    }]);
    let mut actual = Vec::new();
    for subagent in [false, true] {
        for composed in [None, Some(r#"{"theme":"composed","plugins":["custom"]}"#)] {
            let mut invocation = request(
                "opencode",
                ExecAction::Launch {
                    prompt: None,
                    extra_args: Vec::new(),
                },
            );
            invocation.subagent = subagent;
            let extra = composed
                .map(|value| env(&[("OPENCODE_CONFIG_CONTENT", value)]))
                .unwrap_or_default();
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &invocation,
                project.path(),
                &extra,
                &LaunchReminders {
                    subagent_catalog: Some(catalog.clone()),
                    settings: Some((
                        project.path().into(),
                        env(&[(
                            "OPENCODE_CONFIG_CONTENT",
                            r#"{"theme":"inherited","permissions":["keep"]}"#,
                        )]),
                    )),
                    ..Default::default()
                },
            )
            .unwrap();
            actual.push(
                serde_json::from_str::<serde_json::Value>(&process.env["OPENCODE_CONFIG_CONTENT"])
                    .unwrap(),
            );
        }
    }
    let inherited = serde_json::json!({
        "theme": "inherited", "permissions": ["keep"], "plugins": ["-opencode.tool.subagent"]
    });
    let composed =
        serde_json::json!({"theme":"composed","plugins":["custom","-opencode.tool.subagent"]});
    assert_eq!(
        actual,
        [inherited.clone(), composed.clone(), inherited, composed]
    );
}

#[test]
fn opencode_tabs_are_hidden_on_every_launch_action_with_or_without_delegation() {
    let project = tempfile::tempdir().unwrap();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for action in [
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        ExecAction::Resume {
            session_id: "ses_123".into(),
            extra_args: Vec::new(),
        },
    ] {
        for subagent in [false, true] {
            let mut invocation = request("opencode", action.clone());
            invocation.subagent = subagent;
            let process = compile_agent_process_with_extra_env(
                None,
                project.path(),
                &invocation,
                project.path(),
                &BTreeMap::new(),
                &LaunchReminders {
                    settings: Some((project.path().into(), BTreeMap::new())),
                    ..Default::default()
                },
            )
            .unwrap();
            actual.push((
                process
                    .env
                    .get("OPENCODE_CLI_CONFIG_CONTENT")
                    .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap()),
                process
                    .env
                    .get("OPENCODE_CONFIG_CONTENT")
                    .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap()),
            ));
            expected.push((
                Some(serde_json::json!({"tabs":{"mode":"off"}})),
                subagent.then(|| serde_json::json!({"plugins":["-opencode.tool.subagent"]})),
            ));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn opencode_tabs_use_composed_cli_config_over_inherited_config() {
    let project = tempfile::tempdir().unwrap();
    let invocation = request(
        "opencode",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let mut actual = Vec::new();
    for composed in [None, Some(r#"{"theme":"composed","tabs":{"mode":"auto"}}"#)] {
        let extra = composed
            .map(|raw| env(&[("OPENCODE_CLI_CONFIG_CONTENT", raw)]))
            .unwrap_or_default();
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &extra,
            &LaunchReminders {
                settings: Some((
                    project.path().into(),
                    env(&[(
                        "OPENCODE_CLI_CONFIG_CONTENT",
                        r#"{"theme":"inherited","tabs":{"mode":"on","layout":"vertical"}}"#,
                    )]),
                )),
                ..Default::default()
            },
        )
        .unwrap();
        actual.push(
            process
                .env
                .get("OPENCODE_CLI_CONFIG_CONTENT")
                .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap()),
        );
    }
    assert_eq!(
        actual,
        [
            Some(
                serde_json::json!({"theme":"inherited","tabs":{"mode":"off","layout":"vertical"}})
            ),
            Some(serde_json::json!({"theme":"composed","tabs":{"mode":"off"}})),
        ]
    );
}

#[test]
fn process_compiler_disables_opencode_native_subagents() {
    let project = tempfile::tempdir().expect("project");
    let mut invocation = request(
        "opencode",
        ExecAction::Launch {
            prompt: Some("inspect".to_owned()),
            extra_args: Vec::new(),
        },
    );
    invocation.subagent = true;

    let process = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &invocation,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            settings: Some((project.path().into(), BTreeMap::new())),
            ..Default::default()
        },
    )
    .expect("subagent process");

    // OpenCode's TUI drops arguments after `--`; the task must ride `--prompt`.
    assert!(
        process
            .provider_argv
            .ends_with(&["--prompt".to_owned(), "inspect".to_owned()])
    );
    assert!(!process.provider_argv.iter().any(|arg| arg == "--"));
    assert_eq!(
        process
            .env
            .get("OPENCODE_CONFIG_CONTENT")
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok()),
        Some(serde_json::json!({ "plugins": ["-opencode.tool.subagent"] }))
    );
    assert!(
        process
            .provider_argv
            .iter()
            .any(|arg| arg == "--standalone")
    );
}

#[test]
fn launch_environment_precedence_is_project_adapter_then_identity() {
    let adapter = crate::agents::find_definition("copilot").expect("copilot");
    let params = crate::agents::LaunchParams {
        team: Some("identity".to_owned()),
        ..Default::default()
    };
    let mut invocation = request(
        "copilot",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.identity.params = params;
    let project = env(&[
        (
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT",
            "project",
        ),
        (crate::harness::launch::ENV_TEAM, "project"),
        ("RIMZ_SHARED_TEST_KEY", "project"),
        ("RIMZ_PROJECT_ONLY", "project"),
    ]);
    let definition = env(&[
        (
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT",
            "definition",
        ),
        (crate::harness::launch::ENV_TEAM, "definition"),
        ("RIMZ_SHARED_TEST_KEY", "definition"),
        ("RIMZ_DEFINITION_ONLY", "definition"),
    ]);

    let composed = compose_agent_env(project, &definition, adapter, &invocation, &BTreeMap::new())
        .expect("launch env");

    assert_eq!(composed["RIMZ_PROJECT_ONLY"], "project");
    assert_eq!(composed["RIMZ_SHARED_TEST_KEY"], "definition");
    assert_eq!(composed["RIMZ_DEFINITION_ONLY"], "definition");
    assert_eq!(
        composed["OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT"],
        "false"
    );
    assert_eq!(composed[crate::harness::launch::ENV_TEAM], "identity");
}

#[test]
fn process_compiler_names_invalid_environment_key() {
    let adapter = crate::agents::find_definition("codex").expect("codex");
    let invocation = request(
        "codex",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );

    let err = compose_agent_env(
        env(&[("-BROKEN", "value")]),
        &BTreeMap::new(),
        adapter,
        &invocation,
        &BTreeMap::new(),
    )
    .expect_err("invalid key");

    assert_eq!(
        err.to_string(),
        "agent `codex` launch env key `-BROKEN` is invalid; environment variable names must be non-empty, cannot contain `=`, and cannot start with `-`"
    );

    let def_err = compose_agent_env(
        BTreeMap::new(),
        &env(&[("BAD=KEY", "value")]),
        adapter,
        &invocation,
        &BTreeMap::new(),
    )
    .expect_err("invalid definition key");

    assert_eq!(
        def_err.to_string(),
        "agent `codex` launch env key `BAD=KEY` is invalid; environment variable names must be non-empty, cannot contain `=`, and cannot start with `-`"
    );
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

#[test]
fn exec_wire_round_trips_maximal_launch_identity() {
    let extra_args = argv(&["--dangerously-skip-permissions"]);
    let params = crate::agents::LaunchParams {
        profile: Some("planner".to_owned()),
        mode: Some(crate::agents::PermissionMode::Yolo),
        role: Some("coder".to_owned()),
        team: Some("forge".to_owned()),
        launch_group: Some("launch_group_1".to_owned()),
        launch_ordinal: Some(2),
        model: Some("opus".to_owned()),
        effort: Some("high".to_owned()),
        budget: Some("$12.50/day".to_owned()),
        kind_ordinal: Some(99),
        ..crate::agents::LaunchParams::default()
    };
    let invocation = ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("claude"),
        action: ExecAction::Launch {
            prompt: Some("fix it".to_owned()),
            extra_args,
        },
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: Some(vec!["merge".parse().unwrap(), "rebase".parse().unwrap()]),
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        provider_account: ProviderAccountState::Unbound,
        run_id: Some(
            "run_0123456789abcdef0123456789abcdef"
                .parse()
                .expect("run id"),
        ),
        worktree_path: Some(PathBuf::from("/repo/worktree")),
        close_pane_on_exit: true,
        exit_on_run_completion: true,
        subagent: true,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity {
            row_key: None,
            resume_model_override: false,
            name: Some("swift-otter".to_owned()),
            name_explicit: true,
            launch_id: Some("launch_123".to_owned()),
            params,
        },
    };

    let (argv, decoded) = round_trip(&invocation);
    assert_eq!(
        &argv[..6],
        [
            "/bin/rimz",
            "agents",
            "exec",
            "claude",
            "--worktree-path",
            "/repo/worktree"
        ]
    );
    assert_eq!(argv[6], "--request-file");
    assert_eq!(decoded.identity.params.kind_ordinal, None);
    let mut expected = invocation;
    expected.identity.params.kind_ordinal = None;
    assert_eq!(decoded, expected);
    for removed in ["--agent-name", "--launch-id", "--prompt", "--agent-profile"] {
        assert!(!argv.iter().any(|arg| arg == removed));
    }
}

#[test]
fn exec_wire_preserves_a_resume_follow_up_message() {
    let request = request(
        "codex",
        ExecAction::Resume {
            session_id: "child".into(),
            extra_args: vec![],
        },
    );
    let mut wire = serde_json::to_value(&request).unwrap();
    assert!(wire.get("follow_up_message").is_none());
    wire["follow_up_message"] = serde_json::to_value(crate::ids::MessageId::new()).unwrap();
    let request: ExecRequest = serde_json::from_value(wire.clone()).unwrap();
    let (_, decoded) = round_trip(&request);
    assert_eq!(
        serde_json::to_value(decoded).unwrap(),
        wire,
        "the exec wire must retain its follow-up id"
    );
}

#[test]
fn exec_wire_round_trips_resume_and_fork() {
    let extra_args = argv(&["--dangerously-skip-permissions"]);
    let params = crate::agents::LaunchParams {
        profile: Some("planner".to_owned()),
        role: Some("coder".to_owned()),
        team: Some("forge".to_owned()),
        launch_group: Some("launch_group_1".to_owned()),
        launch_ordinal: Some(2),
        ..Default::default()
    };
    for action in [
        ExecAction::Resume {
            session_id: "resume-1".to_owned(),
            extra_args: extra_args.clone(),
        },
        ExecAction::Fork {
            session_id: "fork-1".to_owned(),
            extra_args: extra_args.clone(),
        },
    ] {
        let mut invocation = request("claude", action);
        invocation.close_pane_on_exit = true;
        invocation.identity = ExecIdentity {
            name: Some("swift-otter".to_owned()),
            params: params.clone(),
            ..ExecIdentity::default()
        };
        let (argv, decoded) = round_trip(&invocation);
        assert_eq!(argv[..4], ["/bin/rimz", "agents", "exec", "claude"]);
        assert_eq!(decoded, invocation);
    }
}

#[test]
fn exec_wire_defaults_missing_skill_tool_flag_and_round_trips_true() {
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let legacy = serde_json::to_value(&request).unwrap();
    assert!(legacy.get("no_skill_tool").is_none());
    assert!(
        !decode_exec_request("claude", None, &legacy.to_string())
            .unwrap()
            .no_skill_tool
    );
    request.no_skill_tool = true;
    let payload = serde_json::to_value(&request).unwrap();
    let decoded = decode_exec_request("claude", None, &payload.to_string()).unwrap();
    assert_eq!(
        (payload.get("no_skill_tool"), decoded),
        (Some(&serde_json::json!(true)), request)
    );
}

const SAMPLE_HOLD_REQUEST_18C9787075: &str = r#"{"workspace_id":"ws_0123456789abcdef01234567","session_name":"room","project_root":"/tmp/proj","kind":"claude","agent_id":"sess-1","launch_id":"launch_1","name":"otter","handle":"perf","epoch":1,"cwd":"/tmp/proj","entered_worktree":"/tmp/wt","close_pane_on_exit":true,"attach_on_start":false,"wake_error":"auth expired","frozen_at":"2026-12-20T09:00:00Z","unloaded_at":"2026-12-20T09:05:00Z","reclaimed_bytes":2048}"#;

const SAMPLE_HOLD_REQUEST_FROZEN_ONLY_18C9787075: &str = r#"{"workspace_id":"ws_0123456789abcdef01234567","session_name":"room","project_root":"/tmp/proj","kind":"claude","agent_id":"sess-2","close_pane_on_exit":false,"attach_on_start":true,"frozen_at":"2026-12-20T09:00:00Z","reclaimed_bytes":1024}"#;

const SAMPLE_EXEC_REQUEST_UNLOAD_WAKE_18C9787075: &str = r#"{"kind":"claude","action":{"action":"resume","session_id":"sess-1","extra_args":[]},"system_prompt_file":null,"provider_account":{"state":"unbound"},"run_id":null,"worktree_path":"/tmp/wt","close_pane_on_exit":true,"exit_on_run_completion":false,"subagent":false,"no_continue":true,"unload_wake":{"frozen_at":"2026-12-20T09:00:00Z","unloaded_at":"2026-12-20T09:05:00Z","reclaimed_bytes":2048,"entered_worktree":"/tmp/wt","close_pane_on_exit":true},"identity":{"name":"otter","name_explicit":false,"launch_id":"launch_1","params":{}}}"#;

#[test]
fn decodes_18c9787075_hold_request_and_exec_wake_samples() {
    let t_early: jiff::Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let t_late: jiff::Timestamp = "2026-12-20T09:05:00Z".parse().unwrap();
    let workspace_id: crate::ids::WorkspaceId = "ws_0123456789abcdef01234567".parse().unwrap();

    let decoded_hold: HibernateHoldRequest =
        serde_json::from_str(SAMPLE_HOLD_REQUEST_18C9787075).unwrap();
    assert_eq!(
        decoded_hold,
        HibernateHoldRequest {
            workspace_id: workspace_id.clone(),
            session_name: "room".into(),
            project_root: PathBuf::from("/tmp/proj"),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-1".into(),
            launch_id: Some("launch_1".into()),
            name: Some("otter".into()),
            handle: Some("perf".into()),
            epoch: Some(1),
            cwd: Some(PathBuf::from("/tmp/proj")),
            entered_worktree: Some(PathBuf::from("/tmp/wt")),
            close_pane_on_exit: true,
            attach_on_start: false,
            wake_error: Some("auth expired".into()),
            wake_retry: None,
            restart: None,
            since: Some(t_late),
            reclaimed_bytes: 2048,
        }
    );

    let decoded_fallback: HibernateHoldRequest =
        serde_json::from_str(SAMPLE_HOLD_REQUEST_FROZEN_ONLY_18C9787075).unwrap();
    assert_eq!(
        decoded_fallback,
        HibernateHoldRequest {
            workspace_id,
            session_name: "room".into(),
            project_root: PathBuf::from("/tmp/proj"),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-2".into(),
            launch_id: None,
            name: None,
            handle: None,
            epoch: None,
            cwd: None,
            entered_worktree: None,
            close_pane_on_exit: false,
            attach_on_start: true,
            wake_error: None,
            wake_retry: None,
            restart: None,
            since: Some(t_early),
            reclaimed_bytes: 1024,
        }
    );

    let decoded_exec = decode_exec_request(
        "claude",
        Some(Path::new("/tmp/wt")),
        SAMPLE_EXEC_REQUEST_UNLOAD_WAKE_18C9787075,
    )
    .unwrap();
    assert_eq!(
        decoded_exec.hibernate_wake,
        Some(HibernateWakeContext {
            since: t_late,
            reclaimed_bytes: 2048,
            entered_worktree: Some(PathBuf::from("/tmp/wt")),
            close_pane_on_exit: true,
            wake_retry: None,
            restart: None,
            session: None,
            automatic: false,
        })
    );
}

#[test]
fn hibernate_hold_argv_writes_request_file_and_targets_agents_exec() {
    let dir = tempfile::tempdir().unwrap();
    let id = crate::ids::WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let request = HibernateHoldRequest {
        workspace_id: id,
        session_name: "room".into(),
        project_root: dir.path().to_path_buf(),
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "sess-1".into(),
        launch_id: Some("launch_1".into()),
        name: Some("otter".into()),
        handle: Some("perf".into()),
        epoch: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        entered_worktree: None,
        close_pane_on_exit: false,
        attach_on_start: true,
        wake_error: Some("auth expired".into()),
        wake_retry: None,
        restart: None,
        since: Some(jiff::Timestamp::UNIX_EPOCH),
        reclaimed_bytes: 2048,
    };
    let argv = hibernate_hold_argv(Path::new("/bin/rimz"), &runtime, &request).unwrap();
    assert_eq!(
        &argv[..5],
        ["/bin/rimz", "agents", "exec", "claude", "--hibernate-hold"]
    );
    let path = Path::new(&argv[5]);
    assert!(path.is_file(), "hold request artifact must exist on disk");
    let decoded: HibernateHoldRequest =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(decoded, request);

    let mut legacy: serde_json::Value = serde_json::to_value(&request).unwrap();
    legacy.as_object_mut().unwrap().remove("handle");
    let legacy_decoded: HibernateHoldRequest = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy_decoded.handle, None);
    let reserialized = serde_json::to_value(&legacy_decoded).unwrap();
    assert!(
        reserialized.get("handle").is_none(),
        "absent handle must be omitted from serialized hold requests"
    );
}

#[test]
fn exec_wire_defaults_missing_seat_consensus_skill_and_round_trips_true() {
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let legacy = serde_json::to_value(&request).unwrap();
    assert!(legacy.get("seat_consensus_skill").is_none());
    assert!(
        !decode_exec_request("claude", None, &legacy.to_string())
            .unwrap()
            .seat_consensus_skill
    );
    request.seat_consensus_skill = true;
    let payload = serde_json::to_value(&request).unwrap();
    let decoded = decode_exec_request("claude", None, &payload.to_string()).unwrap();
    assert_eq!(
        (payload.get("seat_consensus_skill"), decoded),
        (Some(&serde_json::json!(true)), request)
    );
}

#[test]
fn exec_wire_omits_an_absent_grant_and_round_trips_one() {
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let legacy = serde_json::to_value(&request).unwrap();
    assert!(legacy.get("rimz_capabilities").is_none());
    request.rimz_capabilities = Some(vec![
        "rimz-lsp:deferred".parse().unwrap(),
        "rimz-message".parse().unwrap(),
    ]);
    let payload = serde_json::to_value(&request).unwrap();
    let decoded = decode_exec_request("claude", None, &payload.to_string()).unwrap();
    assert_eq!(
        (payload.get("rimz_capabilities"), decoded),
        (
            Some(&serde_json::json!(["rimz-lsp:deferred", "rimz-message"])),
            request
        )
    );
}

#[test]
fn unlisted_capabilities_in_legacy_grant_do_not_make_skills_callable() {
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.rimz_capabilities = Some(vec![
        "rimz-blackboard".parse().unwrap(),
        "rimz-submit".parse().unwrap(),
        "rimz-lsp".parse().unwrap(),
    ]);
    assert!(request.skill_callable(&[], "rimz-lsp"));
    assert!(!request.skill_callable(&[], "rimz-blackboard"));
    assert!(!request.skill_callable(&[], "rimz-submit"));
}

#[test]
fn exec_wire_defaults_missing_skills_and_rejects_duplicates() {
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let mut payload = serde_json::to_value(&request).unwrap();
    assert!(payload.get("skills").is_none());
    assert!(
        decode_exec_request("claude", None, &payload.to_string())
            .unwrap()
            .skills
            .is_none()
    );
    payload["skills"] = serde_json::json!([]);
    let empty = decode_exec_request("claude", None, &payload.to_string()).unwrap();
    assert_eq!(empty.skills, Some(Vec::new()));
    assert_eq!(
        serde_json::to_value(&empty).unwrap()["skills"],
        serde_json::json!([])
    );
    payload["skills"] = serde_json::json!(["merge", "merge"]);
    assert!(
        decode_exec_request("claude", None, &payload.to_string())
            .unwrap_err()
            .to_string()
            .contains("duplicate skill name `merge`")
    );
    request.skills = Some(vec!["merge".parse().unwrap(), "merge".parse().unwrap()]);
    assert!(matches!(
        exec_argv(
            Path::new("/bin/rimz"),
            &runtime(Path::new("/tmp/unused")),
            &request
        ),
        Err(ExecWireErr::Skills(
            crate::config::SkillListErr::DuplicateName(_)
        ))
    ));
}

#[test]
fn allowed_tools_exec_wire_defaults_and_revalidates() {
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let mut payload = serde_json::to_value(&request).unwrap();
    assert!(payload.get("allowed_tools").is_none());
    assert!(
        decode_exec_request("claude", None, &payload.to_string())
            .unwrap()
            .allowed_tools
            .is_none()
    );
    payload["allowed_tools"] = serde_json::json!(["Bash(git *"]);
    assert!(decode_exec_request("claude", None, &payload.to_string()).is_err());
    for rules in [
        serde_json::json!([]),
        serde_json::json!(["Bash(git *)", "Read"]),
    ] {
        payload["allowed_tools"] = rules.clone();
        let decoded = decode_exec_request("claude", None, &payload.to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(decoded).unwrap()["allowed_tools"],
            rules
        );
    }
}

#[test]
fn exec_identity_env_maps_identity_fields() {
    let params = crate::agents::LaunchParams {
        profile: Some("planner".to_owned()),
        role: Some("coder".to_owned()),
        team: Some("forge".to_owned()),
        launch_group: Some("launch_group_1".to_owned()),
        launch_ordinal: Some(2),
        model: Some("opus".to_owned()),
        effort: Some("high".to_owned()),
        budget: Some("$12.50/day".to_owned()),
        epoch: Some(3),
        ..Default::default()
    };
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.run_id = Some(
        "run_0123456789abcdef0123456789abcdef"
            .parse()
            .expect("run id"),
    );
    invocation.identity = ExecIdentity {
        name: Some("swift-otter".to_owned()),
        launch_id: Some("launch_swift_otter".to_owned()),
        params,
        ..ExecIdentity::default()
    };

    assert_eq!(
        exec_identity_env(&invocation),
        BTreeMap::from([
            (
                crate::harness::launch::ENV_AGENT_KIND.to_owned(),
                "claude".to_owned()
            ),
            (
                crate::harness::launch::ENV_AGENT_ID.to_owned(),
                "launch_swift_otter".to_owned()
            ),
            (
                crate::harness::launch::ENV_RUN_ID.to_owned(),
                "run_0123456789abcdef0123456789abcdef".to_owned()
            ),
            (
                crate::harness::launch::ENV_AGENT_NAME.to_owned(),
                "swift-otter".to_owned(),
            ),
            (
                crate::harness::launch::ENV_AGENT_PROFILE.to_owned(),
                "planner".to_owned(),
            ),
            (
                crate::harness::launch::ENV_AGENT_ROLE.to_owned(),
                "coder".to_owned()
            ),
            (
                crate::harness::launch::ENV_TEAM.to_owned(),
                "forge".to_owned()
            ),
            (
                crate::harness::launch::ENV_LAUNCH_GROUP.to_owned(),
                "launch_group_1".to_owned(),
            ),
            (
                crate::harness::launch::ENV_LAUNCH_ORDINAL.to_owned(),
                "2".to_owned()
            ),
            (
                crate::harness::launch::ENV_AGENT_MODEL.to_owned(),
                "opus".to_owned()
            ),
            (
                crate::harness::launch::ENV_AGENT_EFFORT.to_owned(),
                "high".to_owned()
            ),
            (
                crate::harness::launch::ENV_AGENT_BUDGET.to_owned(),
                "$12.50/day".to_owned()
            ),
            (
                crate::harness::launch::ENV_AGENT_EPOCH.to_owned(),
                "3".to_owned()
            ),
        ])
    );
    assert!(!exec_identity_env(&invocation).contains_key("RIMZ_AGENT_MODE"));

    invocation.identity.launch_id = None;
    assert_eq!(
        exec_identity_env(&invocation)
            .get(crate::harness::launch::ENV_AGENT_ID)
            .map(String::as_str),
        Some(""),
        "missing ids overwrite rather than inherit an ambient caller id"
    );
}

#[test]
fn exec_identity_env_round_trips_launch_params() {
    let params = crate::agents::LaunchParams {
        profile: Some("planner".to_owned()),
        role: Some("coder".to_owned()),
        team: Some("forge".to_owned()),
        launch_group: Some("launch_group_1".to_owned()),
        launch_ordinal: Some(2),
        model: Some("opus".to_owned()),
        effort: Some("high".to_owned()),
        budget: Some("$12.50/day".to_owned()),
        epoch: Some(3),
        ..Default::default()
    };
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.identity.params = params.clone();
    let env = exec_identity_env(&invocation);

    let mut decoded = crate::agents::LaunchParams::default();
    let mut read = Vec::new();
    fill_launch_identity_env(&mut decoded, |var| {
        read.push(var);
        env.get(var).cloned()
    });
    fill_launch_identity_env(&mut decoded, |var| {
        panic!("populated field {var} must not be re-read")
    });

    assert_eq!(decoded, params);
    read.sort_unstable();
    let mut expected = vec![
        ENV_AGENT_ROLE,
        ENV_TEAM,
        ENV_LAUNCH_GROUP,
        ENV_LAUNCH_ORDINAL,
        ENV_AGENT_PROFILE,
        ENV_AGENT_MODEL,
        ENV_AGENT_EFFORT,
        ENV_AGENT_BUDGET,
        ENV_AGENT_EPOCH,
    ];
    expected.sort_unstable();
    assert_eq!(read, expected);
}

/// A launch with no epoch, a child of a swapped agent included, overwrites
/// its caller's epoch with 0, which reads back as no epoch (R-stamp-2, T11).
#[test]
fn a_launch_without_an_epoch_writes_epoch_zero_over_its_callers() {
    let invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let env = exec_identity_env(&invocation);
    assert_eq!(env.get(ENV_AGENT_EPOCH).map(String::as_str), Some("0"));

    let mut decoded = crate::agents::LaunchParams::default();
    fill_launch_identity_env(&mut decoded, |var| env.get(var).cloned());
    assert_eq!(decoded.epoch, None, "epoch 0 is the unstamped epoch");
}

#[test]
fn exec_wire_rejects_launch_id_without_a_name() {
    let mut invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    invocation.identity.launch_id = Some("launch_orphan".to_owned());

    assert_eq!(
        exec_argv(
            Path::new("/bin/rimz"),
            &runtime(Path::new("/tmp/unused")),
            &invocation
        )
        .expect_err("orphan launch id")
        .to_string(),
        "--launch-id requires --agent-name"
    );
}

fn provider_binding(key: &str) -> crate::agents::ProviderAccountBinding {
    crate::agents::ProviderAccountBinding::decode(&format!(
        r#"{{"scope":{{"kind":"sub_provider","provider":"alibaba","variant":"international"}},"account_key":"{key}"}}"#
    ))
    .expect("provider binding")
}

#[test]
fn exec_wire_rejects_malformed_and_mismatched_envelopes() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    let mut missing_run = request(
        "codex",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    missing_run.exit_on_run_completion = true;
    assert_eq!(
        exec_argv(Path::new("/bin/rimz"), &runtime, &missing_run)
            .expect_err("run id required")
            .to_string(),
        "--exit-on-run-completion requires --run-id"
    );

    let input = request(
        "codex",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let argv = exec_argv(Path::new("/bin/rimz"), &runtime, &input).expect("argv");
    let path = Path::new(argv.last().expect("request path"));
    let decode = |kind: &str, worktree: Option<&Path>| {
        decode_exec_request(kind, worktree, &std::fs::read_to_string(path).unwrap())
    };
    assert!(matches!(
        decode("claude", None),
        Err(ExecWireErr::KindMismatch { .. })
    ));
    assert!(matches!(
        decode("codex", Some(Path::new("/other"))),
        Err(ExecWireErr::WorktreeMismatch)
    ));

    let mut value = serde_json::to_value(&input).expect("request value");
    value
        .as_object_mut()
        .expect("request serializes as an object")
        .remove("subagent");
    std::fs::write(path, value.to_string()).unwrap();
    let decoded = decode("codex", None).expect("legacy request payload");
    assert!(!decoded.subagent);

    value["action"]["prompt"] = serde_json::json!("legacy inline\nprompt");
    std::fs::write(path, value.to_string()).unwrap();
    let decoded = decode("codex", None).expect("inline prompt");
    assert!(
        matches!(decoded.action, ExecAction::Launch { prompt: Some(ref prompt), .. } if prompt == "legacy inline\nprompt")
    );

    value["provider_account"] = serde_json::json!({ "state": "finalized" });
    std::fs::write(path, value.to_string()).unwrap();
    let err = decode("codex", None).expect_err("finalized binding required");
    assert!(
        err.to_string()
            .contains("finalized provider-account launch is missing its expected binding"),
        "{err}"
    );
}

#[test]
fn provider_account_stage_validates_and_reenters_once() {
    let project = tempfile::tempdir().expect("project");
    let runtime = runtime(project.path());
    let binding = provider_binding("owner");
    for (kind, action) in [
        (
            "codex",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        ),
        (
            "qwen",
            ExecAction::Resume {
                session_id: "sess-1".to_owned(),
                extra_args: Vec::new(),
            },
        ),
        (
            "qwen",
            ExecAction::Fork {
                session_id: "sess-1".to_owned(),
                extra_args: Vec::new(),
            },
        ),
    ] {
        let mut input = request(kind, action);
        input.provider_account = ProviderAccountState::Pending {
            binding: binding.clone(),
        };
        let err = compile_agent_process_stage_with_extra_env(
            project.path(),
            &input,
            project.path(),
            Path::new("/bin/rimz"),
            &runtime,
            &BTreeMap::new(),
            &LaunchReminders::default(),
        )
        .expect_err("binding scope");
        assert_eq!(
            err.to_string(),
            "provider-account binding applies only to fresh managed Qwen launches"
        );
    }

    let mut pending = request(
        "qwen",
        ExecAction::Launch {
            prompt: Some("reentry prompt".to_owned()),
            extra_args: Vec::new(),
        },
    );
    pending.provider_account = ProviderAccountState::Pending {
        binding: binding.clone(),
    };
    let stage = compile_agent_process_stage_with_extra_env(
        project.path(),
        &pending,
        project.path(),
        Path::new("/bin/rimz"),
        &runtime,
        &BTreeMap::new(),
        &LaunchReminders::default(),
    )
    .expect("pending stage");
    let AgentProcessStage::LoginShellReentry {
        argv,
        prompt_artifacts,
        ..
    } = stage
    else {
        panic!("pending binding must re-enter");
    };
    assert!(!argv.iter().any(|arg| arg == "session-step"));
    assert_eq!(
        prompt_artifacts.last().unwrap().path.to_str(),
        argv.last().map(String::as_str)
    );
    for artifact in &prompt_artifacts {
        assert!(!artifact.path.exists());
        write_prompt_artifact(artifact).expect("apply reentry artifact");
    }
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .expect("reentry path");
    let payload = std::fs::read_to_string(payload).unwrap();
    let finalized = decode_exec_request("qwen", None, &payload).expect("finalized request");
    assert_eq!(finalized.action, pending.action);
    let initial = exec_argv(Path::new("/bin/rimz"), &runtime, &pending).expect("initial argv");
    let initial = std::fs::read_to_string(initial.last().expect("request path")).unwrap();
    let initial: ExecWire = serde_json::from_str(&initial).expect("wire");
    let reentry: ExecWire = serde_json::from_str(&payload).expect("wire");
    assert_eq!(initial.prompt_file, reentry.prompt_file);
    assert!(matches!(
        finalized.provider_account,
        ProviderAccountState::Finalized { .. }
    ));

    let err = compile_agent_process_stage_with_extra_env(
        project.path(),
        &finalized,
        project.path(),
        Path::new("/bin/rimz"),
        &runtime,
        &BTreeMap::new(),
        &LaunchReminders::default(),
    )
    .expect_err("unresolved account mismatches");
    assert!(matches!(
        err,
        AgentProcessStageErr::FinalizedProviderMismatch
    ));
    assert!(!format!("{err:?}").contains("owner"));

    let unbound = request(
        "codex",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let expected = compile_agent_process(project.path(), &unbound, project.path(), None)
        .expect("ordinary process");
    let AgentProcessStage::Ready(ordinary) = compile_agent_process_stage_with_extra_env(
        project.path(),
        &unbound,
        project.path(),
        Path::new("/bin/rimz"),
        &runtime,
        &BTreeMap::new(),
        &LaunchReminders::default(),
    )
    .expect("ordinary stage") else {
        panic!("unbound launch is ready");
    };
    let stepped = ["/bin/rimz", "agents", "session-step", "codex", "--"]
        .into_iter()
        .map(str::to_owned)
        .chain(expected.provider_argv.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(ordinary.argv, expected.login_shell_argv(&stepped));

    let mut finalized_request = request(
        "qwen",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    finalized_request.provider_account = ProviderAccountState::Finalized {
        binding: binding.clone(),
    };
    let process = compile_agent_process(project.path(), &finalized_request, project.path(), None)
        .expect("finalized process");
    let raw = process.provider_argv.clone();
    let AgentProcessStage::Ready(mut finalized) = finalize_agent_process_stage(
        process,
        &finalized_request,
        Some(&crate::agents::ManagedLaunchState::Bound(binding)),
        Path::new("/bin/rimz"),
        &runtime,
    )
    .expect("matching finalized binding") else {
        panic!("finalized launch is ready");
    };
    assert_eq!(finalized.argv, raw);
    assert_eq!(finalized.provider_argv, raw);
    finalized.pin_env(BTreeMap::from([
        (
            "TMPDIR".to_owned(),
            crate::sandbox::EnvPin::Set("/tmp".to_owned()),
        ),
        (
            "CLAUDE_CONFIG_DIR".to_owned(),
            crate::sandbox::EnvPin::Unset,
        ),
    ]));
    assert_eq!(
        finalized.argv, raw,
        "post-rc stages do not re-enter a shell"
    );
    assert_eq!(finalized.env["TMPDIR"], "/tmp");
    assert!(finalized.unset.contains("CLAUDE_CONFIG_DIR"));
}

#[test]
fn shell_family_matches_known_basenames() {
    assert_eq!(
        ShellFamily::from_shell(Path::new("/bin/bash")),
        ShellFamily::Bash
    );
    assert_eq!(
        ShellFamily::from_shell(Path::new("/usr/bin/zsh")),
        ShellFamily::Posix
    );
    assert_eq!(
        ShellFamily::from_shell(Path::new("/usr/bin/fish")),
        ShellFamily::Fish
    );
    assert_eq!(
        ShellFamily::from_shell(Path::new("/bin/tcsh")),
        ShellFamily::Csh
    );
    assert_eq!(
        ShellFamily::from_shell(Path::new("/opt/bin/custom")),
        ShellFamily::Posix
    );
}

#[test]
fn bash_wrapper_uses_interactive_rc_shape() {
    let wrapped = login_shell_argv_with(
        Some(Path::new("/bin/bash")),
        true,
        &env(&[("AAA", "one")]),
        &BTreeSet::new(),
        &argv(&["codex"]),
    );

    assert_eq!(
        wrapped,
        vec![
            "/bin/bash",
            "-i",
            "-c",
            POSIX_LOGIN_SHELL_SCRIPT,
            POSIX_ARG0,
            "AAA=one",
            "codex",
        ]
    );
}

#[test]
fn posix_wrapper_shape_reapplies_env_after_rc() {
    let wrapped = login_shell_argv_with(
        Some(Path::new("/bin/sh")),
        true,
        &env(&[("AAA", "one"), ("BBB", "two")]),
        &BTreeSet::from(["CLAUDE_CONFIG_DIR".to_owned()]),
        &argv(&["codex", "prompt with spaces"]),
    );

    assert_eq!(
        wrapped,
        vec![
            "/bin/sh",
            "-l",
            "-i",
            "-c",
            POSIX_LOGIN_SHELL_SCRIPT,
            POSIX_ARG0,
            "-u",
            "CLAUDE_CONFIG_DIR",
            "AAA=one",
            "BBB=two",
            "codex",
            "prompt with spaces",
        ]
    );
}

#[test]
fn compiled_process_debug_prints_launch_env_keys_without_values() {
    let launch_env = env(&[
        ("ANTHROPIC_API_KEY", "sk-secret"),
        ("VISIBLE_SETTING", "auto"),
    ]);
    let provider_argv = argv(&["claude", "--print", "--setting=visible"]);
    let wrapped = login_shell_argv_with(
        Some(Path::new("/bin/sh")),
        true,
        &launch_env,
        &BTreeSet::new(),
        &provider_argv,
    );
    let process = CompiledAgentProcess {
        host_skills: None,
        env_warnings: Vec::new(),
        mcp_warnings: Vec::new(),
        unapplied_marks: Vec::new(),
        settings_artifact: None,
        provider_argv,
        provider_program: "claude".to_owned(),
        argv: wrapped.clone(),
        env: launch_env,
        secret_keys: BTreeSet::from(["ANTHROPIC_API_KEY".to_owned()]),
        reminder: String::new(),
        unset: BTreeSet::new(),
        shell: Some(PathBuf::from("/bin/sh")),
        wrapping: ProcessWrapping::LoginShell,
        session_step_argv: Vec::new(),
    };

    let report_argv = redact_env_tokens(&wrapped, |key| process.secret_keys.contains(key));
    assert!(report_argv.contains(&"ANTHROPIC_API_KEY=<redacted>".to_owned()));
    assert!(report_argv.contains(&"VISIBLE_SETTING=auto".to_owned()));
    assert!(report_argv.contains(&"--setting=visible".to_owned()));

    let rendered = format!("{process:?}");
    assert!(!rendered.contains("sk-secret"), "{rendered}");
    assert!(rendered.contains("ANTHROPIC_API_KEY"), "{rendered}");
    assert!(rendered.contains("--print"), "{rendered}");
    assert!(rendered.contains("--setting=visible"), "{rendered}");
    assert!(!rendered.contains("VISIBLE_SETTING=auto"), "{rendered}");

    let rendered = format!(
        "{:?}",
        AgentProcessStage::LoginShellReentry {
            process,
            argv: wrapped,
            prompt_artifacts: Vec::new(),
        }
    );
    assert!(!rendered.contains("sk-secret"), "{rendered}");
    assert!(rendered.contains("ANTHROPIC_API_KEY"), "{rendered}");
}

/// Arguments appended to a compiled process reach the provider as its own trailing arguments
/// under every wrapping: direct, a login shell, the scoped view, and the hibernation scope.
#[test]
fn provider_args_reach_the_provider_under_every_wrapping() {
    let provider_argv = argv(&["/bin/sh", "-c", "printf '%s|' \"$@\"", "provider"]);
    let tail = argv(&["--", "-x\nline two"]);
    let mut process = CompiledAgentProcess {
        host_skills: None,
        env_warnings: Vec::new(),
        mcp_warnings: Vec::new(),
        unapplied_marks: Vec::new(),
        settings_artifact: None,
        provider_argv: provider_argv.clone(),
        provider_program: "sh".to_owned(),
        argv: Vec::new(),
        env: BTreeMap::from([("RIMZ_TEST_WRAPPED".to_owned(), "1".to_owned())]),
        secret_keys: BTreeSet::new(),
        reminder: String::new(),
        unset: BTreeSet::new(),
        shell: None,
        wrapping: ProcessWrapping::Direct,
        session_step_argv: Vec::new(),
    };
    let mut printed = Vec::new();
    for shell in [None, Some("/bin/sh"), Some("/bin/zsh")]
        .into_iter()
        .filter(|shell| shell.is_none_or(|shell| Path::new(shell).is_file()))
    {
        process.shell = shell.map(PathBuf::from);
        process.wrapping = if shell.is_some() {
            ProcessWrapping::LoginShell
        } else {
            ProcessWrapping::Direct
        };
        process.rebuild_argv();
        let command = process.argv_with_provider_args(&tail);
        let output = std::process::Command::new(&command[0])
            .args(&command[1..])
            .output()
            .unwrap();
        printed.push((shell, String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    assert!(
        printed
            .iter()
            .all(|(_, stdout)| stdout.ends_with("--|-x\nline two|")),
        "{printed:?}"
    );
    process.argv = crate::sandbox::bwrap_argv(
        Path::new("/usr/bin/bwrap"),
        &crate::sandbox::MountPlan { mounts: Vec::new() },
        Path::new("/repo"),
        &process.argv,
    );
    assert!(
        process
            .argv_with_provider_args(&tail)
            .ends_with(&[provider_argv, tail].concat())
    );
}

#[test]
fn fish_wrapper_uses_argv_without_a_posix_arg0() {
    let wrapped = login_shell_argv_with(
        Some(Path::new("/usr/bin/fish")),
        true,
        &env(&[("AAA", "one")]),
        &BTreeSet::from(["CODEX_HOME".to_owned()]),
        &argv(&["claude"]),
    );

    assert_eq!(
        wrapped,
        vec![
            "/usr/bin/fish",
            "-l",
            "-i",
            "-c",
            FISH_LOGIN_SHELL_SCRIPT,
            "-u",
            "CODEX_HOME",
            "AAA=one",
            "claude",
        ]
    );
}

#[test]
fn unsupported_or_unavailable_wrapper_falls_back_to_agent_argv() {
    let command = argv(&["codex"]);
    let launch_env = env(&[("AAA", "one")]);

    assert_eq!(
        login_shell_argv_with(None, true, &launch_env, &BTreeSet::new(), &command),
        command
    );
    assert_eq!(
        login_shell_argv_with(
            Some(Path::new("/bin/sh")),
            false,
            &launch_env,
            &BTreeSet::new(),
            &command
        ),
        command
    );
    assert_eq!(
        login_shell_argv_with(
            Some(Path::new("/bin/tcsh")),
            true,
            &launch_env,
            &BTreeSet::new(),
            &command
        ),
        command
    );
    assert_eq!(
        login_shell_argv_with(
            Some(Path::new("/bin/sh")),
            true,
            &env(&[("BAD=KEY", "one")]),
            &BTreeSet::new(),
            &command,
        ),
        command
    );
    assert_eq!(
        login_shell_argv_with(
            Some(Path::new("/bin/sh")),
            true,
            &env(&[("-BAD", "one")]),
            &BTreeSet::new(),
            &command,
        ),
        command
    );
}

#[test]
fn invalid_env_key_reports_the_first_unrepresentable_key() {
    assert_eq!(
        invalid_env_key(&env(&[("BAD=KEY", "one")])),
        Some("BAD=KEY")
    );
    assert_eq!(invalid_env_key(&env(&[("", "one")])), Some(""));
    assert_eq!(invalid_env_key(&env(&[("-BAD", "one")])), Some("-BAD"));
    assert_eq!(invalid_env_key(&env(&[("GOOD_KEY", "one")])), None);
}

#[test]
fn the_room_account_home_wins_over_a_trusted_project_env() {
    let adapter = crate::agents::find_definition("claude").expect("claude");
    let invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let project = env(&[("CLAUDE_CONFIG_DIR", "/project/home")]);
    let definition = env(&[("CLAUDE_CONFIG_DIR", "/definition/home")]);
    let login = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("claude"),
        "work".parse().expect("login name"),
        std::path::PathBuf::from("/srv/work"),
    )
    .expect("named login");

    let composed = compose_agent_env(
        project,
        &definition,
        adapter,
        &invocation,
        &login.env(&BTreeMap::new()),
    )
    .expect("launch env");

    assert_eq!(composed["CLAUDE_CONFIG_DIR"], "/srv/work");
}

fn shell_file(dir: &Path, name: &str) -> PathBuf {
    let shell = dir.join(name);
    std::fs::write(&shell, "").expect("write shell");
    shell
}

fn compile_under_agent_shell(
    project: &Path,
    agent_shell: Option<PathBuf>,
) -> AgentProcessResult<CompiledAgentProcess> {
    compile_agent_process_with_extra_env(
        None,
        project,
        &request(
            "claude",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        ),
        project,
        &BTreeMap::new(),
        &LaunchReminders {
            env: true,
            agent_shell,
            ..LaunchReminders::default()
        },
    )
}

#[test]
fn agent_shell_validation_refuses_what_the_wrapper_cannot_run_under() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (shell, reason) in [
        (PathBuf::from("bash"), "is not an absolute path"),
        (dir.path().join("zsh"), "does not exist"),
        (shell_file(dir.path(), "nologin"), "disables logins"),
        (shell_file(dir.path(), "tcsh"), "is a csh-family shell"),
    ] {
        let err = validate_agent_shell(&shell).expect_err("refused shell");
        assert_eq!(
            err.to_string(),
            format!(
                "[agents] shell = \"{}\" {reason}; set it to the name or full path of an installed bash, zsh, fish or sh-family shell, or remove the line from the per-machine config",
                shell.display()
            )
        );
        let blocker = crate::blocker::Blocker::from(err);
        assert!(
            blocker.fixes.iter().any(|fix| {
                fix.command.as_deref() == Some("rimz config set agents.shell bash")
                    && fix.surface == crate::blocker::Surface::Plain
            }),
            "{blocker:?}"
        );
    }
    for name in ["bash", "fish"] {
        validate_agent_shell(&shell_file(dir.path(), name)).expect("accepted shell");
    }
}

#[cfg(unix)]
#[test]
fn agent_shell_resolution_keeps_the_path_hit_and_honors_matching_room_lookups() {
    use crate::workspace::record::AgentShell;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let bash = shell_file(&bin, "bash");
    std::fs::set_permissions(&bash, std::fs::Permissions::from_mode(0o755)).unwrap();
    let linked = dir.path().join("linked");
    symlink(&bin, &linked).unwrap();
    let saved = AgentShell {
        name: "bash".into(),
        path: bash.clone(),
    };
    let other = AgentShell {
        name: "zsh".into(),
        path: "/missing/zsh".into(),
    };
    let cases = [
        (None, Some(linked.as_os_str()), linked.join("bash"), false),
        (Some(&saved), None, bash.clone(), true),
        (
            Some(&other),
            Some(linked.as_os_str()),
            linked.join("bash"),
            false,
        ),
    ];
    let actual = cases
        .iter()
        .map(|(saved, path, _, _)| {
            let resolved =
                resolve_agent_shell_with(Path::new("bash"), *saved, *path, Some(dir.path()));
            (
                resolved.path.map_err(|error| error.to_string()),
                resolved.saved,
            )
        })
        .collect::<Vec<_>>();
    let expected = cases
        .iter()
        .map(|(_, _, path, saved)| (Ok(path.clone()), *saved))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
    assert_eq!(
        ShellFamily::from_shell(&linked.join("bash")),
        ShellFamily::Bash
    );
}

#[cfg(unix)]
#[test]
fn agent_shell_resolution_names_each_refusal_and_its_fix() {
    use crate::workspace::record::AgentShell;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["bash", "nologin", "false", "tcsh"] {
        let shell = shell_file(&bin, name);
        std::fs::set_permissions(shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let saved = AgentShell {
        name: "bash".into(),
        path: dir.path().join("gone/bash"),
    };
    let cases = [
        (
            PathBuf::from("bin/bash"),
            None,
            "is a relative path".to_owned(),
        ),
        (
            PathBuf::from("./bash"),
            None,
            "is a relative path".to_owned(),
        ),
        (
            PathBuf::from("~/bin/bash"),
            None,
            "is a relative path".to_owned(),
        ),
        (
            PathBuf::from("unknown-shell"),
            None,
            "is not on PATH".to_owned(),
        ),
        (PathBuf::from("nologin"), None, "disables logins".to_owned()),
        (PathBuf::from("false"), None, "disables logins".to_owned()),
        (
            PathBuf::from("tcsh"),
            None,
            "is a csh-family shell".to_owned(),
        ),
        (bin.join("missing"), None, "does not exist".to_owned()),
    ];
    let actual = cases
        .iter()
        .map(|(shell, saved, _)| {
            resolve_agent_shell_with(shell, *saved, Some(bin.as_os_str()), Some(dir.path()))
                .path
                .map_err(|error| error.to_string())
        })
        .collect::<Vec<_>>();
    let fix = concat!(
        "set it to the name or full path of an installed bash, zsh, fish or sh-family shell, ",
        "or remove the line from the per-machine config"
    );
    let expected = cases
        .iter()
        .map(|(shell, _, reason)| {
            Err(format!(
                "[agents] shell = \"{}\" {reason}; {fix}",
                shell.display()
            ))
        })
        .collect::<Vec<Result<PathBuf, String>>>();
    assert_eq!(actual, expected);
    let absolute = bin.join("bash");
    let fallback = [Some(bin.as_os_str()), None].map(|path| {
        let resolved =
            resolve_agent_shell_with(Path::new("bash"), Some(&saved), path, Some(dir.path()));
        (resolved.path.map_err(|error| error.reason), resolved.saved)
    });
    assert_eq!(
        fallback,
        [
            (Ok(absolute.clone()), false),
            (Err("is not on PATH".into()), false),
        ]
    );
    assert_eq!(
        resolve_agent_shell_with(&absolute, Some(&saved), None, Some(dir.path()))
            .path
            .unwrap(),
        absolute
    );
}

#[test]
fn saved_agent_shell_carries_the_wrapper_env_and_reminder() {
    let project = tempfile::tempdir().unwrap();
    let bash = shell_file(project.path(), "bash");
    let paths = crate::disk::paths::StatePaths::for_project_root(project.path()).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(project.path(), None).unwrap();
    let mut record = crate::workspace::record::WorkspaceRecord::from_resolved(&workspace);
    record.agent_shell = Some(crate::workspace::record::AgentShell {
        name: "bash".into(),
        path: bash.clone(),
    });
    crate::workspace::record::write(&paths, &record).unwrap();
    let result = compile_under_agent_shell(project.path(), Some("bash".into()));
    assert!(result.is_ok(), "{result:?}");
    let process = result.unwrap();
    assert_eq!(process.env["SHELL"], bash.display().to_string());
    assert_eq!(
        process.env[ENV_CLAUDE_CODE_SHELL],
        bash.display().to_string()
    );
    assert_eq!(process.argv[0], bash.display().to_string());
    assert!(process.reminder.contains("- shell: bash\n"));
}

#[test]
fn configured_agent_shell_carries_the_wrapper_env_and_reminder() {
    let project = tempfile::tempdir().expect("project");
    let bash = shell_file(project.path(), "bash");

    let process =
        compile_under_agent_shell(project.path(), Some(bash.clone())).expect("compiled process");

    let configured = bash.display().to_string();
    assert_eq!(process.env.get("SHELL"), Some(&configured));
    assert_eq!(process.env.get(ENV_CLAUDE_CODE_SHELL), Some(&configured));
    assert_eq!(
        process.env.get(crate::proc::USER_SHELL_ENV),
        crate::proc::user_shell()
            .map(|shell| shell.display().to_string())
            .as_ref()
    );
    assert_eq!(process.argv.first(), Some(&configured));
    assert!(process.reminder.contains("- shell: bash\n"));

    let mut pinned = process.clone();
    pinned.pin_env(BTreeMap::from([(
        "HOME".to_owned(),
        crate::sandbox::EnvPin::Set("/sandbox/home".to_owned()),
    )]));
    assert_eq!(pinned.argv.first(), Some(&configured));

    let missing = project.path().join("missing").join("bash");
    let err = compile_under_agent_shell(project.path(), Some(missing)).expect_err("refused");
    assert!(err.to_string().contains("[agents] shell"), "{err}");
}

#[test]
fn unset_agent_shell_adds_no_shell_env() {
    let project = tempfile::tempdir().expect("project");

    let process = compile_under_agent_shell(project.path(), None).expect("compiled process");

    for key in ["SHELL", ENV_CLAUDE_CODE_SHELL, crate::proc::USER_SHELL_ENV] {
        assert!(!process.env.contains_key(key), "{key}");
    }
}

#[test]
fn agent_shell_env_beats_a_trusted_project_shell() {
    let adapter = crate::agents::find_definition("claude").expect("claude");
    let invocation = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let bash = shell_file(dir.path(), "bash");

    let composed = compose_agent_env(
        env(&[
            ("SHELL", "/project/zsh"),
            (ENV_CLAUDE_CODE_SHELL, "/project/zsh"),
        ]),
        &env(&[
            ("SHELL", "/definition/zsh"),
            (ENV_CLAUDE_CODE_SHELL, "/definition/zsh"),
        ]),
        adapter,
        &invocation,
        &agent_shell_env(&bash, Some(Path::new("/bin/zsh"))),
    )
    .expect("launch env");

    assert_eq!(composed["SHELL"], bash.display().to_string());
    assert_eq!(composed[ENV_CLAUDE_CODE_SHELL], bash.display().to_string());
    assert_eq!(composed[crate::proc::USER_SHELL_ENV], "/bin/zsh");
}

#[test]
fn exec_wire_carries_marked_and_star_mcps_entries() {
    let mut input = request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    input.mcps = Some(
        ["*", "rimz:deferred", "rimz-lsp:always", "github"]
            .map(|entry| entry.parse().unwrap())
            .into(),
    );
    let (_, decoded) = round_trip(&input);
    assert_eq!(decoded, input);
    let mcps = decoded.mcps.unwrap();
    assert!(mcps[0].is_all());
    assert_eq!(mcps[2].mode(), Some(crate::mcp::catalog::LoadMode::Always));
}

/// A preflight compile carries no room roots or notes paths, so this launch's one `--settings`
/// document holds the queue pin and the login's saved `permissions.allow` rules with no
/// `write_file` rule for a room root (and no `permissions` key when the saved file is absent).
#[test]
fn antigravity_preflight_compile_keeps_saved_allows_without_room_roots() {
    let project = tempfile::tempdir().unwrap();
    let home = project.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let invocation = request(
        "antigravity",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let extra_env = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
    let compile_preflight = || {
        let process = compile_agent_process_with_extra_env(
            None,
            project.path(),
            &invocation,
            project.path(),
            &extra_env,
            &LaunchReminders::default(),
        )
        .unwrap();
        let docs: Vec<serde_json::Value> = process
            .provider_argv
            .windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| serde_json::from_str(&pair[1]).unwrap())
            .collect();
        assert_eq!(docs.len(), 1, "{:?}", process.provider_argv);
        docs.into_iter().next().unwrap()
    };

    assert_eq!(
        compile_preflight(),
        serde_json::json!({"queuedMessages": "queue"})
    );

    let settings = home.join(".gemini/antigravity-cli/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        serde_json::json!({"permissions": {"allow": ["mcp(rimz_tools/*)", "command(cargo test)"]}})
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        compile_preflight(),
        serde_json::json!({
            "queuedMessages": "queue",
            "permissions": {"allow": ["mcp(rimz_tools/*)", "command(cargo test)"]}
        })
    );
}

/// A preflight compile at a Git checkout's root adds no common-Git-directory `read_file` rule,
/// while a real launch compile (`permission_roots: Some(..)`) in the same linked worktree adds
/// exactly one `read_file(<canonical common dir>)` rule and no `write_file` rule on it.
#[test]
fn antigravity_preflight_compile_in_checkout_adds_no_git_read_rule() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    let home = root.join("home");
    let primary_git = root.join("repo/.git");
    let admin = primary_git.join("worktrees/wt");
    let worktree = root.join("wt");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(primary_git.join("objects")).unwrap();
    std::fs::create_dir_all(primary_git.join("refs")).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();

    let invocation = request(
        "antigravity",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    let extra_env = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
    let compile_doc = |reminders: &LaunchReminders| {
        let process = compile_agent_process_with_extra_env(
            None,
            &root,
            &invocation,
            &worktree,
            &extra_env,
            reminders,
        )
        .unwrap();
        let docs: Vec<serde_json::Value> = process
            .provider_argv
            .windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| serde_json::from_str(&pair[1]).unwrap())
            .collect();
        assert_eq!(docs.len(), 1, "{:?}", process.provider_argv);
        docs.into_iter().next().unwrap()
    };

    // Preflight emits no Git read rule.
    assert_eq!(
        compile_doc(&LaunchReminders::default()),
        serde_json::json!({"queuedMessages": "queue"})
    );

    // Real launch in the same worktree emits the Git read rule and no write rule on it.
    let roots = [
        root.join("state"),
        root.join("runtime"),
        root.join("shared"),
    ];
    let real_doc = compile_doc(&LaunchReminders {
        permission_roots: Some(roots),
        ..LaunchReminders::default()
    });
    let allow: Vec<&str> = real_doc["permissions"]["allow"]
        .as_array()
        .expect("real launch carries permissions.allow")
        .iter()
        .map(|entry| entry.as_str().unwrap())
        .collect();
    let expected_read = format!("read_file({})", primary_git.display());
    assert_eq!(
        allow.iter().filter(|rule| **rule == expected_read).count(),
        1,
        "expected one Git read rule in {allow:?}"
    );
    assert!(
        !allow.iter().any(|rule| {
            rule.strip_prefix("write_file(")
                .and_then(|rest| rest.strip_suffix(')'))
                .is_some_and(|target| Path::new(target).starts_with(&primary_git))
        }),
        "no write_file rule may target the common Git directory: {allow:?}"
    );
}

#[test]
fn preflight_agent_process_settles_seat_consensus_skill_on_host_runtime() {
    if std::env::var_os("RIMZ_TEST_PREFLIGHT_SEAT_SKILL").is_none() {
        let home = tempfile::tempdir().unwrap();
        let claude_dir = home.path().join(".claude");
        let rimz_dir = home.path().join(".rimz");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch::tests::preflight_agent_process_settles_seat_consensus_skill_on_host_runtime",
                "--nocapture",
            ])
            .env("HOME", home.path())
            .env("CLAUDE_CONFIG_DIR", &claude_dir)
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env("RIMZ_TEST_PREFLIGHT_SEAT_SKILL", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let claude_dir = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
    let work_skill = claude_dir.join("skills/work");
    std::fs::create_dir_all(&work_skill).unwrap();
    std::fs::write(
        work_skill.join("SKILL.md"),
        "---\nname: work\ndescription: Work.\n---\nWork.\n",
    )
    .unwrap();

    let project = tempfile::tempdir().unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(project.path());
    let runtime = RuntimePaths::under(workspace_id, project.path()).unwrap();

    let mut invocation = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    invocation.skills = Some(vec![
        "work".parse().unwrap(),
        "rimz-message".parse().unwrap(),
    ]);
    invocation.seat_consensus_skill = true;

    let process = preflight_agent_process(
        project.path(),
        &invocation,
        project.path(),
        Some(&runtime),
        PreflightCheckout::Cwd,
    )
    .unwrap_or_else(|err| panic!("seat-added rimz-message must settle at preflight: {err}"));
    let Some(crate::agents::skills::HostSkillPlan::Applied { listed, .. }) = process.host_skills
    else {
        panic!(
            "expected Applied host skill plan, got {:?}",
            process.host_skills
        );
    };
    assert_eq!(
        serde_json::to_value(&listed).unwrap(),
        serde_json::json!(["work"])
    );

    invocation.seat_consensus_skill = false;
    let err = preflight_agent_process(
        project.path(),
        &invocation,
        project.path(),
        Some(&runtime),
        PreflightCheckout::Cwd,
    )
    .expect_err("author-written missing rimz-message must still refuse at preflight");
    assert!(
        matches!(
            &err,
            AgentProcessCompileErr::LaunchSettings(
                crate::agents::skills::LaunchSettingsErr::Skills(
                    crate::agents::skills::SkillErr::UnknownSkill { name, .. }
                )
            ) if name.as_str() == "rimz-message"
        ),
        "expected UnknownSkill('rimz-message'), got: {err:?}"
    );
}

#[test]
fn a_scoped_preflight_refuses_a_listed_skill_its_view_lacks() {
    if std::env::var_os("RIMZ_TEST_SCOPED_PREFLIGHT_SKILL").is_none() {
        let home = tempfile::tempdir().unwrap();
        let rimz_dir = home.path().join(".rimz");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch::tests::a_scoped_preflight_refuses_a_listed_skill_its_view_lacks",
                "--nocapture",
            ])
            .env("HOME", home.path())
            .env("CLAUDE_CONFIG_DIR", home.path().join(".claude"))
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env("RIMZ_TEST_SCOPED_PREFLIGHT_SKILL", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let project = tempfile::tempdir().unwrap();
    let skill = project.path().join(".agents/skills/proj");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: proj\ndescription: Project.\n---\nProject.\n",
    )
    .unwrap();
    let mut invocation = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    invocation.identity.params.profile = Some("worker".to_owned());
    invocation.skills = Some(vec!["proj".parse().unwrap(), "typo".parse().unwrap()]);
    let preflight = |checkout| {
        preflight_agent_process(project.path(), &invocation, project.path(), None, checkout)
    };
    let error = preflight(PreflightCheckout::Cwd)
        .expect_err("a scoped list naming a skill no root holds refuses before any pane exists")
        .to_string();
    assert!(
        error.starts_with("profile 'worker': unknown skill \"typo\"; searched ["),
        "{error}"
    );
    assert!(
        error.ends_with("]; install the skill or remove it from the profile"),
        "{error}"
    );
    assert!(
        preflight(PreflightCheckout::Pending).is_ok(),
        "a checkout the launch has yet to create leaves the name to the exec wrapper"
    );

    let home = std::path::PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap());
    let sources = tempfile::tempdir().unwrap();
    for pack in ["one", "two"] {
        let source = sources.path().join(pack);
        std::fs::create_dir_all(source.join("skills/clash")).unwrap();
        std::fs::write(
            source.join("rimz-packs.toml"),
            format!("[[pack]]\nname = '{pack}'\ndescription = 'Skills'\npath = '.'\n"),
        )
        .unwrap();
        std::fs::write(source.join("skills/clash/SKILL.md"), "skill").unwrap();
        crate::packs::install(&home, &source).unwrap();
    }
    invocation.skills = Some(vec!["clash".parse().unwrap()]);
    let error = preflight_agent_process(
        project.path(),
        &invocation,
        project.path(),
        None,
        PreflightCheckout::Cwd,
    )
    .expect_err("a scoped list naming a skill whose copies conflict refuses before any pane")
    .to_string();
    let copy = |pack: &str| home.join("packs").join(pack).join("skills/clash/SKILL.md");
    assert_eq!(
        error,
        format!(
            "profile 'worker': pack conflict for `clash`: one ({}), two ({}); exclude \
             conflicting copies (`rimz packs exclude one:clash --type skills` or `rimz packs \
             exclude two:clash --type skills`), or add a file of your own named `clash`; a \
             provider-root skill of this name still wins for that provider",
            copy("one").display(),
            copy("two").display()
        )
    );
}

/// A launch whose tools list names `Agent`, while RimZ reaches `rimz-subagents` only through a
/// blanket grant (`mcps` holding `*` or `rimz`, or no `mcps`), keeps native delegation and is
/// neither served `rimz-subagents` nor offered its skill, on every action; a named RimZ entry or
/// no tools list keeps RimZ winning with `Agent` switched off. `AskUserQuestion` never contests
/// `rimz-ask`: both stay on every action. Pi, which has no `Agent` tool, yields neither.
#[test]
fn a_named_native_tool_outranks_a_blanket_rimz_grant_on_every_action() {
    use crate::harness::subagent_policy::{SubagentCatalog, SubagentProfile};
    use crate::mcp::catalog::Capability;

    let reminders = LaunchReminders {
        mcp_server: Some(("/bin/rimz".into(), Vec::new())),
        rimz_skills: ["rimz-ask".to_owned(), "rimz-subagents".to_owned()].into(),
        subagent_catalog: Some(SubagentCatalog::Available(vec![SubagentProfile {
            name: "explorer".into(),
            key: "explorer".into(),
            agent: Some("claude".into()),
            model: None,
            effort: None,
            description: None,
        }])),
        ..LaunchReminders::default()
    };
    // `capabilities: [read, ask, rimz]` grants every listed capability, `rimz-ask` included, then
    // `rimz`.
    let all_with_ask: Vec<crate::config::RimzEntry> = Capability::LISTED
        .into_iter()
        .map(|capability| crate::config::RimzEntry::new(capability, None))
        .chain([crate::config::RimzEntry::server(None)])
        .collect();
    let both = ["Bash", "AskUserQuestion", "Agent", "Skill"].as_slice();
    let cases = [
        ("no mcps", Some(both), None, None, (true, true)),
        (
            "mcps *",
            Some(both),
            Some(["*"].as_slice()),
            None,
            (true, true),
        ),
        (
            "mcps rimz",
            Some(both),
            Some(["rimz"].as_slice()),
            None,
            (true, true),
        ),
        (
            "capabilities rimz",
            Some(["Read", "AskUserQuestion", "Skill"].as_slice()),
            None,
            Some(all_with_ask),
            (true, false),
        ),
        (
            "named rimz-subagents",
            Some(["Bash", "AskUserQuestion", "Agent", "Skill"].as_slice()),
            Some(["*", "rimz-subagents"].as_slice()),
            None,
            (true, false),
        ),
        ("no lists", None, None, None, (true, false)),
    ];
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["claude", "codex"] {
        for action in [
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            ExecAction::Resume {
                session_id: "session".into(),
                extra_args: Vec::new(),
            },
            ExecAction::Fork {
                session_id: "session".into(),
                extra_args: Vec::new(),
            },
        ] {
            for (case, tools, mcps, grant, kept) in cases.clone() {
                let mut invocation = request(kind, action.clone());
                invocation.tools =
                    tools.map(|tools| tools.iter().map(|tool| (*tool).to_owned()).collect());
                invocation.mcps = mcps
                    .map(|entries| entries.iter().map(|entry| entry.parse().unwrap()).collect());
                invocation.rimz_capabilities = grant;
                let process = compile_agent_process_with_extra_env(
                    None,
                    Path::new("/checkout"),
                    &invocation,
                    Path::new("/checkout"),
                    &BTreeMap::new(),
                    &reminders,
                )
                .unwrap();
                let argv = &process.provider_argv;
                let native = if kind == "claude" {
                    let denied = |tool: &str| {
                        argv.iter().enumerate().any(|(index, arg)| {
                            arg == "--disallowedTools"
                                && argv[index + 1..]
                                    .iter()
                                    .take_while(|arg| !arg.starts_with('-'))
                                    .any(|value| value.split(',').any(|name| name == tool))
                        })
                    };
                    (!denied("AskUserQuestion"), !denied("Agent"))
                } else {
                    let off = |key: &str| {
                        argv.windows(2)
                            .any(|pair| pair[0] == "-c" && pair[1] == format!("{key}=false"))
                    };
                    (
                        !off("tools.experimental_request_user_input.enabled"),
                        !off("agents.enabled"),
                    )
                };
                let served = reminders.mcp_capabilities(&invocation);
                let offered: Vec<String> = reminders
                    .rimz_capabilities(&invocation)
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect();
                let reach = |capability: Capability| {
                    (
                        served.contains(&capability),
                        offered.iter().any(|name| name == capability.name()),
                    )
                };
                let case = format!("{kind} {action:?} {case}");
                actual.push((
                    case.clone(),
                    native,
                    reach(Capability::Ask),
                    reach(Capability::Subagents),
                ));
                expected.push((case, kept, (true, true), (!kept.1, !kept.1)));
            }
        }
    }
    assert_eq!(actual, expected);
    let mut pi = request(
        "pi",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    pi.tools = Some(both.iter().map(|tool| (*tool).to_owned()).collect());
    assert_eq!(
        [Capability::Ask, Capability::Subagents].map(|capability| (
            pi.yields_to_native(capability),
            reminders.mcp_capabilities(&pi).contains(&capability)
        )),
        [(false, true), (false, true)]
    );
}

#[test]
fn process_compiler_keeps_definition_env_over_inherited_markers_and_redacts_in_debug() {
    use crate::agents::PermissionMode::Yolo;

    const PERM_KEY: &str = "DSH_PERMISSION_MODE";
    const PERM_MARKER: &str = "RIMZ_PERMISSION_MODE_ENV";

    let project = tempfile::tempdir().unwrap();
    let secret = "def-secret-never-printed";
    let code_marker = format!("{CODE_MODE_KEY}=1");
    let mut claude_inv = team_request("claude");
    claude_inv.identity.params.code_mode = None;
    let process = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &claude_inv,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            settings: Some((
                project.path().into(),
                env(&[
                    (CODE_MODE_KEY, "1"),
                    (CODE_MODE_MARKER, code_marker.as_str()),
                ]),
            )),
            definition_env: env(&[(CODE_MODE_KEY, "1"), ("DEF_SECRET", secret)]),
            ..Default::default()
        },
    )
    .expect("claude process");

    assert_eq!(
        process.env.get(CODE_MODE_KEY).map(String::as_str),
        Some("1")
    );
    assert!(!process.unset.contains(CODE_MODE_KEY));
    assert!(process.unset.contains(CODE_MODE_MARKER));
    assert!(process.secret_keys.contains("DEF_SECRET"));
    assert!(process.secret_keys.contains(CODE_MODE_KEY));
    assert!(
        !process
            .secret_keys
            .contains(crate::harness::launch_reminders::ENV_DEFINITION_ENV_KEYS)
    );
    let debug = format!("{process:?}");
    assert!(!debug.contains(secret), "{debug}");
    assert!(debug.contains("DEF_SECRET"), "{debug}");
    let redacted_argv = redact_env_tokens(&process.argv, |key| process.secret_keys.contains(key));
    assert!(
        redacted_argv
            .iter()
            .any(|arg| arg == "DEF_SECRET=<redacted>"),
        "{redacted_argv:?}"
    );

    // Explicit code_mode = Some(false) still wins over definition env.
    claude_inv.identity.params.code_mode = Some(false);
    let off = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &claude_inv,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            settings: Some((
                project.path().into(),
                env(&[
                    (CODE_MODE_KEY, "1"),
                    (CODE_MODE_MARKER, code_marker.as_str()),
                ]),
            )),
            definition_env: env(&[(CODE_MODE_KEY, "1")]),
            ..Default::default()
        },
    )
    .expect("claude off");
    assert_eq!(off.env.get(CODE_MODE_KEY).map(String::as_str), Some("0"));
    assert_eq!(
        off.env.get(CODE_MODE_MARKER).map(String::as_str),
        Some(format!("{CODE_MODE_KEY}=0").as_str())
    );

    // Permission mode marker behaves identically on DeepSeek.
    let perm_marker = format!("{PERM_KEY}=read-only");
    let mut ds = team_request("deepseek");
    ds.identity.params.mode = None;
    let kept = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &ds,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            settings: Some((
                project.path().into(),
                env(&[(PERM_KEY, "read-only"), (PERM_MARKER, perm_marker.as_str())]),
            )),
            definition_env: env(&[(PERM_KEY, "read-only")]),
            ..Default::default()
        },
    )
    .expect("deepseek kept");
    assert_eq!(
        kept.env.get(PERM_KEY).map(String::as_str),
        Some("read-only")
    );
    assert!(!kept.unset.contains(PERM_KEY));
    assert!(kept.unset.contains(PERM_MARKER));

    ds.identity.params.mode = Some(Yolo);
    let stamped = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &ds,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            settings: Some((
                project.path().into(),
                env(&[(PERM_KEY, "read-only"), (PERM_MARKER, perm_marker.as_str())]),
            )),
            definition_env: env(&[(PERM_KEY, "read-only")]),
            ..Default::default()
        },
    )
    .expect("deepseek yolo");
    assert_eq!(
        stamped.env.get(PERM_KEY).map(String::as_str),
        Some("danger-full-access")
    );
    assert_eq!(
        stamped.env.get(PERM_MARKER).map(String::as_str),
        Some(format!("{PERM_KEY}=danger-full-access").as_str())
    );
}

#[test]
fn preflight_resolves_definition_env_refuses_invalid_keys_and_drops_inherited_keys() {
    if std::env::var_os("RIMZ_TEST_PREFLIGHT_DEF_ENV").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch::tests::preflight_resolves_definition_env_refuses_invalid_keys_and_drops_inherited_keys",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_TEST_PREFLIGHT_DEF_ENV", "1")
            .env(
                crate::harness::launch_reminders::ENV_DEFINITION_ENV_KEYS,
                "PARENT_LEAK SHARED_KEY",
            )
            .env("PARENT_LEAK", "from-parent")
            .env("SHARED_KEY", "from-parent")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let rimz_home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(rimz_home.join("agents")).unwrap();
    std::fs::write(
        rimz_home.join("agents/claude.md"),
        "---\ndescription: Base\ntools: [Read, Skill]\nenv:\n  CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG: 1\n  \
         SHARED_KEY: from-base\n---\nBase.\n",
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("agents/badkey.md"),
        "---\ndescription: Bad key\nharness: claude\nenv:\n  \"-BAD\": 1\n---\nBad.\n",
    )
    .unwrap();
    let project = tempfile::tempdir().unwrap();

    // Valid preflight resolves base env, keeps child's SHARED_KEY, and unsets PARENT_LEAK.
    let bare = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let process = preflight_agent_process(
        project.path(),
        &bare,
        project.path(),
        None,
        PreflightCheckout::Cwd,
    )
    .expect("preflight");
    assert_eq!(
        process
            .env
            .get("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        process.env.get("SHARED_KEY").map(String::as_str),
        Some("from-base")
    );
    assert!(process.unset.contains("PARENT_LEAK"));
    assert!(!process.unset.contains("SHARED_KEY"));
    let effective = process.effective_env();
    assert!(
        !effective.contains_key("PARENT_LEAK"),
        "effective_env must drop unset PARENT_LEAK: {effective:?}"
    );
    assert_eq!(
        effective.get("SHARED_KEY").map(String::as_str),
        Some("from-base")
    );
    assert_eq!(
        effective
            .get("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG")
            .map(String::as_str),
        Some("1")
    );

    // Invalid definition env key in Markdown fails at definition load, and compose_agent_env
    // still guards programmatic definition_env keys with InvalidEnvKey.
    let machine = crate::config::MachineConfig::load_lenient();
    let failure = machine
        .definition_failure_for("badkey")
        .expect("badkey.md with `-BAD` env key must fail at definition load");
    assert!(
        failure.contains("\"-BAD\""),
        "expected `-BAD` load refusal, got: {failure}"
    );
    let err = compile_agent_process_with_extra_env(
        None,
        project.path(),
        &bare,
        project.path(),
        &BTreeMap::new(),
        &LaunchReminders {
            definition_env: env(&[("-BAD", "1")]),
            ..Default::default()
        },
    )
    .expect_err("invalid definition key must still fail compile");
    assert!(
        matches!(err, AgentProcessCompileErr::InvalidEnvKey { ref key, .. } if key == "-BAD"),
        "unexpected error: {err}"
    );
}

#[test]
fn scoped_unknown_skill_lists_its_searched_roots_in_order() {
    use crate::agents::skills::{ProjectTier, SkillChain};
    use crate::config::SkillName;
    use crate::sandbox::SandboxErr;

    let temp = tempfile::tempdir().unwrap();
    let provider = temp.path().join("provider");
    let checkout = temp.path().join("checkout");
    let home = temp.path().join("rimz");
    std::fs::create_dir_all(&provider).unwrap();
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let chain = SkillChain::from_home(&home);
    let listed: Vec<SkillName> = vec!["absent".parse().unwrap()];

    let claude = ProjectTier::new(
        checkout.clone(),
        crate::agents::find_definition("claude").unwrap(),
    );
    let Err(SandboxErr::UnknownSkill { name, roots }) =
        scoped_listed_skill(&provider, &claude, Some(&chain), &listed)
    else {
        panic!("an absent name is unknown to claude");
    };
    assert_eq!(name, "absent");
    let mut expected_claude = vec![
        provider.clone(),
        checkout.join(".agents/skills"),
        checkout.join(".claude/skills"),
    ];
    expected_claude.extend(chain.roots());
    assert_eq!(roots, expected_claude);

    let codex = ProjectTier::new(
        checkout.clone(),
        crate::agents::find_definition("codex").unwrap(),
    );
    let Err(SandboxErr::UnknownSkill { name, roots }) =
        scoped_listed_skill(&provider, &codex, Some(&chain), &listed)
    else {
        panic!("an absent name is unknown to codex");
    };
    assert_eq!(name, "absent");
    let mut expected_codex = vec![provider, checkout.join(".agents/skills")];
    expected_codex.extend(chain.roots());
    assert_eq!(roots, expected_codex);
}
