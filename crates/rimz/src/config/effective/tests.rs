use super::*;
use crate::agents::PermissionMode;
use crate::config::agents::AgentsConfig;
use crate::config::{
    CommandsConfig, DefinitionOrigin, Profile, ProfilesConfig, RoleBinding, Team, TeamsConfig,
};
use std::collections::BTreeMap;
use tempfile::tempdir;

#[expect(clippy::too_many_arguments, reason = "one argument per launch flag")]
fn launch_under(
    launch: &LaunchAgents,
    tiers: &crate::config::tiers::TierConfig,
    scope: ProfileScope,
    spec: &str,
    tier: Option<crate::config::tiers::ModelTier>,
    model: Option<&str>,
    harness: Option<&str>,
    unavailable: impl Fn(&str, &str) -> Option<crate::agents::TierSkipReason> + Send + Sync + 'static,
) -> std::result::Result<
    crate::harness::plan::ResolvedLaunch,
    crate::harness::plan::ResolveLaunchError,
> {
    let harness = harness.map(|name| crate::agents::resolve_harness(name).unwrap());
    let selection = crate::config::Selection::new(tiers)
        .harness(harness)
        .model(model)
        .tier(tier)
        .availability(unavailable);
    crate::harness::plan::resolve_launch(
        launch,
        scope,
        &CommandsConfig::default(),
        Some(spec),
        &selection,
        crate::harness::plan::EmbeddedAdmission::None,
    )
}

fn first_cell(resolved: crate::harness::plan::ResolvedLaunch) -> crate::harness::spec::AgentCell {
    resolved.layout.agent_cells().next().unwrap().clone()
}

#[test]
fn keep_warm_declared_horizon_resolves_seats_without_live_admission() {
    let home = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    for (name, content) in [
        ("pi", "---\ndescription: Pi base\n---\nPi house.\n"),
        (
            "base",
            "---\ndescription: Base\nharness: pi\nkeep-warm: 1h\n---\n",
        ),
        ("worker", "---\ndescription: Worker\nextends: base\n---\n"),
        (
            "off",
            "---\ndescription: Off\nextends: worker\nkeep-warm: off\n---\n",
        ),
    ] {
        std::fs::write(home.path().join(format!("agents/{name}.md")), content).unwrap();
    }
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let profiles = machine.agents.profiles;
    let teams: TeamsConfig = toml::from_str(
        "[forge]\nkeep-warm = '2h'\nroles = [\
         {role = 'lead', profile = 'worker', keep-warm = '3h'},\
         {role = 'quiet', profile = 'worker', keep-warm = 'off'}]\n\
         [staged]\nkeep-warm = {max = 'off', while = 'team.stage!=Done'}",
    )
    .unwrap();
    let harness = toml::from_str("keep_warm = '4h'\ncache_keepalive_max = '5h'").unwrap();
    let actual: Vec<_> = [
        (Some("forge"), None, None, false),
        (Some("forge"), Some("lead"), None, false),
        (Some("forge"), Some("quiet"), None, false),
        (Some("missing"), None, Some("worker"), false),
        (None, None, Some("worker"), false),
        (None, None, Some("off"), false),
        (None, None, None, false),
        (Some("staged"), None, None, false),
        (None, None, Some("worker"), true),
    ]
    .map(|(team, role, profile, launched_child)| {
        ConfiguredSeat {
            team,
            role,
            profile,
            kind: None,
            scope: ProfileScope::Agents,
            launched_child,
        }
        .declared_horizon(&teams, &profiles, &ProfilesConfig::default(), &harness)
        .map(|(max, clause)| (max.as_secs(), clause))
    })
    .into();
    assert_eq!(
        actual,
        [
            Some((7200, None)),
            Some((10800, None)),
            None,
            None,
            Some((3600, None)),
            None,
            Some((14400, None)),
            Some((18000, Some("team.stage!=Done".into()))),
            None,
        ]
    );
    let harness = toml::from_str("cache_keepalive_max = 'off'").unwrap();
    assert_eq!(
        ConfiguredSeat {
            team: Some("staged"),
            role: None,
            profile: None,
            kind: None,
            scope: ProfileScope::Agents,
            launched_child: false,
        }
        .declared_horizon(&teams, &profiles, &ProfilesConfig::default(), &harness),
        None
    );
}

#[test]
fn flags_and_role_models_choose_every_agent_cell_of_a_team() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    for (name, fields) in [("claude", ""), ("codex", ""), ("lead", "harness: claude\n")] {
        std::fs::write(
            home.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Probe\n{fields}tools: [Read]\n---\nCraft.\n"),
        )
        .unwrap();
    }
    write_test_file(
        project.path(),
        ".rimz/agents/lead.md",
        "---\ndescription: Lead\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nleader: lead\nlayout: 'lead,claude'\nstages: [Plan]\nroles:\n  - role: lead\n    profile: lead\n    model: astra\n    owns: [Plan]\n---\nCrew pipeline.\n",
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    let cells = |tier, model| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "crew",
            tier,
            model,
            None,
            |_, _| None,
        )
        .unwrap()
        .layout
        .agent_cells()
        .map(|cell| {
            (
                cell.kind.to_string(),
                cell.launch.model.clone(),
                cell.launch.tier.as_ref().map(|stamp| stamp.tier),
            )
        })
        .collect::<Vec<_>>()
    };
    let senior = super::super::tiers::ModelTier::Senior;
    assert_eq!(
        cells(None, None)[0],
        ("codex".to_owned(), Some("astra".to_owned()), None),
        "a role's model moves the seat to its provider"
    );
    assert_eq!(
        cells(None, Some("opus")),
        [
            ("claude".to_owned(), Some("opus".to_owned()), None),
            ("claude".to_owned(), Some("opus".to_owned()), None),
        ],
        "--model outranks the role's model and reaches the layout-only cell"
    );
    let tiered = cells(Some(senior), None);
    assert_eq!(
        tiered.iter().map(|(_, _, tier)| *tier).collect::<Vec<_>>(),
        [Some(senior), Some(senior)],
        "--tier outranks the role's model and reaches the layout-only cell: {tiered:?}"
    );
    for harness in ["claude", "codex"] {
        let refused_text = launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "crew.lead",
            None,
            None,
            Some(harness),
            |_, _| None,
        )
        .expect_err("crew.lead with --harness alone must refuse")
        .to_string();
        assert!(
            refused_text.contains("Team role `crew.lead`")
                && refused_text.contains("`astra`")
                && refused_text.contains("does not change the model"),
            "{harness}: {refused_text}"
        );
    }
    let incompatible = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "crew.lead",
        None,
        Some("astra"),
        Some("claude"),
        |_, _| None,
    )
    .expect_err("crew.lead with --harness claude --model astra must refuse")
    .to_string();
    assert!(
        incompatible.contains("`astra`")
            && incompatible.contains("harness `claude`")
            && incompatible.contains("Claude `model`"),
        "{incompatible}"
    );
    let lead = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "crew.lead",
            None,
            Some("astra"),
            Some("codex"),
            |_, _| None,
        )
        .unwrap(),
    );
    assert_eq!(
        (lead.kind.as_str(), lead.launch.model.as_deref()),
        ("codex", Some("astra"))
    );

    let commands = CommandsConfig(BTreeMap::from([(
        "logs".to_owned(),
        "tail -f log".to_owned(),
    )]));
    let error = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("logs"),
        &crate::config::Selection::new(&machine.tiers).tier(Some(senior)),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .map(|_| ())
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "--tier needs an agent cell, and `logs` launches none"
    );
}

#[test]
fn a_role_that_cannot_run_on_the_kind_its_model_picks_fails_only_its_team() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    for (kind, fields) in [("claude", "tools: [Read]\n"), ("codex", "")] {
        std::fs::write(
            home.path().join(format!("agents/{kind}.md")),
            format!("---\ndescription: Base\n{fields}---\n{kind} house.\n"),
        )
        .unwrap();
    }
    write_test_file(
        project.path(),
        ".rimz/agents/writer.md",
        "---\ndescription: Writer\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/healthy.md",
        "---\ndescription: Healthy\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/squad.md",
        "---\nleader: coder\nlayout: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: writer\n    model: astra\n    owns: [Build]\n---\nSquad pipeline.\n",
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    let resolve = |spec: &str| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            None,
            None,
            None,
            |_, _| None,
        )
        .map(drop)
        .map_err(|err| err.to_string())
    };
    assert_eq!(resolve("healthy"), Ok(()));
    for spec in ["squad", "squad.coder"] {
        let error = resolve(spec).unwrap_err();
        assert!(
            error.contains("lists neither `capabilities` nor `tools`, which codex needs"),
            "{spec}: {error}"
        );
    }
}

#[test]
fn a_project_team_without_a_leader_defaults_to_the_first_layout_agent() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        project.path(),
        ".rimz/agents/writer.md",
        "---\ndescription: Writer\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/broken.md",
        "---\nharness: claude\n---\n",
    );
    for (name, content) in [
        (
            "crew",
            "---\nstages: [Plan, Build]\nroles:\n  - { role: planner, profile: writer, owns: [Plan] }\n  - { role: coder, profile: writer, owns: [Build] }\n---\nCrew.\n",
        ),
        (
            "ordered",
            "---\nlayout: 'term,coder,planner'\nstages: [Plan, Build]\nroles:\n  - { role: planner, profile: writer, owns: [Plan] }\n  - { role: coder, profile: writer, owns: [Build] }\n---\nOrdered.\n",
        ),
        (
            "led",
            "---\nleader: coder\nstages: [Plan, Build]\nroles:\n  - { role: planner, profile: writer, owns: [Plan] }\n  - { role: coder, profile: writer, owns: [Build] }\n---\nLed.\n",
        ),
        (
            "blank_leader",
            "---\nleader: ''\nstages: [Plan, Build]\nroles:\n  - { role: planner, profile: writer, owns: [Plan] }\n  - { role: coder, profile: writer, owns: [Build] }\n---\nBlank.\n",
        ),
        (
            "broken_role",
            "---\nstages: [Plan]\nroles:\n  - { role: planner, profile: broken, owns: [Plan] }\n---\nBroken.\n",
        ),
        (
            "layout_only",
            "---\nlayout: 'claude,writer'\n---\nLayout only.\n",
        ),
        (
            "unknown_leader",
            "---\nleader: ghost\nstages: [Plan]\nroles:\n  - { role: planner, profile: writer, owns: [Plan] }\n---\nUnknown.\n",
        ),
    ] {
        write_test_file(project.path(), &format!(".rimz/teams/{name}.md"), content);
    }
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    let resolve = |spec: &str| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            None,
            None,
            None,
            |_, _| None,
        )
        .map(drop)
        .map_err(|err| err.to_string())
    };
    for (team, expected_leader) in [
        ("crew", "planner"),
        ("ordered", "coder"),
        ("led", "coder"),
        ("blank_leader", "planner"),
    ] {
        assert_eq!(
            launch
                .teams
                .0
                .get(team)
                .and_then(|entry| entry.leader.as_deref()),
            Some(expected_leader),
            "{team}"
        );
        assert_eq!(resolve(team), Ok(()), "{team}");
    }
    assert_eq!(resolve("writer"), Ok(()));

    for (failed, expected_msg) in [
        ("broken_role", "broken"),
        ("layout_only", "lists no roles"),
        ("unknown_leader", "ghost"),
    ] {
        let team_path = project.path().join(format!(".rimz/teams/{failed}.md"));
        assert!(!launch.teams.0.contains_key(failed), "{failed}");
        let blocked = launch
            .block_failed_team_with_repo(failed, true)
            .unwrap_err()
            .to_string();
        assert!(
            blocked.contains(expected_msg),
            "{failed}: expected `{expected_msg}` in `{blocked}`"
        );
        let error = resolve(failed).unwrap_err();
        assert!(
            error.contains(expected_msg),
            "{failed}: expected `{expected_msg}` in `{error}`"
        );
        assert!(!error.contains("inline role"), "{failed}: {error}");
        assert!(!error.contains("without a prompt"), "{failed}: {error}");
        assert!(
            launch
                .project_definition_errors()
                .iter()
                .any(|err| err.path == team_path && err.message.contains(expected_msg)),
            "{failed}: {:?}",
            launch.project_definition_errors()
        );
    }
}

#[test]
fn a_failed_kind_base_is_read_on_every_bare_path_and_refuses_ahead_of_a_tier_error() {
    let write = |home: &std::path::Path, files: &[(&str, &str)]| {
        std::fs::create_dir_all(home.join("agents")).unwrap();
        for (name, text) in files {
            std::fs::write(home.join(format!("agents/{name}.md")), text).unwrap();
        }
    };
    let tiers =
        "[tiers]\nintern = []\njunior = ['sol']\nsenior = ['astra', 'opus']\nprincipal = []\n";
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write(
        home.path(),
        &[
            (
                "claude",
                "---\ndescription: Base\ntools: [Read]\n---\nClaude.\n",
            ),
            ("codex", "---\ndescription: Broken\n---\n"),
            (
                "ok",
                "---\ndescription: Ok\nharness: claude\ntools: [Read]\n---\nOk.\n",
            ),
            (
                "bad",
                "---\ndescription: Bad\nextends: nonexistent-parent\n---\nBad.\n",
            ),
        ],
    );
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), tiers, home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let tier = |name: &str| name.parse::<super::super::tiers::ModelTier>().ok();
    let run = |spec: &str, tier_name: &str, agent: Option<&str>| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            tier(tier_name),
            None,
            agent,
            |_, _| None,
        )
        .map(|resolved| {
            let cell = first_cell(resolved);
            (cell.kind.to_string(), cell.launch.model)
        })
        .map_err(|err| {
            err.to_string()
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned()
        })
    };
    let codex = home.path().join("agents/codex.md").display().to_string();
    assert_eq!(
        run("claude", "junior", Some("claude")),
        Ok(("claude".to_owned(), Some("opus".to_owned()))),
        "a --harness pin excludes the failed base, so the walk climbs past it"
    );
    assert_eq!(
        run("droid", "senior", None),
        Ok(("claude".to_owned(), Some("opus".to_owned()))),
        "a bare name's walk excludes the failed base"
    );
    assert_eq!(
        run("codex", "principal", None),
        Err(format!(
            "{codex}: harness base has no prompt body — write the system prompt every codex \
             definition starts from below the frontmatter"
        )),
        "the failed spec refuses ahead of the tier error"
    );
    let bad = format!(
        "{}: follows unknown profile 'nonexistent-parent'",
        home.path().join("agents/bad.md").display()
    );
    for spec in ["ok,bad", "bad,ok"] {
        assert_eq!(run(spec, "principal", None), Err(bad.clone()), "{spec}");
    }

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write(
        home.path(),
        &[(
            "codex",
            "---\ndescription: Base\ntools: [Read]\n---\nCodex.\n",
        )],
    );
    write_test_file(
        project.path(),
        ".rimz/agents/codex.md",
        "---\ndescription: Shadow\nharness: codex\n---\n",
    );
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nprincipal = ['astra']\nsenior = ['opus']\n",
        "",
    );
    assert!(
        launch.project_definition_errors().iter().any(|err| err
            .message
            .contains("harness base for codex cannot be declared")),
        "{:?}",
        launch.project_definition_errors()
    );
    assert!(launch.definition_failure_for("codex").is_none());
    let cell = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "claude",
            tier("principal"),
            None,
            None,
            |_, _| None,
        )
        .unwrap(),
    );
    assert_eq!(
        (cell.kind.as_str(), cell.launch.model.as_deref()),
        ("codex", Some("astra")),
        "a refused repository harness base claims nothing and never blocks the home base"
    );

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write(home.path(), &[]);
    write_test_file(
        project.path(),
        ".rimz/agents/codex.md",
        "---\ndescription: Shadow\nharness: codex\n---\n",
    );
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nprincipal = ['astra']\nsenior = ['opus']\n",
        "",
    );
    assert!(
        launch.project_definition_errors().iter().any(|err| err
            .message
            .contains("harness base for codex cannot be declared")),
        "{:?}",
        launch.project_definition_errors()
    );
    let run = |spec: &str, tier_name: Option<&str>| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            tier_name.and_then(tier),
            None,
            None,
            |_, _| None,
        )
        .map(|resolved| {
            let cell = first_cell(resolved);
            (cell.kind.to_string(), cell.launch.model)
        })
        .map_err(|err| err.to_string())
    };
    assert_eq!(
        run("claude", Some("principal")),
        Ok(("codex".to_owned(), Some("astra".to_owned()))),
        "the built-in base is what the walk lands on"
    );
    for spec in ["codex", "codex,claude", "claude,codex"] {
        assert!(run(spec, None).is_ok(), "{spec} should use built-in base");
    }
}

#[test]
fn a_team_role_launch_applies_its_agent_to_that_role_alone() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    for (kind, fields) in [("claude", "tools: [Read]\n"), ("codex", "")] {
        std::fs::write(
            home.path().join(format!("agents/{kind}.md")),
            format!("---\ndescription: Base\n{fields}---\n{kind} house.\n"),
        )
        .unwrap();
    }
    write_test_file(
        project.path(),
        ".rimz/agents/coder.md",
        "---\ndescription: Coder\nharness: claude\ntools: [Read]\n---\nCode.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/reviewer.md",
        "---\ndescription: Reviewer\nharness: claude\n---\nReview.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nleader: coder\nstages: [Build, Review]\nroles:\n  - { role: coder, profile: coder, owns: [Build] }\n  - { role: reviewer, profile: reviewer, owns: [Review] }\n---\nCrew pipeline.\n",
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    let resolve = |spec: &str| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            None,
            Some("astra"),
            Some("codex"),
            |_, _| None,
        )
        .map(|resolved| first_cell(resolved).kind.to_string())
        .map_err(|err| err.to_string())
    };
    assert_eq!(resolve("crew.coder"), Ok("codex".to_owned()));
    let whole = resolve("crew").unwrap_err();
    assert!(whole.contains("reviewer"), "{whole}");
}

#[test]
fn a_kind_base_sent_by_model_to_a_failed_machine_base_names_its_load_failure() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    for (kind, content) in [
        ("claude", "---\ndescription: Base\n---\nclaude house.\n"),
        ("codex", "---\ndescription: Base\n---\n"),
    ] {
        std::fs::write(home.path().join(format!("agents/{kind}.md")), content).unwrap();
    }
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let error = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "claude",
        None,
        Some("sol"),
        None,
        |_, _| None,
    )
    .map(|_| ())
    .unwrap_err()
    .to_string();
    let codex = home.path().join("agents/codex.md");
    assert!(
        error.contains(&format!(
            "{}: harness base has no prompt body",
            codex.display()
        )),
        "{error}"
    );
    assert!(!error.contains("harness base is missing"), "{error}");
}

#[test]
fn smart_compact_resolves_role_profile_scope_and_explicit_off() {
    use crate::store::message::AutoCompact;
    let agents_home = tempdir().unwrap();
    let subagents_home = tempdir().unwrap();
    std::fs::create_dir_all(agents_home.path().join("agents")).unwrap();
    std::fs::create_dir_all(subagents_home.path().join("agents")).unwrap();
    std::fs::create_dir_all(subagents_home.path().join("subagents")).unwrap();
    for (root, rel, content) in [
        (
            agents_home.path(),
            "agents/claude.md",
            "---\ndescription: Claude base\ntools: [Read]\n---\nClaude house.\n",
        ),
        (
            agents_home.path(),
            "agents/base.md",
            "---\ndescription: Base\nharness: claude\nsmart-compact: 200k\n---\n",
        ),
        (
            agents_home.path(),
            "agents/worker.md",
            "---\ndescription: Worker\nextends: base\n---\n",
        ),
        (
            agents_home.path(),
            "agents/off.md",
            "---\ndescription: Off\nextends: base\nsmart-compact: off\n---\n",
        ),
        (
            agents_home.path(),
            "agents/solo.md",
            "---\ndescription: Solo\nharness: claude\nsmart-compact: 70%\n---\n",
        ),
        (
            subagents_home.path(),
            "agents/claude.md",
            "---\ndescription: Claude base\ntools: [Read]\n---\nClaude house.\n",
        ),
        (
            subagents_home.path(),
            "subagents/base.md",
            "---\ndescription: Sub base\nharness: claude\nsmart-compact: 50k\n---\n",
        ),
        (
            subagents_home.path(),
            "subagents/worker.md",
            "---\ndescription: Sub worker\nextends: base\n---\n",
        ),
    ] {
        std::fs::write(root.join(rel), content).unwrap();
    }
    let machine = MachineConfig::parse_text(
        &agents_home.path().join("config.toml"),
        "",
        agents_home.path(),
    )
    .unwrap();
    let sub_machine = MachineConfig::parse_text(
        &subagents_home.path().join("config.toml"),
        "",
        subagents_home.path(),
    )
    .unwrap();
    let mut profiles = machine.agents.profiles;
    profiles
        .0
        .insert("cycle".into(), toml::from_str("agent = 'cycle'").unwrap());
    let children = sub_machine.subagents.profiles;
    let teams: TeamsConfig = toml::from_str(
        "[forge]\nroles = [\
         {role = 'lead', profile = 'worker', smart-compact = '80%'},\
         {role = 'quiet', profile = 'worker', smart-compact = 'off'}]",
    )
    .unwrap();
    let harness = crate::config::HarnessConfig::default();
    let actual: Vec<_> = [
        (None, "worker", ProfileScope::Agents),
        (Some("lead"), "worker", ProfileScope::Agents),
        (Some("quiet"), "worker", ProfileScope::Agents),
        (None, "off", ProfileScope::Agents),
        (None, "worker", ProfileScope::Subagents),
        (None, "solo", ProfileScope::Subagents),
        (None, "missing", ProfileScope::Agents),
        (None, "cycle", ProfileScope::Agents),
    ]
    .map(|(role, profile, scope)| {
        let seat = ConfiguredSeat {
            team: Some("forge"),
            role,
            profile: Some(profile),
            kind: None,
            scope,
            launched_child: false,
        };
        (
            seat.smart_compact(&teams, &profiles, &children, &harness),
            seat.smart_compact_explicit(&teams, &profiles, &children)
                .is_some(),
        )
    })
    .into();
    assert_eq!(
        actual,
        [
            (Some(AutoCompact::Tokens(200_000)), true),
            (Some(AutoCompact::Percent(80)), true),
            (None, true),
            (None, true),
            (Some(AutoCompact::Tokens(50_000)), true),
            (Some(AutoCompact::Percent(70)), true),
            (harness.smart_compact, false),
            (harness.smart_compact, false),
        ]
    );
}

#[test]
fn failed_profile_gate_follows_the_scope_table_without_replacing_resolution_errors() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Claude worker\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/other.md",
        "---\ndescription: Codex worker\nharness: codex\n---\n",
    );
    let (_machine, loaded) = load_trusted_project(home.path(), project.path(), "", "");
    let mut profiles = loaded.profiles.clone();
    profiles.0.remove("claude");
    let mut launch = super::load_with_roots(
        &MachineConfig::default(),
        project.path(),
        &project.path().join("empty-home"),
    )
    .unwrap();
    launch.profiles = profiles;
    let detail = "/definitions/agents/claude.md: invalid frontmatter";
    launch
        .failed_definitions
        .insert("claude".into(), detail.into());
    let names = [" claude ", "~worker", "~other", "missing"];
    let actual: Vec<_> = names
        .map(|name| {
            launch
                .block_failed_profile(name, None, ProfileScope::Agents)
                .err()
                .map(|error| error.to_string())
        })
        .into();
    assert_eq!(
        actual,
        [Some(detail.to_owned()), Some(detail.to_owned()), None, None,],
        "failed claude harness base absent from profiles must refuse claude and ~worker only"
    );
}

#[test]
fn failed_harness_base_checks_scope_table_variant_fallback_and_subagent_shadowing() {
    let project = tempdir().unwrap();
    let mut launch = super::load_with_roots(
        &MachineConfig::default(),
        project.path(),
        &project.path().join("empty-home"),
    )
    .unwrap();
    let opencode_project_err = ".rimz/config.toml: broken opencode project base";
    let amp_machine_err = "/definitions/agents/amp.md: broken amp machine base";
    let claude_agents_err = "/definitions/agents/claude.md: broken agents base";
    let pi_subagent_err = ".rimz/config.toml: broken pi subagent row";
    launch.profiles.set_failed_rows(BTreeMap::from([(
        "opencode".into(),
        opencode_project_err.into(),
    )]));
    launch
        .subagent_profiles
        .set_failed_rows(BTreeMap::from([("pi".into(), pi_subagent_err.into())]));
    launch
        .failed_definitions
        .insert("amp".into(), amp_machine_err.into());
    launch
        .failed_definitions
        .insert("claude".into(), claude_agents_err.into());
    launch.subagent_profiles.0.insert(
        "claude".into(),
        Profile {
            agent: "claude".into(),
            ..Default::default()
        },
    );

    let check = |scope, name| {
        launch
            .block_failed_harness_base(scope, crate::agents::resolve_harness(name).unwrap())
            .err()
            .map(|error| error.to_string())
    };
    assert_eq!(
        [
            check(ProfileScope::Agents, "opencode"),
            check(ProfileScope::Agents, "opencode-mini"),
            check(ProfileScope::Subagents, "opencode-mini"),
            check(ProfileScope::Agents, "amp"),
            check(ProfileScope::Subagents, "amp"),
            check(ProfileScope::Agents, "claude"),
            check(ProfileScope::Subagents, "claude"),
            check(ProfileScope::Agents, "pi"),
            check(ProfileScope::Subagents, "pi"),
            check(ProfileScope::Agents, "codex"),
            check(ProfileScope::Subagents, "codex"),
        ],
        [
            Some(opencode_project_err.to_owned()),
            Some(opencode_project_err.to_owned()),
            Some(opencode_project_err.to_owned()),
            Some(amp_machine_err.to_owned()),
            Some(amp_machine_err.to_owned()),
            Some(claude_agents_err.to_owned()),
            None,
            None,
            Some(pi_subagent_err.to_owned()),
            None,
            None,
        ]
    );
}

#[test]
fn harness_resolver_refuses_unknown_and_profile_names_listing_runtimes() {
    for bad in ["bogus", "broken", "sub-only", "main-only"] {
        let err = crate::agents::resolve_harness(bad)
            .expect_err(bad)
            .to_string();
        assert!(
            err.contains(bad) && err.contains("claude") && err.contains("opencode-mini"),
            "{bad}: {err}"
        );
    }
    assert_eq!(
        crate::agents::resolve_harness("opencode-mini")
            .unwrap()
            .name(),
        "opencode-mini"
    );
}

#[test]
fn definition_routing_overlay_keeps_load_choice_and_provider_fields() {
    let root = tempdir().unwrap();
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
        "---\ndescription: Worker\ntier: senior\ntools: [Bash]\n---\nCraft.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/skilled.md"),
        "---\ndescription: Skilled\ntier: senior\ntools: [Bash, Skill]\nskills: [one]\n---\nCraft.",
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join("skills/one")).unwrap();
    std::fs::write(
        root.path().join("skills/one/SKILL.md"),
        "---\ndescription: One\ndisable-model-invocation: true\n---\nSkill.",
    )
    .unwrap();
    let env =
        std::collections::BTreeMap::from([("HOME".to_owned(), root.path().display().to_string())]);
    let user_only = format!(
        "lists skill 'one', which {} marks user-only for claude (`disable-model-invocation: true`); listing cannot lift that marker: drop it from `skills:` or remove the marker",
        root.path().join("skills/one/SKILL.md").display()
    );
    for (name, runtime) in [
        ("exact", "harness: claude\nmodel: claude-future"),
        ("other", "tier: principal"),
        ("codex-worker", "harness: codex\ntier: junior"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Worker\n{runtime}\ntools: [Bash]\n---\nCraft."),
        )
        .unwrap();
    }
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Check {
            env: &env,
            machine_isolation: crate::config::Isolation::Scoped,
            cwd: None,
        },
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    let project = tempdir().unwrap();
    let launch = load_with_roots(&machine, project.path(), root.path()).unwrap();
    let cell = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "skilled",
            None,
            None,
            None,
            |_, _| None,
        )
        .unwrap(),
    );
    let stamp = cell.launch.tier.as_ref().unwrap();
    assert_eq!(
        stamp.unbuildable,
        vec![crate::agents::TierUnbuildable {
            model: "opus".into(),
            error: user_only.clone(),
        }]
    );
    let error = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "skilled",
        None,
        Some("opus"),
        None,
        |_, _| None,
    )
    .unwrap_err();
    for fragment in ["skilled", "opus", "claude", user_only.as_str()] {
        assert!(error.to_string().contains(fragment), "{error}");
    }
    let error = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "exact",
        None,
        Some("opus"),
        Some("codex"),
        |_, _| None,
    )
    .unwrap_err();
    for fragment in ["codex", "opus", "Claude", "Codex", "model", "harness"] {
        assert!(error.to_string().contains(fragment), "{error}");
    }
    let selected = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "worker",
            Some(crate::config::tiers::ModelTier::Senior),
            None,
            Some("codex"),
            |_, _| None,
        )
        .unwrap(),
    );
    assert_eq!(selected.kind.as_str(), "codex");
    assert_eq!(selected.launch.model.as_deref(), Some("astra"));
    assert!(
        selected
            .system_prompt_file
            .as_ref()
            .unwrap()
            .origin()
            .ends_with("agents/codex.md")
    );
    assert_eq!(machine.agents.profiles.0["worker"].agent, "claude");
    let wire = serde_json::to_value(&launch.profiles.0["worker"]).unwrap();
    assert!(wire.get("model_tier").is_none());
    assert!(wire.get("renders").is_none());
    assert!(wire.get("tier_stamp").is_none());
    assert_eq!(
        launch.profiles.0["other"].model,
        machine.agents.profiles.0["other"].model
    );
    let cell = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "exact:author",
            Some(super::super::tiers::ModelTier::Senior),
            None,
            Some("codex"),
            |_, _| None,
        )
        .unwrap(),
    );
    assert_eq!(cell.launch.model.as_deref(), Some("astra"));
    let mut project_row = launch.clone();
    project_row.profiles.0.insert(
        "project".into(),
        toml::from_str("agent = 'claude'\nmodel = 'opus'").unwrap(),
    );
    let cell = first_cell(
        launch_under(
            &project_row,
            &machine.tiers,
            ProfileScope::Agents,
            "project",
            Some(super::super::tiers::ModelTier::Senior),
            None,
            None,
            |_, _| None,
        )
        .unwrap(),
    );
    assert_eq!(
        (
            cell.kind.as_str(),
            cell.launch.tier.as_ref().map(|stamp| stamp.tier)
        ),
        ("claude", Some(super::super::tiers::ModelTier::Senior)),
        "--tier on a row with no definition walks as on a bare name"
    );
    for reason in [
        crate::agents::TierSkipReason::LoggedOut,
        crate::agents::TierSkipReason::Exhausted { until: None },
        crate::agents::TierSkipReason::DailyCap {
            spend_usd: 10.into(),
            cap_usd: 5.into(),
            window: None,
        },
    ] {
        let launch = load_with_roots(&machine, project.path(), root.path()).unwrap();
        let skip = reason.clone();
        let unavailable = move |kind: &str, _: &str| (kind == "claude").then(|| skip.clone());
        let cell = first_cell(
            launch_under(
                &launch,
                &machine.tiers,
                ProfileScope::Agents,
                "worker",
                None,
                None,
                None,
                unavailable,
            )
            .unwrap(),
        );
        let wire = serde_json::to_value(&cell.launch).unwrap();
        assert_eq!(cell.kind.as_str(), "codex");
        assert_eq!(wire["tier"]["model"], "astra");
        assert_eq!(wire["tier"]["skipped"][0]["model"], "opus");
        assert_eq!(
            wire["tier"]["skipped"][0]["reason"],
            serde_json::to_value(reason).unwrap()["reason"]
        );
    }
}

#[test]
fn mini_tier_and_model_overrides_keep_the_selected_interface() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/opencode.md"),
        "---\ndescription: Base\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/worker.md"),
        "---\ndescription: Mini\nharness: opencode-mini\ntier: junior\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let loaded = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(
        loaded.errors.is_empty(),
        "mini must load: {:?}",
        loaded.errors
    );
    machine.agents.profiles = loaded.agent_profiles;
    let launch = load_with_roots(&machine, root.path(), root.path()).unwrap();
    let actual = [
        (Some(crate::config::tiers::ModelTier::Senior), None),
        (None, Some("deepseek-v4.1-flash")),
    ]
    .map(|(tier, model)| {
        let mut resolved = launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "worker",
            tier,
            model,
            None,
            |_, _| None,
        )
        .unwrap();
        crate::harness::plan::finalize_launch_layout(
            &mut resolved.layout,
            crate::harness::plan::LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &crate::agents::LaunchPreset {
                    model: model.map(str::to_owned),
                    ..Default::default()
                },
                passthrough: &[],
                budget: None,
                max_turns: None,
                models: &Default::default(),
            },
        )
        .unwrap();
        let cell = resolved.layout.agent_cells().next().unwrap();
        (
            cell.kind.to_string(),
            cell.args.first().cloned(),
            cell.launch.model.clone(),
        )
    });
    assert_eq!(
        actual,
        [
            ("opencode".into(), Some("mini".into()), Some("opus".into())),
            (
                "opencode".into(),
                Some("mini".into()),
                Some("deepseek-v4.1-flash".into())
            ),
        ]
    );
}

#[test]
fn concrete_models_keep_multi_provider_definitions_on_their_engine_until_agent_switches() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("pi", ""),
        ("worker", "harness: pi\ntools: [Bash]"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Worker\n{fields}\n---\nWork."),
        )
        .unwrap();
    }
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    machine.agents.teams =
        toml::from_str("[crew]\nleader = 'code'\nroles = [{role = 'code', profile = 'worker'}]")
            .unwrap();
    let mut launch = load_with_roots(&machine, root.path(), root.path()).unwrap();
    launch.subagent_profiles = launch.profiles.clone();
    assert!(
        launch.profiles.0["worker"]
            .definition
            .as_ref()
            .unwrap()
            .build(None, "claude", None)
            .is_ok()
    );
    let outcomes = [
        (ProfileScope::Agents, "worker"),
        (ProfileScope::Subagents, "worker"),
        (ProfileScope::Agents, "crew"),
    ]
    .map(|(scope, target)| {
        let mut layout = launch_under(
            &launch,
            &machine.tiers,
            scope,
            target,
            None,
            Some("sonnet"),
            None,
            |_, _| None,
        )
        .unwrap()
        .layout;
        crate::harness::plan::finalize_launch_layout(
            &mut layout,
            crate::harness::plan::LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &crate::agents::LaunchPreset {
                    model: Some("sonnet".to_owned()),
                    ..Default::default()
                },
                passthrough: &[],
                budget: None,
                max_turns: None,
                models: &Default::default(),
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        (
            cell.kind.to_string(),
            cell.launch.model.clone(),
            cell.launch.tier.is_none(),
            launch.profiles_for(scope).0["worker"].tier_stamp.is_none(),
            cell.args
                .windows(2)
                .any(|pair| pair == ["--model", "sonnet"]),
        )
    });
    assert_eq!(
        outcomes,
        std::array::from_fn(|_| ("pi".to_owned(), Some("sonnet".to_owned()), true, true, true))
    );
}

#[test]
fn opencode_model_overrides_finalize_without_provider_model_args() {
    let root = tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.profiles =
        toml::from_str("[worker]\nagent = 'opencode'\nmodel = 'opencode-go/deepseek-v4.1-flash'")
            .unwrap();
    machine.agents.teams =
        toml::from_str("[crew]\nleader = 'code'\nroles = [{role = 'code', profile = 'worker'}]")
            .unwrap();
    let mut launch = load_with_roots(&machine, root.path(), root.path()).unwrap();
    launch.subagent_profiles = launch.profiles.clone();
    for (scope, target) in [
        (ProfileScope::Agents, "worker"),
        (ProfileScope::Subagents, "worker"),
        (ProfileScope::Agents, "crew"),
    ] {
        let mut layout = launch_under(
            &launch,
            &machine.tiers,
            scope,
            target,
            None,
            Some("gpt-5"),
            Some("opencode"),
            |_, _| None,
        )
        .unwrap_or_else(|error| panic!("OpenCode must accept another provider's model: {error}"))
        .layout;
        crate::harness::plan::finalize_launch_layout(
            &mut layout,
            crate::harness::plan::LaunchFinalizeOptions {
                smart_compact: None,
                harness: Some(crate::agents::resolve_harness("opencode").unwrap()),
                permission_mode: None,
                isolation: None,
                preset: &crate::agents::LaunchPreset {
                    model: Some("gpt-5".into()),
                    ..Default::default()
                },
                passthrough: &[],
                budget: None,
                max_turns: None,
                models: &Default::default(),
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), "opencode");
        assert_eq!(cell.launch.model.as_deref(), Some("gpt-5"));
        assert_eq!(
            cell.launch
                .record
                .as_ref()
                .and_then(|record| record.model.as_deref()),
            Some("gpt-5")
        );
        assert!(cell.args.is_empty(), "{:?}", cell.args);
    }
}

#[test]
fn fast_suffix_routes_the_base_definition() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for kind in ["claude", "codex"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\ndescription: Base\n---\nBase.",
        )
        .unwrap();
    }
    std::fs::write(
        root.path().join("agents/reviewer.md"),
        "---\ndescription: Reviewer\ntier: junior\ntools: [Bash]\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    let project = tempdir().unwrap();
    let launch = load_with_roots(&machine, project.path(), root.path()).unwrap();

    let reviewer = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "reviewer-fast",
            Some(super::super::tiers::ModelTier::Senior),
            None,
            Some("codex"),
            |_, _| None,
        )
        .unwrap(),
    );
    assert_eq!(
        reviewer.kind.as_str(),
        "codex",
        "reviewer-fast --tier senior --harness codex must route reviewer onto codex"
    );
    assert_eq!(reviewer.launch.model.as_deref(), Some("astra"));
    assert_eq!(
        reviewer.launch.tier.as_ref().map(|stamp| stamp.tier),
        Some(super::super::tiers::ModelTier::Senior)
    );
}

#[test]
fn team_cli_models_route_each_markdown_role() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("writer", "harness: claude\ntier: junior\ntools: [Bash]"),
        ("coder", "harness: codex\ntier: junior\ntools: [Bash]"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Role\n{fields}\n---\nWork."),
        )
        .unwrap();
    }
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    machine.agents.teams = toml::from_str("[forge]\nleader = 'writer'\nroles = [{role = 'writer', profile = 'writer'}, {role = 'coder', profile = 'coder'}]").unwrap();
    for (tier, model, spent) in [
        (None, Some("opus"), true),
        (Some(super::super::tiers::ModelTier::Senior), None, false),
    ] {
        let launch = load_with_roots(&machine, root.path(), root.path()).unwrap();
        let mut layout = launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "forge",
            tier,
            model,
            None,
            move |kind, _| {
                (spent && kind == "claude").then_some(crate::agents::TierSkipReason::LoggedOut)
            },
        )
        .unwrap()
        .layout;
        crate::harness::plan::finalize_launch_layout(
            &mut layout,
            crate::harness::plan::LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &crate::agents::LaunchPreset {
                    model: model.map(str::to_owned),
                    ..Default::default()
                },
                passthrough: &[],
                budget: None,
                max_turns: None,
                models: &Default::default(),
            },
        )
        .unwrap();
        let cells: Vec<_> = layout.agent_cells().collect();
        for (index, cell) in cells.iter().enumerate() {
            let codex = model.is_none() && index == 1;
            assert_eq!(cell.kind.as_str(), if codex { "codex" } else { "claude" });
            assert_eq!(
                cell.launch.model.as_deref(),
                Some(if codex { "astra" } else { "opus" })
            );
            assert_eq!(cell.launch.tier.as_ref().map(|stamp| stamp.tier), tier);
        }
    }
    machine
        .agents
        .profiles
        .0
        .insert("coder".into(), toml::from_str("agent = 'codex'").unwrap());
    let launch = load_with_roots(&machine, root.path(), root.path()).unwrap();
    let tiered = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "forge",
        Some(super::super::tiers::ModelTier::Senior),
        None,
        None,
        |_, _| None,
    )
    .unwrap();
    let coder = tiered.layout.agent_cells().nth(1).unwrap();
    assert_eq!(
        (
            coder.kind.as_str(),
            coder.launch.tier.as_ref().map(|stamp| stamp.tier)
        ),
        ("codex", Some(super::super::tiers::ModelTier::Senior)),
        "--tier reaches a role whose row carries no definition, as a bare name"
    );
    let mut layout = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "forge",
        None,
        Some("opus"),
        None,
        |kind, _| (kind == "claude").then_some(crate::agents::TierSkipReason::LoggedOut),
    )
    .unwrap()
    .layout;
    crate::harness::plan::finalize_launch_layout(
        &mut layout,
        crate::harness::plan::LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: None,
            isolation: None,
            preset: &crate::agents::LaunchPreset {
                model: Some("opus".into()),
                ..Default::default()
            },
            passthrough: &[],
            budget: None,
            max_turns: None,
            models: &Default::default(),
        },
    )
    .unwrap();
    let cells: Vec<_> = layout.agent_cells().collect();
    assert_eq!(cells[0].launch.model.as_deref(), Some("opus"));
    assert_eq!(cells[1].launch.model.as_deref(), Some("opus"));
    assert!(cells[0].launch.tier.is_none());
    assert!(cells[1].launch.tier.is_none());
}

#[test]
fn trusted_repo_unknown_frontmatter_key_fails_definition() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Worker\nharness: claude\nallowed_tools: ['Bash(*)']\n---\n",
    );
    let (_machine, effective) = load_trusted_project(config.path(), project.path(), "", "");
    assert!(!effective.profiles.0.contains_key("~worker"));
    let detail = effective
        .definition_failure_for("~worker")
        .expect("unknown allowed_tools key must fail the definition");
    assert!(
        detail.contains("worker.md") && detail.contains("allowed_tools"),
        "{detail}"
    );
}

#[test]
fn model_aliases_and_tiers_in_project_are_ignored() {
    let profile: Profile =
        toml::from_str("agent = 'claude'\nmodel_tier = {tier = 'principal', fell_back = true}")
            .unwrap();
    assert!(profile.model_tier.is_none());
    for text in [
        "[models.codex]\nsol = { id = 'gpt-6.1-sol' }\n",
        "[tiers]\nsenior = ['claude']\n",
        "[agents]\ngit-reminder = false\n",
        "[lsp]\nreserve-percent = 20\nreserve-min = '2G'\nidle-timeout = '1m'\nrecycle-factor = 1\nrecycle-min = '0'\n",
    ] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        write_project_config(&project, text);
        load(&AgentsConfig::default(), project.path(), config.path())
            .unwrap_or_else(|err| panic!("untrusted {text}: {err}"));
        crate::trust::grant_with_roots(project.path(), config.path())
            .unwrap_or_else(|err| panic!("grant {text}: {err}"));
        load(&AgentsConfig::default(), project.path(), config.path())
            .unwrap_or_else(|err| panic!("trusted {text}: {err}"));
    }
}

fn load(machine: &AgentsConfig, project_root: &Path, config_root: &Path) -> Result<LaunchAgents> {
    let config = MachineConfig {
        agents: machine.clone(),
        ..Default::default()
    };
    super::load_with_roots(&config, project_root, config_root)
}

fn profile(agent: &str) -> Profile {
    Profile {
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
        agent: agent.to_owned(),
        isolation: None,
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
        auto_compact: None,
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        env: Default::default(),
    }
}

fn profiles(entries: impl IntoIterator<Item = (&'static str, Profile)>) -> ProfilesConfig {
    ProfilesConfig::from(
        entries
            .into_iter()
            .map(|(name, profile)| (name.to_owned(), profile))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn write_project_config(dir: &tempfile::TempDir, text: &str) {
    let config_dir = dir.path().join(".rimz");
    std::fs::create_dir_all(&config_dir).expect("mkdir .rimz");
    std::fs::write(config_dir.join("config.toml"), text).expect("write config");
}

#[test]
fn diagnosis_reaches_through_a_project_trust_parse_error() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[profiles.planner]\nharness = \"claude\"\nharness = \"codex\"\n",
    );

    let effective = load(&AgentsConfig::default(), project.path(), config.path())
        .expect("unparsable .rimz/config.toml stays isolated from home launches");
    assert!(
        effective
            .unreadable_repo_files()
            .iter()
            .any(|file| file.path == project.path().join(".rimz/config.toml")),
        "{:?}",
        effective.unreadable_repo_files()
    );

    let unavailable = project_tasks(project.path(), config.path())
        .expect("ungranted unreadable config stays isolated")
        .expect("unparsable .rimz/config.toml reports unavailable project task source");
    assert!(
        unavailable.tasks.0.is_empty()
            && unavailable.held.is_empty()
            && unavailable.source_unavailable,
        "unparsable .rimz/config.toml with no prior task grants marks source unavailable: {unavailable:?}"
    );

    let Err(trust_error) =
        crate::trust::project_config_value_with_roots(project.path(), config.path())
    else {
        panic!("duplicate project key must fail strict config read");
    };
    let error = EffectiveConfigErr::from(trust_error);
    let diagnosis = error.diagnosis().expect("nested parse diagnosis");

    assert_eq!(diagnosis.line(), Some(3));
    assert_eq!(
        diagnosis.problem(),
        "`harness` is defined more than once in the same table"
    );
}

fn role(role: &str, profile: &str) -> RoleBinding {
    RoleBinding {
        signals: Vec::new(),
        owns: Vec::new(),
        flip_compact: None,
        idle_compact: None,
        smart_compact: None,
        keep_warm: None,
        role: role.to_owned(),
        profile: profile.to_owned(),
        mode: None,
        model: None,
        effort: None,
        fast: None,
        budget: None,
        auto_compact: None,
    }
}

fn machine_agents(profiles: ProfilesConfig, teams: TeamsConfig) -> AgentsConfig {
    AgentsConfig {
        profiles,
        teams,
        ..AgentsConfig::default()
    }
}

fn effective_profiles(
    machine: &ProfilesConfig,
    project_root: &std::path::Path,
    config_root: &std::path::Path,
) -> Result<ProfilesConfig> {
    load(
        &machine_agents(machine.clone(), TeamsConfig::default()),
        project_root,
        config_root,
    )
    .map(|launch| launch.profiles)
}

fn effective_teams(
    machine: &TeamsConfig,
    project_root: &std::path::Path,
    config_root: &std::path::Path,
) -> Result<TeamsConfig> {
    load(
        &machine_agents(ProfilesConfig::default(), machine.clone()),
        project_root,
        config_root,
    )
    .map(|launch| launch.teams)
}

fn block_untrusted_profile_reference(
    spec: Option<&str>,
    profiles: &ProfilesConfig,
    commands: &CommandsConfig,
    teams: &TeamsConfig,
    project_root: &std::path::Path,
    config_root: &std::path::Path,
) -> Result<()> {
    let agents = machine_agents(profiles.clone(), teams.clone());
    let launch = load(&agents, project_root, config_root)?;
    launch.block_untrusted_reference(ProfileScope::Agents, spec, commands)
}

fn load_project_tasks(
    project_root: &std::path::Path,
    config_root: &std::path::Path,
) -> Result<ProjectTasks> {
    project_tasks(project_root, config_root).map(|tasks| tasks.expect("project tasks"))
}

#[test]
fn trusted_repo_profiles_inherit_native_compaction_defaults() {
    use crate::config::AutoCompactWindow;

    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    std::fs::write(
        config.path().join("agents/pi.md"),
        "---\ndescription: Pi base\ntools: [Read]\n---\nPi house.\n",
    )
    .unwrap();
    std::fs::write(
        config.path().join("agents/antigravity.md"),
        "---\ndescription: Antigravity base\ntools: [Read]\n---\nAntigravity house.\n",
    )
    .unwrap();
    std::fs::write(
        config.path().join("agents/md-worker.md"),
        "---\ndescription: MD Worker\nharness: codex\n---\nMD worker.\n",
    )
    .unwrap();
    std::fs::write(
        config.path().join("agents/md-agy.md"),
        "---\ndescription: MD Agy\nharness: antigravity\n---\nMD agy.\n",
    )
    .unwrap();
    std::fs::write(
        config.path().join("agents/md-agy-explicit.md"),
        "---\ndescription: MD Agy Explicit\nharness: antigravity\nauto-compact: 400k\n---\nMD explicit.\n",
    )
    .unwrap();
    std::fs::write(
        config.path().join("agents/md-bad-ac.md"),
        "---\ndescription: MD Bad\nharness: codex\nauto-compact: bogus\n---\nMD bad.\n",
    )
    .unwrap();
    for (rel, content) in [
        (
            ".rimz/agents/worker.md",
            "---\ndescription: Worker\nharness: codex\n---\n",
        ),
        (
            ".rimz/agents/agy-row.md",
            "---\ndescription: Agy\nharness: antigravity\n---\n",
        ),
        (
            ".rimz/agents/agy-explicit.md",
            "---\ndescription: Agy explicit\nharness: antigravity\nauto-compact: 400k\n---\n",
        ),
        (
            ".rimz/agents/bad-ac.md",
            "---\ndescription: Bad\nharness: codex\nauto-compact: bogus\n---\n",
        ),
        (
            ".rimz/agents/bad-off.md",
            "---\ndescription: Bad off\nharness: antigravity\nauto-compact: 'off'\n---\n",
        ),
        (
            ".rimz/agents/parent.md",
            "---\ndescription: Parent\nharness: codex\nauto-compact: 200k\n---\n",
        ),
        (
            ".rimz/agents/child.md",
            "---\ndescription: Child\nextends: parent\n---\n",
        ),
        (
            ".rimz/agents/pi-row.md",
            "---\ndescription: Pi\nharness: pi\n---\n",
        ),
        (
            ".rimz/agents/amp-row.md",
            "---\ndescription: Amp\nharness: amp\n---\n",
        ),
        (
            ".rimz/agents/claude-row.md",
            "---\ndescription: Claude\nharness: claude\nauto-compact: 200k\n---\n",
        ),
        (
            ".rimz/agents/planner.md",
            "---\ndescription: Planner\nextends: claude-row\n---\n",
        ),
        (
            ".rimz/subagents/sub-worker.md",
            "---\ndescription: Sub worker\nharness: codex\n---\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    for (setting, expected_default, expected_codex, expected_agy) in [
        (None, Some(272_000), Some("272000"), Some("272000")),
        (
            Some(AutoCompactWindow::Tokens(300_000)),
            Some(300_000),
            Some("300000"),
            Some("300000"),
        ),
        (Some(AutoCompactWindow::Off), None, None, None),
    ] {
        let machine_toml = match setting {
            None => String::new(),
            Some(AutoCompactWindow::Tokens(n)) => format!("[harness]\nauto_compact = '{n}'\n"),
            Some(AutoCompactWindow::Off) => "[harness]\nauto_compact = 'off'\n".to_owned(),
        };
        let cfg_path = config.path().join("config.toml");
        std::fs::write(&cfg_path, &machine_toml).unwrap();
        let machine = MachineConfig::parse_text(&cfg_path, &machine_toml, config.path()).unwrap();
        let effective = load_with_roots(&machine, project.path(), config.path()).unwrap();
        let effective_auto_compact = |name: &str, profiles: &crate::config::ProfilesConfig| {
            agents_spec::resolve_spec_with_selection(
                Some(name),
                profiles,
                profiles,
                &crate::config::CommandsConfig::default(),
                &crate::config::TeamsConfig::default(),
                crate::config::Selection::default(),
            )
            .unwrap()
            .agent_cells()
            .next()
            .unwrap()
            .auto_compact
            .clone()
        };
        let md_worker = agents_spec::resolve_profile("md-worker", &effective.profiles).unwrap();
        let md_agy = agents_spec::resolve_profile("md-agy", &effective.profiles).unwrap();
        let md_agy_explicit =
            agents_spec::resolve_profile("md-agy-explicit", &effective.profiles).unwrap();
        for (name, profiles) in [
            ("~worker", &effective.profiles),
            ("~sub-worker", &effective.subagent_profiles),
        ] {
            let worker = agents_spec::resolve_profile(name, profiles).unwrap();
            assert_eq!(worker.auto_compact_default, expected_default);
            assert_eq!(worker.auto_compact_default, md_worker.auto_compact_default);
            assert_eq!(
                effective_auto_compact(name, profiles).as_deref(),
                expected_codex
            );
        }
        let agy = agents_spec::resolve_profile("~agy-row", &effective.profiles).unwrap();
        assert_eq!(agy.auto_compact_default, expected_default);
        assert_eq!(agy.auto_compact_default, md_agy.auto_compact_default);
        assert_eq!(
            effective_auto_compact("~agy-row", &effective.profiles).as_deref(),
            expected_agy
        );
        let agy_explicit =
            agents_spec::resolve_profile("~agy-explicit", &effective.profiles).unwrap();
        assert_eq!(agy_explicit.auto_compact.as_deref(), Some("400000"));
        assert_eq!(agy_explicit.auto_compact, md_agy_explicit.auto_compact);
        assert_eq!(
            effective_auto_compact("~pi-row", &effective.profiles).as_deref(),
            expected_agy
        );
        assert_eq!(
            effective_auto_compact("~amp-row", &effective.profiles),
            None,
            "a kind with no enforcer takes no default"
        );
        let md_bad_reason = machine
            .definition_failure_for("md-bad-ac")
            .expect("md-bad-ac must fail");
        assert!(
            md_bad_reason.ends_with(
                "sets `auto-compact: bogus`; rimz takes a token count from 100k through 1M, \
                 spelled '200k', '200000', or '1m'"
            ),
            "{md_bad_reason}"
        );
        let proj_bad_reason = effective
            .definition_failure_for("~bad-ac")
            .expect("bad-ac must fail per definition");
        assert_eq!(
            proj_bad_reason,
            format!(
                "{}: sets `auto-compact: bogus`; rimz takes a token \
                 count from 100k through 1M, spelled '200k', '200000', or '1m'",
                project.path().join(".rimz/agents/bad-ac.md").display()
            )
        );
        let proj_off_reason = effective
            .definition_failure_for("~bad-off")
            .expect("bad-off must fail per definition");
        assert_eq!(
            proj_off_reason,
            format!(
                "{}: sets `auto-compact: off`; rimz takes a token \
                 count from 100k through 1M, spelled '200k', '200000', or '1m'",
                project.path().join(".rimz/agents/bad-off.md").display()
            )
        );
        for name in ["~parent", "~child", "~claude-row", "~planner"] {
            assert_eq!(
                agents_spec::resolve_profile(name, &effective.profiles)
                    .unwrap()
                    .auto_compact
                    .as_deref(),
                Some("200000")
            );
        }
        for name in ["~pi-row", "codex"] {
            assert_eq!(
                agents_spec::resolve_profile(name, &effective.profiles)
                    .unwrap()
                    .auto_compact,
                None
            );
        }
    }
}

#[test]
fn trusted_repo_profile_overlays_machine_profile() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: codex\n---\nRepo planner.\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    machine
        .agents
        .profiles
        .0
        .insert("planner".into(), profile("claude"));

    let effective = load_with_roots(&machine, project.path(), config.path()).expect("effective");
    assert_eq!(effective.profiles.0["planner"].agent, "claude");
    assert_eq!(effective.profiles.0["~planner"].agent, "codex");
    let cell = first_cell(
        launch_under(
            &effective,
            &machine.tiers,
            ProfileScope::Agents,
            "planner",
            None,
            None,
            None,
            |_, _| None,
        )
        .expect("doorway resolves repo overlay"),
    );
    assert_eq!(cell.kind.as_str(), "codex");
}

#[test]
fn trusted_load_reads_a_non_table_packs_subagents_or_lsp_as_absent() {
    let config = tempdir().expect("config");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    let failures: Vec<_> = [
        "packs = \"crew/core\"\n",
        "subagents = [{ helper = {} }]\n",
        "lsp = [{ servers = {} }]\n",
    ]
    .into_iter()
    .filter_map(|text| {
        let project = tempdir().expect("project");
        write_project_config(&project, text);
        crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
        let effective = load_with_roots(&machine, project.path(), config.path());
        effective.err().map(|error| (text, error.to_string()))
    })
    .collect();

    assert_eq!(failures, Vec::<(&str, String)>::new());
}

#[test]
fn trusted_project_tasks_load_with_project_root() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[tasks.wait]\nargs = [\"rimz\", \"agents\", \"codex\", \"triage\"]\ntimeout = \"1h\"\naccount = \"work\"\ncron = \"0 8 * * *\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");
    let wait = loaded.tasks.0.get("wait").expect("wait task");

    assert!(loaded.held.is_empty());
    assert_eq!(loaded.config_path, project.path().join(".rimz/config.toml"));
    assert_eq!(wait.root, project.path());
    assert_eq!(wait.account, Some("work".parse().expect("login name")));
    assert_eq!(wait.args, ["rimz", "agents", "codex", "triage"]);
    assert_eq!(wait.timeout.as_deref(), Some("1h"));
}

#[test]
fn dependabot_repair_is_a_command_row_and_loads() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(&project, include_str!("../../../../../.rimz/config.toml"));
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");
    let task = &loaded.tasks.0["dependabot-repair"];
    assert_eq!(task.refused, None);
    assert_eq!(
        task.args,
        [
            "uv",
            "run",
            "--no-project",
            "--script",
            "loops/dependabot/dependabot.py",
            "run",
            "--quiet-period",
            "1"
        ]
    );
    assert_eq!(task.timeout.as_deref(), Some("15m"));
    assert_eq!(task.cron.as_deref(), Some("0 * * * *"));
}

#[test]
fn untrusted_project_tasks_stay_visible_with_state() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\n",
    );

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");

    assert_eq!(
        loaded.held.get("wait").map(|refusal| refusal.state()),
        Some(ItemState::New)
    );
    assert!(loaded.tasks.0.contains_key("wait"));
}

#[test]
fn granted_project_task_stays_held_when_static_target_is_held() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/workflow.js",
        "export default () => 1;\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/coder.md",
        "---\ndescription: Coder\nharness: claude\n---\nBody.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nleader: lead\nstages: [Build]\nroles:\n  - { role: lead, profile: claude, owns: [Build] }\n---\nCrew.\n",
    );
    write_project_config(
        &project,
        "[tasks.run-wf]\nkind = \"workflow\"\ntarget = \"ship\"\ncron = \"0 * * * *\"\n\
         [tasks.run-agent]\nkind = \"agent\"\ntarget = \"coder\"\ncron = \"0 * * * *\"\n\
         [tasks.run-team]\nkind = \"team\"\ntarget = \"crew\"\ncron = \"0 * * * *\"\n\
         [tasks.run-resume]\nkind = \"agent\"\ntarget = \"resume\"\ncron = \"0 * * * *\"\n",
    );
    for task in ["run-wf", "run-agent", "run-team", "run-resume"] {
        crate::trust::grant_item_with_roots(
            project.path(),
            config.path(),
            &ItemId::new(ItemKind::Task, task),
        )
        .expect("grant task");
    }

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");
    assert_eq!(
        loaded
            .held
            .get("run-wf")
            .map(|r| (r.requested(), r.held(), r.state())),
        Some((
            Some(&ItemId::new(ItemKind::Task, "run-wf")),
            &ItemId::new(ItemKind::Workflow, "ship"),
            ItemState::New,
        ))
    );
    assert_eq!(
        loaded
            .held
            .get("run-agent")
            .map(|r| (r.requested(), r.held(), r.state())),
        Some((
            Some(&ItemId::new(ItemKind::Task, "run-agent")),
            &ItemId::new(ItemKind::Agent, "coder"),
            ItemState::New,
        ))
    );
    assert_eq!(
        loaded
            .held
            .get("run-team")
            .map(|r| (r.requested(), r.held(), r.state())),
        Some((
            Some(&ItemId::new(ItemKind::Task, "run-team")),
            &ItemId::new(ItemKind::Team, "crew"),
            ItemState::New,
        ))
    );
    assert!(
        !loaded.held.contains_key("run-resume"),
        "target = \"resume\" is not a repo definition and must stay unheld: {:?}",
        loaded.held
    );

    for item in [
        ItemId::new(ItemKind::Workflow, "ship"),
        ItemId::new(ItemKind::Agent, "coder"),
        ItemId::new(ItemKind::Team, "crew"),
    ] {
        crate::trust::grant_item_with_roots(project.path(), config.path(), &item)
            .expect("grant target");
    }
    let after = load_project_tasks(project.path(), config.path()).expect("after grant");
    assert!(after.held.is_empty(), "{:?}", after.held);
}

#[test]
fn project_tasks_ignore_machine_local_fields() {
    let cases = [
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ndir = \"/tmp/linked\"\ncron = \"0 8 * * *\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"/tmp/other\"\ncron = \"0 8 * * *\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nwait = { kind = \"codex\", session = \"sess\", handle = \"@codex\" }\ncron = \"0 8 * * *\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ndeadline = \"2026-07-01T12:00:00Z\"\ncron = \"0 8 * * *\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Done\"]\nrepeat = true\nexpires = \"2026-07-01T12:00:00Z\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nwait-meta = { armed_by = { kind = \"human\" }, armed_at = \"2026-07-01T12:00:00Z\" }\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nloop-task = \"other\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nbooked-by = [{ kind = \"claude\", agent_id = \"launch_lead\" }]\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nbooked-tier = \"machine\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nwatch = \"cargo test\"\n",
    ];
    for text in cases {
        let project = tempdir().expect("project");
        let config = tempdir().expect("config");
        write_project_config(&project, text);

        let loaded = load_project_tasks(project.path(), config.path()).expect("strip state field");
        let task = &loaded.tasks.0["wait"];
        assert_eq!(task.refused, None, "{text}");
        assert_eq!(task.root, project.path(), "{text}");
        assert!(task.dir.is_none(), "{text}");
        assert!(task.wait.is_none(), "{text}");
        assert!(task.wait_meta.is_none(), "{text}");
        assert!(task.deadline.is_none(), "{text}");
        assert!(task.expires.is_none(), "{text}");
        assert!(task.watch.is_none(), "{text}");
        assert!(task.loop_task.is_none(), "{text}");
        assert!(task.booked_by.is_empty(), "{text}");
        assert!(task.booked_tier.is_none(), "{text}");
    }
    let project = tempdir().expect("project");
    write_project_config(
        &project,
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nbooked-tier = \"machine\"\n",
    );
    let notices = crate::config::project_file::project_key_notices(project.path());
    assert!(
        notices
            .iter()
            .any(|notice| notice.key().contains("booked-tier")),
        "{notices:?}"
    );
}

#[test]
fn project_tasks_validate_schedule_shape() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"soon\"\n",
    );

    let loaded = load_project_tasks(project.path(), config.path()).expect("refused row loads");
    let refused = loaded.tasks.0["wait"]
        .refused
        .as_ref()
        .expect("bad cron refuses row");
    assert!(refused.detail.contains("soon"), "{}", refused.detail);
}

#[test]
fn project_tasks_must_repeat() {
    for text in [
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nfire-at = \"2030-01-01T00:00:00Z\"\n",
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Done\"]\n",
    ] {
        let project = tempdir().expect("project");
        let config = tempdir().expect("config");
        write_project_config(&project, text);

        let loaded = load_project_tasks(project.path(), config.path()).expect("refused row loads");
        let refused = loaded.tasks.0["wait"]
            .refused
            .as_ref()
            .expect("one-shot refuses row");
        assert!(
            refused
                .detail
                .contains("a repository cannot delete its own one-shot row"),
            "{text}: {}",
            refused.detail
        );
    }
}

#[test]
fn project_tasks_accept_repeating_conditions_hold_and_each_worktree() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        r#"
[tasks.pr_watch]
args = ["true"]
timeout = "1m"
when = ["pr=open"]
repeat = true

[tasks.fanout]
args = ["true"]
timeout = "1m"
when = ["ci=passed && team.stage=Done"]
for = "5m"
repeat = true
each-worktree = true

[tasks.cron_fanout]
args = ["true"]
timeout = "1m"
cron = "0 * * * *"
each-worktree = true

[tasks.window_watch]
args = ["true"]
timeout = "1m"
when = ["window.5h.left>=40"]
repeat = true
provider = "claude"
account = "work"
"#,
    );

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");
    let pr_watch = &loaded.tasks.0["pr_watch"];
    assert_eq!(pr_watch.when.as_deref(), Some(&["pr=open".to_owned()][..]));
    assert!(pr_watch.repeat);
    assert!(!pr_watch.each_worktree);

    let fanout = &loaded.tasks.0["fanout"];
    assert_eq!(
        fanout.when.as_deref(),
        Some(&["ci=passed && team.stage=Done".to_owned()][..])
    );
    assert_eq!(fanout.hold.as_deref(), Some("5m"));
    assert!(fanout.repeat);
    assert!(fanout.each_worktree);

    let cron_fanout = &loaded.tasks.0["cron_fanout"];
    assert_eq!(cron_fanout.cron.as_deref(), Some("0 * * * *"));
    assert!(cron_fanout.each_worktree);

    let window_watch = &loaded.tasks.0["window_watch"];
    assert_eq!(window_watch.provider.as_deref(), Some("claude"));
    assert_eq!(
        window_watch
            .account
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("work")
    );

    write_project_config(
        &project,
        "[tasks.bad]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\nfor = \"30m\"\n",
    );
    let loaded = load_project_tasks(project.path(), config.path()).expect("for without when");
    assert!(
        loaded.tasks.0["bad"]
            .refused
            .as_ref()
            .expect("for without when refuses")
            .detail
            .contains("for")
    );

    write_project_config(
        &project,
        "[tasks.bad]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"pr=open\"]\nrepeat = true\nfor = \"0s\"\n",
    );
    let loaded = load_project_tasks(project.path(), config.path()).expect("zero hold");
    assert!(
        loaded.tasks.0["bad"]
            .refused
            .as_ref()
            .expect("zero hold refuses")
            .detail
            .contains("0s")
    );

    write_project_config(
        &project,
        "[tasks.bad]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"window.5h.left>=40\"]\nrepeat = true\n",
    );
    let loaded =
        load_project_tasks(project.path(), config.path()).expect("window without provider");
    assert!(
        loaded.tasks.0["bad"]
            .refused
            .as_ref()
            .expect("window without provider refuses")
            .detail
            .contains("provider")
    );
}

#[test]
fn project_tasks_refuse_signals_and_ignore_watch() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nsignal = \"ci.failed\"\nrepeat = true\nmatch = { branch = \"feature\" }\n",
    );

    let loaded = load_project_tasks(project.path(), config.path()).expect("signal project task");
    let task = &loaded.tasks.0["wait"];
    assert_eq!(
        task.refused.as_ref().map(|refused| refused.detail.as_str()),
        Some(
            "a task no longer fires on `signal`: fire on a state with `when`, or have a workflow \
             `subscribe` to the signal"
        )
    );

    write_project_config(
        &project,
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\nwatch = \"cargo test\"\n",
    );
    let loaded = load_project_tasks(project.path(), config.path()).expect("watch stripped");
    let task = &loaded.tasks.0["wait"];
    assert_eq!(task.refused, None);
    assert!(task.watch.is_none());
}

#[test]
fn untrusted_repo_profiles_are_inert_until_referenced() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    let machine = profiles([("local", profile("claude"))]);

    write_project_config(&project, "display_name = \"Query Engine\"\n");
    let effective = effective_profiles(&machine, project.path(), config.path()).expect("effective");
    assert_eq!(effective, machine);

    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: claude\n---\n",
    );
    let effective = effective_profiles(&machine, project.path(), config.path()).expect("effective");
    assert_eq!(effective, machine);
    block_untrusted_profile_reference(
        Some("local"),
        &effective,
        &CommandsConfig::default(),
        &TeamsConfig::default(),
        project.path(),
        config.path(),
    )
    .expect("machine profile stays launchable");

    assert!(matches!(
        block_untrusted_profile_reference(
            Some("planner"),
            &effective,
            &CommandsConfig::default(),
            &TeamsConfig::default(),
            project.path(),
            config.path(),
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.state() == crate::trust::ItemState::New
    ));
}

#[test]
fn untrusted_repo_profile_reference_is_detected_inside_requested_shape() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/claude.md",
        "---\ndescription: Claude\nharness: claude\n---\n",
    );
    let profiles = ProfilesConfig::default();
    let commands = CommandsConfig::default();
    let teams = TeamsConfig::default();

    assert!(matches!(
        block_untrusted_profile_reference(
            Some("planner,codex"),
            &profiles,
            &commands,
            &teams,
            project.path(),
            config.path(),
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.state() == crate::trust::ItemState::New
    ));
    for spec in ["planner:lead", "codex/planner:lead"] {
        assert!(matches!(
            block_untrusted_profile_reference(
                Some(spec),
                &profiles,
                &commands,
                &teams,
                project.path(),
                config.path(),
            ),
            Err(EffectiveConfigErr::Held(ref refusal))
                if refusal.state() == crate::trust::ItemState::New
        ));
    }
    block_untrusted_profile_reference(
        Some("claude"),
        &profiles,
        &commands,
        &teams,
        project.path(),
        config.path(),
    )
    .expect("repo profile named like a built-in kind stays inert for the built-in launch");

    let commands = CommandsConfig(BTreeMap::from([(
        "planner:lead".to_owned(),
        "true".to_owned(),
    )]));
    block_untrusted_profile_reference(
        Some("planner:lead"),
        &profiles,
        &commands,
        &teams,
        project.path(),
        config.path(),
    )
    .expect("exact machine command with a colon stays launchable");
}

#[test]
fn repo_empty_dir_profiles_are_admitted_in_both_scopes() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/agents/searcher.md",
        "---\ndescription: Searcher\nharness: claude\nempty-dir: true\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/sub-searcher.md",
        "---\ndescription: Sub searcher\nharness: claude\nempty-dir: true\n---\n",
    );
    let (_machine, effective) = load_trusted_project(config.path(), project.path(), "", "");
    for (profiles, name) in [
        (&effective.profiles, "~searcher"),
        (&effective.subagent_profiles, "~sub-searcher"),
    ] {
        assert!(profiles.0.contains_key(name));
        assert_eq!(
            serde_json::to_value(&profiles.0[name]).unwrap()["empty-dir"],
            true
        );
    }
    let binding: RoleBinding = toml::from_str("role = 'lead'\nprofile = '~searcher'").unwrap();
    let error = crate::harness::spec::resolve_role(&binding, &effective.profiles)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("searcher") && error.contains("empty-dir") && error.contains("share"),
        "{error}"
    );
}

#[test]
fn repo_profile_typo_reports_unknown_base_not_machine_escape() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/agents/child.md",
        "---\ndescription: Child\nextends: typoo\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    machine
        .agents
        .profiles
        .0
        .insert("machine-base".into(), profile("claude"));

    let effective =
        load_with_roots(&machine, project.path(), config.path()).expect("per-row failure loads");
    assert!(!effective.profiles.0.contains_key("~child"));
    let detail = effective
        .definition_failure_for("~child")
        .expect("typo fails the definition");
    assert!(
        detail.contains("child.md") && detail.contains("typoo"),
        "{detail}"
    );
}

#[test]
fn trusted_repo_subagent_profile_overlays_machine_profile() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/subagents/reviewer.md",
        "---\ndescription: Reviewer\nharness: codex\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    machine
        .subagents
        .profiles
        .0
        .insert("reviewer".into(), profile("claude"));

    let effective = load_with_roots(&machine, project.path(), config.path()).expect("effective");
    assert_eq!(effective.subagent_profiles.0["reviewer"].agent, "claude");
    assert_eq!(effective.subagent_profiles.0["~reviewer"].agent, "codex");
    let cell = first_cell(
        launch_under(
            &effective,
            &machine.tiers,
            ProfileScope::Subagents,
            "reviewer",
            None,
            None,
            None,
            |_, _| None,
        )
        .expect("doorway resolves repo subagent"),
    );
    assert_eq!(cell.kind.as_str(), "codex");
}

#[test]
fn trusted_repo_allowlist_can_reference_repo_subagent_profile() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: claude\nsubagents: [repo-child]\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/repo-child.md",
        "---\ndescription: Repo child\nharness: codex\n---\n",
    );
    let (_machine, effective) = load_trusted_project(config.path(), project.path(), "", "");

    assert_eq!(
        effective
            .profiles
            .0
            .get("~planner")
            .and_then(|profile| profile.subagents.as_deref()),
        Some(["~repo-child".to_owned()].as_slice())
    );
    assert!(effective.subagent_profiles.0.contains_key("~repo-child"));
    let mut sources = crate::config::AgentSpecSources::default();
    effective.overlay_profile_sources(&mut sources);
    assert_eq!(
        sources.profile(ProfileScope::Agents, "~planner"),
        Some(project.path().join(".rimz/agents/planner.md").as_path())
    );
    assert_eq!(
        sources.profile(ProfileScope::Subagents, "~repo-child"),
        Some(
            project
                .path()
                .join(".rimz/subagents/repo-child.md")
                .as_path()
        )
    );
    for (scope, name) in [
        (ProfileScope::Agents, "~planner"),
        (ProfileScope::Subagents, "~repo-child"),
    ] {
        assert_eq!(
            serde_json::to_value(sources.profile_origin(scope, name)).unwrap(),
            serde_json::json!({"origin": "project"})
        );
    }
}

#[test]
fn untrusted_repo_subagent_profiles_are_inert_and_block_on_reference() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_test_file(
        project.path(),
        ".rimz/subagents/reviewer.md",
        "---\ndescription: Reviewer\nharness: codex\n---\n",
    );
    let machine = profiles([("local", profile("claude"))]);
    let mut machine_config = MachineConfig::default();
    machine_config.subagents.profiles = machine.clone();
    let launch =
        super::load_with_roots(&machine_config, project.path(), config.path()).expect("effective");

    assert_eq!(launch.subagent_profiles, machine);
    assert!(matches!(
        launch.block_untrusted_reference(
            ProfileScope::Subagents,
            Some("reviewer"),
            &CommandsConfig::default(),
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.state() == crate::trust::ItemState::New
    ));
}

#[test]
fn repo_profiles_resolve_repo_and_builtin_bases() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/agents/base.md",
        "---\ndescription: Base\nharness: codex\nmode: ask\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/child.md",
        "---\ndescription: Child\nextends: base\neffort: high\n---\n",
    );
    let (_machine, effective) = load_trusted_project(config.path(), project.path(), "", "");

    let child = crate::harness::spec::resolve_profile("~child", &effective.profiles)
        .expect("resolve child");
    assert_eq!(child.kind.as_str(), "codex");
    assert_eq!(child.launch.mode, Some(PermissionMode::Ask));
    assert_eq!(child.launch.effort.as_deref(), Some("high"));
}

#[test]
fn trusted_repo_team_overlays_machine_team_and_resolves_prompt_paths() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/review.md",
        "---\nleader: planner\nstages: [Plan]\nroles:\n  - role: planner\n    profile: planner\n    owns: [Plan]\n---\nReview pipeline.\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    machine.agents.teams.0.insert(
        "review".to_owned(),
        Team {
            roles: vec![role("local", "local-profile")],
            keep_warm: None,
            leader: None,
            layout: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );

    let effective = load_with_roots(&machine, project.path(), config.path()).expect("effective");
    let team = effective.teams.0.get("review").expect("repo team");
    let role = &team.roles[0];
    assert_eq!(role.role, "planner");
    assert_eq!(role.profile, "~review.planner");
    assert!(
        team.append_system_prompt_files
            .iter()
            .any(|src| src.origin() == project.path().join(".rimz/teams/review.md"))
    );
    assert_eq!(effective.machine_teams.0["review"].roles[0].role, "local");
}

#[test]
fn repo_teams_compose_consensus_pieces_from_the_machine_trait_claims() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    std::fs::create_dir_all(config.path().join("traits")).unwrap();
    std::fs::write(config.path().join("traits/house.md"), "House.").unwrap();
    let machine =
        MachineConfig::load_from(&config.path().join("config.toml"), config.path()).unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Worker\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nleader: lead\nstages: [Plan, Reflect]\nconsensus: [reflect, house]\nroles:\n  - role: lead\n    profile: worker\n    owns: [Plan, Reflect]\n---\nPipeline.\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), config.path()).unwrap();
    let team = &launch.teams.0["crew"];
    assert_eq!(
        team.append_system_prompt_files,
        [
            crate::config::PromptSource::Text {
                origin: crate::harness::team_prompt::reflect_copy_path(config.path()),
                text: crate::harness::team_prompt::SHIPPED_REFLECT
                    .trim()
                    .to_owned(),
            },
            crate::config::PromptSource::Text {
                origin: config.path().join("traits/house.md"),
                text: "House.".to_owned(),
            },
            crate::config::PromptSource::Text {
                origin: project.path().join(".rimz/teams/crew.md"),
                text: "Pipeline.".to_owned(),
            },
        ]
    );
    write_test_file(project.path(), ".rimz/traits/house.md", "Repo house.");
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), config.path()).unwrap();
    assert!(
        launch.teams.0["crew"]
            .append_system_prompt_files
            .iter()
            .any(|src| matches!(
                src,
                crate::config::PromptSource::Text { origin, text }
                    if origin == &project.path().join(".rimz/traits/house.md") && text == "Repo house."
            ))
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nleader: lead\nstages: [Plan]\nconsensus: [reflect]\nroles:\n  - role: lead\n    profile: worker\n    owns: [Plan]\n---\nPipeline.\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), config.path()).unwrap();
    assert!(!launch.teams.0.contains_key("crew"));
    let detail = launch
        .definition_failure_for("crew")
        .expect("reflect without Reflect stage fails crew per-team");
    assert!(
        detail.contains("crew.md") && detail.contains("Reflect"),
        "{detail}"
    );
}

#[test]
fn untrusted_repo_team_reference_is_blocked() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/review.md",
        "---\nleader: planner\nstages: [Plan]\nroles:\n  - role: planner\n    profile: planner\n    owns: [Plan]\n---\nReview.\n",
    );

    assert_eq!(
        effective_teams(&TeamsConfig::default(), project.path(), config.path())
            .expect("untrusted effective teams"),
        TeamsConfig::default()
    );
    assert!(matches!(
        block_untrusted_profile_reference(
            Some("review"),
            &ProfilesConfig::default(),
            &CommandsConfig::default(),
            &TeamsConfig::default(),
            project.path(),
            config.path(),
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.state() == crate::trust::ItemState::New
    ));
    assert!(matches!(
        block_untrusted_profile_reference(
            Some("review.planner"),
            &ProfilesConfig::default(),
            &CommandsConfig::default(),
            &TeamsConfig::default(),
            project.path(),
            config.path(),
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.state() == crate::trust::ItemState::New
    ));
}

#[test]
fn untrusted_repo_profile_inside_machine_team_layout_is_not_blocked() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: claude\n---\n",
    );
    let machine_profiles = profiles([("local", profile("codex"))]);
    let machine_teams = TeamsConfig(BTreeMap::from([(
        "review".to_owned(),
        Team {
            roles: vec![role("coder", "local")],
            keep_warm: None,
            leader: None,
            layout: Some("coder,planner".to_owned()),
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    )]));

    block_untrusted_profile_reference(
        Some("review"),
        &machine_profiles,
        &CommandsConfig::default(),
        &machine_teams,
        project.path(),
        config.path(),
    )
    .expect("machine team never resolves repo definitions");
}

#[test]
fn untrusted_layout_trust_uses_shared_structural_cells_and_inline_precedence() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_test_file(
        project.path(),
        ".rimz/agents/planner.md",
        "---\ndescription: Planner\nharness: claude\n---\n",
    );

    for spec in [
        "planner:lead+claude,codex/term",
        "claude+planner:lead,codex/term",
        "claude+term,planner:lead/codex",
        "claude+term,codex/planner:lead",
    ] {
        assert!(
            matches!(
                block_untrusted_profile_reference(
                    Some(spec),
                    &ProfilesConfig::default(),
                    &CommandsConfig::default(),
                    &TeamsConfig::default(),
                    project.path(),
                    config.path(),
                ),
                Err(EffectiveConfigErr::Held(_))
            ),
            "{spec}"
        );
    }

    let exact_machine_command = CommandsConfig(BTreeMap::from([(
        "planner:lead".to_owned(),
        "true".to_owned(),
    )]));
    block_untrusted_profile_reference(
        Some("planner:lead"),
        &ProfilesConfig::default(),
        &exact_machine_command,
        &TeamsConfig::default(),
        project.path(),
        config.path(),
    )
    .expect("exact machine cell containing a colon stays inert");
}

fn write_home_machine_config(home: &tempfile::TempDir, text: &str) -> MachineConfig {
    write_project_config(home, text);
    let rimz_home = home.path().join(".rimz");
    MachineConfig::load_from(&rimz_home.join("config.toml"), &rimz_home).expect("machine config")
}

#[test]
fn home_machine_lsp_servers_are_machine_entries_not_untrusted_declarations() {
    let home = tempdir().unwrap();
    let machine = write_home_machine_config(
        &home,
        "[lsp.servers.rust]\ncommand = [\"rust-analyzer\"]\nextensions = [\"rs\"]\nroot-markers = [\"Cargo.toml\"]\n",
    );
    let loaded = load_with_roots(&machine, home.path(), &home.path().join(".rimz")).unwrap();
    assert!(loaded.held_lsp_servers.is_empty());
    assert!(loaded.lsp_servers.contains_key("rust"));
}

#[test]
fn home_machine_lsp_policy_keys_are_not_project_policy() {
    let home = tempdir().unwrap();
    let machine = write_home_machine_config(&home, "[lsp]\nreserve-percent = 10\n");
    load_with_roots(&machine, home.path(), &home.path().join(".rimz")).unwrap();
}

#[test]
fn home_project_config_stays_a_project_layer_when_rimz_home_is_elsewhere() {
    let home = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &home,
        "[lsp.servers.rust]\ncommand = [\"rust-analyzer\"]\nextensions = [\"rs\"]\nroot-markers = [\"Cargo.toml\"]\n",
    );
    let loaded = load(&AgentsConfig::default(), home.path(), config.path()).unwrap();
    assert_eq!(
        loaded.held_lsp_servers.keys().cloned().collect::<Vec<_>>(),
        vec!["rust".to_owned()]
    );
}

#[test]
fn a_project_row_with_a_key_outside_the_row_refuses_alone() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[tasks.ok]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n\
         [tasks.old]\nagent = \"codex\"\nprompt = \"wait\"\ncron = \"0 * * * *\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");

    assert_eq!(loaded.tasks.0["ok"].refused, None);
    let refused = loaded.tasks.0["old"]
        .refused
        .as_ref()
        .expect("old row refuses");
    assert!(
        refused.detail.contains("unknown field `agent`"),
        "{refused:?}"
    );
}

#[test]
fn tier_routes_read_an_alias_launch_word_as_its_kind() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, fields) in [("agy", "tools: [Read]"), ("mcode", "tools: [Read]")] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Base\n{fields}\n---\nWork."),
        )
        .unwrap();
    }
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    let route = |word: &str| {
        let launch = load_with_roots(&machine, root.path(), root.path()).unwrap();
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            word,
            Some(super::super::tiers::ModelTier::Intern),
            None,
            None,
            |_, _| None,
        )
        .map(|resolved| {
            let cell = first_cell(resolved);
            (cell.kind.to_string(), cell.launch.model, cell.launch.tier)
        })
        .map_err(|error| error.to_string())
    };
    for (alias, kind) in [("agy", "antigravity"), ("mcode", "minimax")] {
        let routed = route(alias);
        assert_eq!(
            routed
                .as_ref()
                .ok()
                .and_then(|(_, _, stamp)| stamp.as_ref())
                .map(|stamp| stamp.tier),
            Some(super::super::tiers::ModelTier::Intern),
            "{alias}: {routed:?}"
        );
        assert_eq!(routed, route(kind), "{alias}");
    }
}

#[test]
fn kind_base_model_route_onto_a_kind_with_only_the_built_in_base_takes_it() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read]\n---\nClaude house.\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();
    let launch = load_with_roots(&machine, root.path(), root.path()).unwrap();
    let cell = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "claude",
        None,
        Some("neon"),
        None,
        |_, _| None,
    )
    .map(first_cell)
    .expect("claude harness base routes onto the built-in antigravity base");
    assert_eq!(
        (
            cell.kind.as_str(),
            cell.system_prompt_file
                .as_ref()
                .and_then(|base| base.built_in_kind()),
            cell.launch.model.as_deref()
        ),
        ("antigravity", Some("antigravity"), Some("neon"))
    );

    launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "codex",
        None,
        Some("neon"),
        None,
        |_, _| None,
    )
    .map(|_| ())
    .expect("bare kind without base row stays accepted");
}

fn seed_definition_home(home: &std::path::Path) {
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("subagents")).unwrap();
    std::fs::create_dir_all(home.join("skills/review")).unwrap();
    std::fs::create_dir_all(home.join("skills/manual-only")).unwrap();
    std::fs::write(
        home.join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read, Skill]\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read, Skill]\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/antigravity.md"),
        "---\ndescription: Antigravity base\ntools: [Read, Skill]\n---\nAgy house.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review skill\n---\nReview body.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("skills/manual-only/SKILL.md"),
        "---\nname: manual-only\ndescription: Manual skill\ndisable-model-invocation: true\n---\nManual.\n",
    )
    .unwrap();
}

fn load_trusted_project(
    home: &std::path::Path,
    project: &std::path::Path,
    machine_toml: &str,
    project_toml: &str,
) -> (MachineConfig, LaunchAgents) {
    let cfg_path = home.join("config.toml");
    std::fs::write(&cfg_path, machine_toml).unwrap();
    let machine = MachineConfig::parse_text(&cfg_path, machine_toml, home).unwrap();
    std::fs::create_dir_all(project.join(".rimz")).unwrap();
    std::fs::write(project.join(".rimz/config.toml"), project_toml).unwrap();
    crate::trust::grant_with_roots(project, home).unwrap();
    let launch = load_with_roots(&machine, project, home).expect("project config must load");
    (machine, launch)
}

#[test]
fn repo_markdown_profiles_resolve_inheritance_defaults_and_tiers() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read, Skill]\nmode: plan\nskills: [review]\n\
         mcps: [rimz-lsp]\nbudget: 12\nidle-compact: 150k\nsmart-compact: 200k\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/md_l.md"),
        "---\ndescription: Markdown L\nharness: claude\n---\nMD L craft.\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join("skills/other")).unwrap();
    std::fs::write(
        home.path().join("skills/other/SKILL.md"),
        "---\nname: other\ndescription: Other\n---\nOther.\n",
    )
    .unwrap();
    for (rel, content) in [
        (
            ".rimz/agents/parent.md",
            "---\ndescription: Claude parent.\nharness: claude\nsubagents: [codex]\nidle-compact: 120k\nkeep-warm: 1h\n---\n",
        ),
        (
            ".rimz/agents/r5_child.md",
            "---\ndescription: Follows codex model.\nextends: parent\nmodel: sol\n---\n",
        ),
        (
            ".rimz/agents/r7_effort.md",
            "---\ndescription: Default effort.\nharness: claude\n---\n",
        ),
        (
            ".rimz/agents/r16_x.md",
            "---\ndescription: Project X.\nharness: claude\nmode: ask\nskills: [other]\nmcps: [rimz-watch]\nsubagents: []\nbudget: '5'\nidle-compact: 180k\nsmart-compact: 150k\n---\n",
        ),
        (
            ".rimz/agents/r18_chain.md",
            "---\ndescription: Chained auto-compact default.\nextends: parent\n---\n",
        ),
        (
            ".rimz/subagents/r17_sub.md",
            "---\ndescription: Subagent inheriting direct row.\nextends: parent\n---\n",
        ),
        (
            ".rimz/teams/proj_team.md",
            "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: r7_effort\n    model: sonnet\n    owns: [Plan]\n---\nProj team.\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nsenior = ['opus', 'astra']\n",
        "",
    );

    let r5 = agents_spec::resolve_profile("~r5_child", &launch.profiles).unwrap();
    assert_eq!(
        r5.kind.as_str(),
        "codex",
        "child on claude parent with codex model runs on codex"
    );
    assert_eq!(r5.launch.model.as_deref(), Some("sol"));

    let r7 = agents_spec::resolve_profile("~r7_effort", &launch.profiles).unwrap();
    assert_eq!(
        r7.launch.effort.as_deref(),
        Some("xhigh"),
        "unset effort must get built-in default xhigh"
    );

    let r16 = agents_spec::resolve_profile("~r16_x", &launch.profiles).unwrap();
    assert_eq!(
        r16.launch.mode,
        Some(PermissionMode::Ask),
        "repo definition must beat provider base"
    );
    assert_eq!(
        r16.skills
            .as_ref()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        vec!["other"]
    );
    assert_eq!(
        r16.mcps
            .as_ref()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        vec!["rimz-watch"]
    );
    assert_eq!(r16.launch.budget.as_deref(), Some("$5.00"));
    assert_eq!(
        ConfiguredSeat {
            team: None,
            role: None,
            profile: Some("~r16_x"),
            kind: Some("claude"),
            scope: ProfileScope::Agents,
            launched_child: false,
        }
        .smart_compact_explicit(&launch.teams, &launch.profiles, &launch.subagent_profiles),
        Some(crate::config::FlipCompact::Threshold(
            crate::store::message::AutoCompact::Tokens(150_000)
        ))
    );
    assert_eq!(
        ConfiguredSeat {
            team: None,
            role: None,
            profile: Some("~r16_x"),
            kind: Some("claude"),
            scope: ProfileScope::Agents,
            launched_child: false,
        }
        .idle_compact_floor(
            &launch.teams,
            &launch.profiles,
            &launch.subagent_profiles,
            &machine.harness
        ),
        Some(180_000)
    );
    assert_eq!(
        crate::harness::subagent_policy::catalog(
            Some("~r16_x"),
            Some("claude"),
            ProfileScope::Agents,
            &launch.profiles,
            &launch.subagent_profiles,
            |key| launch.definition_failure_for(key).is_some(),
            |workflow| launch.is_repo_workflow(workflow),
        ),
        crate::harness::subagent_policy::SubagentCatalog::NoneAllowed
    );

    let r17_row = &launch.subagent_profiles.0["~r17_sub"];
    assert_eq!(r17_row.agent, "claude");
    assert_eq!(r17_row.subagents, None);
    assert_eq!(r17_row.idle_compact, None);
    assert_eq!(r17_row.keep_warm, None);

    let r18 = agents_spec::resolve_profile("~r18_chain", &launch.profiles).unwrap();
    assert_eq!(r18.auto_compact_default, Some(272_000));
    assert_eq!(
        agents_spec::resolve_spec_with_selection(
            Some("~r18_chain"),
            &launch.profiles,
            &launch.profiles,
            &crate::config::CommandsConfig::default(),
            &crate::config::TeamsConfig::default(),
            crate::config::Selection::default(),
        )
        .unwrap()
        .agent_cells()
        .next()
        .unwrap()
        .auto_compact
        .as_deref(),
        Some("272000")
    );

    let team_resolved = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "proj_team",
        Some(super::super::tiers::ModelTier::Senior),
        None,
        Some("codex"),
        |_, _| None,
    )
    .expect("--tier on project team succeeds");
    let seat = team_resolved.layout.agent_cells().next().unwrap();
    assert_eq!(seat.kind.as_str(), "codex");
    assert_eq!(seat.launch.model.as_deref(), Some("astra"));
    assert_eq!(
        seat.launch.tier.as_ref().map(|t| t.tier),
        Some(super::super::tiers::ModelTier::Senior)
    );
}

#[test]
fn project_row_failure_is_isolated_from_passing_rows_and_unrelated_teams() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    for (rel, content) in [
        (
            ".rimz/agents/good.md",
            "---\ndescription: Good profile.\nharness: claude\n---\n",
        ),
        (".rimz/agents/bad.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/teams/good_team.md",
            "---\nleader: lead\nstages: [Plan]\nroles:\n  - { role: lead, profile: good, owns: [Plan] }\n---\nGood.\n",
        ),
        (
            ".rimz/teams/bad_team.md",
            "---\nleader: lead\nstages: [Plan]\nroles:\n  - { role: lead, profile: bad, owns: [Plan] }\n---\nBad.\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("good"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("good profile launches");
    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("good_team"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("unrelated team launches");

    for spec in [Some("bad"), Some("bad_team"), Some("bad_team.lead")] {
        let err = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            spec,
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .expect_err(&format!("spec={spec:?} must refuse"));
        let text = err.to_string();
        assert!(text.contains("bad.md"), "{text}");
        assert!(text.contains("description"), "{text}");
    }
}

#[test]
fn failed_project_row_shadows_machine_namesake_and_kind_row_keeps_machine_defs_working() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/shared.md"),
        "---\ndescription: Machine shared\nharness: claude\n---\nShared craft.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/md_child.md"),
        "---\ndescription: Machine child\nharness: claude\n---\nChild craft.\n",
    )
    .unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/shared.md",
        "---\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/claude.md",
        "---\ndescription: Shadow kind\nharness: claude\n---\n",
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    let shared_err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("shared"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect_err("failed repo shared must shadow doorway launch")
    .to_string();
    assert!(
        shared_err.contains("shared.md") && shared_err.contains("description"),
        "{shared_err}"
    );
    assert!(
        launch.project_definition_errors().iter().any(|e| e
            .message
            .contains("harness base for claude cannot be declared")),
        "{:?}",
        launch.project_definition_errors()
    );
    for spec in [Some("claude"), Some("claude-yolo"), Some("md_child")] {
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            spec,
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap_or_else(|err| panic!("spec={spec:?} stays unaffected: {err}"));
    }
}

#[test]
fn project_config_loads_without_machine_load_contexts() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/promptless.md",
        "---\ndescription: Amp def.\nharness: amp\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/needs_base.md",
        "---\ndescription: Claude def.\nharness: claude\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let machine = MachineConfig::default();
    assert_eq!(
        machine.definition_contexts,
        crate::config::definitions::LoadContexts::default()
    );
    let launch = load_with_roots(&machine, project.path(), config.path()).unwrap();
    assert!(launch.profiles.0.contains_key("~promptless"));
    assert_eq!(launch.profiles.0["~needs_base"].tools, None);
}

#[test]
fn machine_definition_under_edited_project_child_never_serves_stale_memo() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/md_l.md"),
        "---\ndescription: MD L\nharness: claude\n---\nMD L craft.\n",
    )
    .unwrap();
    let cfg_path = home.path().join("config.toml");
    let machine = MachineConfig::parse_text(&cfg_path, "", home.path()).unwrap();

    write_test_file(
        project.path(),
        ".rimz/agents/px.md",
        "---\ndescription: X v1\nharness: claude\neffort: low\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let launch1 = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let r1 = agents_spec::resolve_profile("~px", &launch1.profiles).unwrap();
    assert_eq!(r1.launch.effort.as_deref(), Some("low"));

    write_test_file(
        project.path(),
        ".rimz/agents/px.md",
        "---\ndescription: X v2\nharness: claude\neffort: high\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let launch2 = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let r2 = agents_spec::resolve_profile("~px", &launch2.profiles).unwrap();
    assert_eq!(r2.launch.effort.as_deref(), Some("high"));
}

#[test]
fn mutual_agent_and_subagent_failure_reports_root_cause_for_both() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    for (rel, content) in [
        (
            ".rimz/agents/a.md",
            "---\ndescription: Broken agent\nharness: claude\nbudget: garbage\nsubagents: [s]\n---\n",
        ),
        (
            ".rimz/subagents/s.md",
            "---\ndescription: Child following a\nextends: a\n---\n",
        ),
        (
            ".rimz/agents/chain_base.md",
            "---\ndescription: Broken chain root\nharness: claude\nbudget: garbage\n---\n",
        ),
        (
            ".rimz/agents/chain_mid.md",
            "---\ndescription: Mid depending on broken root\nextends: chain_base\nsubagents: [chain_sub]\n---\n",
        ),
        (
            ".rimz/subagents/chain_sub.md",
            "---\ndescription: Sub following mid\nextends: chain_mid\n---\n",
        ),
        (
            ".rimz/agents/good_parent.md",
            "---\ndescription: Healthy parent\nharness: claude\nsubagents: [bad_child]\n---\n",
        ),
        (
            ".rimz/subagents/bad_child.md",
            "---\ndescription: Broken child\nextends: good_parent\nbudget: garbage\n---\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (_machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    let detail_a = launch.definition_failure_for("~a").expect("a must fail");
    assert!(
        detail_a.contains("garbage"),
        "a must name its own budget error, got: {detail_a}"
    );
    assert!(
        !detail_a.contains("allows subagent"),
        "a must report its own budget error rather than cycling through s, got: {detail_a}"
    );
    let detail_s = launch.definition_failure_for("~s").expect("s must fail");
    assert!(
        detail_s.contains("follows `a`")
            && detail_s.contains("caused by:")
            && detail_s.contains("garbage"),
        "s must trace back to a's budget error, got: {detail_s}"
    );

    let detail_mid = launch
        .definition_failure_for("~chain_mid")
        .expect("chain_mid must fail");
    assert!(
        detail_mid.contains("garbage"),
        "chain_mid must end at chain_base's budget error, got: {detail_mid}"
    );
    let detail_sub = launch
        .definition_failure_for("~chain_sub")
        .expect("chain_sub must fail");
    assert!(
        detail_sub.contains("garbage"),
        "chain_sub must end at chain_base's budget error, got: {detail_sub}"
    );

    let detail_bad_child = launch
        .definition_failure_for("~bad_child")
        .expect("bad_child must fail");
    assert!(
        detail_bad_child.contains("garbage"),
        "bad_child must name its budget error, got: {detail_bad_child}"
    );
    let detail_good_parent = launch
        .definition_failure_for("~good_parent")
        .expect("good_parent must fail");
    assert!(
        detail_good_parent.contains("allows subagent 'bad_child'")
            && detail_good_parent.contains("caused by:")
            && detail_good_parent.contains("garbage"),
        "good_parent must trace to bad_child's budget error, got: {detail_good_parent}"
    );
}

#[test]
fn failed_project_row_and_team_never_fall_through_to_other_readings() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/antigravity.md"),
        "---\ndescription: Antigravity base.\n---\nAntigravity house.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/foo.md"),
        "---\ndescription: Machine foo.\nharness: claude\n---\nMachine foo.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/shared.md"),
        "---\ndescription: Machine shared.\nharness: claude\n---\nMachine shared.\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    std::fs::write(
        home.path().join("teams/mteam.md"),
        "---\nleader: lead\nstages: [Build]\nlayout: \"lead,shared\"\nroles:\n  - role: lead\n    profile: foo\n    owns: [Build]\n---\nBuild.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("teams/sh.md"),
        "---\nleader: lead\nstages: [Build]\nlayout: \"lead,ghost\"\nroles:\n  - role: lead\n    profile: foo\n    owns: [Build]\n---\nBuild.\n",
    )
    .unwrap();

    for (rel, content) in [
        (
            ".rimz/agents/ok.md",
            "---\ndescription: Healthy\nharness: claude\n---\n",
        ),
        (".rimz/agents/claude-yolo.md", "---\nharness: claude\n---\n"),
        (".rimz/agents/claude-fast.md", "---\nharness: claude\n---\n"),
        (".rimz/agents/git.md", "---\nharness: claude\n---\n"),
        (".rimz/agents/peer.md", "---\nharness: claude\n---\n"),
        (".rimz/agents/agy.md", "---\nharness: antigravity\n---\n"),
        (".rimz/agents/work.md", "---\nharness: claude\n---\n"),
        (".rimz/agents/shared.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/teams/foo.md",
            "---\nleader: lead\nlayout: lead\nstages: [Build]\nroles:\n  - { role: lead, profile: work, owns: [Build] }\n---\nFoo.\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    for (spec, expected) in [
        ("claude-yolo", "description"),
        ("claude-fast", "description"),
        ("git", "description"),
        ("git,ok", "description"),
        ("git:lead", "description"),
        ("peer", "reserved for an inline profile/command cell"),
        ("foo", "description"),
        ("foo.lead", "description"),
        ("sh", "layout token `ghost`"),
        ("sh.lead", "layout token `ghost`"),
    ] {
        let err = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .expect_err(&format!("{spec} must refuse instead of falling through"));
        let msg = err.to_string();
        assert!(
            msg.contains(expected),
            "{spec} must report `{expected}`, got: {msg}"
        );
    }
    assert!(
        launch.project_definition_errors().iter().any(|e| e
            .message
            .contains("harness base for antigravity cannot be declared")),
        "{:?}",
        launch.project_definition_errors()
    );
    for spec in ["agy", "agy-fast", "agy-yolo", "mteam"] {
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap_or_else(|err| panic!("{spec} stays unaffected: {err}"));
    }

    let mut commands = machine.agents.commands.clone();
    commands.0.insert("git".to_owned(), "git status".to_owned());
    let resolved = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("git"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("[agents.commands] git must still win over failed repo git.md");
    assert!(
        resolved.layout.agent_cells().next().is_none(),
        "git command cell should not resolve as an agent"
    );
    commands.0.insert("sh".to_owned(), "sh -c true".to_owned());
    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("sh"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("[agents.commands] sh must still win over the failed machine team sh");
}

#[test]
fn failed_project_row_in_team_layout_variant_fails_only_that_team() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    for (rel, content) in [
        (
            ".rimz/agents/ok.md",
            "---\ndescription: Healthy\nharness: claude\n---\n",
        ),
        (".rimz/agents/work.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/teams/tc.md",
            "---\nleader: lead\nlayout: 'lead,work-fast'\nstages: [Plan]\nroles:\n  - { role: lead, profile: ok, owns: [Plan] }\n---\nTc.\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("ok"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("healthy definition ok must still launch");

    for spec in ["tc", "tc.lead"] {
        let err = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .expect_err(&format!("{spec} must fail with work's detail"));
        let msg = err.to_string();
        assert!(
            msg.contains("description"),
            "{spec} must surface work's failure detail, got: {msg}"
        );
    }
}

#[test]
fn tier_refuses_failed_project_row_team_and_markdown_ahead_of_eligibility() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/bad_md.md"),
        "---\nharness: claude\n---\nMissing description.\n",
    )
    .unwrap();
    for (rel, content) in [
        (
            ".rimz/agents/ok.md",
            "---\ndescription: Healthy\nharness: claude\n---\n",
        ),
        (".rimz/agents/bad.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/teams/broken_team.md",
            "---\nleader: lead\nlayout: lead\nstages: [Plan]\nroles:\n  - { role: lead, profile: bad, owns: [Plan] }\n---\nBroken.\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, base_launch) = load_trusted_project(home.path(), project.path(), "", "");

    for target in [
        "bad",
        "bad-fast",
        "broken_team",
        "broken_team.lead",
        "bad_md",
    ] {
        let err = launch_under(
            &base_launch,
            &machine.tiers,
            ProfileScope::Agents,
            target,
            Some(super::super::tiers::ModelTier::Senior),
            None,
            None,
            |_, _| None,
        )
        .map(|_| ())
        .expect_err(&format!("--tier on {target} must refuse"));
        let msg = err.to_string();
        assert!(
            msg.contains("description") && !msg.contains("Markdown definitions"),
            "--tier on {target} must report failure detail ahead of eligibility, got: {msg}"
        );
    }
}

#[test]
fn failed_repo_subagent_never_falls_back_while_refused_repo_kind_base_claims_nothing() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/worker.md"),
        "---\ndescription: Machine worker.\nharness: claude\nkeep-warm: 1h\n---\nMachine worker.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/ov.md"),
        "---\ndescription: Machine override.\nharness: claude\nkeep-warm: 2h\n---\nMachine ov.\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    std::fs::write(
        home.path().join("subagents/ok_sub.md"),
        "---\ndescription: Healthy subagent.\nharness: claude\n---\nOk sub.\n",
    )
    .unwrap();

    for (rel, content) in [
        (
            ".rimz/agents/codex.md",
            "---\ndescription: Illegal kind-named agent\nharness: codex\n---\n",
        ),
        (".rimz/subagents/worker.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/subagents/claude.md",
            "---\ndescription: Illegal kind-named subagent\nharness: claude\n---\n",
        ),
        (".rimz/subagents/ov.md", "---\nharness: claude\n---\n"),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    let mut sub_worker =
        crate::testkit::agent_state("claude", "sub-worker", jiff::Timestamp::UNIX_EPOCH);
    sub_worker.profile = Some("~worker".into());
    sub_worker.profile_scope = Some(ProfileScope::Subagents);
    sub_worker.worktree_path = Some(project.path().display().to_string());
    sub_worker.record = Some(Box::default());

    let mut kind_named =
        crate::testkit::agent_state("codex", "kind-named", jiff::Timestamp::UNIX_EPOCH);
    kind_named.profile = Some("codex".into());
    kind_named.worktree_path = Some(project.path().display().to_string());
    kind_named.record = Some(Box::default());

    let mut failed_ov =
        crate::testkit::agent_state("claude", "failed-ov", jiff::Timestamp::UNIX_EPOCH);
    failed_ov.profile = Some("ok_sub".into());
    failed_ov.profile_scope = Some(ProfileScope::Subagents);
    failed_ov.worktree_path = Some(project.path().display().to_string());
    failed_ov.record = Some(Box::new(crate::agents::LaunchRecord {
        agent: Some("ov".into()),
        ..Default::default()
    }));

    let workspace = crate::WorkspaceResolver::resolve_under(
        project.path(),
        None,
        &home.path().join("rimz-state"),
    )
    .unwrap();
    let state = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let options = crate::harness::resume::SingleResumeOptions::default();
    for (label, agent, expect_degrade) in [
        ("sub_worker", &sub_worker, true),
        ("kind_named", &kind_named, false),
        ("failed_ov", &failed_ov, false),
    ] {
        let (plan, _) = crate::harness::resume::plan_recorded_resume(
            agent,
            crate::harness::resume::ResumeContext {
                in_place: false,
                project_root: Some(project.path()),
                workspace_id: &state.workspace_id,
                rimz_bin: std::path::Path::new("rimz"),
                runtime: &runtime,
                profiles: &launch.profiles,
                subagent_profiles: &launch.subagent_profiles,
                selection: &crate::config::Selection::default(),
                max: 10,
                accounts: &machine.accounts,
            },
            &options,
            |_| true,
            |_| true,
        );
        assert_eq!(
            plan.tabs.len(),
            1,
            "{label}: expected 1 planned tab, got {}",
            plan.tabs.len()
        );
        if expect_degrade {
            assert!(
                plan.warnings.iter().any(|w| w.contains("resuming bare")),
                "{label}: failed repo subagent must degrade with reason instead of silently falling back, got warnings: {:?}",
                plan.warnings
            );
        } else {
            assert!(
                plan.warnings.is_empty(),
                "{label}: expected clean resume, got warnings: {:?}",
                plan.warnings
            );
        }
    }

    for (label, kind, profile, record_agent, expected) in [
        (
            "child_worker",
            "claude",
            Some("~worker"),
            None,
            Some("description"),
        ),
        ("child_claude", "claude", Some("claude"), None, None),
        (
            "child_failed_ov",
            "claude",
            Some("ok_sub"),
            Some("ov"),
            None,
        ),
    ] {
        let record = crate::agents::LaunchRecord {
            agent: record_agent.map(str::to_owned),
            ..Default::default()
        };
        let result = launch.block_failed_launch(
            &crate::ids::AgentKind::new_unchecked(kind),
            profile,
            Some(&record),
            ProfileScope::Subagents,
        );
        match expected {
            Some(expected) => {
                let err = result.expect_err(&format!("{label} must refuse on child resume"));
                assert!(
                    err.to_string().contains(expected),
                    "{label} must report `{expected}`, got: {err}"
                );
            }
            None => assert!(result.is_ok(), "{label} must pass: {result:?}"),
        }
    }

    let kw_worker = resolve_seat_setting(
        Some("~worker"),
        Some("claude"),
        ProfileScope::Subagents,
        &launch.profiles,
        &launch.subagent_profiles,
        |p| p.keep_warm.clone(),
    );
    assert!(
        kw_worker.is_none(),
        "failed repo subagent ~worker must not read machine worker keep-warm: {kw_worker:?}"
    );
}

#[test]
fn subagent_launch_with_harness_ignores_refused_repo_kind_named_subagent() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    std::fs::write(
        home.path().join("subagents/ok_sub.md"),
        "---\ndescription: Healthy subagent.\nharness: claude\n---\nOk sub.\n",
    )
    .unwrap();
    write_test_file(
        project.path(),
        ".rimz/subagents/claude.md",
        "---\ndescription: Illegal kind-named subagent\nharness: claude\n---\n",
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    assert!(
        launch
            .project_definition_errors()
            .iter()
            .any(|e| e.message.contains("takes the name of an agent runtime")),
        "{:?}",
        launch.project_definition_errors()
    );
    let claude = crate::agents::resolve_harness("claude").unwrap();
    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Subagents,
        &machine.agents.commands,
        Some("ok_sub"),
        &crate::config::Selection::default()
            .harness(Some(claude))
            .model(Some("sonnet")),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect(
        "repo .rimz/subagents/claude.md claims nothing, so home ok_sub --harness claude succeeds",
    );
}

#[test]
fn project_subagent_validation_isolates_machine_definitions_and_legacy_replay() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    std::fs::write(
        home.path().join("subagents/mkid.md"),
        "---\ndescription: Machine subagent.\nharness: claude\n---\nMachine kid.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/l.md"),
        "---\ndescription: Machine leaf.\nharness: claude\n---\nMachine leaf.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/l_bad.md"),
        "---\ndescription: Machine leaf naming project subagent directly.\nharness: claude\nsubagents: [kid]\n---\nBad leaf.\n",
    )
    .unwrap();

    write_test_file(
        project.path(),
        ".rimz/subagents/kid.md",
        "---\ndescription: Project subagent\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/x.md",
        "---\ndescription: Project profile\nharness: claude\nsubagents: [kid]\n---\n",
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    let resolved = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("x"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("project profile x listing project subagent kid must succeed");
    let cell = resolved.layout.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "claude");

    let record = crate::agents::LaunchRecord {
        agent: Some("x".to_owned()),
        ..Default::default()
    };
    let replay = crate::harness::resume::resolve_posture(
        crate::harness::resume::PostureRequest {
            record: Some(&record),
            profile: Some("l"),
            kind: &crate::ids::AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &launch.profiles,
        None,
    );
    assert!(
        replay.degraded.is_none(),
        "replay of l under legacy record.agent x must not degrade: {:?}",
        replay.degraded
    );
    assert_eq!(replay.launch.discarded_legacy_agent.as_deref(), Some("x"));

    assert!(
        launch.definition_failure_for("l_bad").is_some(),
        "machine definition writing project-only subagent itself must still fail"
    );

    let resolved_codex = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("l"),
        &crate::config::Selection::default()
            .harness(Some(crate::agents::resolve_harness("codex").unwrap()))
            .model(Some("gpt-5.4")),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("machine l under --harness codex --model gpt-5.4 must succeed");
    assert_eq!(
        resolved_codex
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .kind
            .as_str(),
        "codex"
    );
}

#[test]
fn advisory_project_subagent_shadow_and_kind_named_cause_chain() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    std::fs::write(home.path().join("subagents/dup.md"), "invalid frontmatter").unwrap();

    for (rel, content) in [
        (".rimz/subagents/dup.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/agents/caller_dup.md",
            "---\ndescription: Calls dup\nharness: claude\nsubagents: [dup]\n---\n",
        ),
        (
            ".rimz/subagents/codex.md",
            "---\ndescription: Kind-named subagent\nharness: codex\n---\n",
        ),
        (
            ".rimz/agents/caller_k.md",
            "---\ndescription: Calls codex subagent\nharness: claude\nsubagents: [codex]\n---\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (_machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    let detail_dup = launch
        .definition_failure_for("~caller_dup")
        .expect("caller_dup must fail");
    assert!(
        detail_dup.contains("description") && !detail_dup.contains("frontmatter"),
        "caller_dup must trace to repo dup's error, not machine dup's problem: {detail_dup}"
    );
    assert!(launch.profiles.0.contains_key("~caller_k"));
    assert!(
        launch.project_definition_errors().iter().any(|e| {
            e.path.ends_with("codex.md") && e.message.contains("takes the name of an agent runtime")
        }),
        "{:?}",
        launch.project_definition_errors()
    );
}

#[test]
fn machine_definition_allowing_a_failed_project_subagent_stays_on_home_while_repo_referrers_fail() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    for (file, fields) in [
        ("subagents/shd.md", "harness: claude"),
        ("subagents/good.md", "harness: claude"),
        ("subagents/ok.md", "harness: claude"),
        ("agents/m1.md", "harness: claude\nsubagents: [shd]"),
        ("agents/m2.md", "harness: claude\nsubagents: [+shd]"),
        ("agents/both.md", "harness: claude\nsubagents: [good, shd]"),
        ("agents/plain.md", "harness: claude"),
        ("agents/codex.md", "tools: [Read, Skill]\nsubagents: [shd]"),
        ("agents/on_codex.md", "harness: codex"),
    ] {
        std::fs::write(
            home.path().join(file),
            format!("---\ndescription: {file}\n{fields}\n---\nBody.\n"),
        )
        .unwrap();
    }
    std::fs::write(
        home.path().join("teams/crew.md"),
        "---\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: plain\n    \
         owns: [Build]\n    subagents: [shd]\n---\nBuild.\n",
    )
    .unwrap();
    for (rel, content) in [
        (
            ".rimz/subagents/kid.md",
            "---\ndescription: K\nharness: claude\n---\n",
        ),
        (".rimz/subagents/shd.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/agents/x.md",
            "---\ndescription: X\nharness: claude\nsubagents: [kid]\n---\n",
        ),
        (
            ".rimz/agents/r_shd.md",
            "---\ndescription: Repo allows shd\nharness: claude\nsubagents: [shd]\n---\n",
        ),
        (
            ".rimz/teams/r_crew.md",
            "---\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: x\n    owns: [Build]\n    subagents: [shd]\n---\nRepo build.\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    let commands = &machine.agents.commands;
    let resolve = |scope: ProfileScope, spec: &str| {
        crate::harness::plan::resolve_launch(
            &launch,
            scope,
            commands,
            Some(spec),
            &crate::config::Selection::new(&machine.tiers),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .map(drop)
        .map_err(|err| err.to_string())
    };
    for spec in ["m1", "m2", "both", "codex", "on_codex", "crew", "peer", "x"] {
        assert_eq!(resolve(ProfileScope::Agents, spec), Ok(()), "{spec}");
    }
    let shd_path = project
        .path()
        .join(".rimz/subagents/shd.md")
        .display()
        .to_string();
    for (scope, spec) in [
        (ProfileScope::Agents, "r_shd"),
        (ProfileScope::Agents, "r_crew"),
        (ProfileScope::Subagents, "shd"),
    ] {
        let err = resolve(scope, spec).expect_err(&format!("{spec} must refuse"));
        assert!(err.contains(&shd_path), "{spec}: {err}");
    }
}

fn load_definitions_in_project(
    home: &std::path::Path,
    project: &std::path::Path,
    files: &[(&str, &str)],
    tiers: &str,
    project_toml: &str,
) -> (MachineConfig, LaunchAgents) {
    seed_definition_home(home);
    for (file, fields) in files {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            format!("---\ndescription: {file}\n{fields}\n---\nBody.\n"),
        )
        .unwrap();
    }
    let machine_toml =
        format!("[tiers]\nintern = [{tiers}]\njunior = []\nsenior = []\nprincipal = []\n");
    load_trusted_project(home, project, &machine_toml, project_toml)
}

fn launch_first_line(
    machine: &MachineConfig,
    launch: &LaunchAgents,
    scope: ProfileScope,
    spec: &str,
    tier: Option<super::super::tiers::ModelTier>,
) -> std::result::Result<(), String> {
    let selection = crate::config::Selection::new(&machine.tiers).tier(tier);
    crate::harness::plan::resolve_launch(
        launch,
        scope,
        &machine.agents.commands,
        Some(spec),
        &selection,
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .map(drop)
    .map_err(|err| {
        err.to_string()
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    })
}

#[test]
fn doorway_launches_enforce_cross_namespace_repo_claims_and_scope_failures() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    for (rel, content) in [
        (".rimz/subagents/shd.md", "---\nharness: claude\n---\n"),
        (".rimz/subagents/twin.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/subagents/bothns.md",
            "---\ndescription: Both\nharness: claude\n---\n",
        ),
        (".rimz/subagents/only_sub.md", "---\nharness: claude\n---\n"),
        (".rimz/subagents/dup.md", "---\nharness: claude\n---\n"),
        (".rimz/subagents/fa.md", "---\nharness: claude\n---\n"),
        (".rimz/subagents/fb-fast.md", "---\nharness: claude\n---\n"),
        (
            ".rimz/subagents/claude-yolo.md",
            "---\nharness: claude\n---\n",
        ),
        (
            ".rimz/agents/sx.md",
            "---\ndescription: Agent sx\nharness: claude\n---\n",
        ),
        (
            ".rimz/agents/ax.md",
            "---\ndescription: Agent ax\nharness: claude\n---\n",
        ),
        (
            ".rimz/subagents/sy.md",
            "---\ndescription: Subagent sy\nharness: claude\n---\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (machine, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("subagents/shd.md", "harness: claude"),
            ("agents/bothns.md", "extends: nosuch"),
            ("agents/twin.md", "extends: nosuch"),
            ("agents/only_agent.md", "extends: nosuch"),
            ("subagents/dup.md", "extends: nosuch"),
            ("agents/fa-fast.md", "harness: claude"),
            ("agents/fb.md", "harness: claude"),
            ("subagents/sx.md", "extends: nosuch"),
            ("agents/ax.md", "extends: nosuch"),
            ("subagents/sy.md", "extends: nosuch"),
        ],
        "\"opus\"",
        "",
    );
    let intern = Some(super::super::tiers::ModelTier::Intern);
    let agents_file = |name: &str| {
        home.path()
            .join(format!("agents/{name}.md"))
            .display()
            .to_string()
    };
    let only_agent = format!(
        "{}: follows unknown profile 'nosuch'",
        agents_file("only_agent")
    );
    let sub_file = |name: &str| {
        Err(format!(
            "{}: has no non-empty `description:`",
            project
                .path()
                .join(format!(".rimz/subagents/{name}.md"))
                .display()
        ))
    };
    let into_subagents = "profile `ax` is defined in `agents/`, but `rimz subagents` \
         resolves `subagents/`; move or copy the definition to `subagents/`";
    let into_agents = |name: &str| {
        format!(
            "profile `{name}` is defined in `subagents/`, but `rimz agents` \
             resolves `agents/`; launch it with `rimz agents {name} --subagent-profile`, \
             or move or copy the definition to `agents/`"
        )
    };
    let cases = [
        (ProfileScope::Subagents, "bothns", Ok(())),
        (ProfileScope::Agents, "twin", sub_file("twin")),
        (ProfileScope::Agents, "bothns", Err(into_agents("bothns"))),
        (ProfileScope::Agents, "only_sub", sub_file("only_sub")),
        (ProfileScope::Agents, "fb,only_sub", sub_file("only_sub")),
        (ProfileScope::Subagents, "only_agent", Err(only_agent)),
        (ProfileScope::Agents, "dup", sub_file("dup")),
        (ProfileScope::Agents, "fa-fast", sub_file("fa")),
        (ProfileScope::Agents, "fb-fast", sub_file("fb-fast")),
        (ProfileScope::Agents, "claude-yolo", sub_file("claude-yolo")),
        (ProfileScope::Agents, "sx", Ok(())),
        (
            ProfileScope::Subagents,
            "ax",
            Err(into_subagents.to_owned()),
        ),
        (ProfileScope::Agents, "sy", Err(into_agents("sy"))),
    ];
    let (mut outcomes, mut expected) = (Vec::new(), Vec::new());
    for tier in [None, intern] {
        for (scope, spec, outcome) in &cases {
            let first_line = launch_first_line(&machine, &launch, *scope, spec, tier);
            outcomes.push((*spec, tier.is_some(), first_line));
            expected.push((*spec, tier.is_some(), outcome.clone()));
        }
    }
    let ax_hint = crate::harness::plan::check_subagent_profile_spec(
        &launch,
        &machine.agents.commands,
        Some("ax"),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .map_err(|err| {
        err.to_string()
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    });
    outcomes.push(("check ax", false, ax_hint));
    expected.push((
        "check ax",
        false,
        Err(
            "--subagent-profile takes one profile name defined in subagents/, and \
             `ax` is defined only in agents/; drop --subagent-profile to launch it"
                .to_owned(),
        ),
    ));
    assert_eq!(outcomes, expected);
    assert_eq!(
        crate::harness::plan::check_subagent_profile_spec(
            &launch,
            &machine.agents.commands,
            Some("sx"),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .map_err(|err| err
            .to_string()
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()),
        Err(
            "--subagent-profile takes one profile name defined in subagents/, and \
             `sx` is defined only in agents/; drop --subagent-profile to launch it"
                .to_owned()
        ),
    );
}

#[test]
fn a_subagents_alias_entry_ignores_refused_repo_kind_named_subagent() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        project.path(),
        ".rimz/subagents/antigravity.md",
        "---\ndescription: Agy\nharness: claude\n---\n",
    );
    let (machine, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("agents/agy_plain.md", "harness: claude\nsubagents: [agy]"),
            ("agents/agy_plus.md", "harness: claude\nsubagents: [+agy]"),
            (
                "agents/kind_plain.md",
                "harness: claude\nsubagents: [antigravity]",
            ),
            (
                "agents/kind_plus.md",
                "harness: claude\nsubagents: [+antigravity]",
            ),
        ],
        "\"opus\"",
        "",
    );
    assert!(
        launch.project_definition_errors().iter().any(|e| {
            e.path.ends_with("antigravity.md")
                && e.message.contains("takes the name of an agent runtime")
        }),
        "{:?}",
        launch.project_definition_errors()
    );
    for spec in ["agy_plain", "agy_plus", "kind_plain", "kind_plus"] {
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::new(&machine.tiers),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap_or_else(|err| panic!("{spec} stays unaffected: {err}"));
    }
}

#[test]
fn a_failed_tier_walk_lists_only_the_kinds_it_tried() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let (machine, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("agents/codex.md", ""),
            ("agents/plain.md", "harness: claude"),
            ("subagents/broken.md", "extends: nosuch"),
            ("agents/opencode.md", "[broken"),
            (
                "agents/tiered.md",
                "harness: codex\ntier: intern\ntools: []\nsubagents: [broken]",
            ),
        ],
        "\"gpt-5.4\"",
        "",
    );
    let intern = Some(super::super::tiers::ModelTier::Intern);
    let walk = |spec: &str, family: Option<&str>| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            intern,
            None,
            family,
            |_, _| None,
        )
        .map(drop)
        .map_err(|err| err.to_string())
    };
    let tried = walk("plain", None).unwrap_err();
    assert!(
        tried.starts_with(
            "no eligible model at tier intern or above; codex: lists neither `capabilities` nor `tools`, which codex needs"
        ) && !tried.contains("; opencode: ")
            && !tried.contains("; pi: "),
        "{tried}"
    );
    let base = home.path().join("agents/opencode.md");
    let failed_base = format!("whose harness base {} failed to load", base.display());
    let engine = walk("plain", Some("opencode")).unwrap_err();
    assert!(
        engine.contains(&format!("; opencode: runs on opencode, {failed_base}")),
        "{engine}"
    );
    assert!(
        launch.profiles.0["claude"].definition.is_none(),
        "claude base row carries renders without a definition"
    );
    let renders = walk("claude", Some("opencode")).unwrap_err();
    assert!(
        renders.contains(&format!("; opencode: {failed_base}")) && !renders.contains("codex: "),
        "claude base walk reads renders exclusions: {renders}"
    );
    let tiered =
        launch_first_line(&machine, &launch, ProfileScope::Agents, "tiered", None).unwrap_err();
    assert!(
        tiered.starts_with(&format!(
            "{}: no eligible model at tier intern or above; codex: ",
            home.path().join("agents/tiered.md").display()
        )) && !tiered.contains("; opencode: ")
            && !tiered.contains("; pi: "),
        "tiered definition load walk lists only tried kinds: {tiered}"
    );
}

#[test]
fn repo_markdown_accepts_model_inherit_only_in_subagents_with_optional_agent() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    let write_md = |rel: &str, text: &str| {
        let path = project.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write_md(
        ".rimz/agents/model_only.md",
        "---\ndescription: Direct model-routed.\nmodel: sonnet\n---\n",
    );
    write_md(
        ".rimz/agents/undecided.md",
        "---\ndescription: Direct undecided.\n---\n",
    );
    write_md(
        ".rimz/agents/bad_inherit.md",
        "---\ndescription: Direct inherit.\nharness: claude\nmodel: inherit\n---\n",
    );
    write_md(
        ".rimz/subagents/general.md",
        "---\ndescription: Follows parent.\nmodel: inherit\neffort: high\n---\n",
    );
    write_md(
        ".rimz/subagents/pinned.md",
        "---\ndescription: Pinned claude.\nharness: claude\nmodel: inherit\n---\n",
    );
    write_md(
        ".rimz/subagents/no_edge.md",
        "---\ndescription: Subagent model-routed.\nmodel: sonnet\n---\n",
    );
    write_md(
        ".rimz/subagents/sub_undecided.md",
        "---\ndescription: Subagent undecided.\n---\n",
    );
    write_md(
        ".rimz/teams/work.md",
        "---\nleader: worker\nstages: [Build]\nroles:\n  - role: worker\n    profile: model_only\n    model: inherit\n    owns: [Build]\n---\nBuild.\n",
    );
    seed_definition_home(config.path());
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let loaded = load(&AgentsConfig::default(), project.path(), config.path()).unwrap();
    assert_eq!(loaded.profiles.0["~model_only"].agent, "claude");
    assert_eq!(
        loaded.profiles.0["~model_only"].model.as_deref(),
        Some("sonnet")
    );
    assert!(!loaded.profiles.0.contains_key("~undecided"));
    let direct_err = loaded
        .definition_failure_for("~undecided")
        .expect("undecided direct file must fail alone");
    assert!(
        direct_err.contains("undecided.md") && direct_err.contains("`harness`"),
        "{direct_err}"
    );
    let direct_inherit = loaded
        .definition_failure_for("~bad_inherit")
        .expect("direct model: inherit must fail");
    assert!(direct_inherit.contains("subagent"), "{direct_inherit}");
    let team_inherit = loaded
        .definition_failure_for("work")
        .expect("team role model: inherit must fail");
    assert!(team_inherit.contains("subagent"), "{team_inherit}");

    let general = &loaded.subagent_profiles.0["~general"];
    assert!(general.inherit_model);
    assert!(general.model.is_none());
    assert!(general.agent.is_empty());
    let pinned = &loaded.subagent_profiles.0["~pinned"];
    assert!(pinned.inherit_model);
    assert!(pinned.model.is_none());
    assert_eq!(pinned.agent, "claude");
    assert_eq!(loaded.subagent_profiles.0["~no_edge"].agent, "claude");
    assert!(!loaded.subagent_profiles.0.contains_key("~sub_undecided"));
    let sub_err = loaded
        .subagent_profiles
        .failed("~sub_undecided")
        .expect("undecided subagent file must fail alone");
    assert!(
        sub_err.contains("sub_undecided.md") && sub_err.contains("`harness`"),
        "{sub_err}"
    );

    let bad_budget_profile = Profile {
        inherit_model: true,
        budget: Some("not-a-budget".to_owned()),
        ..Default::default()
    };
    let bad_budget = crate::harness::spec::validate_profile_chains(&ProfilesConfig::from(
        std::collections::BTreeMap::from([("general".to_owned(), bad_budget_profile)]),
    ));
    assert!(
        bad_budget.is_err(),
        "kindless profile row must still validate budget"
    );
    let bad_compact_profile = Profile {
        inherit_model: true,
        auto_compact: Some("10k".to_owned()),
        ..Default::default()
    };
    let bad_compact = crate::harness::spec::validate_profile_chains(&ProfilesConfig::from(
        std::collections::BTreeMap::from([("general".to_owned(), bad_compact_profile)]),
    ));
    assert!(
        bad_compact.is_err(),
        "kindless profile row must still validate auto-compact"
    );
}

#[test]
fn block_failed_launch_refuses_failed_kind_base_for_kindless_inheriting_subagent() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    std::fs::write(
        home.path().join("agents/claude.md"),
        "---\ndescription: Broken base.\nunknown_key: true\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        home.path().join("subagents/general.md"),
        "---\ndescription: General.\nmodel: inherit\ncapabilities: [read]\n---\nWork.",
    )
    .unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = MachineConfig::parse_text(&cfg_path, "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(launch.subagent_profiles.0.contains_key("general"));
    assert!(launch.definition_failure_for("claude").is_some());
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let codex = crate::ids::AgentKind::new_unchecked("codex");
    launch
        .block_failed_launch(&codex, Some("general"), None, ProfileScope::Subagents)
        .expect("healthy codex kind must still allow kindless inheriting subagent");

    let direct = launch
        .block_failed_launch(&claude, Some("general"), None, ProfileScope::Subagents)
        .expect_err("failed claude base must refuse kindless inheriting subagent on claude")
        .to_string();
    assert!(direct.contains("claude.md"), "{direct}");

    let record = crate::agents::LaunchRecord {
        agent: Some("general".to_owned()),
        ..Default::default()
    };
    let via_override = launch
        .block_failed_launch(
            &claude,
            Some("codex"),
            Some(&record),
            ProfileScope::Subagents,
        )
        .expect_err(
            "failed claude base must refuse recorded launch with legacy record.agent on claude",
        )
        .to_string();
    assert!(via_override.contains("claude.md"), "{via_override}");
}

#[test]
fn embedded_name_helpers_split_display_and_qualify() {
    assert_eq!(
        crate::config::split_embedded_profile("land~triager"),
        Some(("land", "triager"))
    );
    assert_eq!(
        crate::config::split_embedded_profile("land~triager-fast"),
        Some(("land", "triager-fast"))
    );
    for invalid in [
        "triager",
        "~triager",
        "land~",
        "a~b~c",
        "bad.wf~triager",
        "land~bad.name",
    ] {
        assert_eq!(
            crate::config::split_embedded_profile(invalid),
            None,
            "{invalid}"
        );
    }
    assert_eq!(
        crate::config::display_profile_name("land~triager"),
        "triager"
    );
    assert_eq!(crate::config::display_profile_name("triager"), "triager");
    assert_eq!(
        crate::config::display_profile_name("crew.reviewer"),
        "crew.reviewer"
    );

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("workflows/land")).unwrap();
    std::fs::write(home.path().join("workflows/land/workflow.js"), "").unwrap();
    let (_, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("agents/shared.md", "harness: claude"),
            ("workflows/land/agents/triager.md", "harness: claude"),
            ("workflows/land/agents/broken.md", "extends: nosuch"),
            ("workflows/land/subagents/helper.md", "harness: claude"),
        ],
        "\"opus\"",
        "",
    );
    let mut commands = crate::config::CommandsConfig::default();
    commands
        .0
        .insert("triager:cmd".to_owned(), "echo hi".to_owned());
    let mut launch = launch;
    let pack_row = launch.profiles.0["shared"].clone();
    launch
        .profiles
        .0
        .insert("triager:pack".to_owned(), pack_row);
    let q = |word: &str| {
        crate::config::qualify_profile_spec(
            crate::config::ProfileReferrer::MachineWorkflow("land"),
            ProfileScope::Agents,
            word,
            &launch,
            &commands,
        )
        .into_owned()
    };
    assert_eq!(q("triager"), "land~triager");
    assert_eq!(q("broken"), "land~broken");
    assert_eq!(q("helper"), "land~helper");
    assert_eq!(q("triager-fast"), "land~triager-fast");
    assert_eq!(q("broken-fast"), "land~broken-fast");
    assert_eq!(q("shared"), "shared");
    assert_eq!(q("shared-fast"), "shared-fast");
    assert_eq!(q("land~triager"), "land~triager");
    assert_eq!(q("land~triager-fast"), "land~triager-fast");
    assert_eq!(q("other~triager"), "other~triager");
    assert_eq!(q("triager:critic"), "land~triager:critic");
    assert_eq!(q("triager-fast:critic"), "land~triager-fast:critic");
    assert_eq!(q("broken:critic"), "land~broken:critic");
    assert_eq!(q("shared:critic"), "shared:critic");
    assert_eq!(q("pack:name"), "pack:name");
    assert_eq!(q("triager:cmd"), "triager:cmd");
    assert_eq!(q("triager:pack"), "triager:pack");
    assert_eq!(q("triager:pack-fast"), "triager:pack-fast");
}

#[test]
fn repo_key_helpers_and_referrer_resolution() {
    use crate::config::{
        ProfileKey, ProfileReferrer, display_profile_name, qualify_profile_spec, repo_profile_key,
        resolve_profile_name, split_profile_key, split_repo_profile,
    };

    assert_eq!(repo_profile_key("reviewer"), "~reviewer");
    assert_eq!(repo_profile_key("crew.reviewer"), "~crew.reviewer");
    assert_eq!(split_repo_profile("~reviewer"), Some("reviewer"));
    assert_eq!(split_repo_profile("~crew.reviewer"), Some("crew.reviewer"));
    for invalid in [
        "",
        "~",
        "~~foo",
        "reviewer",
        "land~reviewer",
        "~a.b.c",
        "~bad/name",
        "~.role",
        "~team.",
    ] {
        assert_eq!(split_repo_profile(invalid), None, "{invalid}");
    }
    assert_eq!(split_profile_key("~reviewer"), ProfileKey::Repo("reviewer"));
    assert_eq!(
        split_profile_key("~crew.reviewer"),
        ProfileKey::Repo("crew.reviewer")
    );
    assert_eq!(
        split_profile_key("ship~triager"),
        ProfileKey::Workflow {
            workflow: "ship",
            name: "triager",
        }
    );
    assert_eq!(split_profile_key("planner"), ProfileKey::Machine("planner"));
    assert_eq!(display_profile_name("~reviewer"), "reviewer");
    assert_eq!(display_profile_name("~crew.reviewer"), "crew.reviewer");
    assert_eq!(display_profile_name("ship~triager"), "triager");
    assert_eq!(display_profile_name("planner"), "planner");
    assert_eq!(crate::config::public_profile_name("~reviewer"), "reviewer");
    assert_eq!(
        crate::config::public_profile_name("~crew.reviewer"),
        "crew.reviewer"
    );
    assert_eq!(
        crate::config::public_profile_name("ship~triager"),
        "ship~triager"
    );
    assert_eq!(crate::config::public_profile_name("planner"), "planner");

    let mut table = crate::config::ProfilesConfig::default();
    let sample = crate::config::Profile::default();
    table.0.insert("planner".to_owned(), sample.clone());
    table.0.insert("~reviewer".to_owned(), sample.clone());
    table.0.insert("~crew.reviewer".to_owned(), sample.clone());
    table.0.insert("ship~triager".to_owned(), sample);
    let nameable: Vec<&str> = table.nameable().map(|(k, _)| k.as_str()).collect();
    assert_eq!(nameable, ["planner"]);

    let claims = |keys: &[&'static str]| {
        let set: std::collections::BTreeSet<&'static str> = keys.iter().copied().collect();
        move |candidate: &str| set.contains(candidate)
    };
    assert_eq!(
        resolve_profile_name(ProfileReferrer::Repo, "x", false, claims(&["~x", "x"])),
        "~x"
    );
    assert_eq!(
        resolve_profile_name(ProfileReferrer::Repo, "x", true, claims(&["~x", "x"])),
        "x"
    );
    assert_eq!(
        resolve_profile_name(ProfileReferrer::Repo, "x", false, claims(&["x"])),
        "x"
    );
    assert_eq!(
        resolve_profile_name(
            ProfileReferrer::RepoWorkflow("ship"),
            "x",
            false,
            claims(&["ship~x", "~x", "x"])
        ),
        "ship~x"
    );
    assert_eq!(
        resolve_profile_name(
            ProfileReferrer::RepoWorkflow("ship"),
            "x",
            true,
            claims(&["ship~x", "~x", "x"])
        ),
        "~x"
    );
    assert_eq!(
        resolve_profile_name(
            ProfileReferrer::RepoWorkflow("ship"),
            "x",
            false,
            claims(&["~x", "x"])
        ),
        "~x"
    );
    assert_eq!(
        resolve_profile_name(
            ProfileReferrer::MachineWorkflow("ship"),
            "x",
            false,
            claims(&["~x", "x"])
        ),
        "x"
    );
    assert_eq!(
        resolve_profile_name(ProfileReferrer::Machine, "x", false, claims(&["~x", "x"])),
        "x"
    );
    assert_eq!(
        resolve_profile_name(ProfileReferrer::Repo, "crew:x", false, claims(&["~crew:x"])),
        "crew:x"
    );
    assert_eq!(
        resolve_profile_name(ProfileReferrer::Repo, "crew.x", false, claims(&["~crew.x"])),
        "~crew.x"
    );
    assert_eq!(
        resolve_profile_name(
            ProfileReferrer::RepoWorkflow("ship"),
            "crew.x",
            false,
            claims(&["~crew.x"])
        ),
        "~crew.x"
    );
    assert_eq!(
        resolve_profile_name(
            ProfileReferrer::Machine,
            "crew.x",
            false,
            claims(&["~crew.x", "crew.x"])
        ),
        "crew.x"
    );

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let (_, mut launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[("agents/shared.md", "harness: claude")],
        "\"opus\"",
        "",
    );
    let base_row = launch.profiles.0["shared"].clone();
    launch
        .profiles
        .0
        .insert("~shared".to_owned(), base_row.clone());
    launch
        .profiles
        .0
        .insert("~repo_only".to_owned(), base_row.clone());
    launch.profiles.0.insert("ship~shared".to_owned(), base_row);
    let commands = crate::config::CommandsConfig::default();

    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::Repo,
            ProfileScope::Agents,
            "shared",
            &launch,
            &commands
        ),
        "~shared"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::Repo,
            ProfileScope::Agents,
            "shared-fast:lead",
            &launch,
            &commands
        ),
        "~shared-fast:lead"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::Repo,
            ProfileScope::Agents,
            "shared, codex+repo_only:critic",
            &launch,
            &commands
        ),
        "~shared, codex+~repo_only:critic"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::Repo,
            ProfileScope::Agents,
            "crew.reviewer",
            &launch,
            &commands
        ),
        "crew.reviewer"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::RepoWorkflow("ship"),
            ProfileScope::Agents,
            "repo_only",
            &launch,
            &commands
        ),
        "~repo_only"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::MachineWorkflow("ship"),
            ProfileScope::Agents,
            "repo_only",
            &launch,
            &commands
        ),
        "repo_only"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::Machine,
            ProfileScope::Agents,
            "shared",
            &launch,
            &commands
        ),
        "shared"
    );
}

#[test]
fn repo_markdown_refuses_written_tilde_references() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("workflows/land")).unwrap();
    std::fs::write(home.path().join("workflows/land/workflow.js"), "").unwrap();
    for (rel, content) in [
        (
            ".rimz/agents/bad_parent.md",
            "---\ndescription: Bad parent\nextends: land~triager\n---\n",
        ),
        (
            ".rimz/agents/bad_sub.md",
            "---\ndescription: Bad sub\nharness: claude\nsubagents: [land~helper]\n---\n",
        ),
        (
            ".rimz/agents/land~own.md",
            "---\ndescription: Bad row name\nharness: claude\n---\n",
        ),
        (
            ".rimz/subagents/bad_child.md",
            "---\ndescription: Bad child\nextends: land~triager\n---\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (_, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("workflows/land/agents/triager.md", "harness: claude"),
            ("workflows/land/subagents/helper.md", "harness: claude"),
        ],
        "\"opus\"",
        "",
    );
    for (row, rel, needle) in [
        ("~bad_parent", ".rimz/agents/bad_parent.md", "land~triager"),
        ("~bad_sub", ".rimz/agents/bad_sub.md", "land~helper"),
        ("~bad_child", ".rimz/subagents/bad_child.md", "land~triager"),
    ] {
        let detail = launch
            .definition_failure_for(row)
            .unwrap_or_else(|| panic!("expected refusal for repo definition {row}"));
        let path_str = project.path().join(rel).display().to_string();
        assert!(
            detail.contains(&path_str)
                && detail.contains(needle)
                && detail.contains("cannot be referenced"),
            "{row}: {detail}"
        );
    }
    assert!(
        launch
            .project_definition_errors()
            .iter()
            .any(|e| e.path.ends_with("land~own.md") && e.message.contains("land~own")),
        "{:?}",
        launch.project_definition_errors()
    );
}

#[test]
fn project_profiles_reject_commands_in_subagent_allowlists() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let write = |path: PathBuf, content: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        home.path().join("config.toml"),
        "[agents.commands]\nvim = 'nvim'\n",
    );
    write(
        home.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read]\n---\nClaude.\n",
    );
    write(
        project.path().join(".rimz/agents/worker.md"),
        "---\ndescription: Worker\nharness: claude\nsubagents: [vim]\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    let mut machine = crate::config::MachineConfig::parse_text_with_agents_home(
        &home.path().join("config.toml"),
        "[agents.commands]\nvim = 'nvim'\n",
        home.path(),
        false,
        &BTreeMap::new(),
    )
    .unwrap();
    for (label, use_default_contexts) in [("loaded contexts", false), ("default contexts", true)] {
        if use_default_contexts {
            machine.definition_contexts = crate::config::definitions::LoadContexts::default();
        }
        let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
        let detail = launch
            .definition_failure_for("~worker")
            .unwrap_or_else(|| panic!("{label}: repo profile naming command `vim` must fail"));
        assert!(
            detail.contains("allows unknown subagent profile(s) `vim`"),
            "{label}: {detail}"
        );
    }
}

#[test]
fn trusted_repo_profile_keeps_portable_settings_on_unpinned_role_model_move() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        project.path(),
        ".rimz/agents/x.md",
        "---\ndescription: Portable repo profile.\nharness: claude\nmodel: opus\neffort: low\n---\nProfile x craft.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nleader: lead\nstages: [Plan]\nroles:\n  - { role: lead, profile: x, model: astra, owns: [Plan] }\n---\nCrew.\n",
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    let base = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "x",
            None,
            None,
            None,
            |_, _| None,
        )
        .unwrap(),
    );
    assert_eq!(base.kind.as_str(), "claude");

    for spec in ["crew", "crew.lead"] {
        let cell = first_cell(
            launch_under(
                &launch,
                &machine.tiers,
                ProfileScope::Agents,
                spec,
                None,
                None,
                None,
                |_, _| None,
            )
            .unwrap(),
        );
        assert_eq!(cell.kind.as_str(), "codex", "{spec}");
        assert_eq!(cell.launch.model.as_deref(), Some("astra"), "{spec}");
        assert_eq!(cell.launch.effort.as_deref(), Some("low"), "{spec}");
        assert!(
            cell.append_system_prompt_files.iter().any(
                |s| matches!(s, crate::config::PromptSource::Text { text, .. } if text == "Profile x craft.")
            ),
            "{spec}: {:?}",
            cell.append_system_prompt_files
        );
    }
}

#[test]
fn trusted_repo_profile_keeps_portable_settings_on_unpinned_tier_climb() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        project.path(),
        ".rimz/agents/x.md",
        "---\ndescription: Portable repo profile.\nharness: claude\nmodel: opus\neffort: low\n---\nProfile x craft.\n",
    );

    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nsenior = [\"opus\", \"astra\"]\n",
        "",
    );

    let cell = first_cell(
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            "x",
            Some(super::super::tiers::ModelTier::Senior),
            None,
            None,
            |kind, _| (kind == "claude").then_some(crate::agents::TierSkipReason::LoggedOut),
        )
        .unwrap(),
    );
    assert_eq!(
        cell.kind.as_str(),
        "codex",
        "unpinned --tier senior must skip unavailable claude opus and climb to codex astra"
    );
    assert_eq!(cell.launch.model.as_deref(), Some("astra"));
    assert_eq!(cell.launch.effort.as_deref(), Some("low"));
    assert!(
        cell.append_system_prompt_files.iter().any(
            |s| matches!(s, crate::config::PromptSource::Text { text, .. } if text == "Profile x craft.")
        )
    );
    let stamp = cell.launch.tier.as_ref().expect("tier stamp");
    assert_eq!(stamp.tier, super::super::tiers::ModelTier::Senior);
    assert_eq!(stamp.model, "astra");
    assert!(
        stamp.skipped.iter().any(|skip| skip.model == "opus"),
        "expected tier walk to skip unavailable opus before picking astra: {stamp:?}"
    );
}

#[test]
fn load_team_leader_seat_resolves_written_seat_and_respects_project_trust_and_errors() {
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    let teams_dir = config.path().join("teams");
    std::fs::create_dir_all(&teams_dir).unwrap();
    std::fs::write(
        teams_dir.join("broken.md"),
        "---\ndescription: Broken\nroles:\n  - role: lead\n    profile: missing-profile\n---\nwork\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&config.path().join("config.toml"), "", config.path()).unwrap();

    assert_eq!(
        super::load_team_leader_seat_with_roots(&machine, None, config.path(), "peer", []).unwrap(),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "claude".to_owned(),
            index: 0,
        })
    );
    assert_eq!(
        super::load_team_leader_seat_with_roots(&machine, None, config.path(), "missing", [])
            .unwrap(),
        None
    );
    let err = super::load_team_leader_seat_with_roots(&machine, None, config.path(), "broken", [])
        .expect_err("failed machine team surfaces its failure detail");
    assert!(err.contains("stages:"), "{err}");

    let trusted_project = tempdir().unwrap();
    write_test_file(
        trusted_project.path(),
        ".rimz/agents/p.md",
        "---\ndescription: Lead\nharness: claude\n---\n",
    );
    write_test_file(
        trusted_project.path(),
        ".rimz/teams/roled.md",
        "---\nstages: [Plan]\nroles:\n  - { role: lead, profile: p, owns: [Plan] }\n---\nRoled.\n",
    );
    let (_m_ok, _l_ok) = load_trusted_project(config.path(), trusted_project.path(), "", "");
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(trusted_project.path()),
            config.path(),
            "roled",
            [],
        )
        .unwrap(),
        Some(super::TeamLeaderSeat::Role("lead".to_owned()))
    );

    let syntax_project = tempdir().unwrap();
    std::fs::create_dir_all(syntax_project.path().join(".rimz")).unwrap();
    std::fs::write(
        syntax_project.path().join(".rimz/config.toml"),
        "[agents.teams.peer\nbroken = ",
    )
    .unwrap();
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(syntax_project.path()),
            config.path(),
            "peer",
            [],
        )
        .expect("unparsable .rimz/config.toml stays isolated from machine teams"),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "claude".to_owned(),
            index: 0,
        })
    );

    let bad_override = tempdir().unwrap();
    write_test_file(
        bad_override.path(),
        ".rimz/agents/p.md",
        "---\ndescription: Lead\nharness: claude\n---\n",
    );
    write_test_file(
        bad_override.path(),
        ".rimz/teams/peer.md",
        "---\nleader: ghost\nstages: [Plan]\nroles:\n  - { role: lead, profile: p, owns: [Plan] }\n---\nPeer.\n",
    );
    crate::trust::grant_with_roots(bad_override.path(), config.path()).unwrap();
    let err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(bad_override.path()),
        config.path(),
        "peer",
        [],
    )
    .expect_err("broken trusted override of peer must refuse instead of falling back");
    assert!(err.contains("ghost"), "{err}");

    let untrusted_override = tempdir().unwrap();
    write_test_file(
        untrusted_override.path(),
        ".rimz/teams/peer.md",
        "---\nstages: [Plan]\nroles:\n  - { role: lead, profile: p, owns: [Plan] }\n---\nPeer.\n",
    );
    let err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(untrusted_override.path()),
        config.path(),
        "peer",
        [Some("~peer.lead")],
    )
    .expect_err("untrusted project override of peer must refuse a repo-tier cohort");
    assert!(err.contains("rimz trust grant team:peer"), "{err}");
    let doorway_err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(untrusted_override.path()),
        config.path(),
        "peer",
        [],
    )
    .expect_err("held repo override of peer must refuse un-cohorted lookup without step-aside");
    assert!(
        doorway_err.contains("rimz trust grant team:peer"),
        "{doorway_err}"
    );
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(untrusted_override.path()),
            config.path(),
            "peer",
            [None, None],
        )
        .expect("live roleless machine cohort keeps its machine team beside a held repo namesake"),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "claude".to_owned(),
            index: 0,
        })
    );
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(untrusted_override.path()),
            config.path(),
            "peer",
            [Some("claude_dev"), None],
        )
        .expect("live roleless machine cohort with home profile keeps its machine team"),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "claude".to_owned(),
            index: 0,
        })
    );
    let effective_untrusted =
        super::load_with_roots(&machine, untrusted_override.path(), config.path()).unwrap();
    let mut roleless_member =
        crate::testkit::agent_state("claude", "peer-0", jiff::Timestamp::UNIX_EPOCH);
    roleless_member.team = Some("peer".to_owned());
    let agent_teams = effective_untrusted.teams_for_agent(&roleless_member, [&roleless_member]);
    assert!(std::ptr::eq(
        agent_teams,
        &effective_untrusted.machine_teams
    ));
    let mut repo_only_member =
        crate::testkit::agent_state("claude", "other-0", jiff::Timestamp::UNIX_EPOCH);
    repo_only_member.team = Some("other".to_owned());
    let other_teams = effective_untrusted.teams_for_agent(&repo_only_member, [&repo_only_member]);
    assert!(std::ptr::eq(other_teams, &effective_untrusted.teams));

    let untrusted_other = tempdir().unwrap();
    write_test_file(
        untrusted_other.path(),
        ".rimz/teams/other.md",
        "---\nstages: [Plan]\nroles:\n  - { role: lead, profile: p, owns: [Plan] }\n---\nOther.\n",
    );
    let err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(untrusted_other.path()),
        config.path(),
        "other",
        [],
    )
    .expect_err("held repo-only team must refuse");
    assert!(err.contains("rimz trust grant team:other"), "{err}");
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(untrusted_other.path()),
            config.path(),
            "peer",
            [],
        )
        .unwrap(),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "claude".to_owned(),
            index: 0,
        })
    );
}

#[test]
fn repo_task_accepts_auto_approve_target_and_args() {
    for (target, args) in [
        ("claude-auto-approve", &[][..]),
        ("claude-auto-approve-fast", &[][..]),
        ("codex,claude-auto-approve:lead", &[][..]),
        ("claude", &["--auto-approve"][..]),
    ] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        let args_line = if args.is_empty() {
            String::new()
        } else {
            format!(
                "args = [{}]\n",
                args.iter()
                    .map(|arg| format!("\"{arg}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        write_project_config(
            &project,
            &format!(
                "[tasks.sweep]\nkind = \"agent\"\ntarget = \"{target}\"\n{args_line}cron = \"0 * * * *\"\n"
            ),
        );
        let untrusted = load_project_tasks(project.path(), config.path()).unwrap();
        assert_eq!(
            untrusted.held.get("sweep").map(|r| r.state()),
            Some(ItemState::New)
        );
        let entry = untrusted.tasks.0.get("sweep").expect("sweep row");
        assert!(entry.refused.is_none(), "{target}: {:?}", entry.refused);
        assert_eq!(entry.target.as_deref(), Some(target));

        crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
        let trusted = load_project_tasks(project.path(), config.path()).unwrap();
        assert!(trusted.held.is_empty(), "{:?}", trusted.held);
        let entry = trusted.tasks.0.get("sweep").expect("sweep row");
        assert!(entry.refused.is_none(), "{target}: {:?}", entry.refused);
    }
}

#[test]
fn local_profiles_harness_bases_and_packs_may_set_auto_approve() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    std::fs::write(
        config.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read, Skill]\nmode: auto-approve\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        config.path().join("agents/local-aa.md"),
        "---\ndescription: Local auto-approve\nharness: claude\nmode: auto-approve\n---\nLocal craft.\n",
    )
    .unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/repo_dev.md",
        "---\ndescription: Repo dev\nharness: claude\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();

    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    let effective = load_with_roots(&machine, project.path(), config.path()).unwrap();
    assert_eq!(
        effective.profiles.0["local-aa"].mode,
        Some(crate::agents::PermissionMode::AutoApprove)
    );
    assert_eq!(
        effective.profiles.0["~repo_dev"].mode,
        Some(crate::agents::PermissionMode::AutoApprove),
        "repo profile inherits user's local claude.md opt-in"
    );
}

#[test]
fn project_toml_profiles_refuse_env_as_unknown_key() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    for (rel, content) in [
        (
            ".rimz/agents/bad_env.md",
            "---\ndescription: Agent env\nharness: claude\nenv:\n  KEY: '1'\n---\n",
        ),
        (
            ".rimz/subagents/bad_sub.md",
            "---\ndescription: Subagent env\nharness: claude\nenv:\n  KEY: '1'\n---\n",
        ),
    ] {
        write_test_file(project.path(), rel, content);
    }
    let (_, launch) = load_definitions_in_project(home.path(), project.path(), &[], "\"opus\"", "");
    for (key, rel) in [
        ("~bad_env", ".rimz/agents/bad_env.md"),
        ("~bad_sub", ".rimz/subagents/bad_sub.md"),
    ] {
        assert!(
            !launch.profiles.0.contains_key(key) && !launch.subagent_profiles.0.contains_key(key),
            "{key} unexpectedly loaded"
        );
        let detail = launch
            .definition_failure_for(key)
            .unwrap_or_else(|| panic!("{key}: missing failure detail"));
        assert!(
            detail.contains(&project.path().join(rel).display().to_string())
                && detail.contains("env"),
            "{key}: {detail}"
        );
    }
}

#[test]
fn repo_workflow_embedded_definitions_load_in_workflow_only_project_and_override_and_drop_machine_rows()
 {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let write = |root: &Path, rel: &str, content: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\ntools: [Read, Skill]\n---\nClaude base.\n",
    );
    write(
        home.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\ntools: [Read, Skill]\n---\nCodex base.\n",
    );
    write(
        home.path(),
        "agents/pi.md",
        "---\ndescription: Pi base\n---\nPi base.\n",
    );
    write(
        home.path(),
        "agents/reviewer.md",
        "---\ndescription: Shared reviewer\nharness: claude\neffort: low\n---\nShared reviewer.\n",
    );
    write(
        home.path(),
        "subagents/shared_sub.md",
        "---\ndescription: Shared subagent\nharness: claude\n---\nShared sub.\n",
    );
    write(home.path(), "traits/house.md", "House trait line.\n");
    write(home.path(), "workflows/ship/workflow.js", "");
    write(
        home.path(),
        "workflows/ship/agents/triager.md",
        "---\ndescription: Home triager\nharness: codex\n---\nHome triager.\n",
    );
    write(
        home.path(),
        "workflows/ship/agents/home_only.md",
        "---\ndescription: Home only\nharness: codex\n---\nHome only.\n",
    );
    write(
        home.path(),
        "workflows/ship/subagents/home_sub.md",
        "---\ndescription: Home sub\nharness: codex\n---\nHome sub.\n",
    );
    write(
        home.path(),
        "workflows/ship/agents/home_broken.md",
        "---\ndescription: Home broken\nextends: nosuch\n---\nHome broken.\n",
    );
    write(home.path(), "workflows/other/workflow.js", "");
    write(
        home.path(),
        "workflows/other/agents/keeper.md",
        "---\ndescription: Other keeper\nharness: claude\n---\nOther keeper.\n",
    );

    write(project.path(), ".rimz/workflows/ship/workflow.js", "");
    write(
        project.path(),
        ".rimz/workflows/ship/agents/base.md",
        "---\ndescription: Repo ship base\nharness: claude\neffort: low\n---\nRepo base.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/triager.md",
        "---\ndescription: Repo triager\nextends: base\neffort: high\ntraits: [house]\nsubagents: [repo_sub, shared_sub]\n---\nRepo triager.\n${traits}\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/repo_sub.md",
        "---\ndescription: Repo subagent\nharness: pi\n---\nRepo sub.\n",
    );
    write(project.path(), ".rimz/workflows/only_repo/workflow.js", "");
    write(
        project.path(),
        ".rimz/workflows/only_repo/agents/worker.md",
        "---\ndescription: Repo worker\nharness: pi\n---\nRepo worker.\n",
    );

    let (machine, base_sources) = MachineConfig::load_from_with_agent_spec_sources(
        &home.path().join("config.toml"),
        home.path(),
        &BTreeMap::new(),
    )
    .unwrap();
    let commands = CommandsConfig::default();

    let untrusted = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(!untrusted.profiles.0.contains_key("ship~triager"));
    assert!(!untrusted.profiles.0.contains_key("ship~home_only"));
    assert!(!untrusted.subagent_profiles.0.contains_key("ship~home_sub"));
    assert!(!untrusted.has_profile_failure("ship~home_broken"));
    assert!(untrusted.held_workflow("ship").is_some());
    assert!(untrusted.held_workflow("only_repo").is_some());
    assert!(untrusted.profiles.0.contains_key("other~keeper"));
    assert!(!untrusted.profiles.0.contains_key("only_repo~worker"));
    assert!(!untrusted.subagent_profiles.0.contains_key("ship~repo_sub"));
    assert!(untrusted.project_definition_errors().is_empty());
    assert!(untrusted.repo_workflow_definition_errors().is_empty());
    assert!(untrusted.workflow_embedded_failures("ship").is_empty());

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let trusted = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(
        trusted.project_definition_errors().is_empty(),
        "{:?}",
        trusted.project_definition_errors()
    );
    assert!(
        trusted.repo_workflow_definition_errors().is_empty(),
        "{:?}",
        trusted.repo_workflow_definition_errors()
    );
    assert!(trusted.workflow_embedded_failures("ship").is_empty());
    assert!(trusted.workflow_embedded_failures("other").is_empty());
    let triager = &trusted.profiles.0["ship~triager"];
    assert_eq!(triager.agent, "claude");
    assert_eq!(triager.effort.as_deref(), Some("high"));
    assert_eq!(
        triager.subagents.as_deref(),
        Some(&["ship~repo_sub".to_owned(), "shared_sub".to_owned()][..])
    );
    assert_eq!(
        triager.definition.as_ref().unwrap().path(),
        project
            .path()
            .join(".rimz/workflows/ship/agents/triager.md")
    );
    assert_eq!(trusted.subagent_profiles.0["ship~repo_sub"].agent, "pi");
    assert_eq!(trusted.profiles.0["only_repo~worker"].agent, "pi");
    assert!(!trusted.profiles.0.contains_key("ship~home_only"));
    assert!(!trusted.subagent_profiles.0.contains_key("ship~home_sub"));
    assert!(!trusted.has_profile_failure("ship~home_broken"));
    assert_eq!(trusted.definition_failure_for("ship~home_broken"), None);
    let ship = crate::config::ProfileReferrer::for_workflow("ship", |workflow| {
        trusted.is_repo_workflow(workflow)
    });
    assert_eq!(
        crate::config::qualify_profile_spec(
            ship,
            ProfileScope::Agents,
            "home_only",
            &trusted,
            &commands
        ),
        "home_only"
    );
    assert_eq!(
        crate::config::qualify_profile_spec(
            ship,
            ProfileScope::Agents,
            "home_broken",
            &trusted,
            &commands
        ),
        "home_broken"
    );
    assert_eq!(
        crate::config::qualify_profile_spec(
            ship,
            ProfileScope::Agents,
            "triager",
            &trusted,
            &commands
        ),
        "ship~triager"
    );
    assert!(trusted.profiles.0.contains_key("other~keeper"));

    let mut sources = base_sources.clone();
    trusted.overlay_profile_sources(&mut sources);
    assert!(
        sources
            .profile(ProfileScope::Agents, "ship~home_only")
            .is_none(),
        "overlay sources must drop overridden home rows"
    );
    assert!(
        sources
            .profile(ProfileScope::Subagents, "ship~home_sub")
            .is_none()
    );
    assert_eq!(
        sources.profile(ProfileScope::Agents, "ship~triager"),
        Some(
            project
                .path()
                .join(".rimz/workflows/ship/agents/triager.md")
                .as_path()
        )
    );
    assert_eq!(
        sources.profile_origin(ProfileScope::Agents, "ship~triager"),
        Some(&DefinitionOrigin::Workflow {
            workflow: "ship".to_owned(),
            inherits: None,
        })
    );
    assert_eq!(
        sources.profile(ProfileScope::Subagents, "ship~repo_sub"),
        Some(
            project
                .path()
                .join(".rimz/workflows/ship/subagents/repo_sub.md")
                .as_path()
        )
    );

    write(
        project.path(),
        ".rimz/workflows/ship/agents/triager.md",
        "---\ndescription: Edited repo triager\nharness: pi\n---\nEdited.\n",
    );
    let stale = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(!stale.profiles.0.contains_key("ship~triager"));
    assert!(!stale.profiles.0.contains_key("ship~home_only"));
    assert!(!stale.subagent_profiles.0.contains_key("ship~home_sub"));
    assert!(!stale.has_profile_failure("ship~home_broken"));
    assert_eq!(
        stale.held_workflow("ship").map(|refusal| refusal.state()),
        Some(crate::trust::ItemState::Changed)
    );
    assert!(stale.held_workflow("only_repo").is_none());
    assert!(stale.profiles.0.contains_key("only_repo~worker"));
    assert!(!stale.subagent_profiles.0.contains_key("ship~repo_sub"));
}

#[test]
fn broken_repo_workflow_embedded_definition_surfaces_project_error_and_fails_its_launch() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let write = |root: &Path, rel: &str, content: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\ntools: [Read, Skill]\n---\nClaude base.\n",
    );
    write(project.path(), ".rimz/workflows/ship/workflow.js", "");
    write(
        project.path(),
        ".rimz/workflows/ship/agents/good.md",
        "---\ndescription: Good\nharness: claude\n---\nGood.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/broken.md",
        "---\ndescription: Broken\nextends: nonexistent_parent\n---\nBroken.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/env_bad.md",
        "---\ndescription: Env bad\nharness: claude\nenv: { SECRET: '1' }\n---\nEnv bad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/dup.md",
        "---\ndescription: Dup agent\nharness: claude\n---\nDup agent.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/dup.md",
        "---\ndescription: Dup subagent\nharness: claude\n---\nDup subagent.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/broken_sub.md",
        "---\ndescription: Broken sub\nextends: nosuch_sub\n---\nBroken sub.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/uses_broken_sub.md",
        "---\ndescription: Uses broken sub\nharness: claude\nsubagents: [broken_sub]\n---\nUses broken sub.\n",
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert!(
        launch.block_set_failure().is_ok(),
        "isolated per-definition workflow error must not trigger set-wide failure"
    );
    assert!(launch.profiles.0.contains_key("ship~good"));
    for absent in [
        "ship~broken",
        "ship~env_bad",
        "ship~dup",
        "ship~uses_broken_sub",
    ] {
        assert!(!launch.profiles.0.contains_key(absent), "{absent}");
    }
    assert!(!launch.subagent_profiles.0.contains_key("ship~dup"));
    assert!(!launch.subagent_profiles.0.contains_key("ship~broken_sub"));

    let broken_path = project.path().join(".rimz/workflows/ship/agents/broken.md");
    let broken_sub_path = project
        .path()
        .join(".rimz/workflows/ship/subagents/broken_sub.md");
    let uses_broken_sub_path = project
        .path()
        .join(".rimz/workflows/ship/agents/uses_broken_sub.md");
    assert!(
        launch.project_definition_errors().is_empty(),
        "workflow errors must stay separate from .rimz/config.toml errors: {:?}",
        launch.project_definition_errors()
    );
    let errors = launch.repo_workflow_definition_errors();
    assert!(
        errors.iter().any(|err| err.path == broken_path
            && err
                .message
                .contains("follows unknown profile 'nonexistent_parent'")),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .all(|err| err.cause != crate::config::definitions::DefinitionCause::PackProblem),
        "{errors:?}"
    );

    let ship_failures = launch.workflow_embedded_failures("ship");
    assert!(
        ship_failures
            .iter()
            .any(|err| err.contains(&broken_path.display().to_string())
                && err.contains("follows unknown profile 'nonexistent_parent'")),
        "{ship_failures:?}"
    );
    assert!(
        ship_failures.iter().any(
            |err| err.contains(&uses_broken_sub_path.display().to_string())
                && err.contains("\ncaused by: ")
                && err.contains(&broken_sub_path.display().to_string())
        ),
        "{ship_failures:?}"
    );
    assert_eq!(
        ship_failures
            .iter()
            .filter(|err| err.contains("dup"))
            .count(),
        1,
        "duplicate agents/subagents name must appear once: {ship_failures:?}"
    );
    assert!(launch.workflow_embedded_failures("other").is_empty());

    let err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("ship~broken"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "{}: follows unknown profile 'nonexistent_parent'",
            broken_path.display()
        )
    );

    let chain_err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("ship~uses_broken_sub"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        chain_err.contains(&uses_broken_sub_path.display().to_string())
            && chain_err.contains(&broken_sub_path.display().to_string()),
        "{chain_err}"
    );

    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("ship~good"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    )
    .expect("healthy sibling embedded definition must resolve");

    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("claude"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("unrelated shared launch must resolve");
}

#[test]
fn repo_workflow_embedded_definitions_obey_repo_profile_rules() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let write = |root: &Path, rel: &str, content: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\ntools: [Read, Skill]\n---\nClaude base.\n",
    );
    write(
        home.path(),
        "agents/reviewer.md",
        "---\ndescription: Shared reviewer\nharness: claude\n---\nShared reviewer.\n",
    );
    write(
        home.path(),
        "subagents/shared_sub.md",
        "---\ndescription: Shared subagent\nharness: claude\n---\nShared sub.\n",
    );
    write(home.path(), "workflows/home_wf/workflow.js", "");
    write(
        home.path(),
        "workflows/home_wf/agents/home_iso.md",
        "---\ndescription: Home agent\nextends: reviewer\nisolation: host\nmode: auto-approve\n---\nHome agent.\n",
    );
    write(
        home.path(),
        "workflows/home_wf/subagents/home_sub.md",
        "---\ndescription: Home sub\nextends: shared_sub\nisolation: host\nmode: auto-approve\n---\nHome sub.\n",
    );

    write(
        project.path(),
        ".rimz/agents/repo_base.md",
        "---\ndescription: Repo base\nharness: claude\neffort: low\n---\n",
    );
    write(
        project.path(),
        ".rimz/subagents/repo_sub_base.md",
        "---\ndescription: Repo sub base\nharness: claude\n---\n",
    );
    write(project.path(), ".rimz/workflows/ship/workflow.js", "");
    write(
        project.path(),
        ".rimz/workflows/ship/agents/base.md",
        "---\ndescription: Workflow base\nharness: claude\neffort: low\nallowed-tools: [Read]\nsubagents: [shared_sub]\n---\nBase.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/child_same_wf.md",
        "---\ndescription: Same-workflow child\nextends: base\neffort: high\n---\nChild.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/child_repo_md.md",
        "---\ndescription: Repo MD child\nextends: repo_base\n---\nRepo MD child.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/mode_auto.md",
        "---\ndescription: Auto mode\nharness: claude\nmode: auto\n---\nAuto.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/iso_host.md",
        "---\ndescription: Iso host\nharness: claude\nisolation: host\n---\nIso.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/auto_approve.md",
        "---\ndescription: Auto-approve\nharness: claude\nmode: auto-approve\n---\nAuto-approve.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/ext_machine.md",
        "---\ndescription: Extends machine\nextends: reviewer\n---\nMachine ext.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/sub_same_wf.md",
        "---\ndescription: Sub from same-workflow agent\nextends: base\n---\nSub same wf.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/sub_repo_md.md",
        "---\ndescription: Sub from repo MD\nextends: repo_sub_base\n---\nSub repo md.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/sub_priv.md",
        "---\ndescription: Sub with privilege and machine extends\nextends: shared_sub\nisolation: host\nmode: auto-approve\n---\nSub priv.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/bad_env.md",
        "---\ndescription: Bad env\nharness: claude\nenv:\n  KEY: '1'\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/child_of_bad_env.md",
        "---\ndescription: Child of refused env\nextends: bad_env\n---\nChild.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/bad_sub_env.md",
        "---\ndescription: Bad sub env\nharness: claude\nenv:\n  KEY: '1'\n---\nBad.\n",
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    let home_iso = &launch.profiles.0["home_wf~home_iso"];
    assert_eq!(home_iso.isolation, Some(crate::config::Isolation::Host));
    assert_eq!(
        home_iso.mode,
        Some(crate::agents::PermissionMode::AutoApprove)
    );
    let home_sub = &launch.subagent_profiles.0["home_wf~home_sub"];
    assert_eq!(home_sub.isolation, Some(crate::config::Isolation::Host));
    assert_eq!(
        home_sub.mode,
        Some(crate::agents::PermissionMode::AutoApprove)
    );

    let base = &launch.profiles.0["ship~base"];
    assert_eq!(
        base.allowed_tools
            .as_deref()
            .map(|rules| rules.iter().map(ToString::to_string).collect::<Vec<_>>()),
        Some(vec!["Read".to_owned()])
    );
    assert_eq!(
        base.subagents.as_deref(),
        Some(&["shared_sub".to_owned()][..])
    );
    assert_eq!(launch.profiles.0["ship~child_same_wf"].agent, "claude");
    assert_eq!(
        launch.profiles.0["ship~child_same_wf"].effort.as_deref(),
        Some("high")
    );
    assert_eq!(launch.profiles.0["ship~child_repo_md"].agent, "claude");
    assert_eq!(
        launch.profiles.0["ship~child_repo_md"].effort.as_deref(),
        Some("low")
    );
    assert_eq!(
        launch.profiles.0["ship~mode_auto"].mode,
        Some(crate::agents::PermissionMode::Auto)
    );
    assert_eq!(
        launch.profiles.0["ship~iso_host"].isolation,
        Some(crate::config::Isolation::Host)
    );
    assert_eq!(
        launch.profiles.0["ship~auto_approve"].mode,
        Some(crate::agents::PermissionMode::AutoApprove)
    );
    assert_eq!(launch.profiles.0["ship~ext_machine"].agent, "claude");
    assert_eq!(
        launch.subagent_profiles.0["ship~sub_same_wf"].agent,
        "claude"
    );
    assert_eq!(
        launch.subagent_profiles.0["ship~sub_repo_md"].agent,
        "claude"
    );
    let sub_priv = &launch.subagent_profiles.0["ship~sub_priv"];
    assert_eq!(sub_priv.isolation, Some(crate::config::Isolation::Host));
    assert_eq!(
        sub_priv.mode,
        Some(crate::agents::PermissionMode::AutoApprove)
    );

    let failures = launch.workflow_embedded_failures("ship");
    for (scope, key, rel) in [
        (ProfileScope::Agents, "ship~bad_env", "agents/bad_env.md"),
        (
            ProfileScope::Subagents,
            "ship~bad_sub_env",
            "subagents/bad_sub_env.md",
        ),
    ] {
        let file = project.path().join(".rimz/workflows/ship").join(rel);
        let err = crate::harness::plan::resolve_launch(
            &launch,
            scope,
            &CommandsConfig::default(),
            Some(key),
            &crate::config::Selection::new(&machine.tiers),
            crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(&file.display().to_string()) && err.contains("env"),
            "{key}: expected path + env, got: {err}"
        );
        assert!(
            failures
                .iter()
                .any(|line| line.contains(&file.display().to_string()) && line.contains("env")),
            "{key}: missing from workflow_embedded_failures: {failures:#?}"
        );
    }

    assert!(!launch.profiles.0.contains_key("ship~child_of_bad_env"));
    let child_err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("ship~child_of_bad_env"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    )
    .unwrap_err()
    .to_string();
    let bad_env_file = project
        .path()
        .join(".rimz/workflows/ship/agents/bad_env.md");
    assert!(
        child_err.contains("caused by:") && child_err.contains(&bad_env_file.display().to_string()),
        "{child_err}"
    );
}

#[cfg(unix)]
#[test]
fn repo_workflow_embedded_loader_refuses_symlinks_escaping_folder_and_allows_in_folder_links() {
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let write = |root: &Path, rel: &str, content: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\ntools: [Read, Skill]\n---\nClaude base.\n",
    );
    write(
        outside.path(),
        "outside.md",
        "---\nname: spoofed\ndescription: Outside v1\nharness: claude\n---\nOutside v1.\n",
    );
    write(
        outside.path(),
        "outside_sub.md",
        "---\ndescription: Outside sub v1\nharness: claude\n---\nOutside sub v1.\n",
    );
    write(
        outside.path(),
        "outside_tree/sneaky.md",
        "---\ndescription: Sneaky v1\nharness: claude\n---\nSneaky v1.\n",
    );

    write(project.path(), ".rimz/workflows/ship/workflow.js", "");
    write(
        project.path(),
        ".rimz/workflows/ship/shared_def.md",
        "---\ndescription: In-folder target\nharness: claude\n---\nIn-folder target.\n",
    );
    let ship_agents = project.path().join(".rimz/workflows/ship/agents");
    let ship_subagents = project.path().join(".rimz/workflows/ship/subagents");
    std::fs::create_dir_all(&ship_agents).unwrap();
    std::fs::create_dir_all(&ship_subagents).unwrap();
    let worker_link = ship_agents.join("worker.md");
    let helper_link = ship_subagents.join("helper.md");
    let in_folder_link = ship_agents.join("in_folder.md");
    symlink(outside.path().join("outside.md"), &worker_link).unwrap();
    symlink(outside.path().join("outside_sub.md"), &helper_link).unwrap();
    symlink("../shared_def.md", &in_folder_link).unwrap();

    write(project.path(), ".rimz/workflows/dir_escape/workflow.js", "");
    let escaped_agents_dir = project.path().join(".rimz/workflows/dir_escape/agents");
    symlink(outside.path().join("outside_tree"), &escaped_agents_dir).unwrap();

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    write(
        outside.path(),
        "outside.md",
        "---\nname: spoofed\ndescription: Outside v2 edited\nharness: claude\n---\nOutside v2.\n",
    );
    write(
        outside.path(),
        "outside_sub.md",
        "---\ndescription: Outside sub v2 edited\nharness: claude\n---\nOutside sub v2.\n",
    );
    write(
        outside.path(),
        "outside_tree/sneaky.md",
        "---\ndescription: Sneaky v2 edited\nharness: claude\n---\nSneaky v2.\n",
    );
    let report = crate::trust::status_with_roots(project.path(), home.path()).unwrap();
    assert!(
        report
            .items
            .iter()
            .all(|item| item.state == ItemState::Granted),
        "editing unhashed outside link targets must keep all workflow items Granted"
    );

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert!(!launch.profiles.0.contains_key("ship~worker"));
    assert!(
        !launch.profiles.0.contains_key("ship~spoofed"),
        "escaping symlink must be refused without reading outside bytes"
    );
    assert!(!launch.subagent_profiles.0.contains_key("ship~helper"));
    assert!(!launch.profiles.0.contains_key("dir_escape~sneaky"));
    assert!(
        launch.profiles.0.contains_key("ship~in_folder"),
        "in-folder symlink loads because its target bytes are hashed"
    );

    let worker_err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("ship~worker"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        worker_err.contains(&worker_link.display().to_string())
            && worker_err.contains("links outside"),
        "{worker_err}"
    );

    let helper_err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Subagents,
        &CommandsConfig::default(),
        Some("ship~helper"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        helper_err.contains(&helper_link.display().to_string())
            && helper_err.contains("links outside"),
        "{helper_err}"
    );

    let ship_failures = launch.workflow_embedded_failures("ship");
    assert!(
        ship_failures
            .iter()
            .any(|line| line.contains(&worker_link.display().to_string())
                && line.contains("links outside")),
        "{ship_failures:#?}"
    );
    assert!(
        ship_failures
            .iter()
            .any(|line| line.contains(&helper_link.display().to_string())
                && line.contains("links outside")),
        "{ship_failures:#?}"
    );

    let dir_failures = launch.workflow_embedded_failures("dir_escape");
    assert!(
        dir_failures.iter().any(
            |line| line.contains(&escaped_agents_dir.display().to_string())
                && line.contains("links outside")
        ),
        "{dir_failures:#?}"
    );

    write(
        project.path(),
        ".rimz/workflows/ship/shared_def.md",
        "---\ndescription: In-folder target v2\nharness: claude\n---\nEdited.\n",
    );
    let after_edit = crate::trust::status_with_roots(project.path(), home.path()).unwrap();
    assert!(
        after_edit.items.iter().any(|item| {
            item.id == ItemId::new(ItemKind::Workflow, "ship") && item.state == ItemState::Changed
        }),
        "editing an in-folder symlink target must mark workflow:ship Changed"
    );
}

#[cfg(unix)]
#[test]
fn repo_workflow_embedded_collision_fails_both_trees_when_either_side_fails_early() {
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let outside = tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\ntools: [Read, Skill]\n---\nClaude base.\n",
    );
    write_test_file(
        outside.path(),
        "escaped.md",
        "---\ndescription: Escaped\nharness: claude\n---\nEscaped.\n",
    );
    write_test_file(project.path(), ".rimz/workflows/ship/workflow.js", "");

    let ship_agents = project.path().join(".rimz/workflows/ship/agents");
    let ship_subagents = project.path().join(".rimz/workflows/ship/subagents");
    std::fs::create_dir_all(&ship_agents).unwrap();
    std::fs::create_dir_all(&ship_subagents).unwrap();

    let escaped_agent = ship_agents.join("worker.md");
    symlink(outside.path().join("escaped.md"), &escaped_agent).unwrap();
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/subagents/worker.md",
        "---\ndescription: Valid subagent colliding with escaped agent\nharness: claude\n---\nSub.\n",
    );

    let escaped_subagent = ship_subagents.join("mirror.md");
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/agents/mirror.md",
        "---\ndescription: Valid agent colliding with escaped subagent\nharness: claude\n---\nAgent.\n",
    );
    symlink(outside.path().join("escaped.md"), &escaped_subagent).unwrap();

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    for (key, source) in [
        ("ship~worker", &escaped_agent),
        ("ship~mirror", &escaped_subagent),
    ] {
        assert!(!launch.profiles.0.contains_key(key), "{key} agent loaded");
        assert!(
            !launch.subagent_profiles.0.contains_key(key),
            "{key} subagent loaded"
        );
        for scope in [ProfileScope::Agents, ProfileScope::Subagents] {
            let err = crate::harness::plan::resolve_launch(
                &launch,
                scope,
                &CommandsConfig::default(),
                Some(key),
                &crate::config::Selection::new(&machine.tiers),
                crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains(&source.display().to_string()) && err.contains("links outside"),
                "{key} ({scope:?}): expected {} + links outside, got: {err}",
                source.display()
            );
        }
    }

    let failures = launch.workflow_embedded_failures("ship");
    assert_eq!(failures.len(), 2, "{failures:#?}");
}

fn write_test_file(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

#[test]
fn repo_markdown_loads_all_four_namespaces_and_isolates_refused_links() {
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let outside = tempdir().unwrap();

    write_test_file(outside.path(), "escape.md", "---\nharness: claude\n---\n");
    write_test_file(
        home.path(),
        "agents/local.md",
        "---\ndescription: Local\nharness: codex\n---\nLocal.\n",
    );

    write_test_file(project.path(), ".rimz/traits/style.md", "Repo style trait.");
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Repo worker\nharness: claude\ntraits: [style]\n---\nWork.\n${traits}\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/helper.md",
        "---\ndescription: Repo helper\nharness: claude\n---\nHelp.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nstages: [Plan]\nconsensus: [style]\nleader: lead\nroles:\n  - role: lead\n    profile: worker\n    owns: [Plan]\n---\nRun the repo crew pipeline.\n",
    );
    symlink(
        outside.path().join("escape.md"),
        project.path().join(".rimz/agents/escaped.md"),
    )
    .unwrap();

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert!(launch.profiles.0.contains_key("~worker"));
    assert!(!launch.profiles.0.contains_key("worker"));
    assert!(launch.subagent_profiles.0.contains_key("~helper"));
    assert!(!launch.subagent_profiles.0.contains_key("helper"));
    assert!(launch.teams.0.contains_key("crew"));
    assert!(launch.teams.0["crew"].is_repo());
    assert!(launch.profiles.0.contains_key("~crew.lead"));
    assert!(launch.profiles.0.contains_key("local"));
    assert_eq!(
        launch.team_source("crew"),
        Some(project.path().join(".rimz/teams/crew.md").as_path())
    );

    let worker_prompt: String = launch.profiles.0["~worker"]
        .append_system_prompt_files
        .iter()
        .filter_map(|src| match src {
            crate::config::PromptSource::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        worker_prompt.contains("Repo style trait."),
        "{worker_prompt}"
    );
    let team_prompt: String = launch.teams.0["crew"]
        .append_system_prompt_files
        .iter()
        .filter_map(|src| match src {
            crate::config::PromptSource::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(team_prompt.contains("Repo style trait."), "{team_prompt}");

    assert!(launch.profiles.failed("~escaped").is_some());
    assert!(
        launch
            .project_definition_errors()
            .iter()
            .any(|err| err.path.ends_with("escaped.md") && err.message.contains("links outside"))
    );
    let mut sources = AgentSpecSources::default();
    launch.overlay_profile_sources(&mut sources);
    assert_eq!(
        sources.profile(ProfileScope::Agents, "~worker"),
        Some(project.path().join(".rimz/agents/worker.md").as_path())
    );
    assert_eq!(
        sources.profile_origin(ProfileScope::Agents, "~worker"),
        Some(&DefinitionOrigin::Project)
    );
    assert_eq!(
        sources.profile(ProfileScope::Subagents, "~helper"),
        Some(project.path().join(".rimz/subagents/helper.md").as_path())
    );

    let role_launch = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "crew.lead",
        None,
        None,
        None,
        |_, _| None,
    )
    .expect("single-role doorway launch of repo team seat");
    assert_eq!(role_launch.team_name.as_deref(), Some("crew"));
    let cell = first_cell(role_launch);
    assert_eq!(cell.launch.role.as_deref(), Some("lead"));
    assert_eq!(cell.launch.profile.as_deref(), Some("~crew.lead"));
    assert!(cell.leads_team);
    assert!(cell.team_prompt.is_some());

    let dir_repo = tempdir().unwrap();
    std::fs::create_dir_all(dir_repo.path().join(".rimz")).unwrap();
    symlink(outside.path(), dir_repo.path().join(".rimz/subagents")).unwrap();
    crate::trust::grant_with_roots(dir_repo.path(), home.path()).unwrap();
    let dir_launch = load_with_roots(&machine, dir_repo.path(), home.path()).unwrap();
    assert!(dir_launch.profiles.0.contains_key("local"));
    assert!(
        dir_launch
            .project_definition_errors()
            .iter()
            .any(|err| err.path.ends_with("subagents") && err.message.contains("links outside"))
    );

    let home_repo = tempdir().unwrap();
    let rimz_dir = home_repo.path().join(".rimz");
    write_test_file(
        home_repo.path(),
        ".rimz/agents/homeonly.md",
        "---\ndescription: Home only\nharness: claude\n---\nHome.\n",
    );
    let home_machine =
        MachineConfig::parse_text(&rimz_dir.join("config.toml"), "", &rimz_dir).unwrap();
    let self_launch = load_with_roots(&home_machine, home_repo.path(), &rimz_dir).unwrap();
    assert!(!self_launch.profiles.0.contains_key("~homeonly"));
    assert!(self_launch.profiles.0.contains_key("homeonly"));
}

#[test]
fn repo_old_toml_rows_refuse_per_name_in_trusted_and_held_rooms() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(
        home.path(),
        "agents/legacy.md",
        "---\ndescription: Home legacy\nharness: codex\n---\nHome legacy.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/migrated.md",
        "---\ndescription: Migrated\nharness: claude\n---\nMigrated.\n",
    );
    write_project_config(
        &project,
        r#"
[profiles.legacy]
harness = "claude"
append-system-prompt-file = "old.md"
bogus-key = 42

[profiles.migrated]
harness = "codex"

[subagents.profiles.oldsub]
harness = "claude"
append-system-prompt-file = "sub.md"

[agents.teams.oldteam]
signals = []
layout = "a"

[[agents.teams.oldteam.roles]]
role = "a"
profile = "legacy"
"#,
    );

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();

    let held = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let held_legacy_err = launch_under(
        &held,
        &machine.tiers,
        ProfileScope::Agents,
        "legacy",
        None,
        None,
        None,
        |_, _| None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        held_legacy_err.contains("[profiles.legacy]")
            && held_legacy_err.contains(".rimz/agents/legacy.md"),
        "{held_legacy_err}"
    );
    assert!(matches!(
        held.block_untrusted_reference(
            ProfileScope::Agents,
            Some("migrated"),
            &CommandsConfig::default(),
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.state() == crate::trust::ItemState::New
    ));
    let held_sub_err = launch_under(
        &held,
        &machine.tiers,
        ProfileScope::Subagents,
        "oldsub",
        None,
        None,
        None,
        |_, _| None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        held_sub_err.contains("[subagents.profiles.oldsub]")
            && held_sub_err.contains(".rimz/subagents/oldsub.md"),
        "{held_sub_err}"
    );
    let held_team_err = held
        .block_unavailable_team("oldteam", &CommandsConfig::default())
        .unwrap_err();
    assert!(
        matches!(held_team_err, EffectiveConfigErr::FailedDefinition(ref msg)
            if msg.contains("[agents.teams.oldteam]")
                && msg.contains(".rimz/teams/oldteam.md")),
        "{held_team_err}"
    );

    let defs_only = tempdir().unwrap();
    write_test_file(
        defs_only.path(),
        ".rimz/agents/heldonly.md",
        "---\ndescription: Held only\nharness: claude\n---\nHeld.\n",
    );
    let held_defs_only = load_with_roots(&machine, defs_only.path(), home.path()).unwrap();
    assert!(matches!(
        held_defs_only.block_untrusted_reference(
            ProfileScope::Agents,
            Some("heldonly"),
            &CommandsConfig::default(),
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.state() == crate::trust::ItemState::New
    ));

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let trusted = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(trusted.profiles.0.contains_key("~migrated"));
    assert_eq!(trusted.profiles.0["~migrated"].agent, "claude");

    let doorway_legacy = launch_under(
        &trusted,
        &machine.tiers,
        ProfileScope::Agents,
        "legacy",
        None,
        None,
        None,
        |_, _| None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        doorway_legacy.contains("[profiles.legacy]")
            && doorway_legacy.contains(".rimz/agents/legacy.md"),
        "{doorway_legacy}"
    );

    let machine_legacy = crate::harness::plan::resolve_launch(
        &trusted,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("legacy"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Machine,
    )
    .expect("machine referrer ignores failed repo TOML row");
    assert_eq!(first_cell(machine_legacy).kind.as_str(), "codex");

    let doorway_sub = launch_under(
        &trusted,
        &machine.tiers,
        ProfileScope::Subagents,
        "oldsub",
        None,
        None,
        None,
        |_, _| None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        doorway_sub.contains("[subagents.profiles.oldsub]")
            && doorway_sub.contains(".rimz/subagents/oldsub.md"),
        "{doorway_sub}"
    );

    let doorway_team = launch_under(
        &trusted,
        &machine.tiers,
        ProfileScope::Agents,
        "oldteam",
        None,
        None,
        None,
        |_, _| None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        doorway_team.contains("[agents.teams.oldteam]")
            && doorway_team.contains(".rimz/teams/oldteam.md"),
        "{doorway_team}"
    );
}

#[test]
fn repo_one_way_edges_keep_home_referrers_on_home() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let pack_src = tempdir().unwrap();

    write_test_file(
        pack_src.path(),
        "rimz-packs.toml",
        "[[pack]]\nname = \"mypack\"\ndescription = \"Test pack\"\npath = \".\"\n",
    );
    write_test_file(
        pack_src.path(),
        "agents/pdep.md",
        "---\ndescription: Pack dep\nharness: codex\n---\nPack dep.\n",
    );
    write_test_file(
        pack_src.path(),
        "agents/pbase.md",
        "---\ndescription: Pack base\nextends: pdep\ntraits: [style]\n---\nPack base.\n${traits}\n",
    );
    crate::packs::install(home.path(), pack_src.path()).unwrap();

    write_test_file(home.path(), "traits/style.md", "Home style trait.");
    write_test_file(
        home.path(),
        "agents/opencode.md",
        "---\ndescription: Home opencode base\nsubagents: [helper]\n---\nHome opencode base.\n",
    );
    write_test_file(
        home.path(),
        "subagents/helper.md",
        "---\ndescription: Home helper\nharness: codex\n---\nHome helper.\n",
    );
    write_test_file(
        home.path(),
        "agents/shared.md",
        "---\ndescription: Home shared\nharness: codex\ntraits: [style]\n---\nHome shared.\n${traits}\n",
    );
    write_test_file(
        home.path(),
        "agents/hchild.md",
        "---\ndescription: Home child\nextends: shared\nsubagents: [helper]\n---\nHome child.\n",
    );
    write_test_file(
        home.path(),
        "agents/extra.md",
        "---\ndescription: Home extra\nharness: codex\n---\nHome extra.\n",
    );
    write_test_file(
        home.path(),
        "teams/other.md",
        "---\nstages: [Plan]\nleader: lead\nroles:\n  - role: lead\n    profile: shared\n    owns: [Plan]\n---\nHome other team.\n",
    );
    write_test_file(
        home.path(),
        "teams/hteam.md",
        "---\nstages: [Plan]\nconsensus: [style]\nleader: lead\nlayout: lead,extra,other.lead\nroles:\n  - role: lead\n    profile: shared\n    owns: [Plan]\n---\nHome team pipeline.\n",
    );

    write_test_file(project.path(), ".rimz/traits/style.md", "Repo style trait.");
    write_test_file(
        project.path(),
        ".rimz/agents/pdep.md",
        "---\ndescription: Repo pdep\nharness: claude\n---\nRepo pdep.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/rpack.md",
        "---\ndescription: Repo extends pack\nextends: mypack:pbase\ntraits: [style]\n---\nRepo child.\n${traits}\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/shared.md",
        "---\ndescription: Repo shared\nharness: claude\ntraits: [style]\n---\nRepo shared.\n${traits}\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/rchild.md",
        "---\ndescription: Repo child\nextends: shared\nsubagents: [helper]\n---\nRepo child.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/extra.md",
        "---\ndescription: Repo extra\nharness: claude\n---\nRepo extra.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/helper.md",
        "---\ndescription: Repo helper\nharness: claude\n---\nRepo helper.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/other.md",
        "---\nstages: [Plan]\nleader: lead\nroles:\n  - role: lead\n    profile: shared\n    owns: [Plan]\n---\nRepo other team.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/rteam.md",
        "---\nstages: [Plan]\nconsensus: [style]\nleader: lead\nlayout: lead,extra,other.lead\nroles:\n  - role: lead\n    profile: shared\n    owns: [Plan]\n---\nRepo team pipeline.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/dup1.md",
        "---\nname: dup\ndescription: Dup 1\nharness: claude\n---\nDup 1.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/dup2.md",
        "---\nname: dup\ndescription: Dup 2\nharness: claude\n---\nDup 2.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/hchild.md",
        "---\ndescription: Broken repo hchild\nharness: nonexistent-runtime\n---\nBroken.\n",
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert_eq!(launch.profiles.0["hchild"].agent, "codex");
    assert_eq!(launch.profiles.0["~rpack"].agent, "codex");
    let rpack_prompts: String = launch.profiles.0["~rpack"]
        .append_system_prompt_files
        .iter()
        .filter_map(|s| match s {
            crate::config::PromptSource::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n---\n");
    assert!(
        rpack_prompts.contains("Home style trait.") && rpack_prompts.contains("Repo style trait."),
        "{rpack_prompts}"
    );

    assert_eq!(
        launch.profiles.0["hchild"].subagents.as_deref(),
        Some(&["helper".to_owned()][..])
    );
    assert_eq!(
        launch.profiles.0["opencode"].subagents.as_deref(),
        Some(&["helper".to_owned()][..])
    );
    assert_eq!(
        launch.profiles.0["~rchild"].subagents.as_deref(),
        Some(&["~helper".to_owned()][..])
    );
    let home_child_launch = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Subagents,
        &CommandsConfig::default(),
        Some("helper"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Machine,
    )
    .expect("home caller launches home helper");
    assert_eq!(first_cell(home_child_launch).kind.as_str(), "codex");

    let home_cat = crate::harness::subagent_policy::catalog(
        Some("shared"),
        Some("codex"),
        ProfileScope::Agents,
        &launch.profiles,
        &launch.subagent_profiles,
        |k| launch.definition_failure_for(k).is_some(),
        |w| launch.is_repo_workflow(w),
    );
    let crate::harness::subagent_policy::SubagentCatalog::Available(home_rows) = home_cat else {
        panic!("expected available home catalog");
    };
    assert!(
        !home_rows.iter().any(|row| row.key.starts_with('~')),
        "home caller catalog must never include repo rows: {home_rows:?}"
    );
    let home_helper = home_rows
        .iter()
        .find(|row| row.name == "helper")
        .expect("home helper");
    assert_eq!(home_helper.key, "helper");
    assert_eq!(home_helper.agent.as_deref(), Some("codex"));

    let repo_cat = crate::harness::subagent_policy::catalog(
        Some("~shared"),
        Some("claude"),
        ProfileScope::Agents,
        &launch.profiles,
        &launch.subagent_profiles,
        |k| launch.definition_failure_for(k).is_some(),
        |w| launch.is_repo_workflow(w),
    );
    let crate::harness::subagent_policy::SubagentCatalog::Available(repo_rows) = repo_cat else {
        panic!("expected available repo catalog");
    };
    assert_eq!(
        repo_rows.iter().filter(|row| row.name == "helper").count(),
        1,
        "repo helper must shadow home helper without duplicating it: {repo_rows:?}"
    );
    let repo_helper = repo_rows
        .iter()
        .find(|row| row.name == "helper")
        .expect("repo helper");
    assert_eq!(repo_helper.key, "~helper");
    assert_eq!(repo_helper.agent.as_deref(), Some("claude"));

    let home_team_prompt: String = launch.teams.0["hteam"]
        .append_system_prompt_files
        .iter()
        .filter_map(|s| match s {
            crate::config::PromptSource::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        home_team_prompt.contains("Home style trait.")
            && !home_team_prompt.contains("Repo style trait.")
    );
    let repo_team_prompt: String = launch.teams.0["rteam"]
        .append_system_prompt_files
        .iter()
        .filter_map(|s| match s {
            crate::config::PromptSource::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        repo_team_prompt.contains("Repo style trait.")
            && !repo_team_prompt.contains("Home style trait.")
    );

    let home_team_resolved = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "hteam",
        None,
        None,
        None,
        |_, _| None,
    )
    .expect("home team compiles");
    let home_kinds: Vec<&str> = home_team_resolved
        .layout
        .agent_cells()
        .map(|cell| cell.kind.as_str())
        .collect();
    assert_eq!(home_kinds, vec!["codex", "codex", "codex"]);

    let repo_team_resolved = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "rteam",
        None,
        None,
        None,
        |_, _| None,
    )
    .expect("repo team compiles");
    let repo_kinds: Vec<&str> = repo_team_resolved
        .layout
        .agent_cells()
        .map(|cell| cell.kind.as_str())
        .collect();
    assert_eq!(repo_kinds, vec!["claude", "claude", "claude"]);

    assert!(launch.profiles.0.contains_key("hchild"));
    assert!(launch.profiles.failed("~hchild").is_some());
    assert!(launch.profiles.failed("hchild").is_none());
    assert!(launch.profiles.failed("~dup").is_some());
    assert!(!launch.profiles.0.contains_key("~dup"));

    let doorway_agent = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "shared",
        None,
        None,
        None,
        |_, _| None,
    )
    .expect("doorway agent picks repo");
    assert_eq!(first_cell(doorway_agent).kind.as_str(), "claude");

    let doorway_team = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "other",
        None,
        None,
        None,
        |_, _| None,
    )
    .expect("doorway team picks repo");
    assert_eq!(first_cell(doorway_team).kind.as_str(), "claude");

    let doorway_sub = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Subagents,
        "helper",
        None,
        None,
        None,
        |_, _| None,
    )
    .expect("doorway subagent picks repo");
    assert_eq!(first_cell(doorway_sub).kind.as_str(), "claude");
}

#[test]
fn repo_harness_base_refused_and_claims_nothing() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Home claude base\n---\nHome claude base body.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/claude.md",
        "---\ndescription: Illegal repo claude base\n---\nRepo base.\n",
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert!(
        launch
            .project_definition_errors()
            .iter()
            .any(|err| err.path.ends_with("claude.md") && err.message.contains("harness base")),
        "{:?}",
        launch.project_definition_errors()
    );
    assert!(launch.profiles.failed("~claude").is_none());
    assert!(launch.profiles.failed("claude").is_none());
    assert!(!launch.profiles.0.contains_key("~claude"));

    let resolved = launch_under(
        &launch,
        &machine.tiers,
        ProfileScope::Agents,
        "claude",
        None,
        None,
        None,
        |_, _| None,
    )
    .expect("claude keeps launching home base");
    let cell = first_cell(resolved);
    assert_eq!(cell.kind.as_str(), "claude");
    assert_eq!(
        cell.system_prompt_file.as_ref().map(|s| s.origin()),
        Some(home.path().join("agents/claude.md").as_path())
    );
}

#[test]
fn repo_definitions_reach_machine_allow_privilege_refuse_env_and_resolve_workflows() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let pack_src = tempdir().unwrap();

    write_test_file(
        pack_src.path(),
        "rimz-packs.toml",
        "[[pack]]\nname = \"ops\"\ndescription = \"Ops pack\"\npath = \".\"\n",
    );
    write_test_file(
        pack_src.path(),
        "agents/packworker.md",
        "---\ndescription: Pack worker\nharness: codex\n---\nPack worker.\n",
    );
    write_test_file(
        pack_src.path(),
        "subagents/packsub.md",
        "---\ndescription: Pack sub\nharness: codex\n---\nPack sub.\n",
    );
    crate::packs::install(home.path(), pack_src.path()).unwrap();
    write_test_file(
        home.path(),
        "agents/homebase.md",
        "---\ndescription: Home base\nharness: claude\nenv:\n  HOME_TOKEN: secret\n---\nHome base.\n",
    );
    write_test_file(
        home.path(),
        "agents/shared.md",
        "---\ndescription: Home shared\nharness: codex\n---\nHome shared.\n",
    );

    write_test_file(
        project.path(),
        ".rimz/agents/priv.md",
        "---\ndescription: Privileged repo agent\nextends: homebase\nisolation: host\nmode: auto-approve\nallowed-tools: [Bash(git:*)]\n---\nPriv.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/subpriv.md",
        "---\ndescription: Privileged sub\nextends: ops:packsub\nmode: yolo\n---\nSub.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/badenv.md",
        "---\ndescription: Bad env\nharness: claude\nenv:\n  LEAK: nope\n---\nBad.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/mixed.md",
        "---\nstages: [Plan, Review]\nleader: lead\nroles:\n  - role: lead\n    profile: homebase\n    mode: auto-approve\n    owns: [Plan]\n  - role: rev\n    profile: packworker\n    owns: [Review]\n---\nMixed team.\n",
    );
    write_test_file(project.path(), ".rimz/workflows/ship/workflow.js", "");
    write_test_file(
        project.path(),
        ".rimz/agents/tierpick.md",
        "---\ndescription: Repo tierpick\nharness: claude\n---\nRepo tierpick.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/agents/from_repo.md",
        "---\ndescription: WF extends repo\nextends: tierpick\nisolation: host\nmode: auto-approve\n---\nWF repo.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/agents/from_home.md",
        "---\ndescription: WF extends home\nextends: homebase\n---\nWF home.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/agents/from_pack.md",
        "---\ndescription: WF extends pack\nextends: ops:packworker\n---\nWF pack.\n",
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    let priv_row = &launch.profiles.0["~priv"];
    assert_eq!(priv_row.isolation, Some(crate::config::Isolation::Host));
    assert_eq!(priv_row.mode, Some(PermissionMode::AutoApprove));
    assert!(priv_row.allowed_tools.is_some());
    assert_eq!(
        priv_row.env.get("HOME_TOKEN").map(String::as_str),
        Some("secret"),
        "inherited home env merges"
    );

    let sub_row = &launch.subagent_profiles.0["~subpriv"];
    assert_eq!(sub_row.agent, "codex");
    assert_eq!(sub_row.mode, Some(PermissionMode::Yolo));

    let badenv = launch
        .profiles
        .failed("~badenv")
        .expect("written env: in repo file refuses");
    assert!(
        badenv.contains("`env:`") && badenv.contains("repo"),
        "{badenv}"
    );

    assert!(launch.teams.0.contains_key("mixed"));
    assert_eq!(
        launch.profiles.0["~mixed.lead"].mode,
        Some(PermissionMode::AutoApprove)
    );
    assert_eq!(
        launch.profiles.0["~mixed.lead"]
            .env
            .get("HOME_TOKEN")
            .map(String::as_str),
        Some("secret")
    );
    assert_eq!(launch.profiles.0["~mixed.rev"].agent, "codex");

    let wf_repo = &launch.profiles.0["ship~from_repo"];
    assert_eq!(wf_repo.agent, "claude");
    assert_eq!(wf_repo.isolation, Some(crate::config::Isolation::Host));
    assert_eq!(wf_repo.mode, Some(PermissionMode::AutoApprove));
    assert_eq!(
        launch.profiles.0["ship~from_home"]
            .env
            .get("HOME_TOKEN")
            .map(String::as_str),
        Some("secret")
    );
    assert_eq!(launch.profiles.0["ship~from_pack"].agent, "codex");
}

#[test]
fn repo_cross_namespace_agent_and_team_collision_fails_both_without_touching_home() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/dup.md",
        "---\ndescription: Home dup\nharness: claude\n---\nHome dup.\n",
    );
    write_test_file(
        home.path(),
        "agents/homechild.md",
        "---\ndescription: Home child\nextends: dup\n---\nHome child.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/dup.md",
        "---\ndescription: Repo dup agent\nharness: codex\n---\nRepo dup agent.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/dup.md",
        "---\ndescription: Repo dup team\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: claude, owns: [Build]}\n---\nBuild.\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert!(!launch.profiles.0.contains_key("~dup"));
    assert!(!launch.teams.0.contains_key("dup"));
    let agent_err = launch
        .profiles
        .failed("~dup")
        .expect("repo agent failed by repo team collision");
    let team_err = launch
        .definition_failure_for("dup")
        .expect("repo team failed by repo agent collision");
    assert!(
        agent_err.contains("agents/dup.md") && agent_err.contains("teams/dup.md"),
        "{agent_err}"
    );
    assert!(
        team_err.contains("agents/dup.md") && team_err.contains("teams/dup.md"),
        "{team_err}"
    );

    assert_eq!(launch.profiles.0["dup"].agent, "claude");
    assert_eq!(launch.profiles.0["homechild"].agent, "claude");
    assert!(launch.profiles.failed("dup").is_none());
}

#[test]
fn repo_agent_named_peer_is_refused_like_home_equivalent() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        project.path(),
        ".rimz/agents/peer.md",
        "---\ndescription: Repo peer agent\nharness: claude\n---\nRepo peer.\n",
    );
    let (_machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    assert!(
        !launch.profiles.0.contains_key("~peer"),
        "repo agent named `peer` must not load"
    );
    let detail = launch
        .profiles
        .failed("~peer")
        .expect("repo agent named `peer` must record a failure");
    assert!(
        detail.contains("reserved for an inline profile/command cell"),
        "unexpected refusal for .rimz/agents/peer.md: {detail}"
    );
    assert!(
        launch
            .project_definition_errors
            .iter()
            .any(|err| err.path.ends_with("peer.md")),
        "missing diagnostic: {:?}",
        launch.project_definition_errors
    );
}

#[test]
fn repo_caller_inheriting_machine_subagents_list_lists_and_launches_admitted_tier() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Home claude base\ntools: [Read, Skill]\nsubagents: [scout]\n---\nClaude base.\n",
    );
    write_test_file(
        home.path(),
        "agents/lead.md",
        "---\ndescription: Home lead\nharness: codex\nsubagents: [scout]\n---\nHome lead.\n",
    );
    write_test_file(
        home.path(),
        "subagents/scout.md",
        "---\ndescription: Home scout\nharness: codex\n---\nHome scout.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/scout.md",
        "---\ndescription: Repo scout\nharness: claude\n---\nRepo scout.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/r.md",
        "---\ndescription: Repo child inheriting home lead\nextends: lead\n---\nRepo child.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/rbase.md",
        "---\ndescription: Repo child inheriting home base\nharness: claude\n---\nRepo base child.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/rplus.md",
        "---\ndescription: Repo child adding repo scout\nextends: lead\nsubagents: [+scout]\n---\nRepo plus child.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/rteam.md",
        "---\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: lead, owns: [Build]}\n---\nBuild.\n",
    );
    write_test_file(project.path(), ".rimz/workflows/ship/workflow.js", "");
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/agents/wlead.md",
        "---\ndescription: Repo workflow child inheriting home lead\nextends: lead\n---\nWF lead.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/subagents/scout.md",
        "---\ndescription: Workflow scout\nharness: pi\n---\nWF scout.\n",
    );

    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    assert!(
        launch.project_definition_errors.is_empty(),
        "unexpected errors: {:?}",
        launch.project_definition_errors
    );
    assert_eq!(
        launch.profiles.0["~r"].subagents.as_deref(),
        Some(&["scout".to_owned()][..])
    );
    assert_eq!(
        launch.profiles.0["~rplus"].subagents.as_deref(),
        Some(&["scout".to_owned(), "~scout".to_owned()][..])
    );

    let cat_for = |profile: &str, kind: &str| {
        crate::harness::subagent_policy::catalog(
            Some(profile),
            Some(kind),
            ProfileScope::Agents,
            &launch.profiles,
            &launch.subagent_profiles,
            |k| launch.has_profile_failure(k),
            |w| launch.is_repo_workflow(w),
        )
    };
    for (profile, kind, expected_key, expected_agent) in [
        ("~r", "codex", "scout", "codex"),
        ("~rbase", "claude", "scout", "codex"),
        ("~rteam.lead", "codex", "scout", "codex"),
        ("ship~wlead", "codex", "scout", "codex"),
        ("~rplus", "codex", "~scout", "claude"),
    ] {
        let crate::harness::subagent_policy::SubagentCatalog::Available(rows) =
            cat_for(profile, kind)
        else {
            panic!("expected available catalog for {profile}");
        };
        let found = rows
            .iter()
            .find(|row| row.name == "scout")
            .unwrap_or_else(|| panic!("expected scout in catalog for {profile}, got: {rows:?}"));
        assert_eq!(found.key, expected_key, "wrong catalog key for {profile}");
        assert_eq!(
            found.agent.as_deref(),
            Some(expected_agent),
            "wrong catalog agent for {profile}"
        );
    }

    for (caller_profile, caller_kind, expected_spec, expected_agent) in [
        ("~r", "codex", "scout", "codex"),
        ("~rbase", "claude", "scout", "codex"),
        ("~rteam.lead", "codex", "scout", "codex"),
        ("ship~wlead", "codex", "scout", "codex"),
        ("~rplus", "codex", "~scout", "claude"),
    ] {
        let mut caller = crate::agents::AgentState::stub(
            caller_kind,
            "parent",
            crate::agents::AgentStatus::Running,
        );
        caller.profile = Some(caller_profile.to_owned());
        let referrer = crate::config::ProfileReferrer::for_caller(
            caller.profile.as_deref(),
            Some(caller.kind.as_str()),
            |workflow| launch.is_repo_workflow(workflow),
        );
        let resolved_spec = crate::harness::subagent_policy::admitted_request_spec(
            referrer,
            "scout",
            Some(&caller),
            &launch,
            &machine.agents.commands,
        )
        .unwrap_or_else(|| panic!("expected admitted_request_spec for {caller_profile}"));
        assert_eq!(
            resolved_spec.as_ref(),
            expected_spec,
            "wrong launch spec for {caller_profile}"
        );
        crate::harness::subagent_policy::check_allowed(
            &caller,
            &launch.profiles,
            &launch.subagent_profiles,
            resolved_spec.as_ref(),
        )
        .unwrap_or_else(|err| panic!("allow check failed for {caller_profile}: {err}"));
        let embedded = match crate::config::split_profile_key(resolved_spec.as_ref()) {
            crate::config::ProfileKey::Workflow { workflow, .. } => {
                crate::harness::plan::EmbeddedAdmission::Workflow(workflow)
            }
            crate::config::ProfileKey::Repo(_) => crate::harness::plan::EmbeddedAdmission::Any,
            crate::config::ProfileKey::Machine(_) => {
                crate::harness::plan::EmbeddedAdmission::Machine
            }
        };
        let plan = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Subagents,
            &machine.agents.commands,
            Some(resolved_spec.as_ref()),
            &crate::config::Selection::default(),
            embedded,
        )
        .unwrap_or_else(|err| panic!("launch plan failed for {caller_profile}: {err}"));
        let cell = plan.layout.agent_cells().next().expect("subagent cell");
        assert_eq!(
            cell.kind.as_str(),
            expected_agent,
            "wrong launched agent for {caller_profile}"
        );
    }

    let mut blocked =
        crate::agents::AgentState::stub("codex", "parent", crate::agents::AgentStatus::Running);
    blocked.profile = Some("~r".to_owned());
    let blocked_referrer = crate::config::ProfileReferrer::for_caller(
        blocked.profile.as_deref(),
        Some(blocked.kind.as_str()),
        |workflow| launch.is_repo_workflow(workflow),
    );
    assert!(
        crate::harness::subagent_policy::admitted_request_spec(
            blocked_referrer,
            "claude",
            Some(&blocked),
            &launch,
            &machine.agents.commands,
        )
        .is_none(),
        "unlisted subagent must not resolve as admitted"
    );
    let unallowed_spec = crate::config::qualify_profile_spec(
        blocked_referrer,
        ProfileScope::Subagents,
        "claude",
        &launch,
        &machine.agents.commands,
    );
    assert!(
        crate::harness::subagent_policy::check_allowed(
            &blocked,
            &launch.profiles,
            &launch.subagent_profiles,
            unallowed_spec.as_ref(),
        )
        .is_err(),
        "unlisted subagent must still be refused"
    );
}

#[test]
fn failed_repo_team_never_blocks_harness_kind_or_reserved_cell_word() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        outside.path(),
        "codex.md",
        "---\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: claude, owns: [Build]}\n---\nOutside.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/claude.md",
        "---\n: [broken\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/term.md",
        "---\n: [broken\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/claude-yolo.md",
        "---\n: [broken\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/claude-fast.md",
        "---\n: [broken\n---\n",
    );
    std::os::unix::fs::symlink(
        outside.path().join("codex.md"),
        project.path().join(".rimz/teams/codex.md"),
    )
    .unwrap();

    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        "[agents.teams.pi]\nlayout = \"claude\"\n",
    );

    assert!(
        !launch.project_definition_errors.is_empty(),
        "broken/refused/legacy repo teams must still surface diagnostics"
    );
    for spec in [
        "claude",
        "codex",
        "pi",
        "term",
        "claude-yolo",
        "claude-fast",
    ] {
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap_or_else(|err| panic!("failed repo team must not block `{spec}`: {err}"));
    }
}

#[test]
fn refused_repo_symlink_collides_with_regular_file_across_namespaces() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        home.path(),
        "agents/collide_a.md",
        "---\ndescription: Home collide_a\nharness: codex\n---\nHome.\n",
    );
    write_test_file(
        outside.path(),
        "escape.md",
        "---\ndescription: Outside\nharness: claude\n---\n",
    );

    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/subagents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();

    std::os::unix::fs::symlink(
        outside.path().join("escape.md"),
        project.path().join(".rimz/agents/collide_a.md"),
    )
    .unwrap();
    write_test_file(
        project.path(),
        ".rimz/subagents/collide_a.md",
        "---\ndescription: Repo subagent collide_a\nharness: claude\n---\nSub.\n",
    );

    write_test_file(
        project.path(),
        ".rimz/agents/collide_b.md",
        "---\ndescription: Repo agent collide_b\nharness: claude\n---\nAgent.\n",
    );
    std::os::unix::fs::symlink(
        outside.path().join("escape.md"),
        project.path().join(".rimz/subagents/collide_b.md"),
    )
    .unwrap();

    std::os::unix::fs::symlink(
        outside.path().join("escape.md"),
        project.path().join(".rimz/agents/collide_t.md"),
    )
    .unwrap();
    write_test_file(
        project.path(),
        ".rimz/teams/collide_t.md",
        "---\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: claude, owns: [Build]}\n---\nTeam.\n",
    );

    std::os::unix::fs::symlink(
        outside.path().join("escape.md"),
        project.path().join(".rimz/teams/collide_t2.md"),
    )
    .unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/collide_t2.md",
        "---\ndescription: Repo agent collide_t2\nharness: claude\n---\nAgent.\n",
    );

    let (_machine, launch) = load_trusted_project(home.path(), project.path(), "", "");

    assert!(
        !launch.subagent_profiles.0.contains_key("~collide_a"),
        "regular subagent must fail when agents/ has a refused symlink of the same name"
    );
    assert!(
        launch.subagent_profiles.failed("~collide_a").is_some(),
        "subagent collide_a must record failure"
    );
    assert!(
        !launch.profiles.0.contains_key("~collide_b"),
        "regular agent must fail when subagents/ has a refused symlink of the same name"
    );
    assert!(
        launch.profiles.failed("~collide_b").is_some(),
        "agent collide_b must record failure"
    );
    assert!(
        !launch.teams.0.contains_key("collide_t"),
        "regular team must fail when agents/ has a refused symlink of the same name"
    );
    assert!(
        !launch.profiles.0.contains_key("~collide_t2"),
        "regular agent must fail when teams/ has a refused symlink of the same name"
    );
    assert!(
        launch.profiles.failed("~collide_t2").is_some(),
        "agent collide_t2 must record failure"
    );
    assert_eq!(launch.profiles.0["collide_a"].agent, "codex");
}

#[test]
fn cross_namespace_repo_collision_reports_one_finding_per_collision() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        project.path(),
        ".rimz/agents/dup.md",
        "---\ndescription: Repo agent dup\nharness: claude\n---\nAgent dup.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/dup.md",
        "---\ndescription: Repo subagent dup\nharness: claude\n---\nSubagent dup.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/dup2.md",
        "---\ndescription: Repo agent dup2\nharness: claude\n---\nAgent dup2.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/dup2.md",
        "---\ndescription: Repo team dup2\nlayout: dev\nleader: dev\nstages: [Build]\nroles:\n  - {role: dev, profile: claude, owns: [Build]}\n---\nTeam dup2.\n",
    );

    let (_machine, launch) = load_trusted_project(home.path(), project.path(), "", "");
    let dup_errors: Vec<_> = launch
        .project_definition_errors()
        .iter()
        .filter(|err| err.message.contains("'dup'"))
        .collect();
    assert_eq!(
        dup_errors.len(),
        1,
        "agents/dup.md + subagents/dup.md must report one finding: {dup_errors:?}"
    );
    let dup2_errors: Vec<_> = launch
        .project_definition_errors()
        .iter()
        .filter(|err| err.message.contains("'dup2'"))
        .collect();
    assert_eq!(
        dup2_errors.len(),
        1,
        "agents/dup2.md + teams/dup2.md must report one finding: {dup2_errors:?}"
    );
    assert!(launch.profiles.failed("~dup").is_some());
    assert!(launch.subagent_profiles.failed("~dup").is_some());
    assert!(launch.profiles.failed("~dup2").is_some());
    assert!(launch.definition_failure_for("dup2").is_some());
}

#[test]
fn held_and_missing_repo_team_respects_cohort_tier_and_doorway_step_aside() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    seed_definition_home(home.path());
    write_test_file(
        home.path(),
        "agents/home_worker.md",
        "---\ndescription: Home worker\nharness: claude\n---\nHome worker.\n",
    );
    write_test_file(
        home.path(),
        "teams/crew.md",
        "---\ndescription: Home crew\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: home_worker\n    owns: [HomeStage]\n  - role: helper\n    profile: home_worker\n---\nHome crew.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\ndescription: Repo crew\nleader: helper\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: home_worker\n  - role: helper\n    profile: home_worker\n    owns: [RepoStage]\n---\nRepo crew.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/repo_only.md",
        "---\ndescription: Repo only\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: home_worker\n    owns: [RepoStage]\n---\nRepo only.\n",
    );

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let untrusted = load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert!(matches!(
        untrusted.block_untrusted_reference(
            ProfileScope::Agents,
            Some("crew"),
            &machine.agents.commands,
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.grant_command() == "rimz trust grant team:crew"
    ));
    assert!(matches!(
        untrusted.block_untrusted_reference(
            ProfileScope::Agents,
            Some("repo_only"),
            &machine.agents.commands,
        ),
        Err(EffectiveConfigErr::Held(ref refusal))
            if refusal.grant_command() == "rimz trust grant team:repo_only"
    ));

    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(project.path()),
            home.path(),
            "crew",
            [Some("crew.lead")],
        )
        .expect("home cohort must not be blocked by a held repo team namesake"),
        Some(super::TeamLeaderSeat::Role("lead".to_owned()))
    );

    let held_repo_err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(project.path()),
        home.path(),
        "crew",
        [Some("~crew.helper")],
    )
    .expect_err("repo cohort must refuse with trust message while its repo team is held");
    assert!(
        held_repo_err.contains("rimz trust grant team:crew"),
        "expected trust refusal for held repo cohort, got: {held_repo_err}"
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    std::fs::remove_file(project.path().join(".rimz/teams/crew.md")).unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(project.path()),
            home.path(),
            "crew",
            [Some("crew.lead")],
        )
        .expect("home cohort keeps home team after repo team removal"),
        Some(super::TeamLeaderSeat::Role("lead".to_owned()))
    );

    let missing_repo_err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(project.path()),
        home.path(),
        "crew",
        [Some("~crew.helper")],
    )
    .expect_err("repo cohort whose repo team is gone must not bind home namesake");
    assert!(
        missing_repo_err.contains("repository team `crew`"),
        "expected missing repository team error, got: {missing_repo_err}"
    );
}

#[test]
fn repo_team_claim_blocks_shadowed_home_seats_at_doorway_and_in_repo_layouts() {
    use crate::harness::plan::EmbeddedAdmission;
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/claude_dev.md",
        "---\ndescription: Claude dev\nharness: claude\n---\nClaude dev.\n",
    );
    write_test_file(
        home.path(),
        "teams/other.md",
        "---\ndescription: Home other\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: claude_dev\n    owns: [Work]\n  - role: helper\n    profile: claude_dev\n---\nHome other.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/other.md",
        "---\ndescription: Repo other\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: claude_dev\n    owns: [Work]\n  - role: reviewer\n    profile: claude_dev\n---\nRepo other.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/myteam.md",
        "---\ndescription: Repo myteam\nlayout: \"dev, other.helper\"\nleader: dev\nstages: [Work]\nroles:\n  - role: dev\n    profile: claude_dev\n    owns: [Work]\n---\nRepo myteam.\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    let machine = MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
        .expect("machine config");
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let effective = super::load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert_eq!(
        crate::config::qualify_profile_spec(
            crate::config::ProfileReferrer::Repo,
            ProfileScope::Agents,
            "other.helper",
            &effective,
            &machine.agents.commands,
        )
        .as_ref(),
        "~other.helper"
    );
    assert!(
        !effective.teams.0.contains_key("myteam"),
        "repo team layout referencing shadowed home seat other.helper must fail at load"
    );
    assert!(
        effective
            .project_definition_errors()
            .iter()
            .any(|err| err.to_string().contains("myteam")
                && err.to_string().contains("other.helper")),
        "expected load error for myteam/other.helper, got: {:?}",
        effective.project_definition_errors()
    );

    let single_err = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("other.helper"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("doorway other.helper must not fall through to home seat")
    .to_string();
    assert!(
        single_err.contains("has no role `helper`") && !single_err.contains("~other.helper"),
        "unexpected single-cell error: {single_err}"
    );

    let multi_err = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("claude, other.helper"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("multi-cell doorway spec with other.helper must not fall through to home seat")
    .to_string();
    assert!(
        multi_err.contains("other.helper") && !multi_err.contains("~other.helper"),
        "unexpected multi-cell error: {multi_err}"
    );

    let home_ok = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("claude, other.helper"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::Machine,
    )
    .expect("machine referrer must still reach home other.helper");
    assert_eq!(
        home_ok
            .layout
            .agent_cells()
            .nth(1)
            .and_then(|cell| cell.launch.profile.as_deref()),
        Some("other.helper")
    );

    write_test_file(
        project.path(),
        ".rimz/teams/other.md",
        "---\ndescription: Broken repo other\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: repo_ghost\n    owns: [Work]\n  - role: reviewer\n    profile: claude_dev\n---\nBroken repo other.\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let broken = super::load_with_roots(&machine, project.path(), home.path()).unwrap();

    assert!(
        !broken.teams.0.contains_key("myteam"),
        "repo team layout referencing seat of broken repo team other must fail at load"
    );
    let broken_single = crate::harness::plan::resolve_launch(
        &broken,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("other.helper"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("doorway other.helper must fail with broken repo team detail")
    .to_string();
    assert!(broken_single.contains("repo_ghost"), "{broken_single}");

    let broken_multi = crate::harness::plan::resolve_launch(
        &broken,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("claude, other.helper"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("multi-cell doorway other.helper must fail with broken repo team detail")
    .to_string();
    assert!(broken_multi.contains("repo_ghost"), "{broken_multi}");

    let broken_home_ok = crate::harness::plan::resolve_launch(
        &broken,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("other.helper"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::Machine,
    )
    .expect("machine referrer must still reach home other.helper when repo other is broken");
    assert_eq!(
        broken_home_ok
            .layout
            .agent_cells()
            .next()
            .and_then(|cell| cell.launch.profile.as_deref()),
        Some("other.helper")
    );
}

#[test]
fn repo_profile_claim_is_cross_namespace_at_both_doorways_and_catalog() {
    use crate::harness::plan::{EmbeddedAdmission, ResolveLaunchError};
    use crate::harness::spec::LayoutErr;
    use crate::harness::subagent_policy::{SubagentCatalog, catalog};

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        home.path(),
        "subagents/worker.md",
        "---\ndescription: Home subagent worker\nharness: claude\n---\nHome worker.\n",
    );
    write_test_file(
        home.path(),
        "agents/scout.md",
        "---\ndescription: Home agent scout\nharness: claude\n---\nHome scout.\n",
    );
    write_test_file(
        home.path(),
        "subagents/broken_a.md",
        "---\ndescription: Home subagent broken_a\nharness: claude\n---\nHome broken_a.\n",
    );
    write_test_file(
        home.path(),
        "agents/broken_s.md",
        "---\ndescription: Home agent broken_s\nharness: claude\n---\nHome broken_s.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Repo agent worker\nharness: codex\n---\nRepo worker.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/scout.md",
        "---\ndescription: Repo subagent scout\nharness: codex\n---\nRepo scout.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/broken_a.md",
        "---\ndescription: Broken repo agent\nextends: no_such_parent\n---\nBroken.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/broken_s.md",
        "---\ndescription: Broken repo subagent\nextends: no_such_parent\n---\nBroken.\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    let machine = MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
        .expect("machine config");
    let effective = super::load_with_roots(&machine, project.path(), home.path()).unwrap();

    let visible = match catalog(
        None,
        None,
        ProfileScope::Agents,
        &effective.profiles,
        &effective.subagent_profiles,
        |key| effective.has_profile_failure(key),
        |workflow| effective.is_repo_workflow(workflow),
    ) {
        SubagentCatalog::Available(rows) => rows.into_iter().map(|r| r.name).collect::<Vec<_>>(),
        other => panic!("expected available catalog, got {other:?}"),
    };
    assert!(!visible.iter().any(|name| name == "worker"), "{visible:?}");
    assert!(
        !visible.iter().any(|name| name == "broken_a"),
        "{visible:?}"
    );
    assert!(visible.iter().any(|name| name == "scout"), "{visible:?}");

    assert_eq!(
        crate::config::qualify_profile_spec(
            crate::config::ProfileReferrer::Repo,
            ProfileScope::Subagents,
            "worker",
            &effective,
            &machine.agents.commands,
        )
        .as_ref(),
        "~worker"
    );
    assert_eq!(
        crate::config::qualify_profile_spec(
            crate::config::ProfileReferrer::Repo,
            ProfileScope::Agents,
            "scout",
            &effective,
            &machine.agents.commands,
        )
        .as_ref(),
        "~scout"
    );

    let subagent_err = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Subagents,
        &machine.agents.commands,
        Some("worker"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("subagent doorway worker must give wrong-doorway refusal");
    assert!(
        matches!(
            subagent_err,
            ResolveLaunchError::Layout(LayoutErr::ProfileWrongDoorway {
                ref name,
                defined_in: "agents",
                expected_in: "subagents",
                ..
            }) if name == "worker"
        ),
        "unexpected subagent doorway error: {subagent_err}"
    );

    let flag_err = crate::harness::plan::check_subagent_profile_spec(
        &effective,
        &machine.agents.commands,
        Some("worker"),
        EmbeddedAdmission::None,
    )
    .expect_err("--subagent-profile worker must refuse as defined only in agents/")
    .to_string();
    assert!(flag_err.contains("defined only in agents/"), "{flag_err}");

    let agent_err = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("scout"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("agent doorway scout must give wrong-doorway refusal");
    assert!(
        matches!(
            agent_err,
            ResolveLaunchError::Layout(LayoutErr::ProfileWrongDoorway {
                ref name,
                defined_in: "subagents",
                expected_in: "agents",
                ..
            }) if name == "scout"
        ),
        "unexpected agent doorway error: {agent_err}"
    );

    let broken_sub_err = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Subagents,
        &machine.agents.commands,
        Some("broken_a"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("broken repo agent must block home subagent namesake at subagent doorway")
    .to_string();
    assert!(
        broken_sub_err.contains("no_such_parent"),
        "{broken_sub_err}"
    );

    let broken_agent_err = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("broken_s"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("broken repo subagent must block home agent namesake at agent doorway")
    .to_string();
    assert!(
        broken_agent_err.contains("no_such_parent"),
        "{broken_agent_err}"
    );

    let home_sub = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Subagents,
        &machine.agents.commands,
        Some("worker"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::Machine,
    )
    .expect("machine referrer must still reach home subagent worker");
    assert_eq!(
        home_sub
            .layout
            .agent_cells()
            .next()
            .and_then(|cell| cell.launch.profile.as_deref()),
        Some("worker")
    );

    let home_agent = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("scout"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::Machine,
    )
    .expect("machine referrer must still reach home agent scout");
    assert_eq!(
        home_agent
            .layout
            .agent_cells()
            .next()
            .and_then(|cell| cell.launch.profile.as_deref()),
        Some("scout")
    );
}

#[test]
fn repo_team_invalid_role_handle_fails_only_its_team_and_keeps_home_launches_working() {
    use crate::harness::plan::EmbeddedAdmission;

    for (label, handle) in [("parens", "qa(test)"), ("plus", "qa+test")] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        seed_definition_home(config.path());
        write_test_file(
            config.path(),
            "agents/home-worker.md",
            "---\ndescription: Home worker\nharness: claude\n---\nHome body.\n",
        );
        write_test_file(
            config.path(),
            "teams/home_bad.md",
            &format!(
                "---\nstages: [Build]\nroles:\n  - profile: home-worker\n    role: lead\n    owns: [Build]\n  - profile: home-worker\n    role: \"{handle}\"\n---\nPipeline for @lead.\n"
            ),
        );
        write_test_file(
            project.path(),
            ".rimz/teams/crew.md",
            &format!(
                "---\nstages: [Build]\nroles:\n  - profile: home-worker\n    role: lead\n    owns: [Build]\n  - profile: home-worker\n    role: \"{handle}\"\n---\nPipeline for @lead.\n"
            ),
        );
        let (machine, effective) = load_trusted_project(config.path(), project.path(), "", "");
        assert!(
            !effective.teams.0.contains_key("crew"),
            "{label}: repo team with invalid role handle must fail"
        );
        assert!(
            !effective.machine_teams.0.contains_key("home_bad"),
            "{label}: home team with invalid role handle must fail"
        );
        assert!(
            !effective
                .profiles
                .0
                .keys()
                .any(|key| key.starts_with("~crew.") || key.starts_with("home_bad.")),
            "{label}: invalid team seats must not enter profiles: {:?}",
            effective.profiles.0.keys().collect::<Vec<_>>()
        );
        assert!(
            effective
                .project_definition_errors()
                .iter()
                .any(|err| err.path.ends_with("crew.md") && err.message.contains("invalid role")),
            "{label}: expected repo team error, got {:?}",
            effective.project_definition_errors()
        );
        let resolved = crate::harness::plan::resolve_launch(
            &effective,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some("home-worker"),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .unwrap_or_else(|err| panic!("{label}: home launch must succeed: {err}"));
        assert_eq!(
            resolved
                .layout
                .agent_cells()
                .next()
                .and_then(|cell| cell.launch.profile.as_deref()),
            Some("home-worker")
        );
    }
}

#[test]
fn repo_team_dotted_role_handle_fails_while_home_team_dotted_handle_loads() {
    use crate::harness::plan::EmbeddedAdmission;

    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    write_test_file(
        config.path(),
        "agents/home-worker.md",
        "---\ndescription: Home worker\nharness: claude\n---\nHome body.\n",
    );
    write_test_file(
        config.path(),
        "teams/home_dot.md",
        "---\nstages: [Build]\nroles:\n  - profile: home-worker\n    role: qa.eu\n    owns: [Build]\n---\nPipeline.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nstages: [Build]\nroles:\n  - profile: home-worker\n    role: qa.eu\n    owns: [Build]\n---\nPipeline.\n",
    );
    let (machine, effective) = load_trusted_project(config.path(), project.path(), "", "");
    assert!(
        !effective.teams.0.contains_key("crew"),
        "repo team with dotted role handle must fail"
    );
    assert!(
        !effective.profiles.0.contains_key("~crew.qa.eu"),
        "dotted repo seat must not enter effective profiles"
    );
    assert!(
        effective
            .project_definition_errors()
            .iter()
            .any(|err| err.path.ends_with("crew.md") && err.message.contains("qa.eu")),
        "expected repo team error mentioning qa.eu, got {:?}",
        effective.project_definition_errors()
    );
    assert!(
        effective.machine_teams.0.contains_key("home_dot"),
        "home team with dotted role handle must keep loading as on trunk"
    );
    assert!(
        effective.profiles.0.contains_key("home_dot.qa.eu"),
        "home team dotted seat must remain present"
    );
    crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("home-worker"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("home agent must still launch");
}

#[test]
fn repo_team_name_colliding_with_repo_profile_fast_variant_is_refused() {
    use crate::harness::plan::EmbeddedAdmission;

    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    write_test_file(
        config.path(),
        "agents/homeonly.md",
        "---\ndescription: Home only\nharness: claude\n---\nHome body.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/writer.md",
        "---\ndescription: Repo writer\nharness: claude\n---\nWriter body.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/scout.md",
        "---\ndescription: Repo scout\nharness: claude\n---\nScout body.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/writer-fast.md",
        "---\nstages: [Build]\nroles:\n  - profile: writer\n    role: lead\n    owns: [Build]\n---\nPipeline for @lead.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/scout-fast.md",
        "---\nstages: [Build]\nroles:\n  - profile: writer\n    role: lead\n    owns: [Build]\n---\nPipeline for @lead.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/homeonly-fast.md",
        "---\nstages: [Build]\nroles:\n  - profile: homeonly\n    role: lead\n    owns: [Build]\n---\nPipeline for @lead.\n",
    );
    let (machine, effective) = load_trusted_project(config.path(), project.path(), "", "");
    assert!(
        !effective.teams.0.contains_key("writer-fast"),
        "repo team writer-fast must not load beside repo agent writer"
    );
    assert!(
        !effective.teams.0.contains_key("scout-fast"),
        "repo team scout-fast must not load beside repo subagent scout"
    );
    assert!(
        effective.teams.0.contains_key("homeonly-fast"),
        "home agent homeonly must not block repo team homeonly-fast"
    );
    assert!(
        effective
            .project_definition_errors()
            .iter()
            .any(|err| err.path.ends_with("writer-fast.md") && err.message.contains("writer-fast")),
        "expected writer-fast reserved error, got {:?}",
        effective.project_definition_errors()
    );
    assert!(
        effective
            .project_definition_errors()
            .iter()
            .any(|err| err.path.ends_with("scout-fast.md") && err.message.contains("scout-fast")),
        "expected scout-fast reserved error, got {:?}",
        effective.project_definition_errors()
    );
    let resolved = crate::harness::plan::resolve_launch(
        &effective,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("writer-fast"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("writer-fast must resolve to repo writer in fast mode");
    let cell = resolved.layout.agent_cells().next().expect("agent cell");
    assert_eq!(cell.launch.profile.as_deref(), Some("~writer"));
    assert_eq!(cell.launch.fast, Some(true));
}

#[test]
fn repo_team_seating_home_profile_resolves_profile_traits_in_machine_scope() {
    use crate::config::PromptSource;

    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    write_test_file(config.path(), "traits/style.md", "HOME STYLE");
    write_test_file(config.path(), "traits/extra.md", "HOME EXTRA");
    write_test_file(config.path(), "traits/team-note.md", "HOME TEAM NOTE");
    write_test_file(config.path(), "traits/only-home.md", "ONLY HOME");
    write_test_file(
        config.path(),
        "agents/coder.md",
        "---\ndescription: Home coder\nharness: claude\ntraits: [style]\n---\n${traits}\n\nCoder body.\n",
    );
    write_test_file(
        config.path(),
        "agents/shared.md",
        "---\ndescription: Home shared\nharness: claude\ntraits: [style, only-home]\n---\n${traits}\n\nShared body.\n",
    );
    write_test_file(project.path(), ".rimz/traits/style.md", "REPO STYLE");
    write_test_file(project.path(), ".rimz/traits/extra.md", "REPO EXTRA");
    write_test_file(
        project.path(),
        ".rimz/traits/team-note.md",
        "REPO TEAM NOTE",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/repo-coder.md",
        "---\ndescription: Repo coder\nharness: claude\ntraits: [style]\n---\n${traits}\n\nRepo coder body.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nstages: [Build]\ntraits: [team-note]\nroles:\n  - profile: coder\n    role: coder\n    traits: [extra]\n    owns: [Build]\n  - profile: shared\n    role: both\n    traits: [style, only-home]\n  - profile: repo-coder\n    role: repo-coder\n---\nPipeline for @coder.\n",
    );

    let (_, effective) = load_trusted_project(config.path(), project.path(), "", "");
    let prompt_text = |key: &str| {
        effective
            .profiles
            .0
            .get(key)
            .unwrap_or_else(|| panic!("missing profile {key}"))
            .append_system_prompt_files
            .iter()
            .filter_map(|source| match source {
                PromptSource::Text { text, .. } => Some(text.as_str()),
                PromptSource::File(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n---\n")
    };

    let coder_prompt = prompt_text("~crew.coder");
    assert!(
        coder_prompt.contains("HOME STYLE"),
        "home profile trait in repo team seat must resolve in machine scope: {coder_prompt}"
    );
    assert!(
        !coder_prompt.contains("REPO STYLE"),
        "home profile trait in repo team seat must not pick repo trait: {coder_prompt}"
    );
    assert!(
        coder_prompt.contains("REPO EXTRA") && !coder_prompt.contains("HOME EXTRA"),
        "repo role trait must resolve repo first: {coder_prompt}"
    );
    assert!(
        coder_prompt.contains("REPO TEAM NOTE") && !coder_prompt.contains("HOME TEAM NOTE"),
        "repo team trait must resolve repo first: {coder_prompt}"
    );

    let both_prompt = prompt_text("~crew.both");
    assert!(
        both_prompt.contains("HOME STYLE") && both_prompt.contains("REPO STYLE"),
        "home profile trait and repo role trait of the same name must both render when distinct: {both_prompt}"
    );
    assert_eq!(
        both_prompt.matches("ONLY HOME").count(),
        1,
        "shared fallback trait pointing to the same home file must deduplicate: {both_prompt}"
    );

    let repo_coder_prompt = prompt_text("~crew.repo-coder");
    assert!(
        repo_coder_prompt.contains("REPO STYLE") && !repo_coder_prompt.contains("HOME STYLE"),
        "repo profile seated in repo team must keep resolving its own traits repo first: {repo_coder_prompt}"
    );
    assert!(
        repo_coder_prompt.contains("REPO TEAM NOTE"),
        "repo team trait must apply to repo profile seat too: {repo_coder_prompt}"
    );

    #[cfg(unix)]
    {
        let project_esc = tempdir().unwrap();
        let config_esc = tempdir().unwrap();
        let outside = tempdir().unwrap();
        seed_definition_home(config_esc.path());
        write_test_file(outside.path(), "leak.md", "OUTSIDE");
        write_test_file(config_esc.path(), "traits/style.md", "HOME STYLE");
        write_test_file(
            config_esc.path(),
            "agents/coder.md",
            "---\ndescription: Home coder\nharness: claude\ntraits: [style]\n---\n${traits}\n\nCoder body.\n",
        );
        std::fs::create_dir_all(project_esc.path().join(".rimz/traits")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("leak.md"),
            project_esc.path().join(".rimz/traits/style.md"),
        )
        .unwrap();
        write_test_file(
            project_esc.path(),
            ".rimz/teams/crew.md",
            "---\nstages: [Build]\nroles:\n  - profile: coder\n    role: coder\n    owns: [Build]\n---\nPipeline for @coder.\n",
        );
        let (_, effective_esc) =
            load_trusted_project(config_esc.path(), project_esc.path(), "", "");
        assert!(
            effective_esc.teams.0.contains_key("crew"),
            "refused repo trait of the same name must not break a repo team seating a home profile: {:?}",
            effective_esc.project_definition_errors()
        );
        let esc_prompt: String = effective_esc.profiles.0["~crew.coder"]
            .append_system_prompt_files
            .iter()
            .filter_map(|source| match source {
                PromptSource::Text { text, .. } => Some(text.as_str()),
                PromptSource::File(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n---\n");
        assert!(
            esc_prompt.contains("HOME STYLE"),
            "home profile seat must still render home trait despite refused repo symlink: {esc_prompt}"
        );
    }
}

#[test]
fn repo_team_role_plus_subagent_respells_repo_subagent_and_keeps_inherited_list() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    write_test_file(
        config.path(),
        "subagents/existing.md",
        "---\ndescription: Existing subagent\nharness: claude\n---\nExisting.\n",
    );
    write_test_file(
        config.path(),
        "agents/coder.md",
        "---\ndescription: Home coder\nharness: claude\nsubagents: [existing]\n---\nCoder body.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/scout.md",
        "---\ndescription: Repo scout\nharness: claude\n---\nScout.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nstages: [Build]\nroles:\n  - profile: coder\n    role: coder\n    subagents: [+scout]\n    owns: [Build]\n---\nPipeline for @coder.\n",
    );

    let (_, effective) = load_trusted_project(config.path(), project.path(), "", "");
    assert!(
        effective.project_definition_errors().is_empty(),
        "unexpected project definition errors: {:?}",
        effective.project_definition_errors()
    );
    assert_eq!(
        effective
            .profiles
            .0
            .get("~crew.coder")
            .expect("missing ~crew.coder")
            .subagents,
        Some(vec!["existing".to_owned(), "~scout".to_owned()])
    );
}

#[test]
fn repo_env_reminder_is_ignored_even_when_trusted() {
    for (machine_value, raw_value) in [
        (false, "true"),
        (true, "false"),
        (true, "\"yes\""),
        (false, "42"),
    ] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        let machine = AgentsConfig {
            env_reminder: machine_value,
            ..Default::default()
        };
        write_project_config(&project, &format!("[agents]\nenv-reminder = {raw_value}\n"));
        crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
        assert_eq!(
            load(&machine, project.path(), config.path())
                .unwrap()
                .env_reminder,
            machine_value,
            "machine={machine_value} raw={raw_value}"
        );
    }
}

#[test]
fn machine_only_and_removed_top_level_keys_do_not_fail_effective_load() {
    let text = "[tiers]\nsenior = ['claude']\n\
                [models.codex]\nsol = { id = 'gpt-6.1-sol' }\n\
                [lsp]\nreserve-percent = 20\nreserve-min = '2G'\nidle-timeout = '1m'\n\
                recycle-factor = 1\nrecycle-min = '0'\n\
                [[layout.initial_panes]]\ncommand = '$SHELL'\n\
                [agents]\ngit-reminder = false\nmax-launch-depth = 2\n";
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(&project, text);
    load(&AgentsConfig::default(), project.path(), config.path()).expect("untrusted load");
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    load(&AgentsConfig::default(), project.path(), config.path()).expect("trusted load");
}

#[test]
fn bad_project_task_rows_refuse_alone_and_strip_machine_state_keys() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &project,
        r#"
[tasks]
non_table = 5

[tasks.good]
args = ["true"]
timeout = "1m"
cron = "0 * * * *"
root = 123
dir = 9
wait = "bad"
wait-meta = 2
deadline = "not-a-date"
expires = 5
watch = 3
loop-task = 4
booked-by = "bad"

[tasks."bad name"]
args = ["true"]
timeout = "1m"
cron = "0 * * * *"

[tasks.one_shot]
args = ["true"]
timeout = "1m"
fire-at = "2030-01-01T00:00:00Z"

[tasks.non_repeat_when]
args = ["true"]
timeout = "1m"
when = ["pr=open"]

[tasks.bad_cron]
args = ["true"]
timeout = "1m"
cron = "soon"

[tasks.for_without_when]
args = ["true"]
timeout = "1m"
cron = "0 * * * *"
for = "5m"

[tasks.zero_hold]
args = ["true"]
timeout = "1m"
when = ["pr=open"]
repeat = true
for = "0s"

[tasks.window_no_provider]
args = ["true"]
timeout = "1m"
when = ["window.5h.left>=40"]
repeat = true

[tasks.bad_cron_type]
args = ["true"]
timeout = "1m"
cron = 5

[tasks.no_timeout]
args = ["true"]
cron = "0 * * * *"

[tasks.no_target]
kind = "agent"
cron = "0 * * * *"

[tasks.shell_target]
args = ["true"]
timeout = "1m"
target = "worker"
cron = "0 * * * *"
"#,
    );

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks load");
    let good = &loaded.tasks.0["good"];
    assert_eq!(good.refused, None);
    assert_eq!(good.root, project.path());
    assert!(good.dir.is_none());
    assert!(good.wait.is_none());
    assert!(good.wait_meta.is_none());
    assert!(good.deadline.is_none());
    assert!(good.expires.is_none());
    assert!(good.watch.is_none());
    assert!(good.loop_task.is_none());
    assert!(good.booked_by.is_empty());

    for (name, needle) in [
        ("non_table", "expected"),
        ("bad name", "name"),
        (
            "one_shot",
            "a repository cannot delete its own one-shot row",
        ),
        (
            "non_repeat_when",
            "a repository cannot delete its own one-shot row",
        ),
        ("bad_cron", "soon"),
        ("for_without_when", "for"),
        ("zero_hold", "0s"),
        ("window_no_provider", "provider"),
        ("bad_cron_type", "expected"),
        ("no_timeout", "timeout"),
        ("no_target", "target"),
        ("shell_target", "target"),
    ] {
        let entry = loaded
            .tasks
            .0
            .get(name)
            .unwrap_or_else(|| panic!("missing task {name}"));
        let refused = entry
            .refused
            .as_ref()
            .unwrap_or_else(|| panic!("task {name} should be refused"));
        assert!(
            refused.detail.to_lowercase().contains(needle),
            "task {name} detail {:?} missing {needle:?}",
            refused.detail
        );
    }
}

#[cfg(unix)]
#[test]
fn unreadable_repo_definition_file_keeps_home_and_sibling_profiles_working() {
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(
        home.path(),
        "agents/local.md",
        "---\ndescription: Local\nharness: codex\n---\nLocal.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/good.md",
        "---\ndescription: Good\nharness: claude\n---\nGood.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/locked.md",
        "---\ndescription: Locked\nharness: claude\n---\nLocked.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/traits/locked_trait.md",
        "Locked trait.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/workflow.js",
        "export default () => 'ship';\n",
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    let ship_dir = project.path().join(".rimz/workflows/ship");
    let ship_script = ship_dir.join("workflow.js");
    std::fs::remove_file(&ship_script).unwrap();
    symlink("workflow.js", &ship_script).unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();

    let loaded = load_with_roots(&machine, project.path(), home.path())
        .expect("effective load must succeed with unreadable repo workflow");
    assert!(loaded.profiles.0.contains_key("local"));
    assert!(loaded.profiles.0.contains_key("~good"));
    assert_eq!(
        loaded.held_workflow("ship").map(|refusal| refusal.state()),
        Some(crate::trust::ItemState::Unreadable)
    );
    assert_eq!(loaded.unreadable_repo_files().len(), 1);
    assert!(
        loaded
            .unreadable_repo_files()
            .iter()
            .any(|file| file.path == ship_dir && file.workflow.as_deref() == Some("ship"))
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let trusted = load_with_roots(&machine, project.path(), home.path())
        .expect("effective load must succeed after grant-all with unreadable repo workflow");
    assert!(trusted.profiles.0.contains_key("local"));
    assert!(trusted.profiles.0.contains_key("~good"));
    assert_eq!(trusted.unreadable_repo_files().len(), 1);

    let locked = project.path().join(".rimz/agents/locked.md");
    let locked_trait = project.path().join(".rimz/traits/locked_trait.md");
    let repo_items = BTreeMap::from([
        (
            crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "good"),
            crate::trust::RepoItemStatus::Granted,
        ),
        (
            crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "locked"),
            crate::trust::RepoItemStatus::Held(crate::trust::HeldItemRefusal::direct(
                crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "locked"),
                crate::trust::ItemState::Unreadable,
                Some("permission denied".to_owned()),
                Some(project.path().to_path_buf()),
            )),
        ),
        (
            crate::trust::ItemId::new(crate::trust::ItemKind::Trait, "locked_trait"),
            crate::trust::RepoItemStatus::Held(crate::trust::HeldItemRefusal::direct(
                crate::trust::ItemId::new(crate::trust::ItemKind::Trait, "locked_trait"),
                crate::trust::ItemState::Unreadable,
                Some("permission denied".to_owned()),
                Some(project.path().to_path_buf()),
            )),
        ),
    ]);
    let config_path = project.path().join(".rimz/config.toml");
    let empty_toml = std::collections::BTreeSet::new();
    let empty_unreadable_texts = std::collections::BTreeMap::new();
    let resolved = crate::config::definitions::resolve_repo_definitions(
        crate::config::definitions::RepoDefinitionsInput {
            project_root: project.path(),
            config_root: home.path(),
            config_path: &config_path,
            contexts: &machine.definition_contexts,
            machine_subagent_profiles: &machine.subagents.profiles,
            commands: &machine.agents.commands,
            old_toml_agents: &empty_toml,
            old_toml_subagents: &empty_toml,
            old_toml_teams: &empty_toml,
            repo_items: &repo_items,
            unreadable_granted_names: &empty_unreadable_texts,
        },
        |_| None,
    );
    assert!(resolved.agents.contains_key("~good"));
    assert!(!resolved.agents.contains_key("~locked"));
    let locked_refusal = resolved
        .held_agents
        .get("~locked")
        .expect("unreadable repo profile must be held by name");
    assert_eq!(locked_refusal.state(), crate::trust::ItemState::Unreadable);
    assert!(
        locked_refusal.to_string().contains("permission denied"),
        "{locked_refusal}"
    );
    assert!(
        resolved.errors.iter().any(|err| err.path == locked),
        "{:?}",
        resolved.errors
    );
    assert!(
        resolved.errors.iter().any(|err| err.path == locked_trait),
        "{:?}",
        resolved.errors
    );
}

#[test]
fn conflicting_pack_team_claims_mark_team_failed_for_effective_and_launch_lookups() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/worker.md",
        "---\ndescription: Worker\nharness: claude\n---\nWorker.\n",
    );

    let alpha = tempdir().unwrap();
    write_test_file(
        alpha.path(),
        "rimz-packs.toml",
        "[[pack]]\nname = \"alpha\"\ndescription = \"Alpha\"\npath = \".\"\n",
    );
    let team_md =
        "---\ndescription: Pair\nroles:\n  - profile: worker\n    role: lead\n---\nTeam.\n";
    write_test_file(alpha.path(), "teams/pair.md", team_md);
    write_test_file(alpha.path(), "teams/claude.md", team_md);
    write_test_file(alpha.path(), "teams/worker-fast.md", team_md);
    write_test_file(alpha.path(), "teams/mixed.md", team_md);
    crate::packs::install(home.path(), alpha.path()).unwrap();

    let beta = tempdir().unwrap();
    write_test_file(
        beta.path(),
        "rimz-packs.toml",
        "[[pack]]\nname = \"beta\"\ndescription = \"Beta\"\npath = \".\"\n",
    );
    write_test_file(beta.path(), "teams/pair.md", team_md);
    write_test_file(beta.path(), "teams/claude.md", team_md);
    write_test_file(beta.path(), "teams/worker-fast.md", team_md);
    write_test_file(
        beta.path(),
        "agents/mixed.md",
        "---\ndescription: Mixed\nharness: claude\n---\nMixed.\n",
    );
    crate::packs::install(home.path(), beta.path()).unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let effective = load_with_roots(&machine, project.path(), home.path()).unwrap();

    for name in ["pair", "mixed"] {
        assert!(
            matches!(
                load_effective_team_with_roots(
                    &machine,
                    None,
                    home.path(),
                    name,
                    std::iter::empty()
                ),
                Err(EffectiveConfigErr::FailedDefinition(_))
            ),
            "expected FailedDefinition for conflicting pack team `{name}`"
        );
        assert!(
            matches!(
                effective.block_failed_team_with_repo(name, false),
                Err(EffectiveConfigErr::FailedDefinition(_))
            ),
            "expected launch to block conflicting pack team `{name}`"
        );
    }

    for reserved in ["claude", "worker-fast"] {
        assert!(
            load_effective_team_with_roots(
                &machine,
                None,
                home.path(),
                reserved,
                std::iter::empty()
            )
            .unwrap()
            .is_none(),
            "expected Ok(None) for reserved conflicting pack team `{reserved}`"
        );
        assert!(
            effective
                .block_failed_team_with_repo(reserved, false)
                .is_ok(),
            "expected reserved conflicting pack team `{reserved}` to stay out of failed_teams"
        );
    }
}

#[test]
fn definition_source_equality_compares_failed_subagents() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Worker\nharness: pi\n---\nWork.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/broken.md",
        "---\ndescription: Broken\nextends: missing_one\n---\nBroken.\n",
    );
    let (_, first) = load_trusted_project(home.path(), project.path(), "", "");

    write_test_file(
        project.path(),
        ".rimz/subagents/broken.md",
        "---\ndescription: Broken\nextends: missing_two\n---\nBroken.\n",
    );
    let (_, second) = load_trusted_project(home.path(), project.path(), "", "");
    let (_, third) = load_trusted_project(home.path(), project.path(), "", "");

    let first_worker = first.profiles.0.get("~worker").expect("first ~worker");
    let second_worker = second.profiles.0.get("~worker").expect("second ~worker");
    let third_worker = third.profiles.0.get("~worker").expect("third ~worker");
    assert_ne!(first_worker.definition, second_worker.definition);
    assert_ne!(first_worker, second_worker);
    assert_eq!(second_worker.definition, third_worker.definition);
    assert_eq!(second_worker, third_worker);
}

#[test]
fn profile_scope_for_launch_prefers_recorded_doorway_over_child_default() {
    let cases = [
        (Some(ProfileScope::Agents), false, ProfileScope::Agents),
        (Some(ProfileScope::Agents), true, ProfileScope::Agents),
        (
            Some(ProfileScope::Subagents),
            false,
            ProfileScope::Subagents,
        ),
        (Some(ProfileScope::Subagents), true, ProfileScope::Subagents),
        (None, false, ProfileScope::Agents),
        (None, true, ProfileScope::Subagents),
    ];
    for (recorded, child, expected) in cases {
        assert_eq!(
            ProfileScope::for_launch(recorded, child),
            expected,
            "recorded={recorded:?}, child={child}: recorded doorway must beat child default"
        );
    }
}

#[test]
fn profile_scope_resolve_launch_keeps_failed_subagent_from_falling_back_to_agents() {
    let mut profiles = ProfilesConfig::default();
    profiles.0.insert(
        "shared".into(),
        Profile {
            agent: "claude".into(),
            ..Default::default()
        },
    );
    profiles.0.insert(
        "agents_only".into(),
        Profile {
            agent: "claude".into(),
            ..Default::default()
        },
    );
    let mut subagent_profiles = ProfilesConfig::default();
    subagent_profiles.0.insert(
        "sub_ok".into(),
        Profile {
            agent: "codex".into(),
            ..Default::default()
        },
    );
    subagent_profiles.set_failed_rows(BTreeMap::from([(
        "shared".into(),
        "/subagents/shared.md: invalid frontmatter".into(),
    )]));

    let (shared_scope, shared_table) =
        ProfileScope::Subagents.resolve_launch(Some("shared"), &profiles, &subagent_profiles);
    assert_eq!(
        shared_scope,
        ProfileScope::Subagents,
        "failed subagent definition must not fall through to a same-named agents profile"
    );
    assert!(
        std::ptr::eq(shared_table, &subagent_profiles),
        "failed subagent definition must stay on subagent_profiles"
    );

    let (agents_only_scope, agents_only_table) =
        ProfileScope::Subagents.resolve_launch(Some("agents_only"), &profiles, &subagent_profiles);
    assert_eq!(
        agents_only_scope,
        ProfileScope::Agents,
        "agents-only profile must resolve on the agents table"
    );
    assert!(
        std::ptr::eq(agents_only_table, &profiles),
        "agents-only profile must return the agents table"
    );

    let (sub_ok_scope, sub_ok_table) =
        ProfileScope::Subagents.resolve_launch(Some("sub_ok"), &profiles, &subagent_profiles);
    assert_eq!(sub_ok_scope, ProfileScope::Subagents);
    assert!(std::ptr::eq(sub_ok_table, &subagent_profiles));

    let (agents_scope, agents_table) =
        ProfileScope::Agents.resolve_launch(Some("sub_ok"), &profiles, &subagent_profiles);
    assert_eq!(agents_scope, ProfileScope::Agents);
    assert!(std::ptr::eq(agents_table, &profiles));

    let (none_scope, none_table) =
        ProfileScope::Subagents.resolve_launch(None, &profiles, &subagent_profiles);
    assert_eq!(none_scope, ProfileScope::Subagents);
    assert!(std::ptr::eq(none_table, &subagent_profiles));
}

#[test]
fn load_with_roots_isolates_malformed_project_config_through_trust_before_and_after_grant() {
    let malformed = "[profiles.planner]\nharness = \"claude\"\nharness = \"codex\"\n";

    let untrusted_project = tempdir().expect("untrusted project");
    let untrusted_home = tempdir().expect("untrusted home");
    write_project_config(&untrusted_project, malformed);
    let untrusted = load_with_roots(
        &MachineConfig::default(),
        untrusted_project.path(),
        untrusted_home.path(),
    )
    .expect("malformed untrusted project config must stay isolated from home launches");
    assert!(
        untrusted.lsp_config_unreadable.is_some(),
        "malformed untrusted project config must mark lsp_config_unreadable"
    );
    assert!(
        untrusted
            .unreadable_repo_files()
            .iter()
            .any(|file| file.path == untrusted_project.path().join(".rimz/config.toml")),
        "malformed untrusted project config must record .rimz/config.toml in unreadable_repo_files, got {:?}",
        untrusted.unreadable_repo_files()
    );

    let trusted_project = tempdir().expect("trusted project");
    let trusted_home = tempdir().expect("trusted home");
    write_project_config(
        &trusted_project,
        "[lsp.servers.ra]\ncommand = [\"rust-analyzer\"]\nextensions = [\"rs\"]\nroot-markers = [\"Cargo.toml\"]\n",
    );
    trust::grant_with_roots(trusted_project.path(), trusted_home.path())
        .expect("grant initial project trust");
    write_project_config(&trusted_project, malformed);
    let trusted = load_with_roots(
        &MachineConfig::default(),
        trusted_project.path(),
        trusted_home.path(),
    )
    .expect("malformed previously-trusted project config must stay isolated from home launches");
    assert!(
        trusted.lsp_config_unreadable.is_some(),
        "malformed previously-trusted project config must mark lsp_config_unreadable"
    );
    assert!(
        !trusted.lsp_servers.contains_key("ra"),
        "malformed previously-trusted project config must not admit stale LSP servers"
    );
    assert!(
        trusted
            .unreadable_repo_files()
            .iter()
            .any(|file| file.path == trusted_project.path().join(".rimz/config.toml")),
        "malformed previously-trusted project config must record .rimz/config.toml in unreadable_repo_files, got {:?}",
        trusted.unreadable_repo_files()
    );
}

#[test]
fn block_failed_row_orders_scope_table_ahead_of_machine_failure_and_wrong_doorway() {
    let project = tempdir().expect("project");
    let mut launch = load_with_roots(
        &MachineConfig::default(),
        project.path(),
        &project.path().join("empty-home"),
    )
    .expect("empty launch");

    let profile = || Profile {
        agent: "claude".into(),
        ..Default::default()
    };

    launch.profiles.0.insert("shadowed".into(), profile());
    launch
        .failed_definitions
        .insert("shadowed".into(), "machine-shadowed".into());
    launch
        .failed_definitions
        .insert("scope_fail".into(), "machine-scope-fail".into());
    launch
        .failed_definitions
        .insert("machine_beats_other".into(), "machine-agents-fail".into());
    launch
        .failed_trees
        .insert("machine_beats_other".into(), ProfileScope::Agents);
    launch
        .failed_definitions
        .insert("other_row_wins".into(), "other-machine-fail".into());
    launch
        .failed_trees
        .insert("other_row_wins".into(), ProfileScope::Subagents);
    launch.failed_definitions.insert(
        "other_machine_only".into(),
        "other-tree-machine-fail".into(),
    );
    launch
        .failed_trees
        .insert("other_machine_only".into(), ProfileScope::Subagents);
    launch
        .failed_definitions
        .insert("other_healthy".into(), "other-machine-shadowed".into());
    launch
        .failed_trees
        .insert("other_healthy".into(), ProfileScope::Subagents);

    launch.profiles.0.insert("~repo_first".into(), profile());
    launch
        .profiles
        .0
        .insert("repo_fail_first".into(), profile());
    launch.profiles.set_failed_rows(BTreeMap::from([
        ("scope_fail".into(), "scope-row-fail".into()),
        ("repo_first".into(), "machine-row-fail".into()),
        ("~repo_fail_first".into(), "repo-row-fail".into()),
    ]));

    launch
        .subagent_profiles
        .0
        .insert("other_healthy".into(), profile());
    launch.subagent_profiles.set_failed_rows(BTreeMap::from([
        ("shadowed".into(), "sub-shadowed".into()),
        ("scope_fail".into(), "other-row-fail".into()),
        ("machine_beats_other".into(), "other-subagent-fail".into()),
        ("other_row_wins".into(), "other-row-detail".into()),
        ("team_takes_name".into(), "sub-masked-by-team".into()),
    ]));

    launch.teams.0.insert(
        "team_takes_name".into(),
        Team {
            roles: vec![role("worker", "claude")],
            ..Team::default()
        },
    );

    let check = |scope, name, include_repo| {
        launch
            .block_failed_reference_with_repo(scope, Some(name), include_repo)
            .err()
            .map(|error| error.to_string())
    };

    assert_eq!(
        check(ProfileScope::Agents, "shadowed", true),
        None,
        "healthy row in the launch scope must end lookup before machine_failure and wrong_doorway"
    );
    assert_eq!(
        check(ProfileScope::Agents, "scope_fail", true),
        Some("scope-row-fail".to_owned()),
        "failed row in the launch scope must win ahead of machine_failure and wrong_doorway"
    );
    assert_eq!(
        check(ProfileScope::Agents, "machine_beats_other", true),
        Some("machine-agents-fail".to_owned()),
        "scope machine_failure must win ahead of wrong_doorway"
    );
    assert_eq!(
        check(ProfileScope::Agents, "other_row_wins", true),
        Some("other-row-detail".to_owned()),
        "wrong_doorway failed row must win ahead of the other scope's machine_failure"
    );
    assert_eq!(
        check(ProfileScope::Agents, "other_machine_only", true),
        Some("other-tree-machine-fail".to_owned()),
        "wrong_doorway must fall back to the other scope's machine_failure when its table lacks the name"
    );
    assert_eq!(
        check(ProfileScope::Agents, "other_healthy", true),
        None,
        "healthy row in the other scope must shadow its machine_failure"
    );
    assert_eq!(
        check(ProfileScope::Agents, "team_takes_name", true),
        None,
        "team taking the name must suppress wrong_doorway when repo teams are included"
    );
    assert_eq!(
        check(ProfileScope::Agents, "team_takes_name", false),
        Some("sub-masked-by-team".to_owned()),
        "wrong_doorway must surface when include_repo=false excludes the repo team"
    );
    assert_eq!(
        check(ProfileScope::Agents, "repo_first", true),
        None,
        "healthy repo key must shadow a failed machine row when include_repo=true"
    );
    assert_eq!(
        check(ProfileScope::Agents, "repo_first", false),
        Some("machine-row-fail".to_owned()),
        "machine failed row must surface when include_repo=false skips the repo key"
    );
    assert_eq!(
        check(ProfileScope::Agents, "repo_fail_first", true),
        Some("repo-row-fail".to_owned()),
        "failed repo key must win ahead of a healthy machine row when include_repo=true"
    );
    assert_eq!(
        check(ProfileScope::Agents, "repo_fail_first", false),
        None,
        "healthy machine row must pass when include_repo=false skips the failed repo key"
    );
}

#[cfg(unix)]
#[test]
fn repo_non_utf8_trait_files_are_refused_without_inserting_empty_key() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let outside = tempdir().unwrap();

    write_test_file(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\ntools: [Read, Skill]\n---\nClaude base.\n",
    );
    write_test_file(outside.path(), "escaped.md", "Escaped trait.\n");

    let traits_dir = project.path().join(".rimz/traits");
    std::fs::create_dir_all(&traits_dir).unwrap();
    let bad_one = traits_dir.join(OsStr::from_bytes(b"\xffone.md"));
    let bad_two = traits_dir.join(OsStr::from_bytes(b"\xfetwo.md"));
    let bad_link = traits_dir.join(OsStr::from_bytes(b"\xfdlink.md"));
    let bad_loop = traits_dir.join(OsStr::from_bytes(b"\xfcloop.md"));
    std::fs::write(&bad_one, "First non-UTF-8 trait.\n").unwrap();
    std::fs::write(&bad_two, "Second non-UTF-8 trait.\n").unwrap();
    symlink(outside.path().join("escaped.md"), &bad_link).unwrap();
    symlink(&bad_loop, &bad_loop).unwrap();

    write_test_file(
        project.path(),
        ".rimz/traits/good.md",
        "Valid repo trait.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Repo worker\nharness: claude\ntraits: [good]\n---\nWork.\n${traits}\n",
    );

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let config_path = project.path().join(".rimz/config.toml");
    let empty_toml = std::collections::BTreeSet::new();
    let mut repo_items = BTreeMap::new();
    repo_items.insert(
        crate::trust::ItemId::new(crate::trust::ItemKind::Trait, "good"),
        crate::trust::RepoItemStatus::Granted,
    );
    repo_items.insert(
        crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "worker"),
        crate::trust::RepoItemStatus::Granted,
    );
    let empty_unreadable_texts = BTreeMap::new();
    let resolved = crate::config::definitions::resolve_repo_definitions(
        crate::config::definitions::RepoDefinitionsInput {
            project_root: project.path(),
            config_root: home.path(),
            config_path: &config_path,
            contexts: &machine.definition_contexts,
            machine_subagent_profiles: &machine.subagents.profiles,
            commands: &machine.agents.commands,
            old_toml_agents: &empty_toml,
            old_toml_subagents: &empty_toml,
            old_toml_teams: &empty_toml,
            repo_items: &repo_items,
            unreadable_granted_names: &empty_unreadable_texts,
        },
        |_| None,
    );

    assert!(
        !resolved.repo_first_traits.contains_key(""),
        "non-UTF-8 trait files must not insert an empty key: {:?}",
        resolved.repo_first_traits
    );
    assert!(
        !resolved.held_traits.contains_key(""),
        "non-UTF-8 trait files must not insert an empty held key: {:?}",
        resolved.held_traits
    );
    assert!(resolved.repo_first_traits.contains_key("good"));
    assert!(resolved.agents.contains_key("~worker"));
    for bad in [&bad_one, &bad_two] {
        let err = resolved
            .errors
            .iter()
            .find(|err| err.path == *bad)
            .unwrap_or_else(|| {
                panic!(
                    "expected non-UTF-8 error for {}, got {:?}",
                    bad.display(),
                    resolved.errors
                )
            });
        assert_eq!(err.message, "has a non-UTF-8 file name; rename it");
    }
    assert!(
        resolved
            .errors
            .iter()
            .any(|err| err.path == bad_link && err.message.contains("links outside")),
        "{:?}",
        resolved.errors
    );
    assert!(
        resolved.errors.iter().any(|err| err.path == bad_loop),
        "expected unreadable error for {}: {:?}",
        bad_loop.display(),
        resolved.errors
    );
    let bad_loop_id = crate::trust::ItemId::new(
        crate::trust::ItemKind::Trait,
        crate::config::definitions::encode_path_component(OsStr::from_bytes(b"\xfcloop.md")),
    );
    assert_eq!(
        resolved.held_items.get(&bad_loop_id).map(|r| r.state()),
        Some(crate::trust::ItemState::Unreadable),
        "{:?}",
        resolved.held_items
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let status = crate::trust::status_with_roots(project.path(), home.path()).unwrap();
    assert_eq!(
        status
            .items
            .iter()
            .find(|item| item.id == bad_loop_id)
            .map(|item| item.state),
        Some(crate::trust::ItemState::Unreadable),
        "{:?}",
        status.items
    );
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(launch.profiles.0.contains_key("~worker"));
    assert!(
        launch
            .held_item(&crate::trust::ItemId::new(
                crate::trust::ItemKind::Agent,
                "worker"
            ))
            .is_none()
    );
    assert_eq!(
        launch.held_item(&bad_loop_id).map(|r| r.state()),
        Some(crate::trust::ItemState::Unreadable),
    );
    for bad in [&bad_one, &bad_two] {
        assert!(
            launch.project_definition_errors().iter().any(
                |err| err.path == *bad && err.message == "has a non-UTF-8 file name; rename it"
            ),
            "missing project definition error for {}: {:?}",
            bad.display(),
            launch.project_definition_errors()
        );
    }
    assert!(
        launch
            .project_definition_errors()
            .iter()
            .any(|err| err.path == bad_link && err.message.contains("links outside")),
        "{:?}",
        launch.project_definition_errors()
    );
    assert!(
        launch
            .project_definition_errors()
            .iter()
            .any(|err| err.path == bad_loop),
        "{:?}",
        launch.project_definition_errors()
    );
}

#[test]
fn block_unavailable_team_surfaces_definition_failure_for_team_dot_role() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(
        home.path(),
        "teams/broken.md",
        "---\ndescription: Broken home team\n---\nNot a team.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/repobroken.md",
        "---\ndescription: Broken repo team\n---\nNot a repo team.\n",
    );
    let (machine, effective) = load_trusted_project(home.path(), project.path(), "", "");

    for spec in ["broken", "broken.lead", "repobroken", "repobroken.reviewer"] {
        let err = effective
            .block_unavailable_team(spec, &machine.agents.commands)
            .expect_err(&format!("{spec} must surface FailedDefinition"));
        assert!(
            matches!(err, EffectiveConfigErr::FailedDefinition(_)),
            "{spec}: expected FailedDefinition, got {err:?}"
        );
    }
}

#[test]
fn refused_project_task_preserves_stripped_state_fields_in_raw() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[tasks.old_every]\n\
         every = \"5m\"\n\
         dir = \"/tmp/linked\"\n\
         wait = { kind = \"codex\", session = \"sess\", handle = \"@codex\" }\n\
         args = [\"true\"]\n\
         timeout = \"1m\"\n\
         \n\
         [tasks.unknown_field]\n\
         agent = \"codex\"\n\
         root = \"/tmp/other\"\n\
         watch = \"cargo test\"\n\
         cron = \"0 * * * *\"\n\
         \n\
         [tasks.removed_signal]\n\
         signal = \"ci.passed\"\n\
         loop-task = \"other\"\n\
         args = [\"true\"]\n\
         timeout = \"1m\"\n",
    );

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");

    let old_every = &loaded.tasks.0["old_every"];
    let old_every_refused = old_every.refused.as_ref().expect("old_every must refuse");
    assert_eq!(
        old_every_refused.raw["dir"],
        serde_json::json!("/tmp/linked")
    );
    assert_eq!(
        old_every_refused.raw["wait"]["session"],
        serde_json::json!("sess")
    );
    assert_eq!(old_every_refused.raw["every"], serde_json::json!("5m"));
    assert_eq!(
        serde_json::to_value(old_every).unwrap()["dir"],
        serde_json::json!("/tmp/linked")
    );

    let unknown = &loaded.tasks.0["unknown_field"];
    assert_eq!(unknown.root, project.path());
    let unknown_refused = unknown.refused.as_ref().expect("unknown_field must refuse");
    assert_eq!(unknown_refused.raw["root"], serde_json::json!("/tmp/other"));
    assert_eq!(
        unknown_refused.raw["watch"],
        serde_json::json!("cargo test")
    );

    let signal = &loaded.tasks.0["removed_signal"];
    let signal_refused = signal.refused.as_ref().expect("removed_signal must refuse");
    assert_eq!(signal_refused.raw["loop-task"], serde_json::json!("other"));
}

#[test]
fn repo_config_read_ignores_machine_only_account_tables() {
    let dir = tempdir().unwrap();
    let home = tempdir().unwrap();
    let path = dir.path().join(".rimz/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        concat!(
            "[accounts]\n",
            "codex = \"work\"\n\n",
            "[accounts.capacity.codex]\n",
            "pro = 100\n\n",
            "[lsp.servers.ra]\n",
            "command = [\"rust-analyzer\"]\n",
            "extensions = [\"rs\"]\n",
            "root-markers = [\"Cargo.toml\"]\n",
        ),
    )
    .unwrap();
    crate::trust::grant_with_roots(dir.path(), home.path()).expect("grant");
    let effective = load_with_roots(&MachineConfig::default(), dir.path(), home.path())
        .expect("load_with_roots must ignore [accounts.capacity.codex]");
    assert!(
        effective.lsp_servers.contains_key("ra"),
        "{:?}",
        effective.lsp_servers
    );
}

#[test]
fn public_reach_api_reports_held_items_workflows_teams_and_targets() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(project.path(), ".rimz/traits/house.md", "House.\n");
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Worker\nharness: claude\ntraits: [house]\n---\nWork.\n${traits}\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/crew.md",
        "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: worker\n    owns: [Plan]\n---\nCrew.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/workflow.js",
        "export default () => 'ok';\n",
    );
    crate::trust::grant_item_with_roots(
        project.path(),
        home.path(),
        &crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "worker"),
    )
    .unwrap();
    crate::trust::grant_item_with_roots(
        project.path(),
        home.path(),
        &crate::trust::ItemId::new(crate::trust::ItemKind::Team, "crew"),
    )
    .unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let effective = load_with_roots(&machine, project.path(), home.path()).unwrap();

    let worker_id = crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "worker");
    let task_id = crate::trust::ItemId::new(crate::trust::ItemKind::Task, "sweep");
    let held_worker = effective
        .held_item(&worker_id)
        .expect("worker reaches held trait");
    assert_eq!(held_worker.grant_command(), "rimz trust grant trait:house");
    assert_eq!(held_worker.requested(), Some(&worker_id));

    let team_err = effective
        .check_team_runnable("crew", &machine.agents.commands, Some(&task_id))
        .unwrap_err();
    assert!(
        matches!(team_err, EffectiveConfigErr::Held(ref refusal)
            if refusal.grant_command() == "rimz trust grant trait:house"
                && refusal.requested() == Some(&task_id)),
        "{team_err}"
    );

    let wf_err = effective
        .check_workflow_runnable("ship", Some(&task_id))
        .unwrap_err();
    assert!(
        matches!(wf_err, EffectiveConfigErr::Held(ref refusal)
            if refusal.grant_command() == "rimz trust grant workflow:ship"
                && refusal.requested() == Some(&task_id)),
        "{wf_err}"
    );

    let target_agent_err = effective
        .check_target_runnable(
            ProfileScope::Agents,
            "worker",
            &machine.agents.commands,
            None,
        )
        .unwrap_err();
    assert!(
        matches!(target_agent_err, EffectiveConfigErr::Held(ref refusal)
            if refusal.grant_command() == "rimz trust grant trait:house"),
        "{target_agent_err}"
    );

    let target_team_err = effective
        .check_target_runnable(
            ProfileScope::Agents,
            "crew.lead",
            &machine.agents.commands,
            Some(&task_id),
        )
        .unwrap_err();
    assert!(
        matches!(target_team_err, EffectiveConfigErr::Held(ref refusal)
            if refusal.grant_command() == "rimz trust grant trait:house"
                && refusal.requested() == Some(&task_id)),
        "{target_team_err}"
    );

    crate::trust::grant_item_with_roots(
        project.path(),
        home.path(),
        &crate::trust::ItemId::new(crate::trust::ItemKind::Trait, "house"),
    )
    .unwrap();
    let granted = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(granted.held_item(&worker_id).is_none());
    assert!(
        granted
            .check_team_runnable("crew", &machine.agents.commands, None)
            .is_ok()
    );
    assert!(
        granted
            .check_target_runnable(
                ProfileScope::Agents,
                "worker",
                &machine.agents.commands,
                None
            )
            .is_ok()
    );
    assert!(granted.check_workflow_runnable("ship", None).is_err());
}

#[test]
fn static_reach_refuses_all_six_edges_and_multi_hop_chain_naming_root_item() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(project.path(), ".rimz/traits/style.md", "Use style.\n");
    write_test_file(
        project.path(),
        ".rimz/agents/styled.md",
        "---\ndescription: Styled\nharness: claude\ntraits:\n  - style\n---\nWork.\n",
    );
    write_test_file(project.path(), ".rimz/traits/vote.md", "Vote well.\n");
    write_test_file(
        project.path(),
        ".rimz/teams/council.md",
        "---\nleader: lead\nstages: [Plan]\nconsensus: [vote]\nroles:\n  - role: lead\n    profile: clean\n    owns: [Plan]\n---\nLead.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/base.md",
        "---\ndescription: Base\nharness: claude\n---\nBase.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/mid.md",
        "---\ndescription: Mid\nextends: base\n---\nMid.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/top.md",
        "---\ndescription: Top\nextends: mid\n---\nTop.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/helper.md",
        "---\ndescription: Helper\nharness: claude\n---\nHelp.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/delegator.md",
        "---\ndescription: Delegator\nharness: claude\nsubagents:\n  - helper\n---\nDelegate.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/other.md",
        "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: clean\n    owns: [Plan]\n---\nOther.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/combo.md",
        "---\nleader: owner\nstages: [Plan]\nroles:\n  - role: owner\n    profile: clean\n    owns: [Plan]\nlayout: owner,other.lead\n---\nCombo.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/direct_role.md",
        "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: base\n    owns: [Plan]\n---\nDirect.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/clean.md",
        "---\ndescription: Clean\nharness: claude\n---\nClean.\n",
    );

    for selector in [
        "agent:styled",
        "team:council",
        "agent:mid",
        "agent:top",
        "agent:delegator",
        "team:combo",
        "team:direct_role",
        "agent:clean",
    ] {
        let id: crate::trust::ItemId = selector.parse().unwrap();
        crate::trust::grant_item_with_roots(project.path(), home.path(), &id).unwrap();
    }

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let selection = crate::config::Selection::new(&machine.tiers);

    let clean = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("clean"),
        &selection,
        crate::harness::plan::EmbeddedAdmission::None,
    );
    assert!(clean.is_ok(), "granted clean agent must load: {clean:?}");

    for (spec, expected_req, expected_grant) in [
        ("styled", "agent:styled", "rimz trust grant trait:style"),
        ("top", "agent:top", "rimz trust grant agent:base"),
        (
            "delegator",
            "agent:delegator",
            "rimz trust grant subagent:helper",
        ),
    ] {
        let err = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(expected_req) && err.contains(expected_grant),
            "spec {spec}: expected `{expected_req}` and `{expected_grant}`, got: {err}"
        );
    }

    for (team, expected_req, expected_grant) in [
        ("council", "team:council", "rimz trust grant trait:vote"),
        ("combo", "team:combo", "rimz trust grant team:other"),
        (
            "direct_role",
            "team:direct_role",
            "rimz trust grant agent:base",
        ),
    ] {
        let err = crate::harness::plan::resolve_team_launch(
            &launch,
            &machine.agents.commands,
            Some(team),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(expected_req) && err.contains(expected_grant),
            "team {team}: expected `{expected_req}` and `{expected_grant}`, got: {err}"
        );
    }
}

#[test]
fn held_repo_names_refuse_without_step_aside_while_granted_siblings_and_machine_items_run() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(
        home.path(),
        "agents/shared.md",
        "---\ndescription: Home shared\nharness: codex\n---\nHome.\n",
    );
    write_test_file(
        home.path(),
        "agents/home_worker.md",
        "---\ndescription: Home worker\nharness: codex\n---\nHome worker.\n",
    );
    write_test_file(
        home.path(),
        "subagents/shared_sub.md",
        "---\ndescription: Home sub\nharness: codex\n---\nHome sub.\n",
    );
    write_test_file(
        home.path(),
        "teams/shared_team.md",
        "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: home_worker\n    owns: [Plan]\n---\nHome team.\n",
    );
    write_test_file(
        home.path(),
        "teams/home_team.md",
        "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: home_worker\n    owns: [Plan]\nlayout: shared,lead\n---\nHome layout.\n",
    );

    write_test_file(
        project.path(),
        ".rimz/agents/shared.md",
        "---\ndescription: Repo shared\nharness: claude\n---\nRepo.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/granted_sibling.md",
        "---\ndescription: Repo sibling\nharness: claude\n---\nSibling.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/shared_sub.md",
        "---\ndescription: Repo sub\nharness: claude\n---\nRepo sub.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/teams/shared_team.md",
        "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: claude\n    owns: [Plan]\n---\nRepo team.\n",
    );

    let sibling_id: crate::trust::ItemId = "agent:granted_sibling".parse().unwrap();
    crate::trust::grant_item_with_roots(project.path(), home.path(), &sibling_id).unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let selection = crate::config::Selection::new(&machine.tiers);

    let agent_err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("shared"),
        &selection,
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        agent_err.contains("rimz trust grant agent:shared"),
        "held repo agent must refuse without step-aside: {agent_err}"
    );

    let sub_err = crate::harness::plan::check_subagent_profile_spec(
        &launch,
        &machine.agents.commands,
        Some("shared_sub"),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        sub_err.contains("rimz trust grant subagent:shared_sub"),
        "held repo subagent must refuse without step-aside: {sub_err}"
    );

    let team_err = crate::harness::plan::resolve_team_launch(
        &launch,
        &machine.agents.commands,
        Some("shared_team"),
        &selection,
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        team_err.contains("rimz trust grant team:shared_team"),
        "held repo team must refuse without step-aside: {team_err}"
    );

    assert!(
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some("granted_sibling"),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .is_ok(),
        "granted sibling must launch"
    );

    assert!(
        crate::harness::plan::resolve_team_launch(
            &launch,
            &machine.agents.commands,
            Some("home_team"),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .is_ok(),
        "machine team layout mentioning held repo namesake must stay unblocked"
    );

    let live_teams = launch.teams_for_cohort(Some("shared_team"), [Some("shared_team.lead")]);
    let live_cohort = launch
        .cohort_team("shared_team", live_teams, &machine.agents.commands)
        .expect("live machine cohort must stay unblocked");
    assert!(live_cohort.is_some());

    let mut commands = machine.agents.commands.clone();
    commands.0.insert("shared".into(), "echo ok".into());
    assert!(
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &commands,
            Some("shared"),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .is_ok(),
        "command must still win ahead of held repo name"
    );
}

#[test]
fn unreadable_project_config_toml_keeps_home_and_repo_definitions_working() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(
        home.path(),
        "agents/home_worker.md",
        "---\ndescription: Home\nharness: codex\n---\nHome.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/repo_worker.md",
        "---\ndescription: Repo\nharness: claude\n---\nRepo.\n",
    );
    std::fs::create_dir_all(project.path().join(".rimz/config.toml")).unwrap();

    let repo_id: crate::trust::ItemId = "agent:repo_worker".parse().unwrap();
    crate::trust::grant_item_with_roots(project.path(), home.path(), &repo_id).unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let selection = crate::config::Selection::new(&machine.tiers);

    for spec in ["home_worker", "repo_worker"] {
        assert!(
            crate::harness::plan::resolve_launch(
                &launch,
                ProfileScope::Agents,
                &machine.agents.commands,
                Some(spec),
                &selection,
                crate::harness::plan::EmbeddedAdmission::None,
            )
            .is_ok(),
            "profile {spec} must launch despite unreadable .rimz/config.toml"
        );
    }
}

#[test]
fn malformed_granted_lsp_server_holds_only_that_server_and_keeps_home_profile_working() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();

    write_test_file(
        home.path(),
        "agents/home_worker.md",
        "---\ndescription: Home\nharness: codex\n---\nHome.\n",
    );
    write_project_config(&project, "[lsp.servers.broken]\ncommand = 123\n");
    let broken_id: crate::trust::ItemId = "lsp:broken".parse().unwrap();
    crate::trust::grant_item_with_roots(project.path(), home.path(), &broken_id).unwrap();

    let machine = MachineConfig::parse_text(
        &home.path().join("config.toml"),
        "[lsp.servers.good]\ncommand = [\"/bin/true\"]\nextensions = [\"rs\"]\nroot-markers = [\"Cargo.toml\"]\n",
        home.path(),
    )
    .unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path())
        .expect("bad granted LSP row must not fail effective load");

    assert!(launch.lsp_servers.contains_key("good"));
    assert!(!launch.lsp_servers.contains_key("broken"));
    let refusal = launch
        .held_lsp_servers
        .get("broken")
        .expect("malformed granted LSP row must be held");
    assert_eq!(refusal.held(), &broken_id);
    assert_eq!(refusal.state(), crate::trust::ItemState::Unreadable);
    assert!(
        refusal
            .reason()
            .is_some_and(|reason| reason.contains("lsp.servers.broken")),
        "expected reason naming lsp.servers.broken, got {refusal:?}"
    );
    assert_eq!(launch.held_item(&broken_id), Some(refusal));

    let selection = crate::config::Selection::new(&machine.tiers);
    assert!(
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some("home_worker"),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .is_ok(),
        "home profile must still resolve beside malformed granted LSP row"
    );
}

#[test]
fn held_lsp_root_markers_rejects_any_non_checkout_relative_or_non_string_marker() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();

    write_project_config(
        &project,
        concat!(
            "[lsp.servers.valid]\n",
            "command = ['rust-analyzer']\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml', 'sub/marker']\n\n",
            "[lsp.servers.mixed_parent]\n",
            "command = ['rust-analyzer']\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml', '../outside.marker']\n\n",
            "[lsp.servers.abs_path]\n",
            "command = ['rust-analyzer']\n",
            "extensions = ['rs']\n",
            "root-markers = ['/tmp/outside.marker']\n\n",
            "[lsp.servers.mixed_dot]\n",
            "command = ['rust-analyzer']\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml', '.']\n\n",
            "[lsp.servers.mixed_empty]\n",
            "command = ['rust-analyzer']\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml', '']\n\n",
            "[lsp.servers.mixed_non_string]\n",
            "command = ['rust-analyzer']\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml', 42]\n\n",
            "[lsp.servers.malformed_mixed]\n",
            "command = 123\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml', '../outside.marker']\n\n",
            "[lsp.servers.malformed_valid]\n",
            "command = 123\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml']\n",
        ),
    );
    for server in ["malformed_mixed", "malformed_valid"] {
        crate::trust::grant_item_with_roots(
            project.path(),
            home.path(),
            &ItemId::new(ItemKind::Lsp, server),
        )
        .unwrap();
    }

    let effective = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert_eq!(
        effective.held_lsp_root_markers.get("valid"),
        Some(&vec!["Cargo.toml".to_owned(), "sub/marker".to_owned()])
    );
    assert_eq!(
        effective.held_lsp_root_markers.get("malformed_valid"),
        Some(&vec!["Cargo.toml".to_owned()])
    );
    for rejected in [
        "mixed_parent",
        "abs_path",
        "mixed_dot",
        "mixed_empty",
        "mixed_non_string",
        "malformed_mixed",
    ] {
        assert!(
            !effective.held_lsp_root_markers.contains_key(rejected),
            "held LSP row {rejected} with non-checkout-relative or non-string markers must not match: {:?}",
            effective.held_lsp_root_markers
        );
    }
}

#[test]
fn project_tasks_loads_machine_config_from_config_root() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_test_file(
        config.path(),
        "config.toml",
        "[agents.commands]\nhelper = 'echo ok'\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/helper.md",
        "---\ndescription: Held repo helper\nharness: claude\n---\nHeld.\n",
    );
    write_project_config(
        &project,
        "[tasks.check]\nkind = 'agent'\ntarget = 'helper'\ncron = '0 * * * *'\n",
    );
    crate::trust::grant_item_with_roots(
        project.path(),
        config.path(),
        &ItemId::new(ItemKind::Task, "check"),
    )
    .unwrap();

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");
    assert!(
        !loaded.held.contains_key("check"),
        "machine [agents.commands] from config_root must shadow held repo agent target: {:?}",
        loaded.held
    );
}

#[test]
fn unreadable_project_config_holds_previously_granted_tasks_and_keeps_others_isolated() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &project,
        "[tasks.nightly]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n",
    );
    crate::trust::grant_item_with_roots(
        project.path(),
        config.path(),
        &ItemId::new(ItemKind::Task, "nightly"),
    )
    .unwrap();

    write_project_config(&project, "[tasks.nightly\nnot valid toml\n");
    let loaded = project_tasks(project.path(), config.path())
        .expect("unparsable .rimz/config.toml must not error project_tasks")
        .expect("previously granted task becomes held row");
    assert!(loaded.tasks.0.contains_key("nightly"));
    let refusal = loaded
        .held
        .get("nightly")
        .expect("previously granted task must be held");
    assert_eq!(refusal.held(), &ItemId::new(ItemKind::Task, "nightly"));
    assert_eq!(refusal.state(), crate::trust::ItemState::Unreadable);
    assert!(
        refusal
            .reason()
            .is_some_and(|reason| reason.contains("cannot parse")),
        "expected parse reason on unreadable task refusal, got {refusal:?}"
    );

    let ungranted_project = tempdir().unwrap();
    write_project_config(&ungranted_project, "[tasks.draft\nnot valid toml\n");
    let ungranted_unparseable = project_tasks(ungranted_project.path(), config.path())
        .expect("unparsable .rimz/config.toml without grants stays isolated")
        .expect("unparsable .rimz/config.toml reports source unavailable");
    assert!(
        ungranted_unparseable.tasks.0.is_empty()
            && ungranted_unparseable.held.is_empty()
            && ungranted_unparseable.source_unavailable,
        "{ungranted_unparseable:?}"
    );

    write_project_config(&ungranted_project, "tasks = \"bad\"\n");
    let wrong_type = project_tasks(ungranted_project.path(), config.path())
        .expect("wrong-type tasks without grants stays isolated")
        .expect("wrong-type tasks reports source unavailable");
    assert!(
        wrong_type.tasks.0.is_empty()
            && wrong_type.held.is_empty()
            && wrong_type.source_unavailable,
        "{wrong_type:?}"
    );
}

#[test]
fn project_agent_task_with_subagent_profile_checks_subagent_scope() {
    let config = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/helper.md",
        "---\nharness: claude\n---\n",
    );
    write_test_file(
        project.path(),
        ".rimz/subagents/helper.md",
        "---\nharness: claude\n---\n",
    );
    write_project_config(
        &project,
        r#"
[tasks.sub]
kind = "agent"
target = "helper"
args = ["--subagent-profile", "--prompt", "check"]
cron = "0 9 * * *"

[tasks.prompt-val]
kind = "agent"
target = "helper"
args = ["--prompt", "--subagent-profile"]
cron = "0 9 * * *"

[tasks.passthrough]
kind = "agent"
target = "helper"
args = ["--", "--subagent-profile"]
cron = "0 9 * * *"
"#,
    );
    for id in [
        ItemId::new(ItemKind::Task, "sub"),
        ItemId::new(ItemKind::Task, "prompt-val"),
        ItemId::new(ItemKind::Task, "passthrough"),
        ItemId::new(ItemKind::Agent, "helper"),
    ] {
        crate::trust::grant_item_with_roots(project.path(), config.path(), &id).unwrap();
    }

    let loaded = load_project_tasks(project.path(), config.path()).expect("project tasks");
    for name in ["sub", "prompt-val", "passthrough"] {
        assert!(
            loaded.tasks.0[name].refused.is_none(),
            "task {name} must not be refused: {:?}",
            loaded.tasks.0[name].refused
        );
    }
    let sub_refusal = loaded
        .held
        .get("sub")
        .expect("task with --subagent-profile must be held on ungranted subagent:helper");
    assert_eq!(
        sub_refusal.held(),
        &ItemId::new(ItemKind::Subagent, "helper")
    );
    assert_eq!(
        sub_refusal.requested(),
        Some(&ItemId::new(ItemKind::Task, "sub"))
    );
    assert!(
        !loaded.held.contains_key("prompt-val"),
        "flag value --subagent-profile after --prompt stays in agents scope: {:?}",
        loaded.held
    );
    assert!(
        !loaded.held.contains_key("passthrough"),
        "passthrough --subagent-profile after -- stays in agents scope: {:?}",
        loaded.held
    );

    crate::trust::grant_item_with_roots(
        project.path(),
        config.path(),
        &ItemId::new(ItemKind::Subagent, "helper"),
    )
    .unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/helper.md",
        "---\nharness: claude\n---\nupdated agent\n",
    );

    let after = load_project_tasks(project.path(), config.path()).expect("project tasks");
    assert!(
        !after.held.contains_key("sub"),
        "task with --subagent-profile must not be held by changed agent:helper: {:?}",
        after.held
    );
    assert_eq!(
        after
            .held
            .get("prompt-val")
            .expect("prompt-val still targets agent:helper")
            .held(),
        &ItemId::new(ItemKind::Agent, "helper")
    );
    assert_eq!(
        after
            .held
            .get("passthrough")
            .expect("passthrough still targets agent:helper")
            .held(),
        &ItemId::new(ItemKind::Agent, "helper")
    );
}

#[cfg(unix)]
#[test]
fn unreadable_harness_base_never_blocks_builtin_and_granted_file_keeps_frontmatter_name() {
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/worker.md",
        "---\ndescription: Home worker\nharness: codex\n---\nHome worker.\n",
    );
    let mut machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    machine
        .agents
        .commands
        .0
        .insert("mycmd".to_owned(), "echo hi".to_owned());

    let dangling_project = tempdir().unwrap();
    std::fs::create_dir_all(dangling_project.path().join(".rimz/agents")).unwrap();
    symlink(
        "./missing.md",
        dangling_project.path().join(".rimz/agents/claude.md"),
    )
    .unwrap();
    let dangling_eff = load_with_roots(&machine, dangling_project.path(), home.path()).unwrap();
    assert!(
        dangling_eff
            .check_target_runnable(
                ProfileScope::Agents,
                "claude",
                &machine.agents.commands,
                None
            )
            .is_ok(),
        "dangling .rimz/agents/claude.md must not block built-in claude"
    );

    let eloop_project = tempdir().unwrap();
    std::fs::create_dir_all(eloop_project.path().join(".rimz/agents")).unwrap();
    symlink(
        "claude.md",
        eloop_project.path().join(".rimz/agents/claude.md"),
    )
    .unwrap();
    let eloop_report = crate::trust::status_with_roots(eloop_project.path(), home.path()).unwrap();
    assert!(
        eloop_report.items.iter().any(|item| {
            item.id == ItemId::new(ItemKind::Agent, "claude")
                && item.state == crate::trust::ItemState::Unreadable
        }),
        "self-loop .rimz/agents/claude.md must surface as unreadable: {:?}",
        eloop_report.items
    );
    let eloop_eff = load_with_roots(&machine, eloop_project.path(), home.path()).unwrap();
    assert!(
        eloop_eff
            .check_target_runnable(
                ProfileScope::Agents,
                "claude",
                &machine.agents.commands,
                None
            )
            .is_ok(),
        "unreadable .rimz/agents/claude.md must not block built-in claude"
    );
    assert!(eloop_eff.profiles.failed("~claude").is_none());

    let fallback_project = tempdir().unwrap();
    let outside = tempdir().unwrap();
    write_test_file(
        fallback_project.path(),
        ".rimz/agents/claude.md",
        "---\ndescription: Shadow attempt\nharness: claude\n---\nNo.\n",
    );
    write_test_file(
        fallback_project.path(),
        ".rimz/teams/mycmd.md",
        "---\ndescription: Command collision\n---\n@lead claude\n",
    );
    write_test_file(
        fallback_project.path(),
        ".rimz/agents/file.md",
        "---\nname: worker\ndescription: Repo worker\nharness: claude\n---\nRepo.\n",
    );
    crate::trust::grant_with_roots(fallback_project.path(), home.path()).unwrap();

    let file_md = fallback_project.path().join(".rimz/agents/file.md");
    std::fs::remove_file(&file_md).unwrap();
    symlink("file.md", &file_md).unwrap();
    let file_eloop_eff = load_with_roots(&machine, fallback_project.path(), home.path()).unwrap();
    let worker_err = file_eloop_eff
        .check_target_runnable(
            ProfileScope::Agents,
            "worker",
            &machine.agents.commands,
            None,
        )
        .expect_err("unreadable granted file.md with name: worker must hold worker");
    assert!(
        matches!(worker_err, EffectiveConfigErr::Held(ref refusal)
            if refusal.held() == &ItemId::new(ItemKind::Agent, "file")
                && refusal.state() == crate::trust::ItemState::Unreadable),
        "{worker_err}"
    );
    assert!(
        file_eloop_eff.profiles.failed("~file").is_none(),
        "file.md with name: worker must claim worker, not its stem"
    );

    std::fs::remove_dir_all(fallback_project.path().join(".rimz/agents")).unwrap();
    std::fs::remove_dir_all(fallback_project.path().join(".rimz/teams")).unwrap();
    symlink(outside.path(), fallback_project.path().join(".rimz/agents")).unwrap();
    symlink(outside.path(), fallback_project.path().join(".rimz/teams")).unwrap();

    let scope_eff = load_with_roots(&machine, fallback_project.path(), home.path()).unwrap();
    assert!(
        scope_eff
            .check_target_runnable(
                ProfileScope::Agents,
                "claude",
                &machine.agents.commands,
                None
            )
            .is_ok(),
        "fallback unreadable agent:claude must not block built-in claude"
    );
    assert!(
        !scope_eff.held_teams.contains_key("mycmd"),
        "fallback unreadable team:mycmd must not claim command name"
    );
    let fallback_worker_err = scope_eff
        .check_target_runnable(
            ProfileScope::Agents,
            "worker",
            &machine.agents.commands,
            None,
        )
        .expect_err("fallback unreadable granted file.md must hold frontmatter name worker");
    assert!(
        matches!(fallback_worker_err, EffectiveConfigErr::Held(ref refusal)
            if refusal.held() == &ItemId::new(ItemKind::Agent, "file")
                && refusal.state() == crate::trust::ItemState::Unreadable),
        "{fallback_worker_err}"
    );
}

#[cfg(unix)]
#[test]
fn unreadable_large_and_non_utf8_granted_definitions_keep_frontmatter_name() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct RestoreModes(Vec<PathBuf>);
    impl Drop for RestoreModes {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
            }
        }
    }

    let home = tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/worker.md",
        "---\ndescription: Home worker\nharness: codex\n---\nHome worker.\n",
    );
    write_test_file(
        home.path(),
        "agents/binworker.md",
        "---\ndescription: Home binary worker\nharness: codex\n---\nHome binworker.\n",
    );
    write_test_file(
        home.path(),
        "agents/legacy.md",
        "---\ndescription: Home legacy\nharness: codex\n---\nHome legacy.\n",
    );
    write_test_file(
        home.path(),
        "subagents/helper.md",
        "---\ndescription: Home helper\nharness: codex\n---\nHome helper.\n",
    );
    write_test_file(
        home.path(),
        "teams/squad.md",
        "---\ndescription: Home squad\n---\n@lead codex\n",
    );
    write_test_file(home.path(), "traits/style.md", "Home style trait.\n");
    write_test_file(
        home.path(),
        "traits/bogus_trait_name.md",
        "Home bogus trait.\n",
    );
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();

    let project = tempdir().unwrap();
    let pad = "x".repeat(70 * 1024);
    let big_agent = project.path().join(".rimz/agents/big_agent.md");
    write_test_file(
        project.path(),
        ".rimz/agents/big_agent.md",
        &format!("---\nname: worker\ndescription: Big repo worker\nharness: claude\n---\n{pad}\n"),
    );
    let bin_agent = project.path().join(".rimz/agents/bin_agent.md");
    std::fs::create_dir_all(bin_agent.parent().unwrap()).unwrap();
    let mut bin_bytes =
        b"---\nname: binworker\ndescription: Non-UTF8 repo worker\nharness: claude\n---\n".to_vec();
    bin_bytes.extend_from_slice(&[0xff, 0xfe, 0x80, b'\n']);
    std::fs::write(&bin_agent, &bin_bytes).unwrap();
    let legacy_agent = project.path().join(".rimz/agents/legacy_file.md");
    write_test_file(
        project.path(),
        ".rimz/agents/legacy_file.md",
        "---\nname: legacy\ndescription: Legacy repo worker\nharness: claude\n---\nLegacy.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/styled_user.md",
        "---\ndescription: Uses style trait\nharness: claude\ntraits: [style]\n---\nStyled.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/bogus_user.md",
        "---\ndescription: Uses bogus trait\nharness: claude\ntraits: [bogus_trait_name]\n---\nBogus.\n",
    );
    let big_sub = project.path().join(".rimz/subagents/big_sub.md");
    write_test_file(
        project.path(),
        ".rimz/subagents/big_sub.md",
        &format!("---\nname: helper\ndescription: Big repo helper\nharness: claude\n---\n{pad}\n"),
    );
    let big_team = project.path().join(".rimz/teams/big_team.md");
    write_test_file(
        project.path(),
        ".rimz/teams/big_team.md",
        &format!("---\nname: squad\ndescription: Big repo squad\n---\n@lead claude\n{pad}\n"),
    );
    let big_trait = project.path().join(".rimz/traits/style.md");
    write_test_file(
        project.path(),
        ".rimz/traits/style.md",
        &format!("---\nname: bogus_trait_name\n---\n{pad}\n"),
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    let ws = crate::ids::WorkspaceId::from_project_root(project.path());
    let items_dir = home.path().join("trust").join(ws.as_str()).join("items");
    let legacy_record = std::fs::read_dir(&items_dir)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("agent-legacy_file-"))
        })
        .expect("legacy grant record exists");
    let stripped_record: String = std::fs::read_to_string(&legacy_record)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("declared_name = "))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&legacy_record, stripped_record).unwrap();
    crate::trust::testkit::clear_cache();

    let assert_claims = |phase: &str, eff: &LaunchAgents, check_trait_users: bool| {
        let mut misses = Vec::new();
        for (scope, name, expected_id, stem_key) in [
            (
                ProfileScope::Agents,
                "worker",
                ItemId::new(ItemKind::Agent, "big_agent"),
                "~big_agent",
            ),
            (
                ProfileScope::Agents,
                "binworker",
                ItemId::new(ItemKind::Agent, "bin_agent"),
                "~bin_agent",
            ),
            (
                ProfileScope::Agents,
                "legacy",
                ItemId::new(ItemKind::Agent, "legacy_file"),
                "~legacy_file",
            ),
            (
                ProfileScope::Subagents,
                "helper",
                ItemId::new(ItemKind::Subagent, "big_sub"),
                "~big_sub",
            ),
        ] {
            match eff.check_target_runnable(scope, name, &machine.agents.commands, None) {
                Err(EffectiveConfigErr::Held(refusal))
                    if refusal.held() == &expected_id
                        && refusal.state() == crate::trust::ItemState::Unreadable
                        && refusal.grant_command()
                            == format!("rimz trust grant {}", expected_id.selector()) => {}
                other => misses.push(format!(
                    "{phase} {name}: expected held {expected_id}, got {other:?}"
                )),
            }
            let failed_stem = match scope {
                ProfileScope::Agents => eff.profiles.failed(stem_key).is_some(),
                ProfileScope::Subagents => eff.subagent_profiles.failed(stem_key).is_some(),
            };
            if failed_stem {
                misses.push(format!("{phase} {name}: must not claim stem {stem_key}"));
            }
        }
        match eff.check_team_runnable("squad", &machine.agents.commands, None) {
            Err(EffectiveConfigErr::Held(refusal))
                if refusal.held() == &ItemId::new(ItemKind::Team, "big_team")
                    && refusal.state() == crate::trust::ItemState::Unreadable
                    && refusal.grant_command() == "rimz trust grant team:big_team" => {}
            other => misses.push(format!(
                "{phase} squad: expected held team:big_team, got {other:?}"
            )),
        }
        if !matches!(
            eff.held_item(&ItemId::new(ItemKind::Trait, "style")),
            Some(refusal) if refusal.state() == crate::trust::ItemState::Unreadable
        ) {
            misses.push(format!("{phase} trait: expected held trait:style"));
        }
        if eff
            .held_item(&ItemId::new(ItemKind::Trait, "bogus_trait_name"))
            .is_some()
        {
            misses.push(format!(
                "{phase} trait: trait must claim by stem, not frontmatter name"
            ));
        }
        if check_trait_users {
            match eff.check_target_runnable(
                ProfileScope::Agents,
                "styled_user",
                &machine.agents.commands,
                None,
            ) {
                Err(EffectiveConfigErr::Held(refusal))
                    if refusal.held() == &ItemId::new(ItemKind::Trait, "style")
                        && refusal.state() == crate::trust::ItemState::Unreadable => {}
                other => misses.push(format!(
                    "{phase} styled_user: expected held trait:style, got {other:?}"
                )),
            }
            if let Err(err) = eff.check_target_runnable(
                ProfileScope::Agents,
                "bogus_user",
                &machine.agents.commands,
                None,
            ) {
                misses.push(format!(
                    "{phase} bogus_user: trait must not claim frontmatter name bogus_trait_name, got {err}"
                ));
            }
        }
        assert_eq!(misses, Vec::<String>::new(), "{phase} claim checks failed");
    };

    let all_files = vec![
        big_agent.clone(),
        bin_agent.clone(),
        legacy_agent.clone(),
        big_sub.clone(),
        big_team.clone(),
        big_trait.clone(),
    ];
    {
        let _restore = RestoreModes(all_files.clone());
        for path in &all_files {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        if std::fs::File::open(&big_agent).is_err() {
            let chmod_eff = load_with_roots(&machine, project.path(), home.path()).unwrap();
            assert_claims("chmod-000", &chmod_eff, true);
        }
    }

    for (path, name) in [
        (&big_agent, "big_agent.md"),
        (&bin_agent, "bin_agent.md"),
        (&legacy_agent, "legacy_file.md"),
        (&big_sub, "big_sub.md"),
        (&big_team, "big_team.md"),
        (&big_trait, "style.md"),
    ] {
        std::fs::remove_file(path).unwrap();
        symlink(name, path).unwrap();
    }
    let eloop_eff = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert_claims("eloop", &eloop_eff, true);

    let traits_dir = project.path().join(".rimz/traits");
    std::fs::remove_dir_all(&traits_dir).unwrap();
    std::fs::write(&traits_dir, "not a directory").unwrap();
    let traits_scope_eff = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert_claims("unreadable-traits-scope", &traits_scope_eff, true);

    for ns in ["agents", "subagents", "teams"] {
        let dir = project.path().join(".rimz").join(ns);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::write(&dir, "not a directory").unwrap();
    }
    let scope_eff = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert_claims("unreadable-scope", &scope_eff, false);
}

#[test]
fn malformed_granted_lsp_row_preserves_machine_namesake() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let machine = MachineConfig::parse_text(
        &home.path().join("config.toml"),
        "[lsp.servers.rust]\ncommand = ['rust-analyzer']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n",
        home.path(),
    )
    .unwrap();
    write_project_config(
        &project,
        "[lsp.servers.rust]\ncommand = 123\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n",
    );
    crate::trust::grant_item_with_roots(
        project.path(),
        home.path(),
        &ItemId::new(ItemKind::Lsp, "rust"),
    )
    .unwrap();

    let effective = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let machine_rust = effective
        .lsp_servers
        .get("rust")
        .expect("machine LSP namesake must stay in effective map when repo row is malformed");
    assert_eq!(machine_rust.command, vec!["rust-analyzer".to_owned()]);
    let refusal = effective
        .held_lsp_servers
        .get("rust")
        .expect("malformed granted repo LSP row must still be held");
    assert_eq!(refusal.state(), crate::trust::ItemState::Unreadable);
}

#[test]
fn fast_suffix_held_check_respects_exact_resolving_profile() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        home.path(),
        "agents/home-fast.md",
        "---\ndescription: Home fast\nharness: codex\n---\nHome fast.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/writer.md",
        "---\ndescription: Held writer\nharness: claude\n---\nHeld.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/writer-fast.md",
        "---\ndescription: Granted writer fast\nharness: claude\n---\nGranted.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/home.md",
        "---\ndescription: Held home base\nharness: claude\n---\nHeld.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/other.md",
        "---\ndescription: Held other\nharness: claude\n---\nHeld.\n",
    );
    crate::trust::grant_item_with_roots(
        project.path(),
        home.path(),
        &ItemId::new(ItemKind::Agent, "writer-fast"),
    )
    .unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let effective = load_with_roots(&machine, project.path(), home.path()).unwrap();

    for allowed in ["writer-fast", "~writer-fast", "home-fast"] {
        effective
            .check_target_runnable(
                ProfileScope::Agents,
                allowed,
                &machine.agents.commands,
                None,
            )
            .unwrap_or_else(|err| {
                panic!("exact profile `{allowed}` must not be blocked by held base: {err}")
            });
    }
    let other_err = effective
        .check_target_runnable(
            ProfileScope::Agents,
            "other-fast",
            &machine.agents.commands,
            None,
        )
        .expect_err("unresolved other-fast must be held on agent:other");
    assert!(
        matches!(other_err, EffectiveConfigErr::Held(ref refusal)
            if refusal.held() == &ItemId::new(ItemKind::Agent, "other")),
        "{other_err}"
    );
}

#[test]
fn block_held_recorded_profile_strips_inline_role_and_fast_suffix() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        project.path(),
        ".rimz/agents/worker.md",
        "---\ndescription: Held worker\nharness: claude\n---\nHeld.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/writer.md",
        "---\ndescription: Held writer\nharness: claude\n---\nHeld.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/agents/writer-fast.md",
        "---\ndescription: Granted writer fast\nharness: claude\n---\nGranted.\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/workflow.js",
        "export default () => 1;\n",
    );
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/agents/runner.md",
        "---\ndescription: Embedded runner\nharness: claude\n---\nRun.\n",
    );
    crate::trust::grant_item_with_roots(
        project.path(),
        home.path(),
        &ItemId::new(ItemKind::Agent, "writer-fast"),
    )
    .unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let effective = load_with_roots(&machine, project.path(), home.path()).unwrap();

    for (recorded, expected_cmd) in [
        ("~worker:lead", "rimz trust grant agent:worker"),
        ("~worker-fast", "rimz trust grant agent:worker"),
        ("~worker-fast:lead", "rimz trust grant agent:worker"),
        ("ship~runner:lead", "rimz trust grant workflow:ship"),
        ("ship~runner-fast", "rimz trust grant workflow:ship"),
    ] {
        let err = effective
            .block_held_recorded_profile(recorded, ProfileScope::Agents)
            .expect_err(&format!("expected held refusal for {recorded}"));
        assert!(
            matches!(err, EffectiveConfigErr::Held(ref refusal)
                if refusal.grant_command() == expected_cmd),
            "{recorded}: {err}"
        );
    }
    for allowed in ["~writer-fast", "~writer-fast:lead"] {
        effective
            .block_held_recorded_profile(allowed, ProfileScope::Agents)
            .unwrap_or_else(|err| {
                panic!("granted exact recorded profile {allowed} must stay runnable: {err}")
            });
    }
}

#[test]
fn workflow_runnable_and_project_task_normalise_trailing_slash() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write_test_file(
        project.path(),
        ".rimz/workflows/ship/workflow.js",
        "export default () => 1;\n",
    );
    write_project_config(
        &project,
        r#"
[tasks.deploy]
kind = "workflow"
target = "ship/"
cron = "0 9 * * *"
"#,
    );
    let task_id = ItemId::new(ItemKind::Task, "deploy");
    crate::trust::grant_item_with_roots(project.path(), home.path(), &task_id).unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let effective = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let err = effective
        .check_workflow_runnable("ship/", Some(&task_id))
        .expect_err("trailing slash workflow target must be held on workflow:ship");
    assert!(
        matches!(err, EffectiveConfigErr::Held(ref refusal)
            if refusal.held() == &ItemId::new(ItemKind::Workflow, "ship")
                && refusal.requested() == Some(&task_id)),
        "{err}"
    );

    let loaded = load_project_tasks(project.path(), home.path()).expect("project tasks");
    let refusal = loaded
        .held
        .get("deploy")
        .expect("project workflow task with target `ship/` must be held on workflow:ship");
    assert_eq!(refusal.held(), &ItemId::new(ItemKind::Workflow, "ship"));
    assert_eq!(refusal.requested(), Some(&task_id));
}
