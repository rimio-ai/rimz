use super::*;

#[test]
fn mini_profiles_follow_the_canonical_base_and_provider_brand() {
    let profiles = toml::from_str("[opencode]\nagent = 'opencode'").unwrap();
    let reports = available_profiles(
        &profiles,
        &Default::default(),
        &Default::default(),
        ProfileScope::Agents,
    );
    assert!(reports.iter().any(|report| report.name == "opencode-mini"
        && report.harness.as_deref() == Some("opencode")
        && report.brand_kind.as_deref() == Some("opencode")));
    assert_eq!(provider_brand_kind("opencode-mini", &profiles), "opencode");
}

#[test]
fn embedded_rows_stay_out_of_the_profile_listing() {
    let profiles =
        toml::from_str("[planner]\nagent = 'claude'\n['land~triager']\nagent = 'claude'").unwrap();
    let reports = available_profiles(
        &profiles,
        &Default::default(),
        &Default::default(),
        ProfileScope::Agents,
    );
    let names = reports
        .iter()
        .map(|report| report.name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"planner"), "{names:?}");
    assert!(!names.iter().any(|name| name.contains('~')), "{names:?}");
}

#[test]
fn tier_profiles_show_concrete_models_and_fallback_in_cards_and_json() {
    let profiles = rimz::config::ProfilesConfig::from(std::collections::BTreeMap::from([(
        "planner".into(),
        rimz::config::Profile {
            agent: "claude".into(),
            model: Some("fable".into()),
            effort: Some("high".into()),
            model_tier: Some(rimz::config::tiers::TierProvenance {
                tier: rimz::config::tiers::ModelTier::Senior,
                fell_back: true,
            }),
            ..toml::from_str("agent = 'claude'").unwrap()
        },
    )]));
    let reports = available_profiles(
        &profiles,
        &Default::default(),
        &Default::default(),
        ProfileScope::Agents,
    );
    let json = serde_json::to_value(&reports).unwrap();
    assert_eq!(json[0]["harness"], "claude");
    assert!(json[0].get("agent").is_none());
    assert_eq!(json[0]["tier"], "senior");
    assert_eq!(json[0]["model"], "fable");
    let mut output = Vec::new();
    profile_cards(&reports, ProfileListing::Teams, &mut output).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("senior"));
    assert!(output.contains("fallback"));
}

#[test]
fn profiles_render_as_cards_with_independent_model_and_effort_segments() {
    let reports = vec![
        AgentProfileReport {
            allowed_tools: Vec::new(),
            tier: None,
            tier_fallback: None,
            name: "planner".to_owned(),
            source: "profile",
            origin: DefinitionOrigin::default(),
            brand_kind: Some("codex".to_owned()),
            harness: Some("codex".to_owned()),
            model: Some("gpt-5.6".to_owned()),
            effort: Some("high".to_owned()),
            fast: true,
            description: Some("Plans the work".to_owned()),
            path: Some(PathBuf::from("/tmp/.agents/agents/planner.md")),
        },
        AgentProfileReport {
            allowed_tools: Vec::new(),
            tier: None,
            tier_fallback: None,
            name: "reviewer".to_owned(),
            source: "profile",
            origin: DefinitionOrigin::default(),
            brand_kind: Some("claude".to_owned()),
            harness: Some("claude".to_owned()),
            model: None,
            effort: Some("max".to_owned()),
            fast: false,
            description: Some("Reviews the result".to_owned()),
            path: None,
        },
        AgentProfileReport {
            allowed_tools: Vec::new(),
            tier: None,
            tier_fallback: None,
            name: "coder".to_owned(),
            source: "profile",
            origin: DefinitionOrigin::default(),
            brand_kind: Some("codex".to_owned()),
            harness: Some("codex".to_owned()),
            model: Some("gpt-5.6".to_owned()),
            effort: None,
            fast: false,
            description: None,
            path: None,
        },
        AgentProfileReport {
            allowed_tools: Vec::new(),
            tier: None,
            tier_fallback: None,
            name: "lint".to_owned(),
            source: "command",
            origin: DefinitionOrigin::default(),
            brand_kind: None,
            harness: None,
            model: None,
            effort: None,
            fast: false,
            description: None,
            path: Some(PathBuf::from("/tmp/rimz/config.toml")),
        },
    ];
    let mut output = Vec::new();

    profile_cards(
        &reports,
        ProfileListing::Agents {
            team_profiles_hidden: false,
        },
        &mut anstream::StripStream::new(&mut output),
    )
    .expect("render profile cards");

    insta::assert_snapshot!(String::from_utf8(output).expect("utf-8"), @r"
    planner — codex · gpt-5.6 · high · fast [mine]
      Plans the work
      /tmp/.agents/agents/planner.md

    reviewer — claude · max [mine]
      Reviews the result

    coder — codex · gpt-5.6 [mine]

    lint — command [mine]
      /tmp/rimz/config.toml
    ");
}

#[test]
fn paths_are_opt_in_for_json() {
    let mut reports = vec![AgentProfileReport {
        allowed_tools: Vec::new(),
        tier: None,
        tier_fallback: None,
        name: "planner".to_owned(),
        source: "profile",
        origin: DefinitionOrigin::default(),
        brand_kind: Some("codex".to_owned()),
        harness: Some("codex".to_owned()),
        model: None,
        effort: None,
        fast: false,
        description: None,
        path: Some(PathBuf::from("/tmp/.agents/agents/planner.md")),
    }];

    let json = serde_json::to_value(&reports).expect("serialize profile reports with paths");
    assert_eq!(json[0]["harness"], "codex");
    assert!(json[0].get("agent").is_none());
    assert_eq!(json[0]["path"], "/tmp/.agents/agents/planner.md");

    apply_path_visibility(&mut reports, false);

    let json = serde_json::to_value(&reports).expect("serialize profile reports without paths");
    assert!(json[0].get("path").is_none());
}

#[test]
fn empty_catalog_names_the_configuration_section() {
    let mut output = Vec::new();
    profile_cards(&[], ProfileListing::Subagents, &mut output).expect("render empty catalog");

    assert_eq!(
        String::from_utf8(output).expect("utf-8"),
        "No subagent profiles configured.\n\
         Add subagents/<name>.md in your agents home.\n"
    );
}

#[test]
fn empty_agent_catalog_points_at_hidden_team_profiles() {
    let mut output = Vec::new();
    profile_cards(
        &[],
        ProfileListing::Agents {
            team_profiles_hidden: true,
        },
        &mut output,
    )
    .expect("render empty catalog");

    assert_eq!(
        String::from_utf8(output).expect("utf-8"),
        "No profiles or commands configured.\n\
         Add agents/<name>.md in your agents home, or [agents.commands] in config.toml.\n\
         Team role profiles are hidden; list them with `rimz teams profiles`.\n"
    );
}

#[test]
fn disabled_subagent_catalog_has_no_reports() {
    assert!(
        subagent_reports(
            SubagentCatalog::Disabled,
            &rimz::config::ProfilesConfig::default(),
            &rimz::config::AgentSpecSources::default(),
        )
        .is_empty()
    );
}

#[test]
fn allowed_tools_cards_and_json_follow_profile_and_subagent_catalogs() {
    for allowed_tools in [
        Some(vec![
            "Bash(git *)".parse().unwrap(),
            "Read".parse().unwrap(),
        ]),
        None,
        Some(Vec::new()),
    ] {
        let shown = allowed_tools
            .as_ref()
            .is_some_and(|rules| !rules.is_empty());
        let profiles = rimz::config::ProfilesConfig::from(std::collections::BTreeMap::from([(
            "fixer".to_owned(),
            rimz::config::Profile {
                allowed_tools,
                description: Some("Keeps branch current".into()),
                ..profile("claude")
            },
        )]));
        let commands = rimz::config::CommandsConfig::default();
        let sources = rimz::config::AgentSpecSources::default();
        let catalog = rimz::harness::subagent_policy::catalog(
            None,
            None,
            ProfileScope::Agents,
            &Default::default(),
            &profiles,
            |_| false,
            |_| false,
        );
        for (reports, listing) in [
            (
                available_profiles(&profiles, &commands, &sources, ProfileScope::Agents),
                ProfileListing::Agents {
                    team_profiles_hidden: false,
                },
            ),
            (
                subagent_reports(catalog, &profiles, &sources),
                ProfileListing::Subagents,
            ),
        ] {
            let json = serde_json::to_value(&reports).unwrap();
            assert_eq!(json[0]["harness"], "claude");
            assert!(json[0].get("agent").is_none());
            let mut output = Vec::new();
            profile_cards(&reports, listing, &mut output).unwrap();
            let output = String::from_utf8(output).unwrap();
            if shown {
                assert_eq!(
                    json[0]["allowed_tools"],
                    serde_json::json!(["Bash(git *)", "Read"])
                );
                assert!(
                    output.contains("  Keeps branch current\n  allowed-tools: Bash(git *), Read\n"),
                    "{output}"
                );
            } else {
                assert!(json[0].get("allowed_tools").is_none());
                assert!(!output.contains("allowed-tools:"));
            }
        }
    }
}

#[test]
fn chained_profiles_resolve_the_provider_for_brand_tint() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(home.path().join("agents")).expect("agents dir");
    std::fs::write(
        home.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read]\n---\nClaude.\n",
    )
    .expect("write claude base");
    std::fs::write(
        home.path().join("agents/planner.md"),
        "---\ndescription: Planner\nharness: claude\n---\n",
    )
    .expect("write planner");
    std::fs::write(
        home.path().join("agents/deep.md"),
        "---\ndescription: Deep\nextends: planner\n---\n",
    )
    .expect("write deep");
    let machine =
        rimz::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .expect("load machine config");

    let reports = available_profiles(
        &machine.agents.profiles,
        &rimz::config::CommandsConfig::default(),
        &rimz::config::AgentSpecSources::default(),
        ProfileScope::Agents,
    );
    let deep = reports
        .iter()
        .find(|report| report.name == "deep")
        .expect("deep profile");
    assert_eq!(deep.harness.as_deref(), Some("claude"));
    assert_eq!(deep.brand_kind.as_deref(), Some("claude"));
    let deep_json = serde_json::to_value(deep).expect("serialize profile");
    assert_eq!(deep_json["harness"], "claude");
    assert!(deep_json.get("agent").is_none());
    assert!(deep_json.get("brand_kind").is_none());

    let chained = rimz::config::ProfilesConfig::from(std::collections::BTreeMap::from([
        ("deep".to_owned(), profile("planner")),
        ("planner".to_owned(), profile("claude")),
        ("claude".to_owned(), profile("claude")),
    ]));
    assert_eq!(provider_brand_kind("planner", &chained), "claude");
}

#[test]
fn team_role_profiles_split_from_standalone_profiles() {
    let profiles = rimz::config::ProfilesConfig::from(std::collections::BTreeMap::from([
        ("forge.coder".to_owned(), profile("claude")),
        ("gone.coder".to_owned(), profile("claude")),
        ("coder".to_owned(), profile("claude")),
    ]));
    let commands =
        rimz::config::CommandsConfig([("forge.lint".to_owned(), "lint".to_owned())].into());
    let teams =
        rimz::config::TeamsConfig([("forge".to_owned(), rimz::config::Team::default())].into());
    let reports = available_profiles(
        &profiles,
        &commands,
        &rimz::config::AgentSpecSources::default(),
        ProfileScope::Agents,
    );

    let (team, standalone) = partition_team_profiles(reports, &teams);

    let names = |reports: &[AgentProfileReport]| {
        reports
            .iter()
            .map(|report| report.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&team), ["forge.coder"]);
    assert_eq!(names(&standalone), ["coder", "gone.coder", "forge.lint"]);
    let team_json = serde_json::to_value(&team).expect("serialize team profiles");
    assert_eq!(team_json[0]["harness"], "claude");
    assert!(team_json[0].get("agent").is_none());
    let standalone_json = serde_json::to_value(&standalone).expect("serialize standalone profiles");
    let command_json = standalone_json
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "forge.lint")
        .unwrap();
    assert!(command_json.get("harness").is_none());
    assert!(command_json.get("agent").is_none());
}

#[test]
fn cyclic_profile_brand_falls_back_to_the_raw_agent() {
    let profiles = rimz::config::ProfilesConfig::from(std::collections::BTreeMap::from([
        ("planner".to_owned(), profile("reviewer")),
        ("reviewer".to_owned(), profile("planner")),
    ]));

    assert_eq!(provider_brand_kind("reviewer", &profiles), "reviewer");
}

fn profile(agent: &str) -> rimz::config::Profile {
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
        agent: agent.to_owned(),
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
        args: None,
        env: Default::default(),
    }
}

#[test]
fn subagent_reports_read_embedded_path_origin_and_tuning_under_bare_name() {
    let home = tempfile::tempdir().unwrap();
    let write = |rel: &str, body: &str| {
        let path = home.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write(
        "subagents/helper.md",
        "---\ndescription: Shared helper\nharness: claude\ntools: [Read]\n---\nShared.",
    );
    write(
        "workflows/land/workflow.js",
        "export const meta = { name: 'land' }\nexport default async function () {}\n",
    );
    write(
        "workflows/land/agents/triager.md",
        "---\ndescription: Triager\nharness: claude\nsubagents: [helper]\n---\nTriager.",
    );
    write(
        "workflows/land/subagents/helper.md",
        "---\ndescription: Land helper\nharness: codex\neffort: high\nfast: true\nallowed-tools: [Read]\n---\nLand helper.",
    );
    let commands = rimz::config::CommandsConfig::default();
    let loaded = rimz::config::definitions::load(
        home.path(),
        rimz::config::definitions::SkillCheck::Skip,
        &commands,
        &home.path().join("config.toml"),
        &rimz::config::tiers::TierConfig::default(),
        Some(rimz::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let catalog = rimz::harness::subagent_policy::catalog(
        Some("land~triager"),
        Some("claude"),
        ProfileScope::Agents,
        &loaded.agent_profiles,
        &loaded.subagent_profiles,
        |key| loaded.failed.contains_key(key),
        |_| false,
    );
    let reports = subagent_reports(catalog, &loaded.subagent_profiles, &loaded.sources);
    let [report] = reports.as_slice() else {
        panic!("expected one report, got {reports:?}");
    };
    assert_eq!(report.name, "helper");
    assert_eq!(
        report.origin,
        DefinitionOrigin::Workflow {
            workflow: "land".to_owned(),
            inherits: None,
        }
    );
    assert!(
        report
            .path
            .as_ref()
            .is_some_and(|path| path.ends_with("workflows/land/subagents/helper.md")),
        "{:?}",
        report.path
    );
    assert!(report.fast);
    assert_eq!(report.effort.as_deref(), Some("high"));
    assert_eq!(report.allowed_tools, vec!["Read".parse().unwrap()]);
    let report_json = serde_json::to_value(report).expect("serialize embedded subagent report");
    assert_eq!(report_json["harness"], "codex");
    assert!(report_json.get("agent").is_none());
}
