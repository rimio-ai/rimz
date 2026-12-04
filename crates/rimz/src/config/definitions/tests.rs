use super::*;
use crate::config::{CommandsConfig, PromptSource, SkillName};

#[test]
fn mini_definitions_and_seats_keep_the_variant_and_canonical_base() {
    let root = fixture();
    definition(
        root.path(),
        "agents/opencode.md",
        "",
        "OpenCode foundation.",
    );
    for (path, fields) in [
        (
            "agents/worker.md",
            "agent: opencode-mini\nmodel: deepseek-v4.1-flash",
        ),
        ("agents/child.md", "agent: worker"),
        ("agents/plain.md", "agent: opencode"),
        (
            "subagents/reader.md",
            "agent: opencode-mini\nmodel: deepseek-v4.1-flash",
        ),
    ] {
        definition(root.path(), path, fields, "Craft.");
    }
    team_definition(
        root.path(),
        TEAM_STAGES,
        &format!("{TEAM_ROLES}\n    tier: junior"),
        "Pipeline.",
    );
    let loaded = load_checked(root.path());
    assert!(
        loaded.errors.is_empty(),
        "mini must load: {:?}",
        loaded.errors
    );
    for profile in [
        &loaded.agent_profiles.0["worker"],
        &loaded.agent_profiles.0["child"],
        &loaded.agent_profiles.0["probe.lead"],
        &loaded.agent_profiles.0["probe.judge"],
        &loaded.subagent_profiles.0["reader"],
    ] {
        assert_eq!(profile.agent, "opencode");
        assert_eq!(
            profile.variant.map(|variant| variant.name),
            Some("opencode-mini")
        );
        assert!(
            !serde_json::to_value(profile)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("variant")
        );
        assert!(
            renders(profile)
                .iter()
                .all(|(kind, render)| { render.variant.is_none() || kind == "opencode" })
        );
    }
    let profile = &loaded.agent_profiles.0["child"];
    assert_eq!(
        profile.variant.map(|variant| variant.args),
        Some(["mini"].as_slice())
    );
    assert_eq!(
        crate::harness::spec::resolve_profile("child", &loaded.agent_profiles)
            .unwrap()
            .system_prompt_file
            .as_ref()
            .map(PromptSource::origin),
        Some(root.path().join("agents/opencode.md").as_path())
    );
    assert!(loaded.agent_profiles.0["plain"].variant.is_none());
}

#[test]
fn mini_runtime_name_is_reserved_for_markdown_definitions() {
    let root = fixture();
    definition(
        root.path(),
        "agents/opencode-mini.md",
        "agent: pi",
        "Craft.",
    );
    let loaded = load_checked(root.path());
    assert!(
        loaded
            .errors
            .iter()
            .any(|error| { error.message.contains("takes the name of an agent runtime") }),
        "{:?}",
        loaded.errors
    );
}

#[test]
fn example_bundles_load_without_external_definitions() {
    let bundles = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/teams");
    for entry in std::fs::read_dir(bundles).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_type().unwrap().is_dir() {
            continue;
        }
        let name = entry.file_name().into_string().unwrap();
        let path = entry.path().join(format!("{name}.md"));
        let text = std::fs::read_to_string(&path).unwrap();
        let (yaml, _) = frontmatter::split(&path, &text).unwrap();
        let team: frontmatter::TeamFrontmatter = frontmatter::parse(&path, yaml).unwrap();
        let root = tempfile::tempdir().unwrap();
        write(root.path(), &format!("teams/{name}.md"), &text);
        let agents = root.path().join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        for agent in std::fs::read_dir(entry.path().join("agents")).unwrap() {
            let agent = agent.unwrap();
            std::fs::copy(agent.path(), agents.join(agent.file_name())).unwrap();
        }
        let loaded = load_checked(root.path());
        assert!(loaded.errors.is_empty(), "{name}: {:?}", loaded.errors);
        assert_eq!(loaded.teams.0[&name].roles.len(), team.roles.len());
        for role in team.roles {
            assert!(
                loaded.agent_profiles.0.contains_key(&role.agent),
                "{name}: missing {}",
                role.agent
            );
        }
    }
}

#[test]
fn shared_skill_and_trait_text_is_read_once_per_load() {
    let root = fixture();
    write(
        root.path(),
        "skills/one/SKILL.md",
        "---\ndescription: Shared.\n---\nSkill.",
    );
    write(
        root.path(),
        "skills/one/agents/openai.yaml",
        "policy:\n  allow_implicit_invocation: true\n",
    );
    for (name, kind) in [("worker", "claude"), ("reviewer", "codex")] {
        definition(
            root.path(),
            &format!("agents/{name}.md"),
            &format!("agent: {kind}\ntools: [Skill]\nskills: [one]\ntraits: [shared]"),
            "${traits}",
        );
    }
    team_definition(
        root.path(),
        &format!("{TEAM_STAGES}\nconsensus: [shared]"),
        "  - agent: worker\n    role: lead\n    owns: [Plan, Implement]\n  - agent: reviewer\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    for text in ["Shared first.", "Shared changed."] {
        write(root.path(), "traits/shared.md", text);
        TEXT_READS.with(|reads| reads.borrow_mut().clear());
        let loaded = load_checked(root.path());
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert!(matches!(
            &loaded.teams.0["probe"].append_system_prompt_files[0],
            PromptSource::Text { text: piece, .. } if piece == text
        ));
        for (name, kind) in [("worker", "claude"), ("reviewer", "codex")] {
            let profile = &loaded.agent_profiles.0[name];
            assert_eq!(profile.agent, kind);
            assert!(profile.append_system_prompt_files.iter().any(|source| {
                matches!(source, PromptSource::Text { text: craft, .. } if craft == text)
            }));
        }
        TEXT_READS.with(|reads| {
            let reads = reads.borrow();
            assert!(reads.values().all(|count| *count == 1), "{reads:?}");
            for path in [
                "skills/one/SKILL.md",
                "skills/one/agents/openai.yaml",
                "traits/shared.md",
            ] {
                assert_eq!(
                    reads.get(&root.path().join(path)),
                    Some(&1),
                    "{path}: {reads:?}"
                );
            }
        });
    }
}

#[test]
fn skill_inventory_is_per_family_and_expires_with_the_load() {
    let root = tempfile::tempdir().unwrap();
    let library = root.path().join("skills");
    std::fs::create_dir_all(library.join("first")).unwrap();
    std::fs::write(library.join("first/SKILL.md"), "# First").unwrap();
    let env = BTreeMap::new();
    let check = SkillCheck::Check {
        env: &env,
        machine_isolation: super::super::Isolation::Scoped,
        cwd: None,
    };
    let catalog = SkillCatalog::new(check, root.path(), &crate::packs::resolve(root.path()));
    assert!(
        catalog
            .enumerate("claude", false)
            .unwrap()
            .unwrap()
            .skills
            .contains_key("first")
    );
    std::fs::rename(library.join("first"), library.join("second")).unwrap();
    assert!(
        catalog
            .enumerate("claude", false)
            .unwrap()
            .unwrap()
            .skills
            .contains_key("first")
    );
    assert!(
        catalog
            .enumerate("codex", false)
            .unwrap()
            .unwrap()
            .skills
            .contains_key("second")
    );
    assert!(
        SkillCatalog::new(check, root.path(), &crate::packs::resolve(root.path()))
            .enumerate("claude", false)
            .unwrap()
            .unwrap()
            .skills
            .contains_key("second")
    );
}

#[test]
fn unknown_model_cannot_invent_a_family_from_a_tier_only_parent() {
    let root = fixture();
    definition(
        root.path(),
        "agents/parent.md",
        "tier: senior\ntools: [Bash]",
        "Parent.",
    );
    definition(
        root.path(),
        "agents/child.md",
        "agent: parent\nmodel: unknown-model",
        "Child.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.iter().any(|error| error.path.ends_with("child.md") && error.message.contains("set `agent:`")), "{:?}", loaded.errors);
}

#[test]
fn tier_frontmatter_refusals_explain_the_fix() {
    for (fields, fragments) in [
        ("agent: claude\nmodel: senior", vec!["use `tier: senior`"]),
        (
            "tier: principle",
            vec!["principal", "intern", "junior", "senior"],
        ),
        ("tier: senior\nmodel: opus", vec!["keep one"]),
        ("tier: senior\neffort: +1", vec!["absolute effort", "omit"]),
        (
            "agent: codex\nmodel: opus",
            vec!["runs on 'codex'", "runs on 'claude'"],
        ),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("{fields}\ntools: [Bash]"),
            "",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        let message = loaded
            .errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        for fragment in fragments {
            assert!(
                message.contains(fragment),
                "{fields}: expected {fragment:?} in {message}"
            );
        }
    }
}

#[test]
fn tiers_skip_unrenderable_families_before_choosing_a_profile() {
    let root = fixture();
    let broken = "---\ndescription: Broken.\ntier: senior\n---\nBase.";
    write(root.path(), "agents/codex.md", broken);
    definition(
        root.path(),
        "agents/probe.md",
        "agent: codex\ntier: senior\ntools: [Bash]",
        "Craft.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(
        loaded
            .errors
            .iter()
            .all(|error| error.path.ends_with("agents/codex.md")),
        "{:?}",
        loaded.errors
    );
    assert_eq!(loaded.agent_profiles.0["probe"].agent, "claude");
    write(root.path(), "agents/claude.md", broken);
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(!loaded.agent_profiles.0.contains_key("probe"));
    let message = loaded
        .errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    for base in ["codex", "claude"] {
        let failed = format!(
            "whose kind base {} failed to load; fix that file",
            root.path().join(format!("agents/{base}.md")).display()
        );
        assert!(message.contains(&failed), "{message}");
    }
}

#[test]
fn listed_concrete_model_refuses_its_unbuildable_family_with_a_tier_hint() {
    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Broken.\ntier: senior\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/exact.md",
        "model: opus\ntools: [Bash]",
        "Work.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(!loaded.agent_profiles.0.contains_key("exact"));
    let error = loaded
        .errors
        .iter()
        .find(|error| error.path.ends_with("agents/exact.md"))
        .unwrap();
    for fragment in ["claude", "failed to load", "claude.md", "tier: senior"] {
        assert!(error.message.contains(fragment), "{error}");
    }
}

#[test]
fn tier_key_and_concrete_model_choose_the_nearest_runtime() {
    for (parent, child, kind, model) in [
        (
            "agent: codex\nmodel: astra",
            "agent: parent\ntier: principal",
            "claude",
            "fable",
        ),
        (
            "agent: codex\ntier: senior",
            "agent: parent\nmodel: opus",
            "claude",
            "opus",
        ),
        (
            "agent: codex\nmodel: astra",
            "tier: senior",
            "claude",
            "opus",
        ),
        (
            "agent: claude\nmodel: opus",
            "agent: codex\ntier: senior",
            "codex",
            "astra",
        ),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/parent.md",
            &format!("{parent}\ntools: [Bash]"),
            "Parent.",
        );
        definition(
            root.path(),
            "agents/child.md",
            &format!("{child}\ntools: [Bash]"),
            "Child.",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        assert!(loaded.errors.is_empty(), "{child}: {:?}", loaded.errors);
        let profile = &loaded.agent_profiles.0["child"];
        assert_eq!(profile.agent, kind, "{child}");
        assert_eq!(profile.model, Some(model.to_owned()), "{child}");
        assert_eq!(
            profile.model_tier.is_some(),
            child.contains("tier:"),
            "{child}"
        );
        assert!(profile.tier_stamp.is_none());
        assert!(profile.definition.is_some());
    }
}

#[test]
fn allowed_tools_inherit_clear_and_replace_on_seats() {
    let root = fixture();
    definition(
        root.path(),
        "agents/worker.md",
        "agent: claude\ntools: [Bash, AskUserQuestion]\nallowed-tools: [' Bash(git *) ', Read, Read, 'mcp__my-server__*']",
        "",
    );
    definition(root.path(), "agents/child.md", "agent: worker", "");
    definition(
        root.path(),
        "agents/clear.md",
        "agent: worker\nallowed-tools: []",
        "",
    );
    definition(
        root.path(),
        "subagents/helper.md",
        "agent: claude\ntools: [Bash]\nallowed-tools: [Read]",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        &format!("{TEAM_ROLES}\n    allowed-tools: [Write]"),
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let rules = |name: &str| {
        loaded.agent_profiles.0[name]
            .allowed_tools
            .as_ref()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rules("worker"),
        ["Bash(git *)", "Read", "mcp__my-server__*"]
    );
    assert_eq!(rules("child"), rules("worker"));
    assert!(rules("clear").is_empty());
    assert_eq!(rules("probe.lead"), rules("worker"));
    assert_eq!(rules("probe.judge"), ["Write"]);
    assert_eq!(
        loaded.subagent_profiles.0["helper"]
            .allowed_tools
            .as_ref()
            .unwrap()[0]
            .to_string(),
        "Read"
    );
}

#[test]
fn allowed_tools_refuse_malformed_rules_with_shape_and_rule() {
    for rule in [
        "Bash(git *",
        "Bash()",
        "(git)",
        "",
        "Bash(git) x",
        "Bash(git\n*)",
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/worker.md",
            &format!(
                "agent: claude\ntools: [Bash]\nallowed-tools: [{}]",
                serde_json::to_string(rule).unwrap()
            ),
            "",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        let error = loaded
            .errors
            .iter()
            .find(|error| error.path.ends_with("worker.md"))
            .unwrap();
        assert!(error.message.contains(&format!("{rule:?}")), "{error}");
        assert!(
            error
                .message
                .contains("non-empty (specifier) closing the rule"),
            "{error}"
        );
    }
}

#[test]
fn model_tiers_choose_the_nearest_preference_and_absolute_effort() {
    let root = fixture();
    definition(
        root.path(),
        "agents/parent.md",
        "agent: codex\ntier: principal\ntools: [Bash]",
        "Parent.",
    );
    definition(
        root.path(),
        "agents/child.md",
        "agent: parent\ntier: senior\neffort: high",
        "Child.",
    );
    definition(
        root.path(),
        "agents/claude-tier.md",
        "agent: claude\ntier: junior\neffort: max\ntools: [Bash]",
        "Claude.",
    );
    definition(
        root.path(),
        "agents/claude-integer.md",
        "agent: claude\ntier: principal\neffort: xhigh\ntools: [Bash]",
        "Integer.",
    );
    let loaded = clean(root.path());
    let parent = &loaded.agent_profiles.0["parent"];
    assert_eq!(parent.agent, "claude");
    let provenance = parent.model_tier.as_ref().unwrap();
    assert_eq!(provenance.tier.to_string(), "principal");
    assert_eq!(
        parent
            .definition
            .as_ref()
            .unwrap()
            .preference()
            .family
            .as_deref(),
        Some("codex")
    );
    assert!(!provenance.fell_back);
    let row = loaded.rows.iter().find(|row| row.name == "parent").unwrap();
    assert_eq!(serde_json::to_value(row).unwrap()["tier"], "principal");
    assert_eq!(parent.model, Some("fable".to_owned()));
    let child = &loaded.agent_profiles.0["child"];
    assert_eq!(child.agent, "claude");
    assert!(!child.model_tier.as_ref().unwrap().fell_back);
    assert_eq!(child.model, Some("opus".to_owned()));
    assert_eq!(child.effort.as_deref(), Some("high"));
    assert_eq!(
        loaded.agent_profiles.0["claude-tier"].effort.as_deref(),
        Some("max")
    );
    assert_eq!(
        loaded.agent_profiles.0["claude-integer"].effort.as_deref(),
        Some("xhigh")
    );
}

#[test]
fn model_tiers_are_identity_migrations() {
    for (family, tier, model) in [
        ("claude", "senior", "opus"),
        ("codex", "senior", "astra"),
        ("claude", "junior", "sonnet"),
        ("codex", "junior", "sol"),
        ("claude", "intern", "haiku"),
        ("codex", "intern", "luna"),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/concrete.md",
            &format!("model: {model}\ntools: [Bash]"),
            "Craft.",
        );
        definition(
            root.path(),
            "agents/tiered.md",
            &format!("agent: {family}\ntier: {tier}\ntools: [Bash]"),
            "Craft.",
        );
        let loaded = clean(root.path());
        let a = &loaded.agent_profiles.0["concrete"];
        let b = &loaded.agent_profiles.0["tiered"];
        assert!(a.model_tier.is_none());
        assert!(a.tier_stamp.is_none());
        assert!(a.definition.is_some());
        assert!(b.model_tier.is_some());
        assert_eq!(
            (&a.agent, &a.model, &a.effort),
            (&b.agent, &b.model, &b.effort)
        );
        assert_eq!(tool_args(&loaded, "concrete"), tool_args(&loaded, "tiered"));
    }
}

#[test]
fn model_tiers_refuse_the_old_key_relative_effort_and_unrenderable_tools() {
    for (fields, message) in [
        ("model: senior", "use `tier: senior`"),
        ("agent: grok\nmodel: senior", "use `tier: senior`"),
        (
            "model: opus\neffort: '+1'\ntools: [Bash]",
            "effort +1 is relative",
        ),
        (
            "agent: codex\ntier: principal\ntools: ['Agent(Unknown)']",
            "no eligible model at tier principal or above",
        ),
    ] {
        let root = fixture();
        definition(root.path(), "agents/probe.md", fields, "Craft.");
        error(root.path(), message);
    }
    let root = fixture();
    definition(
        root.path(),
        "agents/tiered.md",
        "agent: codex\ntier: senior\neffort: -1\ntools: [Bash]",
        "Craft.",
    );
    definition(root.path(), "agents/middle.md", "agent: tiered", "Craft.");
    definition(
        root.path(),
        "agents/probe.md",
        "agent: middle\nmodel: gpt-6-sol",
        "Craft.",
    );
    error(root.path(), "effort -1 is relative");
    error(root.path(), "follows `tiered`, which failed to load");
}

#[test]
fn model_tiers_keep_model_clients_and_team_seats_on_their_engine() {
    let mut actual = Vec::new();
    for kind in ["pi", "opencode"] {
        let root = fixture();
        definition(root.path(), "agents/opencode.md", "", "OpenCode base.");
        definition(
            root.path(),
            "agents/worker.md",
            &format!("agent: {kind}\ntier: senior\ntools: [Bash]"),
            "Craft.",
        );
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    tier: junior"),
            "Pipeline.",
        );
        let loaded = clean(root.path());
        for name in ["worker", "probe.lead", "probe.judge"] {
            let profile = &loaded.agent_profiles.0[name];
            actual.push((profile.agent.clone(), profile.model.clone()));
        }
    }
    assert_eq!(
        actual,
        ["pi", "opencode"]
            .into_iter()
            .flat_map(|kind| {
                ["opus", "opus", "sol"].map(|model| (kind.into(), Some(model.into())))
            })
            .collect::<Vec<_>>()
    );
}

#[test]
fn model_tiers_seats_use_the_role_tier_over_the_root_family() {
    for family in ["claude", "codex"] {
        let root = team_fixture();
        definition(
            root.path(),
            "agents/worker.md",
            &format!("agent: {family}\ntier: principal\ntools: [Bash]"),
            "Craft.",
        );
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    tier: junior\n    effort: high"),
            "Pipeline.",
        );
        let loaded = clean(root.path());
        let seat = &loaded.agent_profiles.0["probe.judge"];
        assert_eq!(seat.agent, "codex");
        assert_eq!(seat.model, Some("sol".to_owned()));
        assert_eq!(seat.effort.as_deref(), Some("high"));
    }
}

#[test]
fn empty_dir_inherits_on_agents_and_subagents_but_not_team_seats() {
    for scope in ["agents", "subagents"] {
        let root = fixture();
        definition(
            root.path(),
            &format!("{scope}/searcher.md"),
            "agent: claude\nempty-dir: true\ntools: [Read]",
            "Search.",
        );
        definition(
            root.path(),
            &format!("{scope}/child.md"),
            "agent: searcher",
            "Child.",
        );
        definition(
            root.path(),
            &format!("{scope}/local.md"),
            "agent: searcher\nempty-dir: false",
            "Local.",
        );
        let loaded = load_checked(root.path());
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let profiles = if scope == "agents" {
            &loaded.agent_profiles
        } else {
            &loaded.subagent_profiles
        };
        for (name, expected) in [("searcher", true), ("child", true), ("local", false)] {
            assert_eq!(
                serde_json::to_value(&profiles.0[name]).unwrap()["empty-dir"],
                expected
            );
            assert_eq!(
                crate::harness::spec::resolve_profile(name, profiles)
                    .unwrap()
                    .empty_dir,
                Some(expected)
            );
        }
        if scope != "agents" {
            continue;
        }
        assert!(
            serde_saphyr::from_str::<frontmatter::RoleFrontmatter>(
                "agent: searcher\nempty-dir: true"
            )
            .is_err()
        );
        for selected in ["searcher", "child"] {
            team_definition(
                root.path(),
                TEAM_STAGES,
                &format!(
                    "  - agent: {selected}\n    role: lead\n    owns: [Plan, Implement]\n  - agent: local\n    role: judge\n    owns: [Review]"
                ),
                "Pipeline.",
            );
            let loaded = load_checked(root.path());
            assert!(
                loaded.errors.iter().any(|err| {
                    let message = err.to_string();
                    message.contains(selected)
                        && message.contains("empty-dir")
                        && message.contains("share")
                }),
                "{:?}",
                loaded.errors
            );
        }
        team_definition(
            root.path(),
            TEAM_STAGES,
            "  - agent: local\n    role: lead\n    owns: [Plan, Implement]\n  - agent: local\n    role: judge\n    owns: [Review]",
            "Pipeline.",
        );
        let loaded = load_checked(root.path());
        assert!(
            loaded.errors.is_empty(),
            "false clears inherited empty-dir for teams: {:?}",
            loaded.errors
        );
    }
}

#[test]
fn team_seats_take_empty_dir_only_from_the_base_of_the_kind_they_run_on() {
    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\nempty-dir: true\n---\nBase.",
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\ntools: [Bash]\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/worker.md",
        "agent: claude\ntools: [Read]",
        "Work.",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: worker\n    role: lead\n    owns: [Plan, Implement]\n    model: astra\n    tools: [Bash]\n  - agent: worker\n    role: judge\n    owns: [Review]\n    model: astra\n    tools: [Bash]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    assert_eq!(loaded.agent_profiles.0["worker"].empty_dir, Some(true));
    assert_eq!(
        (
            loaded.agent_profiles.0["probe.lead"].agent.as_str(),
            loaded.agent_profiles.0["probe.lead"].empty_dir,
        ),
        ("codex", None)
    );
}

#[test]
fn isolation_defaults_inherit_but_roles_cannot_set_them() {
    let root = fixture();
    definition(
        root.path(),
        "agents/admin.md",
        "agent: claude\nisolation: host\ntools: [Bash]",
        "Admin.",
    );
    definition(root.path(), "agents/child.md", "agent: admin", "Child.");
    definition(
        root.path(),
        "agents/boxed.md",
        "agent: admin\nisolation: scoped",
        "Boxed.",
    );
    let loaded = clean(root.path());
    for (name, expected) in [("admin", "host"), ("child", "host"), ("boxed", "scoped")] {
        let value = serde_json::to_value(&loaded.agent_profiles.0[name]).unwrap();
        assert_eq!(value["isolation"], expected);
    }
    assert!(
        serde_saphyr::from_str::<frontmatter::RoleFrontmatter>("agent: admin\nisolation: host")
            .is_err()
    );
}

fn team_fixture() -> tempfile::TempDir {
    let root = fixture();
    definition(root.path(), "subagents/general.md", "agent: pi", "");
    definition(
        root.path(),
        "agents/worker.md",
        "model: opus\ntools: [Bash, Skill, AskUserQuestion]\nskills: [work]\nsubagents: [general]",
        "Craft.\n\n${traits}",
    );
    root
}

fn team_definition(root: &Path, fields: &str, roles: &str, body: &str) {
    write(
        root,
        "teams/probe.md",
        &format!("---\n{fields}\nroles:\n{roles}\n---\n{body}"),
    );
}

const TEAM_ROLES: &str = "  - agent: worker\n    role: lead\n    owns: [Plan, Implement]\n  - agent: worker\n    role: judge\n    owns: [Review]";
const TEAM_STAGES: &str = "leader: lead\nstages: [Plan, Implement, Review]";

#[test]
fn idle_compact_rides_definitions_and_role_overlays_with_inheritance() {
    let floor = |loaded: &LoadedDefinitions, name: &str| {
        serde_json::to_value(&loaded.agent_profiles.0[name]).unwrap()["idle-compact"].clone()
    };
    for (raw, expected) in [
        ("100k", "100k"),
        ("1000k", "1000k"),
        ("250000", "250k"),
        ("off", "off"),
        ("false", "off"),
    ] {
        let root = team_fixture();
        definition(
            root.path(),
            "agents/worker.md",
            &format!(
                "model: opus\ntools: [Bash, Skill, AskUserQuestion]\nskills: [work]\nsubagents: [general]\nidle-compact: {raw}"
            ),
            "Craft.\n\n${traits}",
        );
        definition(
            root.path(),
            "agents/derived.md",
            "agent: worker",
            "Derived.",
        );
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    idle-compact: 50k"),
            "Pipeline.",
        );
        let loaded = clean(root.path());
        for name in ["worker", "derived", "probe.lead"] {
            assert_eq!(floor(&loaded, name), expected, "{name}: {raw}");
        }
        assert_eq!(floor(&loaded, "probe.judge"), "50k", "{raw}");
        let roles = serde_json::to_value(&loaded.teams.0["probe"].roles).unwrap();
        assert!(roles[1]["idle-compact"].is_null(), "the overlay carries it");
    }
}

#[test]
fn smart_compact_rides_definitions_roles_and_subagents_with_inheritance() {
    let actual: Vec<_> = [
        ("200k", "200000"),
        ("70%", "70%"),
        ("off", "off"),
        ("false", "off"),
        ("250000", "250000"),
    ]
    .map(|(raw, expected)| {
        let root = team_fixture();
        definition(
            root.path(),
            "agents/worker.md",
            &format!("agent: pi\nsmart-compact: {raw}"),
            "Craft.",
        );
        definition(
            root.path(),
            "agents/derived.md",
            "agent: worker",
            "Derived.",
        );
        definition(
            root.path(),
            "subagents/base.md",
            &format!("agent: pi\nsmart-compact: {raw}"),
            "Base.",
        );
        definition(root.path(), "subagents/child.md", "agent: base", "Child.");
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    smart-compact: 50k"),
            "Pipeline.",
        );
        let loaded = load_checked(root.path());
        let values: Vec<_> =
            ["worker", "derived", "probe.lead", "probe.judge"]
                .map(|name| {
                    loaded.agent_profiles.0.get(name).map(|profile| {
                        serde_json::to_value(profile).unwrap()["smart-compact"].clone()
                    })
                })
                .into_iter()
                .chain(["base", "child"].map(|name| {
                    loaded.subagent_profiles.0.get(name).map(|profile| {
                        serde_json::to_value(profile).unwrap()["smart-compact"].clone()
                    })
                }))
                .collect();
        (raw, expected, values)
    })
    .into();
    let expected: Vec<_> = actual
        .iter()
        .map(|(raw, expected, _)| {
            (
                *raw,
                *expected,
                [
                    *expected, *expected, *expected, "50000", *expected, *expected,
                ]
                .map(|value| Some(serde_json::json!(value)))
                .to_vec(),
            )
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn smart_compact_invalid_definitions_name_the_setting_and_grammar() {
    let actual: Vec<_> = ["true", "2h", "-1", "101%", "nonsense"]
        .map(|raw| {
            let root = fixture();
            definition(
                root.path(),
                "agents/bad.md",
                &format!("agent: pi\nsmart-compact: {raw}"),
                "Bad.",
            );
            let loaded = load_checked(root.path());
            loaded
                .errors
                .iter()
                .any(|error| error.message.contains("smart-compact takes"))
        })
        .into();
    assert_eq!(actual, [true; 5]);
}

#[test]
fn idle_compact_refuses_modes_durations_and_subagents() {
    for value in ["on", "true", "2h", "25m", "70%", "0"] {
        let root = team_fixture();
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    idle-compact: {value}"),
            "Pipeline.",
        );
        error(
            root.path(),
            "idle_compact takes off or a positive token floor in digits or k, such as 100k or 1000k",
        );
    }
    let root = fixture();
    definition(
        root.path(),
        "subagents/child.md",
        "agent: pi\nidle-compact: 100k",
        "",
    );
    error(
        root.path(),
        "sets `idle-compact:`, which a subagent never needs; remove it",
    );
}

#[test]
fn timeout_rides_subagent_definitions_with_inheritance() {
    let root = fixture();
    definition(
        root.path(),
        "subagents/base.md",
        "agent: pi\ntimeout: 90m",
        "Base.",
    );
    definition(root.path(), "subagents/child.md", "agent: base", "Child.");
    definition(
        root.path(),
        "subagents/longer.md",
        "agent: base\ntimeout: 2h",
        "Longer.",
    );
    definition(root.path(), "subagents/plain.md", "agent: pi", "Plain.");
    let loaded = clean(root.path());
    let minutes = |name: &str| {
        loaded.subagent_profiles.0[name]
            .timeout
            .map(|timeout| timeout.as_secs() / 60)
    };
    assert_eq!(
        ["base", "child", "longer", "plain"].map(minutes),
        [Some(90), Some(90), Some(120), None]
    );
}

#[test]
fn timeout_refuses_other_grammars_and_direct_profiles() {
    for value in ["90", "1h30m", "soon", "1.5h"] {
        let root = fixture();
        definition(
            root.path(),
            "subagents/bad.md",
            &format!("agent: pi\ntimeout: {value}"),
            "Bad.",
        );
        error(
            root.path(),
            &format!(
                "sets `timeout: {value}`, which is not a duration; write one whole number and \
                 a unit, s, m, h, or d, such as 90m"
            ),
        );
    }
    let root = fixture();
    definition(
        root.path(),
        "agents/direct.md",
        "agent: pi\ntimeout: 90m",
        "Direct.",
    );
    error(
        root.path(),
        "sets `timeout:`, which only a subagent definition takes; remove it, or move the \
         definition to subagents/",
    );
}

#[test]
fn keep_warm_lands_on_solo_profiles_with_inheritance_and_on_role_bindings() {
    let root = team_fixture();
    definition(
        root.path(),
        "agents/warm.md",
        "agent: claude\ntools: [Bash]\nkeep-warm: 2h",
        "Warm.",
    );
    definition(root.path(), "agents/heir.md", "agent: warm", "Heir.");
    definition(
        root.path(),
        "agents/cold.md",
        "agent: warm\nkeep-warm: off",
        "Cold.",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        &format!("{TEAM_ROLES}\n    keep-warm: 90m"),
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let two_hours = Some(crate::config::KeepWarm::For(std::time::Duration::from_secs(7200)).into());
    assert_eq!(loaded.agent_profiles.0["warm"].keep_warm, two_hours);
    assert_eq!(loaded.agent_profiles.0["heir"].keep_warm, two_hours);
    assert_eq!(
        loaded.agent_profiles.0["cold"].keep_warm,
        Some(crate::config::KeepWarm::Off.into())
    );
    assert_eq!(loaded.agent_profiles.0["worker"].keep_warm, None);
    let team = &loaded.teams.0["probe"];
    assert_eq!(team.roles[0].keep_warm, None);
    assert_eq!(
        team.roles[1].keep_warm,
        Some(crate::config::KeepWarm::For(std::time::Duration::from_secs(5400)).into())
    );
    let seat = &loaded.agent_profiles.0[&team.roles[1].profile];
    assert_eq!(
        seat.keep_warm, None,
        "the role binding owns a seat's horizon"
    );
    let roles = serde_json::to_value(&team.roles).unwrap();
    assert_eq!(roles[1]["keep-warm"], "90m");
}

#[test]
fn keep_warm_blocks_resolve_team_fields_and_yaml_off() {
    let root = team_fixture();
    team_definition(
        root.path(),
        &format!("{TEAM_STAGES}\nkeep-warm:\n  max: 6h\n  while: team.stage!=Done"),
        &format!("{TEAM_ROLES}\n    keep-warm:\n      max: off\n      while: off"),
        "Pipeline.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(
        loaded.errors.is_empty(),
        "keep-warm blocks must load: {:?}",
        loaded.errors
    );
    let team = serde_json::to_value(&loaded.teams.0["probe"]).unwrap();
    assert_eq!(team["keep-warm"]["max"], "6h");
    assert_eq!(team["keep-warm"]["while"], "team.stage!=Done");
    assert_eq!(team["roles"][1]["keep-warm"]["max"], "off");
    assert_eq!(team["roles"][1]["keep-warm"]["while"], "off");
    for value in ["false", "{ max: false }"] {
        definition(
            root.path(),
            "agents/cold.md",
            &format!("agent: claude\ntools: [Bash]\nkeep-warm: {value}"),
            "Cold.",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        assert!(
            loaded.errors.is_empty(),
            "YAML false means off: {:?}",
            loaded.errors
        );
    }
}

#[test]
fn keep_warm_refuses_flags_numbers_and_unitless_text() {
    for value in ["true", "0", "2x"] {
        let root = fixture();
        definition(
            root.path(),
            "agents/warm.md",
            &format!("agent: claude\ntools: [Bash]\nkeep-warm: {value}"),
            "Warm.",
        );
        error(root.path(), "keep-warm takes off or a duration such as 2h");
        let root = team_fixture();
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    keep-warm: {value}"),
            "Pipeline.",
        );
        error(root.path(), "keep-warm takes off or a duration such as 2h");
    }
}

#[test]
fn keep_warm_while_is_refused_on_standalone_definitions_in_both_namespaces() {
    for namespace in ["agents", "subagents"] {
        for clause in ["team.stage!=Done", "ci=passed", "off"] {
            let root = fixture();
            definition(
                root.path(),
                &format!("{namespace}/solo.md"),
                &format!("agent: claude\ntools: [Bash]\nkeep-warm: {{while: '{clause}'}}"),
                "Solo.",
            );
            let loaded = load(
                root.path(),
                SkillCheck::Skip,
                &CommandsConfig::default(),
                &root.path().join("config.toml"),
                &crate::config::tiers::TierConfig::default(),
                Some(crate::config::AutoCompactDefault::BuiltIn),
            );
            let errors = loaded
                .errors
                .iter()
                .map(|error| error.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                errors.contains("solo") && errors.contains(clause) && errors.contains("no board"),
                "{errors}"
            );
        }
    }
}

#[test]
fn team_seats_route_pi_question_tool_spellings_only_to_the_leader() {
    for question in ["ask_user_question", "AskUserQuestion"] {
        let root = fixture();
        definition(
            root.path(),
            "agents/worker.md",
            &format!("agent: pi\ntools: [{question}, read]"),
            "Work.",
        );
        team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
        let loaded = clean(root.path());
        for role in &loaded.teams.0["probe"].roles {
            assert_eq!(
                tool_args(&loaded, &role.profile),
                [
                    "--tools",
                    if role.role == "lead" {
                        "ask_user_question,read"
                    } else {
                        "read"
                    },
                    "--no-skills",
                ],
                "{question}: {}",
                role.role
            );
        }
    }
}

#[test]
fn team_seats_materialize_launch_settings_and_route_questions_to_leader() {
    let root = team_fixture();
    team_definition(
        root.path(),
        TEAM_STAGES,
        TEAM_ROLES,
        "Pipeline. @lead @judge @all @rimz @codex ${literal}",
    );
    let loaded = clean(root.path());
    let team = &loaded.teams.0["probe"];
    assert!(team.staged());
    assert!(team.scratch_files.is_none());
    assert!(team.consensus_file.is_none());
    assert!(team.consensus.is_empty());
    assert_eq!(team.leader.as_deref(), Some("lead"));
    assert_eq!(team.owner_of("Review"), Some("judge"));
    assert_eq!(team.roles[0].flip_compact, None);
    assert_eq!(team.roles[1].flip_compact, None);
    for role in &team.roles {
        let profile = &loaded.agent_profiles.0[&role.profile];
        assert_eq!(profile.agent, "claude");
        assert_eq!(profile.model.as_deref(), Some("opus"));
        assert_eq!(
            profile.auto_compact_default,
            Some(crate::config::AutoCompactDefault::BuiltIn)
        );
        assert_eq!(
            profile
                .skills
                .as_ref()
                .unwrap()
                .iter()
                .map(SkillName::as_str)
                .collect::<Vec<_>>(),
            ["work", "rimz-message"]
        );
        assert_eq!(profile.subagents.as_ref().unwrap(), &["general"]);
        assert_eq!(texts(profile), ["Craft."]);
        assert_eq!(
            tool_args(&loaded, &role.profile)
                .iter()
                .any(|arg| arg.contains("AskUserQuestion")),
            role.role == "lead"
        );
        assert_eq!(
            loaded.sources.agent_profiles[&role.profile].path,
            root.path().join("teams/probe.md")
        );
        let row = loaded
            .rows
            .iter()
            .find(|row| row.name == role.profile)
            .unwrap();
        assert_eq!(row.namespace, "team");
        assert_eq!(row.team.as_deref(), Some("probe"));
        assert_eq!(row.role.as_deref(), Some(role.role.as_str()));
        assert_eq!(row.owns, role.owns);
        assert_eq!(row.signals, role.signals);
    }
    assert_eq!(
        loaded.sources.team("probe"),
        Some(root.path().join("teams/probe.md").as_path())
    );
    assert_eq!(
        team.append_system_prompt_files,
        [PromptSource::Text {
            origin: root.path().join("teams/probe.md"),
            text: "Pipeline. @lead @judge @all @rimz @codex ${literal}".to_owned()
        }]
    );
}

#[test]
fn team_overlays_keep_ancestor_crafts_and_move_the_base() {
    let root = team_fixture();
    definition(
        root.path(),
        "agents/parent.md",
        "model: opus\ntools: [Bash, Skill, AskUserQuestion]\ntraits: [parent]\nskills: [work]",
        "Parent. ${traits}",
    );
    definition(
        root.path(),
        "agents/worker.md",
        "agent: parent\ntraits: [own]\nbudget: 2\nmodel-reminder: false",
        "Child. ${traits}",
    );
    for name in ["parent", "own", "role", "team"] {
        write(root.path(), &format!("traits/{name}.md"), name);
    }
    team_definition(
        root.path(),
        &format!("{TEAM_STAGES}\nname: rig\nlayout: lead+judge\ntraits: [team, own]"),
        &format!(
            "{TEAM_ROLES}\n    model: astra\n    mode: yolo\n    effort: medium\n    budget: 3/day\n    model-reminder: true\n    auto-compact: 500k\n    traits: [role, own]\n    skills: [replacement, reflect]\n    subagents: []\n    flip-compact: 'OFF'"
        ),
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let lead = &loaded.agent_profiles.0["rig.lead"];
    let judge = &loaded.agent_profiles.0["rig.judge"];
    assert_eq!(texts(lead), ["Parent. parent", "Child. own\n\nteam"]);
    assert_eq!(
        texts(judge),
        ["Parent. parent", "Child. own\n\nrole\n\nteam"]
    );
    assert_eq!(judge.agent, "codex");
    assert_eq!(judge.model.as_deref(), Some("astra"));
    assert_eq!(judge.mode, Some(crate::agents::PermissionMode::Yolo));
    assert_eq!(judge.effort.as_deref(), Some("medium"));
    assert_eq!(judge.budget.as_deref(), Some("3/day"));
    assert_eq!(judge.model_reminder, Some(true));
    assert_eq!(judge.auto_compact.as_deref(), Some("500k"));
    assert_eq!(judge.subagents, Some(Vec::new()));
    assert_eq!(
        judge
            .skills
            .as_ref()
            .unwrap()
            .iter()
            .map(SkillName::as_str)
            .collect::<Vec<_>>(),
        ["replacement", "reflect", "rimz-message"]
    );
    assert!(
        tool_args(&loaded, "rig.judge")
            .iter()
            .any(|arg| arg.contains("tools.experimental_request_user_input.enabled=false"))
    );
    assert_eq!(
        loaded.teams.0["rig"].roles[1].flip_compact,
        Some(crate::config::FlipCompact::Off)
    );
    assert_eq!(lead.budget.as_deref(), Some("2"));
    assert_eq!(lead.model_reminder, Some(false));
    assert_eq!(loaded.teams.0["rig"].layout.as_deref(), Some("lead+judge"));
}

#[test]
fn team_skill_clear_and_custom_model_keep_the_original_kind() {
    let root = team_fixture();
    team_definition(
        root.path(),
        TEAM_STAGES,
        &format!("{TEAM_ROLES}\n    model: custom\n    skills: []\n    flip-compact: 70%"),
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let judge = &loaded.agent_profiles.0["probe.judge"];
    assert_eq!(judge.agent, "claude");
    assert_eq!(judge.model.as_deref(), Some("custom"));
    assert_eq!(judge.skills, Some(vec!["rimz-message".parse().unwrap()]));
    assert_eq!(
        loaded.teams.0["probe"].roles[1].flip_compact,
        Some(crate::config::FlipCompact::Threshold(
            crate::store::message::AutoCompact::Percent(70)
        ))
    );
}

/// `rimz-wait` split into `rimz-shell` and `rimz-watch`; a profile still naming it is refused
/// with both.
#[test]
fn a_profile_naming_rimz_wait_is_refused_with_its_two_replacements() {
    for entry in ["rimz-wait", "rimz-wait:always"] {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("agent: claude\ncapabilities: [read, {entry}]"),
            "",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        assert_eq!(
            loaded
                .errors
                .iter()
                .map(|error| error.message.as_str())
                .collect::<Vec<_>>(),
            [format!(
                "lists `{entry}` in `capabilities:`, a capability RimZ split in two: list \
                 `rimz-shell` to run a command outside your turn, `rimz-watch` to wake on a \
                 condition, or both"
            )]
        );
    }
}

/// `rimz-blackboard` left the profile vocabulary: RimZ serves the board tools to every role seat
/// of a staged team, so a definition naming it, bare or marked, in `capabilities:` or `mcps:`, or in
/// `skills:` or `mcps:` beside `capabilities:`, is refused with that reason and never told to
/// move it into `capabilities:`, and so is a team role that lists it. A `+` entry nothing below
/// adds to is refused as a plain one.
#[test]
fn a_definition_naming_rimz_blackboard_is_refused_since_seats_are_served_the_board() {
    let reason = "RimZ serves the board tools to every role seat of a staged team and to no \
                  other launch, so drop the entry";
    let refused = |root: &Path| {
        load(
            root,
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        )
        .errors
        .into_iter()
        .map(|error| error.message)
        .collect::<Vec<_>>()
    };
    for entry in ["rimz-blackboard", "rimz-blackboard:deferred"] {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("agent: claude\ncapabilities: [read, '{entry}']"),
            "",
        );
        assert_eq!(
            refused(root.path()),
            [format!("lists `{entry}` in `capabilities:`, but {reason}")]
        );
        for mcps in [format!("github, '{entry}'"), format!("'+{entry}'")] {
            let root = fixture();
            definition(
                root.path(),
                "agents/probe.md",
                &format!("agent: claude\ntools: [Bash]\nmcps: [{mcps}]"),
                "",
            );
            assert_eq!(
                refused(root.path()),
                [format!(
                    "sets `mcps:` with an invalid mcps entry `{entry}`: {reason}"
                )]
            );
        }
        for (key, plus) in [("skills", ""), ("mcps", ""), ("skills", "+"), ("mcps", "+")] {
            let root = fixture();
            definition(
                root.path(),
                "agents/probe.md",
                &format!("agent: claude\ncapabilities: [read]\n{key}: ['{plus}{entry}']"),
                "",
            );
            assert_eq!(
                refused(root.path()),
                [format!(
                    "sets `capabilities:`, and its `{key}:` lists `{entry}`, but {reason}"
                )]
            );
        }
    }
    let submit_reason = "RimZ serves `submit` to every launch given an answer schema and to no \
                         other launch, so drop the entry";
    for entry in ["rimz-submit", "rimz-submit:deferred"] {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("agent: claude\ncapabilities: [read, '{entry}']"),
            "",
        );
        assert_eq!(
            refused(root.path()),
            [format!(
                "lists `{entry}` in `capabilities:`, but {submit_reason}"
            )]
        );
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("agent: claude\ncapabilities: [read]\nmcps: ['{entry}']"),
            "",
        );
        assert_eq!(
            refused(root.path()),
            [format!(
                "sets `capabilities:`, and its `mcps:` lists `{entry}`, but {submit_reason}"
            )]
        );
    }
    let root = team_fixture();
    team_definition(
        root.path(),
        TEAM_STAGES,
        &format!("{TEAM_ROLES}\n    mcps: [rimz-blackboard]"),
        "Pipeline.",
    );
    assert!(
        refused(root.path())
            .iter()
            .any(|message| message.contains(reason)),
        "{:?}",
        refused(root.path())
    );
}

#[test]
fn mcps_inherit_clear_override_on_roles_and_refuse_reserved_names() {
    let root = fixture();
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Bash]\nmcps: [' rimz-lsp ', github, rimz-lsp]",
        "",
    );
    definition(root.path(), "agents/child.md", "agent: parent", "");
    definition(
        root.path(),
        "agents/cleared.md",
        "agent: parent\nmcps: null",
        "",
    );
    let loaded = clean(root.path());
    let names = |name: &str| {
        loaded.agent_profiles.0[name]
            .mcps
            .as_ref()
            .map(|mcps| mcps.iter().map(ToString::to_string).collect::<Vec<_>>())
    };
    assert_eq!(
        names("parent"),
        Some(vec!["rimz-lsp".to_owned(), "github".to_owned()])
    );
    assert_eq!(names("child"), names("parent"));
    assert_eq!(names("cleared"), Some(Vec::new()));
    for (entry, shown) in [
        ("''", ""),
        ("'*:always'", "*:always"),
        ("github:eager", "github:eager"),
        ("rimz-chat", "rimz-chat"),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("agent: claude\ntools: [Bash]\nmcps: [{entry}]"),
            "",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        assert_eq!(
            loaded
                .errors
                .iter()
                .map(|error| error.message.as_str())
                .collect::<Vec<_>>(),
            [format!(
                "sets `mcps:` with an invalid mcps entry `{shown}`: list `*`, `rimz`, a RimZ \
                 capability (rimz-lsp, rimz-shell, rimz-watch, rimz-subagents, rimz-agents, \
                 rimz-teams, rimz-workflow, rimz-loop, rimz-message, rimz-ask, rimz-control, \
                 rimz-notes), or one of your own MCP servers, each name with an optional \
                 `:always` or `:deferred`"
            )]
        );
    }
    let root = fixture();
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ntools: [Bash]\nmcps: [github:always, github]",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert_eq!(
        loaded
            .errors
            .iter()
            .map(|error| error.message.as_str())
            .collect::<Vec<_>>(),
        [
            "sets `mcps:` with an invalid mcps entry `github`: `github:always` already gives \
          `github` another mark"
        ]
    );
    for (frontmatter, entries) in [
        (
            "mcps: [\"*\", rimz:deferred, rimz-lsp:always, github:always, github:always]",
            &["*", "rimz:deferred", "rimz-lsp:always", "github:always"][..],
        ),
        (
            "mcps:\n  - '*'\n  - rimz-watch:deferred\n  - linear",
            &["*", "rimz-watch:deferred", "linear"],
        ),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/marked.md",
            &format!("model: astra\ntools: [Bash]\n{frontmatter}"),
            "",
        );
        let loaded = clean(root.path());
        let names = loaded.agent_profiles.0["marked"]
            .mcps
            .as_ref()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(names, entries, "{frontmatter}");
    }
    let root = team_fixture();
    team_definition(
        root.path(),
        TEAM_STAGES,
        &format!("{TEAM_ROLES}\n    mcps: [rimz-notes]"),
        "Pipeline.",
    );
    let loaded = clean(root.path());
    assert_eq!(
        loaded.agent_profiles.0["probe.judge"].mcps,
        Some(vec![
            "rimz-notes".parse().unwrap(),
            "rimz-message".parse().unwrap(),
        ])
    );
}

#[test]
fn team_signal_wildcards_preserve_branch_scope_but_reject_self_wakes() {
    for (signal, key, valid) in [
        ("ci.failed", "branch", true),
        ("agent.ended", "handle", false),
        ("agent.ended", "session", false),
    ] {
        let root = team_fixture();
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!(
                "{TEAM_ROLES}\n    signals:\n      - signal: {signal}\n        match: {{{key}: \"*\"}}"
            ),
            "Pipeline.",
        );
        if valid {
            let loaded = clean(root.path());
            assert_eq!(
                loaded.teams.0["probe"].roles[1].signals[0].matches[key],
                "*"
            );
        } else {
            let loaded = load(
                root.path(),
                SkillCheck::Skip,
                &CommandsConfig::default(),
                &root.path().join("config.toml"),
                &crate::config::tiers::TierConfig::default(),
                Some(crate::config::AutoCompactDefault::BuiltIn),
            );
            assert!(
                loaded
                    .errors
                    .iter()
                    .any(|error| error.message.contains("handle or session"))
            );
        }
    }
}

#[test]
fn team_seats_keep_an_unplaceable_models_inherited_runtime() {
    let root = team_fixture();
    definition(
        root.path(),
        "agents/base.md",
        "agent: claude\ntools: [Bash]",
        "Base.",
    );
    definition(
        root.path(),
        "agents/worker.md",
        "agent: base\nmodel: my-custom-id",
        "Custom.",
    );
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = clean(root.path());
    let seat = &loaded.agent_profiles.0["probe.judge"];
    assert_eq!(seat.agent, "claude");
    assert_eq!(seat.model.as_deref(), Some("my-custom-id"));
}

#[test]
fn team_signal_bindings_preserve_matches_and_trim_prompts() {
    let root = team_fixture();
    team_definition(
        root.path(),
        TEAM_STAGES,
        &format!(
            "{TEAM_ROLES}\n    signals:\n      - ci.failed\n      - signal: 'pr.*'\n        match: {{branch: feat-x}}\n        prompt: ' Read it. '\n      - signal: agent.idle\n        match: {{handle: lead}}\n      - signal: agent.*\n        match: {{session: session-id}}"
        ),
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let roles = &loaded.teams.0["probe"].roles;
    assert!(roles[0].signals.is_empty());
    let signals = &roles[1].signals;
    assert_eq!(signals.len(), 4);
    assert_eq!(signals[0].signal, "ci.failed");
    assert_eq!(signals[1].matches["branch"], "feat-x");
    assert_eq!(signals[1].prompt.as_deref(), Some("Read it."));
    assert_eq!(signals[2].matches["handle"], "lead");
    assert_eq!(signals[3].matches["session"], "session-id");
}

#[test]
fn invalid_teams_publish_neither_roster_nor_seats() {
    let cases = [
        (
            "leader: lead",
            TEAM_ROLES.to_owned(),
            "Pipeline.",
            "declares no `stages:`",
        ),
        (
            "stages: [Plan, Implement, Review]",
            TEAM_ROLES.to_owned(),
            "Pipeline.",
            "no `leader:`",
        ),
        (
            "leader: nobody\nstages: [Plan, Implement, Review]",
            TEAM_ROLES.to_owned(),
            "Pipeline.",
            "not a declared role",
        ),
        (
            TEAM_STAGES,
            TEAM_ROLES.replace("owns: [Review]", "owns: [Unknown]"),
            "Pipeline.",
            "unknown stage",
        ),
        (
            TEAM_STAGES,
            TEAM_ROLES.replace("owns: [Review]", "owns: [Implement]"),
            "Pipeline.",
            "owned by both",
        ),
        (
            TEAM_STAGES,
            TEAM_ROLES.replace("owns: [Review]", "owns: []"),
            "Pipeline.",
            "has no owner",
        ),
        (
            TEAM_STAGES,
            TEAM_ROLES
                .replace("[Plan, Implement]", "[Implement, Review]")
                .replace("owns: [Review]", "owns: [Plan]"),
            "Pipeline.",
            "producer of a stage never referees",
        ),
        (
            TEAM_STAGES,
            TEAM_ROLES.replace("role: judge", "role: lead"),
            "Pipeline.",
            "twice",
        ),
        (
            TEAM_STAGES,
            TEAM_ROLES.to_owned(),
            "Pipeline. @missing",
            "undeclared handle",
        ),
        (TEAM_STAGES, TEAM_ROLES.to_owned(), "", "has no body"),
        (TEAM_STAGES, String::new(), "Pipeline.", "lists no roles"),
        (
            TEAM_STAGES,
            TEAM_ROLES.replace("agent: worker", "agent: general"),
            "Pipeline.",
            "agents only",
        ),
        (
            TEAM_STAGES,
            format!("{TEAM_ROLES}\n    meka: old"),
            "Pipeline.",
            "its model decides the runtime",
        ),
        (
            TEAM_STAGES,
            format!("{TEAM_ROLES}\n    mystery: true"),
            "Pipeline.",
            "unknown field",
        ),
        (
            TEAM_STAGES,
            format!("{TEAM_ROLES}\n    flip-compact: soon"),
            "Pipeline.",
            "flip-compact: soon",
        ),
        (
            TEAM_STAGES,
            format!("{TEAM_ROLES}\n    subagents: [nosuch]"),
            "Pipeline.",
            "unknown subagent",
        ),
        (
            TEAM_STAGES,
            format!("{TEAM_ROLES}\n    tools: [Agent, Bash]"),
            "Pipeline.",
            "lists `Agent` in `tools:` and sets `subagents:`",
        ),
        (
            TEAM_STAGES,
            format!("{TEAM_ROLES}\n    traits: [missing]"),
            "Pipeline.",
            "cannot read trait",
        ),
    ];
    for (fields, roles, body, needle) in cases {
        let root = team_fixture();
        team_definition(root.path(), fields, &roles, body);
        error(root.path(), needle);
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        assert!(loaded.teams.0.is_empty(), "{needle}");
        assert!(
            !loaded
                .agent_profiles
                .0
                .keys()
                .any(|name| name.starts_with("probe.")),
            "{needle}"
        );
        assert!(
            !loaded.rows.iter().any(|row| row.team.is_some()),
            "{needle}"
        );
    }
}

#[test]
fn malformed_signals_fail_before_the_team_can_be_published() {
    for (binding, needle) in [
        ("[cifailed]", "rimz reads one event name or one family"),
        (
            "[ci.failed.extra]",
            "rimz reads one event name or one family",
        ),
        ("[{signal: agent.idle}]", "no handle or session match"),
        (
            "[{signal: ci.failed, matches: {a: b}}]",
            "malformed frontmatter",
        ),
        ("[{signal: ci.failed, match: [x]}]", "malformed frontmatter"),
        (
            "[{signal: ci.failed, match: {branch: ' '}}]",
            "non-empty string values",
        ),
        ("[{signal: ci.failed, prompt: ' '}]", "empty `prompt:`"),
        ("[]", "non-empty list"),
        ("null", "non-empty list"),
        ("", "non-empty list"),
        ("{}", "malformed frontmatter"),
        ("ci.failed", "malformed frontmatter"),
    ] {
        let root = team_fixture();
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    signals: {binding}"),
            "Pipeline.",
        );
        error(root.path(), needle);
        assert!(
            load(
                root.path(),
                SkillCheck::Skip,
                &CommandsConfig::default(),
                &root.path().join("config.toml"),
                &crate::config::tiers::TierConfig::default(),
                Some(crate::config::AutoCompactDefault::BuiltIn),
            )
            .errors
            .iter()
            .any(|error| error.path == root.path().join("teams/probe.md"))
        );
        assert!(
            load(
                root.path(),
                SkillCheck::Skip,
                &CommandsConfig::default(),
                &root.path().join("config.toml"),
                &crate::config::tiers::TierConfig::default(),
                Some(crate::config::AutoCompactDefault::BuiltIn),
            )
            .teams
            .0
            .is_empty()
        );
    }
}

#[test]
fn flip_compact_accepts_yaml_off_and_rejects_other_shapes() {
    for value in ["off", "false", "'OFF'", "120000", "120k", "70%"] {
        let root = team_fixture();
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    flip-compact: {value}"),
            "Pipeline.",
        );
        let loaded = clean(root.path());
        if matches!(value, "off" | "false" | "'OFF'") {
            assert_eq!(
                loaded.teams.0["probe"].roles[1].flip_compact,
                Some(crate::config::FlipCompact::Off)
            );
        }
    }
    for value in ["true", "soon", "[]", "{}", "null", "-1"] {
        let root = team_fixture();
        team_definition(
            root.path(),
            TEAM_STAGES,
            &format!("{TEAM_ROLES}\n    flip-compact: {value}"),
            "Pipeline.",
        );
        error(
            root.path(),
            "a token count such as '120k', a percentage such as '70%', or 'off'",
        );
    }
}

#[test]
fn unsupported_preset_fields_fail_at_the_definition() {
    let root = fixture();
    definition(
        root.path(),
        "agents/parent.md",
        "agent: droid\nmodel: custom",
        "",
    );
    definition(root.path(), "agents/child.md", "agent: parent", "");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    let expected = crate::agents::PresetErr::UnsupportedField {
        agent: "droid",
        field: "model",
        reason: None,
    }
    .to_string();
    assert!(loaded.errors.iter().any(
        |error| error.path == root.path().join("agents/parent.md") && error.message == expected
    ));
    assert!(!loaded.agent_profiles.0.contains_key("parent"));
    assert!(!loaded.agent_profiles.0.contains_key("child"));
    error(root.path(), "follows `parent`, which failed to load");

    definition(
        root.path(),
        "agents/ds.md",
        "agent: deepseek\nmodel: deepseek-v4-pro",
        "",
    );
    let ds_loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    let ds_err = ds_loaded
        .errors
        .iter()
        .find(|error| error.path == root.path().join("agents/ds.md"))
        .expect("deepseek model definition error");
    assert!(
        ds_err.message.contains("model.json") && !ds_err.message.contains("in `args`"),
        "{}",
        ds_err.message
    );
}

#[test]
fn unsupported_tool_lists_load_for_launch_notices() {
    let root = fixture();
    definition(root.path(), "agents/opencode.md", "", "OpenCode base.");
    for kind in ["opencode", "kiro"] {
        definition(
            root.path(),
            &format!("agents/{kind}-reader.md"),
            &format!("agent: {kind}\ntools: [Read]"),
            "",
        );
    }
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    for kind in ["opencode", "kiro"] {
        assert_eq!(
            loaded.agent_profiles.0[&format!("{kind}-reader")]
                .tools
                .as_ref()
                .unwrap()
                .bases(),
            ["Read"]
        );
    }
}

#[test]
fn unsupported_tuning_fields_load_for_launch_time_normalization() {
    let root = fixture();
    definition(root.path(), "agents/opencode.md", "", "OpenCode base.");
    definition(
        root.path(),
        "agents/quick.md",
        "agent: kimi\nfast: true",
        "",
    );
    definition(root.path(), "agents/off.md", "agent: kimi\nfast: false", "");
    definition(root.path(), "agents/swift.md", "agent: amp\nfast: true", "");
    definition(
        root.path(),
        "agents/compact.md",
        "agent: pi\nauto-compact: 200k",
        "",
    );
    definition(
        root.path(),
        "agents/steady.md",
        "agent: swift\nfast: false",
        "",
    );
    definition(
        root.path(),
        "agents/cleared.md",
        "agent: swift\nfast: auto",
        "",
    );
    for kind in ["amp", "opencode"] {
        definition(
            root.path(),
            &format!("agents/{kind}-parent.md"),
            &format!("agent: {kind}\neffort: high"),
            "",
        );
        definition(
            root.path(),
            &format!("agents/{kind}-child.md"),
            &format!("agent: {kind}-parent"),
            "",
        );
    }
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    for kind in ["amp", "opencode"] {
        for relation in ["parent", "child"] {
            assert_eq!(
                loaded.agent_profiles.0[&format!("{kind}-{relation}")]
                    .effort
                    .as_deref(),
                Some("high")
            );
        }
    }
    use crate::agents::Toggle;
    assert_eq!(loaded.agent_profiles.0["quick"].fast, Some(Toggle::On));
    assert_eq!(
        loaded.agent_profiles.0["compact"].auto_compact.as_deref(),
        Some("200k")
    );
    assert_eq!(
        loaded.agent_profiles.0.get("off").map(|p| p.fast),
        Some(Some(Toggle::Off)),
        "{:?}",
        loaded.errors
    );
    assert_eq!(
        loaded.agent_profiles.0.get("swift").map(|p| p.fast),
        Some(Some(Toggle::On)),
        "{:?}",
        loaded.errors
    );
    // A child's own `fast: false` wins over its parent's `true`, and its `auto` stops it.
    assert_eq!(loaded.agent_profiles.0["steady"].fast, Some(Toggle::Off));
    assert_eq!(loaded.agent_profiles.0["cleared"].fast, Some(Toggle::Auto));
    let row_fast = |name: &str| {
        loaded
            .rows
            .iter()
            .find(|row| row.name == name)
            .map(|row| row.fast)
    };
    assert_eq!(row_fast("swift"), Some(true));
    assert_eq!(row_fast("steady"), Some(false));
    let row =
        serde_json::to_value(loaded.rows.iter().find(|row| row.name == "steady").unwrap()).unwrap();
    assert!(row.get("fast").is_none(), "{row}");
}

#[test]
fn code_mode_reads_auto_on_and_off_and_follows_the_parent_chain() {
    let root = fixture();
    for (name, frontmatter) in [
        ("coder", "agent: pi\ncode-mode: on"),
        ("calm", "agent: pi\ncode-mode: off"),
        ("heir", "agent: coder"),
        ("steady", "agent: coder\ncode-mode: off"),
        ("cleared", "agent: coder\ncode-mode: auto"),
        ("legacy", "agent: coder\ncode-mode: unset"),
        ("agreeable", "agent: pi\ncode-mode: yes"),
        ("odd", "agent: pi\ncode-mode: sometimes"),
    ] {
        definition(root.path(), &format!("agents/{name}.md"), frontmatter, "");
    }
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    let code_mode = |name: &str| loaded.agent_profiles.0.get(name).map(|p| p.code_mode);
    use crate::agents::Toggle;
    assert_eq!(code_mode("coder"), Some(Some(Toggle::On)));
    assert_eq!(code_mode("calm"), Some(Some(Toggle::Off)));
    assert_eq!(code_mode("heir"), Some(Some(Toggle::On)));
    assert_eq!(code_mode("steady"), Some(Some(Toggle::Off)));
    assert_eq!(code_mode("cleared"), Some(Some(Toggle::Auto)));
    // The legacy spelling still reads, as `auto`.
    assert_eq!(code_mode("legacy"), code_mode("cleared"));
    assert_eq!(code_mode("agreeable"), Some(Some(Toggle::On)));
    assert_eq!(code_mode("odd"), None);
    assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
    assert!(
        loaded.errors[0].path.ends_with("agents/odd.md"),
        "{:?}",
        loaded.errors
    );
}

#[test]
fn duplicate_team_names_remove_all_seats_and_sources() {
    let root = team_fixture();
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    write(
        root.path(),
        "teams/duplicate.md",
        &format!("---\nname: probe\n{TEAM_STAGES}\nroles:\n{TEAM_ROLES}\n---\nPipeline."),
    );
    error(root.path(), "declared twice");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.teams.0.is_empty());
    assert!(loaded.sources.team("probe").is_none());
    let paths = BTreeSet::from([
        root.path().join("teams/duplicate.md"),
        root.path().join("teams/probe.md"),
    ]);
    for name in ["probe", "probe.lead", "probe.judge"] {
        assert_eq!(loaded.failed[name], paths);
    }
    assert!(
        !loaded
            .agent_profiles
            .0
            .keys()
            .any(|name| name.starts_with("probe."))
    );
    assert!(
        !loaded
            .sources
            .agent_profiles
            .keys()
            .any(|name| name.starts_with("probe."))
    );
}

#[test]
fn failed_teams_record_names_and_roles_and_name_each_bad_seat() {
    let root = team_fixture();
    team_definition(
        root.path(),
        "name: renamed\nleader: lead\nstages: [Plan, Implement, Review]",
        &TEAM_ROLES.replace("agent: worker", "agent: missing"),
        "Pipeline.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    let path = root.path().join("teams/probe.md");
    for name in ["renamed", "renamed.lead", "renamed.judge"] {
        assert_eq!(loaded.failed[name], BTreeSet::from([path.clone()]));
    }
    for handle in ["lead", "judge"] {
        assert!(loaded.errors.iter().any(|error| error.path == path && error.cause == DefinitionCause::Invalid && error.message == format!("team 'renamed' role '{handle}' selects unknown agent 'missing'; team roles can select definitions from agents only")));
    }
    write(
        root.path(),
        "teams/probe.md",
        "---\nroles: [\n---\nPipeline.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert_eq!(loaded.failed["probe"], BTreeSet::from([path]));
}

#[test]
fn team_roles_distinguish_failed_agents_from_unknown_agents() {
    let root = team_fixture();
    definition(root.path(), "agents/worker.md", "agent: missing", "Worker.");
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    let errors: Vec<_> = loaded
        .errors
        .iter()
        .filter(|error| error.path.ends_with("teams/probe.md"))
        .collect();
    assert_eq!(errors.len(), 2);
    for error in errors {
        assert_eq!(
            error.cause,
            DefinitionCause::DependsOnFailed {
                name: "worker".to_owned(),
                subagent: false,
            }
        );
        assert!(error.message.contains("selects failed agent 'worker'"));
    }
}

#[test]
fn duplicate_agent_names_record_both_sources_in_one_namespace() {
    let root = fixture();
    for file in ["first", "second"] {
        definition(
            root.path(),
            &format!("agents/{file}.md"),
            "name: duplicate\nagent: pi",
            "",
        );
    }
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(!loaded.agent_profiles.0.contains_key("duplicate"));
    assert_eq!(
        loaded.failed["duplicate"],
        BTreeSet::from([
            root.path().join("agents/first.md"),
            root.path().join("agents/second.md"),
        ])
    );
}

#[test]
fn team_skills_check_rimz_reflect_and_the_overridden_runtime() {
    let root = team_fixture();
    for name in ["work", "rimz-reflect"] {
        write(
            root.path(),
            &format!("skills/{name}/SKILL.md"),
            "---\nname: probe\n---\nSkill.",
        );
    }
    write(
        root.path(),
        "skills/work/agents/openai.yaml",
        "policy:\n  allow_implicit_invocation: false\n",
    );
    definition(
        root.path(),
        "agents/plain.md",
        "model: opus\ntools: [Bash]",
        "Plain.",
    );
    team_definition(
        root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        &format!("{REFLECT_ROLES}\n    model: astra"),
        "Pipeline.",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.agent_profiles.0.contains_key("worker"));
    assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
    let error = &loaded.errors[0];
    assert!(error.path.ends_with("teams/probe.md"), "{error}");
    for fragment in ["codex", "user-only", "tier: senior", "drop it from"] {
        assert!(error.message.contains(fragment), "{error}");
    }
    assert!(!loaded.agent_profiles.0.contains_key("probe.judge"));
    assert!(loaded.teams.0.is_empty());
    std::fs::remove_file(root.path().join("skills/work/agents/openai.yaml")).unwrap();
    std::fs::remove_file(root.path().join("skills/rimz-reflect/SKILL.md")).unwrap();
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 2);
    assert!(
        loaded
            .errors
            .iter()
            .all(|error| error.message.contains("rimz-reflect"))
    );
    assert!(loaded.teams.0.is_empty());
}

const REFLECT_ROLES: &str = "  - agent: worker\n    role: lead\n    owns: [Plan, Implement]\n  - agent: plain\n    role: aide\n  - agent: worker\n    role: judge\n    owns: [Review, Reflect]";
const REFLECT_STAGES: &str = "leader: lead\nstages: [Plan, Implement, Review, Reflect]";

fn seat_skills(loaded: &LoadedDefinitions, seat: &str) -> Option<Vec<String>> {
    loaded.agent_profiles.0[seat].skills.as_ref().map(|skills| {
        skills
            .iter()
            .map(|skill| skill.as_str().to_owned())
            .collect()
    })
}

fn piece(origin: PathBuf, text: &str) -> PromptSource {
    PromptSource::Text {
        origin,
        text: text.trim().to_owned(),
    }
}

#[test]
fn team_consensus_pieces_follow_the_consensus_in_list_order() {
    let root = team_fixture();
    definition(
        root.path(),
        "agents/plain.md",
        "model: opus\ntools: [Bash]",
        "Plain.",
    );
    write(root.path(), "traits/house.md", " House rules.\n");
    team_definition(
        root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect, house, reflect]"),
        &format!("{REFLECT_ROLES}\n    skills: []"),
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let team = &loaded.teams.0["probe"];
    let body = piece(root.path().join("teams/probe.md"), "Pipeline.");
    let house = piece(root.path().join("traits/house.md"), "House rules.");
    assert_eq!(team.consensus, ["reflect", "house", "reflect"]);
    assert_eq!(
        team.append_system_prompt_files,
        [
            piece(
                crate::harness::team_prompt::reflect_copy_path(root.path()),
                crate::harness::team_prompt::SHIPPED_REFLECT
            ),
            house.clone(),
            body.clone(),
        ]
    );
    assert_eq!(
        seat_skills(&loaded, "probe.lead").unwrap(),
        ["work", "rimz-message", "rimz-reflect"]
    );
    assert_eq!(
        seat_skills(&loaded, "probe.judge"),
        Some(vec!["rimz-message".to_owned()])
    );
    assert_eq!(seat_skills(&loaded, "probe.aide"), None);

    write(root.path(), "traits/reflect.md", "Home reflection.");
    team_definition(
        root.path(),
        &format!("{TEAM_STAGES}\nconsensus: [reflect, house]"),
        TEAM_ROLES,
        "Pipeline.",
    );
    let loaded = clean(root.path());
    assert_eq!(
        loaded.teams.0["probe"].append_system_prompt_files,
        [
            piece(root.path().join("traits/reflect.md"), "Home reflection."),
            house,
            body,
        ]
    );
    assert_eq!(
        seat_skills(&loaded, "probe.lead").unwrap(),
        ["work", "rimz-message"]
    );
}

#[test]
fn a_pack_reflect_trait_replaces_the_shipped_piece_below_a_home_one() {
    let home = team_fixture();
    let pack = linked_pack(home.path(), "crew");
    write(pack.path(), "traits/reflect.md", "Pack reflection.");
    team_definition(
        home.path(),
        &format!("{TEAM_STAGES}\nconsensus: [reflect]"),
        TEAM_ROLES,
        "Pipeline.",
    );
    let first =
        |loaded: &LoadedDefinitions| loaded.teams.0["probe"].append_system_prompt_files[0].clone();
    let loaded = clean(home.path());
    let pack_trait = pack.path().join("traits/reflect.md");
    assert_eq!(
        first(&loaded).origin().canonicalize().unwrap(),
        pack_trait.canonicalize().unwrap()
    );
    assert!(
        matches!(first(&loaded), PromptSource::Text { text, .. } if text == "Pack reflection.")
    );
    assert_eq!(
        seat_skills(&loaded, "probe.lead").unwrap(),
        ["work", "rimz-message"]
    );
    write(home.path(), "traits/reflect.md", "Home reflection.");
    let loaded = clean(home.path());
    assert_eq!(
        first(&loaded),
        piece(home.path().join("traits/reflect.md"), "Home reflection.")
    );
}

#[test]
fn team_consensus_pieces_refuse_the_team_with_the_trait_wording() {
    let root = team_fixture();
    write(root.path(), "traits/loud.md", "Ask @ghost first.");
    std::fs::write(root.path().join("traits/broken.md"), [0xff]).unwrap();
    let refusal = |consensus: &str, stages: &str| {
        team_definition(
            root.path(),
            &format!("{stages}\nconsensus: {consensus}"),
            TEAM_ROLES,
            "Pipeline.",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        assert!(!loaded.teams.0.contains_key("probe"));
        assert_eq!(loaded.errors.len(), 1, "{:#?}", loaded.errors);
        assert_eq!(loaded.errors[0].path, root.path().join("teams/probe.md"));
        loaded.errors[0].message.clone()
    };
    assert_eq!(
        refusal("[reflect]", TEAM_STAGES),
        "team 'probe' lists the shipped `reflect` consensus piece but declares no `Reflect` \
         stage; add a `Reflect` stage, or drop `reflect` from `consensus`"
    );
    assert_eq!(
        refusal("[nope]", TEAM_STAGES),
        format!(
            "team 'probe' consensus: cannot read trait '{}': no such trait",
            root.path().join("traits/nope.md").display()
        )
    );
    assert_eq!(
        refusal("['../house']", TEAM_STAGES),
        "team 'probe' consensus: invalid trait name '../house'"
    );
    assert_eq!(
        refusal("[broken]", TEAM_STAGES),
        format!(
            "team 'probe' consensus: cannot read trait '{}': stream did not contain valid UTF-8",
            root.path().join("traits/broken.md").display()
        )
    );
    assert_eq!(
        refusal("[loud]", TEAM_STAGES),
        "team 'probe' references undeclared handle '@ghost'"
    );
}

#[test]
fn a_conflicting_consensus_piece_claim_refuses_the_team() {
    let home = team_fixture();
    let packs = ["one", "two"].map(|name| {
        let pack = linked_pack(home.path(), name);
        write(pack.path(), "traits/reflect.md", name);
        pack
    });
    team_definition(
        home.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        "  - agent: worker\n    role: lead\n    owns: [Plan, Implement, Reflect]\n  - agent: worker\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = load(
        home.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(!loaded.teams.0.contains_key("probe"));
    let conflict = loaded
        .errors
        .iter()
        .find(|error| error.cause == DefinitionCause::PackProblem)
        .unwrap();
    let team = loaded
        .errors
        .iter()
        .find(|error| error.path == home.path().join("teams/probe.md"))
        .unwrap();
    assert_eq!(
        team.message,
        format!("team 'probe' consensus: {}", conflict.message)
    );
    drop(packs);
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for kind in ["claude", "codex", "pi"] {
        write(
            root.path(),
            &format!("agents/{kind}.md"),
            "---\ndescription: Foundation.\n---\nBase.",
        );
    }
    root
}

/// Checks skills with `HOME` at `root`, so provider roots stay inside the fixture.
fn load_checked(root: &Path) -> LoadedDefinitions {
    let env = BTreeMap::from([("HOME".to_owned(), root.display().to_string())]);
    load(
        root,
        SkillCheck::Check {
            env: &env,
            machine_isolation: crate::config::Isolation::Scoped,
            cwd: Some(root),
        },
        &CommandsConfig::default(),
        &root.join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    )
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn definition(root: &Path, name: &str, fields: &str, body: &str) {
    write(
        root,
        name,
        &format!("---\ndescription: Probe.\n{fields}\n---\n{body}"),
    );
}

fn clean(root: &Path) -> LoadedDefinitions {
    let loaded = load(
        root,
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    loaded
}

fn error(root: &Path, needle: &str) {
    let loaded = load(
        root,
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(
        loaded
            .errors
            .iter()
            .any(|error| error.message.contains(needle)),
        "expected {needle:?}: {:#?}",
        loaded.errors
    );
}

fn texts(profile: &Profile) -> Vec<&str> {
    profile
        .append_system_prompt_files
        .iter()
        .map(|source| match source {
            PromptSource::Text { text, .. } => text.as_str(),
            PromptSource::File(_) => panic!("definitions carry text"),
        })
        .collect()
}

fn tool_args(loaded: &LoadedDefinitions, name: &str) -> Vec<String> {
    use crate::agents::PresetField;

    let layout = crate::harness::spec::parse_layout_spec(
        name,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    let launch = crate::agents::find_definition(&cell.kind)
        .unwrap()
        .spec()
        .launch;
    let mut args = cell.args.clone();
    for field in [
        PresetField::Model,
        PresetField::Effort,
        PresetField::AutoCompact,
    ] {
        if let Some(matcher) = launch.preset_arg_matcher(field) {
            matcher.remove_occurrences(&mut args);
        }
    }
    launch.strip_permission_args(&mut args);
    args
}

#[test]
fn missing_trees_and_documentation_are_not_definitions() {
    let root = tempfile::tempdir().unwrap();
    assert!(clean(root.path()).rows.is_empty());
    for namespace in ["agents", "subagents", "teams", "traits"] {
        for name in ["AGENTS.md", "CLAUDE.md", "README.md", "nested/probe.md"] {
            write(
                root.path(),
                &format!("{namespace}/{name}"),
                "not frontmatter",
            );
        }
    }
    assert!(clean(root.path()).rows.is_empty());
    let mut expected: Vec<_> = [
        "agents",
        "subagents",
        "teams",
        "traits",
        "traits/AGENTS.md",
        "traits/CLAUDE.md",
        "traits/README.md",
        "workflows",
    ]
    .into_iter()
    .map(|path| root.path().join(path))
    .collect();
    expected.sort();
    assert_eq!(source_paths(root.path()), expected);
}

#[test]
fn the_published_consensus_copy_is_not_a_team_definition() {
    let root = team_fixture();
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Team.");
    let copies = crate::harness::team_prompt::publish_consensus_copy(root.path()).unwrap();
    assert_eq!(copies.len(), 2);
    team_definition(
        root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        REFLECT_ROLES,
        "Team.",
    );
    definition(
        root.path(),
        "agents/plain.md",
        "model: opus\ntools: [Bash]",
        "Plain.",
    );
    let loaded = clean(root.path());
    assert_eq!(
        loaded.teams.0.keys().collect::<Vec<_>>(),
        ["probe"],
        "{:#?}",
        loaded.rows
    );
    assert_eq!(
        loaded.teams.0["probe"].append_system_prompt_files[0],
        piece(
            crate::harness::team_prompt::reflect_copy_path(root.path()),
            crate::harness::team_prompt::SHIPPED_REFLECT
        )
    );
    assert_eq!(
        seat_skills(&loaded, "probe.lead").unwrap(),
        ["work", "rimz-message", "rimz-reflect"]
    );
    for copy in copies {
        assert!(!source_paths(root.path()).contains(&copy));
    }
}

#[test]
fn bases_are_emitted_in_both_namespaces_with_sources() {
    let root = fixture();
    let loaded = clean(root.path());
    assert_eq!(loaded.rows.len(), 6);
    for kind in ["claude", "codex", "pi"] {
        let profile = &loaded.agent_profiles.0[kind];
        assert_eq!(profile, &loaded.subagent_profiles.0[kind]);
        assert_eq!(profile.agent, kind);
        assert_eq!(
            profile.system_prompt_file,
            Some(PromptSource::Text {
                origin: root.path().join(format!("agents/{kind}.md")),
                text: "Base.".to_owned()
            })
        );
        assert_eq!(
            loaded.sources.agent_profiles[kind].path,
            root.path().join(format!("agents/{kind}.md"))
        );
        assert!(tool_args(&loaded, kind).is_empty());
    }
    assert_eq!(source_paths(root.path()).len(), 8);
}

#[test]
fn runtime_resolution_aliases_and_defaults() {
    let root = fixture();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (name, fields, kind, model, effort) in [
        (
            "alias",
            "model: astra\ntools: [Bash]",
            "codex",
            "astra",
            "xhigh",
        ),
        (
            "fable",
            "model: fable\ntools: [Bash]",
            "claude",
            "fable",
            "high",
        ),
        (
            "custom",
            "agent: claude\nmodel: custom\ntools: [Bash]",
            "claude",
            "custom",
            "xhigh",
        ),
        (
            "prefix",
            "model: gpt-custom\ntools: [Bash]",
            "codex",
            "gpt-custom",
            "xhigh",
        ),
        (
            "pi-seat",
            "agent: pi\nmodel: custom",
            "pi",
            "custom",
            "xhigh",
        ),
        (
            "written",
            "agent: claude\neffort: low\nmode: plan\ntools: [Bash]",
            "claude",
            "",
            "low",
        ),
    ] {
        definition(root.path(), &format!("agents/{name}.md"), fields, "");
        let loaded = clean(root.path());
        let profile = &loaded.agent_profiles.0[name];
        assert_eq!(profile.agent, kind);
        assert_eq!(
            profile.model.as_deref(),
            (!model.is_empty()).then_some(model)
        );
        let resolved = crate::harness::spec::resolve_profile(name, &loaded.agent_profiles).unwrap();
        actual.push((
            profile.kind_defaults,
            profile.mode,
            profile.effort.clone(),
            crate::harness::spec::listed_tuning(name, &loaded.agent_profiles).0,
            resolved.launch.mode,
            resolved.launch.effort,
        ));
        let written = name == "written";
        let mode = written.then_some(crate::agents::PermissionMode::Plan);
        expected.push((
            true,
            mode,
            written.then(|| effort.to_owned()),
            Some(effort.to_owned()),
            mode,
            Some(effort.to_owned()),
        ));
        assert_eq!(
            profile.auto_compact_default,
            Some(crate::config::AutoCompactDefault::BuiltIn)
        );
        assert_eq!(
            resolved
                .auto_compact_default
                .and_then(|default| default.resolve_for_kind(kind)),
            Some(272_000)
        );
        assert!(profile.append_system_prompt_files.is_empty());
    }
    assert_eq!(actual, expected);
}

#[test]
fn definition_tools_stay_typed_until_the_final_engine_is_known() {
    let root = fixture();
    definition(
        root.path(),
        "agents/worker.md",
        "model: sonnet\ntools: [Bash, Read]",
        "",
    );
    let loaded = clean(root.path());
    let profile = &loaded.agent_profiles.0["worker"];
    assert!(profile.args.is_none(), "generated tools are not raw args");
    assert_eq!(profile.tools.as_ref().unwrap().bases(), ["Bash", "Read"]);
    assert_eq!(tool_args(&loaded, "worker"), ["--tools", "Bash,Read"]);
    for render in renders(profile).values() {
        assert_eq!(render.tools, profile.tools);
    }
}

#[test]
fn multi_provider_models_do_not_change_the_definition_engine() {
    for kind in ["pi", "opencode"] {
        let root = fixture();
        write(
            root.path(),
            &format!("agents/{kind}.md"),
            "---\ndescription: Foundation.\n---\nBase.",
        );
        definition(
            root.path(),
            "agents/pi-sonnet.md",
            &format!("agent: {kind}\nmodel: sonnet"),
            "",
        );
        definition(
            root.path(),
            "agents/pi-child.md",
            "agent: pi-sonnet\nmodel: haiku",
            "",
        );
        let loaded = clean(root.path());
        for (name, model) in [("pi-sonnet", "sonnet"), ("pi-child", "haiku")] {
            let profile = &loaded.agent_profiles.0[name];
            assert_eq!(profile.agent, kind);
            assert_eq!(profile.model.as_deref(), Some(model));
        }
        definition(root.path(), "agents/gpt.md", "model: gpt-5\ntools: []", "");
        assert_eq!(clean(root.path()).agent_profiles.0["gpt"].agent, "codex");
    }
}

#[test]
fn teams_keep_inherited_and_explicit_multi_provider_models_on_their_engine() {
    let root = fixture();
    std::fs::remove_file(root.path().join("agents/claude.md")).unwrap();
    definition(
        root.path(),
        "agents/pi-sonnet.md",
        "agent: pi\nmodel: sonnet",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: pi-sonnet\n    role: lead\n    owns: [Plan]\n  - agent: pi-sonnet\n    role: code\n    model: sonnet\n    tools: []\n    owns: [Implement]\n  - agent: pi-sonnet\n    role: review\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let roles = &loaded.teams.0["probe"].roles;
    assert_eq!(loaded.agent_profiles.0[&roles[0].profile].agent, "pi");
    assert_eq!(loaded.agent_profiles.0[&roles[1].profile].agent, "pi");
    assert_eq!(
        loaded.agent_profiles.0[&roles[1].profile].model.as_deref(),
        Some("sonnet")
    );
    assert_eq!(loaded.agent_profiles.0[&roles[2].profile].agent, "pi");
}

#[test]
fn chains_inherit_launch_fields_but_render_each_own_craft() {
    let root = fixture();
    definition(root.path(), "subagents/general.md", "agent: pi", "");
    write(root.path(), "traits/asking.md", "Ask well.");
    write(root.path(), "traits/writing.md", "Write well.");
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Bash, Skill]\nskills: [one]\nsubagents: [general]\nbudget: 2.5\nmodel-reminder: false\ntraits: [asking]",
        "Parent\n\n${traits}",
    );
    definition(
        root.path(),
        "agents/child.md",
        "agent: parent\neffort: low\nauto-compact: 200000\ntraits: [writing]\nskills: null\nsubagents: null",
        "Child\n\n${traits}\n\n${shell}",
    );
    let loaded = clean(root.path());
    let child = &loaded.agent_profiles.0["child"];
    assert_eq!(child.agent, "codex");
    assert_eq!(child.model.as_deref(), Some("astra"));
    assert_eq!(child.effort.as_deref(), Some("low"));
    assert_eq!(child.budget.as_deref(), Some("2.5"));
    assert_eq!(child.auto_compact.as_deref(), Some("200000"));
    assert_eq!(child.model_reminder, Some(false));
    assert_eq!(child.skills, Some(vec![]));
    assert_eq!(child.subagents, Some(vec![]));
    assert_eq!(
        texts(child),
        ["Parent\n\nAsk well.", "Child\n\nWrite well.\n\n${shell}"]
    );
    assert_eq!(tool_args(&loaded, "child"), tool_args(&loaded, "parent"));
}

#[test]
fn failed_parents_exclude_dependents_and_keep_independent_profiles() {
    let root = fixture();
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Bash]\ntraits: [missing]",
        "${traits}",
    );
    definition(root.path(), "agents/child.md", "agent: parent", "Child.");
    definition(root.path(), "agents/independent.md", "agent: pi", "");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert_eq!(loaded.errors.len(), 2);
    assert!(loaded.errors.iter().any(|error| error.message
        == "follows `parent`, which failed to load"
        && error.cause
            == DefinitionCause::DependsOnFailed {
                name: "parent".to_owned(),
                subagent: false,
            }));
    assert!(!loaded.agent_profiles.0.contains_key("child"));
    assert!(!loaded.agent_profiles.0.contains_key("parent"));
    assert!(loaded.agent_profiles.0.contains_key("independent"));
    for name in ["child", "parent"] {
        assert_eq!(
            loaded.failed[name],
            BTreeSet::from([root.path().join(format!("agents/{name}.md"))])
        );
    }
    assert!(!loaded.failed.contains_key("independent"));
}

#[test]
fn invalid_chain_targets_and_cycles_are_diagnosed() {
    let root = fixture();
    definition(root.path(), "subagents/foreign.md", "agent: pi", "");
    for (fields, expected) in [
        ("model: custom", "model 'custom' names no runtime"),
        ("", "it sets no model"),
        ("agent: missing", "follows unknown profile 'missing'"),
        ("agent: foreign", "rimz resolves `agent:` within agents"),
        (
            "agent: probe",
            "follows itself through `agent:` (probe -> probe)",
        ),
        (
            "agent: claude\nmodel: astra\ntools: []",
            "runs on 'claude' but model 'astra' runs on 'codex'",
        ),
        (
            "model: astra",
            "lists neither `capabilities` nor `tools`, which codex needs; write one",
        ),
    ] {
        definition(root.path(), "agents/probe.md", fields, "");
        error(root.path(), expected);
    }
    definition(root.path(), "agents/probe.md", "agent: other", "");
    definition(root.path(), "agents/other.md", "agent: probe", "");
    error(root.path(), "other -> probe -> other");
}

#[test]
fn frontmatter_rejects_bad_shapes_unknown_and_retired_keys() {
    let root = fixture();
    for (text, expected) in [
        ("body", "missing YAML frontmatter"),
        ("---\nmodel: astra", "never closes"),
        ("---\n[one, two]\n---", "not a mapping"),
        ("---\n[\n---", "malformed"),
        (
            "---\ndescription: Probe\nmodle: astra\n---",
            "unknown field",
        ),
        ("---\nsoul: old\n---", "still selects `soul:`"),
        ("---\nmeka: old\n---", "still sets `meka:`"),
        ("---\nsignals: []\n---", "reads on a team role"),
        ("---\nflip-compact: off\n---", "a solo seat flips no stage"),
        ("---\nmodel: astra\n---", "no non-empty `description:`"),
        (
            "---\ndescription: |\n  first\n  second\n---",
            "multi-line `description:`",
        ),
        (
            "---\ndescription: Probe\nmodel-reminder: wrong\n---",
            "malformed frontmatter",
        ),
        (
            "---\ndescription: Probe\nmode: wrong\n---",
            "malformed frontmatter",
        ),
        (
            "---\ndescription: Probe\ntools: Bash\n---",
            "malformed frontmatter",
        ),
    ] {
        write(root.path(), "agents/probe.md", text);
        error(root.path(), expected);
    }
}

#[test]
fn names_and_kind_bases_are_validated() {
    let root = fixture();
    for name in ["claude", "a.b", "a/b", ""] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("name: '{name}'\nagent: pi"),
            "",
        );
        assert!(
            !load(
                root.path(),
                SkillCheck::Skip,
                &CommandsConfig::default(),
                &root.path().join("config.toml"),
                &crate::config::tiers::TierConfig::default(),
                Some(crate::config::AutoCompactDefault::BuiltIn),
            )
            .errors
            .is_empty()
        );
    }
    definition(
        root.path(),
        "agents/probe.md",
        "name: duplicate\nagent: pi",
        "",
    );
    definition(
        root.path(),
        "subagents/probe.md",
        "name: duplicate\nagent: pi",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(
        loaded
            .errors
            .iter()
            .any(|error| error.message.contains("declared by both"))
    );
    assert!(!loaded.agent_profiles.0.contains_key("duplicate"));
    assert!(!loaded.subagent_profiles.0.contains_key("duplicate"));
    assert_eq!(
        loaded.failed["duplicate"],
        BTreeSet::from([
            root.path().join("agents/probe.md"),
            root.path().join("subagents/probe.md"),
        ])
    );
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\ntier: senior\n---\nBase.",
    );
    error(root.path(), "a kind base runs on its own kind");
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\n---",
    );
    error(root.path(), "no prompt body");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert_eq!(
        loaded.failed["claude"],
        BTreeSet::from([root.path().join("agents/claude.md")])
    );
}

#[test]
fn non_prompt_kind_bases_are_refused_before_their_contents() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["amp", "kiro"] {
        for contents in [
            "---\ndescription: Foundation.\n---\nBase.",
            "---\ndescription: Foundation.\n---\n",
            "---\ndescription: [\n---\nBase.",
            "not frontmatter",
        ] {
            let root = tempfile::tempdir().unwrap();
            let base = root.path().join(format!("agents/{kind}.md"));
            write(root.path(), &format!("agents/{kind}.md"), contents);
            let loaded = load_checked(root.path());
            actual.push((
                loaded.errors,
                loaded.failed.get(kind).cloned(),
                loaded.agent_profiles.0.contains_key(kind),
                loaded.subagent_profiles.0.contains_key(kind),
            ));
            expected.push((
                vec![DefinitionErr::new(
                    &base,
                    format!(
                        "{kind} takes no system prompt, so this kind base can never reach a launch; delete {}",
                        base.display()
                    ),
                )],
                Some(BTreeSet::from([base])),
                false,
                false,
            ));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn failed_kind_bases_refuse_dependents_in_both_namespaces() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["amp", "kiro", "claude"] {
        for contents in [
            "---\ndescription: Base\n---\n",
            "---\ndescription: [\n---\nBase.",
            "---\ndescription: Base\ntools: ['1bad']\n---\nBase.",
            "---\ndescription: Base\nsubagents: [missing]\n---\nBase.",
            "---\ndescription: Base\nbudget: oops\n---\nBase.",
        ] {
            for namespace in ["agents", "subagents"] {
                for body in ["", "Craft."] {
                    let root = tempfile::tempdir().unwrap();
                    let base = root.path().join(format!("agents/{kind}.md"));
                    let path = root.path().join(format!("{namespace}/worker.md"));
                    write(root.path(), &format!("agents/{kind}.md"), contents);
                    definition(
                        root.path(),
                        &format!("{namespace}/worker.md"),
                        &format!(
                            "agent: {kind}{}",
                            if kind == "claude" { "\ntools: []" } else { "" }
                        ),
                        body,
                    );
                    let loaded = load_checked(root.path());
                    actual.push(loaded.errors.into_iter().find(|error| error.path == path));
                    let reason = if kind == "claude" {
                        format!(
                            "runs on {kind}, whose kind base {} failed to load; fix that file",
                            base.display()
                        )
                    } else {
                        format!(
                            "runs on {kind}, which takes no system prompt; its kind base {} failed to load — delete that file",
                            base.display()
                        )
                    };
                    expected.push(Some(DefinitionErr::new(&path, reason).with_cause(
                        DefinitionCause::DependsOnFailed {
                            name: kind.to_owned(),
                            subagent: false,
                        },
                    )));
                }
            }
        }
    }
    assert_eq!(actual, expected);

    // A bad budget fails the definition that carries it, at load.
    let root = fixture();
    let path = root.path().join("agents/spender.md");
    definition(
        root.path(),
        "agents/spender.md",
        "agent: claude\ntools: [Read]\nbudget: oops",
        "",
    );
    assert_eq!(
        load_checked(root.path())
            .errors
            .into_iter()
            .find(|error| error.path == path)
            .map(|error| error.message),
        Some(
            "invalid budget `oops`; use a non-negative dollar amount such as `5`, `$4.50`, \
             or `20/day`"
                .to_owned()
        )
    );
}

#[test]
fn failed_non_base_kind_names_do_not_poison_bodyless_definitions() {
    let mut actual = Vec::new();
    for failed in ["agents/pretender.md", "subagents/amp.md"] {
        let root = tempfile::tempdir().unwrap();
        definition(root.path(), failed, "name: amp", "");
        definition(root.path(), "agents/worker.md", "agent: amp", "");
        let loaded = load_checked(root.path());
        actual.push((
            loaded.failed.contains_key("amp"),
            loaded.agent_profiles.0.contains_key("worker"),
        ));
    }
    assert_eq!(actual, [(true, true), (true, true)]);
}

#[test]
fn tier_families_name_a_failed_base_rather_than_asking_to_create_it() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\n---\n",
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Base\n---\nBase.",
    );
    write(
        root.path(),
        "agents/worker.md",
        "---\ndescription: Worker\nagent: codex\ntier: senior\ntools: [Bash]\n---\nWork.",
    );
    let loaded = load_checked(root.path());
    let exclusions = loaded.agent_profiles.0["worker"]
        .definition
        .as_ref()
        .unwrap()
        .tier_exclusions();
    let claude = exclusions
        .iter()
        .find(|exclusion| exclusion.kind == "claude");
    assert_eq!(
        claude.unwrap().reason,
        format!(
            "runs on claude, whose kind base {} failed to load; fix that file",
            root.path().join("agents/claude.md").display()
        )
    );
}

#[test]
fn antigravity_definitions_take_a_base_a_craft_body_tools_and_team_seats() {
    let root = tempfile::tempdir().unwrap();
    definition(
        root.path(),
        "agents/worker.md",
        "agent: antigravity\ntools: [Bash]",
        "Craft.",
    );
    assert!(clean(root.path()).agent_profiles.0.contains_key("worker"));
    definition(
        root.path(),
        "agents/antigravity.md",
        "",
        "Antigravity base.",
    );
    let loaded = clean(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert!(loaded.agent_profiles.0.contains_key("worker"));
    definition(root.path(), "agents/worker.md", "agent: antigravity", "");
    error(
        root.path(),
        "lists neither `capabilities` nor `tools`, which antigravity needs; write one",
    );
    definition(
        root.path(),
        "agents/antigravity.md",
        "tools: [Read]",
        "Antigravity base.",
    );
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = clean(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert!(loaded.agent_profiles.0.contains_key("worker"));
    assert!(loaded.teams.0.contains_key("probe"));
}

#[test]
fn alias_named_kind_bases_are_claimed_and_read_under_the_canonical_kind() {
    let home = tempfile::tempdir().unwrap();
    let agy = home.path().join("agents/agy.md");
    definition(
        home.path(),
        "agents/agy.md",
        "agent: agy\ntools: [Read]",
        "Agy base.",
    );
    definition(home.path(), "agents/one.md", "agent: agy", "");
    definition(home.path(), "agents/two.md", "agent: antigravity", "");
    let loaded = clean(home.path());
    for profiles in [&loaded.agent_profiles, &loaded.subagent_profiles] {
        assert!(profiles.0["antigravity"].kind_base);
        assert_eq!(profiles.0["antigravity"].agent, "antigravity");
        assert!(!profiles.0.contains_key("agy"));
    }
    for name in ["one", "two"] {
        assert_eq!(loaded.agent_profiles.0[name].agent, "antigravity");
    }
    for launched in ["agy", "antigravity", "one"] {
        let resolved =
            crate::harness::spec::resolve_profile(launched, &loaded.agent_profiles).unwrap();
        assert!(
            resolved.layers.iter().any(|layer| layer == "antigravity"),
            "{launched}: {:?}",
            resolved.layers
        );
    }

    definition(home.path(), "agents/antigravity.md", "", "Second base.");
    error(
        home.path(),
        &format!(
            "kind base for antigravity is declared by both {} and {}",
            agy.display(),
            home.path().join("agents/antigravity.md").display()
        ),
    );
    error(home.path(), "runs on antigravity, whose kind base");
    std::fs::remove_file(home.path().join("agents/antigravity.md")).unwrap();

    let crew = linked_pack(home.path(), "crew");
    definition(crew.path(), "agents/antigravity.md", "", "Pack base.");
    let loaded = clean(home.path());
    let shipped = loaded
        .pack_items
        .iter()
        .find(|item| item.path.ends_with("agents/antigravity.md"))
        .unwrap();
    assert_eq!(
        (shipped.name.as_str(), &shipped.fate),
        ("antigravity", &ItemFate::Overridden { path: agy.clone() })
    );

    std::fs::remove_file(&agy).unwrap();
    let other = linked_pack(home.path(), "other");
    definition(other.path(), "agents/agy.md", "", "Other base.");
    error(home.path(), "pack conflict for `antigravity`");
    error(home.path(), "agents/antigravity.md), other (");
    error(home.path(), "agents/agy.md); exclude conflicting copies");
    std::fs::remove_file(other.path().join("agents/agy.md")).unwrap();
    std::fs::remove_file(crew.path().join("agents/antigravity.md")).unwrap();

    definition(home.path(), "agents/agy.md", "tools: [Read]", "");
    error(
        home.path(),
        "kind base has no prompt body — write the system prompt every antigravity definition",
    );
    error(
        home.path(),
        &format!(
            "runs on antigravity, whose kind base {} failed to load; fix that file",
            agy.display()
        ),
    );
}

#[test]
fn gemini_models_route_to_antigravity_and_claude_ids_follow_an_explicit_agent() {
    let root = fixture();
    definition(root.path(), "agents/agy.md", "tools: [Read]", "Agy base.");
    for (name, fields) in [
        ("short", "model: hydrogen"),
        ("id", "model: gemini-3.8-flash"),
        ("suffixed", "model: gemini-4-hydrogen-high"),
        ("other", "model: gemini-x"),
        ("claude-on-agy", "agent: agy\nmodel: claude-opus-4-6"),
        (
            "claude-on-antigravity",
            "agent: antigravity\nmodel: claude-opus-4-6",
        ),
        ("routed", "model: claude-opus-4-6\ntools: [Bash]"),
    ] {
        definition(root.path(), &format!("agents/{name}.md"), fields, "");
    }
    let loaded = clean(root.path());
    let kinds: Vec<_> = [
        "short",
        "id",
        "suffixed",
        "other",
        "claude-on-agy",
        "claude-on-antigravity",
        "routed",
    ]
    .map(|name| loaded.agent_profiles.0[name].agent.as_str())
    .to_vec();
    assert_eq!(
        kinds,
        [
            "antigravity",
            "antigravity",
            "antigravity",
            "antigravity",
            "antigravity",
            "antigravity",
            "claude"
        ]
    );
    // Only a model the chain writes under its own `agent:` stays: a child's or a role's
    // `claude-` model over an Antigravity parent routes by its id.
    definition(root.path(), "agents/gp.md", "agent: agy", "");
    definition(
        root.path(),
        "agents/child.md",
        "agent: gp\nmodel: claude-opus-4-6\ntools: [Bash]",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: short\n    role: lead\n    model: claude-opus-4-6\n    tools: [Bash]\n    owns: [Plan, Implement]\n  - agent: claude-on-agy\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let roles = &loaded.teams.0["probe"].roles;
    let kinds = [
        roles[0].profile.as_str(),
        roles[1].profile.as_str(),
        "child",
        "gp",
    ]
    .map(|name| loaded.agent_profiles.0[name].agent.as_str());
    assert_eq!(kinds, ["claude", "antigravity", "claude", "antigravity"]);
    definition(
        root.path(),
        "agents/mismatch.md",
        "agent: codex\nmodel: claude-opus-4-6\ntools: [Bash]",
        "",
    );
    error(
        root.path(),
        "runs on 'codex' but model 'claude-opus-4-6' runs on 'claude'",
    );
}

#[test]
fn crafts_on_non_prompt_kinds_refuse_the_body_not_a_missing_base() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for namespace in ["agents", "subagents"] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(format!("{namespace}/worker.md"));
        definition(
            root.path(),
            &format!("{namespace}/worker.md"),
            "agent: amp",
            "Craft.",
        );
        definition(
            root.path(),
            &format!("{namespace}/child.md"),
            "agent: worker",
            "",
        );
        let loaded = load_checked(root.path());
        actual.push(loaded.errors.into_iter().find(|error| error.path == path));
        expected.push(Some(DefinitionErr::new(
            &path,
            "runs on amp, which takes no system prompt, so its craft body cannot be delivered; remove the body or run this definition on a kind that takes a system prompt",
        )));
        assert!(!loaded.agent_profiles.0.contains_key("child"));
        assert!(!loaded.subagent_profiles.0.contains_key("child"));
    }
    assert_eq!(actual, expected);
}

#[test]
fn non_prompt_team_seats_refuse_the_pipeline_but_keep_the_definition() {
    let root = fixture();
    definition(root.path(), "agents/worker.md", "agent: amp", "");
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = load_checked(root.path());
    assert!(loaded.agent_profiles.0.contains_key("worker"));
    assert!(loaded.teams.0.is_empty());
    let expected = ["lead", "judge"].map(|role| {
        let message = format!(
            "team 'probe' role '{role}' runs on amp, which takes no system prompt; every \
             seat carries the team's pipeline in its system prompt — select a definition on a \
             kind that takes a system prompt"
        );
        DefinitionErr::new(&root.path().join("teams/probe.md"), message)
    });
    assert_eq!(loaded.errors, expected);
}

#[test]
fn team_tier_overlay_can_move_a_bodyless_non_prompt_definition_to_a_prompt_kind() {
    let root = fixture();
    definition(root.path(), "agents/worker.md", "agent: amp", "");
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: worker\n    role: lead\n    owns: [Plan, Implement]\n    tier: senior\n    tools: [Bash]\n  - agent: worker\n    role: judge\n    owns: [Review]\n    tier: senior\n    tools: [Bash]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    assert!(loaded.teams.0.contains_key("probe"));
    for role in ["lead", "judge"] {
        assert_eq!(
            loaded.agent_profiles.0[&format!("probe.{role}")].agent,
            "claude"
        );
    }
}

#[test]
fn kind_bases_take_alias_files_and_refuse_a_body_that_renders_empty() {
    let root = tempfile::tempdir().unwrap();
    assert!(clean(root.path()).errors.is_empty());
    // amp takes no system prompt, so a bodyless definition needs no base.
    definition(root.path(), "agents/runner.md", "agent: amp", "");
    assert!(clean(root.path()).agent_profiles.0.contains_key("runner"));
    definition(root.path(), "agents/runner.md", "agent: opencode", "");
    definition(root.path(), "agents/opencode.md", "", "OpenCode base.");
    let loaded = clean(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert!(loaded.agent_profiles.0.contains_key("runner"));
    definition(root.path(), "agents/mm.md", "agent: minimax", "");
    // A base file named by an alias is its kind's base: it satisfies and fills one.
    definition(root.path(), "agents/mcode.md", "budget: 5", "MiniMax base.");
    let loaded = clean(root.path());
    assert!(loaded.agent_profiles.0["minimax"].kind_base);
    assert_eq!(loaded.agent_profiles.0["mm"].budget.as_deref(), Some("5"));
    std::fs::remove_file(root.path().join("agents/mcode.md")).unwrap();
    std::fs::remove_file(root.path().join("agents/mm.md")).unwrap();
    // A base body that renders to nothing is no prompt body either, and fails its dependents.
    definition(root.path(), "agents/opencode.md", "", "${traits}");
    error(
        root.path(),
        "kind base has no prompt body — write the system prompt every opencode definition",
    );
    error(
        root.path(),
        &format!(
            "runs on opencode, whose kind base {} failed to load; fix that file",
            root.path().join("agents/opencode.md").display()
        ),
    );
}

#[test]
fn agents_and_kind_bases_allow_loaded_subagents_and_reject_commands() {
    let root = fixture();
    definition(
        root.path(),
        "subagents/explorer.md",
        "model: opus\ntools: [Read]",
        "",
    );
    definition(
        root.path(),
        "agents/worker.md",
        "model: opus\ntools: [Bash]\nsubagents: [explorer]",
        "Craft.",
    );
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let commands: CommandsConfig = toml::from_str("vim = \"nvim\"").unwrap();
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &commands,
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    assert!(loaded.agent_profiles.0.contains_key("worker"));
    assert!(loaded.teams.0.contains_key("probe"));

    // Listing a `[agents.commands]` entry in an agent or kind base `subagents:` allowlist fails.
    definition(
        root.path(),
        "agents/worker.md",
        "model: opus\ntools: [Bash]\nsubagents: [explorer, vim]",
        "Craft.",
    );
    definition(
        root.path(),
        "agents/codex.md",
        "tools: [Bash]\nsubagents: [vim]",
        "Codex base.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &commands,
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    let expected = format!(
        "allows unknown subagent profile(s) `vim`; add it as {}, or remove it from the \
         `subagents` list that names it",
        root.path().join("subagents/vim.md").display()
    );
    assert!(!loaded.agent_profiles.0.contains_key("worker"));
    assert!(!loaded.agent_profiles.0.contains_key("codex"));
    for rel in ["agents/worker.md", "agents/codex.md"] {
        assert!(
            loaded
                .errors
                .iter()
                .any(|err| err.path.ends_with(rel) && err.message.starts_with(&expected)),
            "missing refusal for {rel} in {:#?}",
            loaded.errors
        );
    }
}

#[test]
fn an_agent_allowing_a_failed_subagent_fails_on_its_own_file() {
    let root = fixture();
    definition(root.path(), "subagents/helper.md", "agent: claude", "");
    definition(
        root.path(),
        "agents/planner.md",
        "agent: claude\ntools: [Bash]\nsubagents: [helper]",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(!loaded.agent_profiles.0.contains_key("planner"));
    assert!(loaded.errors.iter().any(|error| {
        error.path.ends_with("agents/planner.md")
            && error.message == "allows subagent 'helper', which failed to load"
            && error.cause
                == DefinitionCause::DependsOnFailed {
                    name: "helper".to_owned(),
                    subagent: true,
                }
    }));
}

#[test]
fn traits_deduplicate_and_preserve_unrelated_placeholders() {
    let root = fixture();
    let catalog = SkillCatalog::new(SkillCheck::Skip, root.path(), &ResolvedPacks::default());
    write(root.path(), "traits/one.md", " One.\n");
    write(root.path(), "traits/two.md", "Two.");
    let source = root.path().join("agents/probe.md");
    let sources = catalog::Catalog::new(
        root.path(),
        &crate::packs::ResolvedPacks::default(),
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &catalog,
        &mut LoadedDefinitions::default(),
    );
    let render = |body, names: &[&str]| {
        traits::render(
            root.path(),
            &sources.claims["traits"],
            &source,
            body,
            &names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
            &catalog,
        )
    };
    assert_eq!(
        render("Head\n\n${traits}\n\nTail ${HOME}", &["one", "two", "one"]).unwrap(),
        "Head\n\nOne.\n\nTwo.\n\nTail ${HOME}"
    );
    assert_eq!(
        render("Head\n\n${traits}\n\nTail", &[]).unwrap(),
        "Head\n\n\n\nTail"
    );
    assert_eq!(
        render("A\n${traits}\nB\n\n${traits}\n\nC", &["two"]).unwrap(),
        "A\nTwo.\nB\n\nC"
    );
    assert!(
        render("No token", &["one"])
            .unwrap_err()
            .message
            .contains("no `${traits}` token")
    );
    assert!(render("${traits}", &["missing"]).is_err());
    assert!(render("${traits}", &["../outside"]).is_err());
}

#[test]
fn native_compaction_default_is_configurable_and_preserves_inheritance() {
    use crate::config::AutoCompactDefault;

    let root = fixture();
    definition(root.path(), "agents/antigravity.md", "", "Agy base.");
    definition(root.path(), "agents/pi.md", "", "Pi base.");
    for kind in ["claude", "codex", "antigravity", "pi", "amp", "kiro"] {
        let tools = if matches!(kind, "claude" | "codex" | "antigravity") {
            "\ntools: []"
        } else {
            ""
        };
        definition(
            root.path(),
            &format!("agents/{kind}-worker.md"),
            &format!("agent: {kind}{tools}"),
            "",
        );
    }
    definition(
        root.path(),
        "agents/parent.md",
        "agent: claude\ntools: []\nauto-compact: 200k",
        "",
    );
    definition(root.path(), "agents/child.md", "agent: parent", "");
    for default in [
        Some(AutoCompactDefault::BuiltIn),
        Some(AutoCompactDefault::Tokens(300_000)),
        None,
    ] {
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            default,
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        for kind in ["claude", "codex", "antigravity", "pi", "amp", "kiro"] {
            let profile = &loaded.agent_profiles.0[&format!("{kind}-worker")];
            assert_eq!(profile.auto_compact_default, default, "{kind}");
            let resolved = crate::harness::spec::resolve_profile(
                &format!("{kind}-worker"),
                &loaded.agent_profiles,
            )
            .unwrap();
            let want = match (kind, default) {
                ("claude" | "codex" | "antigravity" | "pi", Some(AutoCompactDefault::BuiltIn)) => {
                    Some(272_000)
                }
                (
                    "claude" | "codex" | "antigravity" | "pi",
                    Some(AutoCompactDefault::Tokens(n)),
                ) => Some(n),
                _ => None,
            };
            actual.push((
                kind,
                resolved
                    .auto_compact_default
                    .and_then(|d| d.resolve_for_kind(&resolved.kind)),
            ));
            expected.push((kind, want));
        }
        assert_eq!(actual, expected, "{default:?}");
        assert_eq!(
            loaded.agent_profiles.0["child"].auto_compact.as_deref(),
            Some("200k")
        );
        assert_eq!(loaded.agent_profiles.0["claude"].auto_compact, None);
        assert_eq!(loaded.agent_profiles.0["claude"].auto_compact_default, None);
    }
    let root = team_fixture();
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    for role in &loaded.teams.0["probe"].roles {
        assert_eq!(loaded.agent_profiles.0[&role.profile].auto_compact, None);
    }
}

#[test]
fn auto_compact_bounds_and_spelling() {
    let root = fixture();
    for value in ["100k", "500k", "200000", "1m", "1M"] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("model: astra\ntools: []\nauto-compact: {value}"),
            "",
        );
        assert_eq!(
            clean(root.path()).agent_profiles.0["probe"]
                .auto_compact
                .as_deref(),
            Some(value)
        );
    }
    for value in [
        "200",
        "2m",
        "80%",
        "99999",
        "1000001",
        "-200000",
        "0.2m",
        "18446744073709551615m",
    ] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("model: astra\ntools: []\nauto-compact: '{value}'"),
            "",
        );
        error(root.path(), "token count from 100k through 1M");
    }
}

#[test]
fn subagent_allowlists_replace_native_delegation() {
    let root = fixture();
    definition(root.path(), "subagents/child.md", "agent: pi", "");
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\ntools: [Bash]\nsubagents: [' general ', child, claude, child]",
        "",
    );
    error(
        root.path(),
        &format!(
            "allows unknown subagent profile(s) `general`; add it as {}, or remove it from the \
             `subagents` list that names it",
            root.path().join("subagents/general.md").display()
        ),
    );
    definition(root.path(), "subagents/general.md", "agent: pi", "");
    assert_eq!(
        clean(root.path()).agent_profiles.0["probe"]
            .subagents
            .as_deref(),
        Some(
            [
                "general".to_owned(),
                "child".to_owned(),
                "claude".to_owned()
            ]
            .as_slice()
        )
    );
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\ntools: [Agent]\nsubagents: []",
        "",
    );
    error(
        root.path(),
        "lists `Agent` in `tools:` and sets `subagents:`",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\ntools: []\nsubagents: [missing, absent]",
        "",
    );
    error(
        root.path(),
        &format!(
            "allows unknown subagent profile(s) `missing`, `absent`; add each as {}, or remove \
             each from the `subagents` list that names it",
            root.path().join("subagents/<name>.md").display()
        ),
    );
    definition(
        root.path(),
        "subagents/child.md",
        "agent: pi\nsubagents: []",
        "",
    );
    error(root.path(), "a child cannot launch again");
}

#[test]
fn skills_are_structural_without_a_library_and_deduplicated() {
    let root = fixture();
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\ntools: [Skill]\nskills: [' one ', one, two]",
        "",
    );
    let loaded = clean(root.path());
    let skills = loaded.agent_profiles.0["probe"].skills.as_ref().unwrap();
    assert_eq!(
        skills.iter().map(SkillName::as_str).collect::<Vec<_>>(),
        ["one", "two"]
    );
    for name in ["../etc/passwd", "one:auto", "white space", ".", "a/b"] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("model: astra\ntools: [Skill]\nskills: ['{name}']"),
            "",
        );
        error(root.path(), "one bare directory name");
    }
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\ntools: [Bash]\nskills: []",
        "",
    );
    error(root.path(), "lists no Skill tool");
    definition(
        root.path(),
        "agents/probe.md",
        "agent: pi\ntools: [Read]\nskills: []",
        "",
    );
    error(root.path(), "lists no Skill tool");
    definition(
        root.path(),
        "agents/probe.md",
        "agent: pi\nskills: null",
        "",
    );
    assert_eq!(
        clean(root.path()).agent_profiles.0["probe"].skills,
        Some(vec![])
    );
}

#[test]
fn skill_library_checks_existence_and_runtime_specific_markers() {
    let root = fixture();
    for (kind, fields) in [
        ("claude", "tools: [Skill]"),
        ("codex", "tools: [Skill]"),
        ("pi", ""),
    ] {
        definition(
            root.path(),
            &format!("agents/{kind}-seat.md"),
            &format!("agent: {kind}\n{fields}\nskills: [one]"),
            "",
        );
    }
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 3);
    for error in &loaded.errors {
        let kind = error
            .path
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .trim_end_matches("-seat");
        let env = BTreeMap::from([("HOME".to_owned(), root.path().display().to_string())]);
        let mut roots: Vec<_> = crate::agents::find_definition(kind)
            .unwrap()
            .skills_home(&env)
            .into_iter()
            .collect();
        let tier = root.path().join(".agents/skills");
        if !roots.contains(&tier) {
            roots.push(tier);
        }
        roots.push(root.path().join("skills"));
        assert_eq!(
            error.cause,
            DefinitionCause::MissingSkill {
                skill: "one".parse().unwrap(),
                roots
            }
        );
    }
    assert!(
        loaded
            .errors
            .iter()
            .all(|error| error.message.contains("missing at"))
    );
    write(
        root.path(),
        "skills/one/SKILL.md",
        "---\ndescription: colons: are accepted\ndisable-model-invocation: true\n---\nSkill.",
    );
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 2);
    assert!(loaded.agent_profiles.0.contains_key("codex-seat"));
    for kind in ["claude", "pi"] {
        let error = loaded
            .errors
            .iter()
            .find(|error| error.path.ends_with(format!("agents/{kind}-seat.md")))
            .unwrap();
        assert_eq!(
            error.message,
            format!(
                "lists skill 'one', which {} marks user-only for {kind} (`disable-model-invocation: true`); listing cannot lift that marker: drop it from `skills:` or remove the marker",
                root.path().join("skills/one/SKILL.md").display()
            )
        );
    }
    write(
        root.path(),
        "skills/one/agents/openai.yaml",
        "policy:\n  allow_implicit_invocation: false\n",
    );
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 3);
    let error = loaded
        .errors
        .iter()
        .find(|error| error.path.ends_with("agents/codex-seat.md"))
        .unwrap();
    assert_eq!(
        error.message,
        format!(
            "lists skill 'one', which {} marks user-only for codex (`policy.allow_implicit_invocation: false`); listing cannot lift that marker: drop it from `skills:` or remove the marker",
            root.path().join("skills/one/agents/openai.yaml").display()
        )
    );
    write(
        root.path(),
        "skills/one/SKILL.md",
        "Skill without metadata.",
    );
    write(root.path(), "skills/one/agents/openai.yaml", "policy: [");
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 3, "{:?}", loaded.errors);
    for (seat, file) in [
        ("claude", "skills/one/SKILL.md"),
        ("pi", "skills/one/SKILL.md"),
        ("codex", "skills/one/agents/openai.yaml"),
    ] {
        let error = loaded
            .errors
            .iter()
            .find(|error| error.path.ends_with(format!("agents/{seat}-seat.md")))
            .unwrap();
        let prefix = format!(
            "lists skill 'one', invalid at {}: ",
            root.path().join(file).display()
        );
        assert!(error.message.starts_with(&prefix), "{}", error.message);
        assert!(loaded.failed[&format!("{seat}-seat")].contains(&error.path));
    }
    write(
        root.path(),
        "skills/one/SKILL.md",
        "---\ndescription: colons: accepted\n---\nSkill.",
    );
    write(
        root.path(),
        "skills/one/agents/openai.yaml",
        "policy:\n  allow_implicit_invocation: true\n",
    );
    assert!(load_checked(root.path()).errors.is_empty());

    std::fs::remove_dir_all(root.path().join("skills/one")).unwrap();
    write(
        root.path(),
        ".claude/skills/one/SKILL.md",
        "---\ndescription: provider copy\n---\nSkill.",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.agent_profiles.0.contains_key("claude-seat"));
    assert_eq!(loaded.errors.len(), 2, "{:?}", loaded.errors);
    let codex = loaded
        .errors
        .iter()
        .find(|error| error.path.ends_with("agents/codex-seat.md"))
        .unwrap();
    for searched in [
        root.path().join(".agents/skills/one/SKILL.md"),
        root.path().join("skills/one/SKILL.md"),
    ] {
        assert!(
            codex.message.contains(&searched.display().to_string()),
            "{}",
            codex.message
        );
    }

    write(
        root.path(),
        ".claude/skills/one/SKILL.md",
        "---\ndescription: provider copy\ndisable-model-invocation: true\n---\nSkill.",
    );
    write(
        root.path(),
        "skills/one/SKILL.md",
        "---\ndescription: library copy\n---\nSkill.",
    );
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
    assert!(loaded.errors[0].path.ends_with("agents/claude-seat.md"));
    assert!(loaded.errors[0].message.contains("user-only"));

    write(
        root.path(),
        ".claude/skills/one/SKILL.md",
        "---\ndescription: provider copy\n---\nSkill.",
    );
    write(
        root.path(),
        "skills/one/SKILL.md",
        "---\ndescription: library copy\ndisable-model-invocation: true\n---\nSkill.",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.agent_profiles.0.contains_key("claude-seat"));
    assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
    assert!(loaded.errors[0].path.ends_with("agents/pi-seat.md"));

    std::fs::remove_file(root.path().join(".claude/skills/one/SKILL.md")).unwrap();
    std::fs::create_dir(root.path().join(".claude/skills/one/SKILL.md")).unwrap();
    write(
        root.path(),
        "skills/one/SKILL.md",
        "---\ndescription: library copy\n---\nSkill.",
    );
    let loaded = load_checked(root.path());
    assert!(!loaded.agent_profiles.0.contains_key("claude-seat"));
    assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
    assert!(loaded.errors[0].path.ends_with("agents/claude-seat.md"));
    assert!(
        loaded.errors[0].message.contains("unreadable at")
            && loaded.errors[0].message.contains(
                &root
                    .path()
                    .join(".claude/skills/one/SKILL.md")
                    .display()
                    .to_string()
            ),
        "{}",
        loaded.errors[0].message
    );
}

#[test]
fn skill_checks_resolve_pack_skills_and_report_conflicts_not_missing() {
    let root = fixture();
    definition(
        root.path(),
        "agents/worker.md",
        "agent: claude\ntools: [Skill]\nskills: [packed]",
        "",
    );
    let sources = tempfile::tempdir().unwrap();
    let mut messages = Vec::new();
    for name in ["one", "two"] {
        let source = sources.path().join(name);
        write(
            &source,
            "rimz-packs.toml",
            &format!("[[pack]]\nname = '{name}'\ndescription = 'Skills'\npath = '.'\n"),
        );
        write(
            &source,
            "skills/packed/SKILL.md",
            "---\ndescription: Skill\n---\nSkill.",
        );
        crate::packs::install(root.path(), &source).unwrap();
        let loaded = load_checked(root.path());
        messages.push(
            loaded
                .errors
                .iter()
                .map(|error| error.message.clone())
                .collect::<Vec<_>>(),
        );
    }
    assert!(messages[0].is_empty(), "{messages:?}");
    assert!(!messages[1].is_empty(), "{messages:?}");
    for conflict in &messages[1] {
        for text in [
            "pack conflict",
            "one",
            "two",
            "skills/packed/SKILL.md",
            "rimz packs exclude",
            "file of your own",
        ] {
            assert!(conflict.contains(text), "{conflict}");
        }
        assert!(!conflict.contains("missing"), "{conflict}");
    }
    assert!(load_checked(root.path()).failed.contains_key("worker"));
    write(
        root.path(),
        ".claude/skills/packed/SKILL.md",
        "---\ndescription: Provider skill\n---\nSkill.",
    );
    let loaded = load_checked(root.path());
    assert!(
        loaded.agent_profiles.0.contains_key("worker"),
        "{:?}",
        loaded.errors
    );
    assert!(loaded.errors.iter().any(|error| {
        error
            .message
            .contains("provider-root skill of this name still wins")
    }));
}

fn linked_pack(home: &Path, name: &str) -> tempfile::TempDir {
    let source = tempfile::tempdir().unwrap();
    write(
        source.path(),
        "rimz-packs.toml",
        &format!("[[pack]]\nname = '{name}'\ndescription = 'Crew'\npath = '.'\n"),
    );
    crate::packs::install(home, source.path()).unwrap();
    source
}

#[test]
fn packs_bind_seats_parents_traits_bases_and_children_through_the_merged_chain() {
    let home = tempfile::tempdir().unwrap();
    let pack = linked_pack(home.path(), "crew");
    write(
        pack.path(),
        "agents/claude.md",
        "---\ndescription: Base\n---\nPack base.",
    );
    write(pack.path(), "traits/shared.md", "Pack trait.");
    definition(
        pack.path(),
        "subagents/helper.md",
        "agent: claude\ntools: []",
        "Helper.",
    );
    definition(
        pack.path(),
        "agents/parent.md",
        "agent: claude\ntools: [Bash]\ntraits: [shared]",
        "Parent ${traits}",
    );
    definition(
        pack.path(),
        "agents/worker.md",
        "agent: parent\nsubagents: [helper]",
        "Worker.",
    );
    definition(pack.path(), "agents/follower.md", "agent: crew:parent", "");
    team_definition(pack.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let packed = load_checked(home.path());
    for row in &packed.rows {
        let json = serde_json::to_value(row).unwrap();
        assert_eq!(json["origin"], "pack", "{json}");
        assert_eq!(json["pack"], "crew", "{json}");
        assert_eq!(
            json.get("inherits"),
            (row.name == "follower")
                .then(|| serde_json::json!("crew:parent"))
                .as_ref(),
            "{json}"
        );
    }
    assert!(
        packed.agent_profiles.0.contains_key("probe.lead"),
        "{:?}",
        packed.errors
    );
    assert_eq!(
        texts(&packed.agent_profiles.0["worker"]),
        ["Parent Pack trait.", "Worker."]
    );
    assert_eq!(
        packed.agent_profiles.0["worker"].subagents.as_deref(),
        Some(["helper".to_owned()].as_slice())
    );
    assert!(
        packed
            .sources
            .team("probe")
            .unwrap()
            .starts_with(home.path().join("packs"))
    );
    write(home.path(), "traits/shared.md", "Home trait.");
    write(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Base\n---\nHome base.",
    );
    definition(
        home.path(),
        "agents/parent.md",
        "agent: claude\ntools: [Read]\ntraits: [shared]",
        "Home ${traits}",
    );
    let merged = clean(home.path());
    assert_eq!(
        texts(&merged.agent_profiles.0["worker"]),
        ["Home Home trait.", "Worker."]
    );
    assert_eq!(
        tool_args(&merged, "probe.lead"),
        tool_args(&merged, "worker")
    );
    definition(
        home.path(),
        "agents/worker.md",
        "agent: claude\ntools: []",
        "Home worker.",
    );
    let overridden = clean(home.path());
    for row in &overridden.rows {
        let json = serde_json::to_value(row).unwrap();
        assert_eq!(
            json["origin"],
            if ["claude", "parent", "worker"].contains(&row.name.as_str()) {
                "mine"
            } else {
                "pack"
            },
            "{json}"
        );
    }
    assert_eq!(
        texts(&overridden.agent_profiles.0["probe.lead"]),
        ["Home worker."]
    );
    assert!(
        clean(tempfile::tempdir().unwrap().path())
            .pack_items
            .is_empty()
    );
}

#[test]
fn packs_claim_each_namespace_even_when_the_home_file_is_broken() {
    use crate::packs::ItemType;
    let cases = [
        ("agents", "worker", ItemType::Agents),
        ("subagents", "worker", ItemType::Subagents),
        ("teams", "probe", ItemType::Teams),
        ("traits", "shared", ItemType::Traits),
        ("agents", "claude", ItemType::Agents),
    ];
    let results: Vec<_> = cases
        .iter()
        .map(|(tree, name, kind)| {
            let home = tempfile::tempdir().unwrap();
            let pack = linked_pack(home.path(), "crew");
            let file = format!("{tree}/{name}.md");
            write(
                pack.path(),
                &file,
                "---\ndescription: Pack\nagent: claude\ntools: []\n---\nPack.",
            );
            // Cross-tree claims share the agent/subagent namespace.
            let home_tree = if *tree == "subagents" { "agents" } else { tree };
            let home_file = format!("{home_tree}/{name}.md");
            write(home.path(), &home_file, "broken home file");
            let loaded = load_checked(home.path());
            loaded.pack_items.iter().any(|item| {
                item.kind == *kind
                    && item.name == *name
                    && item.fate
                        == ItemFate::Overridden {
                            path: home.path().join(&home_file),
                        }
            }) && !loaded
                .errors
                .iter()
                .any(|error| error.path.starts_with(home.path().join("packs")))
        })
        .collect();
    assert_eq!(results, vec![true; cases.len()]);
}

#[test]
fn packs_conflicts_name_every_source_and_resolve_by_exclusion_or_home_claim() {
    use crate::packs::{ExclusionTarget, ItemKey, ItemType};
    let cases = [
        ("agents", "worker", ItemType::Agents, "agent: worker", ""),
        (
            "subagents",
            "helper",
            ItemType::Subagents,
            "agent: claude\ntools: []\nsubagents: [helper]",
            "",
        ),
        (
            "teams",
            "probe",
            ItemType::Teams,
            "agent: claude\ntools: []",
            "",
        ),
        (
            "traits",
            "shared",
            ItemType::Traits,
            "agent: claude\ntools: []\ntraits: [shared]",
            "${traits}",
        ),
        (
            "agents",
            "claude",
            ItemType::Agents,
            "agent: claude\ntools: []",
            "",
        ),
    ];
    let results: Vec<_> = cases
        .iter()
        .map(|(tree, name, kind, fields, body)| {
            let home = fixture();
            if *name == "claude" {
                std::fs::remove_file(home.path().join("agents/claude.md")).unwrap();
            }
            definition(home.path(), "agents/consumer.md", fields, body);
            let one = linked_pack(home.path(), "one");
            let two = linked_pack(home.path(), "two");
            let file = format!("{tree}/{name}.md");
            for source in [&one, &two] {
                if *tree == "teams" {
                    team_definition(
                        source.path(),
                        TEAM_STAGES,
                        &TEAM_ROLES.replace("worker", "consumer"),
                        "Pipeline.",
                    );
                } else if *tree == "traits" {
                    write(source.path(), &file, "Trait.");
                } else if *name == "claude" {
                    write(source.path(), &file, "---\ndescription: Base\n---\nBase.");
                } else {
                    definition(source.path(), &file, "agent: claude\ntools: []", "");
                }
            }
            let loaded = load_checked(home.path());
            let conflict = loaded.errors.iter().any(|error| {
                [
                    "pack conflict",
                    "one",
                    "two",
                    &file,
                    "rimz packs exclude one:",
                    "rimz packs exclude two:",
                    "file of your own",
                ]
                .iter()
                .all(|fragment| error.message.contains(fragment))
            });
            let dependent = *tree == "teams"
                || loaded.errors.iter().any(|error| {
                    error.path.ends_with("agents/consumer.md")
                        && error.message.contains("pack conflict")
                });
            crate::packs::exclude(
                home.path(),
                &"two".parse().unwrap(),
                &ExclusionTarget::Item(ItemKey {
                    kind: *kind,
                    name: name.to_string(),
                }),
            )
            .unwrap();
            let resolved = load_checked(home.path());
            let exclusion = !resolved
                .errors
                .iter()
                .any(|error| error.message.contains("pack conflict"));
            crate::packs::include(
                home.path(),
                &"two".parse().unwrap(),
                &ExclusionTarget::Item(ItemKey {
                    kind: *kind,
                    name: name.to_string(),
                }),
            )
            .unwrap();
            std::fs::copy(one.path().join(&file), home.path().join(&file))
                .or_else(|_| {
                    std::fs::create_dir_all(home.path().join(tree))?;
                    std::fs::copy(one.path().join(&file), home.path().join(&file))
                })
                .unwrap();
            let home_wins = !load_checked(home.path())
                .errors
                .iter()
                .any(|error| error.message.contains("pack conflict"));
            (conflict, dependent, exclusion, home_wins)
        })
        .collect();
    assert_eq!(results, vec![(true, true, true, true); cases.len()]);
}

#[test]
fn packs_qualified_parents_inherit_shadowed_and_conflicted_definitions_without_profiles() {
    let home = fixture();
    definition(home.path(), "subagents/general.md", "agent: pi", "");
    let one = linked_pack(home.path(), "one");
    let two = linked_pack(home.path(), "two");
    definition(
        one.path(),
        "subagents/helper.md",
        "agent: claude\nmodel: opus\ntools: [Read]",
        "Shipped helper.",
    );
    definition(home.path(), "subagents/helper.md", "agent: one:helper", "");
    write(home.path(), "traits/shared.md", "Home trait.");
    definition(
        home.path(),
        "agents/ancestor.md",
        "agent: claude\ntools: [Read]\nmodel: opus",
        "Ancestor.",
    );
    for source in [&one, &two] {
        definition(
            source.path(),
            "agents/worker.md",
            "agent: ancestor\ntools: [Bash, Skill]\ntraits: [shared]\nskills: []\nsubagents: [general]",
            "Pack ${traits}",
        );
    }
    definition(
        home.path(),
        "agents/worker.md",
        "agent: one:worker\ntools: [Skill]\nsubagents: null",
        "Home worker.",
    );
    definition(
        home.path(),
        "agents/conflicted.md",
        "agent: two:worker",
        "Conflicted.",
    );
    team_definition(home.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = clean(home.path());
    let helper = &loaded.subagent_profiles.0["helper"];
    for (name, parent) in [
        ("worker", "one:worker"),
        ("conflicted", "two:worker"),
        ("helper", "one:helper"),
    ] {
        let row = loaded.rows.iter().find(|row| row.name == name).unwrap();
        let json = serde_json::to_value(row).unwrap();
        assert_eq!(json["origin"], "mine", "{json}");
        assert_eq!(json["inherits"], parent, "{json}");
        assert!(json.get("pack").is_none(), "{json}");
    }
    let seat = serde_json::to_value(
        loaded
            .rows
            .iter()
            .find(|row| row.name == "probe.lead")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(seat["origin"], "mine");
    assert!(
        seat.get("inherits").is_none(),
        "seat origin belongs to its team: {seat}"
    );
    assert_eq!(helper.model.as_deref(), Some("opus"));
    assert_eq!(texts(helper), ["Shipped helper."]);
    assert_eq!(helper.tools.as_ref().unwrap().bases(), ["Read"]);
    assert_eq!(
        texts(&loaded.agent_profiles.0["worker"]),
        ["Ancestor.", "Pack Home trait.", "Home worker."]
    );
    assert_eq!(loaded.agent_profiles.0["worker"].subagents, Some(vec![]));
    assert_eq!(
        loaded.agent_profiles.0["worker"].description.as_deref(),
        Some("Probe.")
    );
    assert_eq!(
        tool_args(&loaded, "probe.lead"),
        tool_args(&loaded, "worker")
    );
    assert!(
        !loaded
            .agent_profiles
            .0
            .keys()
            .chain(loaded.subagent_profiles.0.keys())
            .any(|name| name.contains(':'))
    );
    std::fs::remove_file(home.path().join("agents/worker.md")).unwrap();
    let conflicted = load_checked(home.path());
    assert!(!conflicted.agent_profiles.0.contains_key("worker"));
    assert!(
        conflicted.agent_profiles.0.contains_key("conflicted"),
        "{:?}",
        conflicted.errors
    );
}

#[test]
fn packs_qualified_refusals_distinguish_unknown_missing_excluded_failed_and_cycles() {
    use crate::packs::{ExclusionTarget, ItemKey, ItemType};
    let home = fixture();
    let pack = linked_pack(home.path(), "crew");
    definition(pack.path(), "agents/excluded.md", "agent: pi", "");
    definition(pack.path(), "agents/failed.md", "agent: missing", "");
    definition(pack.path(), "agents/cycle.md", "agent: probe", "");
    definition(pack.path(), "agents/effort.md", "agent: pi\neffort: +1", "");
    crate::packs::exclude(
        home.path(),
        &"crew".parse().unwrap(),
        &ExclusionTarget::Item(ItemKey {
            kind: ItemType::Agents,
            name: "excluded".into(),
        }),
    )
    .unwrap();
    let cases = [
        (
            "unknown:worker",
            vec!["unknown pack", "crew", "rimz packs list"],
        ),
        ("crew:missing", vec!["does not ship", "missing"]),
        (
            "crew:excluded",
            vec!["excluded", "rimz packs include crew:excluded --type agents"],
        ),
        ("crew:failed", vec!["failed to load"]),
        ("crew:cycle", vec!["follows itself", "crew:cycle", "probe"]),
        ("crew:effort", vec!["relative", "absolute effort"]),
    ];
    let results: Vec<_> = cases
        .iter()
        .map(|(parent, fragments)| {
            definition(
                home.path(),
                "agents/probe.md",
                &format!("agent: {parent}"),
                "",
            );
            let loaded = load_checked(home.path());
            let messages = loaded
                .errors
                .iter()
                .map(|error| error.message.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            (
                fragments.iter().all(|fragment| messages.contains(fragment)),
                messages,
            )
        })
        .collect();
    assert_eq!(
        results.iter().map(|(valid, _)| *valid).collect::<Vec<_>>(),
        vec![true; cases.len()],
        "{results:#?}"
    );
}

#[test]
fn dangling_home_definition_claims_its_name_before_pack_fallback() {
    let home = fixture();
    let pack = linked_pack(home.path(), "crew");
    definition(pack.path(), "agents/worker.md", "agent: pi", "Pack worker.");
    let path = home.path().join("agents/worker.md");
    std::os::unix::fs::symlink("missing.md", &path).unwrap();
    let loaded = load_checked(home.path());
    assert!(!loaded.agent_profiles.0.contains_key("worker"));
    assert!(loaded.failed["worker"].contains(&path));
    assert!(loaded.errors.iter().any(|error| error.path == path));
    assert!(source_paths(home.path()).contains(&path));
}

#[test]
fn traits_keep_contributor_note_names_only_in_home() {
    let home = fixture();
    let pack = linked_pack(home.path(), "crew");
    for name in ["README", "AGENTS", "CLAUDE"] {
        write(home.path(), &format!("traits/{name}.md"), name);
        write(pack.path(), &format!("traits/{name}.md"), "Documentation.");
    }
    definition(
        home.path(),
        "agents/worker.md",
        "agent: pi\ntraits: [README, AGENTS, CLAUDE]",
        "${traits}",
    );
    let loaded = load_checked(home.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert_eq!(
        texts(&loaded.agent_profiles.0["worker"]),
        ["README\n\nAGENTS\n\nCLAUDE"]
    );
}

#[test]
fn packs_failed_bases_name_the_supplied_file_and_item_fates_are_complete() {
    use crate::packs::{ExclusionTarget, ItemType};
    let home = tempfile::tempdir().unwrap();
    let pack = linked_pack(home.path(), "crew");
    write(
        pack.path(),
        "agents/claude.md",
        "---\ndescription: Empty base\n---\n",
    );
    definition(
        pack.path(),
        "agents/worker.md",
        "agent: claude\ntools: []",
        "",
    );
    write(pack.path(), "traits/shared.md", "Trait.");
    definition(pack.path(), "subagents/helper.md", "agent: pi", "");
    crate::packs::exclude(
        home.path(),
        &"crew".parse().unwrap(),
        &ExclusionTarget::Type(ItemType::Subagents),
    )
    .unwrap();
    let loaded = load_checked(home.path());
    assert!(
        loaded
            .errors
            .iter()
            .any(|error| error.path.ends_with("agents/worker.md")
                && error.message.contains("kind base")
                && error.message.contains("packs/")
                && error.message.contains("failed to load")
                && !error.message.contains("missing")),
        "{:?}",
        loaded.errors
    );
    assert_eq!(loaded.pack_items.len(), 4);
    for (name, expected) in [
        ("worker", "failed"),
        ("claude", "failed"),
        ("shared", "loads"),
        ("helper", "type"),
    ] {
        let fate = &loaded
            .pack_items
            .iter()
            .find(|item| item.name == name)
            .unwrap()
            .fate;
        assert!(
            matches!(
                (expected, fate),
                ("failed", ItemFate::Failed { .. })
                    | ("loads", ItemFate::Loads)
                    | ("type", ItemFate::ExcludedType)
            ),
            "{name}: {fate:?}"
        );
    }
}

#[test]
fn packs_unreadable_traits_have_failed_fates() {
    let home = fixture();
    let pack = linked_pack(home.path(), "crew");
    write(pack.path(), "traits/broken.md", "Trait.");
    std::fs::write(pack.path().join("traits/broken.md"), [0xff]).unwrap();
    definition(
        home.path(),
        "agents/worker.md",
        "agent: claude\ntools: []\ntraits: [broken]",
        "${traits}",
    );
    let loaded = load_checked(home.path());
    assert!(
        loaded
            .errors
            .iter()
            .any(|error| error.path.ends_with("agents/worker.md")
                && error.message.contains("cannot read trait"))
    );
    assert!(matches!(
        &loaded.pack_items.iter().find(|item| item.name == "broken").unwrap().fate,
        ItemFate::Failed { message } if message.contains("UTF-8")
    ));
}

#[test]
fn packs_load_problems_keep_the_faulty_path_and_do_not_hide_healthy_definitions() {
    let home = fixture();
    let broken = linked_pack(home.path(), "broken");
    let healthy = linked_pack(home.path(), "healthy");
    definition(healthy.path(), "agents/worker.md", "agent: pi", "");
    let broken_root = crate::packs::resolve(home.path()).packs[0].root.clone();
    let manifest = "[[pack]]\nname = 'broken'\ndescription = 'Broken'\npath = '.'\n";
    let cases = [
        (None, "rimz-packs.toml"),
        (Some("bad toml ["), "rimz-packs.toml"),
        (
            Some("[[pack]]\nname = 'renamed'\ndescription = 'Other'\npath = '.'"),
            "rimz-packs.toml",
        ),
        (
            Some("[[pack]]\nname = 'broken'\ndescription = 'Broken'\npath = 'missing'"),
            "missing",
        ),
    ];
    let results: Vec<_> = cases
        .into_iter()
        .map(|(text, file)| {
            write(broken.path(), "rimz-packs.toml", manifest);
            if let Some(text) = text {
                write(broken.path(), "rimz-packs.toml", text);
            } else {
                std::fs::remove_file(broken.path().join("rimz-packs.toml")).unwrap();
            }
            let loaded = load_checked(home.path());
            loaded.agent_profiles.0.contains_key("worker")
                && loaded
                    .errors
                    .iter()
                    .any(|error| error.path == broken_root.join(file))
        })
        .collect();
    assert_eq!(results, [true; 4]);
    write(home.path(), "packs/installed.json", "{\"version\":2}");
    let loaded = load_checked(home.path());
    assert!(loaded.errors.iter().any(|error| error.path
        == home.path().join("packs/installed.json")
        && error.message.contains("newer RimZ")));
}

#[test]
fn packs_resolver_errors_name_the_exclusion_fix() {
    let home = fixture();
    let source = linked_pack(home.path(), "crew");
    let cases = [
        (
            "agents",
            "warm",
            "agent: pi\nkeep-warm:\n  max: 2h\n  while: team.stage!=Done",
            "a solo definition has no board",
        ),
        (
            "subagents",
            "kid",
            "agent: pi\nsubagents: [other]",
            "which only a direct profile takes",
        ),
        ("agents", "boss", "agent: pi\nsubagents: [nobody]", "nobody"),
    ];
    for (namespace, name, fields, _) in cases {
        definition(
            source.path(),
            &format!("{namespace}/{name}.md"),
            fields,
            "Probe.",
        );
    }
    let root = crate::packs::resolve(home.path()).packs[0].root.clone();
    let loaded = load_checked(home.path());
    for (namespace, name, _, reason) in cases {
        let path = root.join(namespace).join(format!("{name}.md"));
        let messages: Vec<_> = loaded
            .errors
            .iter()
            .filter(|error| error.path == path)
            .map(|error| error.message.as_str())
            .collect();
        let [message] = messages[..] else {
            panic!("{name}: {:?}", loaded.errors);
        };
        assert!(message.contains(reason), "{message}");
        assert!(
            message.ends_with(&format!(
                "; run `rimz packs exclude crew:{name} --type {namespace}`"
            )),
            "{message}"
        );
    }
}

#[test]
fn yaml_comments_quotes_and_null_tools_are_supported() {
    let root = fixture();
    definition(
        root.path(),
        "agents/probe.md",
        "model: 'astra' # comment\ntools: null\nbudget: '3.50'\nmodel-reminder: true",
        "",
    );
    let loaded = clean(root.path());
    assert_eq!(
        loaded.agent_profiles.0["probe"].budget.as_deref(),
        Some("3.50")
    );
    let argv = tool_args(&loaded, "probe");
    assert!(argv.contains(&"features.shell_tool=false".to_owned()));
}

#[test]
fn hook_trust_fix_keeps_team_members_out_of_solo_resume() {
    let mut agent = crate::testkit::agent_state("codex", "session", jiff::Timestamp::UNIX_EPOCH);
    agent.name = Some("worker".into());
    agent.profile = Some("sol".into());
    let fix = |agent: &crate::agents::AgentState, action| {
        hook_trust_fix(&agent.kind, agent.profile.as_deref(), Some((agent, action)))
    };
    for action in ["resume", "restart", "fork"] {
        assert_eq!(fix(&agent, action), format!("rimz agents {action} @worker"));
    }
    agent.team = Some("forge".into());
    agent.role = Some("coder".into());
    assert_eq!(fix(&agent, "resume"), "rimz agents forge.coder --continue");
    for action in ["restart", "fork"] {
        assert_eq!(fix(&agent, action), format!("rimz agents {action} @worker"));
    }
    agent.profile = None;
    assert_eq!(fix(&agent, "resume"), "rimz agents forge.coder --continue");
    agent.team = None;
    agent.role = None;
    agent.profile = Some("forge.coder".into());
    assert_eq!(fix(&agent, "resume"), "rimz agents forge.coder --continue");
    assert_eq!(
        hook_trust_fix(&agent.kind, Some("sol"), None),
        "rimz agents sol"
    );
    assert_eq!(
        hook_trust_fix(&agent.kind, Some("land~triager"), None),
        "rimz agents codex"
    );
}

#[test]
fn kind_bases_take_every_profile_field_and_refuse_by_name() {
    use crate::agents::Toggle::{Auto, On};

    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\nagent: claude\nfast: on\ncode-mode: auto\neffort: low\nauto-compact: 300k\nmodel: opus\ntools: [Bash, Skill]\n---\nBase.",
    );
    write(
        root.path(),
        "agents/minimax.md",
        "---\ndescription: Base\nagent: mcode\n---\nBase.",
    );
    let loaded = clean(root.path());
    for profiles in [&loaded.agent_profiles, &loaded.subagent_profiles] {
        let base = &profiles.0["claude"];
        assert_eq!(
            (
                base.kind_base,
                base.fast,
                base.code_mode,
                base.effort.as_deref(),
                base.auto_compact.as_deref(),
                base.model.as_deref(),
                base.tools.as_ref().map(crate::agents::ToolSet::bases),
            ),
            (
                true,
                Some(On),
                Some(Auto),
                Some("low"),
                Some("300k"),
                Some("opus"),
                Some(["Bash".to_owned(), "Skill".to_owned()].as_slice())
            )
        );
        assert!(profiles.0["minimax"].kind_base);
    }

    definition(
        root.path(),
        "subagents/broken.md",
        "agent: pi\neffort: +1",
        "",
    );
    let base = root.path().join("agents/claude.md");
    for (fields, message) in [
        (
            "effort: +1",
            "effort +1 is relative; set an absolute effort or omit it for the chosen model's \
             default"
                .to_owned(),
        ),
        (
            "auto-compact: 5k",
            "sets `auto-compact: 5k`; rimz takes a token count from 100k through 1M, spelled \
             '200k', '200000', or '1m'"
                .to_owned(),
        ),
        (
            "tier: senior",
            "sets `tier:`, but a kind base runs on its own kind; name a model in `model:`, or set \
             the tier on a profile"
                .to_owned(),
        ),
        (
            "agent: codex",
            "names `agent: codex`, but a kind base runs on its own kind; `agent:` may name only \
             claude"
                .to_owned(),
        ),
        (
            "model: astra",
            "runs on 'claude' but model 'astra' runs on 'codex'; set a claude model or follow \
             the codex base"
                .to_owned(),
        ),
        (
            "tools: ['1bad']",
            crate::agents::ToolSet::parse(&["1bad".to_owned()])
                .unwrap_err()
                .to_string(),
        ),
        (
            "tools: [Agent]\nsubagents: [general]",
            format!(
                "lists `Agent` in `tools:` and sets `subagents:`; each says how this seat \
                 delegates, so keep the one it uses: remove `Agent` from `tools:` in {base}, \
                 or drop `subagents:` from {base}",
                base = base.display()
            ),
        ),
        (
            "subagents: [missing]",
            format!(
                "allows unknown subagent profile(s) `missing`; add it as {}, or remove it from \
                 the `subagents` list that names it",
                root.path().join("subagents/missing.md").display()
            ),
        ),
        (
            "subagents: [broken]",
            "allows subagent 'broken', which failed to load".to_owned(),
        ),
        (
            "keep-warm: {while: 'ci=passed'}",
            "profile 'claude' keep-warm while `ci=passed`: a solo definition has no board; remove \
             `while` and use `max` only"
                .to_owned(),
        ),
    ] {
        write(
            root.path(),
            "agents/claude.md",
            &format!("---\ndescription: Base\n{fields}\n---\nBase."),
        );
        let loaded = clean_but(root.path(), &root.path().join("subagents/broken.md"));
        assert_eq!(
            loaded
                .errors
                .iter()
                .map(|error| (error.path.clone(), error.message.clone()))
                .collect::<Vec<_>>(),
            [(base.clone(), DefinitionErr::new(&base, message).message)],
            "{fields}"
        );
        assert!(!loaded.agent_profiles.0.contains_key("claude"), "{fields}");
        assert!(
            !loaded.subagent_profiles.0.contains_key("claude"),
            "{fields}"
        );
    }
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\nnonsense: 1\n---\nBase.",
    );
    error(root.path(), "unknown field `nonsense`");
}

/// Loads with skills unchecked and returns the result once every error but
/// those of `expected` names another file.
fn clean_but(root: &Path, expected: &Path) -> LoadedDefinitions {
    let mut loaded = load(
        root,
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    loaded.errors.retain(|error| error.path != expected);
    loaded
}

#[test]
fn kind_base_fields_fill_what_each_chain_leaves_unset_per_namespace_and_kind() {
    let root = fixture();
    definition(root.path(), "subagents/general.md", "agent: pi", "");
    write(root.path(), "traits/voice.md", "Voice.");
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\nmodel: opus\ntools: [Bash, Skill, AskUserQuestion]\n\
         allowed-tools: [Read]\nskills: [work]\nmcps: [github]\nisolation: host\nbudget: 5\n\
         timeout: 30m\nidle-compact: 150k\nkeep-warm: 2h\nmodel-reminder: true\n\
         subagents: [general]\ntraits: [voice]\n---\nBase.\n\n${traits}",
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\nbudget: 7\ntools: [Bash]\n---\nBase.",
    );
    definition(root.path(), "agents/plain.md", "agent: claude", "Plain.");
    definition(
        root.path(),
        "agents/own.md",
        "agent: claude\nmodel: sonnet\ntools: [Read, Skill]\nbudget: 9\nsubagents: []",
        "",
    );
    definition(
        root.path(),
        "agents/heir.md",
        "agent: plain\nmodel: astra",
        "",
    );
    definition(
        root.path(),
        "agents/delegator.md",
        "agent: claude\ntools: [Agent, Skill]",
        "",
    );
    definition(
        root.path(),
        "agents/ranked.md",
        "agent: claude\ntier: principal",
        "",
    );
    definition(root.path(), "subagents/child.md", "agent: claude", "");
    team_definition(
        root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        "  - agent: plain\n    role: lead\n    owns: [Plan, Implement]\n  - agent: plain\n    role: judge\n    owns: [Review, Reflect]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let shape = |profile: &Profile| {
        let mut value = serde_json::to_value(profile).unwrap();
        value["tools"] =
            serde_json::json!(profile.tools.as_ref().map(crate::agents::ToolSet::bases));
        value["allowed-tools"] = serde_json::json!(profile.allowed_tools.as_ref().map(Vec::len));
        value["timeout"] = serde_json::json!(profile.timeout.map(|timeout| timeout.as_secs()));
        let keys = [
            "model",
            "tools",
            "allowed-tools",
            "skills",
            "mcps",
            "isolation",
            "budget",
            "timeout",
            "idle-compact",
            "keep-warm",
            "model-reminder",
            "subagents",
        ];
        keys.map(|key| (key, value[key].clone()))
    };
    let direct = serde_json::json!({
        "model": "opus",
        "tools": ["Bash", "Skill", "AskUserQuestion"],
        "allowed-tools": 1,
        "skills": ["work"],
        "mcps": ["github"],
        "isolation": "host",
        "budget": "5",
        "timeout": null,
        "idle-compact": "150k",
        "keep-warm": "2h",
        "model-reminder": true,
        "subagents": ["general"],
    });
    let mut child = direct.clone();
    child["timeout"] = serde_json::json!(1800);
    child["idle-compact"] = serde_json::Value::Null;
    child["keep-warm"] = serde_json::Value::Null;
    child["subagents"] = serde_json::Value::Null;
    let mut own = direct.clone();
    own["model"] = serde_json::json!("sonnet");
    own["tools"] = serde_json::json!(["Read", "Skill"]);
    own["budget"] = serde_json::json!("9");
    own["subagents"] = serde_json::json!([]);
    let mut delegator = direct.clone();
    delegator["tools"] = serde_json::json!(["Agent", "Skill"]);
    delegator["subagents"] = serde_json::Value::Null;
    let mut heir = serde_json::json!({});
    heir["model"] = serde_json::json!("astra");
    heir["tools"] = serde_json::json!(["Bash"]);
    heir["budget"] = serde_json::json!("7");
    let expect = |value: &serde_json::Value| {
        shape(&agent::empty_profile("")).map(|(key, _)| (key, value[key].clone()))
    };
    let agents = &loaded.agent_profiles.0;
    let subagents = &loaded.subagent_profiles.0;
    assert_eq!(
        [
            shape(&agents["claude"]),
            shape(&subagents["claude"]),
            shape(&agents["plain"]),
            shape(&agents["own"]),
            shape(&agents["delegator"]),
            shape(&agents["heir"]),
            shape(&subagents["child"]),
        ],
        [
            expect(&direct),
            expect(&child),
            expect(&direct),
            expect(&own),
            expect(&delegator),
            expect(&heir),
            expect(&child),
        ]
    );
    assert_eq!(agents["heir"].agent, "codex");
    assert_eq!(
        (
            agents["claude"].description.as_deref(),
            agents["plain"].description.as_deref()
        ),
        (Some("Base"), Some("Probe."))
    );
    assert_eq!(
        agents["claude"].system_prompt_file,
        Some(piece(
            root.path().join("agents/claude.md"),
            "Base.\n\nVoice."
        ))
    );
    assert_eq!(texts(&agents["plain"]), ["Plain."]);

    // Each table's routed renders carry that table's base copy.
    let render = |profile: &Profile, kind: &str| renders(profile)[kind].clone();
    for (profile, timeout, idle, subagents) in [
        (&agents["claude"], None, true, true),
        (&subagents["claude"], Some(1800), false, false),
        (&subagents["child"], Some(1800), false, false),
        (&agents["plain"], None, true, true),
    ] {
        let rendered = render(profile, "claude");
        assert_eq!(
            (
                rendered.timeout.map(|timeout| timeout.as_secs()),
                rendered.idle_compact.is_some(),
                rendered.subagents.is_some(),
            ),
            (timeout, idle, subagents)
        );
    }

    // A tier definition takes each kind's base in that kind's render, never the base model.
    let ranked = &agents["ranked"];
    let (claude, codex) = (render(ranked, "claude"), render(ranked, "codex"));
    assert_eq!(
        claude.tools.as_ref().map(crate::agents::ToolSet::bases),
        Some(
            [
                "Bash".to_owned(),
                "Skill".to_owned(),
                "AskUserQuestion".to_owned()
            ]
            .as_slice()
        )
    );
    assert_eq!(
        (
            claude.budget.as_deref(),
            codex.budget.as_deref(),
            codex.tools.as_ref().map(crate::agents::ToolSet::bases)
        ),
        (Some("5"), Some("7"), Some(["Bash".to_owned()].as_slice()))
    );
    assert_ne!(claude.model.as_deref(), Some("opus"));
    assert_ne!(ranked.model.as_deref(), Some("opus"));

    // Seat edits reach tools and skills the base supplied.
    let team = &loaded.teams.0["probe"];
    for binding in &team.roles {
        let seat = &agents[&binding.profile];
        assert_eq!(
            seat.tools.as_ref().unwrap().has("AskUserQuestion"),
            binding.role == "lead",
            "{}",
            binding.role
        );
        assert_eq!(
            seat_skills(&loaded, &binding.profile),
            Some(vec![
                "work".to_owned(),
                "rimz-message".to_owned(),
                "rimz-reflect".to_owned()
            ])
        );
    }

    // A definition's own subagents still refuse beside an Agent tool the base supplied.
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\ntools: [Agent]\n---\nBase.",
    );
    std::fs::remove_dir_all(root.path().join("teams")).unwrap();
    for name in ["plain", "own", "heir", "delegator", "ranked"] {
        std::fs::remove_file(root.path().join(format!("agents/{name}.md"))).unwrap();
    }
    std::fs::remove_file(root.path().join("subagents/child.md")).unwrap();
    definition(
        root.path(),
        "agents/writer.md",
        "agent: claude\nsubagents: [general]",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert_eq!(
        loaded
            .errors
            .iter()
            .map(|error| (error.path.clone(), error.message.clone()))
            .collect::<Vec<_>>(),
        [(
            root.path().join("agents/writer.md"),
            format!(
                "lists `Agent` in `tools:` of {base} and sets `subagents:`; each says how this \
                 seat delegates, so keep the one it uses: remove `Agent` from `tools:` in \
                 {base}, or drop `subagents:` from {writer}",
                base = root.path().join("agents/claude.md").display(),
                writer = root.path().join("agents/writer.md").display()
            )
        )]
    );
}

#[test]
fn plus_lists_add_to_the_chain_and_the_kind_base_in_place_and_in_order() {
    let root = fixture();
    definition(root.path(), "subagents/general.md", "agent: pi", "");
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\ntools: [Bash, Skill]\nallowed-tools: [Read]\nskills: [work]\n\
         mcps: [github:deferred, rimz-lsp]\nsubagents: [general]\n---\nBase.",
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\ntools: [Bash]\n---\nBase.",
    );
    for (path, fields) in [
        (
            "agents/parent.md",
            "agent: claude\ntools: [Bash, read, Skill]",
        ),
        (
            "agents/child.md",
            "agent: parent\ntools: [+Write, '+Read', '+Bash(git *)']",
        ),
        ("agents/mid.md", "agent: claude"),
        (
            "agents/heir.md",
            "agent: mid\nallowed-tools: [+Write]\nskills: [+review, +work]\n\
             mcps: [+github, +rimz-lsp:deferred, +linear]",
        ),
        (
            "agents/edit.md",
            "agent: claude\ntools: [+Edit]\nmcps: [+rimz-lsp:always]",
        ),
        (
            "agents/stacked.md",
            "agent: edit\ntools: [+Write, +Edit]\nmcps: [+rimz-lsp]",
        ),
        (
            "agents/ranked.md",
            "agent: claude\ntier: principal\ntools: [+Write]",
        ),
    ] {
        definition(root.path(), path, fields, "");
    }
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: mid\n    role: lead\n    owns: [Plan, Implement]\n    tools: [+AskUserQuestion]\n  - agent: child\n    role: judge\n    owns: [Review]\n    tools: [+Edit]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let agents = &loaded.agent_profiles.0;
    let tools = |profile: &Profile| profile.tools.as_ref().unwrap().bases().to_vec();
    assert_eq!(tools(&agents["child"]), ["Bash", "Read", "Skill", "Write"]);
    assert_eq!(tools(&agents["edit"]), ["Bash", "Skill", "Edit"]);
    assert_eq!(
        tools(&agents["stacked"]),
        ["Bash", "Skill", "Edit", "Write"]
    );
    assert_eq!(
        agents["heir"]
            .allowed_tools
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["Read", "Write"]
    );
    assert_eq!(
        agents["heir"]
            .skills
            .iter()
            .flatten()
            .map(SkillName::as_str)
            .collect::<Vec<_>>(),
        ["work", "review"]
    );
    let mcps = |name: &str| {
        agents[name]
            .mcps
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(mcps("heir"), ["github", "rimz-lsp:deferred", "linear"]);
    assert_eq!(mcps("edit"), ["github:deferred", "rimz-lsp:always"]);
    assert_eq!(mcps("stacked"), ["github:deferred", "rimz-lsp"]);
    let render = |kind: &str| tools(&renders(&agents["ranked"])[kind]);
    assert_eq!(render("claude"), ["Bash", "Skill", "Write"]);
    assert_eq!(render("codex"), ["Bash", "Write"]);
    assert_eq!(
        tools(&agents["probe.lead"]),
        ["Bash", "Skill", "AskUserQuestion"]
    );
    assert_eq!(
        tools(&agents["probe.judge"]),
        ["Bash", "Read", "Skill", "Write", "Edit"]
    );
}

#[test]
fn plus_lists_refuse_a_mix_a_bare_plus_a_bad_name_and_nothing_below_a_required_list() {
    for (fields, needle) in [
        (
            "agent: claude\ntools: [Bash, +Read]",
            "sets `tools:` mixing `+` entries with plain ones",
        ),
        (
            "agent: claude\nskills: ['+']",
            "sets `skills:` with a bare `+`",
        ),
        (
            "agent: claude\ntools: [+Bash]",
            "sets `tools:` with `+` entries, but neither its chain nor the claude kind base \
             lists `tools`; write the full list",
        ),
        (
            "agent: claude\ntools: [Bash]\nmcps: [+github, +rimz-nosuch]",
            "sets `mcps:` with an invalid mcps entry `rimz-nosuch`: list `*`, `rimz`",
        ),
        (
            "agent: claude\ntools: [Bash, Skill]\nskills: [+work, '+work:always']",
            "lists skill \"work:always\"; rimz reads one bare directory name",
        ),
        (
            "agent: claude\ntools: [Bash]\nallowed-tools: [+Read]",
            "sets `allowed-tools:` with `+` entries, but neither its chain nor the claude \
             kind base lists `allowed-tools`",
        ),
    ] {
        let root = fixture();
        definition(root.path(), "agents/probe.md", fields, "");
        error(root.path(), needle);
    }
    let root = fixture();
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ntools: [Bash, Skill]\nskills: [+work]\nmcps: [+github]\n\
         subagents: [+general]",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: probe\n    role: lead\n    owns: [Plan, Implement]\n    mcps: [github, +linear]\n  - agent: probe\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    let probe = &loaded.agent_profiles.0["probe"];
    assert_eq!(
        (&probe.skills, &probe.mcps, &probe.subagents),
        (&None, &None, &None)
    );
    assert!(
        loaded.errors.iter().any(|error| error
            .message
            .contains("role 'lead' sets `mcps:` mixing `+` entries")),
        "{:#?}",
        loaded.errors
    );
}

#[test]
fn plus_lists_match_only_inherited_entries_and_refuse_conflicts_inside_one_list() {
    let root = fixture();
    for (path, fields) in [
        (
            "agents/parent.md",
            "agent: claude\ntools: [Bash, 'Agent(Explore)', 'Agent(Plan)']\n\
             allowed-tools: [Read]\nmcps: [github]",
        ),
        (
            "agents/child.md",
            "agent: parent\ntools: ['+Agent(general-purpose)']\n\
             allowed-tools: [+Write, +Write]\nmcps: [+linear, +linear]",
        ),
    ] {
        definition(root.path(), path, fields, "");
    }
    let loaded = clean(root.path());
    let child = &loaded.agent_profiles.0["child"];
    let tools = child.tools.as_ref().unwrap();
    assert_eq!(tools.bases(), ["Bash", "Agent"]);
    assert_eq!(tools.agent_types(), ["general-purpose"]);
    assert_eq!(
        child
            .allowed_tools
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["Read", "Write"]
    );
    assert_eq!(
        child
            .mcps
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["github", "linear"]
    );
    let root = fixture();
    definition(root.path(), "subagents/general.md", "agent: pi", "");
    definition(
        root.path(),
        "agents/parent.md",
        "agent: claude\ntools: [Bash]\nsubagents: []",
        "",
    );
    definition(
        root.path(),
        "agents/child.md",
        "agent: parent\nsubagents: [+general, +general]",
        "",
    );
    let loaded = clean(root.path());
    assert_eq!(
        loaded.agent_profiles.0["child"].subagents,
        Some(vec!["general".to_owned()])
    );
    for (fields, needle) in [
        (
            "agent: parent\ncapabilities: [+rimz-lsp:always, +rimz-lsp:deferred]",
            "lists `rimz-lsp` in `capabilities:` with two different marks; keep one",
        ),
        (
            "agent: parent\nmcps: [+github, +github:deferred]",
            "lists `github` in `mcps:` with two different marks; keep one",
        ),
        (
            "agent: parent\nmcps: ['+ +github']",
            "sets `mcps:` with `+ +github`, which starts with `+` after its own; write one `+`",
        ),
        (
            "agent: parent\nmcps: ['++github']",
            "sets `mcps:` with `++github`, which starts with `+` after its own; write one `+`",
        ),
        (
            "agent: parent\ncapabilities: ['++read']",
            "sets `capabilities:` with `++read`, which starts with `+` after its own",
        ),
        (
            "agent: parent\ntools: ['++Edit']",
            "sets `tools:` with `++Edit`, which starts with `+` after its own",
        ),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/parent.md",
            "agent: claude\ncapabilities: [read]\nmcps: []",
            "",
        );
        definition(root.path(), "agents/probe.md", fields, "");
        error(root.path(), needle);
    }
}

#[test]
fn a_seat_with_no_role_list_resolves_its_lists_as_its_definition_does_alone() {
    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\ntools: [Bash]\n---\nBase.",
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\ncapabilities: [bash]\n---\nBase.",
    );
    for (path, fields) in [
        ("agents/grand.md", "agent: claude\ntools: [Write]"),
        ("agents/parent.md", "agent: grand\ncapabilities: [read]"),
        ("agents/leaf.md", "agent: parent\ntools: [+Edit]"),
        ("agents/root.md", "agent: codex\ncapabilities: [read]"),
        ("agents/middle.md", "agent: root\ntools: [Bash]"),
        ("agents/twig.md", "agent: middle\ncapabilities: [+write]"),
    ] {
        definition(root.path(), path, fields, "");
    }
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: leaf\n    role: lead\n    owns: [Plan, Implement]\n  - agent: twig\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let agents = &loaded.agent_profiles.0;
    let bases = |name: &str| agents[name].tools.as_ref().unwrap().bases().join(",");
    assert_eq!(bases("leaf"), "Bash,Edit");
    assert_eq!(bases("probe.lead"), bases("leaf"));
    assert_eq!(bases("twig"), "Bash,Edit,Write,Skill");
    assert_eq!(bases("probe.judge"), bases("twig"));
}

#[test]
fn capabilities_lower_to_tool_bases_and_the_nearest_writer_decides_the_form() {
    let root = fixture();
    for kind in ["claude", "antigravity"] {
        write(
            root.path(),
            &format!("agents/{kind}.md"),
            "---\ndescription: Base\ncapabilities: [bash, rimz-lsp]\nskills: [work]\n---\nBase.",
        );
    }
    for (path, fields) in [
        (
            "agents/all.md",
            "agent: claude\ncapabilities: [bash, read, write, ask, web, rimz-lsp:deferred, \
             rimz-message, read]",
        ),
        (
            "agents/quiet.md",
            "agent: claude\ncapabilities: [read]\nskills: []",
        ),
        (
            "agents/granted.md",
            "agent: claude\ncapabilities: [read, rimz-watch]\nskills: []",
        ),
        (
            "agents/own.md",
            "agent: claude\ncapabilities: [read]\nskills: [review]\nmcps: [github]",
        ),
        ("agents/added.md", "agent: claude\nskills: [+review]"),
        ("agents/heir.md", "agent: all"),
        ("agents/back.md", "agent: all\ntools: [Bash, Skill]"),
        (
            "agents/more.md",
            "agent: all\ncapabilities: [+rimz-lsp, +rimz-watch:always]",
        ),
        ("agents/old.md", "agent: codex\ntools: [Bash]"),
        ("agents/new.md", "agent: old\ncapabilities: [bash]"),
        (
            "agents/pi-seat.md",
            "agent: pi\ncapabilities: [read, write, rimz-lsp]",
        ),
        (
            "agents/codex-seat.md",
            "agent: codex\ncapabilities: [read, write, rimz-lsp]",
        ),
        (
            "agents/agy-seat.md",
            "agent: antigravity\ncapabilities: [read, write, rimz-lsp]",
        ),
    ] {
        definition(root.path(), path, fields, "");
    }
    let loaded = clean(root.path());
    let agents = &loaded.agent_profiles.0;
    let form = |name: &str| {
        let tools = agents[name].tools.as_ref().unwrap();
        (
            tools.bases().join(","),
            tools
                .rimz()
                .map(|grant| grant.iter().map(ToString::to_string).collect::<Vec<_>>()),
        )
    };
    let every = "Bash,Read,Grep,Glob,LS,Edit,Write,AskUserQuestion,WebSearch,WebFetch,Skill";
    let grant = |names: &[&str]| Some(names.iter().map(|name| (*name).to_owned()).collect());
    assert_eq!(
        form("all"),
        (
            every.to_owned(),
            grant(&["rimz-lsp:deferred", "rimz-message"])
        )
    );
    assert_eq!(form("heir"), form("all"));
    assert_eq!(
        form("more"),
        (
            every.to_owned(),
            grant(&["rimz-lsp", "rimz-message", "rimz-watch:always"])
        )
    );
    assert_eq!(form("quiet"), ("Read,Grep,Glob,LS".to_owned(), grant(&[])));
    assert_eq!(seat_skills(&loaded, "quiet"), Some(Vec::new()));
    assert_eq!(
        form("granted"),
        ("Read,Grep,Glob,LS,Skill".to_owned(), grant(&["rimz-watch"]))
    );
    assert_eq!(
        form("own"),
        ("Read,Grep,Glob,LS,Skill".to_owned(), grant(&[]))
    );
    assert_eq!(seat_skills(&loaded, "own"), Some(vec!["review".to_owned()]));
    assert_eq!(
        agents["own"]
            .mcps
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["github"]
    );
    assert_eq!(
        form("added"),
        ("Bash,Skill".to_owned(), grant(&["rimz-lsp"]))
    );
    assert_eq!(
        seat_skills(&loaded, "added"),
        Some(vec!["work".to_owned(), "review".to_owned()])
    );
    assert_eq!(form("back"), ("Bash,Skill".to_owned(), None));
    assert_eq!(form("new"), ("Bash,Skill".to_owned(), grant(&[])));
    for seat in ["pi-seat", "codex-seat", "agy-seat"] {
        assert_eq!(
            form(seat),
            (
                "Read,Grep,Glob,LS,Edit,Write,Skill".to_owned(),
                grant(&["rimz-lsp"])
            ),
            "{seat}"
        );
    }
}

#[test]
fn capabilities_refuse_both_keys_unknown_entries_marks_and_rimz_names_in_the_user_lists() {
    let mark = "but a load mark applies only to `rimz` and a capability with MCP tools (rimz-lsp";
    let skill = "which holds only RimZ's capabilities with MCP tools (rimz-lsp, rimz-shell, rimz-watch, \
                 rimz-subagents, rimz-agents, rimz-teams, rimz-workflow, rimz-loop, rimz-message, \
                 rimz-ask, rimz-control, rimz-notes), or `rimz` for all of them;";
    for (fields, needle) in [
        (
            "agent: claude\ncapabilities: [bash]\ntools: [Bash]",
            "sets both `capabilities:` and `tools:`; keep one".to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [Bash]",
            "lists `Bash` in `capabilities:`, which is neither one of the words bash, read, \
             write, ask, and web, nor `rimz` or a RimZ capability (rimz-lsp"
                .to_owned(),
        ),
        (
            "agent: claude\ncapabilities: ['rimz-*']",
            "lists `rimz-*` in `capabilities:`, which is neither one of the words".to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [rimz-lsp:eager]",
            "lists `rimz-lsp:eager` in `capabilities:`, which is neither one of the words"
                .to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [bash, rimz-reflect]",
            format!(
                "lists `rimz-reflect` in `capabilities:`, {skill} `rimz-reflect` is a skill, so \
                 list it in `skills:` instead"
            ),
        ),
        (
            "agent: claude\ncapabilities: [read:always]",
            format!("lists `read:always` in `capabilities:`, {mark}"),
        ),
        (
            "agent: claude\ncapabilities: [rimz-reflect:deferred]",
            format!("lists `rimz-reflect:deferred` in `capabilities:`, {skill}"),
        ),
        (
            "agent: claude\ncapabilities: [rimz-lsp:always, rimz-lsp:deferred]",
            "lists `rimz-lsp` in `capabilities:` with two different marks; keep one".to_owned(),
        ),
        (
            "agent: claude\ncapabilities: ['rimz:always', 'rimz:deferred']",
            "lists `rimz` in `capabilities:` with two different marks; keep one".to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [bash]\nskills: [work, rimz-lsp]",
            "sets `capabilities:`, and its `skills:` lists `rimz-lsp`; beside `capabilities:` \
             RimZ's MCP capabilities go only in `capabilities:`, so list them there instead"
                .to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [bash, rimz-lsp]\nskills: [rimz-lsp]",
            "sets `capabilities:`, and its `skills:` lists `rimz-lsp`".to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [bash]\nmcps: [rimz-watch]",
            "sets `capabilities:`, and its `mcps:` lists `rimz-watch`".to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [bash]\nmcps: [github, 'rimz:always']",
            "sets `capabilities:`, and its `mcps:` lists `rimz:always`".to_owned(),
        ),
        (
            "agent: legacy\ncapabilities: [bash]",
            "sets `capabilities:`, and its `skills:` lists `rimz-watch`".to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [+bash]",
            "sets `capabilities:` with `+` entries, but neither its chain nor the claude kind \
             base lists `capabilities`; write the full list"
                .to_owned(),
        ),
        (
            "agent: claude\ncapabilities: [bash, +read]",
            "sets `capabilities:` mixing `+` entries with plain ones".to_owned(),
        ),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/legacy.md",
            "agent: claude\ntools: [Bash, Skill]\nskills: [rimz-watch]",
            "",
        );
        definition(root.path(), "agents/probe.md", fields, "");
        error(root.path(), &needle);
    }
    // A `rimz-*` skill alone goes in `skills:`, checked on disk as any listed skill is.
    let root = fixture();
    write(
        root.path(),
        "skills/rimz-present/SKILL.md",
        "---\nname: probe\n---\nSkill.",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ncapabilities: [rimz-lsp]\nskills: [rimz-present, rimz-nope]",
        "",
    );
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
    assert!(
        loaded.errors[0].message.contains("rimz-nope"),
        "{}",
        loaded.errors[0]
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ncapabilities: [rimz-lsp]\nskills: [rimz-present]",
        "",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert_eq!(
        seat_skills(&loaded, "probe"),
        Some(vec!["rimz-present".to_owned()])
    );
}

/// `rimz` grants every capability, an entry's own mark standing beside `rimz`'s, and `+` lists
/// merge `rimz` and capability entries by name as `mcps` does.
#[test]
fn rimz_grants_every_capability_and_merges_marks_as_mcps_does() {
    let root = fixture();
    for (path, fields) in [
        (
            "agents/wild.md",
            "agent: claude\ncapabilities: [read, rimz:deferred]",
        ),
        (
            "agents/lsp.md",
            "agent: claude\ncapabilities: [read, rimz-lsp:always]",
        ),
        (
            "agents/wild-lsp.md",
            "agent: wild\ncapabilities: [+rimz-lsp:always]",
        ),
        (
            "agents/lsp-wild.md",
            "agent: lsp\ncapabilities: [+rimz:deferred]",
        ),
        (
            "agents/rewild.md",
            "agent: wild\ncapabilities: [+rimz:always]",
        ),
        ("agents/bare.md", "agent: wild\ncapabilities: [+rimz-lsp]"),
        (
            "agents/quiet.md",
            "agent: claude\ncapabilities: [read, rimz]\nskills: []",
        ),
    ] {
        definition(root.path(), path, fields, "");
    }
    let loaded = clean(root.path());
    let grant = |name: &str| {
        let tools = loaded.agent_profiles.0[name].tools.as_ref().unwrap();
        tools
            .rimz()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    // Each capability keeps its own mark, and `rimz` follows with the mark for the rest.
    let every = |lsp: &str, server: &str| {
        crate::mcp::catalog::Capability::LISTED
            .iter()
            .map(|capability| match capability.name() {
                "rimz-lsp" => format!("rimz-lsp{lsp}"),
                name => name.to_owned(),
            })
            .chain([format!("rimz{server}")])
            .collect::<Vec<_>>()
    };
    assert_eq!(grant("wild"), every("", ":deferred"));
    assert_eq!(grant("wild-lsp"), every(":always", ":deferred"));
    assert_eq!(grant("lsp-wild"), every(":always", ":deferred"));
    assert_eq!(grant("rewild"), every("", ":always"));
    assert_eq!(grant("bare"), every("", ":deferred"));
    assert_eq!(grant("quiet"), every("", ""));
    let quiet = loaded.agent_profiles.0["quiet"].tools.as_ref().unwrap();
    assert_eq!(quiet.bases().join(","), "Read,Grep,Glob,LS,Skill");
    definition(
        root.path(),
        "agents/clash.md",
        "agent: wild\ncapabilities: [+rimz:always, +rimz:deferred]",
        "",
    );
    error(
        root.path(),
        "lists `rimz` in `capabilities:` with two different marks; keep one",
    );
}

/// A pending `+` subagents list meets the namespace, delegation, and failed-subagent refusals a
/// plain list meets, an unknown name in it still loads as absent, and a skill named exactly
/// `rimz` is the user's own beside `capabilities:`.
#[test]
fn plus_subagents_meet_the_plain_refusals_and_a_bare_rimz_skill_is_the_users() {
    let root = fixture();
    definition(
        root.path(),
        "subagents/broken.md",
        "agent: pi\neffort: +1",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ntools: [Bash]\nsubagents: [+broken]",
        "",
    );
    definition(
        root.path(),
        "agents/typo.md",
        "agent: claude\ntools: [Bash]\nsubagents: [+typo]",
        "",
    );
    definition(
        root.path(),
        "agents/codex.md",
        "subagents: [+broken]",
        "Base.",
    );
    let loaded = clean_but(root.path(), &root.path().join("subagents/broken.md"));
    let refusal = "allows subagent 'broken', which failed to load".to_owned();
    assert_eq!(
        loaded
            .errors
            .iter()
            .map(|error| (error.path.clone(), error.message.clone()))
            .collect::<Vec<_>>(),
        [
            (root.path().join("agents/codex.md"), refusal.clone()),
            (root.path().join("agents/probe.md"), refusal)
        ]
    );
    assert!(!loaded.agent_profiles.0.contains_key("codex"));
    assert_eq!(loaded.agent_profiles.0["typo"].subagents, None);
    definition(
        root.path(),
        "agents/codex.md",
        "subagents: [+typo]",
        "Base.",
    );
    let loaded = clean_but(root.path(), &root.path().join("subagents/broken.md"));
    assert_eq!(loaded.agent_profiles.0["codex"].subagents, None);
    for (path, fields, needle) in [
        (
            "subagents/probe.md",
            "agent: claude\ntools: [Bash]\nsubagents: [+general]",
            "sets `subagents:`, which only a direct profile takes; a child cannot launch again",
        ),
        (
            "agents/probe.md",
            "agent: claude\ntools: [Bash, Agent]\nsubagents: [+general]",
            "lists `Agent` in `tools:` and sets `subagents:`; each says how this seat delegates",
        ),
    ] {
        let root = fixture();
        definition(root.path(), path, fields, "");
        error(root.path(), needle);
    }
    let root = fixture();
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ncapabilities: [bash]\nskills: [rimz]",
        "",
    );
    let loaded = clean(root.path());
    assert_eq!(seat_skills(&loaded, "probe"), Some(vec!["rimz".to_owned()]));
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ncapabilities: [bash]\nmcps: [rimz]",
        "",
    );
    error(
        root.path(),
        "sets `capabilities:`, and its `mcps:` lists `rimz`; beside `capabilities:` RimZ's MCP \
         capabilities go only in `capabilities:`",
    );
}

/// A grant of words and MCP capabilities reads no skill root, so a broken unrelated root does not
/// stop it loading, as it does not stop an old-form profile with no `skills` list.
#[test]
fn a_grant_of_catalog_capabilities_loads_beside_an_unreadable_skill_root() {
    let root = fixture();
    std::fs::create_dir_all(root.path().join(".claude")).unwrap();
    std::fs::write(root.path().join(".claude/skills"), "not a directory\n").unwrap();
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ncapabilities: [bash, rimz-lsp]",
        "",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
}

#[test]
fn an_empty_skills_list_fails_load_beside_an_unreadable_skill_root() {
    let root = fixture();
    std::fs::create_dir_all(root.path().join(".claude")).unwrap();
    std::fs::write(root.path().join(".claude/skills"), "not a directory\n").unwrap();
    definition(
        root.path(),
        "agents/empty.md",
        "agent: claude\ntools: [Bash, Skill]\nskills: []",
        "",
    );
    let loaded = load_checked(root.path());
    assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
    assert!(loaded.errors[0].path.ends_with("agents/empty.md"));
    assert!(
        loaded.errors[0].message.contains(".claude/skills"),
        "{}",
        loaded.errors[0].message
    );
}

#[test]
fn a_capabilities_seat_loses_ask_off_the_lead_and_gains_rimz_message_and_rimz_reflect() {
    let root = fixture();
    definition(
        root.path(),
        "agents/seat.md",
        "agent: claude\ncapabilities: [bash, ask]",
        "",
    );
    definition(
        root.path(),
        "agents/mute.md",
        "agent: claude\ncapabilities: [bash, ask]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/listed.md",
        "agent: claude\ncapabilities: [bash]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/wild.md",
        "agent: claude\ncapabilities: [bash, 'rimz:deferred']\nskills: []",
        "",
    );
    team_definition(
        root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        "  - agent: seat\n    role: lead\n    owns: [Plan, Implement]\n  - agent: mute\n    role: aide\n  - agent: seat\n    role: judge\n    owns: [Review, Reflect]\n  - agent: listed\n    role: scribe\n  - agent: wild\n    role: scout",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let form = |name: &str| {
        let tools = loaded.agent_profiles.0[name].tools.as_ref().unwrap();
        (
            tools.bases().join(","),
            tools
                .rimz()
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        )
    };
    // `rimz-message` joins every `capabilities:` grant, even beside `skills: []` where it
    // implies `Skill`, and `rimz-blackboard` joins none, since a seat is served the board tools
    // at launch; `rimz-reflect`, a skill alone, joins only a non-empty skills list, and an
    // omitted one admits it already.
    let consensus = vec!["rimz-message".to_owned()];
    assert_eq!(
        form("probe.lead"),
        ("Bash,AskUserQuestion,Skill".to_owned(), consensus.clone())
    );
    assert_eq!(
        form("probe.judge"),
        ("Bash,Skill".to_owned(), consensus.clone())
    );
    assert_eq!(seat_skills(&loaded, "probe.judge"), None);
    assert_eq!(
        form("probe.aide"),
        ("Bash,Skill".to_owned(), consensus.clone())
    );
    assert_eq!(seat_skills(&loaded, "probe.aide"), Some(Vec::new()));
    assert_eq!(form("probe.scribe"), ("Bash,Skill".to_owned(), consensus));
    assert_eq!(
        seat_skills(&loaded, "probe.scribe"),
        Some(vec!["work".to_owned(), "rimz-reflect".to_owned()])
    );
    // `rimz` already grants `rimz-message`, and grants Skill beside `skills: []`.
    let every: Vec<String> = crate::mcp::catalog::Capability::LISTED
        .iter()
        .map(|capability| capability.name().to_owned())
        .chain(["rimz:deferred".to_owned()])
        .collect();
    assert_eq!(form("probe.scout"), ("Bash,Skill".to_owned(), every));
    assert_eq!(seat_skills(&loaded, "probe.scout"), Some(Vec::new()));
    // A team that does not reflect still runs the built-in consensus, which names
    // `rimz-message`.
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: seat\n    role: lead\n    owns: [Plan, Implement]\n  - agent: seat\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let grant = |name: &str| {
        loaded.agent_profiles.0[name]
            .tools
            .as_ref()
            .unwrap()
            .rimz()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(grant("probe.judge"), ["rimz-message"]);
}

#[test]
fn seat_edits_take_the_leader_from_the_declared_leader() {
    let first: crate::config::Team = toml::from_str(
        r#"
leader = "first"

[[roles]]
role = "first"
profile = "claude"

[[roles]]
role = "second"
profile = "claude"
"#,
    )
    .expect("valid team");
    let mut second = first.clone();
    second.leader = Some("second".to_owned());

    assert_ne!(
        agent::SeatEdits::for_seat(&first, "first", false),
        agent::SeatEdits::for_seat(&first, "second", false),
    );
    assert_eq!(
        agent::SeatEdits::for_seat(&second, "second", false),
        agent::SeatEdits::for_seat(&first, "first", false),
    );
    assert_eq!(
        agent::SeatEdits::for_seat(&second, "first", false),
        agent::SeatEdits::for_seat(&first, "second", false),
    );
}

/// Every `rimz(x)` and `skill(rimz-x)` the built-in team text names reaches a seat, whether it
/// carries a `capabilities:` grant, a `skills:` list, both, or neither: a capability through its
/// grant or `skills:` list, and a skill alone through its non-empty `skills:` list, the reflect
/// text's only on a reflecting team, so a name added to the text fails here until `SeatEdits::edit`
/// adds it.
#[test]
fn a_capabilities_seat_is_granted_every_skill_the_built_in_team_text_names() {
    let named = |text: &str| {
        crate::config::prompt_references(text)
            .into_iter()
            .filter_map(|reference| match reference.kind {
                crate::config::PromptReferenceKind::Rimz => {
                    Some(format!("rimz-{}", reference.name))
                }
                crate::config::PromptReferenceKind::Skill
                    if reference.name.starts_with("rimz-") =>
                {
                    Some(reference.name.to_owned())
                }
                crate::config::PromptReferenceKind::Skill
                | crate::config::PromptReferenceKind::Subagent => None,
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let consensus = named(crate::harness::team_prompt::BUILT_IN_CONSENSUS);
    let reflect = named(crate::harness::team_prompt::SHIPPED_REFLECT);
    assert!(!consensus.is_empty() && !reflect.is_empty());
    let root = fixture();
    definition(
        root.path(),
        "agents/cap-both.md",
        "agent: claude\ncapabilities: [bash]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/cap-only.md",
        "agent: claude\ncapabilities: [bash]",
        "",
    );
    definition(
        root.path(),
        "agents/skills-only.md",
        "agent: claude\ntools: [Bash, Skill]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/skills-empty.md",
        "agent: claude\ntools: [Bash, Skill]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/neither.md",
        "agent: claude\ntools: [Bash, Skill]",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-only.md",
        "agent: claude\ntools: [Bash]\nmcps: [github]",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-empty.md",
        "agent: claude\ntools: [Bash]\nmcps: []",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-marked.md",
        "agent: claude\ntools: [Bash]\nmcps: ['rimz:deferred']",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-wild.md",
        "agent: claude\ntools: [Bash]\nmcps: ['*']",
        "",
    );
    definition(
        root.path(),
        "agents/cap-mcps.md",
        "agent: claude\ncapabilities: [bash]\nmcps: [github]",
        "",
    );
    let seats = |judged: &str| {
        format!(
            "  - agent: cap-both\n    role: lead\n    owns: [Plan, Implement]\n\
             \x20 - agent: cap-only\n    role: cap\n\
             \x20 - agent: skills-only\n    role: listed\n    owns: [{judged}]\n\
             \x20 - agent: skills-empty\n    role: empty\n\
             \x20 - agent: neither\n    role: open\n\
             \x20 - agent: mcps-only\n    role: mcp\n\
             \x20 - agent: mcps-empty\n    role: mcp-empty\n\
             \x20 - agent: mcps-marked\n    role: mcp-marked\n\
             \x20 - agent: mcps-wild\n    role: mcp-wild\n\
             \x20 - agent: cap-mcps\n    role: cap-mcp"
        )
    };
    let mut actual = Vec::new();
    for (stages, judged) in [
        (TEAM_STAGES.to_owned(), "Review"),
        (
            format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
            "Review, Reflect",
        ),
    ] {
        team_definition(root.path(), &stages, &seats(judged), "Pipeline.");
        let loaded = clean(root.path());
        for seat in ["probe.lead", "probe.listed"] {
            let granted = loaded.agent_profiles.0[seat]
                .tools
                .as_ref()
                .and_then(crate::agents::ToolSet::rimz)
                .into_iter()
                .flatten()
                .map(|entry| entry.name().to_owned());
            let listed = seat_skills(&loaded, seat)
                .unwrap()
                .into_iter()
                .filter(|name| name.starts_with("rimz-"));
            actual.push(
                granted
                    .chain(listed)
                    .collect::<std::collections::BTreeSet<_>>(),
            );
        }
        assert_eq!(
            loaded.agent_profiles.0["probe.cap"]
                .tools
                .as_ref()
                .and_then(crate::agents::ToolSet::rimz)
                .unwrap()
                .iter()
                .map(|entry| entry.name())
                .collect::<Vec<_>>(),
            ["rimz-message"]
        );
        assert_eq!(seat_skills(&loaded, "probe.cap"), None);
        // An empty `skills: []` seat gains `rimz-message`, and still does not gain `rimz-reflect`.
        assert_eq!(
            seat_skills(&loaded, "probe.empty"),
            Some(vec!["rimz-message".to_owned()])
        );
        // Neither `capabilities:` nor `skills:` stays open (`None`) and admits `rimz-message`.
        assert_eq!(seat_skills(&loaded, "probe.open"), None);
        assert!(crate::config::skill_is_callable(
            loaded.agent_profiles.0["probe.open"].skills.as_deref(),
            "rimz-message"
        ));
        let mcps = |seat: &str| {
            loaded.agent_profiles.0[seat]
                .mcps
                .as_ref()
                .map(|list| list.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        assert_eq!(
            mcps("probe.mcp"),
            Some(vec!["github".to_owned(), "rimz-message".to_owned()])
        );
        assert_eq!(
            mcps("probe.mcp-empty"),
            Some(vec!["rimz-message".to_owned()])
        );
        assert_eq!(
            mcps("probe.mcp-marked"),
            Some(vec!["rimz:deferred".to_owned()])
        );
        assert_eq!(mcps("probe.mcp-wild"), Some(vec!["*".to_owned()]));
        // `capabilities:` beside `mcps:` adds it to `capabilities:` only.
        assert_eq!(mcps("probe.cap-mcp"), Some(vec!["github".to_owned()]));
        assert_eq!(
            loaded.agent_profiles.0["probe.cap-mcp"]
                .tools
                .as_ref()
                .and_then(crate::agents::ToolSet::rimz)
                .unwrap()
                .iter()
                .map(|entry| entry.name())
                .collect::<Vec<_>>(),
            ["rimz-message"]
        );
    }
    let reflecting: std::collections::BTreeSet<_> = consensus.union(&reflect).cloned().collect();
    assert_eq!(
        actual,
        [consensus.clone(), consensus, reflecting.clone(), reflecting]
    );
}

/// The `rimz-message` a seat gains loads whether or not that skill is on disk or marked
/// user-only: a `capabilities:` grant adds it directly, and a `skills:` list marks it
/// seat-added (`seat_consensus_skill`) without a load-time disk lookup so launch settles it.
/// An author-written `rimz-message` in `skills:` keeps `seat_consensus_skill == false` and is
/// still refused when missing or marked user-only.
#[test]
fn a_seat_gained_rimz_message_loads_without_the_skill_on_disk() {
    let root = fixture();
    write(
        root.path(),
        "skills/work/SKILL.md",
        "---\ndescription: Work.\n---\nSkill.",
    );
    definition(
        root.path(),
        "agents/cap.md",
        "agent: claude\ncapabilities: [bash, read]",
        "",
    );
    definition(
        root.path(),
        "agents/cap-empty.md",
        "agent: claude\ncapabilities: [bash]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/listed.md",
        "agent: claude\ntools: [Bash, Skill]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/empty.md",
        "agent: claude\ntools: [Bash, Skill]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/codex-listed.md",
        "agent: codex\ntools: [Bash, Skill]\nskills: [work]",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: cap\n    role: lead\n    owns: [Plan, Implement]\n\
         \x20 - agent: cap-empty\n    role: mute\n\
         \x20 - agent: listed\n    role: judge\n    owns: [Review]\n\
         \x20 - agent: empty\n    role: scribe\n\
         \x20 - agent: codex-listed\n    role: scout",
        "Pipeline.",
    );
    let assert_loaded_seats = |loaded: &LoadedDefinitions| {
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert!(!loaded.teams.0.is_empty());
        for seat in ["probe.lead", "probe.mute"] {
            let grant = loaded.agent_profiles.0[seat]
                .tools
                .as_ref()
                .unwrap()
                .rimz()
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            assert_eq!(grant, ["rimz-message"], "{seat}");
            assert!(
                !loaded.agent_profiles.0[seat].seat_consensus_skill,
                "{seat}"
            );
        }
        for (seat, expected) in [
            ("probe.judge", vec!["work", "rimz-message"]),
            ("probe.scribe", vec!["rimz-message"]),
            ("probe.scout", vec!["work", "rimz-message"]),
        ] {
            assert_eq!(
                seat_skills(loaded, seat),
                Some(expected.into_iter().map(str::to_owned).collect()),
                "{seat}"
            );
            assert!(loaded.agent_profiles.0[seat].seat_consensus_skill, "{seat}");
        }
    };
    // Missing on disk: team loads cleanly; capabilities seats carry the grant and skills seats
    // mark the seat-added `rimz-message` for launch-time settlement without a disk lookup.
    // On-demand builds of a seat under another base keep the same post-policy skill and marker.
    let missing = load_checked(root.path());
    assert_loaded_seats(&missing);
    let rebuilt_judge = missing.agent_profiles.0["probe.judge"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(
                &missing.agent_profiles.0["codex-listed"],
            )),
            "codex",
            None,
        )
        .expect("seat built under codex-listed without rimz-message on disk must succeed");
    assert_eq!(rebuilt_judge.agent, "codex");
    assert_eq!(
        rebuilt_judge
            .skills
            .as_ref()
            .map(|skills| skills.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
        Some(vec!["work", "rimz-message"])
    );
    assert!(rebuilt_judge.seat_consensus_skill);

    // Marked user-only for Claude and Codex: team still loads cleanly with the seat marker.
    write(
        root.path(),
        "skills/rimz-message/SKILL.md",
        "---\ndescription: Message.\ndisable-model-invocation: true\n---\nSkill.",
    );
    write(
        root.path(),
        "skills/rimz-message/agents/openai.yaml",
        "policy:\n  allow_implicit_invocation: false\n",
    );
    assert_loaded_seats(&load_checked(root.path()));

    // Installed and model-callable: team loads with the same seat marker for launch settlement.
    write(
        root.path(),
        "skills/rimz-message/SKILL.md",
        "---\ndescription: Message.\n---\nSkill.",
    );
    std::fs::remove_file(root.path().join("skills/rimz-message/agents/openai.yaml")).unwrap();
    assert_loaded_seats(&load_checked(root.path()));

    // Author-written `skills: [rimz-message]` on a seat is still refused when user-only or
    // missing, and when callable carries no seat marker.
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: cap\n    role: lead\n    owns: [Plan, Implement]\n\
         \x20 - agent: listed\n    role: judge\n    owns: [Review]\n    skills: [rimz-message]",
        "Pipeline.",
    );
    let callable = load_checked(root.path());
    assert!(callable.errors.is_empty(), "{:?}", callable.errors);
    assert!(!callable.agent_profiles.0["probe.judge"].seat_consensus_skill);
    write(
        root.path(),
        "skills/rimz-message/SKILL.md",
        "---\ndescription: Message.\ndisable-model-invocation: true\n---\nSkill.",
    );
    let user_only = load_checked(root.path());
    assert!(
        user_only
            .errors
            .iter()
            .any(|error| error.path.ends_with("teams/probe.md")
                && error.message.contains("rimz-message")
                && error.message.contains("user-only")),
        "{:?}",
        user_only.errors
    );
    std::fs::remove_file(root.path().join("skills/rimz-message/SKILL.md")).unwrap();
    let missing = load_checked(root.path());
    assert!(
        missing
            .errors
            .iter()
            .any(|error| error.path.ends_with("teams/probe.md")
                && error.message.contains("rimz-message")
                && error.message.contains("missing")),
        "{:?}",
        missing.errors
    );
}

/// `profile` built under each kind a tier walk can try, as the loader used to keep them: each
/// tier-table kind under its first entry's model and each kind that runs every provider's models
/// under the definition's own, the kinds that refuse left out. A kind base is its own build.
fn renders(profile: &Profile) -> BTreeMap<String, Profile> {
    let Some(source) = &profile.definition else {
        return BTreeMap::from([(profile.agent.clone(), profile.clone())]);
    };
    let mut renders = BTreeMap::new();
    let candidates = source
        .tiers()
        .entries(crate::config::tiers::ModelTier::Intern)
        .filter_map(|(_, kind, model)| kind.map(|kind| (kind, Some(model))))
        .chain(
            crate::agents::known_kinds()
                .filter(|kind| crate::agents::runs_other_providers_models(kind))
                .map(|kind| (kind, source.written_model())),
        );
    for (kind, model) in candidates {
        if !renders.contains_key(kind)
            && let Ok(render) = source.build(None, kind, model)
        {
            renders.insert(kind.to_owned(), render);
        }
    }
    renders
}

/// Normalize fields that belong to the stored load wrapper rather than the resolved profile shape,
/// plus the fixture tempdir prefix in prompt origins, so a built row compares field-by-field
/// against a definition file loaded with `agent: X` written directly.
fn comparable_profile(mut profile: Profile, root: &Path) -> Profile {
    profile.definition = None;
    let strip = |source: PromptSource| match source {
        PromptSource::File(path) => {
            PromptSource::File(path.strip_prefix(root).unwrap_or(&path).to_path_buf())
        }
        PromptSource::Text { origin, text } => PromptSource::Text {
            origin: origin.strip_prefix(root).unwrap_or(&origin).to_path_buf(),
            text,
        },
    };
    profile.system_prompt_file = profile.system_prompt_file.map(strip);
    profile.append_system_prompt_files = profile
        .append_system_prompt_files
        .into_iter()
        .map(strip)
        .collect();
    profile
}

#[test]
fn build_matches_direct_inheritance_for_both_namespaces_seats_plus_lists_tiers_and_toml() {
    let base_root = fixture();
    let direct_root = fixture();
    for root in [base_root.path(), direct_root.path()] {
        for kind in ["antigravity", "opencode"] {
            write(
                root,
                &format!("agents/{kind}.md"),
                "---\ndescription: Foundation.\n---\nBase.",
            );
        }
        write(
            root,
            "agents/claude.md",
            "---\ndescription: Claude base.\ntools: [Bash, Skill]\nskills: [two]\n---\nClaude base.",
        );
        write(
            root,
            "agents/codex.md",
            "---\ndescription: Codex base.\nbudget: 9\nmodel: sol\n---\nCodex base.",
        );
        for skill in ["one", "two", "rimz-reflect"] {
            write(
                root,
                &format!("skills/{skill}/SKILL.md"),
                "---\ndescription: Skill.\n---\nBody.",
            );
        }
        write(root, "traits/craft_a.md", "Shared trait.");
        definition(
            root,
            "subagents/helper.md",
            "agent: codex\nmodel: astra\neffort: low\nsmart-compact: 200k\ntools: [Read, Bash]",
            "Helper craft.",
        );
        definition(
            root,
            "agents/astra.md",
            "agent: codex\nmodel: astra\neffort: low\nsmart-compact: 200k\nidle-compact: 150k\nsubagents: [helper]\ntools: [Read, Bash, Skill]\nskills: [two]",
            "Astra craft.",
        );
        definition(
            root,
            "agents/tiered.md",
            "tier: senior\nsmart-compact: 180k\ntools: [Read, Skill]",
            "Tiered craft.",
        );
        definition(
            root,
            "agents/x_lists.md",
            "agent: codex\nmodel: astra\ntools: [Read, Skill]\nskills: [two]",
            "Lists craft.",
        );
        definition(
            root,
            "agents/worker.md",
            "agent: claude\nmodel: opus\ntools: [Read, AskUserQuestion, Skill]\nskills: [one]",
            "Worker craft.",
        );
        definition(
            root,
            "agents/ranked.md",
            "tier: senior\ntools: [Read, Skill]",
            "Ranked craft.",
        );
        team_definition(
            root,
            &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
            "  - agent: worker\n    role: lead\n    owns: [Plan, Implement]\n    model: sonnet\n    effort: high\n    mode: auto\n  - agent: worker\n    role: judge\n    owns: [Review, Reflect]\n    tier: senior\n    effort: low",
            "Pipeline.",
        );
    }

    // Standalone definitions in `base_root` do not follow X; `direct_root` writes `agent: X`.
    definition(
        base_root.path(),
        "agents/leaf.md",
        "agent: claude\nmodel: opus\neffort: high\ntools: [Read, Bash, Skill]\ntraits: [craft_a]",
        "Leaf ${traits}",
    );
    definition(
        direct_root.path(),
        "agents/leaf.md",
        "agent: astra\neffort: high\ntools: [Read, Bash, Skill]\ntraits: [craft_a]",
        "Leaf ${traits}",
    );
    definition(
        base_root.path(),
        "subagents/advisor.md",
        "agent: antigravity\nmodel: neon\neffort: high\nfast: on\nisolation: scoped\ntools: [Read, Grep, Skill]",
        "Advisor craft.",
    );
    definition(
        direct_root.path(),
        "subagents/advisor.md",
        "agent: helper\neffort: high\nfast: on\nisolation: scoped\ntools: [Read, Grep, Skill]",
        "Advisor craft.",
    );
    definition(
        base_root.path(),
        "agents/plus_lists.md",
        "agent: claude\ntools: [+WebSearch]\nskills: [+one]",
        "Plus craft.",
    );
    definition(
        direct_root.path(),
        "agents/plus_lists.md",
        "agent: x_lists\ntools: [+WebSearch]\nskills: [+one]",
        "Plus craft.",
    );
    definition(
        base_root.path(),
        "agents/tier_leaf.md",
        "agent: claude\nmodel: sonnet\neffort: high\ntools: [Read, Skill]",
        "Tier leaf.",
    );
    definition(
        direct_root.path(),
        "agents/tier_leaf.md",
        "agent: tiered\neffort: high\ntools: [Read, Skill]",
        "Tier leaf.",
    );

    let base = load_checked(base_root.path());
    assert!(base.errors.is_empty(), "base errors: {:?}", base.errors);
    let direct = load_checked(direct_root.path());
    assert!(
        direct.errors.is_empty(),
        "direct errors: {:?}",
        direct.errors
    );

    // 1. Direct namespace: `leaf` under `astra`.
    let built_leaf = base.agent_profiles.0["leaf"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&base.agent_profiles.0["astra"])),
            "codex",
            None,
        )
        .expect("leaf under astra must succeed");
    assert_eq!(
        comparable_profile(built_leaf, base_root.path()),
        comparable_profile(direct.agent_profiles.0["leaf"].clone(), direct_root.path()),
    );

    // 2. Subagents namespace under subagent `helper`.
    let built_sub = base.subagent_profiles.0["advisor"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&base.subagent_profiles.0["helper"])),
            "codex",
            None,
        )
        .expect("advisor under helper must succeed");
    assert_eq!(
        comparable_profile(built_sub, base_root.path()),
        comparable_profile(
            direct.subagent_profiles.0["advisor"].clone(),
            direct_root.path()
        ),
    );

    // 3. Subagent built under direct `agents/astra.md`: strips `subagents` and `idle-compact`,
    // keeps `smart-compact` and advisor's own fields, composes `[astra, advisor]`.
    let advisor_under_astra = base.subagent_profiles.0["advisor"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&base.agent_profiles.0["astra"])),
            "codex",
            None,
        )
        .expect("advisor under astra must succeed");
    assert_eq!(advisor_under_astra.agent, "codex");
    assert_eq!(advisor_under_astra.model.as_deref(), Some("astra"));
    assert_eq!(advisor_under_astra.effort.as_deref(), Some("high"));
    assert_eq!(advisor_under_astra.fast, Some(crate::agents::Toggle::On));
    assert_eq!(
        advisor_under_astra.isolation,
        Some(crate::config::Isolation::Scoped)
    );
    assert_eq!(
        advisor_under_astra
            .tools
            .as_ref()
            .map(crate::agents::ToolSet::bases),
        Some(["Read".to_owned(), "Grep".to_owned(), "Skill".to_owned()].as_slice()),
    );
    assert!(advisor_under_astra.smart_compact.is_some());
    assert_eq!(advisor_under_astra.idle_compact, None);
    assert_eq!(advisor_under_astra.subagents, None);
    let craft_texts: Vec<&str> = advisor_under_astra
        .append_system_prompt_files
        .iter()
        .filter_map(|source| match source {
            PromptSource::Text { text, .. } => Some(text.as_str()),
            PromptSource::File(_) => None,
        })
        .collect();
    assert_eq!(craft_texts, ["Astra craft.", "Advisor craft."]);

    // 4. `+` lists re-merge against X's pre-base lists instead of L's old base.
    let built_plus = base.agent_profiles.0["plus_lists"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&base.agent_profiles.0["x_lists"])),
            "codex",
            None,
        )
        .expect("plus_lists under x_lists must succeed");
    assert_eq!(
        comparable_profile(built_plus, base_root.path()),
        comparable_profile(
            direct.agent_profiles.0["plus_lists"].clone(),
            direct_root.path()
        ),
    );

    // 5. Tier-carrying X clears L's concrete model; built on the kind and model its tier walk
    // chose, it matches the direct chain apart from the stamp, which the engine writes.
    let mut direct_tier = direct.agent_profiles.0["tier_leaf"].clone();
    direct_tier.model_tier = None;
    let built_tier = base.agent_profiles.0["tier_leaf"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&base.agent_profiles.0["tiered"])),
            &direct_tier.agent,
            direct_tier.model.as_deref(),
        )
        .expect("tier_leaf under tiered must succeed");
    assert_eq!(
        comparable_profile(built_tier, base_root.path()),
        comparable_profile(direct_tier, direct_root.path()),
    );

    // 6. Team seats: role overlay stays above X, while X's model replaces the role's model/tier.
    let built_lead = base.agent_profiles.0["probe.lead"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&base.agent_profiles.0["astra"])),
            "codex",
            None,
        )
        .expect("probe.lead under astra must succeed");
    assert_eq!(built_lead.agent, "codex");
    assert_eq!(built_lead.model.as_deref(), Some("astra"));
    assert_eq!(built_lead.effort.as_deref(), Some("high"));
    assert_eq!(built_lead.mode, Some(crate::agents::PermissionMode::Auto));
    assert!(built_lead.smart_compact.is_some());
    assert!(built_lead.tools.as_ref().unwrap().has("AskUserQuestion"));
    assert!(
        built_lead
            .skills
            .as_ref()
            .unwrap()
            .iter()
            .any(|skill| skill.as_str() == "rimz-reflect")
    );
    let lead_crafts: Vec<&str> = built_lead
        .append_system_prompt_files
        .iter()
        .filter_map(|source| match source {
            PromptSource::Text { text, .. } => Some(text.as_str()),
            PromptSource::File(_) => None,
        })
        .collect();
    assert_eq!(lead_crafts, ["Astra craft.", "Worker craft."]);

    let built_judge = base.agent_profiles.0["probe.judge"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&base.agent_profiles.0["astra"])),
            "codex",
            None,
        )
        .expect("probe.judge under astra must succeed");
    assert_eq!(built_judge.agent, "codex");
    assert_eq!(built_judge.model.as_deref(), Some("astra"));
    assert_eq!(built_judge.model_tier, None);
    assert_eq!(built_judge.effort.as_deref(), Some("low"));
    assert!(!built_judge.tools.as_ref().unwrap().has("AskUserQuestion"));

    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let judge_bare_codex = base.agent_profiles.0["probe.judge"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(codex_rt)), "codex", Some("astra"))
        .expect("probe.judge under bare codex must succeed");
    assert_eq!(judge_bare_codex.agent, "codex");
    assert_eq!(judge_bare_codex.model.as_deref(), Some("astra"));

    // 7. Bare runtime (kind-base X) and bare variant X add no Markdown layer.
    let from_runtime = base.agent_profiles.0["leaf"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(codex_rt)), "codex", Some("astra"))
        .expect("leaf under runtime + explicit model must succeed");
    assert_eq!(from_runtime.agent, "codex");
    assert_eq!(from_runtime.model.as_deref(), Some("astra"));

    // Bare/kind-base runtime X adds no layer, so `ranked` takes the codex base's budget.
    let ranked_under_runtime = base.agent_profiles.0["ranked"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(codex_rt)), "codex", Some("astra"))
        .expect("ranked under codex runtime must succeed");
    assert_eq!(ranked_under_runtime.agent, "codex");
    assert_eq!(ranked_under_runtime.model.as_deref(), Some("astra"));
    assert_eq!(ranked_under_runtime.budget.as_deref(), Some("9"));

    let mini_rt = crate::agents::find_runtime("opencode-mini").unwrap();
    let leaf_mini = base.agent_profiles.0["leaf"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(mini_rt)), "opencode-mini", None)
        .expect("leaf under opencode-mini must succeed");
    assert_eq!(leaf_mini.agent, "opencode");
    assert_eq!(
        leaf_mini.variant.map(|variant| variant.name),
        Some("opencode-mini")
    );
}

#[test]
fn build_engine_rules_model_keep_and_agent_tool_subagents() {
    let root = fixture();
    for kind in ["antigravity", "opencode"] {
        write(
            root.path(),
            &format!("agents/{kind}.md"),
            "---\ndescription: Foundation.\n---\nBase.",
        );
    }
    definition(
        root.path(),
        "subagents/helper.md",
        "agent: claude\ntools: [Read]",
        "Helper.",
    );
    definition(
        root.path(),
        "subagents/advisor.md",
        "agent: antigravity\nmodel: neon\neffort: high\ntools: [Read]",
        "Advisor.",
    );
    definition(
        root.path(),
        "subagents/explorer.md",
        "agent: claude\nmodel: sonnet\ntools: [Read]",
        "Explorer.",
    );
    definition(
        root.path(),
        "subagents/finder.md",
        "agent: codex\nmodel: sol\neffort: low\ntools: [Read]",
        "Finder.",
    );
    definition(
        root.path(),
        "agents/custom.md",
        "agent: codex\nmodel: custom-codex-model\ntools: [Read]",
        "Custom.",
    );
    definition(
        root.path(),
        "agents/opencode_opus.md",
        "agent: opencode\nmodel: opus\ntools: [Read]",
        "Opencode.",
    );
    definition(
        root.path(),
        "agents/codex_only.md",
        "agent: codex\nsmart-compact: 180k\ntools: [Read]",
        "Codex only.",
    );
    definition(
        root.path(),
        "agents/delegator.md",
        "agent: claude\ntools: [Agent, Read]",
        "Delegator.",
    );
    definition(
        root.path(),
        "agents/astra.md",
        "agent: codex\nmodel: astra\nsubagents: [helper]\ntools: [Read]",
        "Astra.",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let claude_rt = crate::agents::find_runtime("claude").unwrap();
    let opencode_rt = crate::agents::find_runtime("opencode").unwrap();

    // X writing no model/tier drops an incompatible model.
    let advisor_codex = loaded.subagent_profiles.0["advisor"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(codex_rt)), "codex", None)
        .unwrap();
    assert_eq!(advisor_codex.agent, "codex");
    assert_eq!(advisor_codex.model, None);
    assert_eq!(advisor_codex.effort.as_deref(), Some("high"));

    let advisor_codex_profile = loaded.subagent_profiles.0["advisor"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&loaded.agent_profiles.0["codex_only"])),
            "codex",
            None,
        )
        .unwrap();
    assert_eq!(advisor_codex_profile.agent, "codex");
    assert_eq!(advisor_codex_profile.model, None);
    assert!(advisor_codex_profile.smart_compact.is_some());

    // Multi-provider engine keeps the model.
    let explorer_oc = loaded.subagent_profiles.0["explorer"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(opencode_rt)), "opencode", None)
        .unwrap();
    assert_eq!(explorer_oc.agent, "opencode");
    assert_eq!(explorer_oc.model.as_deref(), Some("sonnet"));

    // Same kind keeps a custom model.
    let custom_same = loaded.agent_profiles.0["custom"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(codex_rt)), "codex", None)
        .unwrap();
    assert_eq!(custom_same.agent, "codex");
    assert_eq!(custom_same.model.as_deref(), Some("custom-codex-model"));

    // Model belonging to the final kind is kept even across a kind change.
    let oc_to_claude = loaded.agent_profiles.0["opencode_opus"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(claude_rt)), "claude", None)
        .unwrap();
    assert_eq!(oc_to_claude.agent, "claude");
    assert_eq!(oc_to_claude.model.as_deref(), Some("opus"));

    // `--model M` alone moves to M's kind unless L's kind keeps M.
    let finder_neon = loaded.subagent_profiles.0["finder"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(None, "antigravity", Some("neon"))
        .unwrap();
    assert_eq!(finder_neon.agent, "antigravity");
    assert_eq!(finder_neon.model.as_deref(), Some("neon"));
    assert_eq!(finder_neon.effort.as_deref(), Some("low"));

    let oc_neon = loaded.agent_profiles.0["opencode_opus"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(None, "opencode", Some("neon"))
        .unwrap();
    assert_eq!(oc_neon.agent, "opencode");
    assert_eq!(oc_neon.model.as_deref(), Some("neon"));

    // A chain listing the `Agent` tool skips X's `subagents:` list instead of failing.
    let delegator_astra = loaded.agent_profiles.0["delegator"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&loaded.agent_profiles.0["astra"])),
            "codex",
            None,
        )
        .expect("delegator under astra must drop X's subagents list");
    assert_eq!(delegator_astra.agent, "codex");
    assert_eq!(delegator_astra.model.as_deref(), Some("astra"));
    assert_eq!(delegator_astra.subagents, None);
}

#[test]
fn build_idempotence_ancestors_no_disk_read_equality_and_errors() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Profile>();
    assert_send_sync::<DefinitionSource>();
    assert_send_sync::<crate::config::MachineConfig>();

    let root = fixture();
    write(
        root.path(),
        "skills/manual_codex/SKILL.md",
        "---\ndescription: Manual on codex.\n---\nBody.",
    );
    write(
        root.path(),
        "skills/manual_codex/agents/openai.yaml",
        "policy:\n  allow_implicit_invocation: false\n",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "agent: claude\nmodel: sonnet\neffort: low\ntools: [Read]",
        "Parent craft.",
    );
    definition(
        root.path(),
        "agents/child.md",
        "agent: parent\nmodel: opus\neffort: high",
        "Child craft.",
    );
    definition(
        root.path(),
        "agents/astra.md",
        "agent: codex\nmodel: astra\ntools: [Read]",
        "Astra craft.",
    );
    definition(root.path(), "agents/no_tools.md", "agent: pi", "Pi craft.");
    definition(
        root.path(),
        "agents/with_manual_skill.md",
        "agent: claude\ntools: [Skill, Read]\nskills: [manual_codex]",
        "Skill craft.",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - agent: parent\n    role: lead\n    owns: [Plan, Implement]\n  - agent: parent\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );

    let cfg_path = root.path().join("config.toml");
    let cfg_a = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    let cfg_b = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    assert_eq!(cfg_a, cfg_b);

    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    // Non-Markdown rows carry no definition to build.
    assert!(loaded.agent_profiles.0["codex"].definition.is_none());
    assert!(agent::empty_profile("claude").definition.is_none());

    // Errors are returned cleanly and are safe to ask again.
    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let amp_rt = crate::agents::find_runtime("amp").unwrap();
    for (label, call, needle) in [
        (
            "missing required tools",
            loaded.agent_profiles.0["no_tools"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(BuildBase::Runtime(codex_rt)), "codex", None),
            "lists neither",
        ),
        (
            "skill policy",
            loaded.agent_profiles.0["with_manual_skill"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(BuildBase::Runtime(codex_rt)), "codex", None),
            "user-only for codex",
        ),
        (
            "no system prompt on definition",
            loaded.agent_profiles.0["parent"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(BuildBase::Runtime(amp_rt)), "amp", None),
            "takes no system prompt",
        ),
        (
            "no system prompt on seat",
            loaded.agent_profiles.0["probe.lead"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(BuildBase::Runtime(amp_rt)), "amp", None),
            "takes no system prompt",
        ),
        (
            "model incompatible with X",
            loaded.agent_profiles.0["parent"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(
                    Some(BuildBase::Profile(&loaded.agent_profiles.0["astra"])),
                    "codex",
                    Some("opus"),
                ),
            "runs on 'codex' but model 'opus' runs on 'claude'",
        ),
    ] {
        let err = call.expect_err(label);
        assert!(
            err.message.contains(needle),
            "{label}: expected {needle:?} in {:?}",
            err.message
        );
    }
    // Ask a failing build a second time to prove it does not poison or change.
    let repeat_err = loaded.agent_profiles.0["no_tools"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(codex_rt)), "codex", None)
        .unwrap_err();
    assert!(
        repeat_err.message.contains("lists neither"),
        "{:?}",
        repeat_err.message
    );

    // Config equality ignores build memos and retained skill caches.
    let _ = cfg_a.agents.profiles.0["child"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&cfg_a.agents.profiles.0["astra"])),
            "codex",
            None,
        )
        .unwrap();
    let _ = cfg_a.agents.profiles.0["parent"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(None, "antigravity", Some("neon"));
    assert_eq!(
        cfg_a, cfg_b,
        "two config loads must compare equal after one serves builds"
    );

    // Delete the fixture directory and prove in-memory builds read no disk.
    drop(root);
    TEXT_READS.with(|reads| reads.borrow_mut().clear());

    // Idempotence: a row built under X asked for X again returns itself without duplicating crafts.
    let once = loaded.agent_profiles.0["child"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&loaded.agent_profiles.0["astra"])),
            "codex",
            None,
        )
        .unwrap();
    let twice = once
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&loaded.agent_profiles.0["astra"])),
            "codex",
            None,
        )
        .unwrap();
    assert_eq!(once, twice);
    assert_eq!(once.append_system_prompt_files.len(), 3);

    // A build under a bare or kind-base runtime base gives the same render on every call.
    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let under_rt = loaded.agent_profiles.0["child"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Runtime(codex_rt)), "codex", None)
        .unwrap();
    assert_eq!(
        under_rt
            .definition
            .as_ref()
            .expect("definition-backed row")
            .build(Some(BuildBase::Runtime(codex_rt)), "codex", None)
            .unwrap(),
        under_rt
    );

    // Self keeps the definition's engine and crafts; an ancestor X applies its own engine while
    // keeping non-engine fields and crafts once.
    let under_self = loaded.agent_profiles.0["child"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&loaded.agent_profiles.0["child"])),
            &loaded.agent_profiles.0["child"].agent,
            None,
        )
        .unwrap();
    assert_eq!(under_self.agent, loaded.agent_profiles.0["child"].agent);
    assert_eq!(under_self.model, loaded.agent_profiles.0["child"].model);
    assert_eq!(under_self.effort, loaded.agent_profiles.0["child"].effort);
    assert_eq!(
        under_self.append_system_prompt_files,
        loaded.agent_profiles.0["child"].append_system_prompt_files
    );

    let under_ancestor = loaded.agent_profiles.0["child"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(
            Some(BuildBase::Profile(&loaded.agent_profiles.0["parent"])),
            "claude",
            None,
        )
        .unwrap();
    assert_eq!(under_ancestor.agent, "claude");
    assert_eq!(under_ancestor.model.as_deref(), Some("sonnet"));
    assert_eq!(under_ancestor.effort.as_deref(), Some("high"));
    assert_eq!(
        under_ancestor.append_system_prompt_files,
        loaded.agent_profiles.0["child"].append_system_prompt_files
    );

    TEXT_READS.with(|reads| {
        assert!(
            reads.borrow().is_empty(),
            "post-load builds must read no disk: {:?}",
            *reads.borrow()
        );
    });
}

#[test]
fn subagent_files_follow_agents_parents_and_drop_direct_only_fields() {
    let home = fixture();
    definition(home.path(), "subagents/general.md", "agent: pi", "");
    let pack = linked_pack(home.path(), "crew");
    write(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\nkeep-warm: 2h\n---\nClaude house.",
    );
    write(
        home.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\n---\nCodex house.",
    );
    definition(
        pack.path(),
        "agents/senior.md",
        "agent: claude\nmodel: opus\neffort: high\nfast: on\nsmart-compact: 50%\n\
         idle-compact: 150k\nkeep-warm: 2h\nsubagents: [general]\ntools: [Bash, Read]",
        "Pack senior craft.",
    );
    definition(
        home.path(),
        "agents/senior.md",
        "agent: claude\nmodel: sonnet\neffort: medium\nfast: on\nsmart-compact: 60%\n\
         idle-compact: 200k\nkeep-warm: 3h\nsubagents: [general]\ntools: [Read, Grep]",
        "Home senior craft.",
    );
    definition(
        home.path(),
        "subagents/shared.md",
        "agent: claude\nmodel: sonnet\neffort: low\ntools: [Read]",
        "Subagent shared craft.",
    );
    definition(
        pack.path(),
        "agents/shared.md",
        "agent: claude\nmodel: opus\neffort: high\ntools: [Bash]",
        "Pack agent shared craft.",
    );
    definition(
        home.path(),
        "subagents/child_bare.md",
        "agent: senior\ntimeout: 30m",
        "Bare child craft.",
    );
    definition(
        home.path(),
        "subagents/child_pack.md",
        "agent: crew:senior",
        "Pack child craft.",
    );
    definition(
        home.path(),
        "subagents/child_retarget.md",
        "agent: senior\nmodel: astra",
        "Retarget craft.",
    );
    definition(
        home.path(),
        "subagents/child_own_first.md",
        "agent: shared",
        "",
    );
    definition(
        home.path(),
        "subagents/child_pack_shared.md",
        "agent: crew:shared",
        "",
    );
    definition(
        home.path(),
        "subagents/child_grand.md",
        "agent: child_bare",
        "Grandchild craft.",
    );

    let loaded = clean(home.path());
    assert!(
        !loaded.subagent_profiles.0.contains_key("senior"),
        "direct parent must never appear in subagents table"
    );
    assert!(
        !loaded
            .subagent_profiles
            .0
            .keys()
            .any(|name| name.contains(':')),
        "qualified parent must never appear in subagents table"
    );

    let bare = &loaded.subagent_profiles.0["child_bare"];
    assert_eq!(bare.agent, "claude");
    assert_eq!(bare.model.as_deref(), Some("sonnet"));
    assert_eq!(bare.effort.as_deref(), Some("medium"));
    assert_eq!(bare.fast, Some(crate::agents::Toggle::On));
    assert_eq!(
        bare.smart_compact,
        Some(crate::config::FlipCompact::Threshold(
            crate::store::message::AutoCompact::Percent(60)
        ))
    );
    assert_eq!(bare.idle_compact, None);
    assert_eq!(bare.keep_warm, None);
    assert_eq!(bare.subagents, None);
    assert_eq!(
        bare.tools.as_ref().map(crate::agents::ToolSet::bases),
        Some(["Read".to_owned(), "Grep".to_owned()].as_slice())
    );
    assert_eq!(bare.timeout, Some(std::time::Duration::from_secs(1800)));
    let bare_crafts: Vec<_> = bare
        .append_system_prompt_files
        .iter()
        .map(|src| match src {
            crate::config::PromptSource::Text { text, .. } => text.as_str(),
            crate::config::PromptSource::File(_) => "<file>",
        })
        .collect();
    assert_eq!(bare_crafts, vec!["Home senior craft.", "Bare child craft."]);

    let pack_child = &loaded.subagent_profiles.0["child_pack"];
    assert_eq!(pack_child.model.as_deref(), Some("opus"));
    assert_eq!(pack_child.effort.as_deref(), Some("high"));
    assert_eq!(pack_child.idle_compact, None);
    assert_eq!(pack_child.keep_warm, None);
    assert_eq!(pack_child.subagents, None);
    let pack_crafts: Vec<_> = pack_child
        .append_system_prompt_files
        .iter()
        .map(|src| match src {
            crate::config::PromptSource::Text { text, .. } => text.as_str(),
            crate::config::PromptSource::File(_) => "<file>",
        })
        .collect();
    assert_eq!(pack_crafts, vec!["Pack senior craft.", "Pack child craft."]);

    let retarget = &loaded.subagent_profiles.0["child_retarget"];
    assert_eq!(retarget.agent, "codex");
    assert_eq!(retarget.model.as_deref(), Some("astra"));
    assert_eq!(retarget.effort.as_deref(), Some("medium"));
    assert_eq!(retarget.idle_compact, None);
    assert_eq!(retarget.keep_warm, None);
    assert_eq!(retarget.subagents, None);

    // Own tree wins on bare name; qualified name still reaches pack's agents/.
    assert_eq!(
        loaded.subagent_profiles.0["child_own_first"]
            .effort
            .as_deref(),
        Some("low")
    );
    assert_eq!(
        loaded.subagent_profiles.0["child_pack_shared"]
            .effort
            .as_deref(),
        Some("high")
    );

    let grand = &loaded.subagent_profiles.0["child_grand"];
    assert_eq!(grand.effort.as_deref(), Some("medium"));
    assert_eq!(grand.idle_compact, None);
    assert_eq!(grand.keep_warm, None);
    assert_eq!(grand.subagents, None);
    assert_eq!(grand.append_system_prompt_files.len(), 3);
}

#[test]
fn subagent_following_failed_agent_parent_reports_once_and_ignores_parent_subagents_list() {
    let home = fixture();
    let pack = linked_pack(home.path(), "crew");
    write(
        home.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\n---\nClaude house.",
    );
    // Parent fails only on its own `subagents:` list (unknown child, and Agent-tool conflict).
    definition(
        home.path(),
        "agents/bad_subagents.md",
        "agent: claude\nmodel: opus\neffort: high\ntools: [Bash]\nsubagents: [nonexistent]",
        "Bad subagents parent.",
    );
    definition(
        home.path(),
        "agents/agent_conflict.md",
        "agent: claude\ntools: [Agent, Bash]\nsubagents: [general]",
        "Agent conflict parent.",
    );
    // Parent and child referencing each other via `subagents:` and `agent:`.
    definition(
        home.path(),
        "agents/delegator.md",
        "agent: claude\ntools: [Bash]\nsubagents: [child_of_delegator]",
        "Delegator parent.",
    );
    definition(
        home.path(),
        "subagents/child_of_bad_subagents.md",
        "agent: bad_subagents",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_conflict.md",
        "agent: agent_conflict",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_delegator.md",
        "agent: delegator",
        "",
    );
    // Parents failing for non-`subagents:` reasons.
    definition(
        home.path(),
        "agents/broken_bare.md",
        "agent: claude\ntools: [Bash]\nbudget: not-a-number",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_broken_bare.md",
        "agent: broken_bare",
        "",
    );
    // Overridden pack agent parent that fails on a non-`subagents:` reason.
    definition(
        pack.path(),
        "agents/pack_broken.md",
        "agent: claude\ntools: [Bash]\nbudget: not-a-number",
        "",
    );
    definition(
        home.path(),
        "agents/pack_broken.md",
        "agent: claude\ntools: [Bash]",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_pack_broken.md",
        "agent: crew:pack_broken",
        "",
    );
    // Agents file still cannot follow a subagent.
    definition(
        home.path(),
        "agents/cannot_follow_child.md",
        "agent: child_of_delegator",
        "",
    );

    let loaded = load_checked(home.path());
    assert!(
        loaded
            .subagent_profiles
            .0
            .contains_key("child_of_bad_subagents"),
        "child must load when parent fails only on subagents: {:?}",
        loaded.errors
    );
    assert!(
        loaded.subagent_profiles.0.contains_key("child_of_conflict"),
        "child must load when parent fails only on Agent+subagents: {:?}",
        loaded.errors
    );
    assert!(
        loaded
            .subagent_profiles
            .0
            .contains_key("child_of_delegator")
            && loaded.agent_profiles.0.contains_key("delegator"),
        "parent listing its own inheriting child must both load: {:?}",
        loaded.errors
    );
    assert!(!loaded.agent_profiles.0.contains_key("bad_subagents"));
    assert!(!loaded.agent_profiles.0.contains_key("agent_conflict"));

    assert!(
        !loaded
            .subagent_profiles
            .0
            .contains_key("child_of_broken_bare")
    );
    assert!(
        !loaded
            .subagent_profiles
            .0
            .contains_key("child_of_pack_broken")
    );
    assert!(!loaded.agent_profiles.0.contains_key("cannot_follow_child"));

    let count_for = |suffix: &str| {
        loaded
            .errors
            .iter()
            .filter(|err| err.path.ends_with(suffix))
            .collect::<Vec<_>>()
    };
    let bare_parent_errs = count_for("agents/broken_bare.md");
    assert_eq!(
        bare_parent_errs.len(),
        1,
        "failed agents parent must be reported once: {:?}",
        loaded.errors
    );
    let bare_child_errs = count_for("subagents/child_of_broken_bare.md");
    assert_eq!(bare_child_errs.len(), 1, "{:?}", loaded.errors);
    assert!(
        bare_child_errs[0]
            .message
            .contains("follows `broken_bare`, which failed to load"),
        "{}",
        bare_child_errs[0].message
    );
    let pack_child_errs = count_for("subagents/child_of_pack_broken.md");
    assert_eq!(pack_child_errs.len(), 1, "{:?}", loaded.errors);
    assert!(
        pack_child_errs[0]
            .message
            .contains("follows `crew:pack_broken`, which failed to load"),
        "{}",
        pack_child_errs[0].message
    );
    let agent_follows_sub = count_for("agents/cannot_follow_child.md");
    assert_eq!(agent_follows_sub.len(), 1, "{:?}", loaded.errors);
    assert!(
        agent_follows_sub[0]
            .message
            .contains("rimz resolves `agent:` within agents"),
        "{}",
        agent_follows_sub[0].message
    );
}

#[test]
fn precomputed_renders_preserve_models_for_multi_provider_and_native_kinds() {
    let root = fixture();
    let tiers: crate::config::tiers::TierConfig = toml::from_str(
        "intern = ['haiku', 'mini']\njunior = ['sonnet', 'sol']\n\
         senior = ['opus', 'astra']\nprincipal = []\n",
    )
    .unwrap();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\nmodel: sonnet\ntools: [Read]\n---\nClaude base.",
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\n---\nCodex base.",
    );
    write(
        root.path(),
        "agents/opencode.md",
        "---\ndescription: Opencode base\nmodel: openrouter/foo\n---\nOpencode base.",
    );
    definition(
        root.path(),
        "agents/tiered.md",
        "agent: claude\ntier: junior\ntools: [Read]",
        "Tiered.",
    );
    definition(
        root.path(),
        "agents/modeled.md",
        "agent: claude\nmodel: opus\ntools: [Read]",
        "Modeled.",
    );
    definition(
        root.path(),
        "agents/inherited.md",
        "agent: modeled\ntools: [Read]",
        "Inherited.",
    );
    definition(
        root.path(),
        "agents/base_model.md",
        "agent: claude\ntools: [Read]",
        "Base model.",
    );
    definition(
        root.path(),
        "agents/multi.md",
        "agent: opencode\nmodel: opus\ntools: [Read]",
        "Multi.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &tiers,
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    for (name, expected_opencode_model, expected_claude_model) in [
        ("tiered", None, Some("haiku")),
        ("modeled", Some("opus"), Some("haiku")),
        ("inherited", Some("opus"), Some("haiku")),
        ("base_model", Some("openrouter/foo"), Some("haiku")),
        ("multi", Some("opus"), Some("haiku")),
    ] {
        let renders = renders(&loaded.agent_profiles.0[name]);
        assert_eq!(
            renders["opencode"].model.as_deref(),
            expected_opencode_model,
            "{name} opencode render"
        );
        assert_eq!(
            renders["claude"].model.as_deref(),
            expected_claude_model,
            "{name} claude render"
        );
    }
}

#[test]
fn build_ancestor_matches_engine_only_profile_and_dedupes_plus_lists_and_crafts() {
    let root = fixture();
    for skill in ["base_skill", "alpha", "beta"] {
        write(
            root.path(),
            &format!("skills/{skill}/SKILL.md"),
            "---\ndescription: Skill.\n---\nBody.",
        );
    }
    definition(
        root.path(),
        "agents/codex.md",
        "tools: [Skill, Write]\nskills: [base_skill]",
        "Codex base.",
    );
    definition(
        root.path(),
        "agents/claude.md",
        "tools: [Skill, Write]\nskills: [base_skill]",
        "Claude base.",
    );
    definition(
        root.path(),
        "agents/psol.md",
        "agent: codex\nmodel: sol\neffort: low\ntools: [+Bash(a), +Read, +Bash(b)]\nskills: [+alpha]",
        "Psol craft.",
    );
    definition(
        root.path(),
        "agents/e_only.md",
        "agent: codex\nmodel: sol",
        "",
    );
    definition(
        root.path(),
        "agents/reviewer.md",
        "agent: psol\nmodel: opus\neffort: high\ntools: [+Grep]\nskills: [+beta]",
        "Reviewer craft.",
    );

    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let reviewer = &loaded.agent_profiles.0["reviewer"];
    let psol = &loaded.agent_profiles.0["psol"];
    let e_only = &loaded.agent_profiles.0["e_only"];
    assert_eq!(reviewer.agent, "claude");
    assert_eq!(reviewer.model.as_deref(), Some("opus"));

    let under_psol = reviewer
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Profile(psol)), "codex", None)
        .expect("build under ancestor");
    let under_e = reviewer
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(BuildBase::Profile(e_only)), "codex", None)
        .expect("build under engine-only profile");

    let strip_def = |mut profile: Profile| {
        profile.definition = None;
        profile
    };
    assert_eq!(strip_def(under_psol.clone()), strip_def(under_e));
    assert_eq!(under_psol.agent, "codex");
    assert_eq!(under_psol.model.as_deref(), Some("sol"));
    assert_eq!(under_psol.effort.as_deref(), Some("high"));
    let tools = under_psol.tools.as_ref().expect("tools");
    assert_eq!(
        tools.bases(),
        &["Skill", "Write", "Bash", "Read", "Grep"],
        "expected each tool once in order: {tools:?}"
    );
    let skills = under_psol.skills.as_ref().expect("skills");
    for expected in ["base_skill", "alpha", "beta"] {
        assert_eq!(
            skills.iter().filter(|s| s.as_str() == expected).count(),
            1,
            "expected {expected} once in {skills:?}"
        );
    }
    let craft_origins: Vec<_> = under_psol
        .append_system_prompt_files
        .iter()
        .map(|src| src.origin().to_path_buf())
        .collect();
    assert_eq!(craft_origins.len(), 2, "{craft_origins:?}");
    assert!(craft_origins[0].ends_with("agents/psol.md"));
    assert!(craft_origins[1].ends_with("agents/reviewer.md"));
}

#[test]
fn shadowed_qualified_foreign_parent_failure_is_reported_once() {
    let root = fixture();
    let pack = tempfile::tempdir().unwrap();
    std::fs::write(
        pack.path().join("rimz-packs.toml"),
        "[[pack]]\nname = 'one'\ndescription = 'Pack'\npath = '.'\n",
    )
    .unwrap();
    definition(
        pack.path(),
        "agents/parent.md",
        "agent: claude\ntools: [Skill]\nskills: [absent]",
        "Broken pack parent.",
    );
    crate::packs::install(root.path(), pack.path()).unwrap();
    // Home shadows the bare `parent` name so `one:parent` is only reachable qualified.
    definition(
        root.path(),
        "agents/parent.md",
        "agent: claude\ntools: [Read]",
        "Working home parent.",
    );
    definition(
        root.path(),
        "agents/direct_child.md",
        "agent: one:parent",
        "Direct child.",
    );
    definition(
        root.path(),
        "subagents/sub_child.md",
        "agent: one:parent",
        "Subagent child.",
    );

    let loaded = load_checked(root.path());
    let pack_parent = crate::packs::resolve(root.path()).packs[0]
        .root
        .join("agents/parent.md");
    let count = loaded
        .errors
        .iter()
        .filter(|err| err.path == pack_parent)
        .count();
    assert_eq!(
        count, 1,
        "expected pack parent error once: {:?}",
        loaded.errors
    );
}

#[test]
fn machine_config_retains_load_contexts_with_kind_bases_only() {
    assert!(
        crate::config::MachineConfig::default()
            .definition_contexts
            .is_none()
    );

    let root = fixture();
    let cfg_path = root.path().join("config.toml");
    let first = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    let second = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    assert_eq!(first, second);
    let contexts = first
        .definition_contexts
        .as_ref()
        .expect("machine load retains definition load contexts");
    assert!(contexts.agents.shared.bases.contains_key("claude"));
    assert!(contexts.agents.subagents.is_some());
    assert!(contexts.subagents.subagents.is_none());
}

fn resolve_synthetic_agents(
    home: &Path,
    rows: Vec<(&str, AgentFrontmatter, TomlExtras)>,
) -> LoadedDefinitions {
    resolve_synthetic_rows(home, rows, |name| {
        home.join(format!("synthetic/{name}.toml"))
    })
}

/// [`resolve_synthetic_agents`] with each row read from `path(name)`.
fn resolve_synthetic_rows(
    home: &Path,
    rows: Vec<(&str, AgentFrontmatter, TomlExtras)>,
    path: impl Fn(&str) -> PathBuf,
) -> LoadedDefinitions {
    definition(
        home,
        "agents/claude.md",
        "capabilities: [read, write, bash]",
        "Claude foundation.",
    );
    let base_loaded = load_checked(home);
    let contexts = base_loaded
        .contexts
        .expect("machine load retains load contexts");
    let mut tree = Namespace::default();
    for (name, frontmatter, extras) in rows {
        tree.definitions.insert(
            name.to_owned(),
            Definition {
                path: path(name),
                pack: None,
                workflow: None,
                body: String::new(),
                frontmatter,
                extras,
            },
        );
    }
    let foreign = Namespace::default();
    let traits = BTreeMap::new();
    let scope = LoadScope {
        context: &contexts.agents,
        traits: &traits,
    };
    let mut loaded = LoadedDefinitions::default();
    agent::resolve_namespace(
        agent::Resolver::new(scope, "agents", [&tree, &foreign]),
        &mut loaded,
    );
    loaded
}

/// Two rows of one TOML file are two members of a chain, so a child row names the file its parent
/// row's list is in, not a file below it.
#[test]
fn a_parent_row_of_the_same_toml_file_holds_its_own_list() {
    let root = fixture();
    let config = root.path().join("project/config.toml");
    let mut parent = synthetic_fm("claude", None);
    parent.tools = Some(vec!["Bash".to_owned(), "Agent".to_owned()]);
    let child = synthetic_fm("parent", None);
    let loaded = resolve_synthetic_rows(
        root.path(),
        vec![
            ("parent", parent, TomlExtras::default()),
            ("child", child, TomlExtras::default()),
        ],
        |_| config.clone(),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let config = config.display();
    assert_eq!(
        loaded.agent_profiles.0["child"]
            .native_wins(true)
            .into_iter()
            .map(|win| win.message)
            .collect::<Vec<_>>(),
        [format!(
            "{config} lists `Agent` in `tools:` and gets `rimz-subagents` from RimZ's \
             default (no `mcps`); using native delegation. To delegate through RimZ instead, \
             remove `Agent` from `tools:` in {config} (`tools: [Bash, Agent]` \
             becomes `tools: [Bash]`)"
        )]
    );
}

/// An `--agent` override's `subagents` give way where the leaf names the `Agent` tool, so the
/// build keeps the leaf's own; a leaf without it takes the override's.
#[test]
fn override_subagents_yield_to_a_named_agent_tool() {
    let root = fixture();
    definition(
        root.path(),
        "agents/leaf.md",
        "agent: claude\ntools: [Read, Agent]",
        "Leaf.",
    );
    definition(
        root.path(),
        "agents/plain.md",
        "agent: claude\ntools: [Read]",
        "Plain.",
    );
    definition(
        root.path(),
        "agents/over.md",
        "agent: claude\ntools: [Read]\nsubagents: []",
        "Override.",
    );
    let loaded = clean(root.path());
    let over = &loaded.agent_profiles.0["over"];
    let built = |leaf: &str| {
        loaded.agent_profiles.0[leaf]
            .definition
            .as_ref()
            .unwrap()
            .build(Some(BuildBase::Profile(over)), "claude", None)
            .unwrap_or_else(|error| panic!("{leaf} under over: {}", error.message))
            .subagents
    };
    assert_eq!([built("leaf"), built("plain")], [None, Some(Vec::new())]);
}

fn synthetic_fm(agent: &str, model: Option<&str>) -> AgentFrontmatter {
    let mut fm = AgentFrontmatter::default();
    fm.agent = Some(agent.to_owned());
    fm.description = Some("Synthetic row.".to_owned());
    fm.model = model.map(str::to_owned);
    fm
}

#[test]
fn toml_extras_system_prompt_file_and_append_order_through_chain_and_override() {
    let root = fixture();
    let p_base = PromptSource::File(root.path().join("p-base.md"));
    let c_base = PromptSource::File(root.path().join("c-base.md"));
    let x_base = PromptSource::File(root.path().join("x-base.md"));
    let p_app = PromptSource::File(root.path().join("p-app.md"));
    let c_app = PromptSource::File(root.path().join("c-app.md"));
    let l_app = PromptSource::File(root.path().join("l-app.md"));
    let x_app = PromptSource::File(root.path().join("x-app.md"));

    let loaded = resolve_synthetic_agents(
        root.path(),
        vec![
            (
                "parent",
                synthetic_fm("claude", None),
                TomlExtras {
                    system_prompt_file: Some(p_base.clone()),
                    append_system_prompt_files: vec![p_app.clone()],
                    args: None,
                },
            ),
            (
                "child",
                synthetic_fm("parent", None),
                TomlExtras {
                    system_prompt_file: None,
                    append_system_prompt_files: vec![c_app.clone()],
                    args: None,
                },
            ),
            (
                "child_override",
                synthetic_fm("parent", None),
                TomlExtras {
                    system_prompt_file: Some(c_base.clone()),
                    append_system_prompt_files: Vec::new(),
                    args: None,
                },
            ),
            (
                "plain",
                synthetic_fm("claude", None),
                TomlExtras {
                    system_prompt_file: None,
                    append_system_prompt_files: vec![l_app.clone()],
                    args: None,
                },
            ),
            (
                "over",
                synthetic_fm("claude", None),
                TomlExtras {
                    system_prompt_file: Some(x_base.clone()),
                    append_system_prompt_files: vec![x_app.clone()],
                    args: None,
                },
            ),
        ],
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    let child = &loaded.agent_profiles.0["child"];
    assert_eq!(child.system_prompt_file.as_ref(), Some(&p_base));
    assert_eq!(
        child.append_system_prompt_files,
        vec![p_app.clone(), c_app.clone()]
    );

    let child_override = &loaded.agent_profiles.0["child_override"];
    assert_eq!(child_override.system_prompt_file.as_ref(), Some(&c_base));
    assert_eq!(
        child_override.append_system_prompt_files,
        vec![p_app.clone()]
    );

    let over = &loaded.agent_profiles.0["over"];
    let child_under_x = child
        .definition
        .as_ref()
        .unwrap()
        .build(Some(BuildBase::Profile(over)), "claude", None)
        .unwrap();
    assert_eq!(child_under_x.system_prompt_file.as_ref(), Some(&p_base));
    assert_eq!(
        child_under_x.append_system_prompt_files,
        vec![x_app.clone(), p_app, c_app]
    );

    let plain = &loaded.agent_profiles.0["plain"];
    let plain_under_x = plain
        .definition
        .as_ref()
        .unwrap()
        .build(Some(BuildBase::Profile(over)), "claude", None)
        .unwrap();
    assert_eq!(plain_under_x.system_prompt_file.as_ref(), Some(&x_base));
    assert_eq!(plain_under_x.append_system_prompt_files, vec![x_app, l_app]);
}

#[test]
fn toml_extras_prompt_files_refused_on_promptless_provider() {
    let root = fixture();
    let loaded = resolve_synthetic_agents(
        root.path(),
        vec![
            (
                "amp_base",
                synthetic_fm("amp", None),
                TomlExtras {
                    system_prompt_file: Some(PromptSource::File(root.path().join("base.md"))),
                    append_system_prompt_files: Vec::new(),
                    args: None,
                },
            ),
            (
                "amp_append",
                synthetic_fm("amp", None),
                TomlExtras {
                    system_prompt_file: None,
                    append_system_prompt_files: vec![PromptSource::File(
                        root.path().join("append.md"),
                    )],
                    args: None,
                },
            ),
            (
                "claude_prompt",
                synthetic_fm("claude", None),
                TomlExtras {
                    system_prompt_file: Some(PromptSource::File(root.path().join("base.md"))),
                    append_system_prompt_files: Vec::new(),
                    args: None,
                },
            ),
        ],
    );
    assert!(
        loaded.failed.contains_key("amp_base"),
        "{:?}",
        loaded.errors
    );
    assert!(
        loaded.failed.contains_key("amp_append"),
        "{:?}",
        loaded.errors
    );
    assert!(
        loaded
            .errors
            .iter()
            .filter(|err| err.message.contains("takes no system prompt"))
            .count()
            == 2,
        "{:?}",
        loaded.errors
    );
    assert!(loaded.agent_profiles.0.contains_key("claude_prompt"));
    let claude_prompt = &loaded.agent_profiles.0["claude_prompt"];
    let err = claude_prompt
        .definition
        .as_ref()
        .unwrap()
        .build(None, "amp", None)
        .unwrap_err();
    assert!(
        err.message.contains("takes no system prompt"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn toml_extras_args_kept_only_when_row_kind_matches_final_kind() {
    let root = fixture();
    definition(
        root.path(),
        "agents/codex.md",
        "capabilities: [read, write, bash]",
        "Codex foundation.",
    );
    let loaded = resolve_synthetic_agents(
        root.path(),
        vec![
            (
                "claude_row",
                synthetic_fm("claude", None),
                TomlExtras {
                    system_prompt_file: None,
                    append_system_prompt_files: Vec::new(),
                    args: Some("--claude-flag".to_owned()),
                },
            ),
            (
                "child_codex",
                synthetic_fm("claude_row", Some("sol")),
                TomlExtras {
                    system_prompt_file: None,
                    append_system_prompt_files: Vec::new(),
                    args: Some("--codex-flag".to_owned()),
                },
            ),
            (
                "child_inherit",
                synthetic_fm("claude_row", Some("sol")),
                TomlExtras::default(),
            ),
            (
                "x_codex",
                synthetic_fm("codex", None),
                TomlExtras {
                    system_prompt_file: None,
                    append_system_prompt_files: Vec::new(),
                    args: Some("--x-codex".to_owned()),
                },
            ),
            (
                "x_claude",
                synthetic_fm("claude", None),
                TomlExtras {
                    system_prompt_file: None,
                    append_system_prompt_files: Vec::new(),
                    args: Some("--x-claude".to_owned()),
                },
            ),
        ],
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    let claude_row = &loaded.agent_profiles.0["claude_row"];
    assert_eq!(claude_row.args.as_deref(), Some("--claude-flag"));
    let renders = renders(claude_row);
    assert_eq!(renders["claude"].args.as_deref(), Some("--claude-flag"));
    assert_eq!(renders["codex"].args, None);

    let rebuilt_codex = claude_row
        .definition
        .as_ref()
        .unwrap()
        .build(None, "codex", None)
        .unwrap();
    assert_eq!(rebuilt_codex.args, None);

    let rebuilt_by_model = claude_row
        .definition
        .as_ref()
        .unwrap()
        .build(None, "codex", Some("sol"))
        .unwrap();
    assert_eq!(rebuilt_by_model.agent, "codex");
    assert_eq!(rebuilt_by_model.args, None);

    let child_codex = &loaded.agent_profiles.0["child_codex"];
    assert_eq!(child_codex.agent, "codex");
    assert_eq!(child_codex.args.as_deref(), Some("--codex-flag"));
    let child_on_claude = child_codex
        .definition
        .as_ref()
        .unwrap()
        .build(None, "claude", None)
        .unwrap();
    assert_eq!(child_on_claude.args.as_deref(), Some("--claude-flag"));

    let child_inherit = &loaded.agent_profiles.0["child_inherit"];
    assert_eq!(child_inherit.agent, "codex");
    assert_eq!(child_inherit.args, None);

    let x_codex = &loaded.agent_profiles.0["x_codex"];
    let l_under_x_codex = claude_row
        .definition
        .as_ref()
        .unwrap()
        .build(Some(BuildBase::Profile(x_codex)), "codex", None)
        .unwrap();
    assert_eq!(l_under_x_codex.agent, "codex");
    assert_eq!(l_under_x_codex.args.as_deref(), Some("--x-codex"));

    let x_claude = &loaded.agent_profiles.0["x_claude"];
    let l_under_x_claude = claude_row
        .definition
        .as_ref()
        .unwrap()
        .build(Some(BuildBase::Profile(x_claude)), "claude", None)
        .unwrap();
    assert_eq!(l_under_x_claude.agent, "claude");
    assert_eq!(l_under_x_claude.args.as_deref(), Some("--claude-flag"));
}

#[test]
fn toml_extras_invalid_args_shell_quoting_refused() {
    let root = fixture();
    let loaded = resolve_synthetic_agents(
        root.path(),
        vec![(
            "bad_args",
            synthetic_fm("claude", None),
            TomlExtras {
                system_prompt_file: None,
                append_system_prompt_files: Vec::new(),
                args: Some("--flag 'unclosed".to_owned()),
            },
        )],
    );
    assert!(loaded.failed.contains_key("bad_args"));
    assert!(
        loaded
            .errors
            .iter()
            .any(|err| err.message.contains("shell quoting")),
        "{:?}",
        loaded.errors
    );
}

/// The embedded base RimZ ships for `kind`, as the crate holds it: frontmatter, then body.
fn embedded_base(kind: &str) -> (String, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("src/config/definitions/builtin/{kind}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    let (yaml, body) = frontmatter::split(&path, &text).unwrap();
    (yaml.to_owned(), body.trim().to_owned())
}

/// The cell `spec` launches, under an optional `--agent`, as finalized past
/// `validate_finalized_cell`.
fn launch_cell(
    loaded: &LoadedDefinitions,
    spec: &str,
    agent: Option<&str>,
) -> crate::harness::spec::AgentCell {
    let mut layout = crate::harness::spec::resolve_spec_with_agent_override(
        Some(spec),
        &loaded.agent_profiles,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
        &loaded.teams,
        agent,
    )
    .unwrap();
    finalize_layout(&mut layout);
    layout.agent_cells().next().unwrap().clone()
}

fn finalize_layout(layout: &mut crate::harness::spec::LayoutSpec) {
    crate::harness::plan::finalize_launch_layout(
        layout,
        crate::harness::plan::LaunchFinalizeOptions {
            smart_compact: None,
            agent_base: None,
            permission_mode: None,
            isolation: None,
            preset: &Default::default(),
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
    .unwrap();
}

/// The prompt `name` launches with: its system prompt text, then each appended text.
fn launch_prompt(loaded: &LoadedDefinitions, name: &str) -> (Option<String>, Vec<String>) {
    let cell = launch_cell(loaded, name, None);
    prompt_texts(&cell.system_prompt_file, &cell.append_system_prompt_files)
}

fn prompt_texts(
    system: &Option<PromptSource>,
    appended: &[PromptSource],
) -> (Option<String>, Vec<String>) {
    let text = |source: &PromptSource| match source {
        PromptSource::Text { text, .. } => text.clone(),
        PromptSource::File(path) => panic!("built-in bases carry text, not {}", path.display()),
    };
    (
        system.as_ref().map(text),
        appended.iter().map(text).collect(),
    )
}

#[test]
fn definitions_with_no_home_or_pack_base_run_on_the_built_in_one() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in [
        "claude",
        "codex",
        "antigravity",
        "opencode",
        "pi",
        "omp",
        "qwen",
        "minimax",
    ] {
        let root = tempfile::tempdir().unwrap();
        definition(
            root.path(),
            "agents/worker.md",
            &format!("agent: {kind}"),
            "Craft.",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        if !loaded.errors.is_empty() {
            actual.push((
                kind,
                None,
                Vec::new(),
                false,
                None,
                format!("{:?}", loaded.errors),
            ));
            expected.push((kind, None, Vec::new(), true, None, String::new()));
            continue;
        }
        let worker = launch_cell(&loaded, "worker", None);
        let (system, appended) = prompt_texts(
            &worker.system_prompt_file,
            &worker.append_system_prompt_files,
        );
        actual.push((
            kind,
            system,
            appended,
            worker.tools.is_none() && worker.rimz_capabilities.is_none(),
            worker.launch.code_mode,
            format!("{:?}", loaded.errors),
        ));
        let body = match kind {
            "minimax" => Some(String::new()),
            "omp" | "qwen" => Some(embedded_base("claude").1),
            _ => Some(embedded_base(kind).1),
        };
        let code_mode = matches!(kind, "claude" | "codex" | "pi").then_some(true);
        expected.push((
            kind,
            body,
            vec!["Craft.".to_owned()],
            true,
            code_mode,
            "[]".to_owned(),
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn every_built_in_kind_base_loads_as_a_home_base_would() {
    let empty = tempfile::tempdir().unwrap();
    assert!(clean(empty.path()).errors.is_empty());
    for kind in ["claude", "codex", "antigravity", "opencode", "pi"] {
        let (yaml, body) = embedded_base(kind);
        assert!(!yaml.contains("capabilities:"), "{kind}: {yaml}");
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            &format!("agents/{kind}.md"),
            &format!("---\n{yaml}\n---\n{body}\n"),
        );
        let loaded = clean(root.path());
        assert!(loaded.agent_profiles.0[kind].kind_base, "{kind}");
    }
}

#[test]
fn a_bodyless_antigravity_definition_on_the_built_in_base_sends_its_body_and_native_tools() {
    let root = tempfile::tempdir().unwrap();
    definition(root.path(), "agents/worker.md", "agent: antigravity", "");
    let loaded = clean(root.path());
    assert_eq!(
        launch_prompt(&loaded, "worker"),
        (Some(embedded_base("antigravity").1), Vec::new())
    );
    assert_eq!(
        launch_cell(&loaded, "worker", None).tools,
        None,
        "the body's agent file grants agy's own tools"
    );
}

#[test]
fn a_bodyless_definition_on_the_built_in_base_keeps_the_native_prompt_outside_a_team() {
    let root = tempfile::tempdir().unwrap();
    definition(root.path(), "agents/worker.md", "agent: claude", "");
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = clean(root.path());
    assert_eq!(launch_prompt(&loaded, "worker"), (None, Vec::new()));
    assert_eq!(
        launch_cell(&loaded, "worker", None).tools,
        None,
        "the provider's own tools apply"
    );
    let mut spec = crate::harness::spec::resolve_team(
        "probe",
        &loaded.teams,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
    )
    .unwrap();
    finalize_layout(&mut spec);
    let seats: Vec<_> = spec
        .agent_cells()
        .map(|cell| {
            (
                prompt_texts(&cell.system_prompt_file, &[]).0,
                cell.team_prompt.is_some() || !cell.append_system_prompt_files.is_empty(),
            )
        })
        .collect();
    assert_eq!(seats, vec![(Some(embedded_base("claude").1), true); 2]);
}

#[test]
fn a_home_or_pack_base_replaces_the_built_in_one_for_its_kind_only() {
    let home = tempfile::tempdir().unwrap();
    definition(
        home.path(),
        "agents/claude.md",
        "tools: [Read]",
        "Home claude.",
    );
    for kind in ["claude", "codex", "pi"] {
        definition(
            home.path(),
            &format!("agents/on_{kind}.md"),
            &format!("agent: {kind}"),
            "Craft.",
        );
    }
    let pack = linked_pack(home.path(), "crew");
    write(
        pack.path(),
        "agents/pi.md",
        "---\ndescription: Base\n---\nPack pi.",
    );
    let loaded = clean(home.path());
    let craft = || vec!["Craft.".to_owned()];
    assert_eq!(
        ["claude", "codex", "pi"].map(|kind| launch_prompt(&loaded, &format!("on_{kind}"))),
        [
            (Some("Home claude.".to_owned()), craft()),
            (Some(embedded_base("codex").1), craft()),
            (Some("Pack pi.".to_owned()), craft()),
        ]
    );
    // A home base that fails still fails its dependents, naming its own file.
    definition(
        home.path(),
        "agents/claude.md",
        "tier: senior",
        "Home claude.",
    );
    error(
        home.path(),
        &format!(
            "runs on claude, whose kind base {} failed to load; fix that file",
            home.path().join("agents/claude.md").display()
        ),
    );
    drop(pack);
}

#[test]
fn the_built_in_base_adds_no_row_and_leaves_bare_kind_launches_native() {
    let root = tempfile::tempdir().unwrap();
    definition(root.path(), "agents/worker.md", "agent: claude", "Craft.");
    let loaded = clean(root.path());
    for kind in crate::agents::known_kinds() {
        assert!(
            !loaded.agent_profiles.0.contains_key(kind)
                && !loaded.subagent_profiles.0.contains_key(kind)
                && !loaded.rows.iter().any(|row| row.name == kind),
            "{kind} gained a row"
        );
    }
    for kind in ["claude", "codex", "pi"] {
        let bare = launch_cell(&loaded, kind, None);
        assert_eq!(
            (
                bare.system_prompt_file,
                bare.append_system_prompt_files,
                bare.tools,
                bare.launch.code_mode,
                bare.launch.fast
            ),
            (None, Vec::new(), None, None, None),
            "{kind}"
        );
    }
    let catalog = crate::harness::subagent_policy::catalog(
        Some("worker"),
        None,
        Some("claude"),
        crate::config::effective::ProfileScope::Agents,
        &loaded.agent_profiles,
        &loaded.subagent_profiles,
        |key| loaded.failed.contains_key(key),
    );
    assert!(
        matches!(
            catalog,
            crate::harness::subagent_policy::SubagentCatalog::Disabled
        ),
        "{catalog:?}"
    );
}

#[test]
fn overrides_and_tiers_onto_a_kind_with_only_the_built_in_base_resolve() {
    let root = tempfile::tempdir().unwrap();
    definition(root.path(), "agents/worker.md", "agent: claude", "Craft.");
    definition(root.path(), "agents/tiered.md", "tier: senior", "Craft.");
    let loaded = clean(root.path());
    let routed = launch_cell(&loaded, "worker", Some("codex"));
    assert_eq!(routed.kind.as_str(), "codex");
    assert_eq!(
        prompt_texts(
            &routed.system_prompt_file,
            &routed.append_system_prompt_files
        ),
        (Some(embedded_base("codex").1), vec!["Craft.".to_owned()])
    );
    let exclusions = loaded.agent_profiles.0["tiered"]
        .definition
        .as_ref()
        .unwrap()
        .tier_exclusions();
    assert!(exclusions.is_empty(), "{exclusions:?}");
}

#[test]
fn a_home_base_whose_subagents_name_a_child_on_another_kinds_built_in_base_loads() {
    let root = tempfile::tempdir().unwrap();
    definition(
        root.path(),
        "agents/claude.md",
        "tools: [Read]\nsubagents: [helper]",
        "Home claude.",
    );
    definition(root.path(), "subagents/helper.md", "agent: codex", "Help.");
    let loaded = clean(root.path());
    assert_eq!(
        loaded.agent_profiles.0["claude"].subagents.as_deref(),
        Some(["helper".to_owned()].as_slice())
    );
    assert!(loaded.subagent_profiles.0.contains_key("helper"));
}

#[test]
fn a_broken_recorded_pack_keeps_every_kind_off_the_built_in_base() {
    let home = tempfile::tempdir().unwrap();
    definition(home.path(), "agents/worker.md", "agent: claude", "Craft.");
    let pack = linked_pack(home.path(), "crew");
    write(pack.path(), "rimz-packs.toml", "[[pack]\n");
    let problem = crate::packs::resolve(home.path()).problems.remove(0);
    error(
        home.path(),
        &format!(
            "claude has no home kind base while a recorded pack is broken ({}: {}), so no \
             claude definition falls back to the built-in base; repair or remove that pack, or \
             write {} as the claude kind base",
            problem.path.display(),
            problem.message,
            home.path().join("agents/claude.md").display()
        )
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "),
    );
}

#[test]
fn a_broken_recorded_pack_leaves_no_kind_listed_as_on_the_built_in_base() {
    let home = tempfile::tempdir().unwrap();
    definition(home.path(), "agents/worker.md", "agent: claude", "Craft.");
    let pack = linked_pack(home.path(), "crew");
    write(pack.path(), "rimz-packs.toml", "[[pack]\n");
    let loaded = load(
        home.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(!loaded.errors.is_empty());
    assert!(
        loaded.built_in_base_kinds().is_empty(),
        "{:?}",
        loaded.built_in_base_kinds()
    );
}

#[test]
fn an_agent_override_from_a_kind_base_onto_a_kind_on_the_built_in_base_takes_that_base() {
    let root = tempfile::tempdir().unwrap();
    definition(
        root.path(),
        "agents/claude.md",
        "tools: [Read]",
        "Home claude.",
    );
    let loaded = clean(root.path());
    let routed = launch_cell(&loaded, "claude", Some("antigravity"));
    assert_eq!(
        (
            routed.kind.as_str(),
            prompt_texts(&routed.system_prompt_file, &[]).0,
            routed.tools.is_some()
        ),
        ("antigravity", Some(embedded_base("antigravity").1), false)
    );
    let bare = launch_cell(&loaded, "codex", Some("antigravity"));
    assert_eq!((bare.system_prompt_file, bare.tools), (None, None));
}

/// A named `Agent` tool outranks a blanket RimZ grant: the definition loads and warns naming each
/// side's file, with a before and after line only where the entry to drop is in its own file. Two
/// named entries for delegation refuse, naming both files. A subagent definition, which never keeps
/// native delegation, is not warned. `ask` and `AskUserQuestion` never contest `rimz-ask` or a
/// blanket grant: both load with no warning and `rimz` grants `rimz-ask` beside `ask`.
#[test]
fn a_named_native_tool_outranks_a_blanket_rimz_grant() {
    use crate::mcp::catalog::Capability;
    let root = fixture();
    let path = |name: &str| root.path().join(name).display().to_string();
    let (probe, parent, base) = (
        path("agents/probe.md"),
        path("agents/parent.md"),
        path("agents/codex.md"),
    );
    let wins = |name: &str| -> Vec<(Capability, String)> {
        let loaded = clean(root.path());
        let profiles = if name.starts_with("child") {
            &loaded.subagent_profiles
        } else {
            &loaded.agent_profiles
        };
        profiles.0[name]
            .native_wins(true)
            .into_iter()
            .map(|win| (win.capability, win.message))
            .collect()
    };
    // `ask` beside `rimz` grants both `AskUserQuestion` and `rimz-ask`, with no warning.
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\ncapabilities: [read, ask, rimz]",
        "",
    );
    let grant = clean(root.path()).agent_profiles.0["probe"]
        .tools
        .as_ref()
        .and_then(crate::agents::ToolSet::rimz)
        .unwrap()
        .to_vec();
    assert_eq!(
        [Capability::Ask, Capability::Lsp].map(|capability| grant
            .iter()
            .any(|entry| entry.capability() == Some(capability))),
        [true, true]
    );
    assert!(grant.iter().any(crate::config::RimzEntry::is_server));
    assert_eq!(wins("probe"), []);
    // `ask` or `AskUserQuestion` beside named `rimz-ask` loads with no warning or refusal.
    for fields in [
        "capabilities: [read, ask, rimz-ask]",
        "tools: [Bash, AskUserQuestion]\nmcps: ['*', rimz-ask]",
        "tools: [Bash, AskUserQuestion, Skill]\nskills: [rimz-ask]",
    ] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("model: astra\n{fields}"),
            "",
        );
        assert_eq!(wins("probe"), [], "{fields}");
    }
    for (mcps, source) in [
        ("", "RimZ's default (no `mcps`)"),
        ("\nmcps: ['*']", "`*` in `mcps:`"),
        ("\nmcps: [rimz, github]", "`rimz` in `mcps:`"),
    ] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("model: astra\ntools: [Bash, AskUserQuestion, Agent]{mcps}"),
            "",
        );
        assert_eq!(
            wins("probe"),
            [(
                Capability::Subagents,
                format!(
                    "{probe} lists `Agent` in `tools:` and gets `rimz-subagents` from \
                     {source}; using native delegation. To delegate through RimZ instead, \
                     remove `Agent` from `tools:` in {probe} (`tools: [Bash, \
                     AskUserQuestion, Agent]` becomes `tools: [Bash, AskUserQuestion]`)"
                )
            )]
        );
    }
    for (fields, message) in [
        (
            "tools: [Bash, Agent]\nmcps: [rimz-subagents]",
            "lists `Agent` in `tools:` and names `rimz-subagents` in `mcps:`".to_owned(),
        ),
        (
            "tools: [Bash, Agent, Skill]\nskills: [rimz-subagents]",
            "lists `Agent` in `tools:` and names `rimz-subagents` in `skills:`".to_owned(),
        ),
        (
            "agent: claude\ntools: [Bash, Agent(Explore), Agent(Plan)]\nmcps: []\nsubagents: []",
            format!(
                "lists `Agent(Explore)` and `Agent(Plan)` in `tools:` and sets `subagents:`; each \
                 says how this seat delegates, so keep the one it uses: remove `Agent(Explore)` \
                 and `Agent(Plan)` from `tools:` in {probe}, or drop `subagents:` from {probe}"
            ),
        ),
        (
            "tools: [Bash, Agent]\nmcps: []\nsubagents: []",
            format!(
                "lists `Agent` in `tools:` and sets `subagents:`; each says how this seat \
                 delegates, so keep the one it uses: remove `Agent` from `tools:` in {probe}, or \
                 drop `subagents:` from {probe}"
            ),
        ),
    ] {
        definition(
            root.path(),
            "agents/probe.md",
            &(if fields.starts_with("agent:") {
                fields.to_owned()
            } else {
                format!("model: astra\n{fields}")
            }),
            "",
        );
        error(root.path(), &message);
    }
    // Each side names the file whose own list holds its entry, through a `+` list.
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Read, Agent]\nmcps: [rimz]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: parent\ntools: [+Bash]",
        "",
    );
    assert_eq!(
        wins("probe"),
        [(
            Capability::Subagents,
            format!(
                "{parent} lists `Agent` in `tools:` and gets `rimz-subagents` from `rimz` in \
                 `mcps:`; using native delegation. To delegate through RimZ instead, remove \
                 `Agent` from `tools:` in {parent}"
            )
        )]
    );
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Read, Agent]\nmcps: []",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: parent\nmcps: [+rimz-subagents]",
        "",
    );
    error(
        root.path(),
        &format!(
            "lists `Agent` in `tools:` of {parent} and names `rimz-subagents` in \
             `mcps:`; each says how this seat delegates, so keep the one it uses: remove `Agent` \
             from `tools:` in {parent}, or delete the `mcps:` line in {probe}"
        ),
    );
    std::fs::remove_file(root.path().join("agents/parent.md")).unwrap();
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Foundation.\ntools: [Bash, Agent]\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\nmcps: ['*']",
        "",
    );
    assert_eq!(
        wins("probe"),
        [(
            Capability::Subagents,
            format!(
                "{base} lists `Agent` in `tools:` and gets `rimz-subagents` from `*` in \
                 `mcps:` of {probe}; using native delegation. To delegate through RimZ instead, \
                 remove `Agent` from `tools:` in {base}"
            )
        )]
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Foundation.\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "model: astra\ntools: [Bash]",
        "",
    );
    definition(
        root.path(),
        "subagents/child.md",
        "model: astra\ntools: [Read, Agent]",
        "",
    );
    assert_eq!(wins("child"), []);
    // A native entry claims only where the kind renders the tool: Pi has no `Agent`, and amp
    // applies no tools list, so neither warns nor refuses there.
    for (fields, claimed) in [
        (
            "agent: pi\ntools: [Read, AskUserQuestion, Agent]",
            Vec::new(),
        ),
        (
            "agent: pi\ntools: [Read, Agent]\nmcps: []\nsubagents: []",
            Vec::new(),
        ),
        (
            "agent: amp\ntools: [Bash, AskUserQuestion, Agent]",
            Vec::new(),
        ),
    ] {
        definition(root.path(), "agents/probe.md", fields, "");
        let claimed_now: Vec<Capability> = wins("probe").into_iter().map(|(c, _)| c).collect();
        assert_eq!(claimed_now, claimed, "{fields}");
    }
    // The fix drops every entry that names the tool, and deletes the key where a `+` list would be
    // left empty rather than replace what the chain below writes; a plain list left empty becomes
    // `key: []`, since deleting it would bring back the list below or every tool.
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ntools: [Bash, Agent(Explore), Agent(Plan)]",
        "",
    );
    assert_eq!(
        wins("probe"),
        [(
            Capability::Subagents,
            format!(
                "{probe} lists `Agent(Explore)` and `Agent(Plan)` in `tools:` and gets \
                 `rimz-subagents` from RimZ's default (no `mcps`); using native delegation. To \
                 delegate through RimZ instead, remove `Agent(Explore)` and `Agent(Plan)` from \
                 `tools:` in {probe} (`tools: [Bash, Agent(Explore), Agent(Plan)]` becomes \
                 `tools: [Bash]`)"
            )
        )]
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ntools: [Agent]",
        "",
    );
    assert_eq!(
        wins("probe"),
        [(
            Capability::Subagents,
            format!(
                "{probe} lists `Agent` in `tools:` and gets `rimz-subagents` from RimZ's default \
                 (no `mcps`); using native delegation. To delegate through RimZ instead, remove \
                 `Agent` from `tools:` in {probe} (`tools: [Agent]` becomes `tools: []`)"
            )
        )]
    );
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Read]\nmcps: [rimz]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: parent\ntools: [+Agent]",
        "",
    );
    assert_eq!(
        wins("probe"),
        [(
            Capability::Subagents,
            format!(
                "{probe} lists `Agent` in `tools:` and gets `rimz-subagents` from `rimz` in \
                 `mcps:` of {parent}; using native delegation. To delegate through RimZ \
                 instead, delete the `tools:` line in {probe}"
            )
        )]
    );
    std::fs::remove_file(root.path().join("agents/parent.md")).unwrap();
    // A blanket that reaches the capability neither served nor as a callable skill warns nothing.
    for (fields, server, warned) in [
        ("tools: [Bash, Agent]", false, false),
        ("tools: [Bash, Agent, Skill]", false, true),
        ("tools: [Bash, Agent, Skill]\nskills: []", false, false),
        ("tools: [Bash, Agent]", true, true),
    ] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("agent: claude\n{fields}"),
            "",
        );
        let loaded = clean(root.path());
        let row = &loaded.agent_profiles.0["probe"];
        assert_eq!(
            !row.native_wins(server).is_empty(),
            warned,
            "{fields} {server}"
        );
    }
    // A kind base's own lists warn on its row, which carries no definition.
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Foundation.\ntools: [Read, Agent]\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: claude\ntools: [Bash]",
        "",
    );
    assert_eq!(
        wins("codex"),
        [(
            Capability::Subagents,
            format!(
                "{base} lists `Agent` in `tools:` and gets `rimz-subagents` from RimZ's default \
                 (no `mcps`); using native delegation. To delegate through RimZ instead, remove \
                 `Agent` from `tools:` in {base} (`tools: [Read, Agent]` becomes `tools: [Read]`)"
            )
        )]
    );
    // A `+` `tools:` list stays pending past a `capabilities:` parent and merges onto the kind
    // base, so the holder walk stops at `capabilities:` rather than blaming an ancestor's
    // shadowed `tools:` list.
    let gp = path("agents/gp.md");
    definition(
        root.path(),
        "agents/gp.md",
        "model: astra\ntools: [Read, Agent]",
        "",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "agent: gp\ncapabilities: [read]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "agent: parent\ntools: [+Bash]",
        "",
    );
    assert_eq!(
        wins("probe"),
        [(
            Capability::Subagents,
            format!(
                "one of {probe}, {parent}, {gp}, {base} lists `Agent` in `tools:` and gets \
                 `rimz-subagents` from RimZ's default (no `mcps`); using native delegation. To \
                 delegate through RimZ instead, remove `Agent` from `tools:` in one of {probe}, \
                 {parent}, {gp}, {base}"
            )
        )]
    );
    // A launch whose lists no definition settled names the entry in its request's shape.
    assert_eq!(
        launch_warning(
            "codex",
            Capability::Subagents,
            "`rimz` in `mcps:`",
            None,
            Some(Path::new(&base)),
        ),
        format!(
            "this launch lists `Agent` in `tools:` and gets `rimz-subagents` from `rimz` in \
             `mcps:`; using native delegation. To delegate through RimZ instead, remove `Agent` \
             from `tools:` in the launch's profile or {base}"
        )
    );
}

/// Claude's `default` tool preset refuses the definition in any case, written or inherited from
/// a parent or the kind base, with the fix; on Codex `default` is a tool name.
#[test]
fn claude_default_tool_preset_refuses_written_or_inherited() {
    let refusal = |entry: &str| {
        format!(
            "`{entry}` in `tools:` is Claude's tool preset, which RimZ does not read; list the \
             tools by name, or write `capabilities:`"
        )
    };
    let errors = |root: &Path| {
        let loaded = load(
            root,
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(crate::config::AutoCompactDefault::BuiltIn),
        );
        let mut errors: Vec<(String, String)> = loaded
            .errors
            .iter()
            .map(|error| {
                let file = error.path.strip_prefix(root).unwrap().display().to_string();
                (file, error.message.clone())
            })
            .collect();
        errors.sort();
        errors
    };
    let root = fixture();
    definition(
        root.path(),
        "agents/own.md",
        "agent: claude\ntools: [Read, Default]",
        "",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "agent: claude\ntools: [default]",
        "",
    );
    definition(root.path(), "agents/heir.md", "agent: parent", "");
    definition(
        root.path(),
        "agents/named.md",
        "agent: codex\ntools: [default]",
        "",
    );
    assert_eq!(
        errors(root.path()),
        [
            (
                "agents/heir.md".to_owned(),
                "follows `parent`, which failed to load".to_owned()
            ),
            ("agents/own.md".to_owned(), refusal("Default")),
            ("agents/parent.md".to_owned(), refusal("default")),
        ]
    );
    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Foundation.\ntools: [DEFAULT]\n---\nBase.",
    );
    definition(root.path(), "agents/probe.md", "agent: claude", "");
    assert_eq!(
        errors(root.path()),
        [
            ("agents/claude.md".to_owned(), refusal("DEFAULT")),
            (
                "agents/probe.md".to_owned(),
                format!(
                    "runs on claude, whose kind base {} failed to load; fix that file",
                    root.path().join("agents/claude.md").display()
                )
            ),
        ]
    );
}

#[test]
fn model_inherit_loads_in_subagents_only_and_flows_along_chains() {
    let root = fixture();
    // Kindless and pinned subagents load cleanly with inherit_model marker and model == None.
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Claude base.\nmodel: sonnet\ntools: [Read]\n---\nBase.",
    );
    definition(
        root.path(),
        "subagents/general.md",
        "model: inherit\neffort: high\ntimeout: 30m\ncapabilities: [read, rimz-lsp]",
        "General worker.",
    );
    definition(
        root.path(),
        "subagents/pinned.md",
        "agent: claude\nmodel: inherit",
        "Claude worker.",
    );
    // Definition chain: child inherits model: inherit from parent; override replaces it.
    definition(
        root.path(),
        "subagents/heir.md",
        "agent: general",
        "Follows general.",
    );
    definition(
        root.path(),
        "subagents/override.md",
        "agent: general\nmodel: sonnet",
        "Overrides general with sonnet.",
    );
    // Kind-independent checks still refuse broken kindless inheriting subagents at load.
    definition(
        root.path(),
        "subagents/bad_cap.md",
        "model: inherit\ncapabilities: [reaad]",
        "Typo capability.",
    );
    definition(
        root.path(),
        "subagents/retired_wait.md",
        "model: inherit\ncapabilities: [read, rimz-wait]",
        "Retired wait.",
    );
    definition(
        root.path(),
        "subagents/board_cap.md",
        "model: inherit\ncapabilities: [read, rimz-blackboard]",
        "Board refusal.",
    );
    definition(
        root.path(),
        "subagents/rimz_mcp_beside_cap.md",
        "model: inherit\ncapabilities: [read]\nmcps: [rimz-lsp]",
        "Rimz MCP beside capabilities.",
    );
    definition(
        root.path(),
        "subagents/bad_tools.md",
        "model: inherit\ntools: ['Bad(unclosed']",
        "Bad tool syntax.",
    );
    definition(
        root.path(),
        "subagents/bad_skill.md",
        "model: inherit\nskills: ['bad/path']",
        "Bad skill name.",
    );
    // Refused surfaces: agents-namespace definition, team seat.
    definition(
        root.path(),
        "agents/worker.md",
        "agent: claude",
        "Worker agent.",
    );
    definition(
        root.path(),
        "agents/direct.md",
        "agent: claude\nmodel: inherit",
        "Direct agent.",
    );
    definition(
        root.path(),
        "agents/direct_child.md",
        "agent: direct",
        "Follows failed direct agent.",
    );
    write(
        root.path(),
        "teams/crew.md",
        "---\ndescription: Crew.\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    agent: worker\n    model: inherit\n    owns: [Work]\n---\nLead the work.\n",
    );
    let loaded = load_checked(root.path());

    let general = &loaded.subagent_profiles.0["general"];
    assert!(general.inherit_model);
    assert!(general.model.is_none());
    assert!(general.agent.is_empty());
    assert_eq!(general.effort.as_deref(), Some("high"));
    assert!(
        general
            .tools
            .as_ref()
            .and_then(crate::agents::ToolSet::rimz)
            .is_some_and(|grant| grant.iter().any(|entry| entry.name() == "rimz-lsp")),
        "kindless capabilities list must lower at load: {:?}",
        general.tools
    );

    let pinned = &loaded.subagent_profiles.0["pinned"];
    assert!(pinned.inherit_model);
    assert!(
        pinned.model.is_none(),
        "must not pre-fill kind base model at load"
    );
    assert_eq!(pinned.agent, "claude");

    let heir = &loaded.subagent_profiles.0["heir"];
    assert!(heir.inherit_model);
    assert!(heir.model.is_none());
    assert!(heir.agent.is_empty());

    let overridden = &loaded.subagent_profiles.0["override"];
    assert!(!overridden.inherit_model);
    assert_eq!(overridden.model.as_deref(), Some("sonnet"));
    assert_eq!(overridden.agent, "claude");

    for (file, needle) in [
        ("subagents/bad_cap.md", "reaad"),
        ("subagents/retired_wait.md", "rimz-wait"),
        ("subagents/board_cap.md", "rimz-blackboard"),
        ("subagents/rimz_mcp_beside_cap.md", "rimz-lsp"),
        ("subagents/bad_tools.md", "Bad(unclosed"),
        ("subagents/bad_skill.md", "bad/path"),
    ] {
        assert!(
            loaded
                .errors
                .iter()
                .any(|err| err.path.ends_with(file) && err.message.contains(needle)),
            "expected {file} error mentioning {needle}, got: {:?}",
            loaded.errors
        );
    }

    assert!(
        loaded.errors.iter().any(|err| {
            err.path.ends_with("agents/direct.md") && err.message.contains("subagent")
        }),
        "{:?}",
        loaded.errors
    );
    assert!(
        loaded
            .errors
            .iter()
            .any(|err| { err.path.ends_with("teams/crew.md") && err.message.contains("subagent") }),
        "{:?}",
        loaded.errors
    );

    // Kind base setting model: inherit refuses at load.
    let base_root = fixture();
    write(
        base_root.path(),
        "agents/claude.md",
        "---\ndescription: Bad base.\nmodel: inherit\n---\nBase.",
    );
    let base_loaded = load_checked(base_root.path());
    assert!(
        base_loaded.errors.iter().any(|err| {
            err.path.ends_with("agents/claude.md") && err.message.contains("subagent")
        }),
        "{:?}",
        base_loaded.errors
    );
}

#[test]
fn embedded_definitions_inherit_shared_own_name_and_sibling_and_qualify_own_subagents() {
    let root = fixture();
    definition(
        root.path(),
        "subagents/shared_child.md",
        "agent: claude\ntools: [Read]",
        "Shared child.",
    );
    definition(
        root.path(),
        "subagents/only_shared.md",
        "agent: claude\ntools: [Read]",
        "Only shared.",
    );
    definition(
        root.path(),
        "agents/shared_parent.md",
        "agent: claude\ntools: [Read]\nsubagents: [shared_child]",
        "Shared parent.",
    );
    definition(
        root.path(),
        "agents/reviewer.md",
        "agent: claude\ntools: [Read]\neffort: low",
        "Shared reviewer.",
    );
    definition(
        root.path(),
        "agents/helper.md",
        "agent: claude\ntools: [Read]\neffort: low",
        "Shared helper.",
    );

    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/subagents/child.md",
        "agent: claude\ntools: [Read]",
        "Embedded child.",
    );
    definition(
        root.path(),
        "workflows/land/subagents/shared_child.md",
        "agent: claude\ntools: [Read]",
        "Embedded namesake child.",
    );
    definition(
        root.path(),
        "workflows/land/agents/helper.md",
        "agent: claude\ntools: [Read]\neffort: high",
        "Embedded helper.",
    );
    // Own-name parent inherits shared `reviewer` (effort: low).
    definition(
        root.path(),
        "workflows/land/agents/reviewer.md",
        "agent: reviewer",
        "Embedded reviewer.",
    );
    // Sibling embedded parent `helper` wins over shared `helper` (effort: high).
    definition(
        root.path(),
        "workflows/land/agents/worker.md",
        "agent: helper\nsubagents: [child, only_shared]",
        "Embedded worker.",
    );
    // Inherited `subagents:` from shared parent stays shared even though workflow embeds `shared_child`.
    definition(
        root.path(),
        "workflows/land/agents/heir.md",
        "agent: shared_parent",
        "Embedded heir.",
    );
    // `+child` qualifies the added entry while keeping inherited `shared_child` shared.
    definition(
        root.path(),
        "workflows/land/agents/plus_heir.md",
        "agent: shared_parent\nsubagents: [+child]",
        "Embedded plus heir.",
    );

    let loaded = clean(root.path());
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    assert_eq!(
        loaded.agent_profiles.0["land~reviewer"].effort.as_deref(),
        Some("low")
    );
    assert_eq!(
        loaded.agent_profiles.0["land~worker"].effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        loaded.agent_profiles.0["land~worker"].subagents.as_deref(),
        Some(&["land~child".to_owned(), "only_shared".to_owned()][..])
    );
    assert_eq!(
        loaded.agent_profiles.0["land~heir"].subagents.as_deref(),
        Some(&["shared_child".to_owned()][..])
    );
    assert_eq!(
        loaded.agent_profiles.0["land~plus_heir"]
            .subagents
            .as_deref(),
        Some(&["shared_child".to_owned(), "land~child".to_owned()][..])
    );
    assert!(loaded.subagent_profiles.0.contains_key("land~child"));
    assert!(loaded.subagent_profiles.0.contains_key("land~shared_child"));
    let origin = loaded
        .sources
        .profile_origin(ProfileScope::Agents, "land~worker")
        .expect("embedded origin");
    assert_eq!(
        origin,
        &DefinitionOrigin::Workflow {
            workflow: "land".to_owned(),
            inherits: None,
        }
    );
    assert_eq!(
        serde_json::to_value(origin).unwrap(),
        serde_json::json!({"origin": "workflow", "workflow": "land"})
    );
}

#[test]
fn embedded_definition_failure_is_isolated_and_rejects_bad_names_and_duplicates() {
    let root = fixture();
    definition(
        root.path(),
        "agents/broken.md",
        "agent: claude\ntools: [Read]",
        "Healthy shared namesake.",
    );
    definition(
        root.path(),
        "agents/dup.md",
        "agent: claude\ntools: [Read]",
        "Healthy shared dup.",
    );
    write(root.path(), "workflows/land/workflow.js", "");
    // Broken embedded file alongside healthy shared namesake.
    definition(
        root.path(),
        "workflows/land/agents/broken.md",
        "agent: nosuch",
        "Broken embedded.",
    );
    // Cross-tree duplicate inside one workflow.
    definition(
        root.path(),
        "workflows/land/agents/dup.md",
        "agent: claude\ntools: [Read]",
        "Agent dup.",
    );
    definition(
        root.path(),
        "workflows/land/subagents/dup.md",
        "agent: claude\ntools: [Read]",
        "Subagent dup.",
    );
    // Kind, alias, variant, and reserved names refused like pack definitions.
    for bad in ["claude", "agy", "opencode-mini", "term"] {
        definition(
            root.path(),
            &format!("workflows/land/agents/{bad}.md"),
            "agent: claude\ntools: [Read]",
            "Bad name.",
        );
    }
    // Odd workflow folder name fails its embedded files, naming the folder and rename.
    write(root.path(), "workflows/bad.name/workflow.js", "");
    definition(
        root.path(),
        "workflows/bad.name/agents/worker.md",
        "agent: claude\ntools: [Read]",
        "Odd folder.",
    );

    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    // No set-wide failure: shared namesakes and unrelated profiles load cleanly.
    assert!(
        machine.unattributed_definition_failure().is_none(),
        "{:?}",
        machine.unattributed_definition_failure()
    );
    assert!(machine.agents.profiles.0.contains_key("broken"));
    assert!(machine.agents.profiles.0.contains_key("dup"));
    assert!(machine.agents.profiles.0.contains_key("claude"));
    for key in [
        "land~broken",
        "land~dup",
        "land~claude",
        "land~agy",
        "land~opencode-mini",
        "land~term",
    ] {
        assert!(!machine.agents.profiles.0.contains_key(key), "{key}");
        assert!(!machine.subagents.profiles.0.contains_key(key), "{key}");
        assert!(
            machine.definition_failure_for(key).is_some(),
            "missing failure detail for {key}"
        );
    }
    let odd_path = root.path().join("workflows/bad.name/agents/worker.md");
    let odd_err = machine
        .notices
        .definition_errors
        .iter()
        .find(|error| error.path == odd_path)
        .expect("odd workflow folder error");
    assert!(
        odd_err.message.contains("bad.name") && odd_err.message.contains("rename"),
        "{}",
        odd_err.message
    );
}

#[test]
fn definition_source_writes_engine_and_build_clears_stale_inherit_model() {
    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Claude base.\nmodel: sonnet\ntools: [Read]\n---\nBase.",
    );
    definition(
        root.path(),
        "subagents/general.md",
        "model: inherit\ncapabilities: [read]",
        "General worker.",
    );
    definition(
        root.path(),
        "subagents/pinned.md",
        "agent: claude\nmodel: inherit",
        "Pinned worker.",
    );
    definition(
        root.path(),
        "subagents/worker.md",
        "agent: claude\nmodel: opus",
        "Worker.",
    );
    let loaded = load_checked(root.path());
    let general = &loaded.subagent_profiles.0["general"];
    let pinned = &loaded.subagent_profiles.0["pinned"];
    let worker = &loaded.subagent_profiles.0["worker"];

    assert!(
        general.definition.as_ref().unwrap().writes_engine(),
        "kindless inheriting profile writes an engine"
    );
    assert!(
        pinned.definition.as_ref().unwrap().writes_engine(),
        "pinned inheriting profile writes an engine"
    );

    let built = worker
        .definition
        .as_ref()
        .unwrap()
        .build(Some(BuildBase::Profile(pinned)), "claude", None)
        .expect("build worker under pinned inheriting base");
    assert_eq!(
        built.model.as_deref(),
        Some("sonnet"),
        "kind base fills model when build has no explicit model"
    );
    assert!(
        !built.inherit_model,
        "built row must not carry a stale inherit_model marker from base"
    );
    assert!(
        !built.definition.as_ref().unwrap().inherits_model(),
        "retained definition must not carry a stale inherit_model marker from base"
    );
}

#[test]
fn written_tilde_reference_is_refused_in_definitions_and_teams() {
    let root = fixture();
    definition(
        root.path(),
        "agents/lead.md",
        "agent: claude\ntools: [Read]",
        "Lead.",
    );
    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/agents/triager.md",
        "agent: claude\ntools: [Read]",
        "Triager.",
    );
    definition(
        root.path(),
        "workflows/land/subagents/helper.md",
        "agent: claude\ntools: [Read]",
        "Helper.",
    );
    // 1. Definition `agent:` (shared and embedded).
    definition(
        root.path(),
        "agents/bad_parent.md",
        "agent: land~triager\ntools: [Read]",
        "Bad parent.",
    );
    definition(
        root.path(),
        "workflows/land/agents/bad_self_parent.md",
        "agent: land~triager\ntools: [Read]",
        "Bad self parent.",
    );
    // 2. Definition `subagents:` (plain and `+`).
    definition(
        root.path(),
        "agents/bad_sub.md",
        "agent: claude\ntools: [Read]\nsubagents: [land~helper]",
        "Bad sub.",
    );
    definition(
        root.path(),
        "agents/bad_plus_sub.md",
        "agent: claude\ntools: [Read]\nsubagents: [+land~helper]",
        "Bad plus sub.",
    );
    // 3. Team `roles:` and `layout:`.
    write(
        root.path(),
        "teams/bad_role.md",
        "---\nleader: lead\nstages: [Work]\nroles:\n  - agent: land~triager\n    role: lead\n    owns: [Work]\n---\nBody.",
    );
    write(
        root.path(),
        "teams/bad_layout.md",
        "---\nleader: lead\nstages: [Work]\nlayout: lead, land~triager\nroles:\n  - agent: lead\n    role: lead\n    owns: [Work]\n---\nBody.",
    );

    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(loaded.agent_profiles.0.contains_key("land~triager"));
    assert!(loaded.subagent_profiles.0.contains_key("land~helper"));
    for (rel, needle) in [
        ("agents/bad_parent.md", "land~triager"),
        ("workflows/land/agents/bad_self_parent.md", "land~triager"),
        ("agents/bad_sub.md", "land~helper"),
        ("agents/bad_plus_sub.md", "land~helper"),
        ("teams/bad_role.md", "land~triager"),
        ("teams/bad_layout.md", "land~triager"),
    ] {
        let path = root.path().join(rel);
        let error = loaded
            .errors
            .iter()
            .find(|error| error.path == path)
            .unwrap_or_else(|| panic!("expected refusal for {rel}; errors: {:#?}", loaded.errors));
        assert!(
            error.message.contains(needle) && error.message.contains("cannot be referenced"),
            "{rel}: {}",
            error.message
        );
    }
}

#[test]
fn embedded_pack_workflow_exclusions_overrides_and_conflicts_contribute_no_row() {
    let root = fixture();
    let source = tempfile::tempdir().unwrap();
    write(
        source.path(),
        "rimz-packs.toml",
        "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = 'crew'\n\
         [[pack]]\nname = 'tools'\ndescription = 'Tools'\npath = 'tools'\n",
    );
    for (rel, fields) in [
        ("crew/workflows/ship/workflow.js", ""),
        ("crew/workflows/mine/workflow.js", ""),
        ("crew/workflows/dropped/workflow.js", ""),
        ("crew/workflows/both/workflow.js", ""),
        ("tools/workflows/both/workflow.js", ""),
    ] {
        write(source.path(), rel, fields);
    }
    for rel in [
        "crew/workflows/ship/agents/triager.md",
        "crew/workflows/mine/agents/pack_only.md",
        "crew/workflows/dropped/agents/excluded_row.md",
        "crew/workflows/both/agents/conflict_crew.md",
        "tools/workflows/both/agents/conflict_tools.md",
    ] {
        definition(
            source.path(),
            rel,
            "agent: claude\ntools: [Read]",
            "Pack embedded.",
        );
    }
    // Home overrides `mine` with its own embedded definition.
    write(root.path(), "workflows/mine/workflow.js", "");
    definition(
        root.path(),
        "workflows/mine/agents/home_only.md",
        "agent: claude\ntools: [Read]",
        "Home embedded.",
    );

    crate::packs::install(root.path(), source.path()).unwrap();
    crate::packs::exclude(
        root.path(),
        &"crew".parse().unwrap(),
        &crate::packs::ExclusionTarget::Item(crate::packs::ItemKey {
            kind: crate::packs::ItemType::Workflows,
            name: "dropped".into(),
        }),
    )
    .unwrap();

    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(loaded.agent_profiles.0.contains_key("ship~triager"));
    assert!(loaded.agent_profiles.0.contains_key("mine~home_only"));
    for absent in [
        "mine~pack_only",
        "dropped~excluded_row",
        "both~conflict_crew",
        "both~conflict_tools",
    ] {
        assert!(!loaded.agent_profiles.0.contains_key(absent), "{absent}");
    }
}

#[test]
fn embedded_workflow_definition_changes_source_paths_and_config_stamp() {
    let root = fixture();
    write(root.path(), "workflows/land/workflow.js", "");
    let before_paths = source_paths(root.path());
    let before_stamp =
        crate::config::ConfigStamp::from_inputs(&root.path().join("config.toml"), root.path());

    definition(
        root.path(),
        "workflows/land/agents/triager.md",
        "agent: claude\ntools: [Read]",
        "Triager.",
    );
    let after_paths = source_paths(root.path());
    let after_stamp =
        crate::config::ConfigStamp::from_inputs(&root.path().join("config.toml"), root.path());
    let file = root.path().join("workflows/land/agents/triager.md");
    assert!(!before_paths.contains(&file));
    assert!(after_paths.contains(&file));
    assert_ne!(before_stamp, after_stamp);
}

#[test]
fn embedded_written_subagents_list_claims_workflow_agent_tree_names_over_shared_subagents() {
    let root = fixture();
    definition(
        root.path(),
        "subagents/reviewer.md",
        "agent: claude\ntools: [Read]",
        "Shared reviewer subagent.",
    );
    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/agents/reviewer.md",
        "agent: claude\ntools: [Read]",
        "Embedded agent reviewer.",
    );
    definition(
        root.path(),
        "workflows/land/agents/triager.md",
        "agent: claude\ntools: [Read]\nsubagents: [reviewer]",
        "Triager listing an agent-tree name as a subagent.",
    );

    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(
        !loaded.agent_profiles.0.contains_key("land~triager"),
        "triager must fail when `reviewer` resolves to workflow agent-tree `land~reviewer`"
    );
    assert!(loaded.failed.contains_key("land~triager"));
    let triager_path = root.path().join("workflows/land/agents/triager.md");
    let err = loaded
        .errors
        .iter()
        .find(|error| error.path == triager_path)
        .unwrap_or_else(|| {
            panic!(
                "expected error for triager.md; errors: {:#?}",
                loaded.errors
            )
        });
    assert!(
        err.message.contains("land~reviewer"),
        "expected error naming `land~reviewer`: {}",
        err.message
    );
}
