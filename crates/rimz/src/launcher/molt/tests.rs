use super::*;
use crate::agents::PermissionMode;
use crate::store::writer::AgentLaunchName;

fn resolve_molt_test_posture(
    agent: &AgentState,
    peers: &[AgentState],
    machine: &crate::config::MachineConfig,
    effective: &crate::config::effective::LaunchAgents,
    overrides: &MoltOverrides,
    room: Option<(&crate::RuntimePaths, &crate::StatePaths)>,
    report: &mut impl FnMut(String) -> std::io::Result<()>,
) -> Result<(AgentKind, ResumePosture)> {
    let spec = replacement_spec(agent, peers, machine, effective)?;
    let seat = replacement_seat_request(spec.spec.clone(), agent, overrides)?;
    let availability = room.map(|(runtime, state)| {
        std::sync::Arc::new(crate::harness::plan::LaunchAvailability::read_for(
            runtime,
            state,
            machine,
            jiff::Timestamp::now(),
            [crate::ids::LoginKey::new(
                agent.kind.clone(),
                agent.login.clone().unwrap_or_default(),
            )],
        ))
    });
    let finalized = resolve_molt_seat_cell(
        &seat,
        &seat,
        agent,
        &spec,
        machine,
        effective,
        availability.as_ref(),
    )
    .map_err(|err| MoltErr::other(err.source))?;
    for warning in &finalized.warnings {
        report(warning.to_string())?;
    }
    Ok((
        finalized.cell.kind.clone(),
        ResumePosture {
            launch: crate::harness::plan::ResumeLaunchPosture::from(&finalized.cell),
            degraded: None,
        },
    ))
}

fn loaded_molt_fixture(
    defs: &[(&str, &str)],
    repo_defs: &[(&str, &str)],
) -> (
    tempfile::TempDir,
    crate::config::MachineConfig,
    crate::config::effective::LaunchAgents,
) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("subagents")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    for (kind, extra) in [
        ("claude", "tools: [Read]\n"),
        ("codex", "tools: [Read]\n"),
        ("opencode", ""),
    ] {
        std::fs::write(
            home.join(format!("agents/{kind}.md")),
            format!("---\ndescription: {kind} base\n{extra}---\n{kind} house.\n"),
        )
        .unwrap();
    }
    for (rel, body) in defs {
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "unexpected definition errors: {:?}",
        machine.notices.definition_errors
    );
    if !repo_defs.is_empty() {
        for (rel, body) in repo_defs {
            let path = project.join(".rimz").join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        crate::trust::grant_with_roots(&project, &home).unwrap();
    }
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    assert!(
        effective.project_definition_errors().is_empty(),
        "unexpected project definition errors: {:?}",
        effective.project_definition_errors()
    );
    (dir, machine, effective)
}

#[test]
fn replacement_resolves_child_fork_overrides_and_refuses_incompatible_harness() {
    let (_dir, machine, effective) = loaded_molt_fixture(
        &[(
            "subagents/worker.md",
            "---\ndescription: Worker\nharness: claude\nmodel: opus\neffort: high\n---\n",
        )],
        &[],
    );
    let mut agent = crate::testkit::agent_state("claude", "fork", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());
    agent.profile_scope = Some(ProfileScope::Subagents);

    // Harness alone refuses with the subagent profile's facts; pairing `--harness codex` with
    // Claude's `opus` refuses as an incompatible model.
    let alone_err = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("codex").unwrap()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .unwrap_err()
    .to_string();
    assert!(
        alone_err.contains("Subagent profile `worker` runs `opus`, a Claude model")
            && alone_err.contains("`harness` alone does not change the model"),
        "{alone_err}"
    );
    let incompat_err = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("codex").unwrap()),
            model: Some("opus".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .unwrap_err()
    .to_string();
    assert!(
        incompat_err.contains("`opus` is a Claude model")
            && incompat_err.contains("harness `codex` cannot run it"),
        "{incompat_err}"
    );

    // Passing a codex `--model` alongside `--harness codex` succeeds.
    let actual = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("codex").unwrap()),
            model: Some("gpt-6.1-sol".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .map(|(kind, posture)| (kind.to_string(), posture.launch.model))
    .map_err(|error| error.to_string());
    assert_eq!(actual, Ok(("codex".into(), Some("gpt-6.1-sol".into()))));

    // `--model` alone and `--effort` alone each change the replacement's model or effort.
    let (kind, model_only) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            model: Some("sonnet".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .expect("molt with --model alone");
    assert_eq!(kind.as_str(), "claude");
    assert_eq!(model_only.launch.model.as_deref(), Some("sonnet"));
    assert_eq!(model_only.launch.effort.as_deref(), Some("high"));

    let (kind, effort_only) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            effort: Some("low".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .expect("molt with --effort alone");
    assert_eq!(kind.as_str(), "claude");
    assert_eq!(effort_only.launch.model.as_deref(), Some("opus"));
    assert_eq!(effort_only.launch.effort.as_deref(), Some("low"));
}

#[test]
fn replacement_on_model_inherit_child_uses_replacement_kind_base_without_parent() {
    let (_dir, machine, effective) = loaded_molt_fixture(
        &[
            (
                "agents/claude.md",
                "---\ndescription: Claude base\nmodel: sonnet\ntools: [Read]\n---\nClaude base.\n",
            ),
            (
                "subagents/general.md",
                "---\ndescription: General\nmodel: inherit\neffort: low\ncapabilities: [read]\n---\nGeneral.\n",
            ),
        ],
        &[],
    );
    let mut agent = crate::testkit::agent_state("claude", "fork", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("general".into());
    agent.profile_scope = Some(ProfileScope::Subagents);
    // Molt with harness alone on a `model: inherit` child refuses; passing a model succeeds
    // without leaking `inherit` into launch args.
    let err = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("claude").unwrap()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .expect_err("molt with --harness claude alone on model: inherit child must refuse")
    .to_string();
    assert!(
        err.contains("Subagent profile `general` inherits your model"),
        "{err}"
    );
    let (kind, posture) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("claude").unwrap()),
            model: Some("sonnet".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .expect("molt with --harness claude --model sonnet on model: inherit child");
    assert_eq!(kind.as_str(), "claude");
    assert_eq!(posture.launch.model.as_deref(), Some("sonnet"));
    assert!(
        !posture.launch.args.iter().any(|arg| arg == "inherit"),
        "{:?}",
        posture.launch.args
    );
}

#[test]
fn mini_molt_rebases_the_variant_without_losing_the_role() {
    let (_dir, machine, effective) = loaded_molt_fixture(
        &[(
            "agents/worker.md",
            "---\ndescription: Mini worker\nharness: opencode-mini\n---\n",
        )],
        &[],
    );
    let mut agent = crate::testkit::agent_state("opencode", "mini", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());
    let harness_alone = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("opencode").unwrap()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .expect_err("molt with harness alone must refuse")
    .to_string();
    assert!(
        harness_alone.contains("keeps its own harness under any model"),
        "{harness_alone}"
    );
    let actual = ["opencode-mini", "opencode"].map(|harness| {
        resolve_molt_test_posture(
            &agent,
            &[],
            &machine,
            &effective,
            &MoltOverrides {
                harness: Some(agents::resolve_harness(harness).unwrap()),
                model: Some("sonnet".into()),
                ..Default::default()
            },
            None,
            &mut |_| Ok(()),
        )
        .map(|(kind, posture)| {
            let record = posture.launch.record.unwrap();
            (
                kind.to_string(),
                posture.launch.args.first().map(String::as_str) == Some("mini"),
                record.harness,
                record.agent,
            )
        })
        .map_err(|error| error.to_string())
    });
    assert_eq!(
        actual,
        [
            Ok(("opencode".into(), true, Some("opencode-mini".into()), None)),
            Ok(("opencode".into(), false, Some("opencode".into()), None)),
        ]
    );
}

#[test]
fn replacement_rebases_the_same_role_without_replaying_the_old_record() {
    let (_dir, machine, effective) = loaded_molt_fixture(
        &[(
            "agents/codex.md",
            "---\ndescription: codex base\nauto-compact: 200k\ntools: [Read]\n---\ncodex house.\n",
        )],
        &[
            (
                "agents/worker.md",
                "---\ndescription: Worker\nharness: claude\nmodel: opus\n---\nWorker.\n",
            ),
            (
                "agents/codex_worker.md",
                "---\ndescription: Codex worker\nharness: codex\nmodel: gpt-6.1-sol\n---\nCodex.\n",
            ),
            (
                "teams/forge.md",
                "---\ndescription: Forge\nleader: coder\nstages: [Work]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Work]\n---\nKeep the role's job\n",
            ),
        ],
    );
    let mut agent = crate::testkit::agent_state("claude", "old", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("~forge.coder".into());
    agent.team = Some("forge".into());
    agent.role = Some("coder".into());
    agent.mode = Some(PermissionMode::Ask);
    agent.isolation = Some(crate::config::Isolation::Scoped);
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("old-record".into()),
        effort: Some("xhigh".into()),
        fast: Some(true),
        code_mode: None,
        harness: None,
        agent: None,
        auto_compact: None,
        loop_section: None,
    }));
    let mut record = serde_json::to_value(&agent.record).unwrap();
    record["loop_section"] = "The original loop fire".into();
    agent.record = serde_json::from_value(record).unwrap();
    let (kind, posture) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("codex").unwrap()),
            model: Some("gpt-6.1-sol".into()),
            effort: Some("medium".into()),
        },
        None,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(kind.as_str(), "codex");
    assert_eq!(posture.launch.model.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(posture.launch.effort.as_deref(), Some("medium"));
    assert_eq!(posture.launch.fast, None);
    assert_eq!(
        serde_json::to_value(&posture.launch.record).unwrap()["loop_section"],
        "The original loop fire",
        "replacement molt keeps the original loop context"
    );
    assert_eq!(
        serde_json::to_value(posture.launch.record.as_ref().unwrap()).unwrap()["auto_compact"],
        200_000
    );
    assert_eq!(posture.launch.mode, agent.mode);
    assert_eq!(posture.launch.isolation, agent.isolation);
    let appended: String = posture
        .launch
        .append_system_prompt_files
        .iter()
        .map(|src| std::fs::read_to_string(src.origin()).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(appended.contains("Keep the role's job"), "{appended}");
    assert_eq!(
        posture.launch.record.as_ref().unwrap().harness.as_deref(),
        Some("codex")
    );
    assert_eq!(posture.launch.record.as_ref().unwrap().agent, None);
}

#[test]
fn molt_under_already_recorded_harness_does_not_duplicate_crafts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("agents")).unwrap();
    std::fs::write(
        dir.path().join("agents/claude.md"),
        "---\ndescription: Claude\n---\nClaude base.",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("agents/codex.md"),
        "---\ndescription: Codex\n---\nCodex base.",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: claude\nmodel: opus\ntools: [Read]\n---\nWorker craft.",
    )
    .unwrap();
    let mut machine = crate::config::MachineConfig::default();
    let loaded = crate::config::definitions::load(
        dir.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &dir.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    machine.agents.profiles = loaded.agent_profiles;
    let effective =
        crate::config::effective::load_with_roots(&machine, dir.path(), dir.path()).unwrap();
    let mut agent = crate::testkit::agent_state("codex", "old", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        harness: Some("codex".into()),
        model: Some("astra".into()),
        ..Default::default()
    }));
    let overrides = MoltOverrides {
        harness: Some(agents::resolve_harness("codex").unwrap()),
        model: Some("astra".into()),
        ..Default::default()
    };
    let (kind, first) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &overrides,
        None,
        &mut |_| Ok(()),
    )
    .unwrap();
    let (_, second) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &overrides,
        None,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(kind.as_str(), "codex");
    assert_eq!(first.launch.append_system_prompt_files.len(), 1);
    assert_eq!(
        first.launch.append_system_prompt_files,
        second.launch.append_system_prompt_files
    );
    assert_eq!(
        first.launch.record.as_ref().unwrap().harness.as_deref(),
        Some("codex")
    );
    assert_eq!(first.launch.record.as_ref().unwrap().agent, None);
}

#[test]
fn molt_request_copies_the_seat_and_lineage_without_opening_a_peer_turn() {
    let mut agent = crate::testkit::agent_state("claude", "session", jiff::Timestamp::UNIX_EPOCH);
    agent.name = Some("fox".into());
    agent.launch_id = Some("launch_old".into());
    agent.team = Some("forge".into());
    agent.role = Some("coder".into());
    agent.profile = Some("worker".into());
    agent.worktree_path = Some("/repo".into());
    crate::testkit::set_lane(&mut agent, "lane");
    agent.launch_group = Some("group".into());
    agent.launch_ordinal = Some(2);
    agent.launch_depth = Some(3);
    agent.loop_task = Some("fixer".into());
    agent.launched_by = Some(crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("codex"),
        agent_id: "launch_root".into(),
    });
    agent.profile_scope = Some(ProfileScope::Subagents);
    let posture = ResumePosture {
        launch: Default::default(),
        degraded: None,
    };
    let request = molt_request(&agent, &posture, Some("work".parse().unwrap()), None).unwrap();
    assert_eq!(request.launch.launch_depth, agent.launch_depth);
    assert_eq!(
        request.launch.launched_by.as_deref(),
        agent.launched_by.as_ref()
    );
    assert_eq!(request.launch.parent_agent_id, agent.parent_agent_id);
    assert_eq!(request.launch.parent_agent_kind, agent.parent_agent_kind);
    assert_eq!(request.launch.team, agent.team);
    assert_eq!(request.launch.role, agent.role);
    assert_eq!(request.launch.profile, agent.profile);
    assert_eq!(
        request
            .launch
            .lane
            .as_ref()
            .map(|lane| String::from(lane.routing_name())),
        Some("lane".to_owned())
    );
    assert_eq!(request.launch.launch_group, agent.launch_group);
    assert_eq!(request.launch.launch_ordinal, agent.launch_ordinal);
    assert_eq!(request.launch.loop_task, agent.loop_task);
    assert_eq!(
        request.login,
        crate::store::writer::LaunchLogin::Pinned("work".parse().unwrap())
    );
    assert_eq!(request.name, AgentLaunchName::Soft("fox".into()));
    assert!(request.run_id.is_none());
    assert_eq!(request.launch.profile_scope, Some(ProfileScope::Subagents));

    let default_req = molt_request(&agent, &posture, None, None).unwrap();
    assert_eq!(
        default_req.login,
        crate::store::writer::LaunchLogin::Pinned(crate::ids::LoginName::default())
    );
}

#[test]
fn plain_molt_takes_code_mode_from_profile_while_replaying_other_recorded_tuning() {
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
    for (profile_line, want) in [
        ("code-mode: off\n", Some(false)),
        ("code-mode: auto\n", None),
        ("", None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("rimz-home");
        std::fs::create_dir_all(home.join("agents")).unwrap();
        // Override the built-in codex harness base (which enables code-mode) so an omitted
        // profile field resolves to None.
        std::fs::write(
            home.join("agents/codex.md"),
            "---\ndescription: Codex base\ntools: [Read]\n---\nCodex base.\n",
        )
        .unwrap();
        std::fs::write(
            home.join("agents/coder.md"),
            format!("---\ndescription: Coder\nharness: codex\n{profile_line}---\n"),
        )
        .unwrap();
        let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
        let machine =
            crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
        let mut source = crate::testkit::agent_state("codex", "old", jiff::Timestamp::UNIX_EPOCH);
        source.profile = Some("coder".into());
        source.record = Some(Box::new(crate::agents::LaunchRecord {
            model: Some("gpt-5.4".into()),
            effort: Some("high".into()),
            fast: Some(true),
            code_mode: Some(true),
            ..Default::default()
        }));

        let (posture, warning) = plain_molt_posture(&source, &[], &workspace, &machine).unwrap();
        assert!(warning.is_none(), "{warning:?}");
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        let launch_req = molt_request(&source, &posture, None, None).unwrap();
        let exec_req = swap::relaunch_request(
            &source,
            &posture,
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            None,
            None,
        );
        let ExecAction::Launch { extra_args, .. } = &exec_req.action else {
            panic!("expected Launch action");
        };
        results.push((
            profile_line,
            (
                posture.launch.model.clone(),
                posture.launch.effort.clone(),
                posture.launch.fast,
                posture.launch.code_mode,
                posture.launch.record.as_deref().and_then(|r| r.code_mode),
                launch_req.launch.code_mode,
                launch_req
                    .launch
                    .record
                    .as_deref()
                    .and_then(|r| r.code_mode),
                exec_req.identity.params.code_mode,
                exec_req
                    .identity
                    .params
                    .record
                    .as_deref()
                    .and_then(|r| r.code_mode),
                has(extra_args, &codex_on),
                has(extra_args, &codex_off),
            ),
            (
                Some("gpt-5.4".to_owned()),
                Some("high".to_owned()),
                Some(true),
                want,
                want,
                want,
                want,
                want,
                want,
                false,
                want == Some(false),
            ),
        ));
    }
    assert_eq!(
        results
            .iter()
            .map(|(k, got, _)| (*k, got.clone()))
            .collect::<Vec<_>>(),
        results
            .iter()
            .map(|(k, _, want)| (*k, want.clone()))
            .collect::<Vec<_>>(),
    );

    // A record-less source molting under a profile with code-mode on/off also stamps a new record.
    for (profile_line, want) in [
        ("code-mode: on\n", Some(true)),
        ("code-mode: off\n", Some(false)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("rimz-home");
        std::fs::create_dir_all(home.join("agents")).unwrap();
        std::fs::write(
            home.join("agents/codex.md"),
            "---\ndescription: Codex base\ntools: [Read]\n---\nCodex base.\n",
        )
        .unwrap();
        std::fs::write(
            home.join("agents/coder.md"),
            format!("---\ndescription: Coder\nharness: codex\n{profile_line}---\n"),
        )
        .unwrap();
        let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
        let machine =
            crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
        let mut source = crate::testkit::agent_state("codex", "old", jiff::Timestamp::UNIX_EPOCH);
        source.profile = Some("coder".into());
        source.record = None;

        let (posture, warning) = plain_molt_posture(&source, &[], &workspace, &machine).unwrap();
        assert!(warning.is_none(), "{warning:?}");
        let launch_req = molt_request(&source, &posture, None, None).unwrap();
        let exec_req = swap::relaunch_request(
            &source,
            &posture,
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            None,
            None,
        );
        assert_eq!(
            (
                posture.launch.code_mode,
                posture.launch.record.as_deref().and_then(|r| r.code_mode),
                launch_req
                    .launch
                    .record
                    .as_deref()
                    .and_then(|r| r.code_mode),
                exec_req
                    .identity
                    .params
                    .record
                    .as_deref()
                    .and_then(|r| r.code_mode),
            ),
            (want, want, want, want),
            "{profile_line}"
        );
    }
}

#[test]
fn molt_keeps_source_account_on_same_kind_and_takes_room_account_on_other_kind() {
    let accounts: crate::config::AccountsConfig = toml::from_str(
        "[claude.work]\nhome = '/srv/claude-work'\nhistory = 'standalone'\n\
         [claude.personal]\nhome = '/srv/claude-personal'\nhistory = 'standalone'\n\
         [codex.team]\nhome = '/srv/codex-team'\n",
    )
    .unwrap();
    let mut source = crate::testkit::agent_state("claude", "session", jiff::Timestamp::UNIX_EPOCH);
    source.name = Some("fox".into());
    source.login = Some("personal".parse().unwrap());

    let broken_room = || {
        Err(agents::RoomLoginErr::Blocked(
            crate::trust::HeldItemRefusal::direct(
                crate::trust::ItemId::new(crate::trust::ItemKind::Account, "claude"),
                crate::trust::ItemState::Changed,
                None,
                None,
            ),
        ))
    };

    // Plain same-kind molt keeps source's stamp without reading the room.
    let login =
        molt_login(&source, &source.kind, broken_room, &accounts).expect("plain same-kind molt");
    assert_eq!(login.name().as_str(), "personal");

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("agents")).unwrap();
    let mut machine = crate::config::MachineConfig {
        accounts: accounts.clone(),
        ..Default::default()
    };
    let loaded = crate::config::definitions::load(
        dir.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &dir.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    machine.agents.profiles = loaded.agent_profiles;
    let effective =
        crate::config::effective::load_with_roots(&machine, dir.path(), dir.path()).unwrap();
    let (alias_kind, _) = resolve_molt_test_posture(
        &source,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("claude").unwrap()),
            model: Some("sonnet".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(alias_kind, source.kind);
    let login = molt_login(&source, &alias_kind, broken_room, &accounts)
        .expect("same-kind replacement molt");
    assert_eq!(login.name().as_str(), "personal");

    // Default stamp stays `default` on same-kind molt without reading the room.
    let mut default_source = source.clone();
    default_source.login = None;
    let login = molt_login(
        &default_source,
        &default_source.kind,
        broken_room,
        &accounts,
    )
    .expect("default same-kind molt");
    assert!(login.is_default());

    // Undeclared recorded account refuses on same-kind molt without offering `--account`.
    let mut removed = source.clone();
    removed.login = Some("removed".parse().unwrap());
    let err = molt_login(&removed, &removed.kind, broken_room, &accounts)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("removed")
            && err.contains("rimz accounts add claude removed")
            && !err.contains("--account")
            && !err.contains("accounts use"),
        "{err}"
    );

    // Cross-kind molt reads the room's account for the replacement kind.
    let codex_room = agents::RoomAccounts::from(crate::ids::RoomLogins::from([(
        AgentKind::new_unchecked("codex"),
        "team".parse().unwrap(),
    )]));
    let login = molt_login(
        &source,
        &AgentKind::new_unchecked("codex"),
        || Ok(codex_room),
        &accounts,
    )
    .expect("cross-kind molt");
    assert_eq!(login.name().as_str(), "team");
}

#[test]
fn molt_into_deepseek_replays_mode_and_warns_on_auto_to_ask_remap() {
    use crate::agents::PermissionMode::{Ask, Auto, Yolo};

    let (_dir, machine, effective) = loaded_molt_fixture(&[], &[]);
    let deepseek = agents::resolve_harness("deepseek").unwrap();

    // Pinning `--harness deepseek` on a fresh molt refuses with `NoModelSupport` whether or not a
    // model is also supplied.
    for model in [
        None,
        Some("deepseek-v4-pro".to_owned()),
        Some("opus".to_owned()),
    ] {
        let err = resolve_molt_test_posture(
            &crate::testkit::agent_state("claude", "src", jiff::Timestamp::UNIX_EPOCH),
            &[],
            &machine,
            &effective,
            &MoltOverrides {
                harness: Some(deepseek),
                model,
                ..Default::default()
            },
            None,
            &mut |_| Ok(()),
        )
        .expect_err("molt with --harness deepseek must refuse")
        .to_string();
        assert_eq!(
            err,
            "Harness `deepseek` takes no model, so `harness` cannot pin it; launch `deepseek` by \
             name instead."
        );
    }

    let overrides = MoltOverrides {
        effort: Some("high".into()),
        ..Default::default()
    };
    assert!(!overrides.is_empty());
    for (source_mode, expected_mode, expect_warning) in [
        (Some(Auto), Some(Ask), true),
        (Some(Yolo), Some(Yolo), false),
        (None, None, false),
    ] {
        let mut agent = crate::testkit::agent_state("deepseek", "src", jiff::Timestamp::UNIX_EPOCH);
        agent.mode = source_mode;
        let mut warnings = Vec::new();
        let (kind, posture) = resolve_molt_test_posture(
            &agent,
            &[],
            &machine,
            &effective,
            &overrides,
            None,
            &mut |message| {
                warnings.push(message);
                Ok(())
            },
        )
        .expect("molt deepseek with reachable effort override");
        assert_eq!(kind.as_str(), "deepseek");
        assert_eq!(posture.launch.mode, expected_mode, "{source_mode:?}");
        assert!(
            posture.launch.args.is_empty(),
            "{source_mode:?}: {:?}",
            posture.launch.args
        );
        let (remap_warnings, other_warnings): (Vec<&String>, Vec<&String>) = warnings
            .iter()
            .partition(|warning| warning.contains("automatic-approval"));
        assert_eq!(
            other_warnings.len(),
            1,
            "{source_mode:?}: expected effort-skip warning only: {other_warnings:?}"
        );
        assert!(
            other_warnings[0].contains("effort high is unsupported on deepseek"),
            "{source_mode:?}: {}",
            other_warnings[0]
        );
        if expect_warning {
            assert_eq!(
                remap_warnings,
                [
                    &"warning: `deepseek`: deepseek has no automatic-approval mode under RimZ; launching in ask mode".to_owned()
                ],
                "{source_mode:?}"
            );
        } else {
            assert!(
                remap_warnings.is_empty(),
                "{source_mode:?}: {remap_warnings:?}"
            );
        }
    }

    // Plain molt replay of a droid or deepseek session with a recorded harness still succeeds.
    for kind in ["droid", "deepseek"] {
        let replay_dir = tempfile::tempdir().unwrap();
        let home = replay_dir.path().join("rimz-home");
        std::fs::create_dir_all(home.join("agents")).unwrap();
        let workspace =
            crate::WorkspaceResolver::resolve_under(replay_dir.path(), None, &home).unwrap();
        let replay_machine =
            crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
        let mut agent =
            crate::testkit::agent_state(kind, "src-replay", jiff::Timestamp::UNIX_EPOCH);
        agent.record = Some(Box::new(crate::agents::LaunchRecord {
            harness: Some(kind.to_owned()),
            ..Default::default()
        }));
        let (posture, warning) = plain_molt_posture(&agent, &[], &workspace, &replay_machine)
            .expect("plain molt replay");
        assert!(warning.is_none(), "{kind}: {warning:?}");
        assert!(posture.degraded.is_none(), "{kind}: {:?}", posture.degraded);
        assert_eq!(
            posture
                .launch
                .record
                .as_deref()
                .and_then(|record| record.harness.as_deref()),
            Some(kind),
            "{kind}"
        );
    }
}

#[test]
fn molt_preserves_auto_approve_on_claude_and_warns_into_codex() {
    use crate::agents::PermissionMode::{Auto, AutoApprove};

    let (_dir, machine, effective) = loaded_molt_fixture(&[], &[]);
    let mut agent = crate::testkit::agent_state("claude", "src-aa", jiff::Timestamp::UNIX_EPOCH);
    agent.mode = Some(AutoApprove);

    // Claude -> Claude preserves AutoApprove with no remap warning.
    let mut warnings = Vec::new();
    let (kind, posture) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides::default(),
        None,
        &mut |message| {
            warnings.push(message);
            Ok(())
        },
    )
    .expect("molt claude -> claude");
    assert_eq!(kind.as_str(), "claude");
    assert_eq!(posture.launch.mode, Some(AutoApprove));
    assert!(warnings.is_empty(), "{warnings:?}");

    // Claude -> Codex remaps AutoApprove to Auto and warns that Codex stays manual.
    let mut warnings = Vec::new();
    let (kind, posture) = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("codex").unwrap()),
            model: Some("gpt-6.1-sol".into()),
            ..Default::default()
        },
        None,
        &mut |message| {
            warnings.push(message);
            Ok(())
        },
    )
    .expect("molt claude -> codex");
    assert_eq!(kind.as_str(), "codex");
    assert_eq!(posture.launch.mode, Some(Auto));
    assert!(
        warnings.iter().any(|w| w.contains("codex")
            && w.contains("stays manual")
            && w.contains("launching in auto mode")),
        "{warnings:?}"
    );
}

#[test]
fn molt_settles_recorded_mode_once_without_profile_remap_warning_and_keeps_role_label() {
    use crate::agents::PermissionMode::{Auto, Yolo};

    let (_dir, machine, effective) = loaded_molt_fixture(
        &[],
        &[
            (
                "agents/worker.md",
                "---\ndescription: DeepSeek auto worker\nharness: deepseek\nmode: auto\n---\n",
            ),
            (
                "agents/pi_worker.md",
                "---\ndescription: Pi auto worker\nharness: pi\nmode: auto\n---\nPi worker.\n",
            ),
            (
                "teams/forge.md",
                "---\ndescription: Forge\nleader: coder\nstages: [Work]\nroles:\n  - role: coder\n    profile: pi_worker\n    owns: [Work]\n---\nForge.\n",
            ),
        ],
    );
    let overrides = MoltOverrides {
        effort: Some("high".into()),
        ..Default::default()
    };
    assert!(!overrides.is_empty());

    let mut yolo_agent =
        crate::testkit::agent_state("deepseek", "src-yolo", jiff::Timestamp::UNIX_EPOCH);
    yolo_agent.profile = Some("~worker".into());
    yolo_agent.mode = Some(Yolo);
    let mut yolo_warnings = Vec::new();
    let (kind, posture) = resolve_molt_test_posture(
        &yolo_agent,
        &[],
        &machine,
        &effective,
        &overrides,
        None,
        &mut |message| {
            yolo_warnings.push(message);
            Ok(())
        },
    )
    .expect("molt yolo agent on auto profile");
    assert_eq!(kind.as_str(), "deepseek");
    assert_eq!(posture.launch.mode, Some(Yolo));
    assert_eq!(
        agents::find_definition(kind.as_str())
            .unwrap()
            .spec()
            .launch
            .permission_env(Yolo),
        Some(("DSH_PERMISSION_MODE", "danger-full-access"))
    );
    assert!(
        yolo_warnings.len() == 1
            && yolo_warnings[0].contains("effort high is unsupported on deepseek"),
        "{yolo_warnings:?}"
    );

    let mut role_agent = crate::testkit::agent_state("pi", "src-auto", jiff::Timestamp::UNIX_EPOCH);
    role_agent.profile = Some("~forge.coder".into());
    role_agent.team = Some("forge".into());
    role_agent.role = Some("coder".into());
    role_agent.mode = Some(Auto);
    let mut role_warnings = Vec::new();
    let (kind, posture) = resolve_molt_test_posture(
        &role_agent,
        &[],
        &machine,
        &effective,
        &overrides,
        None,
        &mut |message| {
            role_warnings.push(message);
            Ok(())
        },
    )
    .expect("molt auto role agent on auto profile");
    assert_eq!(kind.as_str(), "pi");
    assert_eq!(posture.launch.mode, Some(Yolo));
    assert_eq!(
        role_warnings,
        [
            "warning: `forge.coder`: pi has no automatic-approval mode under RimZ; launching in yolo mode"
                .to_owned()
        ]
    );
}

#[test]
fn plain_molt_replays_legacy_record_agent_per_d6() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("rimz-home");
    std::fs::create_dir_all(home.join("agents")).unwrap();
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
        std::fs::write(home.join(format!("agents/{name}.md")), body).unwrap();
    }
    let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    let mini_args: Vec<String> = crate::agents::find_runtime("opencode-mini")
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
        let mut agent = crate::testkit::agent_state(kind, "molt-src", jiff::Timestamp::UNIX_EPOCH);
        agent.profile = Some(profile.into());
        agent.record = Some(Box::new(crate::agents::LaunchRecord {
            model: Some(model.into()),
            effort: Some(effort.into()),
            agent: Some(legacy_agent.into()),
            ..Default::default()
        }));
        let (posture, warning) = plain_molt_posture(&agent, &[], &workspace, &machine).unwrap();
        assert!(warning.is_none(), "{label}: {warning:?}");
        assert!(
            posture.degraded.is_none(),
            "{label}: {:?}",
            posture.degraded
        );
        let req = crate::launcher::swap::relaunch_request(
            &agent,
            &posture,
            crate::harness::launch::ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            None,
            None,
        );
        let crate::harness::launch::ExecAction::Launch { extra_args, .. } = &req.action else {
            panic!("expected launch action");
        };
        assert_eq!(
            extra_args.starts_with(&mini_args),
            want_mini,
            "{label}: {extra_args:?}"
        );
        let rec = req.identity.params.record.as_ref().expect("record");
        assert_eq!(rec.agent, None, "{label}");
        assert_eq!(rec.harness.as_deref(), want_harness, "{label}");
        assert_eq!(rec.model.as_deref(), Some(model), "{label}");
        assert_eq!(rec.effort.as_deref(), Some(effort), "{label}");
        assert_eq!(
            req.discarded_legacy_agent.as_deref(),
            want_discard,
            "{label}"
        );
    }
}

#[test]
fn molt_repo_cohort_member_refuses_home_fallback_when_repo_team_is_held_or_removed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("rimz-home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("teams")).unwrap();
    std::fs::create_dir_all(project.join(".rimz/teams")).unwrap();
    std::fs::write(
        home.join("agents/claude_coder.md"),
        "---\ndescription: Claude coder\nharness: claude\n---\nClaude.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/pi_coder.md"),
        "---\ndescription: Pi coder\nharness: pi\n---\nPi.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("teams/forge.md"),
        "---\ndescription: Home forge\nleader: coder\nstages: [Work]\nroles:\n  - role: coder\n    profile: claude_coder\n    owns: [Work]\n  - role: helper\n    profile: claude_coder\n---\nHome forge.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/teams/forge.md"),
        "---\ndescription: Repo forge\nleader: coder\nstages: [Work]\nroles:\n  - role: coder\n    profile: pi_coder\n    owns: [Work]\n  - role: helper\n    profile: pi_coder\n---\nRepo forge.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let mut role_agent = crate::testkit::agent_state("pi", "src-repo", jiff::Timestamp::UNIX_EPOCH);
    role_agent.profile = Some("~forge.coder".into());
    role_agent.team = Some("forge".into());
    role_agent.role = Some("coder".into());
    let overrides = MoltOverrides {
        effort: Some("high".into()),
        ..Default::default()
    };

    let held = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let held_err = resolve_molt_test_posture(
        &role_agent,
        &[],
        &machine,
        &held,
        &overrides,
        None,
        &mut |_| Ok(()),
    )
    .expect_err("molt of held repo cohort member must refuse instead of binding home forge")
    .to_string();
    assert!(
        held_err.contains("held (new)") && held_err.contains("rimz trust grant team:forge"),
        "expected trust refusal for held repo cohort molt, got: {held_err}"
    );

    std::fs::remove_file(project.join(".rimz/teams/forge.md")).unwrap();
    let gone = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let gone_err = resolve_molt_test_posture(
        &role_agent,
        &[],
        &machine,
        &gone,
        &overrides,
        None,
        &mut |_| Ok(()),
    )
    .expect_err("molt of removed repo cohort member must refuse instead of binding home forge")
    .to_string();
    assert!(
        gone_err.contains("repository team `forge`"),
        "expected missing repository team refusal, got: {gone_err}"
    );
}

#[test]
fn override_molt_builds_seat_request_and_preserves_harness_refusal() {
    use crate::config::{HarnessRefusal, Isolation};
    use crate::harness::seat::{SeatRequest, SeatRequestError};

    let (_dir, machine, effective) = loaded_molt_fixture(
        &[(
            "agents/worker.md",
            "---\ndescription: Worker\nharness: claude\nmodel: opus\neffort: high\n---\n",
        )],
        &[],
    );
    let mut agent = crate::testkit::agent_state("claude", "molt-1", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());
    agent.mode = Some(PermissionMode::AutoApprove);
    agent.isolation = Some(Isolation::Sandbox);

    let overrides = MoltOverrides {
        harness: Some(agents::resolve_harness("codex").unwrap()),
        model: Some(" gpt-6.1-sol ".into()),
        effort: Some(" low ".into()),
    };
    let seat = replacement_seat_request("worker".to_owned(), &agent, &overrides).unwrap();
    assert_eq!(
        seat,
        SeatRequest {
            profile: Some("worker".to_owned()),
            harness: Some(agents::resolve_harness("codex").unwrap()),
            model: Some("gpt-6.1-sol".to_owned()),
            effort: Some("low".to_owned()),
            account: None,
            mode: Some(PermissionMode::AutoApprove),
            isolation: Some(Isolation::Sandbox),
            budget: None,
            timeout: None,
            max_turns: None,
            fast: None,
        }
    );

    let tier_err = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            model: Some("senior".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .unwrap_err()
    .to_string();
    assert!(tier_err.contains("use `--tier senior`"), "{tier_err}");

    let droid_err = resolve_molt_test_posture(
        &agent,
        &[],
        &machine,
        &effective,
        &MoltOverrides {
            harness: Some(agents::resolve_harness("droid").unwrap()),
            model: Some("senior".into()),
            ..Default::default()
        },
        None,
        &mut |_| Ok(()),
    )
    .unwrap_err();
    let MoltErr::Other(inner) = droid_err else {
        panic!("expected MoltErr::Other, got {droid_err:?}");
    };
    assert!(
        inner.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<SeatRequestError>(),
                Some(SeatRequestError::Harness(
                    HarnessRefusal::NoModelSupport { .. }
                ))
            ) || matches!(
                cause.downcast_ref::<HarnessRefusal>(),
                Some(HarnessRefusal::NoModelSupport { .. })
            )
        }),
        "{inner:#}"
    );
}

#[test]
fn override_molt_checks_source_account_on_same_kind_and_room_default_on_other_kind() {
    use crate::agents::account::{
        AccountsCache, ProviderRecord, RateLimitCacheEntry, RateLimitsCache, RecordedLogin,
    };
    use crate::agents::{AgentRateLimits, RateLimitWindow, RateLimitWindowScope};
    use crate::harness::middleware::{PlanReadiness, PlanUnavailableReason};
    use crate::harness::seat::SeatRequest;
    use crate::ids::LoginKey;

    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let home = root.path().join("rimz-home");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::write(
        home.join("agents/senior-worker.md"),
        "---\ndescription: Senior worker\ntier: senior\nmode: ask\ntools: []\n---\nWork.\n",
    )
    .unwrap();
    let config_toml = format!(
        "[accounts.claude.work]\nhome = {:?}\nhistory = 'standalone'\n\
         [accounts.claude.personal]\nhome = {:?}\nhistory = 'standalone'\n\
         [accounts.codex.team]\nhome = {:?}\n\
         [accounts.codex.personal]\nhome = {:?}\n\
         [accounts.use]\nclaude = 'work'\ncodex = 'team'\n\
         [tiers]\njunior = ['sol']\nsenior = ['opus', 'astra', 'sonnet']\n",
        root.path().join("claude-work"),
        root.path().join("claude-personal"),
        root.path().join("codex-team"),
        root.path().join("codex-personal"),
    );
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), &config_toml, &home)
            .unwrap();
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let state = crate::StatePaths::for_project_root_under(&project, root.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, root.path());
    let now = jiff::Timestamp::now();
    let now_ms = u64::try_from(now.as_millisecond()).unwrap();
    let resets_at = now + jiff::SignedDuration::from_secs(3600);

    let logged_in = || ProviderRecord {
        probed_at_ms: now_ms,
        ok: true,
        login: Some(RecordedLogin::LoggedIn),
        login_at_ms: Some(now_ms),
        ..Default::default()
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: [
                ("claude@default", logged_in()),
                ("claude@work", logged_in()),
                ("claude@personal", logged_in()),
                ("codex@team", logged_in()),
                ("codex@personal", logged_in()),
            ]
            .into_iter()
            .map(|(key, record)| (key.parse::<LoginKey>().unwrap(), record))
            .collect(),
        },
    )
    .unwrap();

    let exhausted = |model_id: &str, label: &str| RateLimitCacheEntry {
        limits: AgentRateLimits {
            windows: vec![RateLimitWindow {
                scope: Some(RateLimitWindowScope {
                    id: model_id.into(),
                    label: label.into(),
                }),
                used_percentage: Some(100),
                resets_at: Some(resets_at),
                duration_mins: Some(10080),
                ..Default::default()
            }],
        },
        ..Default::default()
    };
    let write_limits = |entries: Vec<(&str, RateLimitCacheEntry)>| {
        crate::disk::atomic::write_temp_then_rename_cache(
            &RateLimitsCache::shared_path(&runtime),
            &RateLimitsCache {
                entries: entries
                    .into_iter()
                    .map(|(key, entry)| (key.parse::<LoginKey>().unwrap().into(), entry))
                    .collect(),
                ..Default::default()
            },
        )
        .unwrap();
    };

    let mut source = crate::testkit::agent_state("claude", "molt-avail", now);
    source.profile = Some("senior-worker".into());
    source.login = Some("personal".parse().unwrap());
    let overrides = MoltOverrides {
        effort: Some("high".into()),
        ..Default::default()
    };
    let spec = replacement_spec(&source, &[], &machine, &effective).unwrap();
    let base_request = replacement_seat_request(spec.spec.clone(), &source, &overrides).unwrap();

    let run = |agent: &AgentState, request: &SeatRequest| {
        let facts = seat_resolver::ResolveFacts::read(&runtime, &state, &project, &machine, now);
        resolve_molt_seat(
            request,
            &base_request,
            agent,
            &spec,
            &machine,
            &effective,
            &facts,
        )
        .unwrap()
    };

    write_limits(vec![("claude@work", exhausted("model:opus", "opus"))]);
    let (kept, kept_fields) = run(&source, &base_request);
    assert_eq!(kept.kind.as_str(), "claude");
    assert_eq!(kept.login.name().as_str(), "personal");
    assert_eq!(kept.posture.launch.model.as_deref(), Some("opus"));
    assert!(
        kept.posture
            .launch
            .tier
            .as_ref()
            .unwrap()
            .skipped
            .is_empty(),
        "room default exhaustion must not skip source's healthy account: {:?}",
        kept.posture.launch.tier
    );
    assert!(kept_fields.passes.is_empty(), "{kept_fields:?}");

    let mut default_source = source.clone();
    default_source.login = None;
    let (default_kept, _) = run(&default_source, &base_request);
    assert_eq!(default_kept.kind.as_str(), "claude");
    assert!(default_kept.login.is_default());
    assert_eq!(default_kept.posture.launch.model.as_deref(), Some("opus"));
    assert!(
        default_kept
            .posture
            .launch
            .tier
            .as_ref()
            .unwrap()
            .skipped
            .is_empty()
    );

    write_limits(vec![("claude@personal", exhausted("model:opus", "opus"))]);
    let (walked, walked_fields) = run(&source, &base_request);
    assert_eq!(walked.kind.as_str(), "codex");
    assert_eq!(walked.login.name().as_str(), "team");
    assert_eq!(walked.posture.launch.model.as_deref(), Some("astra"));
    let walked_tier = walked.posture.launch.tier.as_ref().unwrap();
    assert_eq!(walked_tier.skipped.len(), 1, "{walked_tier:?}");
    assert_eq!(walked_tier.skipped[0].model, "opus");
    assert_eq!(walked_fields.passes.len(), 1, "{walked_fields:?}");

    write_limits(vec![
        ("claude@personal", exhausted("model:opus", "opus")),
        ("codex@team", exhausted("model:astra", "astra")),
    ]);
    let (crossed, _) = run(&source, &base_request);
    assert_eq!(crossed.kind.as_str(), "claude");
    assert_eq!(crossed.login.name().as_str(), "personal");
    assert_eq!(crossed.posture.launch.model.as_deref(), Some("sonnet"));
    let crossed_skipped: Vec<&str> = crossed
        .posture
        .launch
        .tier
        .as_ref()
        .unwrap()
        .skipped
        .iter()
        .map(|entry| entry.model.as_str())
        .collect();
    assert_eq!(crossed_skipped, vec!["opus", "astra"]);

    write_limits(vec![("claude@personal", exhausted("model:opus", "opus"))]);
    let mut explicit_account = base_request.clone();
    explicit_account.account = Some("personal".parse().unwrap());
    let (pinned, pinned_fields) = run(&source, &explicit_account);
    assert_eq!(pinned.kind.as_str(), "claude");
    assert_eq!(pinned.login.name().as_str(), "personal");
    assert_eq!(pinned.posture.launch.model.as_deref(), Some("opus"));
    assert!(
        pinned
            .posture
            .launch
            .tier
            .as_ref()
            .unwrap()
            .skipped
            .is_empty()
    );
    assert_eq!(
        pinned_fields.readiness,
        PlanReadiness::No(PlanUnavailableReason::Exhausted)
    );
}

#[test]
fn override_molt_reserves_commits_seat_id_and_plain_molt_skips_reservations() {
    let env_key = "RIMZ_TEST_MOLT_LAUNCH_RESERVATIONS";
    if std::env::var_os(env_key).is_none() {
        let home = tempfile::tempdir().unwrap();
        let rimz_dir = home.path().join(".rimz");
        std::fs::create_dir_all(&rimz_dir).unwrap();
        let test_name = concat!(
            module_path!(),
            "::override_molt_reserves_commits_seat_id_and_plain_molt_skips_reservations"
        );
        let test_name = test_name.strip_prefix("rimz::").unwrap_or(test_name);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("HOME", home.path())
            .env("XDG_STATE_HOME", home.path().join("xdg-state"))
            .env("XDG_CACHE_HOME", home.path().join("xdg-cache"))
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env(env_key, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "isolated molt test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        return;
    }

    let reservation_files = || -> Vec<String> {
        let dir = crate::disk::paths::launch_reservations_dir();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(std::result::Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_owned();
                (!name.starts_with('.')).then_some(name)
            })
            .collect();
        names.sort();
        names
    };

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let rimz_home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(rimz_home.join("middleware")).unwrap();
    std::fs::write(
        rimz_home.join("middleware/tag-molt.js"),
        "export default (req, _ctx, next) => label(next(req), 'molted');\n",
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("config.toml"),
        "[middleware]\nlaunch = [\"tag-molt\"]\n",
    )
    .unwrap();
    let machine = MachineConfig::load().unwrap();
    let effective = crate::config::effective::load(&machine, &project).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(&project, None).unwrap();
    let state = crate::StatePaths::for_project_root(&project).unwrap();
    std::fs::create_dir_all(&state.root).unwrap();
    crate::workspace::record::write(
        &state,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let store = crate::Store::open(state, runtime).unwrap();

    let batch = store
        .begin_agent_launch_batch(
            &[AgentLaunchRequest {
                kind: AgentKind::new_unchecked("claude"),
                login: crate::store::writer::LaunchLogin::RoomDefault,
                agent_id: crate::ids::AgentSessionId::from("molt-src-launch"),
                name: AgentLaunchName::Explicit("otter".to_owned()),
                launch: crate::agents::LaunchParams::default(),
                run_id: None,
                prompt: None,
            }],
            AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: project.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let _ = batch;
    let agents = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let source = agents
        .iter()
        .find(|row| row.agent_id.as_str() == "molt-src-launch")
        .unwrap()
        .clone();

    let throttle_lock = crate::disk::paths::loop_throttle_queue_lock();
    let (plain_posture, _) = plain_molt_posture(&source, &agents, &workspace, &machine).unwrap();
    let plain_req = molt_request(&source, &plain_posture, None, None).unwrap();
    assert!(!plain_req.agent_id.as_str().is_empty());
    assert!(
        !throttle_lock.exists(),
        "plain molt must not touch throttle.lock"
    );
    assert!(reservation_files().is_empty());

    let caller = MoltSource {
        store: &store,
        agents: agents.clone(),
        source: source.clone(),
    };
    let overrides = MoltOverrides {
        model: Some("sonnet".to_owned()),
        ..Default::default()
    };
    let aborted = evaluate_override_molt(
        &workspace,
        &caller,
        "handover",
        &machine,
        &effective,
        &overrides,
        &mut |_| Ok(()),
    )
    .expect("override molt evaluates");
    let aborted_id = aborted
        .seat_id
        .clone()
        .expect("labeled override molt must mint seat_id");
    assert_eq!(reservation_files(), vec![format!("{aborted_id}.json")]);
    drop(aborted);
    assert!(
        reservation_files().is_empty(),
        "aborting override molt before swap must drop reservation"
    );
    assert!(
        !crate::disk::paths::launch_starts_path().exists(),
        "plain and aborted override molt must not write a start record"
    );

    let evaluated = evaluate_override_molt(
        &workspace,
        &caller,
        "handover",
        &machine,
        &effective,
        &overrides,
        &mut |_| Ok(()),
    )
    .expect("override molt evaluates for swap");
    let reserved_id = evaluated
        .seat_id
        .clone()
        .expect("labeled override molt must mint seat_id");
    assert_eq!(reservation_files(), vec![format!("{reserved_id}.json")]);
    let swap_req =
        molt_request(&source, &evaluated.posture, None, evaluated.seat_id.clone()).unwrap();
    assert_eq!(swap_req.agent_id, reserved_id);
    let swap_batch = swap::reserve_swap(
        &store,
        &source,
        &swap_req,
        AgentLaunchScope {
            session_name: workspace.session_name.clone(),
            cwd: project.clone(),
            branch: None,
            description: None,
        },
        "molt",
    )
    .unwrap();
    let launch_identity = swap_batch.single_identity().unwrap();
    assert_eq!(launch_identity.agent_id, reserved_id);
    let snapshot_before_bind = store.snapshot_with_context(|_, _| false).unwrap();
    assert!(
        snapshot_before_bind
            .agents
            .iter()
            .all(|row| !row.labels.contains("molted")),
        "hidden replacement must not yet appear in runtime snapshot before bind"
    );
    assert_eq!(
        crate::harness::throttle::label_census(None).count("molted"),
        1,
        "held reservation must keep override molt's new label counted between swap commit and bind"
    );
    store
        .bind_agent_launch(
            launch_identity,
            &workspace.session_name,
            &project,
            &crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%42"),
            None,
        )
        .unwrap();
    assert_eq!(
        crate::harness::throttle::label_census(None).count("molted"),
        1,
        "bound replacement and still-held reservation must deduplicate to 1 before release"
    );
    evaluated
        .launch_reservations
        .expect("labeled override molt guard")
        .commit()
        .expect("commit override molt start");
    assert!(reservation_files().is_empty());
    let starts_raw = std::fs::read_to_string(crate::disk::paths::launch_starts_path())
        .expect("committed override molt must write launch start record");
    let started_ids: Vec<String> = starts_raw
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["seat_id"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        started_ids,
        vec![reserved_id.as_str().to_owned()],
        "only the committed override molt seat may appear in starts.jsonl: {starts_raw}"
    );
    assert_eq!(
        crate::harness::throttle::label_census(None).count("molted"),
        1,
        "bound replacement row keeps label counted after release"
    );
}

#[test]
fn override_molt_ctx_count_excludes_source_row_while_counting_peers_and_fork_counts_both() {
    let env_key = "RIMZ_TEST_MOLT_CTX_COUNT";
    if std::env::var_os(env_key).is_none() {
        let home = tempfile::tempdir().unwrap();
        let rimz_dir = home.path().join(".rimz");
        std::fs::create_dir_all(&rimz_dir).unwrap();
        let test_name = concat!(
            module_path!(),
            "::override_molt_ctx_count_excludes_source_row_while_counting_peers_and_fork_counts_both"
        );
        let test_name = test_name.strip_prefix("rimz::").unwrap_or(test_name);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("HOME", home.path())
            .env("XDG_STATE_HOME", home.path().join("xdg-state"))
            .env("XDG_CACHE_HOME", home.path().join("xdg-cache"))
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env(env_key, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "isolated molt ctx.count test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let rimz_home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(rimz_home.join("middleware")).unwrap();
    std::fs::write(
        rimz_home.join("middleware/check-count.js"),
        r#"
        export default function (req, ctx, next) {
            const heavy = ctx.count("heavy");
            return note(label(next(req), "heavy"), "heavy=" + heavy);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("config.toml"),
        "[middleware]\nlaunch = [\"check-count\"]\n",
    )
    .unwrap();
    let machine = MachineConfig::load().unwrap();
    let effective = crate::config::effective::load(&machine, &project).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(&project, None).unwrap();
    let state = crate::StatePaths::for_project_root(&project).unwrap();
    std::fs::create_dir_all(&state.root).unwrap();
    crate::workspace::record::write(
        &state,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let store = crate::Store::open(state, runtime).unwrap();

    let heavy_labels: std::collections::BTreeSet<String> =
        ["heavy"].into_iter().map(str::to_owned).collect();
    let _batch = store
        .begin_agent_launch_batch(
            &[
                AgentLaunchRequest {
                    kind: AgentKind::new_unchecked("claude"),
                    login: crate::store::writer::LaunchLogin::RoomDefault,
                    agent_id: crate::ids::AgentSessionId::from("molt-src-launch"),
                    name: AgentLaunchName::Explicit("source".to_owned()),
                    launch: crate::agents::LaunchParams {
                        labels: heavy_labels.clone(),
                        ..Default::default()
                    },
                    run_id: None,
                    prompt: None,
                },
                AgentLaunchRequest {
                    kind: AgentKind::new_unchecked("claude"),
                    login: crate::store::writer::LaunchLogin::RoomDefault,
                    agent_id: crate::ids::AgentSessionId::from("molt-peer-launch"),
                    name: AgentLaunchName::Explicit("peer".to_owned()),
                    launch: crate::agents::LaunchParams {
                        labels: heavy_labels,
                        ..Default::default()
                    },
                    run_id: None,
                    prompt: None,
                },
            ],
            AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: project.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let agents = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let source = agents
        .iter()
        .find(|row| row.agent_id.as_str() == "molt-src-launch")
        .unwrap()
        .clone();

    let caller = MoltSource {
        store: &store,
        agents: agents.clone(),
        source: source.clone(),
    };
    let overrides = MoltOverrides {
        model: Some("sonnet".to_owned()),
        ..Default::default()
    };
    let molted = evaluate_override_molt(
        &workspace,
        &caller,
        "handover",
        &machine,
        &effective,
        &overrides,
        &mut |_| Ok(()),
    )
    .expect("override molt evaluates");
    let molt_notes = &molted
        .posture
        .launch
        .middleware
        .as_ref()
        .expect("molt note")
        .notes;
    assert_eq!(
        molt_notes,
        &vec!["heavy=1".to_owned()],
        "override molt ctx.count must exclude source row while counting peer"
    );
    drop(molted);

    let fork_ctx = crate::launcher::LaunchContext {
        workspace: workspace.clone(),
        store: store.clone(),
        machine: std::sync::Arc::new(machine),
        mux: None,
        root: None,
        channel: None,
    };
    let mut fork_req = crate::harness::seat::SeatRequest::for_profile("claude");
    fork_req.account = Some(crate::ids::LoginName::default());
    let fork_posture = crate::harness::resume::ResumePosture {
        launch: crate::harness::plan::ResumeLaunchPosture::default(),
        degraded: None,
    };
    let forked = crate::launcher::refill::evaluate_fork_seat(
        &fork_ctx,
        &source,
        &agents,
        None,
        &fork_req,
        &fork_posture,
        &mut crate::launcher::Unattended,
    )
    .expect("fork evaluates");
    let fork_notes = &forked
        .posture
        .launch
        .middleware
        .as_ref()
        .expect("fork note")
        .notes;
    assert_eq!(
        fork_notes,
        &vec!["heavy=2".to_owned()],
        "fork ctx.count must count both source and peer"
    );
    drop(forked);
}

#[test]
fn override_molt_limit_excludes_source_row_while_counting_peers() {
    let env_key = "RIMZ_TEST_MOLT_LIMIT";
    if std::env::var_os(env_key).is_none() {
        let home = tempfile::tempdir().unwrap();
        let rimz_dir = home.path().join(".rimz");
        std::fs::create_dir_all(&rimz_dir).unwrap();
        let test_name = concat!(
            module_path!(),
            "::override_molt_limit_excludes_source_row_while_counting_peers"
        );
        let test_name = test_name.strip_prefix("rimz::").unwrap_or(test_name);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("HOME", home.path())
            .env("XDG_STATE_HOME", home.path().join("xdg-state"))
            .env("XDG_CACHE_HOME", home.path().join("xdg-cache"))
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env(env_key, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "isolated molt limit test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let rimz_home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(rimz_home.join("middleware")).unwrap();
    std::fs::write(
        rimz_home.join("middleware/limit-two.js"),
        "export default (req, _ctx, next) => limit(next(req), 'heavy', 2);\n",
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("middleware/limit-one.js"),
        r#"
        export default function (req, _ctx, next) {
            const res = attempt(() => limit(next(req), "heavy", 1));
            if (res.hold) {
                return note(next(req), `${res.hold.key}|${res.hold.reason}`);
            }
            return res.plan;
        }
        "#,
    )
    .unwrap();

    let workspace = crate::WorkspaceResolver::resolve(&project, None).unwrap();
    let state = crate::StatePaths::for_project_root(&project).unwrap();
    std::fs::create_dir_all(&state.root).unwrap();
    crate::workspace::record::write(
        &state,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let store = crate::Store::open(state, runtime).unwrap();

    let heavy_labels: std::collections::BTreeSet<String> =
        ["heavy"].into_iter().map(str::to_owned).collect();
    let _batch = store
        .begin_agent_launch_batch(
            &[
                AgentLaunchRequest {
                    kind: AgentKind::new_unchecked("claude"),
                    login: crate::store::writer::LaunchLogin::RoomDefault,
                    agent_id: crate::ids::AgentSessionId::from("molt-limit-src"),
                    name: AgentLaunchName::Explicit("source".to_owned()),
                    launch: crate::agents::LaunchParams {
                        labels: heavy_labels.clone(),
                        ..Default::default()
                    },
                    run_id: None,
                    prompt: None,
                },
                AgentLaunchRequest {
                    kind: AgentKind::new_unchecked("claude"),
                    login: crate::store::writer::LaunchLogin::RoomDefault,
                    agent_id: crate::ids::AgentSessionId::from("molt-limit-peer"),
                    name: AgentLaunchName::Explicit("peer".to_owned()),
                    launch: crate::agents::LaunchParams {
                        labels: heavy_labels.clone(),
                        ..Default::default()
                    },
                    run_id: None,
                    prompt: None,
                },
            ],
            AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: project.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let agents = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let source = agents
        .iter()
        .find(|row| row.agent_id.as_str() == "molt-limit-src")
        .unwrap()
        .clone();
    let caller = MoltSource {
        store: &store,
        agents,
        source,
    };
    let overrides = MoltOverrides {
        model: Some("sonnet".to_owned()),
        ..Default::default()
    };

    std::fs::write(
        rimz_home.join("config.toml"),
        "[middleware]\nlaunch = [\"limit-two\"]\n",
    )
    .unwrap();
    let machine_two = MachineConfig::load().unwrap();
    let effective_two = crate::config::effective::load(&machine_two, &project).unwrap();
    let molted_two = evaluate_override_molt(
        &workspace,
        &caller,
        "handover",
        &machine_two,
        &effective_two,
        &overrides,
        &mut |_| Ok(()),
    )
    .expect("override molt under max=2 with source+peer must succeed when source is excluded");
    assert_eq!(molted_two.posture.launch.labels, heavy_labels);
    drop(molted_two);

    std::fs::write(
        rimz_home.join("config.toml"),
        "[middleware]\nlaunch = [\"limit-one\"]\n",
    )
    .unwrap();
    let machine_one = MachineConfig::load().unwrap();
    let effective_one = crate::config::effective::load(&machine_one, &project).unwrap();
    let molted_one = evaluate_override_molt(
        &workspace,
        &caller,
        "handover",
        &machine_one,
        &effective_one,
        &overrides,
        &mut |_| Ok(()),
    )
    .expect("attempt catches limit-one hold");
    let hold_notes = &molted_one
        .posture
        .launch
        .middleware
        .as_ref()
        .expect("hold note")
        .notes;
    assert_eq!(
        hold_notes,
        &vec!["limit:heavy|limit `heavy` reached (1/1 running)".to_owned()],
        "override molt limit must exclude source so peer alone reports 1/1 running"
    );
    drop(molted_one);

    let mut end_peer = crate::agents::AgentLifecycleObservation::new(
        Some(crate::ids::AgentSessionId::from("molt-limit-peer")),
        crate::agents::LifecycleSignal::Ended,
    );
    end_peer.worktree_path = Some(project.display().to_string());
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionEnd",
            observation: &end_peer,
            spawned_subagents: &[],
        })
        .unwrap();
    std::fs::write(
        rimz_home.join("middleware/limit-one-strict.js"),
        "export default (req, _ctx, next) => limit(next(req), 'heavy', 1);\n",
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("config.toml"),
        "[middleware]\nlaunch = [\"limit-one-strict\"]\n",
    )
    .unwrap();
    let machine_strict = MachineConfig::load().unwrap();
    let effective_strict = crate::config::effective::load(&machine_strict, &project).unwrap();
    let molted_same_key = evaluate_override_molt(
        &workspace,
        &caller,
        "handover",
        &machine_strict,
        &effective_strict,
        &overrides,
        &mut |_| Ok(()),
    )
    .expect("override molt same-key replacement under max=1 must pass under-lock exclusion");
    assert_eq!(molted_same_key.posture.launch.labels, heavy_labels);
    assert!(molted_same_key.launch_reservations.is_some());
    drop(molted_same_key);
}
