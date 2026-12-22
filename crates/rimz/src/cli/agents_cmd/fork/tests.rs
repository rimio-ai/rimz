use super::*;
use rimz::agents::AgentStatus;
use rimz::config::{Profile, ProfilesConfig};

static NO_ACCOUNTS: std::sync::LazyLock<rimz::config::AccountsConfig> =
    std::sync::LazyLock::new(rimz::config::AccountsConfig::default);

fn codex_accounts(work_history: &str) -> rimz::config::AccountsConfig {
    toml::from_str(&format!(
        "[codex.work]\nhome = \"/srv/codex-work\"\nhistory = \"{work_history}\"\n\
         [codex.personal]\nhome = \"/srv/codex-personal\"\n"
    ))
    .unwrap()
}

#[test]
fn fork_validation_keeps_the_source_account_and_refuses_an_undeclared_one() {
    let mut agent = source("session-1");
    agent.name = Some("x".to_owned());
    agent.login = Some("work".parse().unwrap());

    for history in ["shared", "standalone"] {
        let seed = validate_fork_source(&agent, None, &codex_accounts(history), |_| true, |_| true)
            .unwrap_or_else(|err| panic!("{history} source should fork on its own account: {err}"));
        assert_eq!(
            seed.launch.login,
            Some("work".parse().unwrap()),
            "{history} keeps source account"
        );
        assert_eq!(seed.login.name().as_str(), "work");
    }

    let mut undeclared = agent;
    undeclared.login = Some("removed".parse().unwrap());
    let err = validate_fork_source(
        &undeclared,
        None,
        &codex_accounts("standalone"),
        |_| true,
        |_| true,
    )
    .expect_err("undeclared source account must refuse");
    let text = err.to_string();
    assert!(
        text.contains("removed")
            && text.contains("rimz accounts add codex removed")
            && !text.contains("--account")
            && !text.contains("accounts use"),
        "{text}"
    );
}

fn source(id: &str) -> AgentState {
    let mut agent = AgentState::stub("codex", id, AgentStatus::Success);
    agent.worktree_path = Some("/repo/worktree".to_owned());
    agent
}

fn seed(kind: &str, profile: Option<&str>, mode: Option<PermissionMode>) -> ForkSeed {
    let kind = AgentKind::new_unchecked(kind);
    let login = rimz::agents::session_login(&kind, None, &NO_ACCOUNTS).unwrap();
    ForkSeed {
        kind,
        login,
        source_session_id: AgentSessionId::from("session-1"),
        cwd: PathBuf::from("/repo/worktree"),
        launch: rimz::agents::LaunchParams {
            profile: profile.map(ToOwned::to_owned),
            mode,
            ..Default::default()
        },
    }
}

fn profiles(name: &str, profile: Profile) -> ProfilesConfig {
    ProfilesConfig::from(BTreeMap::from([(name.to_owned(), profile)]))
}

fn profile(agent: &str) -> Profile {
    toml::from_str(&format!("agent = {agent:?}")).expect("profile fixture")
}

fn posture_with_profiles(seed: &ForkSeed, profiles: &ProfilesConfig) -> Result<ResumePosture> {
    posture_with_tables(seed, profiles, &ProfilesConfig::default())
}

fn posture_with_tables(
    seed: &ForkSeed,
    profiles: &ProfilesConfig,
    subagent_profiles: &ProfilesConfig,
) -> Result<ResumePosture> {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = rimz::config::MachineConfig::default();
    machine.agents.profiles = profiles.clone();
    machine.subagents.profiles = subagent_profiles.clone();
    let effective =
        rimz::config::effective::load_with_roots(&machine, dir.path(), &dir.path().join("home"))
            .unwrap();
    super::fork_posture(seed, &effective, &Default::default())
}

#[test]
fn fork_posture_refuses_profiles_and_recorded_overrides_on_a_failed_kind() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("agents")).unwrap();
    std::fs::write(dir.path().join("agents/claude.md"), "invalid frontmatter").unwrap();
    std::fs::create_dir(dir.path().join("teams")).unwrap();
    std::fs::write(dir.path().join("teams/crew.md"), "invalid frontmatter").unwrap();
    std::fs::create_dir_all(dir.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        dir.path().join(".rimz/agents/broken.md"),
        "---\nharness: codex\n---\nBroken.\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        dir.path().join(".rimz/teams/projcrew.md"),
        "---\ndescription: Projcrew\nleader: lead\nlayout: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: broken, owns: [Build]}\n---\nBuild.\n",
    )
    .unwrap();
    rimz::trust::grant(dir.path()).unwrap();
    let mut machine =
        rimz::config::MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path())
            .unwrap();
    machine.agents.profiles = profiles("worker", profile("claude"));
    let effective = rimz::config::effective::load_with_roots(
        &machine,
        dir.path(),
        &rimz::disk::paths::rimz_home(),
    )
    .unwrap();
    let direct = seed("claude", Some("worker"), None);
    let mut bare = seed("claude", None, None);
    bare.launch.record = Some(Box::default());
    let mut overridden = seed("codex", None, None);
    overridden.launch.record = Some(Box::new(rimz::agents::LaunchRecord {
        agent: Some("worker".into()),
        ..Default::default()
    }));
    let actual = [&direct, &bare, &overridden].map(|seed| {
        super::fork_posture(seed, &effective, &Default::default())
            .err()
            .map(|error| error.to_string())
    });
    assert_eq!(
        Vec::from(actual),
        vec![
            machine.definition_failure_for("claude"),
            machine.definition_failure_for("claude"),
            None,
        ]
    );
    let md_team_seat = seed("codex", Some("crew.lead"), None);
    assert_eq!(
        super::fork_posture(&md_team_seat, &effective, &Default::default())
            .err()
            .map(|error| error.to_string()),
        machine.definition_failure_for("crew")
    );
    let proj_team_seat = seed("codex", Some("~projcrew.lead"), None);
    let failure = effective.definition_failure_for("projcrew");
    assert!(
        failure
            .as_deref()
            .is_some_and(|detail| detail.contains("broken")),
        "{failure:?}"
    );
    assert_eq!(
        super::fork_posture(&proj_team_seat, &effective, &Default::default())
            .err()
            .map(|error| error.to_string()),
        failure
    );
}

#[test]
fn fork_posture_replays_full_profile_argv() {
    let prompt = tempfile::NamedTempFile::new().expect("temp prompt file");
    let profiles = profiles(
        "planner",
        Profile {
            agent: "claude".to_owned(),
            mode: Some(PermissionMode::Yolo),
            model: Some("opus".to_owned()),
            effort: Some("high".to_owned()),
            system_prompt_file: Some(prompt.path().to_path_buf().into()),
            auto_compact: Some("372k".into()),
            ..profile("claude")
        },
    );

    let posture =
        posture_with_profiles(&seed("claude", Some("planner"), None), &profiles).expect("posture");

    assert_eq!(
        posture.launch.args,
        vec![
            "--model",
            "opus",
            "--effort",
            "high",
            "--autocompact",
            "372000",
            "--dangerously-skip-permissions",
        ]
    );
    assert_eq!(
        posture
            .launch
            .system_prompt_file
            .as_ref()
            .and_then(rimz::config::PromptSource::file),
        Some(prompt.path())
    );
    assert_eq!(posture.launch.mode, Some(PermissionMode::Yolo));
    assert_eq!(posture.launch.model.as_deref(), Some("opus"));
    assert_eq!(posture.launch.effort.as_deref(), Some("high"));
    assert_eq!(
        serde_json::to_value(posture.launch.record).unwrap()["auto_compact"],
        372_000
    );
}

#[test]
fn fork_posture_resolves_a_launched_child_in_the_subagent_table() {
    let explorer = profiles(
        "explorer",
        Profile {
            model: Some("opus".to_owned()),
            ..profile("claude")
        },
    );
    let mut child = seed("claude", Some("explorer"), None);
    child.launch.profile_scope = Some(ProfileScope::Subagents);
    let twin = profiles("explorer", profile("codex"));
    let actual = [&ProfilesConfig::default(), &twin].map(|agents| {
        posture_with_tables(&child, agents, &explorer)
            .map(|posture| (posture.launch.model, posture.degraded))
            .map_err(|error| error.to_string())
    });
    assert_eq!(actual.to_vec(), vec![Ok((Some("opus".into()), None)); 2]);
}

#[test]
fn fork_posture_resolves_subagent_recorded_override_from_agents_table() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("agents")).unwrap();
    std::fs::create_dir_all(dir.path().join("subagents")).unwrap();
    std::fs::write(
        dir.path().join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("agents/codex.md"),
        "---\ndescription: Codex base\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("agents/astra.md"),
        "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ntools: [Bash, Read]\n---\nAstra craft.\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("subagents/advisor.md"),
        "---\ndescription: Advisor\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nAdvise.\n",
    )
    .unwrap();
    let machine =
        rimz::config::MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path())
            .unwrap();
    let effective =
        rimz::config::effective::load_with_roots(&machine, dir.path(), &dir.path().join("home"))
            .unwrap();
    let mut child = seed("codex", Some("advisor"), None);
    child.launch.profile_scope = Some(ProfileScope::Subagents);
    child.launch.record = Some(Box::new(rimz::agents::LaunchRecord {
        model: Some("astra".into()),
        effort: Some("high".into()),
        agent: Some("astra".into()),
        ..Default::default()
    }));

    let posture = super::fork_posture(&child, &effective, &Default::default()).unwrap();
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.model.as_deref(), Some("astra"));
    assert_eq!(posture.launch.effort.as_deref(), Some("high"));
    assert!(
        posture
            .launch
            .system_prompt_file
            .as_ref()
            .is_some_and(|src| src.origin().ends_with("agents/codex.md")),
        "{:?}",
        posture.launch.system_prompt_file
    );
    assert!(
        posture
            .launch
            .append_system_prompt_files
            .iter()
            .any(|src| src.origin().ends_with("subagents/advisor.md")),
        "{:?}",
        posture.launch.append_system_prompt_files
    );

    // Failed harness base reached through the agents-table override must refuse too.
    let bad = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(bad.path().join("agents")).unwrap();
    std::fs::write(bad.path().join("agents/codex.md"), "invalid frontmatter").unwrap();
    let mut bad_machine =
        rimz::config::MachineConfig::parse_text(&bad.path().join("config.toml"), "", bad.path())
            .unwrap();
    bad_machine.subagents.profiles = profiles("advisor", profile("claude"));
    bad_machine.agents.profiles = profiles("astra", profile("codex"));
    let bad_effective = rimz::config::effective::load_with_roots(
        &bad_machine,
        bad.path(),
        &bad.path().join("home"),
    )
    .unwrap();
    let err = super::fork_posture(&child, &bad_effective, &Default::default())
        .expect_err("failed harness base on agents override must refuse");
    assert_eq!(
        Some(err.to_string()),
        bad_machine.definition_failure_for("codex")
    );
}

#[test]
fn fork_posture_refuses_provider_change() {
    let profiles = profiles("planner", profile("codex"));

    let err = posture_with_profiles(&seed("claude", Some("planner"), None), &profiles)
        .expect_err("provider change");

    assert!(
        err.to_string()
            .contains("a fork stays on the source provider")
    );
}

#[test]
fn fork_tab_names_follow_the_seed_profile_else_kind() {
    let pair = |title: &str, pane: &str| (title.to_string(), rimz::pane::PaneTitle::from(pane));
    let names = |seed: &ForkSeed, channel| {
        fork_tab_names(
            seed,
            channel,
            &AgentLaunchIdentity {
                launch_id: None,
                kind: seed.kind.clone(),
                agent_id: "fork".into(),
                name: "bright-river".into(),
                name_explicit: false,
                launch: seed.launch.clone(),
                run_id: None,
                prompt: None,
            },
        )
    };
    let profiled = seed("claude", Some("brainstormer"), None);
    let bare = seed("claude", None, None);
    assert_eq!(
        names(&profiled, None),
        pair("brainstormer", "brainstormer (@bright-river)")
    );
    assert_eq!(names(&bare, None), pair("claude", "claude (@bright-river)"));
    assert_eq!(
        names(&profiled, Some("auth")),
        pair("#auth", "brainstormer (@bright-river)")
    );
}

#[test]
fn fork_posture_degrades_missing_profile_to_bare() {
    let seed = seed("claude", Some("retired"), Some(PermissionMode::Yolo));

    let posture =
        posture_with_profiles(&seed, &ProfilesConfig::default()).expect("bare degraded posture");

    assert_eq!(posture.launch.args, vec!["--dangerously-skip-permissions"]);
    assert!(matches!(
        posture.degraded,
        Some(PostureDegrade::Unresolved { .. })
    ));
}

#[test]
fn fork_posture_replays_recorded_code_mode_and_carries_it_on_bare_fallback() {
    let codex_on = ["-c", "features.code_mode_only=true"];
    let codex_off = [
        "-c",
        "features.code_mode=false",
        "-c",
        "features.code_mode_only=false",
    ];
    let has = |args: &[String], needle: &[&str]| {
        args.windows(needle.len())
            .any(|win| win.iter().zip(needle).all(|(a, b)| a == b))
    };

    let mut results = Vec::new();
    for (profile_toml, recorded, want_launch, want_record) in [
        (
            "agent = \"codex\"\ncode-mode = false",
            Some(Some(true)),
            Some(true),
            Some(true),
        ),
        (
            "agent = \"codex\"\ncode-mode = true",
            Some(Some(false)),
            Some(false),
            Some(false),
        ),
        (
            "agent = \"codex\"\ncode-mode = false",
            Some(None),
            Some(false),
            None,
        ),
        (
            "agent = \"codex\"\ncode-mode = false",
            None,
            Some(false),
            None,
        ),
    ] {
        let mut s = seed("codex", Some("coder"), None);
        s.launch.record = recorded.map(|code_mode| {
            Box::new(rimz::agents::LaunchRecord {
                code_mode,
                ..Default::default()
            })
        });
        let profs = profiles("coder", toml::from_str(profile_toml).unwrap());
        let posture = posture_with_profiles(&s, &profs).unwrap();
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        apply_fork_posture(&mut s, &posture);
        results.push((
            (profile_toml, recorded),
            (
                posture.launch.code_mode,
                posture.launch.record.as_deref().and_then(|r| r.code_mode),
                s.launch.code_mode,
                s.launch.record.as_deref().and_then(|r| r.code_mode),
                has(&posture.launch.args, &codex_on),
                has(&posture.launch.args, &codex_off),
            ),
            (
                want_launch,
                want_record,
                want_launch,
                want_record,
                want_launch == Some(true),
                want_launch == Some(false),
            ),
        ));
    }
    assert_eq!(
        results
            .iter()
            .map(|(k, got, _)| (*k, *got))
            .collect::<Vec<_>>(),
        results
            .iter()
            .map(|(k, _, want)| (*k, *want))
            .collect::<Vec<_>>(),
    );

    // Missing profile degrades to bare while keeping recorded code_mode and its switch argv.
    let mut bare_codex = seed("codex", Some("retired"), None);
    bare_codex.launch.record = Some(Box::new(rimz::agents::LaunchRecord {
        code_mode: Some(true),
        ..Default::default()
    }));
    let degraded = posture_with_profiles(&bare_codex, &ProfilesConfig::default()).unwrap();
    assert!(degraded.degraded.is_some());
    apply_fork_posture(&mut bare_codex, &degraded);
    assert_eq!(
        (
            degraded.launch.code_mode,
            degraded.launch.record.as_deref().and_then(|r| r.code_mode),
            bare_codex.launch.code_mode,
            bare_codex
                .launch
                .record
                .as_deref()
                .and_then(|r| r.code_mode),
            has(&degraded.launch.args, &codex_on),
        ),
        (Some(true), Some(true), Some(true), Some(true), true)
    );
}

#[test]
fn fork_posture_keeps_bare_source_permission_argv() {
    let seed = seed("claude", None, Some(PermissionMode::Yolo));

    let posture = posture_with_profiles(&seed, &ProfilesConfig::default()).expect("bare posture");

    assert_eq!(posture.launch.args, vec!["--dangerously-skip-permissions"]);
    assert_eq!(posture.launch.mode, Some(PermissionMode::Yolo));
    assert_eq!(posture.degraded, None);
}

#[test]
fn fork_validation_refuses_subagents() {
    let mut agent = source("session-1");
    agent.parent_agent_id = Some(AgentSessionId::from("parent-1"));

    let err =
        validate_fork_source(&agent, None, &NO_ACCOUNTS, |_| true, |_| true).expect_err("subagent");

    assert!(err.to_string().contains("fork its parent"));
}

#[test]
fn fork_validation_refuses_provisional_sessions() {
    let agent = source("launch_123");

    let err = validate_fork_source(&agent, None, &NO_ACCOUNTS, |_| true, |_| true)
        .expect_err("provisional");

    assert!(err.to_string().contains("has not registered"));
}

#[test]
fn fork_validation_refuses_missing_session_file() {
    let agent = source("session-1");

    let err = validate_fork_source(&agent, None, &NO_ACCOUNTS, |_| false, |_| true)
        .expect_err("session file");

    assert!(err.to_string().contains("conversation file is gone"));
}

#[test]
fn fork_validation_refuses_missing_worktree() {
    let mut unrecorded = source("session-1");
    unrecorded.worktree_path = None;
    let err = validate_fork_source(&unrecorded, None, &NO_ACCOUNTS, |_| true, |_| true)
        .expect_err("recorded worktree");
    assert!(err.to_string().contains("no recorded worktree"));

    let missing = source("session-1");
    let err = validate_fork_source(&missing, None, &NO_ACCOUNTS, |_| true, |_| false)
        .expect_err("worktree path");
    assert!(
        err.to_string()
            .contains("worktree `/repo/worktree` is gone")
    );
}

#[test]
fn fork_validation_inherits_lane_identity_and_drops_cohort_identity() {
    let mut agent = source("session-1");
    agent.checkout = Some("/target".into());
    agent.add_dirs = vec!["/target".into()];
    agent.untrusted_checkout = true;
    agent.record = Some(Box::new(
        serde_json::from_value(serde_json::json!({
            "model": null, "effort": null, "agent": null,
            "loop_section": "The original loop fire"
        }))
        .unwrap(),
    ));
    agent.profile = Some("planner".to_owned());
    agent.channel = Some("auth".to_owned());
    agent.team = Some("forge".to_owned());
    agent.role = Some("coder".to_owned());
    agent.mode = Some(rimz::agents::PermissionMode::Yolo);
    agent.tier = Some(Box::new(rimz::agents::TierStamp {
        tier: rimz::config::tiers::ModelTier::Senior,
        model: "gpt-6-astra".to_owned(),
        used_tier: None,
        unbuildable: Vec::new(),
        skipped: Vec::new(),
    }));

    agent.login = Some("work".parse().unwrap());
    let seed = validate_fork_source(
        &agent,
        None,
        &codex_accounts("standalone"),
        |_| true,
        |_| true,
    )
    .expect("valid fork");

    assert_eq!(seed.launch.login, agent.login);
    assert_eq!(seed.launch.checkout, agent.checkout);
    assert_eq!(seed.launch.add_dirs, agent.add_dirs);
    assert!(seed.launch.untrusted_checkout);
    assert_eq!(seed.source_session_id, AgentSessionId::from("session-1"));
    assert_eq!(seed.cwd, PathBuf::from("/repo/worktree"));
    assert_eq!(seed.launch.profile.as_deref(), Some("planner"));
    assert_eq!(seed.launch.mode, Some(rimz::agents::PermissionMode::Yolo));
    assert_eq!(seed.launch.tier, agent.tier);
    assert_eq!(seed.launch.team, None);
    assert_eq!(seed.launch.role, None);
    assert_eq!(seed.launch.model, None);
    assert_eq!(seed.launch.effort, None);
    let record = serde_json::to_value(&seed.launch.record).unwrap();
    assert!(record["notes"].is_null() && record["loop_section"].is_null());
    assert_eq!(seed.launch.launch_depth, None);
}

#[test]
fn fork_keeps_the_sources_stored_lane_when_its_path_has_moved() {
    let mut agent = source("session-1");
    let stored: rimz::ids::Lane = serde_json::from_value(
        serde_json::json!({"home": "worktree", "path": "/repo-wt/auth", "name": "design"}),
    )
    .expect("lane");
    agent.lane = Some(stored.clone());
    agent.channel = Some("other".to_owned());

    let seed =
        validate_fork_source(&agent, None, &NO_ACCOUNTS, |_| true, |_| true).expect("valid fork");

    assert_eq!(seed.cwd, PathBuf::from("/repo/worktree"));
    assert_eq!(seed.launch.lane, Some(stored));
}

#[test]
fn fork_validation_inherits_the_callers_automation_not_the_sources() {
    use rimz::agents::Automation;
    use rimz::ids::WorkflowRunId;
    use rimz::store::workflow_run::{self, Bounds, LogCursor, Origin, Record, Starter};

    const CASE_ENV: &str = "RIMZ_TEST_FORK_AUTOMATION_CASE";
    const ROOM_ENV: &str = "RIMZ_TEST_FORK_AUTOMATION_ROOM";
    let test_name = concat!(
        module_path!(),
        "::fork_validation_inherits_the_callers_automation_not_the_sources"
    )
    .split_once("::")
    .expect("test module has a crate prefix")
    .1;

    if let Ok(case) = std::env::var(CASE_ENV) {
        let room = PathBuf::from(std::env::var(ROOM_ENV).unwrap());
        let state = rimz::StatePaths::for_project_root(&room).unwrap();
        let seed_for = |agent: &AgentState, caller: Option<&AgentState>| {
            let automation = fork_automation(&state, caller)?;
            validate_fork_source(agent, automation, &NO_ACCOUNTS, |_| true, |_| true)
                .map(|seed| seed.launch.automation)
        };
        let mut loop_source = source("session-1");
        loop_source.automation = Some(Automation::Loop);
        let mut workflow_source = source("session-2");
        workflow_source.automation = Some(Automation::Workflow {
            workflow: "source-flow".into(),
            step: "agent".into(),
            depth: Some(0),
            tier: None,
        });
        match case.as_str() {
            "outside-workflow" => {
                let mut caller = source("caller");
                let workflow_stamp = Some(Automation::Workflow {
                    workflow: "review".into(),
                    step: "build".into(),
                    depth: None,
                    tier: Some(rimz::agents::WorkflowTier::Machine),
                });
                let inherited_stamp = Some(Automation::Workflow {
                    workflow: "review".into(),
                    step: "build".into(),
                    depth: None,
                    tier: Some(rimz::agents::WorkflowTier::Doorway),
                });
                let mut actual = Vec::new();
                for (agent, automation) in [
                    (&loop_source, None),
                    (&workflow_source, Some(Automation::Loop)),
                    (&loop_source, workflow_stamp),
                ] {
                    caller.automation = automation;
                    actual.push(seed_for(agent, Some(&caller)).unwrap());
                }
                actual.push(seed_for(&loop_source, None).unwrap());
                assert_eq!(
                    actual,
                    vec![None, Some(Automation::Loop), inherited_stamp, None]
                );
            }
            "step-command" => {
                let got = seed_for(&loop_source, None)
                    .expect("workflow step command must stamp fork with calling run");
                assert_eq!(
                    got,
                    Some(Automation::Workflow {
                        workflow: "nightly".into(),
                        step: "shell".into(),
                        depth: Some(2),
                        tier: Some(rimz::agents::WorkflowTier::Doorway),
                    })
                );
            }
            "step-agent" => {
                let mut caller = source("caller");
                caller.automation = Some(Automation::Workflow {
                    workflow: "review".into(),
                    step: "build".into(),
                    depth: Some(1),
                    tier: Some(rimz::agents::WorkflowTier::Machine),
                });
                let got = seed_for(&loop_source, Some(&caller))
                    .expect("step agent fork must inherit caller automation at doorway tier");
                assert_eq!(
                    got,
                    Some(Automation::Workflow {
                        workflow: "review".into(),
                        step: "build".into(),
                        depth: Some(1),
                        tier: Some(rimz::agents::WorkflowTier::Doorway),
                    })
                );
            }
            "malformed-run-id" => {
                let err = seed_for(&loop_source, None)
                    .expect_err("malformed RIMZ_WORKFLOW_RUN must fail fast");
                assert_eq!(
                    err.to_string(),
                    "invalid RIMZ_WORKFLOW_RUN `not-a-run-id`; nothing was launched"
                );
            }
            other => panic!("unknown case {other}"),
        }
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let rimz_home = tmp.path().join("rimz-home");
    let room = tmp.path().join("room");
    std::fs::create_dir_all(&rimz_home).unwrap();
    std::fs::create_dir_all(&room).unwrap();
    let state = rimz::StatePaths::for_project_root_under(&room, &rimz_home).unwrap();
    let wf_id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000011").unwrap();
    let run_paths = state.workflow_run(&wf_id);
    std::fs::create_dir_all(&run_paths.home).unwrap();
    let record = Record {
        version: workflow_run::VERSION,
        id: wf_id.clone(),
        origin: Origin::Name("nightly".to_owned()),
        checkout: room.clone(),
        args: None,
        engine: 1,
        bounds: Bounds {
            launches: 10,
            steps: 100,
            parallel: 4,
            timeout: None,
            expires: None,
            paused: None,
        },
        give_up: None,
        skip_capacity: false,
        launches: 0,
        files: 0,
        log: LogCursor::default(),
        display_log: 0,
        journal: 0,
        covered: None,
        open: Default::default(),
        owed: Vec::new(),
        ended: None,
        created_at: jiff::Timestamp::UNIX_EPOCH,
        starter: Starter::Hand,
        booked_tier: None,
        parent_run: None,
        depth: 2,
        report: false,
    };
    std::fs::write(&run_paths.record, serde_json::to_vec(&record).unwrap()).unwrap();

    let cases: &[(&str, Option<&str>, Option<&str>)] = &[
        ("outside-workflow", None, None),
        ("step-command", Some(wf_id.as_str()), None),
        ("step-agent", Some("not-a-run-id"), Some("claude")),
        ("malformed-run-id", Some("not-a-run-id"), None),
    ];
    let mut failures = Vec::new();
    for &(case, wf_run, agent_kind) in cases {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", test_name, "--nocapture"])
            .env(CASE_ENV, case)
            .env(ROOM_ENV, &room)
            .env("RIMZ_HOME", &rimz_home)
            .env("HOME", tmp.path())
            .env_remove("RIMZ_UNIT_TEST_RIMZ_HOME");
        match wf_run {
            Some(value) => {
                cmd.env("RIMZ_WORKFLOW_RUN", value);
            }
            None => {
                cmd.env_remove("RIMZ_WORKFLOW_RUN");
            }
        }
        match agent_kind {
            Some(value) => {
                cmd.env("RIMZ_AGENT_KIND", value);
            }
            None => {
                cmd.env_remove("RIMZ_AGENT_KIND");
            }
        }
        let output = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || !stdout.contains("1 passed") {
            failures.push(format!(
                "{case}: status={} stdout={stdout} stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr),
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "fork automation failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn fork_validation_inherits_the_source_chain_generation() {
    let mut agent = source("session-1");
    agent.launch_depth = Some(3);
    agent.launched_by = Some(rimz::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("launcher"),
    });

    let seed =
        validate_fork_source(&agent, None, &NO_ACCOUNTS, |_| true, |_| true).expect("valid fork");

    assert_eq!(seed.launch.launch_depth, Some(3));
    assert_eq!(seed.launch.launched_by, None);
    assert_eq!(seed.launch.parent_agent_id, None);
}

#[test]
fn fork_validation_records_the_source_profile_doorway_transitively() {
    let mut actual = Vec::new();
    for (child, recorded, peer, team_role) in [
        (true, false, false, false),
        (true, false, false, true),
        (false, true, false, false),
        (false, false, false, false),
        (false, false, true, false),
    ] {
        let mut agent = source("session-1");
        if child || peer || recorded {
            agent.launch_depth = Some(1);
        }
        if child {
            agent.parent_agent_id = Some("parent".into());
        }
        if team_role {
            agent.team = Some("forge".into());
            agent.role = Some("coder".into());
        }
        if recorded {
            agent.profile_scope = Some(ProfileScope::Subagents);
        }
        let seed = validate_fork_source(&agent, None, &NO_ACCOUNTS, |_| true, |_| true).unwrap();
        actual.push(seed.launch.profile_scope);
    }
    assert_eq!(
        actual,
        [
            Some(ProfileScope::Subagents),
            Some(ProfileScope::Subagents),
            Some(ProfileScope::Subagents),
            None,
            None,
        ]
    );
}

#[test]
fn fork_replays_legacy_record_agent_per_d6_and_leaves_source_row_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("agents")).unwrap();
    for (name, body) in [
        ("claude", "---\ndescription: Claude base\n---\nClaude.\n"),
        ("codex", "---\ndescription: Codex base\n---\nCodex.\n"),
        (
            "opencode",
            "---\ndescription: OpenCode base\n---\nOpenCode.\n",
        ),
        (
            "worker",
            "---\ndescription: Worker\nharness: claude\nmodel: opus\neffort: high\ncapabilities: [read]\n---\nWork.\n",
        ),
        (
            "oc_worker",
            "---\ndescription: OC Worker\nharness: opencode\ncapabilities: [read]\n---\nOC work.\n",
        ),
        (
            "astra",
            "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ncapabilities: [read]\n---\nAstra.\n",
        ),
    ] {
        std::fs::write(dir.path().join(format!("agents/{name}.md")), body).unwrap();
    }
    let machine =
        rimz::config::MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path())
            .unwrap();
    let effective =
        rimz::config::effective::load_with_roots(&machine, dir.path(), &dir.path().join("home"))
            .unwrap();
    let mini_args: Vec<String> = rimz::agents::find_runtime("opencode-mini")
        .unwrap()
        .variant
        .unwrap()
        .args
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();

    for (
        label,
        kind,
        profile,
        model,
        effort,
        legacy_agent,
        want_mini,
        want_harness,
        want_discard,
    ) in [
        (
            "same-kind variant",
            "opencode",
            "oc_worker",
            "anthropic/claude-sonnet-4-5",
            "high",
            "opencode-mini",
            true,
            Some("opencode-mini"),
            None,
        ),
        (
            "other kind",
            "claude",
            "worker",
            "opus",
            "medium",
            "codex",
            false,
            None,
            Some("codex"),
        ),
        (
            "profile name",
            "codex",
            "worker",
            "sol",
            "high",
            "astra",
            false,
            None,
            Some("astra"),
        ),
    ] {
        let mut src = source("src-1");
        src.kind = AgentKind::new_unchecked(kind);
        src.profile = Some(profile.into());
        src.record = Some(Box::new(rimz::agents::LaunchRecord {
            model: Some(model.into()),
            effort: Some(effort.into()),
            agent: Some(legacy_agent.into()),
            ..Default::default()
        }));
        let original_source_record = src.record.clone();

        let mut fork_seed =
            validate_fork_source(&src, None, &NO_ACCOUNTS, |_| true, |_| true).expect("fork seed");
        let posture = super::fork_posture(&fork_seed, &effective, &Default::default()).unwrap();
        assert!(
            posture.degraded.is_none(),
            "{label}: {:?}",
            posture.degraded
        );
        super::apply_fork_posture(&mut fork_seed, &posture);

        // Source row's legacy record is untouched; only the fork's record is converted.
        assert_eq!(
            src.record, original_source_record,
            "source untouched {label}"
        );
        let rec = fork_seed.launch.record.as_ref().expect("fork record");
        assert_eq!(rec.agent, None, "fork agent cleared {label}");
        assert_eq!(rec.harness.as_deref(), want_harness, "fork harness {label}");
        assert_eq!(rec.model.as_deref(), Some(model), "fork model {label}");
        assert_eq!(rec.effort.as_deref(), Some(effort), "fork effort {label}");

        let exec = posture.launch.exec_request(
            fork_seed.kind.clone(),
            rimz::harness::launch::ExecAction::Fork {
                session_id: fork_seed.source_session_id.to_string(),
                extra_args: Vec::new(),
            },
        );
        let rimz::harness::launch::ExecAction::Fork { extra_args, .. } = &exec.action else {
            panic!("expected fork action");
        };
        assert_eq!(
            extra_args.starts_with(&mini_args),
            want_mini,
            "fork mini {label}: {extra_args:?}"
        );
        assert_eq!(
            exec.discarded_legacy_agent.as_deref(),
            want_discard,
            "fork discard {label}"
        );
    }
}

#[test]
fn fork_preserves_stamped_auto_approve_mode() {
    use rimz::agents::PermissionMode::{Auto, AutoApprove};

    let dir = tempfile::tempdir().unwrap();
    let machine = rimz::config::MachineConfig::default();
    let effective =
        rimz::config::effective::load_with_roots(&machine, dir.path(), &dir.path().join("home"))
            .unwrap();
    let mut src = rimz::testkit::agent_state("claude", "src-aa", jiff::Timestamp::UNIX_EPOCH);
    src.worktree_path = Some(dir.path().display().to_string());
    src.mode = Some(AutoApprove);

    let mut fork_seed =
        validate_fork_source(&src, None, &NO_ACCOUNTS, |_| true, |_| true).expect("fork seed");
    assert_eq!(fork_seed.launch.mode, Some(AutoApprove));
    let posture = super::fork_posture(&fork_seed, &effective, &Default::default()).unwrap();
    assert_eq!(posture.launch.mode, Some(AutoApprove));
    assert_eq!(
        posture.launch.args,
        rimz::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );
    super::apply_fork_posture(&mut fork_seed, &posture);
    assert_eq!(fork_seed.launch.mode, Some(AutoApprove));
}

#[test]
fn fork_seat_request_carries_profile_account_and_isolation_override() {
    use rimz::config::Isolation;
    use rimz::harness::plan::ResumeLaunchPosture;
    use rimz::harness::seat::SeatRequest;

    let mut agent = source("session-iso");
    agent.name = Some("x".to_owned());
    agent.profile = Some("~coder".to_owned());
    agent.login = Some("work".parse().unwrap());
    agent.isolation = Some(Isolation::Scoped);

    let fork_seed =
        validate_fork_source(&agent, None, &codex_accounts("shared"), |_| true, |_| true)
            .expect("fork seed");
    let posture = ResumePosture {
        launch: ResumeLaunchPosture {
            model: Some("gpt-5.4".to_owned()),
            effort: Some("high".to_owned()),
            mode: Some(PermissionMode::Auto),
            fast: Some(true),
            ..Default::default()
        },
        degraded: None,
    };
    assert_eq!(
        fork_seat_request(&fork_seed, &posture, None),
        SeatRequest {
            profile: Some("coder".to_owned()),
            harness: rimz::agents::find_runtime("codex"),
            model: Some("gpt-5.4".to_owned()),
            effort: Some("high".to_owned()),
            account: Some("work".parse().unwrap()),
            mode: Some(PermissionMode::Auto),
            isolation: Some(Isolation::Scoped),
            fast: Some(true),
            ..Default::default()
        }
    );
    assert_eq!(
        fork_seat_request(&fork_seed, &posture, Some(Isolation::Sandbox)),
        SeatRequest {
            profile: Some("coder".to_owned()),
            harness: rimz::agents::find_runtime("codex"),
            model: Some("gpt-5.4".to_owned()),
            effort: Some("high".to_owned()),
            account: Some("work".parse().unwrap()),
            mode: Some(PermissionMode::Auto),
            isolation: Some(Isolation::Sandbox),
            fast: Some(true),
            ..Default::default()
        }
    );

    let bare_seed = seed("codex", None, None);
    let empty_posture = ResumePosture {
        launch: ResumeLaunchPosture::default(),
        degraded: None,
    };
    assert_eq!(
        fork_seat_request(&bare_seed, &empty_posture, Some(Isolation::Host)),
        SeatRequest {
            profile: Some("codex".to_owned()),
            harness: rimz::agents::find_runtime("codex"),
            account: Some(rimz::ids::LoginName::default()),
            isolation: Some(Isolation::Host),
            ..Default::default()
        }
    );
}

#[test]
fn fork_does_not_copy_source_labels_and_applies_posture_labels() {
    let mut agent = source("session-labeled");
    agent.labels = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut fork_seed =
        validate_fork_source(&agent, None, &codex_accounts("shared"), |_| true, |_| true)
            .expect("fork seed");
    assert!(fork_seed.launch.labels.is_empty());

    let dir = tempfile::tempdir().unwrap();
    let machine = rimz::config::MachineConfig::default();
    let effective =
        rimz::config::effective::load_with_roots(&machine, dir.path(), &dir.path().join("home"))
            .unwrap();
    let mut posture =
        fork_posture(&fork_seed, &effective, &Default::default()).expect("fork posture");
    assert!(posture.launch.labels.is_empty());

    let evaluated_labels: std::collections::BTreeSet<String> =
        ["acct:fork"].into_iter().map(str::to_owned).collect();
    posture.launch.labels = evaluated_labels.clone();
    super::apply_fork_posture(&mut fork_seed, &posture);
    assert_eq!(fork_seed.launch.labels, evaluated_labels);
}
