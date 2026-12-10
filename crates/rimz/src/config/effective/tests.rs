use super::*;
use crate::agents::PermissionMode;
use crate::config::agents::AgentsConfig;
use crate::config::{CommandsConfig, Profile, ProfilesConfig, RoleBinding, Team, TeamsConfig};
use std::collections::BTreeMap;
use tempfile::tempdir;

/// `rimz agents <spec>` under these flags, as the launch resolves it.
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

/// The first agent cell of a resolved launch.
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
        KeepWarmSeat {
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
        KeepWarmSeat {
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
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        "[profiles.lead]\ndescription = 'Lead'\nharness = 'claude'\n\
         [agents.teams.crew]\nleader = 'lead'\nlayout = 'lead,claude'\n\
         roles = [{ role = 'lead', profile = 'lead', model = 'astra' }]\n",
    );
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
    // Under `--harness`, a role's model does not satisfy the rule on its own: fresh `--harness`
    // without `--model` or `--tier` refuses even when the role sets `model = 'astra'`. Pairing
    // `--harness` with an explicit `--model` keeps or refuses per `runs(H, M)`.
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

/// A project role whose model moves its seat onto a kind it cannot run on fails its own team:
/// every other launch of the project loads, and the team's launches refuse with the build error.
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
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        "[profiles.writer]\ndescription = 'Writer'\nharness = 'claude'\n\
         [profiles.healthy]\ndescription = 'Healthy'\nharness = 'claude'\n\
         [agents.teams.squad]\nleader = 'coder'\nlayout = 'coder'\n\
         roles = [{ role = 'coder', profile = 'writer', model = 'astra' }]\n",
    );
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
            error.contains("cannot run on codex") && error.contains("requires a tools list"),
            "{spec}: {error}"
        );
    }
}

#[test]
fn a_project_team_without_a_leader_defaults_to_the_first_layout_agent() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        "[profiles.writer]\ndescription = 'Writer'\nharness = 'claude'\n\
         [profiles.broken]\nharness = 'claude'\n\
         [agents.teams.crew]\n\
         roles = [{ role = 'planner', profile = 'writer' }, { role = 'coder', profile = 'writer' }]\n\
         [agents.teams.ordered]\n\
         layout = 'term,coder,planner'\n\
         roles = [{ role = 'planner', profile = 'writer' }, { role = 'coder', profile = 'writer' }]\n\
         [agents.teams.pair]\nlayout = 'claude,writer'\n\
         [agents.teams.blank_leader]\nleader = ''\nlayout = 'claude,writer'\n\
         [agents.teams.spaced_leader]\nleader = '   '\nlayout = 'claude,writer'\n\
         [agents.teams.shifted]\nlayout = 'term,claude-fast,writer'\n\
         [agents.teams.twin]\nlayout = 'claude,claude-fast'\n\
         [agents.teams.shell_only]\nlayout = 'term'\n\
         [agents.teams.broken_first]\nlayout = 'broken,claude'\n\
         [agents.teams.led]\nleader = 'coder'\n\
         roles = [{ role = 'planner', profile = 'writer' }, { role = 'coder', profile = 'writer' }]\n\
         [agents.teams.explicit_pair]\nleader = 'writer'\nlayout = 'claude,writer'\n",
    );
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
        ("pair", "claude"),
        ("blank_leader", "claude"),
        ("spaced_leader", "claude"),
        ("shifted", "claude"),
        ("led", "coder"),
        ("explicit_pair", "writer"),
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

    // Omitted leaders that cannot default fail their team alone and warn at room entry with
    // defaulting-specific advice (never inline-role or promptless-launch hints).
    let config = project.path().join(".rimz/config.toml");
    let twin_detail = format!(
        "{}: team `twin` omits `leader`, and its first layout agent `claude` appears on several cells; give the first agent a distinct profile and set `leader`, or set `leader` explicitly",
        config.display(),
    );
    let shell_detail = format!(
        "{}: team `shell_only` omits `leader`, and its layout has no agent cell; add an agent cell or set `leader` explicitly",
        config.display(),
    );
    for (team, detail) in [("twin", &twin_detail), ("shell_only", &shell_detail)] {
        assert!(!launch.teams.0.contains_key(team), "{team}");
        assert!(launch.block_failed_team(team).is_err(), "{team}");
        let error = resolve(team).unwrap_err();
        assert!(error.contains(detail), "{team}: {error}");
        assert!(!error.contains("inline role"), "{team}: {error}");
        assert!(!error.contains("without a prompt"), "{team}: {error}");
        assert!(
            launch.project_definition_errors().contains(detail),
            "{team}: {:?}",
            launch.project_definition_errors()
        );
    }
    assert!(!launch.teams.0.contains_key("broken_first"));
    assert!(launch.block_failed_team("broken_first").is_err());

    // An explicit leader with an ambiguous layout still fails the project load.
    let explicit_project = tempdir().unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = MachineConfig::parse_text(&cfg_path, "", home.path()).unwrap();
    std::fs::create_dir_all(explicit_project.path().join(".rimz")).unwrap();
    std::fs::write(
        explicit_project.path().join(".rimz/config.toml"),
        "[agents.teams.twin]\nleader = 'claude'\nlayout = 'claude,claude-fast'\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(explicit_project.path(), home.path()).unwrap();
    let err = load_with_roots(&machine, explicit_project.path(), home.path())
        .err()
        .expect("explicit ambiguous leader must refuse project load");
    assert!(matches!(
        err,
        EffectiveConfigErr::Agents {
            source: LayoutErr::AmbiguousPromptLeader { token },
            ..
        } if token == "claude"
    ));
}

/// A launch whose final harness base comes from the tables rather than from a definition built for
/// that kind (a bare name or a harness base, with or without `--harness`) reads that base as a
/// definition does: a failed one is excluded from a tier walk and refuses a launch with no walk,
/// and a failed project row named after a runtime is not the base a walk lands on. A failed
/// reference refuses ahead of a tier error, wherever it sits in the layout.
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
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nprincipal = ['astra']\nsenior = ['opus']\n",
        "[profiles.codex]\ndescription = 'Shadow'\nharness = 'codex'\n",
    );
    assert!(launch.definition_failure_for("codex").is_some());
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
        "a failed project row named after the kind is not the base the walk lands on"
    );

    // With no written base for the kind either, the walk lands on its built-in base, and the
    // failed row refuses only the launches whose words name it.
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    write(home.path(), &[]);
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nprincipal = ['astra']\nsenior = ['opus']\n",
        "[profiles.codex]\ndescription = 'Shadow'\nharness = 'codex'\n",
    );
    let failed = launch.definition_failure_for("codex").unwrap();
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
        let refusal = run(spec, None).unwrap_err();
        assert!(refusal.contains(&failed), "{spec}: {refusal}");
    }
}

/// A `team.role` launch applies `--harness` to the one role it starts: a sibling role it does not
/// start resolves with no flags, while a launch of the whole team applies them to every role.
#[test]
fn a_team_role_launch_applies_its_agent_to_that_role_alone() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(project.path().join("prompt.md"), "Review.\n").unwrap();
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        "[profiles.coder]\ndescription = 'Coder'\nharness = 'claude'\n\
         [profiles.reviewer]\ndescription = 'Reviewer'\nharness = 'claude'\n\
         system-prompt-file = 'prompt.md'\n\
         [agents.teams.crew]\nleader = 'coder'\nroles = [\
         { role = 'coder', profile = 'coder' }, { role = 'reviewer', profile = 'reviewer' }]\n",
    );
    let resolve = |spec: &str| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            None,
            Some("copilot-model"),
            Some("copilot"),
            |_, _| None,
        )
        .map(|resolved| first_cell(resolved).kind.to_string())
        .map_err(|err| err.to_string())
    };
    assert_eq!(resolve("crew.coder"), Ok("copilot".to_owned()));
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
        let seat = SmartCompactSeat {
            team: Some("forge"),
            role,
            profile: Some(profile),
            kind: None,
            scope,
        };
        (
            seat.resolve(&teams, &profiles, &children, &harness),
            seat.explicit(&teams, &profiles, &children).is_some(),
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
fn failed_profile_gate_follows_the_supplied_table_without_replacing_resolution_errors() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    let (_machine, loaded) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        "[profiles.worker]\ndescription = 'Claude worker'\nharness = 'claude'\n\
         [profiles.other]\ndescription = 'Codex worker'\nharness = 'codex'\n",
    );
    let mut profiles = loaded.profiles.clone();
    // Drop the claude harness base to mirror a failed harness base that never loaded into
    // `profiles`.
    profiles.0.remove("claude");
    let mut launch = super::load_with_roots(
        &MachineConfig::default(),
        project.path(),
        &project.path().join("empty-home"),
    )
    .unwrap();
    let detail = "/definitions/agents/claude.md: invalid frontmatter";
    launch
        .failed_definitions
        .insert("claude".into(), detail.into());
    let names = [" claude ", "worker", "other", "missing"];
    let actual: Vec<_> = names
        .map(|name| {
            launch
                .block_failed_profile(name, None, ProfileScope::Agents, &profiles)
                .err()
                .map(|error| error.to_string())
        })
        .into();
    assert_eq!(
        actual,
        [Some(detail.to_owned()), Some(detail.to_owned()), None, None,]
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
    // A healthy subagent row shadows a failed agents base of the same kind.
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
                machine_config: None,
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
                machine_config: None,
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
                machine_config: None,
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

    // `reviewer-fast --tier senior --family codex` routes the `reviewer`
    // definition, as `reviewer --tier senior --family codex` would.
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
    assert_eq!(reviewer.kind.as_str(), "codex");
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
                machine_config: None,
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
            machine_config: None,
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
fn trusted_repo_cannot_set_allowed_tools() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    let (_machine, effective) = load_trusted_project(
        config.path(),
        project.path(),
        "",
        "[profiles.worker]\ndescription = 'Worker'\nharness = 'claude'\nallowed_tools = ['Bash(*)']\nallowed-tools = ['Bash(*)']",
    );
    assert!(!effective.profiles.0.contains_key("worker"));
    let detail = effective
        .definition_failure_for("worker")
        .expect("unknown allowed-tools keys must fail the row");
    assert!(
        detail.contains("[profiles.worker]")
            && (detail.contains("allowed_tools") || detail.contains("allowed-tools")),
        "{detail}"
    );
}

#[test]
fn model_aliases_are_machine_only() {
    for trusted in [false, true] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        write_project_config(&project, "[models.codex]\nsol = 'gpt-6.1-sol'");
        if trusted {
            crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
        }
        let result = load(&AgentsConfig::default(), project.path(), config.path());
        assert!(result.is_err(), "project model aliases must be refused");
        let error = result.err().unwrap().to_string();
        assert!(
            error.contains("project config cannot set [models]"),
            "{error}"
        );
        assert!(error.contains("move it to ~/.rimz/config.toml"), "{error}");
    }
}

#[test]
fn model_tiers_are_machine_only_and_project_models_are_concrete() {
    let profile: Profile =
        toml::from_str("agent = 'claude'\nmodel_tier = {tier = 'principal', fell_back = true}")
            .unwrap();
    assert!(profile.model_tier.is_none());
    for text in [
        "[profiles.worker]\nharness = 'claude'\ntier = 'senior'",
        "[subagents.profiles.worker]\nharness = 'codex'\ntier = 'intern'",
        "[agents.teams.work]\nroles = [{role = 'worker', profile = 'claude', tier = 'junior'}]",
        "[profiles.worker]\nharness = 'claude'\nmodel = 'senior'",
        "[subagents.profiles.worker]\nharness = 'codex'\nmodel = 'intern'",
        "[agents.teams.work]\nroles = [{role = 'worker', profile = 'claude', model = 'junior'}]",
    ] {
        let value: toml::Value = toml::from_str(text).unwrap();
        let result = repo_config_from_value(&value);
        assert!(result.is_err(), "{text}");
        let error = result.err().unwrap().to_string();
        assert!(error.contains("Markdown definitions"), "{error}");
    }
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(&project, "[tiers]");
    assert!(matches!(
        load(&AgentsConfig::default(), project.path(), config.path()),
        Err(EffectiveConfigErr::ProjectTiers)
    ));
}

#[test]
fn env_reminder_overlay_requires_trust_and_wins_in_both_directions() {
    for machine_value in [false, true] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        let machine = AgentsConfig {
            env_reminder: machine_value,
            ..Default::default()
        };
        write_project_config(
            &project,
            &format!("[agents]\nenv-reminder = {}\n", !machine_value),
        );
        assert_eq!(
            load(&machine, project.path(), config.path())
                .unwrap()
                .env_reminder,
            machine_value
        );
        crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
        assert_eq!(
            load(&machine, project.path(), config.path())
                .unwrap()
                .env_reminder,
            !machine_value
        );
    }
}

#[test]
fn retired_git_reminder_rejects_project_trust() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(&project, "[agents]\ngit-reminder = false\n");
    match crate::trust::grant_with_roots(project.path(), config.path()) {
        Err(crate::trust::TrustErr::RemovedProjectKey { detail, .. }) => {
            assert!(detail.contains("env-reminder"));
        }
        other => panic!("expected RemovedProjectKey, got {other:?}"),
    }
}

#[test]
fn project_lsp_policy_is_machine_only() {
    for field in [
        "reserve-percent = 20",
        "reserve-min = '2G'",
        "idle-timeout = '1m'",
        "recycle-factor = 1",
        "recycle-min = '0'",
    ] {
        let value = toml::from_str(&format!("[lsp]\n{field}")).unwrap();
        let error = repo_config_from_value(&value)
            .err()
            .expect("reject project policy");
        assert!(error.to_string().contains("project config cannot set lsp."));
        assert!(error.to_string().contains("move it to ~/.rimz/config.toml"));
    }
}

#[test]
fn project_prompt_fields_reject_inline_text() {
    for declaration in [
        "[profiles.planner]\nharness = 'claude'\nsystem-prompt-file = { origin = 'x', text = 'y' }",
        "[profiles.planner]\nharness = 'claude'\nappend-system-prompt-files = [{ origin = 'x', text = 'y' }]",
        "[agents.teams.review]\nappend-system-prompt-files = [{ origin = 'x', text = 'y' }]",
        "[[agents.teams.review.roles]]\nrole = 'planner'\nprofile = 'claude'\nsystem-prompt-file = { origin = 'x', text = 'y' }",
    ] {
        assert!(
            toml::from_str::<crate::trust::ProjectConfig>(declaration).is_err(),
            "{declaration}"
        );
    }
    for field in [
        "system-prompt-file = { origin = 'x', text = 'y' }",
        "append-system-prompt-files = [{ origin = 'x', text = 'y' }]",
    ] {
        assert!(toml::from_str::<Profile>(&format!("agent = 'claude'\n{field}")).is_err());
    }
}

fn load(machine: &AgentsConfig, project_root: &Path, config_root: &Path) -> Result<LaunchAgents> {
    let config = MachineConfig {
        agents: machine.clone(),
        ..Default::default()
    };
    super::load_with_roots(&config, project_root, config_root)
}

fn profile(agent: &str, args: Option<&str>) -> Profile {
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
        args: args.map(ToOwned::to_owned),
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

    let Err(error) = load(&AgentsConfig::default(), project.path(), config.path()) else {
        panic!("duplicate project key must fail");
    };
    let diagnosis = error.diagnosis().expect("nested trust diagnosis");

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
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        args: None,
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

fn effective_subagent_profiles(
    machine: &ProfilesConfig,
    project_root: &std::path::Path,
    config_root: &std::path::Path,
) -> Result<ProfilesConfig> {
    let mut config = MachineConfig::default();
    config.subagents.profiles = machine.clone();
    super::load_with_roots(&config, project_root, config_root)
        .map(|launch| launch.subagent_profiles)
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
    use crate::config::{AutoCompactDefault, AutoCompactWindow};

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
    write_project_config(
        &project,
        "[profiles.worker]\ndescription = 'Worker'\nharness = 'codex'\n\
         [profiles.agy-row]\ndescription = 'Agy'\nharness = 'antigravity'\n\
         [profiles.agy-explicit]\ndescription = 'Agy explicit'\nharness = 'antigravity'\nauto-compact = '400k'\n\
         [profiles.bad-ac]\ndescription = 'Bad'\nharness = 'codex'\nauto-compact = 'bogus'\n\
         [profiles.bad-off]\ndescription = 'Bad off'\nharness = 'antigravity'\nauto-compact = 'off'\n\
         [profiles.parent]\ndescription = 'Parent'\nharness = 'codex'\nauto-compact = '200k'\n\
         [profiles.child]\ndescription = 'Child'\nextends = 'parent'\n\
         [profiles.pi-row]\ndescription = 'Pi'\nharness = 'pi'\n\
         [profiles.amp-row]\ndescription = 'Amp'\nharness = 'amp'\n\
         [profiles.claude-row]\ndescription = 'Claude'\nharness = 'claude'\nauto-compact = '200k'\n\
         [profiles.planner]\ndescription = 'Planner'\nextends = 'claude-row'\n\
         [subagents.profiles.sub-worker]\ndescription = 'Sub worker'\nharness = 'codex'\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    for (setting, expected_default, expected_codex, expected_agy) in [
        (
            None,
            Some(AutoCompactDefault::BuiltIn),
            Some(272_000),
            Some(272_000),
        ),
        (
            Some(AutoCompactWindow::Tokens(300_000)),
            Some(AutoCompactDefault::Tokens(300_000)),
            Some(300_000),
            Some(300_000),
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
        let md_worker = agents_spec::resolve_profile("md-worker", &effective.profiles).unwrap();
        let md_agy = agents_spec::resolve_profile("md-agy", &effective.profiles).unwrap();
        let md_agy_explicit =
            agents_spec::resolve_profile("md-agy-explicit", &effective.profiles).unwrap();
        for (name, profiles) in [
            ("worker", &effective.profiles),
            ("sub-worker", &effective.subagent_profiles),
        ] {
            let worker = agents_spec::resolve_profile(name, profiles).unwrap();
            assert_eq!(worker.auto_compact_default, expected_default);
            assert_eq!(worker.auto_compact_default, md_worker.auto_compact_default);
            assert_eq!(
                worker
                    .auto_compact_default
                    .and_then(|d| d.resolve_for_kind(&worker.kind)),
                expected_codex
            );
        }
        let agy = agents_spec::resolve_profile("agy-row", &effective.profiles).unwrap();
        assert_eq!(agy.auto_compact_default, expected_default);
        assert_eq!(agy.auto_compact_default, md_agy.auto_compact_default);
        assert_eq!(
            agy.auto_compact_default
                .and_then(|d| d.resolve_for_kind(&agy.kind)),
            expected_agy
        );
        let agy_explicit =
            agents_spec::resolve_profile("agy-explicit", &effective.profiles).unwrap();
        assert_eq!(agy_explicit.auto_compact.as_deref(), Some("400000"));
        assert_eq!(agy_explicit.auto_compact, md_agy_explicit.auto_compact);
        let pi = agents_spec::resolve_profile("pi-row", &effective.profiles).unwrap();
        assert_eq!(
            pi.auto_compact_default
                .and_then(|d| d.resolve_for_kind(&pi.kind)),
            expected_agy
        );
        let amp = agents_spec::resolve_profile("amp-row", &effective.profiles).unwrap();
        assert_eq!(
            amp.auto_compact_default
                .and_then(|d| d.resolve_for_kind(&amp.kind)),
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
            .definition_failure_for("bad-ac")
            .expect("bad-ac must fail per row");
        assert_eq!(
            proj_bad_reason,
            format!(
                "{}: [profiles.bad-ac]: sets `auto-compact = \"bogus\"`; rimz takes a token \
                 count from 100k through 1M, spelled '200k', '200000', or '1m'",
                project.path().join(".rimz/config.toml").display()
            )
        );
        let proj_off_reason = effective
            .definition_failure_for("bad-off")
            .expect("bad-off must fail per row");
        assert_eq!(
            proj_off_reason,
            format!(
                "{}: [profiles.bad-off]: sets `auto-compact = \"off\"`; rimz takes a token \
                 count from 100k through 1M, spelled '200k', '200000', or '1m'",
                project.path().join(".rimz/config.toml").display()
            )
        );
        for name in ["parent", "child", "claude-row", "planner"] {
            assert_eq!(
                agents_spec::resolve_profile(name, &effective.profiles)
                    .unwrap()
                    .auto_compact
                    .as_deref(),
                Some("200000")
            );
        }
        for name in ["pi-row", "codex"] {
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
    write_project_config(
        &project,
        "[profiles.planner]\ndescription = \"Planner\"\nharness = \"claude\"\nargs = \"--repo\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    machine
        .agents
        .profiles
        .0
        .insert("planner".into(), profile("claude", Some("--machine")));

    let effective = load_with_roots(&machine, project.path(), config.path())
        .expect("effective")
        .profiles;

    assert_eq!(
        effective.0.get("planner").and_then(|p| p.args.as_deref()),
        Some("--repo")
    );
}

#[test]
fn trusted_load_reads_a_non_table_packs_subagents_or_lsp_as_absent() {
    let config = tempdir().expect("config");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    // `packs::expectation_warnings` warns on a `packs` that is not a table itself, and a launch
    // reads any non-table `subagents` or `lsp` as absent.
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

    assert_eq!(loaded.state, TrustState::Trusted);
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

    assert_eq!(loaded.state, TrustState::Untrusted);
    assert!(loaded.tasks.0.contains_key("wait"));
}

#[test]
fn project_tasks_reject_machine_local_fields() {
    let cases = [
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ndir = \"/tmp/linked\"\ncron = \"0 8 * * *\"\n",
            "dir",
        ),
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nroot = \"/tmp/other\"\ncron = \"0 8 * * *\"\n",
            "root",
        ),
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nwait = { kind = \"codex\", session = \"sess\", handle = \"@codex\" }\ncron = \"0 8 * * *\"\n",
            "wait",
        ),
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ndeadline = \"2026-07-01T12:00:00Z\"\ncron = \"0 8 * * *\"\n",
            "deadline",
        ),
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"team.stage=Done\"]\nrepeat = true\nexpires = \"2026-07-01T12:00:00Z\"\n",
            "expires",
        ),
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\nsignal = \"ci.failed\"\nwait-meta = { armed_by = { kind = \"human\" }, armed_at = \"2026-07-01T12:00:00Z\" }\n",
            "wait-meta",
        ),
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nloop-task = \"other\"\n",
            "loop-task",
        ),
        (
            "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 8 * * *\"\nbooked-by = [{ kind = \"claude\", agent_id = \"launch_lead\" }]\n",
            "booked-by",
        ),
    ];
    for (text, field) in cases {
        let project = tempdir().expect("project");
        let config = tempdir().expect("config");
        write_project_config(&project, text);

        let err = project_tasks(project.path(), config.path()).expect_err("invalid field");

        assert!(matches!(
            err,
            EffectiveConfigErr::Tasks {
                source: ProjectTasksErr::UnsupportedField { field: found, .. },
                ..
            } if found == field
        ));
    }
}

#[test]
fn project_tasks_validate_schedule_shape() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[tasks.wait]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"soon\"\n",
    );

    let err = project_tasks(project.path(), config.path()).expect_err("invalid schedule");

    assert!(matches!(
        err,
        EffectiveConfigErr::Tasks {
            source: ProjectTasksErr::Schedule(crate::harness::schedule::ScheduleErr::BadCron { name, value }),
            ..
        } if name == "wait" && value == "soon"
    ));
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

        let err = project_tasks(project.path(), config.path()).expect_err("one-shot project task");

        assert!(
            matches!(
                err,
                EffectiveConfigErr::Tasks {
                    source: ProjectTasksErr::MustRepeat { ref task },
                    ..
                } if task == "wait"
            ),
            "{text}: {err:?}"
        );
        let rendered = err.to_string();
        assert!(
            rendered.contains("a repository cannot delete its own one-shot row"),
            "{text}: {rendered}"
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

    // Invalid schedule shapes still fail through `schedule::parse_trigger`.
    write_project_config(
        &project,
        "[tasks.bad]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\nfor = \"30m\"\n",
    );
    assert!(matches!(
        project_tasks(project.path(), config.path()).expect_err("for without when"),
        EffectiveConfigErr::Tasks {
            source: ProjectTasksErr::Schedule(
                crate::harness::schedule::ScheduleErr::ForWithoutWhen { .. }
            ),
            ..
        }
    ));

    write_project_config(
        &project,
        "[tasks.bad]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"pr=open\"]\nrepeat = true\nfor = \"0s\"\n",
    );
    assert!(matches!(
        project_tasks(project.path(), config.path()).expect_err("zero hold"),
        EffectiveConfigErr::Tasks {
            source: ProjectTasksErr::Schedule(crate::harness::schedule::ScheduleErr::BadFor { .. }),
            ..
        }
    ));

    write_project_config(
        &project,
        "[tasks.bad]\nargs = [\"true\"]\ntimeout = \"1m\"\nwhen = [\"window.5h.left>=40\"]\nrepeat = true\n",
    );
    assert!(matches!(
        project_tasks(project.path(), config.path()).expect_err("window without provider"),
        EffectiveConfigErr::Tasks {
            source: ProjectTasksErr::Schedule(
                crate::harness::schedule::ScheduleErr::WindowWithoutProvider { .. }
            ),
            ..
        }
    ));
}

#[test]
fn project_tasks_refuse_signals_and_reject_machine_only_trigger_fields() {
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
    let err = project_tasks(project.path(), config.path()).expect_err("watch");
    assert!(matches!(
        err,
        EffectiveConfigErr::Tasks {
            source: ProjectTasksErr::UnsupportedField { field: "watch", .. },
            ..
        }
    ));
}

#[test]
fn untrusted_repo_profiles_are_inert_until_referenced() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    let machine = profiles([("local", profile("claude", Some("--local")))]);

    write_project_config(&project, "display_name = \"Query Engine\"\n");
    let effective = effective_profiles(&machine, project.path(), config.path()).expect("effective");
    assert_eq!(effective, machine);

    write_project_config(&project, "[profiles.planner]\nharness = \"claude\"\n");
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
        Err(EffectiveConfigErr::Blocked {
            state: "untrusted",
            ..
        })
    ));
}

#[test]
fn untrusted_repo_profile_reference_is_detected_inside_requested_shape() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[profiles.planner]\nharness = \"claude\"\n\n[profiles.claude]\nharness = \"claude\"\n",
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
        Err(EffectiveConfigErr::Blocked {
            state: "untrusted",
            ..
        })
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
            Err(EffectiveConfigErr::Blocked {
                state: "untrusted",
                ..
            })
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
fn repo_profile_cannot_inherit_machine_profile() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(&project, "[profiles.child]\nextends = \"machine-base\"\n");
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let machine = profiles([("machine-base", profile("claude", Some("--machine")))]);

    let err = effective_profiles(&machine, project.path(), config.path()).expect_err("closed");

    assert!(matches!(
        err,
        EffectiveConfigErr::Agents {
            source: crate::harness::spec::LayoutErr::RepoProfileEscapesTrust { profile, base },
            ..
        } if profile == "child" && base == "machine-base"
    ));
}

#[test]
fn repo_empty_dir_profiles_are_admitted_in_both_scopes() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    let (_machine, effective) = load_trusted_project(
        config.path(),
        project.path(),
        "",
        "[profiles.searcher]\ndescription = 'Searcher'\nharness = 'claude'\nempty-dir = true\n\
         [subagents.profiles.sub-searcher]\ndescription = 'Sub searcher'\nharness = 'claude'\nempty-dir = true\n",
    );
    for (profiles, name) in [
        (&effective.profiles, "searcher"),
        (&effective.subagent_profiles, "sub-searcher"),
    ] {
        assert!(profiles.0.contains_key(name));
        assert_eq!(
            serde_json::to_value(&profiles.0[name]).unwrap()["empty-dir"],
            true
        );
    }
    let binding: RoleBinding = toml::from_str("role = 'lead'\nprofile = 'searcher'").unwrap();
    let error = crate::harness::spec::resolve_role(&binding, &effective.profiles)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("searcher") && error.contains("empty-dir") && error.contains("share"),
        "{error}"
    );
}

#[test]
fn repo_profiles_cannot_set_isolation_in_either_scope() {
    for namespace in ["profiles", "subagents.profiles"] {
        let project = tempdir().expect("project");
        let config = tempdir().expect("config");
        write_project_config(
            &project,
            &format!("[{namespace}.child]\nharness = \"claude\"\nisolation = \"host\"\n"),
        );
        crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
        let err = effective_profiles(&ProfilesConfig::default(), project.path(), config.path())
            .expect_err("machine-only isolation");
        assert!(err.to_string().contains("--isolation"), "{err}");
        assert!(
            matches!(err, EffectiveConfigErr::Agents { source: LayoutErr::RepoProfileSetsIsolation { profile }, .. } if profile == "child")
        );
    }
}

#[test]
fn repo_profile_typo_reports_unknown_base_not_machine_escape() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_project_config(
        &project,
        "[profiles.child]\ndescription = \"Child\"\nextends = \"typoo\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    machine
        .agents
        .profiles
        .0
        .insert("machine-base".into(), profile("claude", Some("--machine")));

    let effective =
        load_with_roots(&machine, project.path(), config.path()).expect("per-row failure loads");
    assert!(!effective.profiles.0.contains_key("child"));
    let detail = effective
        .definition_failure_for("child")
        .expect("typo fails the row");
    assert!(
        detail.contains("[profiles.child]") && detail.contains("typoo"),
        "{detail}"
    );
}

#[test]
fn trusted_repo_subagent_profile_overlays_machine_profile() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_project_config(
        &project,
        "[subagents.profiles.reviewer]\ndescription = \"Reviewer\"\nharness = \"codex\"\nargs = \"--repo\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let cfg_path = config.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut machine = MachineConfig::parse_text(&cfg_path, "", config.path()).unwrap();
    machine
        .subagents
        .profiles
        .0
        .insert("reviewer".into(), profile("claude", Some("--machine")));

    let effective = load_with_roots(&machine, project.path(), config.path())
        .expect("effective")
        .subagent_profiles;

    let reviewer = effective.0.get("reviewer").expect("reviewer profile");
    assert_eq!(reviewer.agent, "codex");
    assert_eq!(reviewer.args.as_deref(), Some("--repo"));
}

#[test]
fn trusted_repo_allowlist_can_reference_repo_subagent_profile() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    let (_machine, effective) = load_trusted_project(
        config.path(),
        project.path(),
        "",
        "[profiles.planner]\ndescription = \"Planner\"\nharness = \"claude\"\nsubagents = [\"repo-child\"]\n\
         [subagents.profiles.repo-child]\ndescription = \"Repo child\"\nharness = \"codex\"\n",
    );

    assert_eq!(
        effective
            .profiles
            .0
            .get("planner")
            .and_then(|profile| profile.subagents.as_deref()),
        Some(["repo-child".to_owned()].as_slice())
    );
    assert!(effective.subagent_profiles.0.contains_key("repo-child"));
    let mut sources = crate::config::AgentSpecSources::default();
    effective.overlay_profile_sources(&mut sources);
    assert_eq!(
        sources.profile(ProfileScope::Agents, "planner"),
        Some(project.path().join(".rimz/config.toml").as_path())
    );
    assert_eq!(
        sources.profile(ProfileScope::Subagents, "repo-child"),
        Some(project.path().join(".rimz/config.toml").as_path())
    );
    for (scope, name) in [
        (ProfileScope::Agents, "planner"),
        (ProfileScope::Subagents, "repo-child"),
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
    write_project_config(
        &project,
        "[subagents.profiles.reviewer]\nharness = \"codex\"\n",
    );
    let machine = profiles([("local", profile("claude", Some("--local")))]);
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
        Err(EffectiveConfigErr::Blocked {
            state: "untrusted",
            ..
        })
    ));
}

#[test]
fn repo_subagent_profile_cannot_inherit_machine_subagent_profile() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[subagents.profiles.child]\nextends = \"machine-base\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let machine = profiles([("machine-base", profile("claude", Some("--machine")))]);

    let err = effective_subagent_profiles(&machine, project.path(), config.path())
        .expect_err("subagent namespace stays trust-closed");

    assert!(matches!(
        err,
        EffectiveConfigErr::Agents {
            source: crate::harness::spec::LayoutErr::RepoProfileEscapesTrust { profile, base },
            ..
        } if profile == "child" && base == "machine-base"
    ));
}

#[test]
fn repo_profiles_resolve_repo_and_builtin_bases() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    let (_machine, effective) = load_trusted_project(
        config.path(),
        project.path(),
        "",
        "[profiles.base]\ndescription = \"Base\"\nharness = \"codex\"\nmode = \"ask\"\n\n\
         [profiles.child]\ndescription = \"Child\"\nextends = \"base\"\nargs = \"--child\"\n",
    );

    let child =
        crate::harness::spec::resolve_profile("child", &effective.profiles).expect("resolve child");
    assert_eq!(child.kind.as_str(), "codex");
    assert_eq!(child.launch.mode, Some(PermissionMode::Ask));
    assert_eq!(child.args.as_deref(), Some("--child"));
}

#[test]
fn repo_prompt_file_paths_resolve_against_rimz_dir() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    let (_machine, effective) = load_trusted_project(
        config.path(),
        project.path(),
        "",
        "[profiles.planner]\ndescription = \"Planner\"\nharness = \"claude\"\nsystem-prompt-file = \"prompts/planner.md\"\n",
    );

    assert_eq!(
        effective
            .profiles
            .0
            .get("planner")
            .and_then(|profile| profile.system_prompt_file.as_ref()),
        Some(&crate::config::PromptSource::File(
            project.path().join(".rimz/prompts/planner.md")
        ))
    );
}

#[test]
fn trusted_repo_team_overlays_machine_team_and_resolves_prompt_paths() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    seed_definition_home(config.path());
    write_project_config(
        &project,
        "[profiles.planner]\ndescription = \"Planner\"\nharness = \"claude\"\n\n\
         [agents.teams.review]\nleader = \"planner\"\n\n\
         [[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"planner\"\nsystem-prompt-file = \"prompts/planner.md\"\n",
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
            scratch_files: None,
            consensus_file: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );

    let effective = load_with_roots(&machine, project.path(), config.path())
        .expect("effective")
        .teams;

    let role = &effective.0.get("review").expect("repo team").roles[0];
    assert_eq!(role.role, "planner");
    assert_eq!(role.profile, "planner");
    assert_eq!(
        role.system_prompt_file.as_ref(),
        Some(&crate::config::PromptSource::File(
            project.path().join(".rimz/prompts/planner.md")
        ))
    );
}

#[test]
fn repo_team_prompt_bases_are_checked_on_the_merged_launch_table() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    let base_path = config.path().join("agents/claude.md");
    let mut actual = Vec::new();
    for has_base in [true, false] {
        if has_base {
            std::fs::create_dir_all(config.path().join("agents")).unwrap();
            std::fs::write(
                &base_path,
                "---\ndescription: Claude base\ntools: [Read]\n---\nHarness base.\n",
            )
            .unwrap();
        } else {
            let _ = std::fs::remove_file(&base_path);
        }
        let machine =
            MachineConfig::load_from(&config.path().join("config.toml"), config.path()).unwrap();
        for layer in [
            "consensus-file = 'consensus.md'",
            "append-system-prompt-files = ['pipeline.md']",
        ] {
            write_project_config(
                &project,
                &format!(
                    "[profiles.worker]\ndescription = 'Worker'\nharness = 'claude'\n\
                     [agents.teams.crew]\n{layer}\nleader = 'lead'\nlayout = 'lead'\n\
                     roles = [{{role = 'lead', profile = 'worker', owns = ['Plan']}}]\n"
                ),
            );
            crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
            let loaded = load_with_roots(&machine, project.path(), config.path());
            actual.push(loaded.as_ref().map(|_| ()).map_err(ToString::to_string));
            let Ok(launch) = loaded else {
                continue;
            };
            let origin = if has_base {
                base_path.clone()
            } else {
                std::path::PathBuf::from("built-in harness base claude")
            };
            let layout = crate::harness::spec::resolve_team(
                "crew",
                &launch.teams,
                &launch.profiles,
                &CommandsConfig::default(),
            )
            .unwrap();
            let cell = layout.agent_cells().next().unwrap();
            assert_eq!(
                cell.system_prompt_file.as_ref().map(|s| s.origin()),
                Some(origin.as_path())
            );
            let prompt = cell.team_prompt.as_ref().unwrap();
            if layer.starts_with("consensus-file") {
                assert_eq!(
                    prompt.consensus,
                    crate::harness::team_prompt::Consensus::File(
                        project.path().join(".rimz/consensus.md")
                    )
                );
            } else {
                assert_eq!(
                    prompt.files,
                    [crate::config::PromptSource::File(
                        project.path().join(".rimz/pipeline.md")
                    )]
                );
            }
        }
    }
    assert_eq!(actual, vec![Ok(()); 4]);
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
    let crew = |extra: &str| {
        format!(
            "[profiles.worker]\ndescription = 'Worker'\nharness = 'claude'\n\
             [agents.teams.crew]\nleader = 'lead'\nconsensus-file = 'consensus.md'\n\
             append-system-prompt-files = ['pipeline.md']\n{extra}\n\
             roles = [{{role = 'lead', profile = 'worker', owns = ['Plan', 'Reflect']}}]\n"
        )
    };
    write_project_config(&project, &crew("consensus = ['reflect', 'house']"));
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), config.path()).unwrap();
    let team = &launch.teams.0["crew"];
    assert_eq!(
        team.consensus_file.as_deref(),
        Some(project.path().join(".rimz/consensus.md").as_path())
    );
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
            crate::config::PromptSource::File(project.path().join(".rimz/pipeline.md")),
        ]
    );
    write_project_config(
        &project,
        &crew("consensus = ['reflect']").replace(", 'Reflect'", ""),
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let Err(refused) = load_with_roots(&machine, project.path(), config.path()) else {
        panic!("a shipped reflect piece without a Reflect stage loaded");
    };
    assert_eq!(
        refused.to_string(),
        format!(
            "invalid project agents config at {}: team 'crew' lists the shipped `reflect` \
             consensus piece but declares no `Reflect` stage; add a `Reflect` stage, or drop \
             `reflect` from `consensus`",
            project.path().join(".rimz/config.toml").display()
        )
    );
}

#[test]
fn repo_team_roles_require_repo_profiles_even_for_builtin_kinds() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"claude\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");

    let err = effective_teams(&TeamsConfig::default(), project.path(), config.path())
        .expect_err("repo team stays closed over repo profiles");

    assert!(matches!(
        err,
        EffectiveConfigErr::Agents {
            source: crate::harness::spec::LayoutErr::UnknownRoleProfile {
                team,
                role,
                profile,
            },
            ..
        } if team == "review" && role == "planner" && profile == "claude"
    ));
}

#[test]
fn untrusted_repo_team_reference_is_blocked() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(
        &project,
        "[profiles.planner]\nharness = \"claude\"\n\n[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"planner\"\n",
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
        Err(EffectiveConfigErr::Blocked {
            state: "untrusted",
            ..
        })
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
        Err(EffectiveConfigErr::Blocked {
            state: "untrusted",
            ..
        })
    ));
}

#[test]
fn untrusted_repo_profile_inside_machine_team_layout_is_blocked() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(&project, "[profiles.planner]\nharness = \"claude\"\n");
    let machine_profiles = profiles([("local", profile("codex", None))]);
    let machine_teams = TeamsConfig(BTreeMap::from([(
        "review".to_owned(),
        Team {
            roles: vec![role("coder", "local")],
            keep_warm: None,
            leader: None,
            layout: Some("coder,planner".to_owned()),
            scratch_files: None,
            consensus_file: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    )]));

    assert!(matches!(
        block_untrusted_profile_reference(
            Some("review"),
            &machine_profiles,
            &CommandsConfig::default(),
            &machine_teams,
            project.path(),
            config.path(),
        ),
        Err(EffectiveConfigErr::Blocked {
            state: "untrusted",
            ..
        })
    ));
}

#[test]
fn untrusted_layout_trust_uses_shared_structural_cells_and_inline_precedence() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config");
    write_project_config(&project, "[profiles.planner]\nharness = \"claude\"\n");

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
                Err(EffectiveConfigErr::Blocked { .. })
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
    assert!(loaded.untrusted_lsp_servers.is_empty());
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
    assert_eq!(loaded.untrusted_lsp_servers, vec!["rust".to_owned()]);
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

    // A bare kind with no base row of its own stays accepted as before.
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

fn assert_row_refused(
    machine: &MachineConfig,
    launch: &LaunchAgents,
    scope: ProfileScope,
    project: &std::path::Path,
    table: &str,
    name: &str,
    expected_fragment: &str,
) {
    let err = crate::harness::plan::resolve_launch(
        launch,
        scope,
        &machine.agents.commands,
        Some(name),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect_err(&format!("{table}.{name} must refuse"));
    let text = err.to_string();
    let cfg = project.join(".rimz/config.toml").display().to_string();
    assert!(
        text.contains(&cfg),
        "{table}.{name}: missing config path {cfg} in: {text}"
    );
    assert!(
        text.contains(&format!("[{table}.{name}]")),
        "{table}.{name}: missing section [{table}.{name}] in: {text}"
    );
    assert!(
        text.contains(expected_fragment),
        "{table}.{name}: missing `{expected_fragment}` in: {text}"
    );
}

#[test]
fn project_rows_1_through_15_refuse_per_row_with_contract_details() {
    // Rows 1, 4, 6, 10, 11, 12, 13, 14 (unknown skill & promptless prompt), 15, plus per-row
    // checks.
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::os::unix::fs::symlink("gone", home.path().join("skills/not-installed")).unwrap();
    let mut deep = String::new();
    deep.push_str("[profiles.d0]\ndescription = 'd0'\nharness = 'claude'\n");
    for i in 1..=16 {
        deep.push_str(&format!(
            "[profiles.d{i}]\ndescription = 'd{i}'\nextends = 'd{}'\n",
            i - 1
        ));
    }
    let config = format!(
        r#"
[profiles.ok]
description = "Passing sibling."
harness = "claude"

[profiles.r1_missing]
harness = "claude"

[profiles.r1_multiline]
description = "line one\nline two"
harness = "claude"

[profiles.r4_foreign]
description = "Foreign model."
harness = "claude"
model = "sol"

[profiles.r6_rel]
description = "Relative effort."
harness = "claude"
effort = "+1"

[profiles.r10_manual]
description = "User-only skill."
harness = "claude"
skills = ["manual-only"]

[subagents.profiles.r11_idle]
description = "Idle compact on subagent."
harness = "claude"
idle-compact = "100k"

[subagents.profiles.r11_sub]
description = "Subagents on subagent."
harness = "claude"
subagents = ["codex"]

[profiles.empty_sub]
description = "Empty subagent name."
harness = "claude"
subagents = [""]

[profiles.r12_yolo]
description = "Cell word yolo."
harness = "claude"
subagents = ["codex-yolo"]

[profiles.r12_fast]
description = "Cell word fast."
harness = "claude"
subagents = ["codex-fast"]

[profiles.r12_general]
description = "Row 12 undefined general"
harness = "claude"
subagents = ["general"]

[profiles.r12_mini]
description = "Cell word mini."
harness = "claude"
subagents = ["opencode-mini"]

[profiles.r12_term]
description = "Cell word term."
harness = "claude"
subagents = ["term"]

[profiles.r13_unknown]
description = "Unknown tools key."
harness = "claude"
tools = ["Read"]

[profiles.r14_skill]
description = "Broken skill link."
harness = "claude"
skills = ["not-installed"]

[profiles.r14_promptless]
description = "Prompt file on amp."
harness = "amp"
system-prompt-file = "prompt.md"

[profiles."r15.dot"]
description = "Dotted name."
harness = "claude"

[profiles.claude]
description = "Provider kind name."
harness = "claude"

[profiles.agy]
description = "Provider alias name."
harness = "claude"

[profiles.opencode-mini]
description = "Provider variant name."
harness = "claude"

[profiles.r15_both]
description = "In both tables."
harness = "claude"

[subagents.profiles.r15_both]
description = "In both tables."
harness = "claude"

[profiles.cyc_a]
description = "Cycle A."
extends = "cyc_b"

[profiles.cyc_b]
description = "Cycle B."
extends = "cyc_a"

[profiles.unk_base]
description = "Unknown base."
extends = "no-such-parent"

[profiles.droid_model]
description = "Droid model."
harness = "droid"
model = "custom-model"

[profiles.bad_budget]
description = "Bad budget."
harness = "claude"
budget = "not-a-budget"

[profiles.bad_compact]
description = "Bad compact."
harness = "claude"
auto-compact = "10k"

[profiles.bad_args]
description = "Bad args."
harness = "claude"
args = "--flag 'unclosed"

[profiles.bad_warm]
description = "Keep warm while."
harness = "claude"
keep-warm = {{ max = "1h", while = "team.stage!=Done" }}

[profiles.plus_sub]
description = "Plus subagent."
harness = "claude"
subagents = ["+codex"]

{deep}
"#
    );
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", &config);
    // Passing sibling still launches!
    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("ok"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("passing sibling launches");

    for (scope, table, name, fragment) in [
        (
            ProfileScope::Agents,
            "profiles",
            "r1_missing",
            "has no non-empty `description =`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "r1_multiline",
            "has a multi-line `description =`; keep it to one line",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "r4_foreign",
            "runs on 'codex'",
        ),
        (ProfileScope::Agents, "profiles", "r6_rel", "relative"),
        (
            ProfileScope::Agents,
            "profiles",
            "r10_manual",
            "drop it from `skills =` or remove the marker",
        ),
        (
            ProfileScope::Subagents,
            "subagents.profiles",
            "r11_idle",
            "sets `idle-compact =`, which a subagent never needs; remove it",
        ),
        (
            ProfileScope::Subagents,
            "subagents.profiles",
            "r11_sub",
            "sets `subagents =`, which only a direct profile takes; a child cannot launch again",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "empty_sub",
            "sets `subagents =` to something other than a list of names",
        ),
        (ProfileScope::Agents, "profiles", "r12_yolo", "codex-yolo"),
        (ProfileScope::Agents, "profiles", "r12_fast", "codex-fast"),
        (
            ProfileScope::Agents,
            "profiles",
            "r12_mini",
            "opencode-mini",
        ),
        (ProfileScope::Agents, "profiles", "r12_term", "term"),
        (ProfileScope::Agents, "profiles", "r13_unknown", "tools"),
        (
            ProfileScope::Agents,
            "profiles",
            "r14_skill",
            "remove it from the `skills =` that lists it",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "r14_promptless",
            "takes no system prompt",
        ),
        (ProfileScope::Agents, "profiles", "r15.dot", "unsafe"),
        (ProfileScope::Agents, "profiles", "claude", "agent runtime"),
        (ProfileScope::Agents, "profiles", "agy", "agent runtime"),
        (
            ProfileScope::Agents,
            "profiles",
            "opencode-mini",
            "agent runtime",
        ),
        (ProfileScope::Agents, "profiles", "r15_both", "both"),
        (
            ProfileScope::Subagents,
            "subagents.profiles",
            "r15_both",
            "both",
        ),
        (ProfileScope::Agents, "profiles", "cyc_a", "follows itself"),
        (
            ProfileScope::Agents,
            "profiles",
            "unk_base",
            "unknown profile",
        ),
        (ProfileScope::Agents, "profiles", "d16", "16"),
        (
            ProfileScope::Agents,
            "profiles",
            "droid_model",
            "does not support profile field `model`",
        ),
        (ProfileScope::Agents, "profiles", "bad_budget", "budget"),
        (
            ProfileScope::Agents,
            "profiles",
            "bad_compact",
            "sets `auto-compact = \"10k\"`; rimz takes a token count from 100k through 1M, spelled '200k', '200000', or '1m'",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "bad_args",
            "shell quoting",
        ),
        (ProfileScope::Agents, "profiles", "bad_warm", "keep-warm"),
        (
            ProfileScope::Agents,
            "profiles",
            "plus_sub",
            "Markdown definitions only",
        ),
    ] {
        assert_row_refused(
            &machine,
            &launch,
            scope,
            project.path(),
            table,
            name,
            fragment,
        );
    }
    let cfg = project.path().join(".rimz/config.toml");
    for (name, expected) in [
        (
            "r1_missing",
            format!(
                "{}: [profiles.r1_missing]: has no non-empty `description =`",
                cfg.display()
            ),
        ),
        (
            "r1_multiline",
            format!(
                "{}: [profiles.r1_multiline]: has a multi-line `description =`; keep it to one line",
                cfg.display()
            ),
        ),
        (
            "r11_idle",
            format!(
                "{}: [subagents.profiles.r11_idle]: sets `idle-compact =`, which a subagent never needs; remove it",
                cfg.display()
            ),
        ),
        (
            "r11_sub",
            format!(
                "{}: [subagents.profiles.r11_sub]: sets `subagents =`, which only a direct profile takes; a child cannot launch again",
                cfg.display()
            ),
        ),
        (
            "bad_compact",
            format!(
                "{}: [profiles.bad_compact]: sets `auto-compact = \"10k\"`; rimz takes a token count from 100k through 1M, spelled '200k', '200000', or '1m'",
                cfg.display()
            ),
        ),
        (
            "empty_sub",
            format!(
                "{}: [profiles.empty_sub]: sets `subagents =` to something other than a list of names",
                cfg.display()
            ),
        ),
    ] {
        let detail = launch
            .definition_failure_for(name)
            .unwrap_or_else(|| panic!("{name} must record failure"));
        assert_eq!(detail, expected, "{name}");
    }
    // Depth 16 itself (`d15`, chain length 16) loads.
    assert!(launch.profiles.0.contains_key("d15"));
    assert_row_refused(
        &machine,
        &launch,
        ProfileScope::Agents,
        project.path(),
        "profiles",
        "r12_general",
        &format!(
            "allows unknown subagent profile(s) `general`; add it as a \
             `[subagents.profiles.general]` row in {} or as {}, or remove it from the \
             `subagents` list that names it",
            project.path().join(".rimz/config.toml").display(),
            home.path().join("subagents/general.md").display()
        ),
    );

    // Row 2: machine harness base exists without tools/capabilities (claude, codex, antigravity).
    let home2 = tempdir().unwrap();
    let project2 = tempdir().unwrap();
    std::fs::create_dir_all(home2.path().join("agents")).unwrap();
    for kind in ["claude", "codex", "antigravity"] {
        std::fs::write(
            home2.path().join(format!("agents/{kind}.md")),
            format!("---\ndescription: {kind} base\n---\n{kind} house.\n"),
        )
        .unwrap();
    }
    let (m2, l2) = load_trusted_project(
        home2.path(),
        project2.path(),
        "",
        "[profiles.c]\ndescription = 'c'\nharness = 'claude'\n\
         [profiles.x]\ndescription = 'x'\nharness = 'codex'\n\
         [profiles.a]\ndescription = 'a'\nharness = 'antigravity'\n",
    );
    for (name, kind) in [("c", "claude"), ("x", "codex"), ("a", "antigravity")] {
        let base_path = home2.path().join(format!("agents/{kind}.md"));
        assert_row_refused(
            &m2,
            &l2,
            ProfileScope::Agents,
            project2.path(),
            "profiles",
            name,
            &format!("machine harness base {}", base_path.display()),
        );
    }

    // Row 3: with no machine harness base, the row takes its tools from the built-in one.
    let home3 = tempdir().unwrap();
    let project3 = tempdir().unwrap();
    let (m3, l3) = load_trusted_project(
        home3.path(),
        project3.path(),
        "",
        "[profiles.a]\ndescription = 'a'\nharness = 'claude'\n",
    );
    crate::harness::plan::resolve_launch(
        &l3,
        ProfileScope::Agents,
        &m3.agents.commands,
        Some("a"),
        &crate::config::Selection::new(&m3.tiers),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("a row on the built-in claude base launches");

    // Rows 8, 9, and 14 (RimZ capability in skills beside capabilities base).
    let home4 = tempdir().unwrap();
    let project4 = tempdir().unwrap();
    std::fs::create_dir_all(home4.path().join("agents")).unwrap();
    std::fs::create_dir_all(home4.path().join("skills/review")).unwrap();
    std::fs::write(
        home4.path().join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review\n---\nBody.\n",
    )
    .unwrap();
    std::fs::write(
        home4.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read, Agent]\n---\nHouse.\n",
    )
    .unwrap();
    std::fs::write(
        home4.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ncapabilities: [read, write, bash]\n---\nHouse.\n",
    )
    .unwrap();
    let (m4, l4) = load_trusted_project(
        home4.path(),
        project4.path(),
        "",
        "[profiles.r8]\ndescription = 'No Skill tool'\nharness = 'claude'\nskills = ['review']\n\
         [profiles.r9]\ndescription = 'Agent tool + subagents'\nharness = 'claude'\nsubagents = ['codex']\n\
         [profiles.r9_mcp]\ndescription = 'Agent tool + mcps'\nharness = 'claude'\nmcps = ['rimz-subagents']\n\
         [profiles.r14_cap]\ndescription = 'Cap in skills'\nharness = 'codex'\nskills = ['rimz-watch']\n\
         [profiles.r14_cap_mcp]\ndescription = 'Cap in mcps'\nharness = 'codex'\nmcps = ['rimz-lsp']\n",
    );
    let cfg4 = project4.path().join(".rimz/config.toml");
    let claude_base = home4.path().join("agents/claude.md");
    assert_eq!(
        l4.definition_failure_for("r8").as_deref(),
        Some(
            format!(
                "{}: [profiles.r8]: sets `skills =` and lists no Skill tool; the list governs \
                 which skills that tool reaches on its own",
                cfg4.display()
            )
            .as_str()
        )
    );
    assert_eq!(
        l4.definition_failure_for("r9").as_deref(),
        Some(
            format!(
                "{}: [profiles.r9]: lists `Agent` in `tools:` of {} and sets `subagents =`; each \
                 says how this seat delegates, so keep the one it uses: remove `Agent` from \
                 `tools:` in {}, or drop `subagents =` from {}",
                cfg4.display(),
                claude_base.display(),
                claude_base.display(),
                cfg4.display(),
            )
            .as_str()
        )
    );
    assert_eq!(
        l4.definition_failure_for("r9_mcp").as_deref(),
        Some(
            format!(
                "{}: [profiles.r9_mcp]: lists `Agent` in `tools:` of {} and names \
                 `rimz-subagents` in `mcps =`; each says how this seat delegates, so keep the one \
                 it uses: remove `Agent` from `tools:` in {}, or remove `rimz-subagents` from \
                 `mcps =` in {}",
                cfg4.display(),
                claude_base.display(),
                claude_base.display(),
                cfg4.display(),
            )
            .as_str()
        )
    );
    assert_eq!(
        l4.definition_failure_for("r14_cap").as_deref(),
        Some(
            format!(
                "{}: [profiles.r14_cap]: sets `capabilities:`, and its `skills =` lists \
                 `rimz-watch`; beside `capabilities:` RimZ's MCP capabilities go only in \
                 `capabilities:`, so list them there instead",
                cfg4.display()
            )
            .as_str()
        )
    );
    assert_eq!(
        l4.definition_failure_for("r14_cap_mcp").as_deref(),
        Some(
            format!(
                "{}: [profiles.r14_cap_mcp]: sets `capabilities:`, and its `mcps =` lists \
                 `rimz-lsp`; beside `capabilities:` RimZ's MCP capabilities go only in \
                 `capabilities:`, so list them there instead",
                cfg4.display()
            )
            .as_str()
        )
    );
    for (name, fragment) in [
        ("r8", "sets `skills =` and lists no Skill tool"),
        ("r9", "sets `subagents =`"),
        ("r14_cap", "and its `skills =` lists `rimz-watch`"),
    ] {
        assert_row_refused(
            &m4,
            &l4,
            ProfileScope::Agents,
            project4.path(),
            "profiles",
            name,
            fragment,
        );
    }
}

#[test]
fn project_rows_5_7_16_17_18_and_tier_resolve_as_definitions() {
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
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nsenior = ['opus', 'astra']\n",
        r#"
[profiles.parent]
description = "Claude parent."
harness = "claude"
subagents = ["codex"]
idle-compact = "120k"
keep-warm = "1h"

[profiles.r5_child]
description = "Follows codex model."
extends = "parent"
model = "sol"

[profiles.r7_effort]
description = "Default effort."
harness = "claude"

[profiles.r16_x]
description = "Project X."
harness = "claude"
mode = "ask"
skills = ["other"]
mcps = ["rimz-watch"]
subagents = []
budget = "5"
idle-compact = "180k"
smart-compact = "150k"

[profiles.r18_chain]
description = "Chained auto-compact default."
extends = "parent"

[subagents.profiles.r17_sub]
description = "Subagent inheriting direct row."
extends = "parent"

[agents.teams.proj_team]
leader = "lead"
roles = [{ role = "lead", profile = "r7_effort", model = "sonnet" }]
"#,
    );

    // Row 5: child on claude parent with codex model runs on codex.
    let r5 = agents_spec::resolve_profile("r5_child", &launch.profiles).unwrap();
    assert_eq!(r5.kind.as_str(), "codex");
    assert_eq!(r5.launch.model.as_deref(), Some("sol"));

    // Row 7: unset effort gets built-in default (`xhigh`).
    let r7 = agents_spec::resolve_profile("r7_effort", &launch.profiles).unwrap();
    assert_eq!(r7.launch.effort.as_deref(), Some("xhigh"));

    // Row 16: project row beats provider base on mode, skills, mcps, subagents, budget, and
    // compaction settings.
    let r16 = agents_spec::resolve_profile("r16_x", &launch.profiles).unwrap();
    assert_eq!(r16.launch.mode, Some(PermissionMode::Ask));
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
        SmartCompactSeat {
            team: None,
            role: None,
            profile: Some("r16_x"),
            kind: Some("claude"),
            scope: ProfileScope::Agents,
        }
        .explicit(&launch.teams, &launch.profiles, &launch.subagent_profiles),
        Some(crate::config::FlipCompact::Threshold(
            crate::store::message::AutoCompact::Tokens(150_000)
        ))
    );
    assert_eq!(
        IdleCompactSeat {
            team: None,
            role: None,
            profile: Some("r16_x"),
            kind: Some("claude"),
            scope: ProfileScope::Agents,
            launched_child: false,
        }
        .resolve(
            &launch.teams,
            &launch.profiles,
            &launch.subagent_profiles,
            &machine.harness
        ),
        Some(180_000)
    );
    assert_eq!(
        crate::harness::subagent_policy::catalog(
            Some("r16_x"),
            Some("claude"),
            ProfileScope::Agents,
            &launch.profiles,
            &launch.subagent_profiles,
            |key| launch.definition_failure_for(key).is_some(),
            |workflow| launch.is_repo_workflow(workflow),
        ),
        crate::harness::subagent_policy::SubagentCatalog::NoneAllowed
    );

    // Row 17: subagent inherits project [profiles] row, dropping direct-only fields.
    let r17_row = &launch.subagent_profiles.0["r17_sub"];
    assert_eq!(r17_row.agent, "claude");
    assert_eq!(r17_row.subagents, None);
    assert_eq!(r17_row.idle_compact, None);
    assert_eq!(r17_row.keep_warm, None);

    // Row 18: auto-compact default applied on chained row.
    let r18 = agents_spec::resolve_profile("r18_chain", &launch.profiles).unwrap();
    assert_eq!(
        r18.auto_compact_default,
        Some(crate::config::AutoCompactDefault::BuiltIn)
    );
    assert_eq!(
        r18.auto_compact_default
            .and_then(|d| d.resolve_for_kind(&r18.kind)),
        Some(272_000)
    );

    // `--tier` on a project team with TOML role `model`.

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
fn project_row_and_markdown_with_same_lines_produce_identical_launch() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/md_same.md"),
        "---\ndescription: Same lines.\nharness: claude\nmodel: opus\neffort: high\nmode: ask\n\
         budget: 9\nfast: on\nskills: [review]\nmcps: [rimz-lsp]\n---\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/md_other.md"),
        "---\ndescription: Other.\nharness: codex\nmodel: sol\neffort: low\nmode: plan\n---\n",
    )
    .unwrap();
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        r#"
[profiles.toml_same]
description = "Same lines."
harness = "claude"
model = "opus"
effort = "high"
mode = "ask"
budget = "9"
fast = "on"
skills = ["review"]
mcps = ["rimz-lsp"]

[agents.teams.t_toml]
leader = "lead"
roles = [{ role = "lead", profile = "toml_same" }]
"#,
    );
    let mut teams = launch.teams.clone();
    let mut md_team = teams.0["t_toml"].clone();
    md_team.roles[0].profile = "md_same".to_owned();
    teams.0.insert("t_md".to_owned(), md_team);

    let compare = |spec_a: &str,
                   harness_a: Option<crate::agents::Runtime>,
                   spec_b: &str,
                   harness_b: Option<crate::agents::Runtime>| {
        let mut launch_cmp = launch.clone();
        launch_cmp.teams = teams.clone();
        let a = crate::harness::plan::resolve_launch(
            &launch_cmp,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec_a),
            &crate::config::Selection::default()
                .harness(harness_a)
                .model(harness_a.map(|_| "opus")),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap();
        let b = crate::harness::plan::resolve_launch(
            &launch_cmp,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec_b),
            &crate::config::Selection::default()
                .harness(harness_b)
                .model(harness_b.map(|_| "opus")),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap();
        let ca = a.layout.agent_cells().next().unwrap();
        let cb = b.layout.agent_cells().next().unwrap();
        assert_eq!(ca.kind, cb.kind);
        assert_eq!(ca.args, cb.args);
        assert_eq!(ca.system_prompt_file, cb.system_prompt_file);
        assert_eq!(ca.append_system_prompt_files, cb.append_system_prompt_files);
        assert_eq!(ca.launch.model, cb.launch.model);
        assert_eq!(ca.launch.effort, cb.launch.effort);
        assert_eq!(ca.launch.mode, cb.launch.mode);
        assert_eq!(ca.launch.budget, cb.launch.budget);
        assert_eq!(ca.skills, cb.skills);
        assert_eq!(ca.mcps, cb.mcps);
        assert_eq!(ca.tools, cb.tools);
    };

    // As L, under `--harness pi`, and as a team seat.
    let pi = crate::agents::resolve_harness("pi").unwrap();
    compare("toml_same", None, "md_same", None);
    compare("toml_same", Some(pi), "md_same", Some(pi));
    compare("t_toml", None, "t_md", None);
}

#[test]
fn project_row_failure_is_isolated_from_passing_rows_and_unrelated_teams() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        r#"
[profiles.good]
description = "Good profile."
harness = "claude"

[profiles.bad]
harness = "claude"

[agents.teams.good_team]
leader = "lead"
roles = [{ role = "lead", profile = "good" }]

[agents.teams.bad_team]
leader = "lead"
roles = [{ role = "lead", profile = "bad" }]
"#,
    );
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
        assert!(text.contains("[profiles.bad]"), "{text}");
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
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        "[profiles.shared]\nharness = 'claude'\n\
         [profiles.claude]\ndescription = 'Shadow kind'\nharness = 'claude'\n",
    );
    assert_row_refused(
        &machine,
        &launch,
        ProfileScope::Agents,
        project.path(),
        "profiles",
        "shared",
        "description",
    );
    for spec in [Some("claude"), Some("claude-yolo")] {
        let err = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            spec,
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .expect_err(&format!("spec={spec:?} must refuse"));
        assert!(err.to_string().contains("[profiles.claude]"), "{err}");
    }
    // Machine Markdown definitions on `claude` still work!
    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("md_child"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("machine definition on claude stays unaffected");
}

#[test]
fn project_toml_only_keys_preserve_prompt_order_and_drop_args_on_kind_switch() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        r#"
[profiles.parent]
description = "Parent."
harness = "claude"
system-prompt-file = "p-base.md"
append-system-prompt-files = ["p-app.md"]
args = "--parent-claude"

[profiles.child]
description = "Child."
extends = "parent"
append-system-prompt-files = ["c-app.md"]
"#,
    );
    let same = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("child"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap();
    let cell = same.layout.agent_cells().next().unwrap();
    assert_eq!(
        cell.system_prompt_file,
        Some(crate::config::PromptSource::File(
            project.path().join(".rimz/p-base.md")
        ))
    );
    assert_eq!(
        cell.append_system_prompt_files,
        vec![
            crate::config::PromptSource::File(project.path().join(".rimz/p-app.md")),
            crate::config::PromptSource::File(project.path().join(".rimz/c-app.md")),
        ]
    );
    assert!(
        cell.args.iter().any(|a| a == "--parent-claude"),
        "{:?}",
        cell.args
    );

    let switched = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("child"),
        &crate::config::Selection::default()
            .harness(Some(crate::agents::resolve_harness("codex").unwrap()))
            .model(Some("gpt-5.4")),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap();
    let switched_cell = switched.layout.agent_cells().next().unwrap();
    assert_eq!(switched_cell.kind.as_str(), "codex");
    assert!(
        !switched_cell.args.iter().any(|a| a == "--parent-claude"),
        "{:?}",
        switched_cell.args
    );
}

#[test]
fn project_config_loads_without_machine_load_contexts() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &project,
        "[profiles.promptless]\ndescription = 'Amp row.'\nharness = 'amp'\n\
         [profiles.needs_base]\ndescription = 'Claude row.'\nharness = 'claude'\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let machine = MachineConfig::default();
    assert!(machine.definition_contexts.is_none());
    let launch = load_with_roots(&machine, project.path(), config.path()).unwrap();
    assert!(launch.profiles.0.contains_key("promptless"));
    assert_eq!(launch.profiles.0["needs_base"].tools, None);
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

    // First project config: child sets effort = low.
    write_project_config(
        &project,
        "[profiles.px]\ndescription = 'X v1'\nharness = 'claude'\neffort = 'low'\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let launch1 = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let r1 = agents_spec::resolve_profile("px", &launch1.profiles).unwrap();
    assert_eq!(r1.launch.effort.as_deref(), Some("low"));

    // Second project config in the same process sharing `machine`: child sets effort = high.
    write_project_config(
        &project,
        "[profiles.px]\ndescription = 'X v2'\nharness = 'claude'\neffort = 'high'\n",
    );
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let launch2 = load_with_roots(&machine, project.path(), home.path()).unwrap();
    let r2 = agents_spec::resolve_profile("px", &launch2.profiles).unwrap();
    assert_eq!(r2.launch.effort.as_deref(), Some("high"));
}

#[test]
fn team_role_args_drop_on_provider_switch_for_model_and_tier_on_fresh_and_replay() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/antigravity.md"),
        "---\ndescription: Antigravity base.\ntools: [Read]\n---\nAntigravity house.\n",
    )
    .unwrap();
    let machine_toml = "\
        [tiers]\n\
        senior = [\"gpt-5.5\"]\n\
        junior = [\"sonnet\"]\n";
    let project_toml = "\
        [profiles.ok]\n\
        description = \"Project Claude row.\"\n\
        harness = \"claude\"\n\
        \n\
        [agents.teams.crew]\n\
        leader = \"lead\"\n\
        roles = [{ role = \"lead\", profile = \"ok\", args = \"--role-claude-flag\" }]\n";
    let (machine, base_launch) =
        load_trusted_project(home.path(), project.path(), machine_toml, project_toml);
    let cases = [
        // A provider switch drops role args.
        (None, Some("gpt-5.5"), "codex", false),
        (
            Some(crate::config::tiers::ModelTier::Senior),
            None,
            "codex",
            false,
        ),
        // Non-tier provider switch exercises the definition rebuild on replay as well.
        (None, Some("neon"), "antigravity", false),
        // The same provider keeps role args.
        (None, Some("opus"), "claude", true),
        (
            Some(crate::config::tiers::ModelTier::Junior),
            None,
            "claude",
            true,
        ),
    ];

    for (tier, model, expected_kind, expect_role_arg) in cases {
        let spec = "crew.lead";
        let mut resolved = launch_under(
            &base_launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            tier,
            model,
            None,
            |_, _| None,
        )
        .unwrap_or_else(|err| panic!("{spec} tier={tier:?} model={model:?}: {err}"));
        let preset = crate::agents::LaunchPreset {
            model: model.map(str::to_owned),
            ..Default::default()
        };
        crate::harness::plan::finalize_launch_layout(
            &mut resolved.layout,
            crate::harness::plan::LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .unwrap_or_else(|err| panic!("finalize {spec} tier={tier:?} model={model:?}: {err}"));
        let fresh = resolved.layout.agent_cells().next().unwrap();
        assert_eq!(
            fresh.kind.as_str(),
            expected_kind,
            "fresh kind for {spec} tier={tier:?} model={model:?}"
        );
        assert_eq!(
            fresh.args.iter().any(|arg| arg == "--role-claude-flag"),
            expect_role_arg,
            "fresh args for {spec} tier={tier:?} model={model:?}: {:?}",
            fresh.args
        );

        let record = crate::agents::LaunchRecord {
            model: fresh.launch.model.clone(),
            effort: fresh.launch.effort.clone(),
            fast: fresh.launch.fast,
            ..Default::default()
        };
        let replay = crate::harness::resume::resolve_member_posture(
            crate::harness::resume::PostureRequest {
                record: Some(&record),
                profile: Some("ok"),
                kind: &fresh.kind,
                stamped_mode: fresh.launch.mode,
                stamped_tier: fresh.launch.tier.as_deref(),
            },
            &base_launch.profiles,
            None,
            &base_launch.teams,
            Some("crew"),
            Some("lead"),
        );
        assert!(
            replay.degraded.is_none(),
            "replay degraded for {spec} tier={tier:?} model={model:?}: {:?}",
            replay.degraded
        );
        assert_eq!(
            replay
                .launch
                .args
                .iter()
                .any(|arg| arg == "--role-claude-flag"),
            expect_role_arg,
            "replay args for {spec} tier={tier:?} model={model:?}: {:?}",
            replay.launch.args
        );
        let mut fresh_sorted = fresh.args.clone();
        fresh_sorted.sort();
        let mut replay_sorted = replay.launch.args.clone();
        replay_sorted.sort();
        assert_eq!(
            replay_sorted, fresh_sorted,
            "replay argv must match fresh argv for {spec} tier={tier:?} model={model:?}"
        );
        assert_eq!(replay.launch.model, fresh.launch.model);
        assert_eq!(replay.launch.effort, fresh.launch.effort);
        assert_eq!(replay.launch.tier, fresh.launch.tier);
    }
}

#[test]
fn mutual_agent_and_subagent_failure_reports_root_cause_for_both() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    let project_toml = "\
        [profiles.a]\n\
        description = \"Broken agent\"\n\
        harness = \"claude\"\n\
        budget = \"garbage\"\n\
        subagents = [\"s\"]\n\
        \n\
        [subagents.profiles.s]\n\
        description = \"Child following a\"\n\
        extends = \"a\"\n\
        \n\
        [profiles.chain_base]\n\
        description = \"Broken chain root\"\n\
        harness = \"claude\"\n\
        budget = \"garbage\"\n\
        \n\
        [profiles.chain_mid]\n\
        description = \"Mid depending on broken root\"\n\
        extends = \"chain_base\"\n\
        subagents = [\"chain_sub\"]\n\
        \n\
        [subagents.profiles.chain_sub]\n\
        description = \"Sub following mid\"\n\
        extends = \"chain_mid\"\n\
        \n\
        [profiles.good_parent]\n\
        description = \"Healthy parent\"\n\
        harness = \"claude\"\n\
        subagents = [\"bad_child\"]\n\
        \n\
        [subagents.profiles.bad_child]\n\
        description = \"Broken child\"\n\
        extends = \"good_parent\"\n\
        budget = \"garbage\"\n";
    let (_machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    let detail_a = launch.definition_failure_for("a").expect("a must fail");
    assert!(
        detail_a.contains("garbage"),
        "a must name its own budget error, got: {detail_a}"
    );
    assert!(
        !detail_a.contains("allows subagent"),
        "a must report its own budget error rather than cycling through s, got: {detail_a}"
    );
    let detail_s = launch.definition_failure_for("s").expect("s must fail");
    assert!(
        detail_s.contains("follows `a`")
            && detail_s.contains("caused by:")
            && detail_s.contains("garbage"),
        "s must trace back to a's budget error, got: {detail_s}"
    );

    let detail_mid = launch
        .definition_failure_for("chain_mid")
        .expect("chain_mid must fail");
    assert!(
        detail_mid.contains("garbage"),
        "chain_mid must end at chain_base's budget error, got: {detail_mid}"
    );
    let detail_sub = launch
        .definition_failure_for("chain_sub")
        .expect("chain_sub must fail");
    assert!(
        detail_sub.contains("garbage"),
        "chain_sub must end at chain_base's budget error, got: {detail_sub}"
    );

    let detail_bad_child = launch
        .definition_failure_for("bad_child")
        .expect("bad_child must fail");
    assert!(
        detail_bad_child.contains("garbage"),
        "bad_child must name its budget error, got: {detail_bad_child}"
    );
    let detail_good_parent = launch
        .definition_failure_for("good_parent")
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
    // A machine team that fails its own check, named like an executable on every PATH.
    std::fs::write(
        home.path().join("teams/sh.md"),
        "---\nleader: lead\nstages: [Build]\nlayout: \"lead,ghost\"\nroles:\n  - role: lead\n    profile: foo\n    owns: [Build]\n---\nBuild.\n",
    )
    .unwrap();

    let project_toml = "\
        [profiles.ok]\n\
        description = \"Healthy\"\n\
        harness = \"claude\"\n\
        \n\
        [profiles.claude-yolo]\n\
        harness = \"claude\"\n\
        \n\
        [profiles.claude-fast]\n\
        harness = \"claude\"\n\
        \n\
        [profiles.git]\n\
        harness = \"claude\"\n\
        \n\
        [profiles.peer]\n\
        harness = \"claude\"\n\
        \n\
        [profiles.agy]\n\
        harness = \"antigravity\"\n\
        \n\
        [profiles.work]\n\
        harness = \"claude\"\n\
        \n\
        [profiles.shared]\n\
        harness = \"claude\"\n\
        \n\
        [agents.teams.foo]\n\
        leader = \"lead\"\n\
        layout = \"lead\"\n\
        [[agents.teams.foo.roles]]\n\
        role = \"lead\"\n\
        profile = \"work\"\n";
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    for (spec, expected) in [
        ("claude-yolo", "description"),
        ("claude-fast", "description"),
        ("git", "description"),
        ("git,ok", "description"),
        ("git:lead", "description"),
        ("peer", "description"),
        ("agy", "takes the name of an agent runtime"),
        ("agy-fast", "takes the name of an agent runtime"),
        ("agy-yolo", "takes the name of an agent runtime"),
        ("foo", "description"),
        ("foo.lead", "description"),
        ("mteam", "description"),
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

    // An `[agents.commands]` entry keeps winning over a same-named failed project row.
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
    .expect("[agents.commands] git must still win over failed project [profiles.git]");
    assert!(
        resolved.layout.agent_cells().next().is_none(),
        "git command cell should not resolve as an agent"
    );
    // ... and over a same-named failed machine team.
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
    let project_toml = "\
        [profiles.ok]\n\
        description = \"Healthy\"\n\
        harness = \"claude\"\n\
        \n\
        [profiles.work]\n\
        harness = \"claude\"\n\
        \n\
        [agents.teams.tc]\n\
        leader = \"lead\"\n\
        layout = \"lead,work-fast\"\n\
        [[agents.teams.tc.roles]]\n\
        role = \"lead\"\n\
        profile = \"ok\"\n";
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    // Healthy rows still launch.
    crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("ok"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("healthy row ok must still launch");

    // Only the team citing the failed row fails.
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
    let project_toml = "\
        [profiles.ok]\n\
        description = \"Healthy\"\n\
        harness = \"claude\"\n\
        \n\
        [profiles.bad]\n\
        harness = \"claude\"\n\
        \n\
        [agents.teams.broken_team]\n\
        leader = \"lead\"\n\
        layout = \"lead\"\n\
        [[agents.teams.broken_team.roles]]\n\
        role = \"lead\"\n\
        profile = \"bad\"\n";
    let (machine, base_launch) =
        load_trusted_project(home.path(), project.path(), "", project_toml);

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
fn failed_subagent_kind_named_and_override_never_bypass_guard_on_replay_or_seat_settings() {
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

    let project_toml = "\
        [profiles.codex]\n\
        description = \"Illegal kind-named agent\"\n\
        harness = \"codex\"\n\
        \n\
        [subagents.profiles.worker]\n\
        harness = \"claude\"\n\
        \n\
        [subagents.profiles.claude]\n\
        description = \"Illegal kind-named subagent\"\n\
        harness = \"claude\"\n\
        \n\
        [subagents.profiles.ov]\n\
        harness = \"claude\"\n";
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    // 1. Failing [subagents.profiles.worker] with machine agents/worker.md must NOT resolve to
    //    machine worker on replay or seat settings.
    let mut sub_worker =
        crate::testkit::agent_state("claude", "sub-worker", jiff::Timestamp::UNIX_EPOCH);
    sub_worker.profile = Some("worker".into());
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
        ("kind_named", &kind_named, true),
        // Legacy `record.agent` naming a profile is discarded under D6 rather than degrading on
        // the failed `[subagents.profiles.ov]` row.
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
                "{label}: failed project row must degrade with reason instead of silently falling back, got warnings: {:?}",
                plan.warnings
            );
        } else {
            assert!(
                plan.warnings.is_empty(),
                "{label}: legacy record.agent must be discarded cleanly, got warnings: {:?}",
                plan.warnings
            );
        }
    }

    // Child resume gate (`block_failed_launch` via `profiles_for_launch`) refuses failing
    // `[subagents.profiles.worker]` and kind-named `[subagents.profiles.claude]`, and ignores
    // legacy `record.agent` under D6.
    for (label, kind, profile, record_agent, expected) in [
        (
            "child_worker",
            "claude",
            Some("worker"),
            None,
            Some("description"),
        ),
        (
            "child_claude",
            "claude",
            Some("claude"),
            None,
            Some("takes the name of an agent runtime"),
        ),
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
            None => assert!(result.is_ok(), "{label} must pass under D6: {result:?}"),
        }
    }

    // Seat settings must NOT read machine agents/worker.md for failing [subagents.profiles.worker].
    let kw_worker = resolve_seat_setting(
        Some("worker"),
        Some("claude"),
        ProfileScope::Subagents,
        &launch.profiles,
        &launch.subagent_profiles,
        |p| p.keep_warm.clone(),
    );
    assert!(
        kw_worker.is_none(),
        "failed [subagents.profiles.worker] must not read machine worker keep-warm: {kw_worker:?}"
    );
    // Kind-named failing [profiles.codex] must not read retained harness base codex.
    let mut launch_with_base_kw = launch.clone();
    launch_with_base_kw
        .profiles
        .0
        .get_mut("codex")
        .unwrap()
        .keep_warm = launch.profiles.0["worker"].keep_warm.clone();
    let kw_codex = resolve_seat_setting(
        Some("codex"),
        Some("codex"),
        ProfileScope::Agents,
        &launch_with_base_kw.profiles,
        &launch_with_base_kw.subagent_profiles,
        |p| p.keep_warm.clone(),
    );
    assert!(
        kw_codex.is_none(),
        "failed [profiles.codex] must not read retained harness base keep-warm: {kw_codex:?}"
    );
}

#[test]
fn subagent_launch_with_harness_refuses_failed_subagent_kind_named_row() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    std::fs::write(
        home.path().join("subagents/ok_sub.md"),
        "---\ndescription: Healthy subagent.\nharness: claude\n---\nOk sub.\n",
    )
    .unwrap();
    let project_toml = "\
        [subagents.profiles.claude]\n\
        description = \"Illegal kind-named subagent\"\n\
        harness = \"claude\"\n";
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);
    let claude = crate::agents::resolve_harness("claude").unwrap();
    let err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Subagents,
        &machine.agents.commands,
        Some("ok_sub"),
        &crate::config::Selection::default()
            .harness(Some(claude))
            .model(Some("sonnet")),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect_err(
        "subagent launch with --harness claude must refuse failed [subagents.profiles.claude]",
    )
    .to_string();
    assert!(
        err.contains("takes the name of an agent runtime"),
        "expected failed [subagents.profiles.claude] refusal, got: {err}"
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

    let project_toml = "\
        [subagents.profiles.kid]\n\
        description = \"Project subagent\"\n\
        harness = \"claude\"\n\
        \n\
        [profiles.x]\n\
        description = \"Project profile\"\n\
        harness = \"claude\"\n\
        subagents = [\"kid\"]\n";
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    // Project profile listing project subagent `kid` launches cleanly.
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

    // Replay of `l` under legacy recorded `record.agent = "x"` discards `"x"` under D6 without
    // degrading.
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

    // Machine `l_bad` (listing `kid` itself) still fails at load.
    assert!(
        launch.definition_failure_for("l_bad").is_some(),
        "machine definition writing project-only subagent itself must still fail"
    );

    // Building `l` under `--harness codex --model gpt-5.4` launches cleanly.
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
fn project_prompt_pieces_keep_trunk_order_and_repeats_across_direct_harness_and_replay() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/md_base.md"),
        "---\ndescription: MD base.\nharness: claude\n---\nMD_BASE\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/md_kid.md"),
        "---\ndescription: MD kid.\nextends: md_base\n---\nMD_KID\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/md_top.md"),
        "---\ndescription: MD top.\nextends: md_kid\n---\nMD_TOP\n",
    )
    .unwrap();

    std::fs::create_dir_all(project.path().join(".rimz")).unwrap();
    std::fs::write(project.path().join(".rimz/a.md"), "AAA\n").unwrap();
    std::fs::write(project.path().join(".rimz/b.md"), "BBB\n").unwrap();
    std::fs::write(project.path().join(".rimz/c.md"), "CCC\n").unwrap();

    let project_toml = "\
        [profiles.base]\n\
        description = \"Base\"\n\
        harness = \"claude\"\n\
        append-system-prompt-files = [\"a.md\"]\n\
        \n\
        [profiles.kid]\n\
        description = \"Kid\"\n\
        extends = \"base\"\n\
        append-system-prompt-files = [\"b.md\", \"a.md\"]\n\
        \n\
        [profiles.rep]\n\
        description = \"Rep\"\n\
        harness = \"claude\"\n\
        append-system-prompt-files = [\"b.md\", \"a.md\", \"b.md\"]\n\
        \n\
        [profiles.one]\n\
        description = \"One\"\n\
        extends = \"base\"\n\
        append-system-prompt-files = [\"c.md\"]\n\
        \n\
        [profiles.top]\n\
        description = \"Top\"\n\
        extends = \"kid\"\n\
        append-system-prompt-files = [\"c.md\"]\n";
    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    let read_pieces = |sources: &[crate::config::PromptSource]| -> Vec<String> {
        sources
            .iter()
            .map(|src| match src {
                crate::config::PromptSource::Text { text, .. } => text.trim().to_owned(),
                crate::config::PromptSource::File(path) => {
                    std::fs::read_to_string(path).unwrap().trim().to_owned()
                }
            })
            .collect()
    };

    let pieces_for = |spec: &str, harness: Option<crate::agents::Runtime>| {
        let resolved = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default()
                .harness(harness)
                .model(harness.map(|_| "gpt-5.4")),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .unwrap_or_else(|e| panic!("resolve {spec} harness={harness:?}: {e}"));
        let cell = resolved.layout.agent_cells().next().unwrap();
        read_pieces(&cell.append_system_prompt_files)
    };

    let codex = crate::agents::resolve_harness("codex").unwrap();
    assert_eq!(pieces_for("kid", None), vec!["AAA", "BBB", "AAA"]);
    assert_eq!(pieces_for("kid", Some(codex)), vec!["AAA", "BBB", "AAA"]);
    assert_eq!(pieces_for("rep", None), vec!["BBB", "AAA", "BBB"]);
    assert_eq!(
        pieces_for("md_top", Some(codex)),
        vec!["MD_BASE", "MD_KID", "MD_TOP"]
    );

    // Replay of legacy `record.agent` naming a profile discards the legacy word under D6 and keeps
    // the launched profile's own prompt pieces in trunk order.
    for (profile, ov, expected) in [
        ("one", "kid", vec!["AAA", "CCC"]),
        ("base", "top", vec!["AAA"]),
    ] {
        let record = crate::agents::LaunchRecord {
            agent: Some(ov.to_owned()),
            ..Default::default()
        };
        let replay = crate::harness::resume::resolve_posture(
            crate::harness::resume::PostureRequest {
                record: Some(&record),
                profile: Some(profile),
                kind: &crate::ids::AgentKind::new_unchecked("claude"),
                stamped_mode: None,
                stamped_tier: None,
            },
            &launch.profiles,
            None,
        );
        assert!(replay.degraded.is_none(), "{:?}", replay.degraded);
        assert_eq!(
            replay.launch.discarded_legacy_agent.as_deref(),
            Some(ov),
            "replay {profile} record.agent={ov}"
        );
        assert_eq!(
            read_pieces(&replay.launch.append_system_prompt_files),
            expected,
            "replay {profile} record.agent={ov}"
        );
    }
}

#[test]
fn advisory_project_subagent_shadow_and_kind_named_cause_chain() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    // Broken machine subagent (frontmatter problem) shadowed by a broken project subagent.
    std::fs::write(home.path().join("subagents/dup.md"), "invalid frontmatter").unwrap();

    let project_toml = "\
        [subagents.profiles.dup]\n\
        harness = \"claude\"\n\
        \n\
        [profiles.caller_dup]\n\
        description = \"Calls dup\"\n\
        harness = \"claude\"\n\
        subagents = [\"dup\"]\n\
        \n\
        [subagents.profiles.codex]\n\
        description = \"Kind-named subagent\"\n\
        harness = \"codex\"\n\
        \n\
        [profiles.caller_k]\n\
        description = \"Calls codex subagent\"\n\
        harness = \"claude\"\n\
        subagents = [\"codex\"]\n";
    let (_machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    let detail_dup = launch
        .definition_failure_for("caller_dup")
        .expect("caller_dup must fail");
    assert!(
        detail_dup.contains("description") && !detail_dup.contains("frontmatter"),
        "caller_dup must trace to project dup's error, not machine dup's problem: {detail_dup}"
    );

    let detail_k = launch
        .definition_failure_for("caller_k")
        .expect("caller_k must fail");
    assert!(
        detail_k.contains("caused by:") && detail_k.contains("[subagents.profiles.codex]"),
        "caller_k must keep caused-by chain to kind-named failed subagent row: {detail_k}"
    );
}

/// A machine definition whose `subagents:` list allows a subagent that fails to load in a trusted
/// project fails in that project, whatever the list's form, and every gate that reads the failure
/// record refuses it; the same rows outside the project, and rows that do not allow the name,
/// launch as before.
#[test]
fn machine_definition_allowing_a_failed_project_subagent_fails_in_that_project() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let untrusted = tempdir().unwrap();
    let outside = tempdir().unwrap();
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
        ("agents/m_ok.md", "harness: claude\nsubagents: [ok, good]"),
        ("agents/codex.md", "tools: [Read, Skill]\nsubagents: [shd]"),
        ("agents/on_codex.md", "harness: codex"),
        ("agents/codex_own.md", "harness: codex\nsubagents: [good]"),
        ("agents/pi.md", "subagents: [+shd]"),
        ("agents/opencode.md", "subagents: [shd]"),
    ] {
        std::fs::write(
            home.path().join(file),
            format!("---\ndescription: {file}\n{fields}\n---\nBody.\n"),
        )
        .unwrap();
    }
    std::fs::write(
        home.path().join("teams/lay.md"),
        "---\nleader: lead\nstages: [Build]\nlayout: \"lead,m1\"\nroles:\n  - role: lead\n    \
         profile: plain\n    owns: [Build]\n---\nBuild.\n",
    )
    .unwrap();
    for (team, seat) in [("crew", "\n    subagents: [shd]"), ("calm", "")] {
        std::fs::write(
            home.path().join(format!("teams/{team}.md")),
            format!(
                "---\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: plain\n    \
                 owns: [Build]{seat}\n---\nBuild.\n"
            ),
        )
        .unwrap();
    }
    let project_toml = "\
        [profiles.x]\n\
        description = \"X\"\n\
        harness = \"claude\"\n\
        subagents = [\"kid\"]\n\
        [profiles.y]\n\
        description = \"Y\"\n\
        harness = \"claude\"\n\
        [subagents.profiles.kid]\n\
        description = \"K\"\n\
        harness = \"claude\"\n\
        [subagents.profiles.ok]\n\
        description = \"Project ok\"\n\
        harness = \"claude\"\n\
        [subagents.profiles.shd]\n\
        harness = \"claude\"\n";
    // Every tier runs only codex, whose base lists `shd`, so a walk has no other model.
    let machine_toml = "[tiers]\nintern = [\"gpt-5.4\"]\njunior = [\"gpt-5.1-codex\"]\n\
                        senior = [\"gpt-5.5\"]\nprincipal = [\"gpt-5\"]\n";
    let (machine, launch) =
        load_trusted_project(home.path(), project.path(), machine_toml, project_toml);
    let commands = &machine.agents.commands;
    let resolve = |launch: &LaunchAgents, spec: &str, harness: Option<crate::agents::Runtime>| {
        let selection = crate::config::Selection::new(&machine.tiers)
            .harness(harness)
            .model(harness.map(|_| "opus"));
        crate::harness::plan::resolve_launch(
            launch,
            ProfileScope::Agents,
            commands,
            Some(spec),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .map(drop)
        .map_err(|err| err.to_string())
    };
    let routed = |spec: &str, tier: Option<super::super::tiers::ModelTier>, model: Option<&str>| {
        launch_under(
            &launch,
            &machine.tiers,
            ProfileScope::Agents,
            spec,
            tier,
            model,
            None,
            |_, _| None,
        )
        .map(drop)
        .map_err(|err| err.to_string())
    };
    let cause = format!(
        "\ncaused by: {}: [subagents.profiles.shd]: has no non-empty `description =`",
        project.path().join(".rimz/config.toml").display()
    );
    let refusal = |file: &str| {
        format!(
            "{}: allows subagent 'shd', which failed to load{cause}",
            home.path().join(file).display()
        )
    };
    let refused =
        |launch: &LaunchAgents, spec: &str, harness: Option<crate::agents::Runtime>, file: &str| {
            resolve(launch, spec, harness)
                .err()
                .filter(|text| text.contains(&refusal(file)))
                .map(|_| ())
                .ok_or_else(|| {
                    format!(
                        "{spec} --harness {harness:?}: {:?}",
                        resolve(launch, spec, harness)
                    )
                })
        };
    let opencode_mini = crate::agents::resolve_harness("opencode-mini").unwrap();
    let cases = [
        ("m1", None, "agents/m1.md"),
        ("m2", None, "agents/m2.md"),
        ("both", None, "agents/both.md"),
        ("codex", None, "agents/codex.md"),
        ("on_codex", None, "agents/on_codex.md"),
        ("crew", None, "teams/crew.md"),
        ("pi", None, "agents/pi.md"),
        ("opencode-mini", None, "agents/opencode.md"),
        ("plain", Some(opencode_mini), "agents/opencode.md"),
    ];
    assert_eq!(
        cases
            .iter()
            .map(|(spec, harness, file)| refused(&launch, spec, *harness, file))
            .collect::<Vec<_>>(),
        vec![Ok(()); cases.len()],
    );
    let launches = [
        ("plain", None),
        ("m_ok", None),
        ("codex_own", None),
        ("calm", None),
        ("x", None),
    ];
    assert_eq!(
        launches
            .iter()
            .map(|(spec, harness)| resolve(&launch, spec, *harness))
            .collect::<Vec<_>>(),
        vec![Ok(()); launches.len()],
    );
    let intern = Some(super::super::tiers::ModelTier::Intern);
    let codex_model = Some("gpt-5.1-codex");
    let routes = [
        ("plain", None, codex_model, "agents/plain.md"),
        ("plain", intern, None, "agents/plain.md"),
        ("claude", None, codex_model, "agents/codex.md"),
        ("claude", intern, None, "agents/codex.md"),
    ];
    assert_eq!(
        routes
            .iter()
            .map(|(spec, tier, model, file)| {
                routed(spec, *tier, *model)
                    .err()
                    .filter(|text| text.contains(&refusal(file)))
                    .map(drop)
                    .ok_or_else(|| {
                        format!(
                            "{spec} {tier:?} {model:?}: {:?}",
                            routed(spec, *tier, *model)
                        )
                    })
            })
            .collect::<Vec<_>>(),
        vec![Ok(()); routes.len()],
    );
    assert_eq!(routed("codex_own", None, codex_model), Ok(()));
    let shd = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Subagents,
        commands,
        Some("shd"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .map(drop)
    .map_err(|err| err.to_string());
    assert!(
        shd.as_ref()
            .is_err_and(|text| text.contains("[subagents.profiles.shd]")),
        "{shd:?}"
    );
    assert_eq!(
        launch.project_definition_errors().len(),
        1,
        "{:?}",
        launch.project_definition_errors()
    );
    // A machine team with a failed seat leaves the team table, as a project team does, so every
    // gate that takes a team name refuses it through its failure record.
    // So does one whose layout cell rests on a failed row, the built-in `peer` (`claude,codex`)
    // over the failed `codex` base among them.
    assert_eq!(
        ["crew", "calm", "lay", "peer"].map(|team| (
            launch.teams.0.contains_key(team),
            launch.definition_failure_for(team),
        )),
        [
            (false, Some(refusal("teams/crew.md"))),
            (true, None),
            (false, Some(refusal("agents/m1.md"))),
            (false, Some(refusal("agents/codex.md"))),
        ],
    );

    // Fork, restart, child resume, and the exec wrapper refuse failed launched profiles and actual
    // harness bases through `block_failed_launch`; legacy `record.agent` words are ignored under
    // D6.
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let opencode = crate::ids::AgentKind::new_unchecked("opencode");
    for (kind, profile, agent, expect_err) in [
        (&claude, Some("m1"), None, true),
        (&claude, Some("y"), Some("m1"), false),
        (&claude, Some("m2"), None, true),
        (&claude, Some("opencode-mini"), None, true),
        (&claude, Some("plain"), Some("opencode-mini"), false),
        (&opencode, Some("plain"), Some("opencode-mini"), true),
    ] {
        let record = crate::agents::LaunchRecord {
            agent: agent.map(str::to_owned),
            ..Default::default()
        };
        let gate = launch
            .block_failed_launch(kind, profile, Some(&record), ProfileScope::Agents)
            .map_err(|err| err.to_string());
        if expect_err {
            assert!(
                gate.as_ref().is_err_and(|text| text.contains(&cause)),
                "{kind} {profile:?} record.agent={agent:?}: {gate:?}"
            );
        } else {
            assert!(
                gate.is_ok(),
                "{kind} {profile:?} legacy record.agent={agent:?} must be ignored: {gate:?}"
            );
        }
    }

    std::fs::create_dir_all(untrusted.path().join(".rimz")).unwrap();
    std::fs::write(untrusted.path().join(".rimz/config.toml"), project_toml).unwrap();
    for root in [untrusted.path(), outside.path()] {
        let elsewhere = load_with_roots(&machine, root, home.path()).unwrap();
        assert!(elsewhere.teams.0.contains_key("crew"), "{}", root.display());
        assert_eq!(
            ["m1", "m2", "both", "codex", "on_codex", "crew"]
                .map(|spec| resolve(&elsewhere, spec, None)),
            [const { Ok(()) }; 6],
            "{}",
            root.display()
        );
    }
}

/// The machine-definition fixture of the tests below: `files` written into `home` beside the
/// seeded harness bases, loaded with `project_toml` trusted and `tiers` the intern row, the only
/// one.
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

/// A launch under `--tier` when `tier` is set, reduced to its refusal's first line.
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

/// A launch reports only the failures of the tables its scope resolves from, tiered or not: a
/// healthy project subagent launches under `--subagent-profile` beside a same-named machine agent
/// that fails in the project, and an agents launch names its failed agents file over a failed
/// project subagent of the same name. A name only the other table holds refuses with that table's
/// failure, its project row over the machine file it shadows. A spec the launch resolves (a
/// `-fast` name, a fast cell, a permission-mode cell) launches beside a failed subagent row that
/// another reading of the spec names. A healthy row in the other table shadows its broken
/// machine file there, so a launch of that name gets the wrong-doorway refusal rather than
/// that file's error.
#[test]
fn a_launch_reads_failures_only_from_the_tables_its_scope_resolves_from() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let (machine, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("subagents/shd.md", "harness: claude"),
            ("agents/bothns.md", "harness: claude\nsubagents: [shd]"),
            ("agents/twin.md", "extends: nosuch"),
            ("agents/only_agent.md", "harness: claude\nsubagents: [shd]"),
            ("subagents/dup.md", "extends: nosuch"),
            ("agents/fa-fast.md", "harness: claude"),
            ("agents/fb.md", "harness: claude"),
            ("subagents/sx.md", "extends: nosuch"),
            ("agents/ax.md", "extends: nosuch"),
            ("subagents/sy.md", "extends: nosuch"),
        ],
        "\"opus\"",
        "\
        [subagents.profiles.shd]\n\
        harness = \"claude\"\n\
        [subagents.profiles.twin]\n\
        harness = \"claude\"\n\
        [subagents.profiles.bothns]\n\
        description = \"Both\"\n\
        harness = \"claude\"\n\
        [subagents.profiles.only_sub]\n\
        harness = \"claude\"\n\
        [subagents.profiles.dup]\n\
        harness = \"claude\"\n\
        [subagents.profiles.fa]\n\
        harness = \"claude\"\n\
        [subagents.profiles.fb-fast]\n\
        harness = \"claude\"\n\
        [subagents.profiles.claude-yolo]\n\
        harness = \"claude\"\n\
        [profiles.sx]\n\
        description = \"Agent sx\"\n\
        harness = \"claude\"\n\
        [profiles.ax]\n\
        description = \"Agent ax\"\n\
        harness = \"claude\"\n\
        [subagents.profiles.sy]\n\
        description = \"Subagent sy\"\n\
        harness = \"claude\"\n",
    );
    let intern = Some(super::super::tiers::ModelTier::Intern);
    let agents_file = |name: &str| {
        home.path()
            .join(format!("agents/{name}.md"))
            .display()
            .to_string()
    };
    let twin = format!("{}: follows unknown profile 'nosuch'", agents_file("twin"));
    let bothns = format!(
        "{}: allows subagent 'shd', which failed to load",
        agents_file("bothns")
    );
    let only_agent = format!(
        "{}: allows subagent 'shd', which failed to load",
        agents_file("only_agent")
    );
    let config = project.path().join(".rimz/config.toml");
    let row = |name: &str| {
        Err(format!(
            "{}: [subagents.profiles.{name}]: has no non-empty `description =`",
            config.display()
        ))
    };
    let into_subagents = "profile `ax` is defined under [agents.profiles], but `rimz subagents` \
         resolves [subagents.profiles]; move or copy the profile to the expected section";
    let into_agents = "profile `sy` is defined under [subagents.profiles], but `rimz agents` \
         resolves [agents.profiles]; launch it with `rimz agents sy --subagent-profile`, or move \
         or copy the profile to the expected section";
    let cases = [
        (ProfileScope::Subagents, "bothns", Ok(())),
        (ProfileScope::Agents, "twin", Err(twin)),
        (ProfileScope::Agents, "bothns", Err(bothns)),
        (ProfileScope::Agents, "only_sub", row("only_sub")),
        (ProfileScope::Agents, "fb,only_sub", row("only_sub")),
        (ProfileScope::Subagents, "only_agent", Err(only_agent)),
        // The other table's failure is its project row, which shadows the machine file.
        (ProfileScope::Agents, "dup", row("dup")),
        // Each spec resolves, beside a failed subagent row named by another reading of it.
        (ProfileScope::Agents, "fa-fast", Ok(())),
        (ProfileScope::Agents, "fb-fast", Ok(())),
        (ProfileScope::Agents, "claude-yolo", Ok(())),
        (ProfileScope::Agents, "sx", Ok(())),
        // A healthy row in the other table shadows its broken machine file, so the launch's own
        // wrong-doorway refusal answers.
        (
            ProfileScope::Subagents,
            "ax",
            Err(into_subagents.to_owned()),
        ),
        (ProfileScope::Agents, "sy", Err(into_agents.to_owned())),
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
            "--subagent-profile takes one profile name defined under [subagents.profiles], and \
             `ax` is defined only under [agents.profiles]; drop --subagent-profile to launch it"
                .to_owned(),
        ),
    ));
    assert_eq!(outcomes, expected);
    // `--subagent-profile` names the failed subagent file over the healthy agents row.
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
        Err(format!(
            "{}: follows unknown profile 'nosuch'",
            home.path().join("subagents/sx.md").display()
        )),
    );
}

/// A `subagents:` entry spelled as a kind alias is checked as the kind it names: with a failed
/// project subagent `antigravity`, a machine agent allowing `agy` fails as one allowing
/// `antigravity` does, plain or `+`, quoting the entry as written.
#[test]
fn a_subagents_alias_entry_fails_with_the_failed_row_of_its_kind() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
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
        "[subagents.profiles.antigravity]\ndescription = \"Agy\"\nharness = \"claude\"\n",
    );
    let cases = [
        ("agy_plain", "agy"),
        ("agy_plus", "agy"),
        ("kind_plain", "antigravity"),
        ("kind_plus", "antigravity"),
    ];
    let resolve = |spec: &str| {
        crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::new(&machine.tiers),
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .map(drop)
        .map_err(|err| err.to_string())
    };
    assert_eq!(
        cases.map(|(spec, _)| resolve(spec)),
        cases.map(|(spec, entry)| Err(format!(
            "{}: allows subagent '{entry}', which failed to load\ncaused by: {}: \
             [subagents.profiles.antigravity]: takes the name of an agent runtime; rename it",
            home.path().join(format!("agents/{spec}.md")).display(),
            project.path().join(".rimz/config.toml").display(),
        ))),
    );
}

/// A failed tier walk lists the reasons of the kinds it tried and no other, under `--tier` and in a
/// `tier:` definition's load: on a codex-only tier table, the engine kinds that no tier row
/// reaches stay out of the error, and a walk that reaches one, through `--harness`, lists it.
#[test]
fn a_failed_tier_walk_lists_only_the_kinds_it_tried() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let (machine, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("subagents/shd.md", "harness: claude"),
            ("agents/codex.md", "tools: [Read, Skill]\nsubagents: [shd]"),
            ("agents/plain.md", "harness: claude"),
            ("subagents/broken.md", "extends: nosuch"),
            // A broken base, since a missing one falls back to the built-in harness base.
            ("agents/opencode.md", "[broken"),
            (
                "agents/tiered.md",
                "harness: codex\ntier: intern\ntools: []\nsubagents: [broken]",
            ),
        ],
        "\"gpt-5.4\"",
        "[subagents.profiles.shd]\nharness = \"claude\"\n",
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
        tried.starts_with(&format!(
            "no eligible model at tier intern or above; codex: {}: allows subagent 'shd'",
            home.path().join("agents/plain.md").display()
        )) && !tried.contains("; opencode: ")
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
    // The `claude` base row holds renders and no definition, so its walk reads the renders'
    // exclusions.
    assert!(launch.profiles.0["claude"].definition.is_none());
    let renders = walk("claude", Some("opencode")).unwrap_err();
    assert!(
        renders.contains(&format!("; opencode: {failed_base}")) && !renders.contains("codex: "),
        "{renders}"
    );
    // A `tier:` definition's load walk lists only the kinds it tried, too.
    let tiered =
        launch_first_line(&machine, &launch, ProfileScope::Agents, "tiered", None).unwrap_err();
    assert!(
        tiered.starts_with(&format!(
            "{}: no eligible model at tier intern or above; codex: ",
            home.path().join("agents/tiered.md").display()
        )) && !tiered.contains("; opencode: ")
            && !tiered.contains("; pi: "),
        "{tiered}"
    );
}

#[test]
fn project_toml_accepts_model_inherit_only_in_subagents_with_optional_agent() {
    // Subagent TOML rows accept model = "inherit" with or without harness, and rows in either
    // table need neither harness nor extends (Decision 4).
    let value: toml::Value = toml::from_str(
        r#"
[profiles.model_only]
description = "Direct model-routed."
model = "sonnet"

[profiles.undecided]
description = "Direct undecided."

[subagents.profiles.general]
description = "Follows parent."
model = "inherit"
effort = "high"

[subagents.profiles.pinned]
description = "Pinned claude."
harness = "claude"
model = "inherit"

[subagents.profiles.no_edge]
description = "Subagent model-routed."
model = "sonnet"

[subagents.profiles.sub_undecided]
description = "Subagent undecided."
"#,
    )
    .unwrap();
    let repo = repo_config_from_value(&value).expect("rows without harness/extends parse");
    assert_eq!(
        repo.subagent_profiles.0["general"].model.as_deref(),
        Some("inherit")
    );
    assert_eq!(
        repo.profiles.0["model_only"].model.as_deref(),
        Some("sonnet")
    );

    // Full effective load materializes the typed marker, resolves model-only rows on the model's
    // home harness, and refuses undecided rows per row without failing siblings.
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &project,
        r#"
[profiles.model_only]
description = "Direct model-routed."
model = "sonnet"

[profiles.undecided]
description = "Direct undecided."

[subagents.profiles.general]
description = "Follows parent."
model = "inherit"
effort = "high"

[subagents.profiles.pinned]
description = "Pinned claude."
harness = "claude"
model = "inherit"

[subagents.profiles.no_edge]
description = "Subagent model-routed."
model = "sonnet"

[subagents.profiles.sub_undecided]
description = "Subagent undecided."
"#,
    );
    seed_definition_home(config.path());
    crate::trust::grant_with_roots(project.path(), config.path()).expect("grant");
    let loaded = load(&AgentsConfig::default(), project.path(), config.path()).unwrap();
    assert_eq!(loaded.profiles.0["model_only"].agent, "claude");
    assert_eq!(
        loaded.profiles.0["model_only"].model.as_deref(),
        Some("sonnet")
    );
    assert!(!loaded.profiles.0.contains_key("undecided"));
    let direct_err = loaded
        .definition_failure_for("undecided")
        .expect("undecided direct row must fail alone");
    assert!(
        direct_err.contains("[profiles.undecided]") && direct_err.contains("`harness`"),
        "{direct_err}"
    );

    let general = &loaded.subagent_profiles.0["general"];
    assert!(general.inherit_model);
    assert!(general.model.is_none());
    assert!(general.agent.is_empty());
    let pinned = &loaded.subagent_profiles.0["pinned"];
    assert!(pinned.inherit_model);
    assert!(pinned.model.is_none());
    assert_eq!(pinned.agent, "claude");
    assert_eq!(loaded.subagent_profiles.0["no_edge"].agent, "claude");
    assert!(!loaded.subagent_profiles.0.contains_key("sub_undecided"));
    let sub_err = loaded
        .subagent_profiles
        .failed("sub_undecided")
        .expect("undecided subagent row must fail alone");
    assert!(
        sub_err.contains("[subagents.profiles.sub_undecided]") && sub_err.contains("`harness`"),
        "{sub_err}"
    );

    // [profiles.*] and team role bindings refuse model = "inherit".
    for text in [
        "[profiles.worker]\nharness = 'claude'\nmodel = 'inherit'",
        "[profiles.worker]\nmodel = 'inherit'",
        "[agents.teams.work]\nroles = [{role = 'worker', profile = 'claude', model = 'inherit'}]",
    ] {
        let value: toml::Value = toml::from_str(text).unwrap();
        let err = repo_config_from_value(&value)
            .err()
            .expect(text)
            .to_string();
        assert!(err.contains("subagent"), "{text}: {err}");
    }

    // Kindless inheriting profile rows still run kind-independent chain validation (budget,
    // auto-compact).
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
            word,
            &launch,
            &commands,
        )
        .into_owned()
    };
    // Claimed healthy, claimed failed, claimed in the other tree, `-fast` on claimed bases,
    // unclaimed, already qualified, another workflow's stored name, inline `:role` on claimed
    // bases, and configured `:` cell words (commands and pack-qualified profiles) left intact.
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

    let mut table = crate::config::ProfilesConfig::default();
    let sample = crate::config::Profile::default();
    table.0.insert("planner".to_owned(), sample.clone());
    table.0.insert("~reviewer".to_owned(), sample.clone());
    table.0.insert("~crew.reviewer".to_owned(), sample.clone());
    table.0.insert("ship~triager".to_owned(), sample);
    let nameable: Vec<&str> = table.nameable().map(|(k, _)| k.as_str()).collect();
    assert_eq!(nameable, ["planner"]);

    // Referrer lookup table: RepoWorkflow > Repo > Machine; MachineWorkflow > Machine; Machine
    // only.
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
    // Pack-qualified names pass straight through; `<team>.<role>` seats follow the repo tier.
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

    // Multi-cell, `-fast`, and `:role` spec qualification at doorways and workflows.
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
        qualify_profile_spec(ProfileReferrer::Repo, "shared", &launch, &commands),
        "~shared"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::Repo,
            "shared-fast:lead",
            &launch,
            &commands
        ),
        "~shared-fast:lead"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::Repo,
            "shared, codex+repo_only:critic",
            &launch,
            &commands
        ),
        "~shared, codex+~repo_only:critic"
    );
    assert_eq!(
        qualify_profile_spec(ProfileReferrer::Repo, "crew.reviewer", &launch, &commands),
        "crew.reviewer"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::RepoWorkflow("ship"),
            "repo_only",
            &launch,
            &commands
        ),
        "~repo_only"
    );
    assert_eq!(
        qualify_profile_spec(
            ProfileReferrer::MachineWorkflow("ship"),
            "repo_only",
            &launch,
            &commands
        ),
        "repo_only"
    );
    assert_eq!(
        qualify_profile_spec(ProfileReferrer::Machine, "shared", &launch, &commands),
        "shared"
    );
}

#[test]
fn project_toml_refuses_written_tilde_references() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("workflows/land")).unwrap();
    std::fs::write(home.path().join("workflows/land/workflow.js"), "").unwrap();
    let (_, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[
            ("workflows/land/agents/triager.md", "harness: claude"),
            ("workflows/land/subagents/helper.md", "harness: claude"),
        ],
        "\"opus\"",
        concat!(
            "[profiles.bad_parent]\n",
            "description = \"Bad parent\"\n",
            "extends = \"land~triager\"\n",
            "[profiles.bad_sub]\n",
            "description = \"Bad sub\"\n",
            "harness = \"claude\"\n",
            "subagents = [\"land~helper\"]\n",
            "[profiles.\"land~own\"]\n",
            "description = \"Bad row name\"\n",
            "harness = \"claude\"\n",
            "[subagents.profiles.bad_child]\n",
            "description = \"Bad child\"\n",
            "extends = \"land~triager\"\n",
        ),
    );
    let config_path = project.path().join(".rimz/config.toml");
    let path_str = config_path.display().to_string();
    for (row, needle) in [
        ("bad_parent", "land~triager"),
        ("bad_sub", "land~helper"),
        ("land~own", "land~own"),
        ("bad_child", "land~triager"),
    ] {
        let detail = launch
            .definition_failure_for(row)
            .unwrap_or_else(|| panic!("expected refusal for project row {row}"));
        assert!(
            detail.contains(&path_str)
                && detail.contains(needle)
                && detail.contains("cannot be referenced"),
            "{row}: {detail}"
        );
    }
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
        project.path().join(".rimz/config.toml"),
        "[profiles.worker]\ndescription = 'Worker'\nharness = 'claude'\nsubagents = ['vim']\n",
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
    assert!(machine.definition_contexts.is_some());

    for (label, clear_contexts) in [("loaded contexts", false), ("fallback contexts", true)] {
        if clear_contexts {
            machine.definition_contexts = None;
        }
        let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();
        let detail = launch
            .definition_failure_for("worker")
            .unwrap_or_else(|| panic!("{label}: project profile naming command `vim` must fail"));
        assert!(
            detail.contains("allows unknown subagent profile(s) `vim`"),
            "{label}: {detail}"
        );
    }
}

#[test]
fn project_toml_retired_agent_refuses_per_row_and_harness_extends_load() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::write(
        home.path().join("agents/machine-base.md"),
        "---\ndescription: Machine base\nharness: claude\n---\nMachine.\n",
    )
    .unwrap();

    let project_toml = r#"
[profiles.good]
description = "Healthy Claude row."
harness = "claude"
model = "opus"
effort = "low"
args = "--claude-only"

[profiles.child]
description = "Inherits good."
extends = "good"

[profiles.moved]
description = "Both keys move onto codex."
harness = "codex"
extends = "good"

[profiles.old_runtime]
description = "Old runtime."
agent = "claude"

[profiles.old_variant]
description = "Old variant."
agent = "opencode-mini"

[profiles.old_parent]
description = "Old parent."
agent = "good"

[profiles.old_int]
description = "Old non-string."
agent = 7

[profiles.old_empty]
description = "Old empty."
agent = ""

[profiles.old_bool]
description = "Old bool."
agent = true

[profiles.old_plus_harness]
description = "Old beside new."
agent = "claude"
harness = "codex"

[profiles.old_wins_preconditions]
agent = "claude"
tools = ["Read"]

[profiles.old_machine_not_escape]
description = "Retired value is not read as trust escape."
agent = "machine-base"

[profiles.old_tilde_not_embedded]
description = "Retired value is not read as embedded edge."
agent = "wf~helper"

[profiles.old_newline]
description = "Newline value stays a single-line TOML basic string."
agent = "old\nprofile"

[profiles.old_controls]
description = "Control and quote bytes stay escaped in a basic string."
agent = "a\"b\\c\td\u007f"

[profiles.dep_on_old]
description = "Extends failed old row."
extends = "old_runtime"

[profiles.cross_harness]
description = "Profile in harness."
harness = "good"

[profiles.cross_extends]
description = "Runtime in extends."
extends = "claude"

[subagents.profiles.sub_good]
description = "Healthy subagent."
harness = "codex"

[subagents.profiles.sub_from_direct]
description = "Subagent extends direct."
extends = "good"

[subagents.profiles.sub_old_runtime]
description = "Subagent old runtime."
agent = "codex"

[subagents.profiles.sub_old_parent]
description = "Subagent old parent."
agent = "sub_good"

[subagents.profiles.sub_old_int]
description = "Subagent old int."
agent = 7

[agents.teams.good_team]
leader = "lead"
roles = [{ role = "lead", profile = "good" }]

[agents.teams.bad_team]
leader = "lead"
roles = [{ role = "lead", profile = "old_runtime" }]
"#;

    let (machine, launch) = load_trusted_project(home.path(), project.path(), "", project_toml);

    // Healthy siblings, inheritance, both-keys override, and unrelated team all load.
    assert_eq!(launch.profiles.0["good"].agent, "claude");
    assert_eq!(launch.profiles.0["child"].agent, "claude");
    assert_eq!(launch.profiles.0["child"].effort.as_deref(), Some("low"));
    assert_eq!(launch.profiles.0["moved"].agent, "codex");
    assert_eq!(launch.profiles.0["moved"].model, None);
    assert_eq!(launch.profiles.0["moved"].effort.as_deref(), Some("low"));
    assert_eq!(launch.profiles.0["moved"].args, None);
    assert_eq!(launch.subagent_profiles.0["sub_good"].agent, "codex");
    assert_eq!(
        launch.subagent_profiles.0["sub_from_direct"].agent,
        "claude"
    );
    assert!(launch.teams.0.contains_key("good_team"));
    assert!(!launch.teams.0.contains_key("bad_team"));
    let bad_team_err = launch
        .failed_teams
        .get("bad_team")
        .expect("team binding failed old_runtime must fail on its own name");
    assert!(
        bad_team_err.contains("harness = \"claude\""),
        "bad_team: {bad_team_err}"
    );

    // Every `agent =` row refuses singly with the exact replacement syntax, never generic
    // "unknown key(s)".
    let cases = [
        (
            ProfileScope::Agents,
            "profiles",
            "old_runtime",
            "`agent =` was replaced; write `harness = \"claude\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_variant",
            "`agent =` was replaced; write `harness = \"opencode-mini\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_parent",
            "`agent =` was replaced; write `extends = \"good\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_int",
            "`agent =` was replaced by `harness =` (provider runtime) and `extends =` (parent profile)",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_empty",
            "`agent =` was replaced by `harness =` (provider runtime) and `extends =` (parent profile)",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_bool",
            "`agent =` was replaced by `harness =` (provider runtime) and `extends =` (parent profile)",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_plus_harness",
            "`agent =` was replaced; write `harness = \"claude\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_wins_preconditions",
            "`agent =` was replaced; write `harness = \"claude\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_machine_not_escape",
            "`agent =` was replaced; write `extends = \"machine-base\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_tilde_not_embedded",
            "`agent =` was replaced; write `extends = \"wf~helper\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_newline",
            "`agent =` was replaced; write `extends = \"old\\nprofile\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "old_controls",
            "`agent =` was replaced; write `extends = \"a\\\"b\\\\c\\td\\u007F\"`",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "cross_harness",
            "; 'good' is a profile — write `extends = \"good\"` to inherit it",
        ),
        (
            ProfileScope::Agents,
            "profiles",
            "cross_extends",
            "`extends` names provider runtime 'claude', not a profile; write `harness = \"claude\"`",
        ),
        (
            ProfileScope::Subagents,
            "subagents.profiles",
            "sub_old_runtime",
            "`agent =` was replaced; write `harness = \"codex\"`",
        ),
        (
            ProfileScope::Subagents,
            "subagents.profiles",
            "sub_old_parent",
            "`agent =` was replaced; write `extends = \"sub_good\"`",
        ),
        (
            ProfileScope::Subagents,
            "subagents.profiles",
            "sub_old_int",
            "`agent =` was replaced by `harness =` (provider runtime) and `extends =` (parent profile)",
        ),
    ];
    let mut mismatches = Vec::new();
    for (scope, table, name, expected) in cases {
        let actual = match crate::harness::plan::resolve_launch(
            &launch,
            scope,
            &machine.agents.commands,
            Some(name),
            &crate::config::Selection::default(),
            crate::harness::plan::EmbeddedAdmission::None,
        ) {
            Err(err) => err.to_string(),
            Ok(_) => format!("UNEXPECTED OK for [{table}.{name}]"),
        };
        let section = format!("[{table}.{name}]");
        let missing_cross_prefix = name == "cross_harness"
            && !actual.contains("unknown `harness` 'good'; valid harnesses:");
        let wrong_retired_wording =
            matches!(name, "cross_harness" | "cross_extends") && actual.contains("`agent =`");
        if !actual.contains(&section)
            || !actual.contains(expected)
            || actual.contains("unknown key(s)")
            || missing_cross_prefix
            || wrong_retired_wording
        {
            mismatches.push(format!(
                "[{table}.{name}]: expected `{expected}` (no wrong-cause wording), got: {actual}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));

    // Dependent row reports the failed `agent =` parent in `caused by:`.
    let dep_err = launch
        .definition_failure_for("dep_on_old")
        .expect("dep_on_old must fail");
    assert!(
        dep_err.contains("follows `old_runtime`, which failed to load")
            && dep_err.contains("caused by:")
            && dep_err.contains("harness = \"claude\""),
        "{dep_err}"
    );

    // `agent =` beside `extends = "<machine profile>"` still triggers config-wide escape refusal.
    let escape_project = tempdir().unwrap();
    write_project_config(
        &escape_project,
        "[profiles.esc]\ndescription = \"Escapes\"\nagent = \"claude\"\nextends = \"machine-base\"\n",
    );
    crate::trust::grant_with_roots(escape_project.path(), home.path()).unwrap();
    let escape_err = load_with_roots(&machine, escape_project.path(), home.path())
        .err()
        .expect("extends naming machine profile must fail config-wide");
    assert!(
        matches!(
            escape_err,
            EffectiveConfigErr::Agents {
                source: LayoutErr::RepoProfileEscapesTrust { ref profile, ref base },
                ..
            } if profile == "esc" && base == "machine-base"
        ),
        "unexpected escape error: {escape_err:?}"
    );

    // Mistyped `harness` or `extends` fails config-wide as any mistyped profile key does.
    for bad in [
        "[profiles.bad]\ndescription = \"Bad\"\nharness = 7\n",
        "[profiles.bad]\ndescription = \"Bad\"\nextends = [\"good\"]\n",
    ] {
        let value: toml::Value = toml::from_str(bad).unwrap();
        assert!(
            repo_config_from_value(&value).is_err(),
            "mistyped edge key must fail config-wide: {bad}"
        );
    }
}

#[test]
fn trusted_toml_profile_keeps_portable_settings_on_unpinned_role_model_move() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(project.path().join(".rimz/prompts")).unwrap();
    let prompt_path = project.path().join(".rimz/prompts/x.md");
    std::fs::write(&prompt_path, "Profile x craft.\n").unwrap();

    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "",
        r#"
[profiles.x]
description = "Portable project profile."
harness = "claude"
model = "opus"
effort = "low"
system-prompt-file = "prompts/x.md"
args = "--claude-only"

[agents.teams.crew]
leader = "lead"
roles = [{ role = "lead", profile = "x", model = "astra" }]
"#,
    );

    // On its own provider, `x` carries its Claude args.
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
    assert!(base.args.iter().any(|arg| arg == "--claude-only"));

    // Unpinned team role model `astra` moves the seat onto Codex, keeping `x`'s portable effort
    // and prompt while taking the role's model and dropping Claude `args`.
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
        assert_eq!(
            cell.system_prompt_file,
            Some(crate::config::PromptSource::File(prompt_path.clone())),
            "{spec}"
        );
        assert!(
            !cell.args.iter().any(|arg| arg == "--claude-only"),
            "{spec}: Claude args must drop on Codex move: {:?}",
            cell.args
        );
    }
}

#[test]
fn trusted_toml_profile_keeps_portable_settings_on_unpinned_tier_climb() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    seed_definition_home(home.path());
    std::fs::create_dir_all(project.path().join(".rimz/prompts")).unwrap();
    let prompt_path = project.path().join(".rimz/prompts/x.md");
    std::fs::write(&prompt_path, "Profile x craft.\n").unwrap();

    let (machine, launch) = load_trusted_project(
        home.path(),
        project.path(),
        "[tiers]\nsenior = [\"opus\", \"astra\"]\n",
        r#"
[profiles.x]
description = "Portable project profile."
harness = "claude"
model = "opus"
effort = "low"
system-prompt-file = "prompts/x.md"
args = "--claude-only"
"#,
    );

    // Unpinned `--tier senior` skips unavailable `opus` (Claude) and falls through to `astra`
    // (Codex), keeping `x`'s portable effort and prompt while dropping Claude `args`.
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
    assert_eq!(cell.kind.as_str(), "codex");
    assert_eq!(cell.launch.model.as_deref(), Some("astra"));
    assert_eq!(cell.launch.effort.as_deref(), Some("low"));
    assert_eq!(
        cell.system_prompt_file,
        Some(crate::config::PromptSource::File(prompt_path))
    );
    assert!(
        !cell.args.iter().any(|arg| arg == "--claude-only"),
        "Claude args must drop on Codex tier move: {:?}",
        cell.args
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

    // Built-in roleless `peer` resolves cell 0 (`claude`), missing is None,
    // and a failed machine team surfaces its failure detail.
    assert_eq!(
        super::load_team_leader_seat_with_roots(&machine, None, config.path(), "peer").unwrap(),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "claude".to_owned(),
            index: 0,
        })
    );
    assert_eq!(
        super::load_team_leader_seat_with_roots(&machine, None, config.path(), "missing").unwrap(),
        None
    );
    let err = super::load_team_leader_seat_with_roots(&machine, None, config.path(), "broken")
        .expect_err("failed machine team surfaces its failure detail");
    assert!(err.contains("stages:"), "{err}");

    // Trusted project teams resolve role seats and non-zero roleless ordinals.
    let trusted_project = tempdir().unwrap();
    let (_m_ok, _l_ok) = load_trusted_project(
        config.path(),
        trusted_project.path(),
        "",
        r#"
[profiles.p]
description = "Lead"
harness = "claude"

[agents.teams.roled]
roles = [{ role = "lead", profile = "p" }]

[agents.teams.second]
leader = "codex"
layout = "claude,codex"
"#,
    );
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(trusted_project.path()),
            config.path(),
            "roled"
        )
        .unwrap(),
        Some(super::TeamLeaderSeat::Role("lead".to_owned()))
    );
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(trusted_project.path()),
            config.path(),
            "second"
        )
        .unwrap(),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "codex".to_owned(),
            index: 1,
        })
    );

    // A malformed project config must refuse instead of falling back to machine `peer`.
    let syntax_project = tempdir().unwrap();
    std::fs::create_dir_all(syntax_project.path().join(".rimz")).unwrap();
    std::fs::write(
        syntax_project.path().join(".rimz/config.toml"),
        "[agents.teams.peer\nbroken = ",
    )
    .unwrap();
    let err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(syntax_project.path()),
        config.path(),
        "peer",
    )
    .expect_err("broken project config must refuse instead of falling back to machine peer");
    assert!(err.contains("config.toml"), "{err}");

    // A trusted project with a broken `peer` override (hard validation error) refuses
    // instead of falling back to machine `peer`.
    let bad_override = tempdir().unwrap();
    std::fs::create_dir_all(bad_override.path().join(".rimz")).unwrap();
    std::fs::write(
        bad_override.path().join(".rimz/config.toml"),
        "[agents.teams.peer]\nleader = \"ghost\"\nlayout = \"claude,codex\"\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(bad_override.path(), config.path()).unwrap();
    let err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(bad_override.path()),
        config.path(),
        "peer",
    )
    .expect_err("broken trusted override of peer must refuse instead of falling back");
    assert!(err.contains("ghost"), "{err}");

    // An untrusted project overriding `peer` refuses as untrusted, while an
    // untrusted project declaring an unrelated team leaves machine `peer` working.
    let untrusted_override = tempdir().unwrap();
    std::fs::create_dir_all(untrusted_override.path().join(".rimz")).unwrap();
    std::fs::write(
        untrusted_override.path().join(".rimz/config.toml"),
        "[agents.teams.peer]\nleader = \"codex\"\nlayout = \"claude,codex\"\n",
    )
    .unwrap();
    let err = super::load_team_leader_seat_with_roots(
        &machine,
        Some(untrusted_override.path()),
        config.path(),
        "peer",
    )
    .expect_err("untrusted project override of peer must refuse");
    assert!(err.contains("untrusted"), "{err}");

    let untrusted_other = tempdir().unwrap();
    std::fs::create_dir_all(untrusted_other.path().join(".rimz")).unwrap();
    std::fs::write(
        untrusted_other.path().join(".rimz/config.toml"),
        "[agents.teams.other]\nleader = \"codex\"\nlayout = \"claude,codex\"\n",
    )
    .unwrap();
    assert_eq!(
        super::load_team_leader_seat_with_roots(
            &machine,
            Some(untrusted_other.path()),
            config.path(),
            "peer"
        )
        .unwrap(),
        Some(super::TeamLeaderSeat::Ordinal {
            label: "claude".to_owned(),
            index: 0,
        })
    );
}

#[test]
fn repo_config_refuses_auto_approve_in_profiles_subagents_teams_and_tasks() {
    // 1. Repo [profiles.<name>] mode = "auto-approve"
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &project,
        "[profiles.dev]\ndescription = \"Dev\"\nharness = \"claude\"\nmode = \"auto-approve\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let err = effective_profiles(&ProfilesConfig::default(), project.path(), config.path())
        .expect_err("repo profile auto-approve must refuse");
    assert!(err.to_string().contains("--auto-approve"), "{err}");
    assert!(
        matches!(
            err,
            EffectiveConfigErr::Agents {
                source: LayoutErr::RepoProfileSetsAutoApprove { ref profile },
                ..
            } if profile == "dev"
        ),
        "{err:?}"
    );

    // 2. Repo [subagents.profiles.<name>] mode = "auto-approve"
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &project,
        "[subagents.profiles.child]\ndescription = \"Child\"\nharness = \"claude\"\nmode = \"auto-approve\"\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let err = effective_profiles(&ProfilesConfig::default(), project.path(), config.path())
        .expect_err("repo subagent profile auto-approve must refuse");
    assert!(err.to_string().contains("--auto-approve"), "{err}");
    assert!(
        matches!(
            err,
            EffectiveConfigErr::Agents {
                source: LayoutErr::RepoSubagentProfileSetsAutoApprove { ref profile },
                ..
            } if profile == "child"
        ),
        "{err:?}"
    );

    // 3. Repo team role mode = "auto-approve"
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_project_config(
        &project,
        "[profiles.dev]\ndescription = \"Dev\"\nharness = \"claude\"\n\
         [agents.teams.squad]\nleader = \"lead\"\nlayout = \"lead\"\n\
         roles = [{ role = \"lead\", profile = \"dev\", mode = \"auto-approve\" }]\n",
    );
    crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    let err = effective_profiles(&ProfilesConfig::default(), project.path(), config.path())
        .expect_err("repo team role auto-approve must refuse");
    assert!(err.to_string().contains("--auto-approve"), "{err}");
    assert!(
        matches!(
            err,
            EffectiveConfigErr::Agents {
                source: LayoutErr::RepoTeamRoleSetsAutoApprove { ref team, ref role },
                ..
            } if team == "squad" && role == "lead"
        ),
        "{err:?}"
    );

    // 4. Repo team layout cells (<kind>-auto-approve, -fast, :role, alias)
    for (layout, expected_cell) in [
        ("claude-auto-approve", "claude-auto-approve"),
        ("claude-auto-approve-fast", "claude-auto-approve-fast"),
        ("codex,claude-auto-approve:lead", "claude-auto-approve:lead"),
        ("agy-auto-approve", "agy-auto-approve"),
    ] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        write_project_config(
            &project,
            &format!("[agents.teams.squad]\nlayout = \"{layout}\"\n"),
        );
        crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
        let err = effective_profiles(&ProfilesConfig::default(), project.path(), config.path())
            .expect_err("repo team layout auto-approve cell must refuse");
        assert!(
            err.to_string().contains("--auto-approve"),
            "{layout}: {err}"
        );
        assert!(
            matches!(
                err,
                EffectiveConfigErr::Agents {
                    source: LayoutErr::RepoTeamLayoutSetsAutoApprove { ref team, ref cell },
                    ..
                } if team == "squad" && cell == expected_cell
            ),
            "{layout}: {err:?}"
        );
    }

    // 5. Repo loop task targeting an auto-approve cell
    for target in [
        "claude-auto-approve",
        "claude-auto-approve-fast",
        "codex,claude-auto-approve:lead",
    ] {
        let project = tempdir().unwrap();
        let config = tempdir().unwrap();
        write_project_config(
            &project,
            &format!(
                "[tasks.sweep]\nkind = \"agent\"\ntarget = \"{target}\"\ncron = \"0 * * * *\"\n"
            ),
        );
        crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
        let err = load_project_tasks(project.path(), config.path())
            .expect_err("repo task targeting auto-approve cell must refuse");
        assert!(
            err.to_string().contains("--auto-approve"),
            "{target}: {err}"
        );
        assert!(
            matches!(
                err,
                EffectiveConfigErr::Tasks {
                    source: ProjectTasksErr::AutoApprove { ref task },
                    ..
                } if task == "sweep"
            ),
            "{target}: {err:?}"
        );
    }
}

#[test]
fn local_profiles_harness_bases_and_packs_may_set_auto_approve() {
    let project = tempdir().unwrap();
    let config = tempdir().unwrap();
    seed_definition_home(config.path());
    // Local user harness base sets mode: auto-approve; repo profile on claude inherits it.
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
    write_project_config(
        &project,
        "[profiles.repo_dev]\ndescription = \"Repo dev\"\nharness = \"claude\"\n",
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
        effective.profiles.0["repo_dev"].mode,
        Some(crate::agents::PermissionMode::AutoApprove),
        "repo profile inherits user's local claude.md opt-in"
    );
}

#[test]
fn project_toml_profiles_refuse_env_as_unknown_key() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let (_, launch) = load_definitions_in_project(
        home.path(),
        project.path(),
        &[],
        "\"opus\"",
        concat!(
            "[profiles.bad_inline]\n",
            "description = \"Inline env\"\n",
            "harness = \"claude\"\n",
            "env = { KEY = \"1\" }\n",
            "[profiles.bad_table]\n",
            "description = \"Table env\"\n",
            "harness = \"claude\"\n",
            "[profiles.bad_table.env]\n",
            "KEY = \"1\"\n",
            "[subagents.profiles.bad_sub]\n",
            "description = \"Subagent env\"\n",
            "harness = \"claude\"\n",
            "env = { KEY = \"1\" }\n",
        ),
    );
    let config_path = project.path().join(".rimz/config.toml");
    let path_str = config_path.display().to_string();
    let mut mismatches = Vec::new();
    for (table, row) in [
        ("profiles", "bad_inline"),
        ("profiles", "bad_table"),
        ("subagents.profiles", "bad_sub"),
    ] {
        if launch.profiles.0.contains_key(row) || launch.subagent_profiles.0.contains_key(row) {
            mismatches.push(format!("[{table}.{row}]: unexpectedly loaded"));
            continue;
        }
        match launch.definition_failure_for(row) {
            None => mismatches.push(format!("[{table}.{row}]: missing failure detail")),
            Some(detail) => {
                let expected = format!(
                    "{path_str}: [{table}.{row}]: has unknown key(s): `env`; remove or rename them"
                );
                if detail != expected {
                    mismatches.push(format!(
                        "[{table}.{row}]: expected {expected:?}, got {detail:?}"
                    ));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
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
    // Shared machine definitions + trait + home workflows (`ship` to be overridden, `other` kept).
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

    // Workflow-only project (no `.rimz/config.toml`) overriding `ship` and adding `only_repo`.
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

    // 1. Untrusted (held): machine rows stay intact and no repo rows load.
    let untrusted = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert_eq!(untrusted.profiles.0["ship~triager"].agent, "codex");
    assert!(untrusted.profiles.0.contains_key("ship~home_only"));
    assert!(untrusted.subagent_profiles.0.contains_key("ship~home_sub"));
    assert!(untrusted.has_definition_failure("ship~home_broken"));
    assert!(untrusted.profiles.0.contains_key("other~keeper"));
    assert!(!untrusted.profiles.0.contains_key("only_repo~worker"));
    assert!(!untrusted.subagent_profiles.0.contains_key("ship~repo_sub"));
    assert!(untrusted.project_definition_errors().is_empty());
    assert!(untrusted.repo_workflow_definition_errors().is_empty());
    assert!(untrusted.workflow_embedded_failures("ship").is_empty());

    // 2. Trusted (workflow-only repo with no `.rimz/config.toml`): repo rows load, and every
    //    machine `ship~*` row (including names the repo lacks and failures) is dropped.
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
    assert!(!trusted.has_definition_failure("ship~home_broken"));
    assert_eq!(trusted.definition_failure_for("ship~home_broken"), None);
    let ship = crate::config::ProfileReferrer::for_workflow("ship", |workflow| {
        trusted.is_repo_workflow(workflow)
    });
    assert_eq!(
        crate::config::qualify_profile_spec(ship, "home_only", &trusted, &commands),
        "home_only"
    );
    assert_eq!(
        crate::config::qualify_profile_spec(ship, "home_broken", &trusted, &commands),
        "home_broken"
    );
    assert_eq!(
        crate::config::qualify_profile_spec(ship, "triager", &trusted, &commands),
        "ship~triager"
    );
    assert!(trusted.profiles.0.contains_key("other~keeper"));

    // Overlay sources drop overridden home rows and point repo rows at repo files.
    let mut sources = base_sources.clone();
    trusted.overlay_profile_sources(&mut sources);
    assert!(
        sources
            .profile(ProfileScope::Agents, "ship~home_only")
            .is_none()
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

    // 3. Stale (held again after edit): reverts to machine rows.
    write(
        project.path(),
        ".rimz/workflows/ship/agents/triager.md",
        "---\ndescription: Edited repo triager\nharness: pi\n---\nEdited.\n",
    );
    let stale = load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert_eq!(stale.profiles.0["ship~triager"].agent, "codex");
    assert!(stale.profiles.0.contains_key("ship~home_only"));
    assert!(stale.subagent_profiles.0.contains_key("ship~home_sub"));
    assert!(stale.has_definition_failure("ship~home_broken"));
    assert!(!stale.profiles.0.contains_key("only_repo~worker"));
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

    // Isolated per-definition failure: no set-wide failure and good rows keep loading.
    assert!(launch.block_set_failure().is_ok());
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

    // Launching the broken embedded definition fails with its repo file detail; good and shared
    // succeed.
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
    // Home workflow embedded definitions keep isolation, auto-approve, and machine extends.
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

    // Project TOML defines repo profiles that repo workflow definitions may extend.
    write(
        project.path(),
        ".rimz/config.toml",
        r#"
[profiles.repo_base]
description = "Repo base"
harness = "claude"
effort = "low"

[subagents.profiles.repo_sub_base]
description = "Repo sub base"
harness = "claude"
"#,
    );
    write(project.path(), ".rimz/workflows/ship/workflow.js", "");
    // Accepted repository workflow definitions.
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
        ".rimz/workflows/ship/agents/child_repo_toml.md",
        "---\ndescription: Repo TOML child\nextends: repo_base\n---\nRepo TOML child.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/mode_auto.md",
        "---\ndescription: Auto mode\nharness: claude\nmode: auto\n---\nAuto.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/sub_same_wf.md",
        "---\ndescription: Sub from same-workflow agent\nextends: base\n---\nSub same wf.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/sub_repo_toml.md",
        "---\ndescription: Sub from repo TOML\nextends: repo_sub_base\n---\nSub repo toml.\n",
    );
    // Refused agents: isolation (host & scoped), auto-approve, machine extends (bare, own-name,
    // pack).
    write(
        project.path(),
        ".rimz/workflows/ship/agents/bad_iso.md",
        "---\ndescription: Bad iso host\nharness: claude\nisolation: host\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/bad_iso_scoped.md",
        "---\ndescription: Bad iso scoped\nharness: claude\nisolation: scoped\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/bad_auto.md",
        "---\ndescription: Bad auto-approve\nharness: claude\nmode: auto-approve\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/bad_ext_machine.md",
        "---\ndescription: Bad extends machine\nextends: reviewer\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/reviewer.md",
        "---\ndescription: Own-name extends machine\nextends: reviewer\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/bad_ext_pack.md",
        "---\ndescription: Bad extends pack\nextends: acme:reviewer\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/agents/child_of_bad_ext.md",
        "---\ndescription: Child of refused extends\nextends: bad_ext_machine\n---\nChild.\n",
    );
    // Refused subagents: isolation, auto-approve, machine extends (subagent, agent, pack).
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/bad_sub_iso.md",
        "---\ndescription: Bad sub iso\nharness: claude\nisolation: host\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/bad_sub_auto.md",
        "---\ndescription: Bad sub auto\nharness: claude\nmode: auto-approve\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/bad_sub_ext_sub.md",
        "---\ndescription: Bad sub extends machine sub\nextends: shared_sub\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/bad_sub_ext_agent.md",
        "---\ndescription: Bad sub extends machine agent\nextends: reviewer\n---\nBad.\n",
    );
    write(
        project.path(),
        ".rimz/workflows/ship/subagents/bad_sub_ext_pack.md",
        "---\ndescription: Bad sub extends pack\nextends: acme:shared_sub\n---\nBad.\n",
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    // Home workflow embedded definitions keep all powers.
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

    // Accepted repository workflow definitions load.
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
    assert_eq!(launch.profiles.0["ship~child_repo_toml"].agent, "claude");
    assert_eq!(
        launch.profiles.0["ship~child_repo_toml"].effort.as_deref(),
        Some("low")
    );
    assert_eq!(
        launch.profiles.0["ship~mode_auto"].mode,
        Some(crate::agents::PermissionMode::Auto)
    );
    assert_eq!(
        launch.subagent_profiles.0["ship~sub_same_wf"].agent,
        "claude"
    );
    assert_eq!(
        launch.subagent_profiles.0["ship~sub_repo_toml"].agent,
        "claude"
    );

    // Refused agents and subagents are excluded and fail launch naming file and rule.
    let failures = launch.workflow_embedded_failures("ship");
    let refused_agents = [
        ("ship~bad_iso", "agents/bad_iso.md", "isolation"),
        (
            "ship~bad_iso_scoped",
            "agents/bad_iso_scoped.md",
            "isolation",
        ),
        ("ship~bad_auto", "agents/bad_auto.md", "auto-approve"),
        (
            "ship~bad_ext_machine",
            "agents/bad_ext_machine.md",
            "machine profile",
        ),
        ("ship~reviewer", "agents/reviewer.md", "machine profile"),
        (
            "ship~bad_ext_pack",
            "agents/bad_ext_pack.md",
            "machine profile",
        ),
    ];
    for (key, rel, rule) in refused_agents {
        assert!(
            !launch.profiles.0.contains_key(key),
            "{key} should be refused"
        );
        let file = project.path().join(".rimz/workflows/ship").join(rel);
        let err = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &CommandsConfig::default(),
            Some(key),
            &crate::config::Selection::new(&machine.tiers),
            crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(&file.display().to_string()) && err.contains(rule),
            "{key}: expected path + {rule:?}, got: {err}"
        );
        assert!(
            failures
                .iter()
                .any(|line| line.contains(&file.display().to_string()) && line.contains(rule)),
            "{key}: missing from workflow_embedded_failures: {failures:#?}"
        );
    }

    let refused_subagents = [
        ("ship~bad_sub_iso", "subagents/bad_sub_iso.md", "isolation"),
        (
            "ship~bad_sub_auto",
            "subagents/bad_sub_auto.md",
            "auto-approve",
        ),
        (
            "ship~bad_sub_ext_sub",
            "subagents/bad_sub_ext_sub.md",
            "machine profile",
        ),
        (
            "ship~bad_sub_ext_agent",
            "subagents/bad_sub_ext_agent.md",
            "machine profile",
        ),
        (
            "ship~bad_sub_ext_pack",
            "subagents/bad_sub_ext_pack.md",
            "machine profile",
        ),
    ];
    for (key, rel, rule) in refused_subagents {
        assert!(
            !launch.subagent_profiles.0.contains_key(key),
            "{key} should be refused"
        );
        let file = project.path().join(".rimz/workflows/ship").join(rel);
        let err = crate::harness::plan::resolve_launch(
            &launch,
            ProfileScope::Subagents,
            &CommandsConfig::default(),
            Some(key),
            &crate::config::Selection::new(&machine.tiers),
            crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(&file.display().to_string()) && err.contains(rule),
            "{key}: expected path + {rule:?}, got: {err}"
        );
        assert!(
            failures
                .iter()
                .any(|line| line.contains(&file.display().to_string()) && line.contains(rule)),
            "{key}: missing from workflow_embedded_failures: {failures:#?}"
        );
    }

    // A same-workflow child extending a row refused for machine extends chains its cause.
    assert!(!launch.profiles.0.contains_key("ship~child_of_bad_ext"));
    let child_err = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &CommandsConfig::default(),
        Some("ship~child_of_bad_ext"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    )
    .unwrap_err()
    .to_string();
    let bad_ext_file = project
        .path()
        .join(".rimz/workflows/ship/agents/bad_ext_machine.md");
    assert!(
        child_err.contains("caused by:") && child_err.contains(&bad_ext_file.display().to_string()),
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

    // Edit every outside target after granting trust: trust stays Trusted because the hash only
    // recorded the refused link target strings, not the unhashed outside bytes.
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
    assert_eq!(report.state, TrustState::Trusted);

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch = load_with_roots(&machine, project.path(), home.path()).unwrap();

    // Escaping links are refused without reading their outside bytes (no `ship~spoofed`).
    assert!(!launch.profiles.0.contains_key("ship~worker"));
    assert!(!launch.profiles.0.contains_key("ship~spoofed"));
    assert!(!launch.subagent_profiles.0.contains_key("ship~helper"));
    assert!(!launch.profiles.0.contains_key("dir_escape~sneaky"));
    // In-folder symlink loads because its target bytes are hashed.
    assert!(launch.profiles.0.contains_key("ship~in_folder"));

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

    // Editing the in-folder symlink target makes trust Stale, proving hash and loader agree.
    write(
        project.path(),
        ".rimz/workflows/ship/shared_def.md",
        "---\ndescription: In-folder target v2\nharness: claude\n---\nEdited.\n",
    );
    let after_edit = crate::trust::status_with_roots(project.path(), home.path()).unwrap();
    assert_eq!(after_edit.state, TrustState::Stale);
}
