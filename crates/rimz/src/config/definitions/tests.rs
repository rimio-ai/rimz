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
            "harness: opencode-mini\nmodel: deepseek-v4.1-flash",
        ),
        ("agents/child.md", "extends: worker"),
        ("agents/plain.md", "harness: opencode"),
        (
            "subagents/reader.md",
            "harness: opencode-mini\nmodel: deepseek-v4.1-flash",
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
            builds_for_tier_and_multi_provider_kinds(profile)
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
        "harness: pi",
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
                loaded.agent_profiles.0.contains_key(&role.profile),
                "{name}: missing {}",
                role.profile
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
            &format!("harness: {kind}\ntools: [Skill]\nskills: [one]\ntraits: [shared]"),
            "${traits}",
        );
    }
    team_definition(
        root.path(),
        &format!("{TEAM_STAGES}\nconsensus: [shared]"),
        "  - profile: worker\n    role: lead\n    owns: [Plan, Implement]\n  - profile: reviewer\n    role: judge\n    owns: [Review]",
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
        "extends: parent\nmodel: unknown-model",
        "Child.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    assert!(
        loaded.errors.iter().any(
            |error| error.path.ends_with("child.md") && error.message.contains("set `harness`")
        ),
        "{:?}",
        loaded.errors
    );
}

#[test]
fn tier_frontmatter_refusals_explain_the_fix() {
    for (fields, fragments) in [
        ("harness: claude\nmodel: senior", vec!["use `tier: senior`"]),
        (
            "tier: principle",
            vec!["principal", "intern", "junior", "senior"],
        ),
        ("tier: senior\nmodel: opus", vec!["keep one"]),
        ("tier: senior\neffort: +1", vec!["absolute effort", "omit"]),
        (
            "harness: codex\nmodel: opus",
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
            Some(272_000),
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
        "harness: codex\ntier: senior\ntools: [Bash]",
        "Craft.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
        Some(272_000),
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
            "whose harness base {} failed to load; fix that file",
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
        Some(272_000),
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
            "harness: codex\nmodel: astra",
            "extends: parent\ntier: principal",
            "claude",
            "fable",
        ),
        (
            "harness: codex\ntier: senior",
            "extends: parent\nmodel: opus",
            "claude",
            "opus",
        ),
        (
            "harness: codex\nmodel: astra",
            "tier: senior",
            "claude",
            "opus",
        ),
        (
            "harness: claude\nmodel: opus",
            "harness: codex\ntier: senior",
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
            Some(272_000),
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
        "harness: claude\ntools: [Bash, AskUserQuestion]\nallowed-tools: [' Bash(git *) ', Read, Read, 'mcp__my-server__*']",
        "",
    );
    definition(root.path(), "agents/child.md", "extends: worker", "");
    definition(
        root.path(),
        "agents/clear.md",
        "extends: worker\nallowed-tools: []",
        "",
    );
    definition(
        root.path(),
        "subagents/helper.md",
        "harness: claude\ntools: [Bash]\nallowed-tools: [Read]",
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
                "harness: claude\ntools: [Bash]\nallowed-tools: [{}]",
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
            Some(272_000),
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
        "harness: codex\ntier: principal\ntools: [Bash]",
        "Parent.",
    );
    definition(
        root.path(),
        "agents/child.md",
        "extends: parent\ntier: senior\neffort: high",
        "Child.",
    );
    definition(
        root.path(),
        "agents/claude-tier.md",
        "harness: claude\ntier: junior\neffort: max\ntools: [Bash]",
        "Claude.",
    );
    definition(
        root.path(),
        "agents/claude-integer.md",
        "harness: claude\ntier: principal\neffort: xhigh\ntools: [Bash]",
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
            &format!("harness: {family}\ntier: {tier}\ntools: [Bash]"),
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
        ("harness: grok\nmodel: senior", "use `tier: senior`"),
        (
            "model: opus\neffort: '+1'\ntools: [Bash]",
            "effort +1 is relative",
        ),
        (
            "harness: codex\ntier: principal\ntools: ['Agent(Unknown)']",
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
        "harness: codex\ntier: senior\neffort: -1\ntools: [Bash]",
        "Craft.",
    );
    definition(root.path(), "agents/middle.md", "extends: tiered", "Craft.");
    definition(
        root.path(),
        "agents/probe.md",
        "extends: middle\nmodel: gpt-6-sol",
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
            &format!("harness: {kind}\ntier: senior\ntools: [Bash]"),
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
            &format!("harness: {family}\ntier: principal\ntools: [Bash]"),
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
            "harness: claude\nempty-dir: true\ntools: [Read]",
            "Search.",
        );
        definition(
            root.path(),
            &format!("{scope}/child.md"),
            "extends: searcher",
            "Child.",
        );
        definition(
            root.path(),
            &format!("{scope}/local.md"),
            "extends: searcher\nempty-dir: false",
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
                "profile: searcher\nempty-dir: true"
            )
            .is_err()
        );
        for selected in ["searcher", "child"] {
            team_definition(
                root.path(),
                TEAM_STAGES,
                &format!(
                    "  - profile: {selected}\n    role: lead\n    owns: [Plan, Implement]\n  - profile: local\n    role: judge\n    owns: [Review]"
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
            "  - profile: local\n    role: lead\n    owns: [Plan, Implement]\n  - profile: local\n    role: judge\n    owns: [Review]",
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
        "harness: claude\ntools: [Read]",
        "Work.",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: worker\n    role: lead\n    owns: [Plan, Implement]\n    model: astra\n    tools: [Bash]\n  - profile: worker\n    role: judge\n    owns: [Review]\n    model: astra\n    tools: [Bash]",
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
        "harness: claude\nisolation: host\ntools: [Bash]",
        "Admin.",
    );
    definition(root.path(), "agents/child.md", "extends: admin", "Child.");
    definition(
        root.path(),
        "agents/boxed.md",
        "extends: admin\nisolation: scoped",
        "Boxed.",
    );
    let loaded = clean(root.path());
    for (name, expected) in [("admin", "host"), ("child", "host"), ("boxed", "scoped")] {
        let value = serde_json::to_value(&loaded.agent_profiles.0[name]).unwrap();
        assert_eq!(value["isolation"], expected);
    }
    assert!(
        serde_saphyr::from_str::<frontmatter::RoleFrontmatter>("profile: admin\nisolation: host")
            .is_err()
    );
}

fn team_fixture() -> tempfile::TempDir {
    let root = fixture();
    definition(root.path(), "subagents/general.md", "harness: pi", "");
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

const TEAM_ROLES: &str = "  - profile: worker\n    role: lead\n    owns: [Plan, Implement]\n  - profile: worker\n    role: judge\n    owns: [Review]";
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
            "extends: worker",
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
            &format!("harness: pi\nsmart-compact: {raw}"),
            "Craft.",
        );
        definition(
            root.path(),
            "agents/derived.md",
            "extends: worker",
            "Derived.",
        );
        definition(
            root.path(),
            "subagents/base.md",
            &format!("harness: pi\nsmart-compact: {raw}"),
            "Base.",
        );
        definition(root.path(), "subagents/child.md", "extends: base", "Child.");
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
                &format!("harness: pi\nsmart-compact: {raw}"),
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
        "harness: pi\nidle-compact: 100k",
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
        "harness: pi\ntimeout: 90m",
        "Base.",
    );
    definition(root.path(), "subagents/child.md", "extends: base", "Child.");
    definition(
        root.path(),
        "subagents/longer.md",
        "extends: base\ntimeout: 2h",
        "Longer.",
    );
    definition(root.path(), "subagents/plain.md", "harness: pi", "Plain.");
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
            &format!("harness: pi\ntimeout: {value}"),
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
        "harness: pi\ntimeout: 90m",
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
        "harness: claude\ntools: [Bash]\nkeep-warm: 2h",
        "Warm.",
    );
    definition(root.path(), "agents/heir.md", "extends: warm", "Heir.");
    definition(
        root.path(),
        "agents/cold.md",
        "extends: warm\nkeep-warm: off",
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
        Some(272_000),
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
            &format!("harness: claude\ntools: [Bash]\nkeep-warm: {value}"),
            "Cold.",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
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
            &format!("harness: claude\ntools: [Bash]\nkeep-warm: {value}"),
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
                &format!("harness: claude\ntools: [Bash]\nkeep-warm: {{while: '{clause}'}}"),
                "Solo.",
            );
            let loaded = load(
                root.path(),
                SkillCheck::Skip,
                &CommandsConfig::default(),
                &root.path().join("config.toml"),
                &crate::config::tiers::TierConfig::default(),
                Some(272_000),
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
            &format!("harness: pi\ntools: [{question}, read]"),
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
        "Pipeline. @lead @judge @all @rimz @leader @codex ${literal}",
    );
    let loaded = clean(root.path());
    let team = &loaded.teams.0["probe"];
    assert!(team.staged());
    assert!(team.consensus.is_empty());
    assert_eq!(team.leader.as_deref(), Some("lead"));
    assert_eq!(team.owner_of("Review"), Some("judge"));
    assert_eq!(team.roles[0].flip_compact, None);
    assert_eq!(team.roles[1].flip_compact, None);
    for role in &team.roles {
        let profile = &loaded.agent_profiles.0[&role.profile];
        assert_eq!(profile.agent, "claude");
        assert_eq!(profile.model.as_deref(), Some("opus"));
        assert_eq!(profile.auto_compact_default, Some(272_000));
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
            text: "Pipeline. @lead @judge @all @rimz @leader @codex ${literal}".to_owned()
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
        "extends: parent\ntraits: [own]\nbudget: 2\nmodel-reminder: false",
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

#[test]
fn a_profile_naming_rimz_wait_is_refused_with_its_two_replacements() {
    for entry in ["rimz-wait", "rimz-wait:always"] {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("harness: claude\ncapabilities: [read, {entry}]"),
            "",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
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
            Some(272_000),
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
            &format!("harness: claude\ncapabilities: [read, '{entry}']"),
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
                &format!("harness: claude\ntools: [Bash]\nmcps: [{mcps}]"),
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
                &format!("harness: claude\ncapabilities: [read]\n{key}: ['{plus}{entry}']"),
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
            &format!("harness: claude\ncapabilities: [read, '{entry}']"),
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
            &format!("harness: claude\ncapabilities: [read]\nmcps: ['{entry}']"),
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
    definition(root.path(), "agents/child.md", "extends: parent", "");
    definition(
        root.path(),
        "agents/cleared.md",
        "extends: parent\nmcps: null",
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
            &format!("harness: claude\ntools: [Bash]\nmcps: [{entry}]"),
            "",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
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
        "harness: claude\ntools: [Bash]\nmcps: [github:always, github]",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
                Some(272_000),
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
        "harness: claude\ntools: [Bash]",
        "Base.",
    );
    definition(
        root.path(),
        "agents/worker.md",
        "extends: base\nmodel: my-custom-id",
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
fn omitted_leader_defaults_to_first_role_in_layout() {
    for (fields, expected_leader) in [
        ("stages: [Plan, Implement, Review]", "lead"),
        ("leader: \"\"\nstages: [Plan, Implement, Review]", "lead"),
        ("leader: \"   \"\nstages: [Plan, Implement, Review]", "lead"),
        (
            "layout: judge,lead\nstages: [Plan, Implement, Review]",
            "judge",
        ),
        (
            "layout: term,judge+lead\nstages: [Plan, Implement, Review]",
            "judge",
        ),
        (
            "leader: lead\nlayout: judge,lead\nstages: [Plan, Implement, Review]",
            "lead",
        ),
    ] {
        let root = team_fixture();
        team_definition(root.path(), fields, TEAM_ROLES, "Pipeline.");
        let loaded = clean(root.path());
        let team = &loaded.teams.0["probe"];
        assert_eq!(
            team.leader.as_deref(),
            Some(expected_leader),
            "fields:\n{fields}"
        );
        for role in &team.roles {
            assert_eq!(
                tool_args(&loaded, &role.profile)
                    .iter()
                    .any(|arg| arg.contains("AskUserQuestion")),
                role.role == expected_leader,
                "fields:\n{fields}\nrole: {}",
                role.role
            );
        }
    }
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
            TEAM_ROLES.replace("profile: worker", "profile: general"),
            "Pipeline.",
            "agents only",
        ),
        (
            TEAM_STAGES,
            TEAM_ROLES.replace("profile: worker", "agent: worker"),
            "Pipeline.",
            "write `profile: worker`",
        ),
        (
            TEAM_STAGES,
            format!("{TEAM_ROLES}\n    agent: worker"),
            "Pipeline.",
            "write `profile: worker`",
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
            Some(272_000),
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
                Some(272_000),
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
                Some(272_000),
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
        "harness: droid\nmodel: custom",
        "",
    );
    definition(root.path(), "agents/child.md", "extends: parent", "");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
        "harness: deepseek\nmodel: deepseek-v4-pro",
        "",
    );
    let ds_loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
            &format!("harness: {kind}\ntools: [Read]"),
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
        "harness: kimi\nfast: true",
        "",
    );
    definition(
        root.path(),
        "agents/off.md",
        "harness: kimi\nfast: false",
        "",
    );
    definition(
        root.path(),
        "agents/swift.md",
        "harness: amp\nfast: true",
        "",
    );
    definition(
        root.path(),
        "agents/compacted.md",
        "harness: pi\nauto-compact: 200k",
        "",
    );
    definition(
        root.path(),
        "agents/steady.md",
        "extends: swift\nfast: false",
        "",
    );
    definition(
        root.path(),
        "agents/cleared.md",
        "extends: swift\nfast: auto",
        "",
    );
    for kind in ["amp", "opencode"] {
        definition(
            root.path(),
            &format!("agents/{kind}-parent.md"),
            &format!("harness: {kind}\neffort: high"),
            "",
        );
        definition(
            root.path(),
            &format!("agents/{kind}-child.md"),
            &format!("extends: {kind}-parent"),
            "",
        );
    }
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
        loaded.agent_profiles.0["compacted"].auto_compact.as_deref(),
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
        ("coder", "harness: pi\ncode-mode: on"),
        ("calm", "harness: pi\ncode-mode: off"),
        ("heir", "extends: coder"),
        ("steady", "extends: coder\ncode-mode: off"),
        ("cleared", "extends: coder\ncode-mode: auto"),
        ("legacy", "extends: coder\ncode-mode: unset"),
        ("agreeable", "harness: pi\ncode-mode: yes"),
        ("odd", "harness: pi\ncode-mode: sometimes"),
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
        Some(272_000),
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
        &TEAM_ROLES.replace("profile: worker", "profile: missing"),
        "Pipeline.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    let path = root.path().join("teams/probe.md");
    for name in ["renamed", "renamed.lead", "renamed.judge"] {
        assert_eq!(loaded.failed[name], BTreeSet::from([path.clone()]));
    }
    for handle in ["lead", "judge"] {
        assert!(loaded.errors.iter().any(|error| error.path == path && error.cause == DefinitionCause::Invalid && error.message == format!("team 'renamed' role '{handle}' selects unknown profile 'missing'; team roles can select definitions from agents only")));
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
        Some(272_000),
    );
    assert_eq!(loaded.failed["probe"], BTreeSet::from([path]));
}

#[test]
fn team_roles_distinguish_failed_agents_from_unknown_agents() {
    let root = team_fixture();
    definition(
        root.path(),
        "agents/worker.md",
        "extends: missing",
        "Worker.",
    );
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
        assert!(error.message.contains("selects failed profile 'worker'"));
    }
}

#[test]
fn duplicate_agent_names_record_both_sources_in_one_namespace() {
    let root = fixture();
    for file in ["first", "second"] {
        definition(
            root.path(),
            &format!("agents/{file}.md"),
            "name: duplicate\nharness: pi",
            "",
        );
    }
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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

const REFLECT_ROLES: &str = "  - profile: worker\n    role: lead\n    owns: [Plan, Implement]\n  - profile: plain\n    role: aide\n  - profile: worker\n    role: judge\n    owns: [Review, Reflect]";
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
            Some(272_000),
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
fn team_handle_scan_skips_fences_emails_and_scoped_packages() {
    let root = team_fixture();
    write(
        root.path(),
        "traits/rules.md",
        "Contact ops.team+alerts@example.com or `@types/node`.\n\
         ```python\n\
         @dataclass\n\
         # @ghost\n\
         ```\n",
    );
    let body = "\
Ping @lead, `@judge`, @all, @leader, @rimz, and @claude.
Mail user@example.com, first.last+tag@example.com, foo_@host, foo-@host, foo.@host, foo+@host.
Clone git@github.com:org/repo.git and install @scope/pkg or `@rimio/cli`.

```python
@dataclass
def check():
    return '@ghost'
```

````markdown
```text
@ghost
```
````

~~~sh
echo @ghost
~~~

- Example in a list:
  ```rust
  @ghost
  ```
";
    team_definition(
        root.path(),
        &format!("{TEAM_STAGES}\nconsensus: [rules]"),
        TEAM_ROLES,
        body,
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    assert!(loaded.teams.0.contains_key("probe"));
}

#[test]
fn team_handle_scan_still_refuses_inline_code_and_post_fence_typos() {
    let root = team_fixture();
    write(root.path(), "traits/loud.md", "Notify `@ghost` on failure.");

    let run = |extra: &str, body: &str| {
        team_definition(
            root.path(),
            &format!("{TEAM_STAGES}{extra}"),
            TEAM_ROLES,
            body,
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        );
        assert!(
            !loaded.teams.0.contains_key("probe"),
            "expected refusal for extra={extra:?} body={body:?}"
        );
        assert_eq!(loaded.errors.len(), 1, "{:#?}", loaded.errors);
        assert_eq!(
            loaded.errors[0].message, "team 'probe' references undeclared handle '@ghost'",
            "extra={extra:?} body={body:?}"
        );
    };

    run("", "Hand off to `@ghost` after checks.");
    run("", "Hand off to ```@ghost``` after checks.");
    run("", "```@ghost``` on its own line.");
    run("", "```python\n@dataclass\n```\nPing @ghost.");
    run("", "~~~sh\n@ignored\n~~~\nPing `@ghost`.");
    run("\nconsensus: [loud]", "Pipeline.");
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
        "  - profile: worker\n    role: lead\n    owns: [Plan, Implement, Reflect]\n  - profile: worker\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = load(
        home.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
        Some(272_000),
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
        Some(272_000),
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
        Some(272_000),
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
            "harness: claude\nmodel: custom\ntools: [Bash]",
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
            "harness: pi\nmodel: custom",
            "pi",
            "custom",
            "xhigh",
        ),
        (
            "written",
            "harness: claude\neffort: low\nmode: plan\ntools: [Bash]",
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
        assert_eq!(profile.auto_compact_default, Some(272_000));
        assert_eq!(
            crate::harness::spec::resolve_spec_with_selection(
                Some(name),
                &loaded.agent_profiles,
                &loaded.agent_profiles,
                &CommandsConfig::default(),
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
    assert_eq!(profile.tools.as_ref().unwrap().bases(), ["Bash", "Read"]);
    assert_eq!(tool_args(&loaded, "worker"), ["--tools", "Bash,Read"]);
    for render in builds_for_tier_and_multi_provider_kinds(profile).values() {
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
            &format!("harness: {kind}\nmodel: sonnet"),
            "",
        );
        definition(
            root.path(),
            "agents/pi-child.md",
            "extends: pi-sonnet\nmodel: haiku",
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
        "harness: pi\nmodel: sonnet",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: pi-sonnet\n    role: lead\n    owns: [Plan]\n  - profile: pi-sonnet\n    role: code\n    model: sonnet\n    tools: []\n    owns: [Implement]\n  - profile: pi-sonnet\n    role: review\n    owns: [Review]",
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
    definition(root.path(), "subagents/general.md", "harness: pi", "");
    write(root.path(), "traits/asking.md", "Ask well.");
    write(root.path(), "traits/writing.md", "Write well.");
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Bash, Skill]\nskills: [one]\nsubagents: [general]\nbudget: 2.5\nmodel-reminder: false\ntraits: [asking]\nenv:\n  PARENT_ONLY: \"1\"\n  OVERRIDE: parent\n  CLEAR_ME: set",
        "Parent\n\n${traits}",
    );
    definition(
        root.path(),
        "agents/child.md",
        "extends: parent\neffort: low\nauto-compact: 200000\ntraits: [writing]\nskills: null\nsubagents: null\nenv:\n  OVERRIDE: child\n  CLEAR_ME: \"\"\n  CHILD_ONLY: 2",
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
        child.env,
        BTreeMap::from([
            ("CHILD_ONLY".to_owned(), "2".to_owned()),
            ("CLEAR_ME".to_owned(), String::new()),
            ("OVERRIDE".to_owned(), "child".to_owned()),
            ("PARENT_ONLY".to_owned(), "1".to_owned()),
        ])
    );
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
    definition(root.path(), "agents/child.md", "extends: parent", "Child.");
    definition(root.path(), "agents/independent.md", "harness: pi", "");
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
    definition(root.path(), "subagents/foreign.md", "harness: pi", "");
    for (fields, expected) in [
        ("model: custom", "model 'custom' names no runtime"),
        ("", "it sets no model"),
        ("extends: missing", "follows unknown profile 'missing'"),
        ("extends: foreign", "rimz resolves `extends` within agents"),
        (
            "extends: probe",
            "follows itself through `extends` (probe -> probe)",
        ),
        (
            "harness: claude\nmodel: astra\ntools: []",
            "runs on 'claude' but model 'astra' runs on 'codex'",
        ),
        (
            "harness: codex\nmodel: opus[1m]\ntools: []",
            "runs on 'codex' but model 'opus[1m]' runs on 'claude'",
        ),
        (
            "model: astra",
            "lists neither `capabilities` nor `tools`, which codex needs; write one",
        ),
    ] {
        definition(root.path(), "agents/probe.md", fields, "");
        error(root.path(), expected);
    }
    definition(root.path(), "agents/probe.md", "extends: other", "");
    definition(root.path(), "agents/other.md", "extends: probe", "");
    error(root.path(), "other -> probe -> other");
}

#[test]
fn bracketed_model_infers_provider_and_tier_hint() {
    let root = fixture();
    definition(
        root.path(),
        "agents/wide.md",
        "model: opus[1m]\ntools: [Read]",
        "",
    );
    let loaded = clean(root.path());
    let profile = &loaded.agent_profiles.0["wide"];
    assert_eq!(profile.agent, "claude");
    assert_eq!(profile.model.as_deref(), Some("opus[1m]"));

    let tiers: crate::config::tiers::TierConfig =
        toml::from_str("senior = ['opus[1m]', 'astra']").unwrap();
    definition(root.path(), "agents/wide.md", "model: opus[1m]", "");
    let failed = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &tiers,
        Some(272_000),
    );
    assert_eq!(failed.errors.len(), 1, "{:?}", failed.errors);
    let msg = &failed.errors[0].message;
    assert!(msg.contains("which claude needs"), "{msg}");
    assert!(
        msg.contains("use `tier: senior` to allow another model or family"),
        "{msg}"
    );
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
            "---\ndescription: Probe\nagent: claude\n---",
            "`harness: claude`",
        ),
        (
            "---\ndescription: Probe\nagent: parent\n---",
            "`extends: parent`",
        ),
        ("---\ndescription: Probe\nagent: null\n---", "`harness:`"),
        ("---\ndescription: Probe\nagent: 7\n---", "`extends:`"),
        (
            "---\ndescription: Probe\nharness: pi\nagent: claude\n---",
            "`harness: claude`",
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

    for (text, expected) in [
        ("---\nmodel: astra\n---", "has no non-empty `description:`"),
        (
            "---\ndescription: |\n  first\n  second\n---",
            "has a multi-line `description:`; keep it to one line",
        ),
        (
            "---\n[one, two]\n---",
            "frontmatter is not a mapping or is malformed at line 2, column 1: expected mapping start",
        ),
        (
            "---\ndescription: [unclosed\n---",
            "frontmatter is not a mapping or is malformed at line 2, column 14: unclosed bracket '['",
        ),
        (
            "---\ndescription: Probe\nmode: wrong\n---",
            "malformed frontmatter at line 3, column 7: unknown variant `wrong`, expected one of `auto`, `auto-approve`, `ask`, `yolo`, `plan`",
        ),
        (
            "---\ndescription: Probe\nidle-compact: bogus\n---",
            "malformed frontmatter at line 3, column 15: idle_compact takes off or a positive token floor in digits or k, such as 100k or 1000k",
        ),
        (
            "---\ndescription: Probe\nsmart-compact: bogus\n---",
            "malformed frontmatter at line 3, column 16: smart-compact takes a token count such as '200k', a percentage such as '70%', or 'off'",
        ),
    ] {
        write(root.path(), "agents/probe.md", text);
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        );
        let path = root.path().join("agents/probe.md");
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected error for {text:?}, got {:?}", loaded.errors));
        assert_eq!(err.message, expected, "for {text:?}");
    }

    {
        write(
            root.path(),
            "agents/probe.md",
            "---\n\"expected one of agent, foo\": 1\n\"expected one of agent, foo\": 2\n---",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        );
        let path = root.path().join("agents/probe.md");
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected duplicate-key error, got {:?}", loaded.errors));
        assert!(
            err.message
                .starts_with("frontmatter is not a mapping or is malformed at line 3, column 1:")
                && err.message.contains("expected one of agent, foo"),
            "pre-pass error must not strip text inside a duplicate key: {}",
            err.message
        );
    }
    {
        write(
            root.path(),
            "agents/probe.md",
            "---\ndescription: Probe\n\"expected one of agent, foo\": 1\n---",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        );
        let path = root.path().join("agents/probe.md");
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected unknown-field error, got {:?}", loaded.errors));
        let list = err
            .message
            .strip_prefix(
                "malformed frontmatter at line 3, column 1: unknown field `expected one of agent, foo`, expected one of ",
            )
            .unwrap_or_else(|| panic!("unexpected unknown-field message: {:?}", err.message));
        let fields: Vec<&str> = list
            .split(", ")
            .map(|entry| entry.trim().trim_matches('`'))
            .collect();
        assert!(
            fields.contains(&"harness") && fields.contains(&"extends"),
            "expected harness/extends in {fields:?}"
        );
        assert!(
            !fields.contains(&"agent") && !fields.contains(&"meka"),
            "unknown-field list must exclude retired keys: {}",
            err.message
        );
    }
}

#[test]
fn names_and_kind_bases_are_validated() {
    let root = fixture();
    for name in ["claude", "a.b", "a/b", ""] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("name: '{name}'\nharness: pi"),
            "",
        );
        assert!(
            !load(
                root.path(),
                SkillCheck::Skip,
                &CommandsConfig::default(),
                &root.path().join("config.toml"),
                &crate::config::tiers::TierConfig::default(),
                Some(272_000),
            )
            .errors
            .is_empty()
        );
    }
    definition(
        root.path(),
        "agents/probe.md",
        "name: duplicate\nharness: pi",
        "",
    );
    definition(
        root.path(),
        "subagents/probe.md",
        "name: duplicate\nharness: pi",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
    error(root.path(), "a harness base runs on its own kind");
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
        Some(272_000),
    );
    assert_eq!(
        loaded.failed["claude"],
        BTreeSet::from([root.path().join("agents/claude.md")])
    );
}

#[test]
fn home_definition_checks_name_and_claims_collision_before_frontmatter() {
    let root = fixture();
    write(root.path(), "agents/worker.md", "No frontmatter here.\n");
    definition(
        root.path(),
        "subagents/worker.md",
        "harness: claude",
        "Valid subagent.",
    );
    write(root.path(), "agents/peer.md", "No frontmatter here.\n");

    let loaded = load_checked(root.path());
    assert!(!loaded.agent_profiles.0.contains_key("worker"));
    assert!(!loaded.subagent_profiles.0.contains_key("worker"));
    assert_eq!(
        loaded.failed.get("worker"),
        Some(&BTreeSet::from([
            root.path().join("agents/worker.md"),
            root.path().join("subagents/worker.md"),
        ]))
    );
    assert!(
        loaded.errors.iter().any(|err| {
            err.path == root.path().join("subagents/worker.md")
                && err.message.contains("declared by both")
        }),
        "missing-frontmatter agents/worker.md must claim `worker` ahead of frontmatter split: {:?}",
        loaded.errors
    );

    let peer_path = root.path().join("agents/peer.md");
    let peer_error = loaded
        .errors
        .iter()
        .find(|err| err.path == peer_path)
        .unwrap_or_else(|| panic!("expected peer error: {:?}", loaded.errors));
    assert!(
        peer_error.message.contains("peer") && !peer_error.message.contains("frontmatter"),
        "reserved name must fail before frontmatter split: {peer_error}"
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
                        "{kind} takes no system prompt, so this harness base can never reach a launch; delete {}",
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
                            "harness: {kind}{}",
                            if kind == "claude" { "\ntools: []" } else { "" }
                        ),
                        body,
                    );
                    let loaded = load_checked(root.path());
                    actual.push(loaded.errors.into_iter().find(|error| error.path == path));
                    let reason = if kind == "claude" {
                        format!(
                            "runs on {kind}, whose harness base {} failed to load; fix that file",
                            base.display()
                        )
                    } else {
                        format!(
                            "runs on {kind}, which takes no system prompt; its harness base {} failed to load — delete that file",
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

    let root = fixture();
    let path = root.path().join("agents/spender.md");
    definition(
        root.path(),
        "agents/spender.md",
        "harness: claude\ntools: [Read]\nbudget: oops",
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
        definition(root.path(), "agents/worker.md", "harness: amp", "");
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
        "---\ndescription: Worker\nharness: codex\ntier: senior\ntools: [Bash]\n---\nWork.",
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
            "runs on claude, whose harness base {} failed to load; fix that file",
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
        "harness: antigravity\ntools: [Bash]",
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
    definition(root.path(), "agents/worker.md", "harness: antigravity", "");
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
        "harness: agy\ntools: [Read]",
        "Agy base.",
    );
    definition(home.path(), "agents/one.md", "harness: agy", "");
    definition(home.path(), "agents/two.md", "harness: antigravity", "");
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
            "harness base for antigravity is declared by both {} and {}",
            agy.display(),
            home.path().join("agents/antigravity.md").display()
        ),
    );
    error(home.path(), "runs on antigravity, whose harness base");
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
        "harness base has no prompt body — write the system prompt every antigravity definition",
    );
    error(
        home.path(),
        &format!(
            "runs on antigravity, whose harness base {} failed to load; fix that file",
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
        ("claude-on-agy", "harness: agy\nmodel: claude-opus-4-6"),
        (
            "claude-on-antigravity",
            "harness: antigravity\nmodel: claude-opus-4-6",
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
    definition(root.path(), "agents/gp.md", "harness: agy", "");
    definition(
        root.path(),
        "agents/child.md",
        "extends: gp\nmodel: claude-opus-4-6\ntools: [Bash]",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: short\n    role: lead\n    model: claude-opus-4-6\n    tools: [Bash]\n    owns: [Plan, Implement]\n  - profile: claude-on-agy\n    role: judge\n    owns: [Review]",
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
        "harness: codex\nmodel: claude-opus-4-6\ntools: [Bash]",
        "",
    );
    error(
        root.path(),
        "runs on 'codex' but model 'claude-opus-4-6' runs on 'claude'",
    );
}

#[test]
fn grok_models_route_to_grok_and_preserve_model_clients() {
    let root = fixture();
    for (name, fields) in [
        ("direct", "model: grok-4.7"),
        ("older", "model: grok-4.6"),
        ("variant", "model: grok-4.7[fast]"),
        ("explicit-grok", "harness: grok\nmodel: grok-4.7"),
        (
            "codex-parent",
            "harness: codex\nmodel: astra\ntools: [Read]",
        ),
        ("grok-child", "extends: codex-parent\nmodel: grok-4.7"),
        ("pi-grok", "harness: pi\nmodel: grok-4.7"),
        ("opencode-grok", "harness: opencode\nmodel: grok-4.7"),
    ] {
        definition(root.path(), &format!("agents/{name}.md"), fields, "");
    }
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: codex-parent\n    role: lead\n    model: grok-4.7\n    owns: [Plan, Implement]\n  - profile: pi-grok\n    role: judge\n    model: grok-4.6\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = clean(root.path());
    let roles = &loaded.teams.0["probe"].roles;
    let kinds = [
        "direct",
        "older",
        "variant",
        "explicit-grok",
        "grok-child",
        "pi-grok",
        "opencode-grok",
        roles[0].profile.as_str(),
        roles[1].profile.as_str(),
    ]
    .map(|name| loaded.agent_profiles.0[name].agent.as_str());
    assert_eq!(
        kinds,
        [
            "grok", "grok", "grok", "grok", "grok", "pi", "opencode", "grok", "pi"
        ]
    );
    assert_eq!(
        loaded.agent_profiles.0["direct"].model.as_deref(),
        Some("grok-4.7")
    );
    assert_eq!(loaded.agent_profiles.0["direct"].effort, None);

    let bad_codex = fixture();
    definition(
        bad_codex.path(),
        "agents/mismatch.md",
        "harness: codex\nmodel: grok-4.7\ntools: [Read]",
        "",
    );
    error(
        bad_codex.path(),
        "runs on 'codex' but model 'grok-4.7' runs on 'grok'",
    );

    let bad_grok = fixture();
    definition(
        bad_grok.path(),
        "agents/foreign.md",
        "harness: grok\nmodel: claude-opus-4-6",
        "",
    );
    error(
        bad_grok.path(),
        "runs on 'grok' but model 'claude-opus-4-6' runs on 'claude'",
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
            "harness: amp",
            "Craft.",
        );
        definition(
            root.path(),
            &format!("{namespace}/child.md"),
            "extends: worker",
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
    definition(root.path(), "agents/worker.md", "harness: amp", "");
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
    definition(root.path(), "agents/worker.md", "harness: amp", "");
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: worker\n    role: lead\n    owns: [Plan, Implement]\n    tier: senior\n    tools: [Bash]\n  - profile: worker\n    role: judge\n    owns: [Review]\n    tier: senior\n    tools: [Bash]",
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
    definition(root.path(), "agents/runner.md", "harness: amp", "");
    assert!(clean(root.path()).agent_profiles.0.contains_key("runner"));
    definition(root.path(), "agents/runner.md", "harness: opencode", "");
    definition(root.path(), "agents/opencode.md", "", "OpenCode base.");
    let loaded = clean(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert!(loaded.agent_profiles.0.contains_key("runner"));
    definition(root.path(), "agents/mm.md", "harness: minimax", "");
    definition(root.path(), "agents/mcode.md", "budget: 5", "MiniMax base.");
    let loaded = clean(root.path());
    assert!(loaded.agent_profiles.0["minimax"].kind_base);
    assert_eq!(loaded.agent_profiles.0["mm"].budget.as_deref(), Some("5"));
    std::fs::remove_file(root.path().join("agents/mcode.md")).unwrap();
    std::fs::remove_file(root.path().join("agents/mm.md")).unwrap();
    definition(root.path(), "agents/opencode.md", "", "${traits}");
    error(
        root.path(),
        "harness base has no prompt body — write the system prompt every opencode definition",
    );
    error(
        root.path(),
        &format!(
            "runs on opencode, whose harness base {} failed to load; fix that file",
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
        Some(272_000),
    );
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    assert!(loaded.agent_profiles.0.contains_key("worker"));
    assert!(loaded.teams.0.contains_key("probe"));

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
        Some(272_000),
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
    definition(root.path(), "subagents/helper.md", "harness: claude", "");
    definition(
        root.path(),
        "agents/planner.md",
        "harness: claude\ntools: [Bash]\nsubagents: [helper]",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
        let scoped: Vec<_> = names
            .iter()
            .map(|name| traits::ScopedTrait {
                name: (*name).to_owned(),
                scope: traits::TraitScope::Machine,
            })
            .collect();
        let empty_held = BTreeMap::new();
        traits::render(
            root.path(),
            &sources.claims["traits"],
            &sources.claims["traits"],
            &empty_held,
            &source,
            body,
            &scoped,
            |_, path: &Path| catalog.read_text(path),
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
            &format!("harness: {kind}{tools}"),
            "",
        );
    }
    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: []\nauto-compact: 200k",
        "",
    );
    definition(root.path(), "agents/child.md", "extends: parent", "");
    for default in [Some(272_000), Some(300_000), None] {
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
            let name = format!("{kind}-worker");
            let profile = &loaded.agent_profiles.0[&name];
            assert_eq!(profile.auto_compact_default, default, "{kind}");
            let cell = crate::harness::spec::resolve_spec_with_selection(
                Some(&name),
                &loaded.agent_profiles,
                &loaded.agent_profiles,
                &CommandsConfig::default(),
                &crate::config::TeamsConfig::default(),
                crate::config::Selection::default(),
            )
            .unwrap()
            .agent_cells()
            .next()
            .unwrap()
            .clone();
            let want = match (kind, default) {
                ("claude" | "codex" | "antigravity" | "pi", Some(n)) => Some(n.to_string()),
                _ => None,
            };
            actual.push((kind, cell.auto_compact));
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
    definition(root.path(), "subagents/child.md", "harness: pi", "");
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
    definition(root.path(), "subagents/general.md", "harness: pi", "");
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
        "harness: pi\nsubagents: []",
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
        "harness: pi\ntools: [Read]\nskills: []",
        "",
    );
    error(root.path(), "lists no Skill tool");
    definition(
        root.path(),
        "agents/probe.md",
        "harness: grok\ntools: [Read]\nskills: [one]",
        "",
    );
    error(root.path(), "lists no Skill tool");
    for unapplied in ["[]", "[Nope]"] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("harness: grok\ntools: {unapplied}\nskills: [one]"),
            "",
        );
        assert_eq!(
            clean(root.path()).agent_profiles.0["probe"].skills,
            Some(vec!["one".parse().unwrap()]),
            "{unapplied}"
        );
    }
    definition(
        root.path(),
        "agents/probe.md",
        "harness: pi\nskills: null",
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
            &format!("harness: {kind}\n{fields}\nskills: [one]"),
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
        "harness: claude\ntools: [Skill]\nskills: [packed]",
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
        "harness: claude\ntools: []",
        "Helper.",
    );
    definition(
        pack.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Bash]\ntraits: [shared]",
        "Parent ${traits}",
    );
    definition(
        pack.path(),
        "agents/worker.md",
        "extends: parent\nsubagents: [helper]",
        "Worker.",
    );
    definition(
        pack.path(),
        "agents/follower.md",
        "extends: crew:parent",
        "",
    );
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
        "harness: claude\ntools: [Read]\ntraits: [shared]",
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
        "harness: claude\ntools: []",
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
                "---\ndescription: Pack\nharness: claude\ntools: []\n---\nPack.",
            );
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
        ("agents", "worker", ItemType::Agents, "extends: worker", ""),
        (
            "subagents",
            "helper",
            ItemType::Subagents,
            "harness: claude\ntools: []\nsubagents: [helper]",
            "",
        ),
        (
            "teams",
            "probe",
            ItemType::Teams,
            "harness: claude\ntools: []",
            "",
        ),
        (
            "traits",
            "shared",
            ItemType::Traits,
            "harness: claude\ntools: []\ntraits: [shared]",
            "${traits}",
        ),
        (
            "agents",
            "claude",
            ItemType::Agents,
            "harness: claude\ntools: []",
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
                    definition(source.path(), &file, "harness: claude\ntools: []", "");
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
    definition(home.path(), "subagents/general.md", "harness: pi", "");
    let one = linked_pack(home.path(), "one");
    let two = linked_pack(home.path(), "two");
    definition(
        one.path(),
        "subagents/helper.md",
        "harness: claude\nmodel: opus\ntools: [Read]",
        "Shipped helper.",
    );
    definition(
        home.path(),
        "subagents/helper.md",
        "extends: one:helper",
        "",
    );
    write(home.path(), "traits/shared.md", "Home trait.");
    definition(
        home.path(),
        "agents/ancestor.md",
        "harness: claude\ntools: [Read]\nmodel: opus",
        "Ancestor.",
    );
    for source in [&one, &two] {
        definition(
            source.path(),
            "agents/worker.md",
            "extends: ancestor\ntools: [Bash, Skill]\ntraits: [shared]\nskills: []\nsubagents: [general]",
            "Pack ${traits}",
        );
    }
    definition(
        home.path(),
        "agents/worker.md",
        "extends: one:worker\ntools: [Skill]\nsubagents: null",
        "Home worker.",
    );
    definition(
        home.path(),
        "agents/conflicted.md",
        "extends: two:worker",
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
    definition(pack.path(), "agents/excluded.md", "harness: pi", "");
    definition(pack.path(), "agents/failed.md", "extends: missing", "");
    definition(pack.path(), "agents/cycle.md", "extends: probe", "");
    definition(
        pack.path(),
        "agents/effort.md",
        "harness: pi\neffort: +1",
        "",
    );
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
                &format!("extends: {parent}"),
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
    definition(
        pack.path(),
        "agents/worker.md",
        "harness: pi",
        "Pack worker.",
    );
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
        "harness: pi\ntraits: [README, AGENTS, CLAUDE]",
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
        "harness: claude\ntools: []",
        "",
    );
    write(pack.path(), "traits/shared.md", "Trait.");
    definition(pack.path(), "subagents/helper.md", "harness: pi", "");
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
                && error.message.contains("harness base")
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
        "harness: claude\ntools: []\ntraits: [broken]",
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
    definition(healthy.path(), "agents/worker.md", "harness: pi", "");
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
            "harness: pi\nkeep-warm:\n  max: 2h\n  while: team.stage!=Done",
            "a solo definition has no board",
        ),
        (
            "subagents",
            "kid",
            "harness: pi\nsubagents: [other]",
            "which only a direct profile takes",
        ),
        (
            "agents",
            "boss",
            "harness: pi\nsubagents: [nobody]",
            "nobody",
        ),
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
fn hook_trust_fix_uses_standalone_launch_for_team_seat_resumes() {
    let root = fixture();
    definition(
        root.path(),
        "agents/sol.md",
        "harness: codex\ntools: []",
        "",
    );
    write(
        root.path(),
        "teams/forge.md",
        "---\nlayout: coder\nleader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: sol, owns: [Build]}\n---\nWork.",
    );
    let loaded = clean(root.path());
    let work: crate::ids::LoginName = "work".parse().unwrap();
    let default = crate::ids::LoginName::default();
    let mut agent = crate::testkit::agent_state("codex", "session", jiff::Timestamp::UNIX_EPOCH);
    agent.name = Some("worker".into());
    agent.profile = Some("sol".into());
    let fix =
        |agent: &crate::agents::AgentState, profiles, action, standalone_account, flag_account| {
            hook_trust_fix(
                &agent.kind,
                agent.profile.as_deref(),
                profiles,
                standalone_account,
                false,
                Some((agent, action, flag_account)),
            )
        };
    for action in ["resume", "restart", "fork"] {
        assert_eq!(
            fix(&agent, Some(&loaded.agent_profiles), action, None, None),
            format!("rimz agents {action} @worker")
        );
    }
    assert_eq!(
        fix(&agent, None, "restart", None, Some(&work)),
        "rimz agents restart @worker --account work"
    );
    assert_eq!(
        fix(&agent, None, "resume", None, Some(&default)),
        "rimz agents resume @worker --account default"
    );
    assert_eq!(
        fix(
            &agent,
            Some(&loaded.agent_profiles),
            "resume",
            Some(&work),
            None
        ),
        "rimz agents resume @worker"
    );
    agent.team = Some("forge".into());
    agent.role = Some("coder".into());
    assert_eq!(
        fix(&agent, Some(&loaded.agent_profiles), "resume", None, None),
        "rimz agents codex"
    );
    assert_eq!(
        fix(
            &agent,
            Some(&loaded.agent_profiles),
            "resume",
            Some(&work),
            None,
        ),
        "rimz agents codex --account work"
    );
    assert_eq!(
        fix(
            &agent,
            Some(&loaded.agent_profiles),
            "resume",
            None,
            Some(&work),
        ),
        "rimz agents codex"
    );
    assert_eq!(fix(&agent, None, "resume", None, None), "rimz agents codex");
    for action in ["restart", "fork"] {
        assert_eq!(
            fix(
                &agent,
                Some(&loaded.agent_profiles),
                action,
                Some(&work),
                None
            ),
            format!("rimz agents {action} @worker")
        );
    }
    agent.profile = None;
    assert_eq!(
        fix(&agent, Some(&loaded.agent_profiles), "resume", None, None),
        "rimz agents codex"
    );
    agent.team = None;
    agent.role = None;
    agent.profile = Some("forge.coder".into());
    assert_eq!(
        fix(&agent, Some(&loaded.agent_profiles), "resume", None, None),
        "rimz agents codex"
    );
    assert_eq!(
        fix(
            &agent,
            Some(&loaded.agent_profiles),
            "resume",
            Some(&work),
            None,
        ),
        "rimz agents codex --account work"
    );
    agent.profile = Some("missing.seat".into());
    assert_eq!(
        fix(&agent, Some(&loaded.agent_profiles), "resume", None, None),
        "rimz agents codex"
    );
    assert_eq!(
        hook_trust_fix(
            &agent.kind,
            Some("sol"),
            Some(&loaded.agent_profiles),
            None,
            false,
            None,
        ),
        "rimz agents sol"
    );
    assert_eq!(
        hook_trust_fix(
            &agent.kind,
            Some("land~triager"),
            Some(&loaded.agent_profiles),
            None,
            false,
            None,
        ),
        "rimz agents codex"
    );
}

#[test]
fn hook_trust_fix_falls_back_to_refused_kind_and_pins_account() {
    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\nharness: claude\n---\nBase.",
    );
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Codex base\nharness: codex\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/sol.md",
        "harness: codex\ntools: []",
        "",
    );
    definition(
        root.path(),
        "agents/worker.md",
        "harness: claude\ntools: []",
        "",
    );
    definition(
        root.path(),
        "agents/routed.md",
        "harness: codex\ntier: senior\ntools: []",
        "",
    );
    definition(
        root.path(),
        "agents/shadowed.md",
        "harness: codex\ntools: []",
        "",
    );
    definition(
        root.path(),
        "agents/broken.md",
        "harness: no-such-harness\ntools: []",
        "",
    );
    definition(
        root.path(),
        "subagents/scout.md",
        "harness: codex\ntools: []",
        "",
    );
    write(
        root.path(),
        "teams/solo.md",
        "---\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: sol, owns: [Build]}\n---\nWork.",
    );
    write(
        root.path(),
        "teams/forge.md",
        "---\nlayout: coder\nleader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: worker, owns: [Build]}\n---\nWork.",
    );
    write(
        root.path(),
        "teams/routed_team.md",
        "---\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: routed, owns: [Build]}\n---\nWork.",
    );
    let project = tempfile::tempdir().unwrap();
    write(
        project.path(),
        ".rimz/agents/shadowed.md",
        "---\ndescription: Shadow.\n---\n",
    );
    crate::trust::grant_with_roots(project.path(), root.path()).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), root.path()).unwrap();
    assert!(
        !effective.profiles.0.contains_key("broken")
            && effective.definition_failure_for("broken").is_some(),
        "expected broken profile failure, got notices: {:?}",
        machine.notices.definition_errors
    );
    assert!(
        effective.profiles.failed("~shadowed").is_some(),
        "expected failed repo shadow for shadowed"
    );
    assert_eq!(effective.profiles.0["routed"].agent, "codex");
    assert!(effective.subagent_profiles.0.contains_key("scout"));
    let codex = crate::ids::AgentKind::new_unchecked("codex");
    let work: crate::ids::LoginName = "work".parse().unwrap();
    let default = crate::ids::LoginName::default();
    let profiles = &effective.profiles;
    let cases = [
        (
            "same-kind profile",
            Some("sol"),
            Some(profiles),
            None,
            "rimz agents sol",
        ),
        (
            "same-kind profile with account",
            Some("sol"),
            Some(profiles),
            Some(&work),
            "rimz agents sol --account work",
        ),
        (
            "cross-harness profile",
            Some("worker"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "cross-harness profile with named account",
            Some("worker"),
            Some(profiles),
            Some(&work),
            "rimz agents codex --account work",
        ),
        (
            "cross-harness profile with default account",
            Some("worker"),
            Some(profiles),
            Some(&default),
            "rimz agents codex --account default",
        ),
        (
            "other harness base",
            Some("claude"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "same harness base",
            Some("codex"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "tiered same-kind profile",
            Some("routed"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "matching seat",
            Some("solo.lead"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "matching seat with account",
            Some("solo.lead"),
            Some(profiles),
            Some(&work),
            "rimz agents codex --account work",
        ),
        (
            "mismatched seat",
            Some("forge.coder"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "tiered seat",
            Some("routed_team.lead"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "subagent-only profile",
            Some("scout"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "failed machine profile",
            Some("broken"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "failed repo shadow",
            Some("shadowed"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "unknown profile",
            Some("missing"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "unknown seat",
            Some("missing.seat"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "embedded profile",
            Some("land~triager"),
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "no profile",
            None,
            Some(profiles),
            None,
            "rimz agents codex",
        ),
        (
            "no profiles table",
            Some("sol"),
            None,
            None,
            "rimz agents codex",
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, profile, table, account, _)| {
            (
                *label,
                hook_trust_fix(&codex, *profile, *table, *account, false, None),
            )
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, _, _, expected)| (*label, (*expected).to_owned()))
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(
        hook_trust_fix(&codex, Some("sol"), Some(profiles), None, true, None),
        "rimz agents codex"
    );
    assert_eq!(
        hook_trust_fix(&codex, Some("sol"), Some(profiles), Some(&work), true, None),
        "rimz agents codex --account work"
    );
}

#[test]
fn kind_bases_take_every_profile_field_and_refuse_by_name() {
    use crate::agents::Toggle::{Auto, On};

    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Base\nharness: claude\nfast: on\ncode-mode: auto\neffort: low\nauto-compact: 300k\nmodel: opus\ntools: [Bash, Skill]\nenv: { BASE_ONLY: \"claude\", BASE_NUM: 1 }\n---\nBase.",
    );
    write(
        root.path(),
        "agents/minimax.md",
        "---\ndescription: Base\nharness: mcode\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/worker.md",
        "harness: claude",
        "Worker.",
    );
    let loaded = clean(root.path());
    let expected_base_env = BTreeMap::from([
        ("BASE_NUM".to_owned(), "1".to_owned()),
        ("BASE_ONLY".to_owned(), "claude".to_owned()),
    ]);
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
                &base.env,
            ),
            (
                true,
                Some(On),
                Some(Auto),
                Some("low"),
                Some("300k"),
                Some("opus"),
                Some(["Bash".to_owned(), "Skill".to_owned()].as_slice()),
                &expected_base_env,
            )
        );
        assert!(profiles.0["minimax"].kind_base);
        assert!(profiles.0["minimax"].env.is_empty());
    }
    assert!(
        loaded.agent_profiles.0["worker"].env.is_empty(),
        "harness base env must not fold into dependent profiles at load"
    );
    assert!(
        loaded.agent_profiles.0["worker"]
            .definition
            .as_ref()
            .unwrap()
            .built_in_base("opencode")
            .unwrap()
            .env
            .is_empty(),
        "built-in harness base carries empty env"
    );
    std::fs::remove_file(root.path().join("agents/worker.md")).unwrap();

    definition(
        root.path(),
        "subagents/broken.md",
        "harness: pi\neffort: +1",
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
            "sets `tier:`, but a harness base runs on its own kind; name a model in `model:`, or set \
             the tier on a profile"
                .to_owned(),
        ),
        (
            "harness: codex",
            "names `harness: codex`, but a harness base runs on its own kind; `harness:` may name only \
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
        let loaded = load_dropping_errors_at(root.path(), &root.path().join("subagents/broken.md"));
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

fn load_dropping_errors_at(root: &Path, expected: &Path) -> LoadedDefinitions {
    let mut loaded = load(
        root,
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    loaded.errors.retain(|error| error.path != expected);
    loaded
}

#[test]
fn kind_base_fields_fill_what_each_chain_leaves_unset_per_namespace_and_kind() {
    let root = fixture();
    definition(root.path(), "subagents/general.md", "harness: pi", "");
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
    definition(root.path(), "agents/plain.md", "harness: claude", "Plain.");
    definition(
        root.path(),
        "agents/own.md",
        "harness: claude\nmodel: sonnet\ntools: [Read, Skill]\nbudget: 9\nsubagents: []",
        "",
    );
    definition(
        root.path(),
        "agents/heir.md",
        "extends: plain\nmodel: astra",
        "",
    );
    definition(
        root.path(),
        "agents/delegator.md",
        "harness: claude\ntools: [Agent, Skill]",
        "",
    );
    definition(
        root.path(),
        "agents/ranked.md",
        "harness: claude\ntier: principal",
        "",
    );
    definition(root.path(), "subagents/child.md", "harness: claude", "");
    team_definition(
        root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        "  - profile: plain\n    role: lead\n    owns: [Plan, Implement]\n  - profile: plain\n    role: judge\n    owns: [Review, Reflect]",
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

    let render = |profile: &Profile, kind: &str| {
        builds_for_tier_and_multi_provider_kinds(profile)[kind].clone()
    };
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
        "harness: claude\nsubagents: [general]",
        "",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
    definition(root.path(), "subagents/general.md", "harness: pi", "");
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
            "harness: claude\ntools: [Bash, read, Skill]",
        ),
        (
            "agents/child.md",
            "extends: parent\ntools: [+Write, '+Read', '+Bash(git *)']",
        ),
        ("agents/mid.md", "harness: claude"),
        (
            "agents/heir.md",
            "extends: mid\nallowed-tools: [+Write]\nskills: [+review, +work]\n\
             mcps: [+github, +rimz-lsp:deferred, +linear]",
        ),
        (
            "agents/edit.md",
            "harness: claude\ntools: [+Edit]\nmcps: [+rimz-lsp:always]",
        ),
        (
            "agents/stacked.md",
            "extends: edit\ntools: [+Write, +Edit]\nmcps: [+rimz-lsp]",
        ),
        (
            "agents/ranked.md",
            "harness: claude\ntier: principal\ntools: [+Write]",
        ),
    ] {
        definition(root.path(), path, fields, "");
    }
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: mid\n    role: lead\n    owns: [Plan, Implement]\n    tools: [+AskUserQuestion]\n  - profile: child\n    role: judge\n    owns: [Review]\n    tools: [+Edit]",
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
    let render =
        |kind: &str| tools(&builds_for_tier_and_multi_provider_kinds(&agents["ranked"])[kind]);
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
            "harness: claude\ntools: [Bash, +Read]",
            "sets `tools:` mixing `+` entries with plain ones",
        ),
        (
            "harness: claude\nskills: ['+']",
            "sets `skills:` with a bare `+`",
        ),
        (
            "harness: claude\ntools: [+Bash]",
            "sets `tools:` with `+` entries, but neither its chain nor the claude harness base \
             lists `tools`; write the full list",
        ),
        (
            "harness: claude\ntools: [Bash]\nmcps: [+github, +rimz-nosuch]",
            "sets `mcps:` with an invalid mcps entry `rimz-nosuch`: list `*`, `rimz`",
        ),
        (
            "harness: claude\ntools: [Bash, Skill]\nskills: [+work, '+work:always']",
            "lists skill \"work:always\"; rimz reads one bare directory name",
        ),
        (
            "harness: claude\ntools: [Bash]\nallowed-tools: [+Read]",
            "sets `allowed-tools:` with `+` entries, but neither its chain nor the claude \
             harness base lists `allowed-tools`",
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
        "harness: claude\ntools: [Bash, Skill]\nskills: [+work]\nmcps: [+github]\n\
         subagents: [+general]",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: probe\n    role: lead\n    owns: [Plan, Implement]\n    mcps: [github, +linear]\n  - profile: probe\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
            "harness: claude\ntools: [Bash, 'Agent(Explore)', 'Agent(Plan)']\n\
             allowed-tools: [Read]\nmcps: [github]",
        ),
        (
            "agents/child.md",
            "extends: parent\ntools: ['+Agent(general-purpose)']\n\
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
    definition(root.path(), "subagents/general.md", "harness: pi", "");
    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Bash]\nsubagents: []",
        "",
    );
    definition(
        root.path(),
        "agents/child.md",
        "extends: parent\nsubagents: [+general, +general]",
        "",
    );
    let loaded = clean(root.path());
    assert_eq!(
        loaded.agent_profiles.0["child"].subagents,
        Some(vec!["general".to_owned()])
    );
    for (fields, needle) in [
        (
            "extends: parent\ncapabilities: [+rimz-lsp:always, +rimz-lsp:deferred]",
            "lists `rimz-lsp` in `capabilities:` with two different marks; keep one",
        ),
        (
            "extends: parent\nmcps: [+github, +github:deferred]",
            "lists `github` in `mcps:` with two different marks; keep one",
        ),
        (
            "extends: parent\nmcps: ['+ +github']",
            "sets `mcps:` with `+ +github`, which starts with `+` after its own; write one `+`",
        ),
        (
            "extends: parent\nmcps: ['++github']",
            "sets `mcps:` with `++github`, which starts with `+` after its own; write one `+`",
        ),
        (
            "extends: parent\ncapabilities: ['++read']",
            "sets `capabilities:` with `++read`, which starts with `+` after its own",
        ),
        (
            "extends: parent\ntools: ['++Edit']",
            "sets `tools:` with `++Edit`, which starts with `+` after its own",
        ),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/parent.md",
            "harness: claude\ncapabilities: [read]\nmcps: []",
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
        ("agents/grand.md", "harness: claude\ntools: [Write]"),
        ("agents/parent.md", "extends: grand\ncapabilities: [read]"),
        ("agents/leaf.md", "extends: parent\ntools: [+Edit]"),
        ("agents/root.md", "harness: codex\ncapabilities: [read]"),
        ("agents/middle.md", "extends: root\ntools: [Bash]"),
        ("agents/twig.md", "extends: middle\ncapabilities: [+write]"),
    ] {
        definition(root.path(), path, fields, "");
    }
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: leaf\n    role: lead\n    owns: [Plan, Implement]\n  - profile: twig\n    role: judge\n    owns: [Review]",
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
            "agents/every.md",
            "harness: claude\ncapabilities: [bash, read, write, ask, web, rimz-lsp:deferred, \
             rimz-message, read]",
        ),
        (
            "agents/quiet.md",
            "harness: claude\ncapabilities: [read]\nskills: []",
        ),
        (
            "agents/granted.md",
            "harness: claude\ncapabilities: [read, rimz-watch]\nskills: []",
        ),
        (
            "agents/own.md",
            "harness: claude\ncapabilities: [read]\nskills: [review]\nmcps: [github]",
        ),
        ("agents/added.md", "harness: claude\nskills: [+review]"),
        ("agents/heir.md", "extends: every"),
        ("agents/back.md", "extends: every\ntools: [Bash, Skill]"),
        (
            "agents/more.md",
            "extends: every\ncapabilities: [+rimz-lsp, +rimz-watch:always]",
        ),
        ("agents/old.md", "harness: codex\ntools: [Bash]"),
        ("agents/new.md", "extends: old\ncapabilities: [bash]"),
        (
            "agents/pi-seat.md",
            "harness: pi\ncapabilities: [read, write, rimz-lsp]",
        ),
        (
            "agents/codex-seat.md",
            "harness: codex\ncapabilities: [read, write, rimz-lsp]",
        ),
        (
            "agents/agy-seat.md",
            "harness: antigravity\ncapabilities: [read, write, rimz-lsp]",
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
        form("every"),
        (
            every.to_owned(),
            grant(&["rimz-lsp:deferred", "rimz-message"])
        )
    );
    assert_eq!(form("heir"), form("every"));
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
            "harness: claude\ncapabilities: [bash]\ntools: [Bash]",
            "sets both `capabilities:` and `tools:`; keep one".to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [Bash]",
            "lists `Bash` in `capabilities:`, which is neither one of the words bash, read, \
             write, ask, and web, nor `rimz` or a RimZ capability (rimz-lsp"
                .to_owned(),
        ),
        (
            "harness: claude\ncapabilities: ['rimz-*']",
            "lists `rimz-*` in `capabilities:`, which is neither one of the words".to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [rimz-lsp:eager]",
            "lists `rimz-lsp:eager` in `capabilities:`, which is neither one of the words"
                .to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [bash, rimz-reflect]",
            format!(
                "lists `rimz-reflect` in `capabilities:`, {skill} `rimz-reflect` is a skill, so \
                 list it in `skills:` instead"
            ),
        ),
        (
            "harness: claude\ncapabilities: [read:always]",
            format!("lists `read:always` in `capabilities:`, {mark}"),
        ),
        (
            "harness: claude\ncapabilities: [rimz-reflect:deferred]",
            format!("lists `rimz-reflect:deferred` in `capabilities:`, {skill}"),
        ),
        (
            "harness: claude\ncapabilities: [rimz-foo:always:always]",
            "lists `rimz-foo:always:always` in `capabilities:`, which is neither one of the words"
                .to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [rimz-lsp:always, rimz-lsp:deferred]",
            "lists `rimz-lsp` in `capabilities:` with two different marks; keep one".to_owned(),
        ),
        (
            "harness: claude\ncapabilities: ['rimz:always', 'rimz:deferred']",
            "lists `rimz` in `capabilities:` with two different marks; keep one".to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [bash]\nskills: [work, rimz-lsp]",
            "sets `capabilities:`, and its `skills:` lists `rimz-lsp`; beside `capabilities:` \
             RimZ's MCP capabilities go only in `capabilities:`, so list them there instead"
                .to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [bash, rimz-lsp]\nskills: [rimz-lsp]",
            "sets `capabilities:`, and its `skills:` lists `rimz-lsp`".to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [bash]\nmcps: [rimz-watch]",
            "sets `capabilities:`, and its `mcps:` lists `rimz-watch`".to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [bash]\nmcps: [github, 'rimz:always']",
            "sets `capabilities:`, and its `mcps:` lists `rimz:always`".to_owned(),
        ),
        (
            "extends: legacy\ncapabilities: [bash]",
            "sets `capabilities:`, and its `skills:` lists `rimz-watch`".to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [+bash]",
            "sets `capabilities:` with `+` entries, but neither its chain nor the claude harness \
             base lists `capabilities`; write the full list"
                .to_owned(),
        ),
        (
            "harness: claude\ncapabilities: [bash, +read]",
            "sets `capabilities:` mixing `+` entries with plain ones".to_owned(),
        ),
    ] {
        let root = fixture();
        definition(
            root.path(),
            "agents/legacy.md",
            "harness: claude\ntools: [Bash, Skill]\nskills: [rimz-watch]",
            "",
        );
        definition(root.path(), "agents/probe.md", fields, "");
        error(root.path(), &needle);
    }
    let root = fixture();
    write(
        root.path(),
        "skills/rimz-present/SKILL.md",
        "---\nname: probe\n---\nSkill.",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "harness: claude\ncapabilities: [rimz-lsp]\nskills: [rimz-present, rimz-nope]",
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
        "harness: claude\ncapabilities: [rimz-lsp]\nskills: [rimz-present]",
        "",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert_eq!(
        seat_skills(&loaded, "probe"),
        Some(vec!["rimz-present".to_owned()])
    );
}

#[test]
fn rimz_grants_every_capability_and_merges_marks_as_mcps_does() {
    let root = fixture();
    for (path, fields) in [
        (
            "agents/wild.md",
            "harness: claude\ncapabilities: [read, rimz:deferred]",
        ),
        (
            "agents/lsp.md",
            "harness: claude\ncapabilities: [read, rimz-lsp:always]",
        ),
        (
            "agents/wild-lsp.md",
            "extends: wild\ncapabilities: [+rimz-lsp:always]",
        ),
        (
            "agents/lsp-wild.md",
            "extends: lsp\ncapabilities: [+rimz:deferred]",
        ),
        (
            "agents/rewild.md",
            "extends: wild\ncapabilities: [+rimz:always]",
        ),
        ("agents/bare.md", "extends: wild\ncapabilities: [+rimz-lsp]"),
        (
            "agents/quiet.md",
            "harness: claude\ncapabilities: [read, rimz]\nskills: []",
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
        "extends: wild\ncapabilities: [+rimz:always, +rimz:deferred]",
        "",
    );
    error(
        root.path(),
        "lists `rimz` in `capabilities:` with two different marks; keep one",
    );
}

#[test]
fn plus_subagents_meet_the_plain_refusals_and_a_bare_rimz_skill_is_the_users() {
    let root = fixture();
    definition(
        root.path(),
        "subagents/broken.md",
        "harness: pi\neffort: +1",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "harness: claude\ntools: [Bash]\nsubagents: [+broken]",
        "",
    );
    definition(
        root.path(),
        "agents/typo.md",
        "harness: claude\ntools: [Bash]\nsubagents: [+typo]",
        "",
    );
    definition(
        root.path(),
        "agents/codex.md",
        "subagents: [+broken]",
        "Base.",
    );
    let loaded = load_dropping_errors_at(root.path(), &root.path().join("subagents/broken.md"));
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
    let loaded = load_dropping_errors_at(root.path(), &root.path().join("subagents/broken.md"));
    assert_eq!(loaded.agent_profiles.0["codex"].subagents, None);
    for (path, fields, needle) in [
        (
            "subagents/probe.md",
            "harness: claude\ntools: [Bash]\nsubagents: [+general]",
            "sets `subagents:`, which only a direct profile takes; a child cannot launch again",
        ),
        (
            "agents/probe.md",
            "harness: claude\ntools: [Bash, Agent]\nsubagents: [+general]",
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
        "harness: claude\ncapabilities: [bash]\nskills: [rimz]",
        "",
    );
    let loaded = clean(root.path());
    assert_eq!(seat_skills(&loaded, "probe"), Some(vec!["rimz".to_owned()]));
    definition(
        root.path(),
        "agents/probe.md",
        "harness: claude\ncapabilities: [bash]\nmcps: [rimz]",
        "",
    );
    error(
        root.path(),
        "sets `capabilities:`, and its `mcps:` lists `rimz`; beside `capabilities:` RimZ's MCP \
         capabilities go only in `capabilities:`",
    );
}

#[test]
fn a_grant_of_catalog_capabilities_loads_beside_an_unreadable_skill_root() {
    let root = fixture();
    std::fs::create_dir_all(root.path().join(".claude")).unwrap();
    std::fs::write(root.path().join(".claude/skills"), "not a directory\n").unwrap();
    definition(
        root.path(),
        "agents/probe.md",
        "harness: claude\ncapabilities: [bash, rimz-lsp]",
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
        "harness: claude\ntools: [Bash, Skill]\nskills: []",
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
        "harness: claude\ncapabilities: [bash, ask]",
        "",
    );
    definition(
        root.path(),
        "agents/mute.md",
        "harness: claude\ncapabilities: [bash, ask]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/listed.md",
        "harness: claude\ncapabilities: [bash]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/wild.md",
        "harness: claude\ncapabilities: [bash, 'rimz:deferred']\nskills: []",
        "",
    );
    team_definition(
        root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        "  - profile: seat\n    role: lead\n    owns: [Plan, Implement]\n  - profile: mute\n    role: aide\n  - profile: seat\n    role: judge\n    owns: [Review, Reflect]\n  - profile: listed\n    role: scribe\n  - profile: wild\n    role: scout",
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
    let every: Vec<String> = crate::mcp::catalog::Capability::LISTED
        .iter()
        .map(|capability| capability.name().to_owned())
        .chain(["rimz:deferred".to_owned()])
        .collect();
    assert_eq!(form("probe.scout"), ("Bash,Skill".to_owned(), every));
    assert_eq!(seat_skills(&loaded, "probe.scout"), Some(Vec::new()));
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: seat\n    role: lead\n    owns: [Plan, Implement]\n  - profile: seat\n    role: judge\n    owns: [Review]",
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
        "harness: claude\ncapabilities: [bash]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/cap-only.md",
        "harness: claude\ncapabilities: [bash]",
        "",
    );
    definition(
        root.path(),
        "agents/skills-only.md",
        "harness: claude\ntools: [Bash, Skill]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/skills-empty.md",
        "harness: claude\ntools: [Bash, Skill]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/neither.md",
        "harness: claude\ntools: [Bash, Skill]",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-only.md",
        "harness: claude\ntools: [Bash]\nmcps: [github]",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-empty.md",
        "harness: claude\ntools: [Bash]\nmcps: []",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-marked.md",
        "harness: claude\ntools: [Bash]\nmcps: ['rimz:deferred']",
        "",
    );
    definition(
        root.path(),
        "agents/mcps-wild.md",
        "harness: claude\ntools: [Bash]\nmcps: ['*']",
        "",
    );
    definition(
        root.path(),
        "agents/cap-mcps.md",
        "harness: claude\ncapabilities: [bash]\nmcps: [github]",
        "",
    );
    let seats = |judged: &str| {
        format!(
            "  - profile: cap-both\n    role: lead\n    owns: [Plan, Implement]\n\
             \x20 - profile: cap-only\n    role: cap\n\
             \x20 - profile: skills-only\n    role: listed\n    owns: [{judged}]\n\
             \x20 - profile: skills-empty\n    role: empty\n\
             \x20 - profile: neither\n    role: open\n\
             \x20 - profile: mcps-only\n    role: mcp\n\
             \x20 - profile: mcps-empty\n    role: mcp-empty\n\
             \x20 - profile: mcps-marked\n    role: mcp-marked\n\
             \x20 - profile: mcps-wild\n    role: mcp-wild\n\
             \x20 - profile: cap-mcps\n    role: cap-mcp"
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
        assert_eq!(
            seat_skills(&loaded, "probe.empty"),
            Some(vec!["rimz-message".to_owned()])
        );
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
        "harness: claude\ncapabilities: [bash, read]",
        "",
    );
    definition(
        root.path(),
        "agents/cap-empty.md",
        "harness: claude\ncapabilities: [bash]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/listed.md",
        "harness: claude\ntools: [Bash, Skill]\nskills: [work]",
        "",
    );
    definition(
        root.path(),
        "agents/empty.md",
        "harness: claude\ntools: [Bash, Skill]\nskills: []",
        "",
    );
    definition(
        root.path(),
        "agents/codex-listed.md",
        "harness: codex\ntools: [Bash, Skill]\nskills: [work]",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: cap\n    role: lead\n    owns: [Plan, Implement]\n\
         \x20 - profile: cap-empty\n    role: mute\n\
         \x20 - profile: listed\n    role: judge\n    owns: [Review]\n\
         \x20 - profile: empty\n    role: scribe\n\
         \x20 - profile: codex-listed\n    role: scout",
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
    let missing = load_checked(root.path());
    assert_loaded_seats(&missing);
    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let rebuilt_judge = missing.agent_profiles.0["probe.judge"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", None)
        .expect("seat built under codex without rimz-message on disk must succeed");
    assert_eq!(rebuilt_judge.agent, "codex");
    assert_eq!(
        rebuilt_judge
            .skills
            .as_ref()
            .map(|skills| skills.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
        Some(vec!["work", "rimz-message"])
    );
    assert!(rebuilt_judge.seat_consensus_skill);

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

    write(
        root.path(),
        "skills/rimz-message/SKILL.md",
        "---\ndescription: Message.\n---\nSkill.",
    );
    std::fs::remove_file(root.path().join("skills/rimz-message/agents/openai.yaml")).unwrap();
    assert_loaded_seats(&load_checked(root.path()));

    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: cap\n    role: lead\n    owns: [Plan, Implement]\n\
         \x20 - profile: listed\n    role: judge\n    owns: [Review]\n    skills: [rimz-message]",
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

fn builds_for_tier_and_multi_provider_kinds(profile: &Profile) -> BTreeMap<String, Profile> {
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

#[test]
fn build_under_runtime_uses_kind_base_and_variant() {
    let base_root = fixture();
    for kind in ["antigravity", "opencode"] {
        write(
            base_root.path(),
            &format!("agents/{kind}.md"),
            "---\ndescription: Foundation.\n---\nBase.",
        );
    }
    write(
        base_root.path(),
        "agents/claude.md",
        "---\ndescription: Claude base.\ntools: [Bash, Skill]\nskills: [two]\n---\nClaude base.",
    );
    write(
        base_root.path(),
        "agents/codex.md",
        "---\ndescription: Codex base.\nbudget: 9\nmodel: sol\n---\nCodex base.",
    );
    for skill in ["one", "two", "rimz-reflect"] {
        write(
            base_root.path(),
            &format!("skills/{skill}/SKILL.md"),
            "---\ndescription: Skill.\n---\nBody.",
        );
    }
    write(base_root.path(), "traits/craft_a.md", "Shared trait.");
    definition(
        base_root.path(),
        "agents/worker.md",
        "harness: claude\nmodel: opus\ntools: [Read, AskUserQuestion, Skill]\nskills: [one]",
        "Worker craft.",
    );
    definition(
        base_root.path(),
        "agents/ranked.md",
        "tier: senior\ntools: [Read, Skill]",
        "Ranked craft.",
    );
    definition(
        base_root.path(),
        "agents/leaf.md",
        "harness: claude\nmodel: opus\neffort: high\ntools: [Read, Bash, Skill]\ntraits: [craft_a]",
        "Leaf ${traits}",
    );
    team_definition(
        base_root.path(),
        &format!("{REFLECT_STAGES}\nconsensus: [reflect]"),
        "  - profile: worker\n    role: lead\n    owns: [Plan, Implement]\n    model: sonnet\n    effort: high\n    mode: auto\n  - profile: worker\n    role: judge\n    owns: [Review, Reflect]\n    tier: senior\n    effort: low",
        "Pipeline.",
    );

    let base = load_checked(base_root.path());
    assert!(base.errors.is_empty(), "base errors: {:?}", base.errors);

    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let judge_bare_codex = base.agent_profiles.0["probe.judge"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", Some("astra"))
        .expect("probe.judge under bare codex must succeed");
    assert_eq!(judge_bare_codex.agent, "codex");
    assert_eq!(judge_bare_codex.model.as_deref(), Some("astra"));

    let from_runtime = base.agent_profiles.0["leaf"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", Some("astra"))
        .expect("leaf under runtime + explicit model must succeed");
    assert_eq!(from_runtime.agent, "codex");
    assert_eq!(from_runtime.model.as_deref(), Some("astra"));

    let ranked_under_runtime = base.agent_profiles.0["ranked"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", Some("astra"))
        .expect("ranked under codex runtime must succeed");
    assert_eq!(ranked_under_runtime.agent, "codex");
    assert_eq!(ranked_under_runtime.model.as_deref(), Some("astra"));
    assert_eq!(ranked_under_runtime.budget.as_deref(), Some("9"));

    let mini_rt = crate::agents::find_runtime("opencode-mini").unwrap();
    let leaf_mini = base.agent_profiles.0["leaf"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(mini_rt), "opencode-mini", None)
        .expect("leaf under opencode-mini must succeed");
    assert_eq!(leaf_mini.agent, "opencode");
    assert_eq!(
        leaf_mini.variant.map(|variant| variant.name),
        Some("opencode-mini")
    );
}

#[test]
fn build_engine_rules_model_keep_across_runtimes() {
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
        "subagents/advisor.md",
        "harness: antigravity\nmodel: neon\neffort: high\ntools: [Read]",
        "Advisor.",
    );
    definition(
        root.path(),
        "subagents/explorer.md",
        "harness: claude\nmodel: sonnet\ntools: [Read]",
        "Explorer.",
    );
    definition(
        root.path(),
        "subagents/finder.md",
        "harness: codex\nmodel: sol\neffort: low\ntools: [Read]",
        "Finder.",
    );
    definition(
        root.path(),
        "agents/custom.md",
        "harness: codex\nmodel: custom-codex-model\ntools: [Read]",
        "Custom.",
    );
    definition(
        root.path(),
        "agents/opencode_opus.md",
        "harness: opencode\nmodel: opus\ntools: [Read]",
        "Opencode.",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let claude_rt = crate::agents::find_runtime("claude").unwrap();
    let opencode_rt = crate::agents::find_runtime("opencode").unwrap();

    let advisor_codex = loaded.subagent_profiles.0["advisor"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", None)
        .unwrap();
    assert_eq!(advisor_codex.agent, "codex");
    assert_eq!(advisor_codex.model, None);
    assert_eq!(advisor_codex.effort.as_deref(), Some("high"));

    let explorer_oc = loaded.subagent_profiles.0["explorer"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(opencode_rt), "opencode", None)
        .unwrap();
    assert_eq!(explorer_oc.agent, "opencode");
    assert_eq!(explorer_oc.model.as_deref(), Some("sonnet"));

    let custom_same = loaded.agent_profiles.0["custom"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", None)
        .unwrap();
    assert_eq!(custom_same.agent, "codex");
    assert_eq!(custom_same.model.as_deref(), Some("custom-codex-model"));

    let oc_to_claude = loaded.agent_profiles.0["opencode_opus"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(claude_rt), "claude", None)
        .unwrap();
    assert_eq!(oc_to_claude.agent, "claude");
    assert_eq!(oc_to_claude.model.as_deref(), Some("opus"));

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
        "harness: claude\nmodel: sonnet\neffort: low\ntools: [Read]",
        "Parent craft.",
    );
    definition(
        root.path(),
        "agents/child.md",
        "extends: parent\nmodel: opus\neffort: high",
        "Child craft.",
    );
    definition(
        root.path(),
        "agents/astra.md",
        "harness: codex\nmodel: astra\ntools: [Read]",
        "Astra craft.",
    );
    definition(
        root.path(),
        "agents/no_tools.md",
        "harness: pi",
        "Pi craft.",
    );
    definition(
        root.path(),
        "agents/with_manual_skill.md",
        "harness: claude\ntools: [Skill, Read]\nskills: [manual_codex]",
        "Skill craft.",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: parent\n    role: lead\n    owns: [Plan, Implement]\n  - profile: parent\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );

    let cfg_path = root.path().join("config.toml");
    let cfg_a = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    let cfg_b = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    assert_eq!(cfg_a, cfg_b);

    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    assert!(loaded.agent_profiles.0["codex"].definition.is_none());
    assert!(agent::empty_profile("claude").definition.is_none());

    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let amp_rt = crate::agents::find_runtime("amp").unwrap();
    for (label, call, needle) in [
        (
            "missing required tools",
            loaded.agent_profiles.0["no_tools"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(codex_rt), "codex", None),
            "lists neither",
        ),
        (
            "skill policy",
            loaded.agent_profiles.0["with_manual_skill"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(codex_rt), "codex", None),
            "user-only for codex",
        ),
        (
            "no system prompt on definition",
            loaded.agent_profiles.0["parent"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(amp_rt), "amp", None),
            "takes no system prompt",
        ),
        (
            "no system prompt on seat",
            loaded.agent_profiles.0["probe.lead"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(amp_rt), "amp", None),
            "takes no system prompt",
        ),
        (
            "model incompatible with harness",
            loaded.agent_profiles.0["parent"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(codex_rt), "codex", Some("opus")),
            "runs on 'codex' but model 'opus' runs on 'claude'",
        ),
        (
            "bracketed model incompatible with harness",
            loaded.agent_profiles.0["parent"]
                .definition
                .as_ref()
                .expect("definition-backed row")
                .build(Some(codex_rt), "codex", Some("opus[1m]")),
            "runs on 'codex' but model 'opus[1m]' runs on 'claude'",
        ),
    ] {
        let err = call.expect_err(label);
        assert!(
            err.message.contains(needle),
            "{label}: expected {needle:?} in {:?}",
            err.message
        );
    }
    let repeat_err = loaded.agent_profiles.0["no_tools"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", None)
        .unwrap_err();
    assert!(
        repeat_err.message.contains("lists neither"),
        "{:?}",
        repeat_err.message
    );

    let _ = cfg_a.agents.profiles.0["child"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", None)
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

    drop(root);
    TEXT_READS.with(|reads| reads.borrow_mut().clear());

    let under_rt = loaded.agent_profiles.0["child"]
        .definition
        .as_ref()
        .expect("definition-backed row")
        .build(Some(codex_rt), "codex", None)
        .unwrap();
    assert_eq!(
        under_rt
            .definition
            .as_ref()
            .expect("definition-backed row")
            .build(Some(codex_rt), "codex", None)
            .unwrap(),
        under_rt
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
    definition(home.path(), "subagents/general.md", "harness: pi", "");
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
        "harness: claude\nmodel: opus\neffort: high\nfast: on\nsmart-compact: 50%\n\
         idle-compact: 150k\nkeep-warm: 2h\nsubagents: [general]\ntools: [Bash, Read]",
        "Pack senior craft.",
    );
    definition(
        home.path(),
        "agents/senior.md",
        "harness: claude\nmodel: sonnet\neffort: medium\nfast: on\nsmart-compact: 60%\n\
         idle-compact: 200k\nkeep-warm: 3h\nsubagents: [general]\ntools: [Read, Grep]",
        "Home senior craft.",
    );
    definition(
        home.path(),
        "subagents/shared.md",
        "harness: claude\nmodel: sonnet\neffort: low\ntools: [Read]",
        "Subagent shared craft.",
    );
    definition(
        pack.path(),
        "agents/shared.md",
        "harness: claude\nmodel: opus\neffort: high\ntools: [Bash]",
        "Pack agent shared craft.",
    );
    definition(
        home.path(),
        "subagents/child_bare.md",
        "extends: senior\ntimeout: 30m",
        "Bare child craft.",
    );
    definition(
        home.path(),
        "subagents/child_pack.md",
        "extends: crew:senior",
        "Pack child craft.",
    );
    definition(
        home.path(),
        "subagents/child_retarget.md",
        "extends: senior\nmodel: astra",
        "Retarget craft.",
    );
    definition(
        home.path(),
        "subagents/child_own_first.md",
        "extends: shared",
        "",
    );
    definition(
        home.path(),
        "subagents/child_pack_shared.md",
        "extends: crew:shared",
        "",
    );
    definition(
        home.path(),
        "subagents/child_grand.md",
        "extends: child_bare",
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
    definition(
        home.path(),
        "agents/bad_subagents.md",
        "harness: claude\nmodel: opus\neffort: high\ntools: [Bash]\nsubagents: [nonexistent]",
        "Bad subagents parent.",
    );
    definition(
        home.path(),
        "agents/agent_conflict.md",
        "harness: claude\ntools: [Agent, Bash]\nsubagents: [general]",
        "Agent conflict parent.",
    );
    definition(
        home.path(),
        "agents/delegator.md",
        "harness: claude\ntools: [Bash]\nsubagents: [child_of_delegator]",
        "Delegator parent.",
    );
    definition(
        home.path(),
        "subagents/child_of_bad_subagents.md",
        "extends: bad_subagents",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_conflict.md",
        "extends: agent_conflict",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_delegator.md",
        "extends: delegator",
        "",
    );
    definition(
        home.path(),
        "agents/broken_bare.md",
        "harness: claude\ntools: [Bash]\nbudget: not-a-number",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_broken_bare.md",
        "extends: broken_bare",
        "",
    );
    definition(
        pack.path(),
        "agents/pack_broken.md",
        "harness: claude\ntools: [Bash]\nbudget: not-a-number",
        "",
    );
    definition(
        home.path(),
        "agents/pack_broken.md",
        "harness: claude\ntools: [Bash]",
        "",
    );
    definition(
        home.path(),
        "subagents/child_of_pack_broken.md",
        "extends: crew:pack_broken",
        "",
    );
    definition(
        home.path(),
        "agents/cannot_follow_child.md",
        "extends: child_of_delegator",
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
            .contains("rimz resolves `extends` within agents"),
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
        "harness: claude\ntier: junior\ntools: [Read]",
        "Tiered.",
    );
    definition(
        root.path(),
        "agents/modeled.md",
        "harness: claude\nmodel: opus\ntools: [Read]",
        "Modeled.",
    );
    definition(
        root.path(),
        "agents/inherited.md",
        "extends: modeled\ntools: [Read]",
        "Inherited.",
    );
    definition(
        root.path(),
        "agents/base_model.md",
        "harness: claude\ntools: [Read]",
        "Base model.",
    );
    definition(
        root.path(),
        "agents/multi.md",
        "harness: opencode\nmodel: opus\ntools: [Read]",
        "Multi.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &tiers,
        Some(272_000),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    for (name, expected_opencode_model, expected_claude_model) in [
        ("tiered", None, Some("haiku")),
        ("modeled", Some("opus"), Some("haiku")),
        ("inherited", Some("opus"), Some("haiku")),
        ("base_model", Some("openrouter/foo"), Some("haiku")),
        ("multi", Some("opus"), Some("haiku")),
    ] {
        let renders = builds_for_tier_and_multi_provider_kinds(&loaded.agent_profiles.0[name]);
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
        "harness: claude\ntools: [Skill]\nskills: [absent]",
        "Broken pack parent.",
    );
    crate::packs::install(root.path(), pack.path()).unwrap();
    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Read]",
        "Working home parent.",
    );
    definition(
        root.path(),
        "agents/direct_child.md",
        "extends: one:parent",
        "Direct child.",
    );
    definition(
        root.path(),
        "subagents/sub_child.md",
        "extends: one:parent",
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
    let default_contexts = crate::config::MachineConfig::default().definition_contexts;
    assert!(default_contexts.agents.shared.bases.contains_key("claude"));
    assert!(default_contexts.agents.shared.base_paths.is_empty());
    assert!(default_contexts.agents_ns.definitions.is_empty());

    let root = fixture();
    let cfg_path = root.path().join("config.toml");
    let first = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    let second = crate::config::MachineConfig::parse_text(&cfg_path, "", root.path()).unwrap();
    assert_eq!(first, second);
    let contexts = &first.definition_contexts;
    assert!(contexts.agents.shared.bases.contains_key("claude"));
    assert!(contexts.agents.subagents.is_some());
    assert!(contexts.subagents.subagents.is_none());
}

fn builtin_base_yaml_and_body(kind: &str) -> (String, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("src/config/definitions/builtin/{kind}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    let (yaml, body) = frontmatter::split(&path, &text).unwrap();
    (yaml.to_owned(), body.trim().to_owned())
}

fn launch_cell(
    loaded: &LoadedDefinitions,
    spec: &str,
    harness: Option<&str>,
    model: Option<&str>,
) -> crate::harness::spec::AgentCell {
    let harness = harness.map(|name| crate::agents::resolve_harness(name).unwrap());
    let selection = crate::config::Selection::default()
        .harness(harness)
        .model(model);
    let mut layout = crate::harness::spec::resolve_spec_with_selection(
        Some(spec),
        &loaded.agent_profiles,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
        &loaded.teams,
        selection,
    )
    .unwrap();
    finalize_layout(&mut layout, harness);
    layout.agent_cells().next().unwrap().clone()
}

fn finalize_layout(
    layout: &mut crate::harness::spec::LayoutSpec,
    harness: Option<crate::agents::Runtime>,
) {
    crate::harness::plan::finalize_launch_layout(
        layout,
        crate::harness::plan::LaunchFinalizeOptions {
            smart_compact: None,
            harness,
            permission_mode: None,
            isolation: None,
            preset: &Default::default(),
            passthrough: &[],
            budget: None,
            max_turns: None,
            models: &Default::default(),
        },
    )
    .unwrap();
}

fn launch_system_and_appended_prompts(
    loaded: &LoadedDefinitions,
    name: &str,
) -> (Option<String>, Vec<String>) {
    let cell = launch_cell(loaded, name, None, None);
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
            &format!("harness: {kind}"),
            "Craft.",
        );
        let loaded = load(
            root.path(),
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.path().join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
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
        let worker = launch_cell(&loaded, "worker", None, None);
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
            "omp" | "qwen" => Some(builtin_base_yaml_and_body("claude").1),
            _ => Some(builtin_base_yaml_and_body(kind).1),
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
        let (yaml, body) = builtin_base_yaml_and_body(kind);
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
    definition(root.path(), "agents/worker.md", "harness: antigravity", "");
    let loaded = clean(root.path());
    assert_eq!(
        launch_system_and_appended_prompts(&loaded, "worker"),
        (
            Some(builtin_base_yaml_and_body("antigravity").1),
            Vec::new()
        )
    );
    assert_eq!(
        launch_cell(&loaded, "worker", None, None).tools,
        None,
        "the body's agent file grants agy's own tools"
    );
}

#[test]
fn a_bodyless_definition_on_the_built_in_base_keeps_the_native_prompt_outside_a_team() {
    let root = tempfile::tempdir().unwrap();
    definition(root.path(), "agents/worker.md", "harness: claude", "");
    team_definition(root.path(), TEAM_STAGES, TEAM_ROLES, "Pipeline.");
    let loaded = clean(root.path());
    assert_eq!(
        launch_system_and_appended_prompts(&loaded, "worker"),
        (None, Vec::new())
    );
    assert_eq!(
        launch_cell(&loaded, "worker", None, None).tools,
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
    finalize_layout(&mut spec, None);
    let seats: Vec<_> = spec
        .agent_cells()
        .map(|cell| {
            (
                prompt_texts(&cell.system_prompt_file, &[]).0,
                cell.team_prompt.is_some() || !cell.append_system_prompt_files.is_empty(),
            )
        })
        .collect();
    assert_eq!(
        seats,
        vec![(Some(builtin_base_yaml_and_body("claude").1), true); 2]
    );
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
            &format!("harness: {kind}"),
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
        ["claude", "codex", "pi"]
            .map(|kind| launch_system_and_appended_prompts(&loaded, &format!("on_{kind}"))),
        [
            (Some("Home claude.".to_owned()), craft()),
            (Some(builtin_base_yaml_and_body("codex").1), craft()),
            (Some("Pack pi.".to_owned()), craft()),
        ]
    );
    definition(
        home.path(),
        "agents/claude.md",
        "tier: senior",
        "Home claude.",
    );
    error(
        home.path(),
        &format!(
            "runs on claude, whose harness base {} failed to load; fix that file",
            home.path().join("agents/claude.md").display()
        ),
    );
    drop(pack);
}

#[test]
fn the_built_in_base_adds_no_row_and_leaves_bare_kind_launches_native() {
    let root = tempfile::tempdir().unwrap();
    definition(root.path(), "agents/worker.md", "harness: claude", "Craft.");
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
        let bare = launch_cell(&loaded, kind, None, None);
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
        Some("claude"),
        crate::config::effective::ProfileScope::Agents,
        &loaded.agent_profiles,
        &loaded.subagent_profiles,
        |key| loaded.failed.contains_key(key),
        |_| false,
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
    definition(root.path(), "agents/worker.md", "harness: claude", "Craft.");
    definition(root.path(), "agents/tiered.md", "tier: senior", "Craft.");
    let loaded = clean(root.path());
    let routed = launch_cell(&loaded, "worker", Some("codex"), Some("gpt-5"));
    assert_eq!(routed.kind.as_str(), "codex");
    assert_eq!(
        prompt_texts(
            &routed.system_prompt_file,
            &routed.append_system_prompt_files
        ),
        (
            Some(builtin_base_yaml_and_body("codex").1),
            vec!["Craft.".to_owned()]
        )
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
    definition(
        root.path(),
        "subagents/helper.md",
        "harness: codex",
        "Help.",
    );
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
    definition(home.path(), "agents/worker.md", "harness: claude", "Craft.");
    let pack = linked_pack(home.path(), "crew");
    write(pack.path(), "rimz-packs.toml", "[[pack]\n");
    let problem = crate::packs::resolve(home.path()).problems.remove(0);
    error(
        home.path(),
        &format!(
            "claude has no home harness base while a recorded pack is broken ({}: {}), so no \
             claude definition falls back to the built-in base; repair or remove that pack, or \
             write {} as the claude harness base",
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
    definition(home.path(), "agents/worker.md", "harness: claude", "Craft.");
    let pack = linked_pack(home.path(), "crew");
    write(pack.path(), "rimz-packs.toml", "[[pack]\n");
    let loaded = load(
        home.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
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
    let routed = launch_cell(&loaded, "claude", Some("antigravity"), Some("neon"));
    assert_eq!(
        (
            routed.kind.as_str(),
            prompt_texts(&routed.system_prompt_file, &[]).0,
            routed.tools.is_some()
        ),
        (
            "antigravity",
            Some(builtin_base_yaml_and_body("antigravity").1),
            false
        )
    );
    let bare = launch_cell(&loaded, "codex", Some("antigravity"), Some("neon"));
    assert_eq!((bare.system_prompt_file, bare.tools), (None, None));
}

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
            "harness: claude\ntools: [Bash, Agent(Explore), Agent(Plan)]\nmcps: []\nsubagents: []",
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
            &(if fields.starts_with("harness:") {
                fields.to_owned()
            } else {
                format!("model: astra\n{fields}")
            }),
            "",
        );
        error(root.path(), &message);
    }
    definition(
        root.path(),
        "agents/parent.md",
        "model: astra\ntools: [Read, Agent]\nmcps: [rimz]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [+Bash]",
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
        "extends: parent\nmcps: [+rimz-subagents]",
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
    for (fields, claimed) in [
        (
            "harness: pi\ntools: [Read, AskUserQuestion, Agent]",
            Vec::new(),
        ),
        (
            "harness: pi\ntools: [Read, Agent]\nmcps: []\nsubagents: []",
            Vec::new(),
        ),
        (
            "harness: amp\ntools: [Bash, AskUserQuestion, Agent]",
            Vec::new(),
        ),
    ] {
        definition(root.path(), "agents/probe.md", fields, "");
        let claimed_now: Vec<Capability> = wins("probe").into_iter().map(|(c, _)| c).collect();
        assert_eq!(claimed_now, claimed, "{fields}");
    }
    definition(
        root.path(),
        "agents/probe.md",
        "harness: claude\ntools: [Bash, Agent(Explore), Agent(Plan)]",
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
        "harness: claude\ntools: [Agent]",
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
        "extends: parent\ntools: [+Agent]",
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
    for (fields, server, warned) in [
        ("tools: [Bash, Agent]", false, false),
        ("tools: [Bash, Agent, Skill]", false, true),
        ("tools: [Bash, Agent, Skill]\nskills: []", false, false),
        ("tools: [Bash, Agent]", true, true),
    ] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("harness: claude\n{fields}"),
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
    write(
        root.path(),
        "agents/codex.md",
        "---\ndescription: Foundation.\ntools: [Read, Agent]\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "harness: claude\ntools: [Bash]",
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
    definition(
        root.path(),
        "agents/gp.md",
        "model: astra\ntools: [Read, Agent]",
        "",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "extends: gp\ncapabilities: [read]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [+Bash]",
        "",
    );
    assert_eq!(
        wins("probe"),
        [(
            Capability::Subagents,
            format!(
                "{base} lists `Agent` in `tools:` and gets `rimz-subagents` from RimZ's default \
                 (no `mcps`); using native delegation. To delegate through RimZ instead, remove \
                 `Agent` from `tools:` in {base}"
            )
        )]
    );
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
            Some(272_000),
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
        "harness: claude\ntools: [Read, Default]",
        "",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [default]",
        "",
    );
    definition(root.path(), "agents/heir.md", "extends: parent", "");
    definition(
        root.path(),
        "agents/named.md",
        "harness: codex\ntools: [default]",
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
    definition(root.path(), "agents/probe.md", "harness: claude", "");
    assert_eq!(
        errors(root.path()),
        [
            ("agents/claude.md".to_owned(), refusal("DEFAULT")),
            (
                "agents/probe.md".to_owned(),
                format!(
                    "runs on claude, whose harness base {} failed to load; fix that file",
                    root.path().join("agents/claude.md").display()
                )
            ),
        ]
    );
}

#[test]
fn model_inherit_loads_in_subagents_only_and_flows_along_chains() {
    let root = fixture();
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
        "harness: claude\nmodel: inherit",
        "Claude worker.",
    );
    definition(
        root.path(),
        "subagents/heir.md",
        "extends: general",
        "Follows general.",
    );
    definition(
        root.path(),
        "subagents/override.md",
        "extends: general\nmodel: sonnet",
        "Overrides general with sonnet.",
    );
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
    definition(
        root.path(),
        "agents/worker.md",
        "harness: claude",
        "Worker agent.",
    );
    definition(
        root.path(),
        "agents/direct.md",
        "harness: claude\nmodel: inherit",
        "Direct agent.",
    );
    definition(
        root.path(),
        "agents/direct_child.md",
        "extends: direct",
        "Follows failed direct agent.",
    );
    write(
        root.path(),
        "teams/crew.md",
        "---\ndescription: Crew.\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: worker\n    model: inherit\n    owns: [Work]\n---\nLead the work.\n",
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
        "must not pre-fill harness base model at load"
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
        "harness: claude\ntools: [Read]",
        "Shared child.",
    );
    definition(
        root.path(),
        "subagents/only_shared.md",
        "harness: claude\ntools: [Read]",
        "Only shared.",
    );
    definition(
        root.path(),
        "agents/shared_parent.md",
        "harness: claude\ntools: [Read]\nsubagents: [shared_child]",
        "Shared parent.",
    );
    definition(
        root.path(),
        "agents/reviewer.md",
        "harness: claude\ntools: [Read]\neffort: low",
        "Shared reviewer.",
    );
    definition(
        root.path(),
        "agents/helper.md",
        "harness: claude\ntools: [Read]\neffort: low",
        "Shared helper.",
    );

    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/subagents/child.md",
        "harness: claude\ntools: [Read]",
        "Embedded child.",
    );
    definition(
        root.path(),
        "workflows/land/subagents/shared_child.md",
        "harness: claude\ntools: [Read]",
        "Embedded namesake child.",
    );
    definition(
        root.path(),
        "workflows/land/agents/helper.md",
        "harness: claude\ntools: [Read]\neffort: high",
        "Embedded helper.",
    );
    definition(
        root.path(),
        "workflows/land/agents/reviewer.md",
        "extends: reviewer",
        "Embedded reviewer.",
    );
    definition(
        root.path(),
        "workflows/land/agents/worker.md",
        "extends: helper\nsubagents: [child, only_shared]",
        "Embedded worker.",
    );
    definition(
        root.path(),
        "workflows/land/agents/heir.md",
        "extends: shared_parent",
        "Embedded heir.",
    );
    definition(
        root.path(),
        "workflows/land/agents/plus_heir.md",
        "extends: shared_parent\nsubagents: [+child]",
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
        "harness: claude\ntools: [Read]",
        "Healthy shared namesake.",
    );
    definition(
        root.path(),
        "agents/dup.md",
        "harness: claude\ntools: [Read]",
        "Healthy shared dup.",
    );
    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/agents/broken.md",
        "extends: nosuch",
        "Broken embedded.",
    );
    definition(
        root.path(),
        "workflows/land/agents/dup.md",
        "harness: claude\ntools: [Read]",
        "Agent dup.",
    );
    definition(
        root.path(),
        "workflows/land/subagents/dup.md",
        "harness: claude\ntools: [Read]",
        "Subagent dup.",
    );
    for bad in ["claude", "agy", "opencode-mini", "term"] {
        definition(
            root.path(),
            &format!("workflows/land/agents/{bad}.md"),
            "harness: claude\ntools: [Read]",
            "Bad name.",
        );
    }
    write(root.path(), "workflows/bad.name/workflow.js", "");
    definition(
        root.path(),
        "workflows/bad.name/agents/worker.md",
        "harness: claude\ntools: [Read]",
        "Odd folder.",
    );

    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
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
fn build_clears_stale_inherit_model() {
    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Claude base.\nmodel: sonnet\ntools: [Read]\n---\nBase.",
    );
    definition(
        root.path(),
        "subagents/pinned.md",
        "harness: claude\nmodel: inherit",
        "Pinned worker.",
    );
    let loaded = load_checked(root.path());
    let pinned = &loaded.subagent_profiles.0["pinned"];
    let claude_rt = crate::agents::find_runtime("claude").unwrap();

    let built = pinned
        .definition
        .as_ref()
        .unwrap()
        .build(Some(claude_rt), "claude", None)
        .expect("build pinned inheriting profile under claude");
    assert_eq!(
        built.model.as_deref(),
        Some("sonnet"),
        "harness base fills model when build has no explicit model"
    );
    assert!(
        !built.inherit_model,
        "built row must not carry a stale inherit_model marker"
    );
    assert!(
        !built.definition.as_ref().unwrap().inherits_model(),
        "retained definition must not carry a stale inherit_model marker"
    );
}

#[test]
fn written_tilde_reference_is_refused_in_definitions_and_teams() {
    let root = fixture();
    definition(
        root.path(),
        "agents/lead.md",
        "harness: claude\ntools: [Read]",
        "Lead.",
    );
    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/agents/triager.md",
        "harness: claude\ntools: [Read]",
        "Triager.",
    );
    definition(
        root.path(),
        "workflows/land/subagents/helper.md",
        "harness: claude\ntools: [Read]",
        "Helper.",
    );
    definition(
        root.path(),
        "agents/bad_parent.md",
        "extends: land~triager\ntools: [Read]",
        "Bad parent.",
    );
    definition(
        root.path(),
        "workflows/land/agents/bad_self_parent.md",
        "extends: land~triager\ntools: [Read]",
        "Bad self parent.",
    );
    definition(
        root.path(),
        "agents/bad_sub.md",
        "harness: claude\ntools: [Read]\nsubagents: [land~helper]",
        "Bad sub.",
    );
    definition(
        root.path(),
        "agents/bad_plus_sub.md",
        "harness: claude\ntools: [Read]\nsubagents: [+land~helper]",
        "Bad plus sub.",
    );
    write(
        root.path(),
        "teams/bad_role.md",
        "---\nleader: lead\nstages: [Work]\nroles:\n  - profile: land~triager\n    role: lead\n    owns: [Work]\n---\nBody.",
    );
    write(
        root.path(),
        "teams/bad_layout.md",
        "---\nleader: lead\nstages: [Work]\nlayout: lead, land~triager\nroles:\n  - profile: lead\n    role: lead\n    owns: [Work]\n---\nBody.",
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
            "harness: claude\ntools: [Read]",
            "Pack embedded.",
        );
    }
    write(root.path(), "workflows/mine/workflow.js", "");
    definition(
        root.path(),
        "workflows/mine/agents/home_only.md",
        "harness: claude\ntools: [Read]",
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
        "harness: claude\ntools: [Read]",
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
        "harness: claude\ntools: [Read]",
        "Shared reviewer subagent.",
    );
    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/agents/reviewer.md",
        "harness: claude\ntools: [Read]",
        "Embedded agent reviewer.",
    );
    definition(
        root.path(),
        "workflows/land/agents/triager.md",
        "harness: claude\ntools: [Read]\nsubagents: [reviewer]",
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

#[test]
fn retired_profile_agent_key_refuses_every_tree_and_value_shape() {
    let run_load = |root: &Path| {
        load(
            root,
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        )
    };

    const GENERIC_PROFILE_REFUSAL: &str =
        "`agent:` was replaced by `harness:` (provider runtime) and `extends:` (parent profile)";
    for (label, fields, line, column, expected) in [
        (
            "runtime",
            "agent: claude",
            3,
            8,
            "`agent:` was replaced; write `harness: claude`",
        ),
        (
            "variant",
            "agent: opencode-mini",
            3,
            8,
            "`agent:` was replaced; write `harness: opencode-mini`",
        ),
        (
            "profile",
            "agent: parent",
            3,
            8,
            "`agent:` was replaced; write `extends: parent`",
        ),
        (
            "yaml_null_string",
            "agent: 'null'",
            3,
            8,
            "`agent:` was replaced; write `extends: 'null'`",
        ),
        (
            "yaml_bool_string",
            "agent: 'true'",
            3,
            8,
            "`agent:` was replaced; write `extends: 'true'`",
        ),
        (
            "yaml_digits_string",
            "agent: '123'",
            3,
            8,
            "`agent:` was replaced; write `extends: '123'`",
        ),
        ("null", "agent: null", 3, 8, GENERIC_PROFILE_REFUSAL),
        ("blank", "agent:", 3, 6, GENERIC_PROFILE_REFUSAL),
        ("integer", "agent: 7", 3, 8, GENERIC_PROFILE_REFUSAL),
        ("sequence", "agent: [claude]", 3, 8, GENERIC_PROFILE_REFUSAL),
        (
            "old_before_harness",
            "agent: claude\nharness: codex",
            3,
            8,
            "`agent:` was replaced; write `harness: claude`",
        ),
        (
            "harness_before_old",
            "harness: codex\nagent: claude",
            4,
            8,
            "`agent:` was replaced; write `harness: claude`",
        ),
        (
            "old_beside_extends",
            "extends: parent\nagent: parent",
            4,
            8,
            "`agent:` was replaced; write `extends: parent`",
        ),
    ] {
        let root = fixture();
        definition(root.path(), "agents/parent.md", "harness: pi", "");
        definition(root.path(), "agents/probe.md", fields, "");
        let loaded = run_load(root.path());
        let path = root.path().join("agents/probe.md");
        assert!(
            !loaded.agent_profiles.0.contains_key("probe"),
            "{label}: retired `agent:` must refuse"
        );
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| {
                panic!(
                    "{label}: expected error at {path:?}, got {:?}",
                    loaded.errors
                )
            });
        assert_eq!(
            err.message,
            format!("malformed frontmatter at line {line}, column {column}: {expected}"),
            "{label}"
        );
    }

    {
        let root = fixture();
        write(
            root.path(),
            "agents/probe.md",
            "---\ndescription: Probe\nmodle: astra\n---",
        );
        let loaded = run_load(root.path());
        let path = root.path().join("agents/probe.md");
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected unknown field error: {:?}", loaded.errors));
        let list = err
            .message
            .strip_prefix(
                "malformed frontmatter at line 3, column 1: unknown field `modle`, expected one of ",
            )
            .unwrap_or_else(|| panic!("unexpected unknown-field message: {:?}", err.message));
        assert!(
            !list.contains(" --> ") && !list.contains("expected one of "),
            "unknown-field error must not include snippet or duplicate list: {err}"
        );
        let fields: Vec<&str> = list
            .split(", ")
            .map(|entry| entry.trim().trim_matches('`'))
            .collect();
        assert!(
            fields.contains(&"harness") && fields.contains(&"extends"),
            "expected harness/extends in {fields:?}"
        );
        assert!(
            !fields.contains(&"agent") && !fields.contains(&"meka"),
            "unknown-field list must exclude retired keys: {err}"
        );
    }

    {
        let root = fixture();
        definition(root.path(), "subagents/helper.md", "agent: claude", "");
        let loaded = run_load(root.path());
        let path = root.path().join("subagents/helper.md");
        assert!(!loaded.subagent_profiles.0.contains_key("helper"));
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected subagent error: {:?}", loaded.errors));
        assert_eq!(
            err.message,
            "malformed frontmatter at line 3, column 8: `agent:` was replaced; write `harness: claude`"
        );
    }

    {
        let root = fixture();
        let pack = linked_pack(root.path(), "crew");
        definition(pack.path(), "agents/shipped.md", "agent: pi", "");
        let loaded = run_load(root.path());
        assert!(!loaded.agent_profiles.0.contains_key("shipped"));
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path.ends_with("agents/shipped.md"))
            .unwrap_or_else(|| panic!("expected pack error: {:?}", loaded.errors));
        assert_eq!(
            err.message,
            "malformed frontmatter at line 3, column 8: `agent:` was replaced; write `harness: pi`; run `rimz packs exclude crew:shipped --type agents`"
        );
    }

    {
        let root = fixture();
        definition(root.path(), "agents/shared.md", "harness: pi", "Shared.");
        write(root.path(), "workflows/triage/workflow.js", "");
        definition(
            root.path(),
            "workflows/triage/agents/shared.md",
            "agent: claude",
            "Embedded.",
        );
        let loaded = run_load(root.path());
        let path = root.path().join("workflows/triage/agents/shared.md");
        assert!(loaded.agent_profiles.0.contains_key("shared"));
        assert!(!loaded.agent_profiles.0.contains_key("triage~shared"));
        assert!(loaded.failed.contains_key("triage~shared"));
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected embedded error: {:?}", loaded.errors));
        assert_eq!(
            err.message,
            "malformed frontmatter at line 3, column 8: `agent:` was replaced; write `harness: claude`"
        );
    }

    {
        let root = fixture();
        write(
            root.path(),
            "agents/claude.md",
            "---\ndescription: Claude base\nagent: claude\n---\nBase.",
        );
        let loaded = run_load(root.path());
        let path = root.path().join("agents/claude.md");
        assert!(!loaded.agent_profiles.0.contains_key("claude"));
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected harness-base agent error: {:?}", loaded.errors));
        assert_eq!(
            err.message,
            "malformed frontmatter at line 3, column 8: `agent:` was replaced; write `harness: claude`"
        );

        write(
            root.path(),
            "agents/claude.md",
            "---\ndescription: Claude base\nextends: parent\n---\nBase.",
        );
        let loaded = run_load(root.path());
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("expected harness-base extends error: {:?}", loaded.errors));
        assert_eq!(
            err.message,
            "sets `extends:`, but a harness base cannot extend another profile"
        );

        write(
            root.path(),
            "agents/claude.md",
            "---\ndescription: Claude base\nextends:\n---\nBase.",
        );
        let loaded = run_load(root.path());
        assert!(!loaded.agent_profiles.0.contains_key("claude"));
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| {
                panic!(
                    "expected harness-base bare extends error: {:?}",
                    loaded.errors
                )
            });
        assert_eq!(
            err.message,
            "sets `extends:`, but a harness base cannot extend another profile"
        );
    }
}

#[test]
fn pack_override_diff_trims_padded_extends_value() {
    let root = fixture();
    let pack = linked_pack(root.path(), "crew");
    definition(
        pack.path(),
        "agents/writer.md",
        "harness: claude\ntools: [Read]",
        "Ship.",
    );
    let custom_text = "---\ndescription: Custom writer\nextends: ' crew:writer '\n---\nExtra.\n";
    write(root.path(), "agents/writer.md", custom_text);
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let item = loaded
        .pack_items
        .iter()
        .find(|item| item.pack.as_str() == "crew" && item.name == "writer")
        .expect("crew:writer pack item");
    match super::customization::PackOverride::new(root.path(), item)
        .diff()
        .expect("diff")
    {
        super::customization::OverrideDiff::Inherits { text } => {
            assert_eq!(text, custom_text);
        }
        other => panic!(
            "padded extends must diff as Inherits, got {:?}",
            std::mem::discriminant(&other)
        ),
    }
}

#[test]
fn customize_copy_refuses_existing_destination_without_replacing_file() {
    let root = fixture();
    let pack = linked_pack(root.path(), "crew");
    definition(
        pack.path(),
        "agents/writer.md",
        "harness: claude\ntools: [Read]",
        "Ship.",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let item = loaded
        .pack_items
        .iter()
        .find(|item| item.pack.as_str() == "crew" && item.name == "writer")
        .expect("crew:writer pack item");
    assert!(
        !matches!(item.fate, crate::packs::ItemFate::Overridden { .. }),
        "expected non-overridden fate, got {:?}",
        item.fate
    );
    let destination = root
        .path()
        .join(item.kind.as_str())
        .join(item.path.file_name().expect("pack item file name"));
    let original = "keep me\n";
    write(root.path(), "agents/writer.md", original);
    let error = super::customization::customize(root.path(), &[item], true, &[])
        .expect_err("existing destination must be refused");
    assert_eq!(
        error.to_string(),
        format!(
            "destination already exists: {}; nothing replaced",
            destination.display()
        )
    );
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), original);
}

#[test]
fn subagent_parent_in_both_trees_keeps_own_namespace_lines_while_foreign_only_strips_them() {
    let root = fixture();
    let pack = linked_pack(root.path(), "crew");
    definition(
        pack.path(),
        "agents/shared.md",
        "harness: claude\ntools: [Read]\nkeep-warm: 1h",
        "Pack direct shared.",
    );
    definition(
        pack.path(),
        "subagents/shared.md",
        "harness: claude\ntools: [Read]\nkeep-warm: 2h",
        "Pack subagent shared.",
    );
    crate::packs::exclude(
        root.path(),
        &"crew".parse().unwrap(),
        &crate::packs::ExclusionTarget::Item(crate::packs::ItemKey {
            kind: crate::packs::ItemType::Agents,
            name: "shared".into(),
        }),
    )
    .unwrap();
    definition(
        root.path(),
        "subagents/child_from_own.md",
        "extends: crew:shared",
        "Child from own tree.",
    );
    definition(
        root.path(),
        "agents/direct_only.md",
        "harness: claude\ntools: [Read]\nkeep-warm: 2h",
        "Direct only.",
    );
    definition(
        root.path(),
        "subagents/child_from_foreign.md",
        "extends: direct_only",
        "Child from foreign tree.",
    );

    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let own_parent = &loaded.subagent_profiles.0["shared"];
    assert!(
        own_parent.keep_warm.is_some(),
        "subagents/shared.md must keep its declared keep_warm"
    );
    assert_eq!(
        loaded.subagent_profiles.0["child_from_own"].keep_warm, own_parent.keep_warm,
        "subagent extending own-tree parent must not lose keep_warm when agents/ holds a namesake"
    );
    assert_eq!(
        loaded.subagent_profiles.0["child_from_foreign"].keep_warm, None,
        "subagent extending foreign-only agents/ parent must still drop keep_warm"
    );
}

#[test]
fn profile_key_cross_use_refuses_naming_the_other_key() {
    let root = fixture();
    definition(root.path(), "agents/parent.md", "harness: pi", "Parent.");
    let cases = [
        (
            "harness_names_profile",
            "harness: parent",
            vec!["extends: parent", "claude", "opencode-mini"],
        ),
        (
            "harness_unknown",
            "harness: nosuch",
            vec!["nosuch", "claude", "codex", "opencode-mini"],
        ),
        (
            "extends_names_kind",
            "extends: claude",
            vec!["harness: claude"],
        ),
        (
            "extends_names_variant",
            "extends: opencode-mini",
            vec!["harness: opencode-mini"],
        ),
    ];
    for (label, fields, expected) in cases {
        definition(root.path(), "agents/probe.md", fields, "");
        let loaded = load_checked(root.path());
        let path = root.path().join("agents/probe.md");
        assert!(
            !loaded.agent_profiles.0.contains_key("probe"),
            "{label}: must refuse"
        );
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| {
                panic!(
                    "{label}: expected error at {path:?}, got {:?}",
                    loaded.errors
                )
            });
        for needle in expected {
            assert!(
                err.message.contains(needle),
                "{label}: expected {needle:?} in {:?}",
                err.message
            );
        }
    }
}

#[test]
fn retired_team_role_agent_key_refuses_and_publishes_nothing() {
    let root = fixture();
    definition(root.path(), "agents/worker.md", "harness: pi", "Worker.");
    for (label, roles, line, column, expected) in [
        (
            "agent_only",
            "  - agent: worker\n    role: lead\n    owns: [Plan, Implement]\n  - profile: worker\n    role: judge\n    owns: [Review]",
            5,
            12,
            "role key `agent:` was replaced; write `profile: worker`",
        ),
        (
            "agent_yaml_null_string",
            "  - agent: 'null'\n    role: lead\n    owns: [Plan, Implement]\n  - profile: worker\n    role: judge\n    owns: [Review]",
            5,
            12,
            "role key `agent:` was replaced; write `profile: 'null'`",
        ),
        (
            "agent_beside_profile",
            "  - profile: worker\n    agent: worker\n    role: lead\n    owns: [Plan, Implement]\n  - profile: worker\n    role: judge\n    owns: [Review]",
            6,
            12,
            "role key `agent:` was replaced; write `profile: worker`",
        ),
        (
            "agent_non_string",
            "  - agent: 7\n    role: lead\n    owns: [Plan, Implement]\n  - profile: worker\n    role: judge\n    owns: [Review]",
            5,
            12,
            "role key `agent:` was replaced by `profile:`",
        ),
        (
            "agent_null",
            "  - agent: null\n    role: lead\n    owns: [Plan, Implement]\n  - profile: worker\n    role: judge\n    owns: [Review]",
            5,
            12,
            "role key `agent:` was replaced by `profile:`",
        ),
        (
            "meka",
            "  - profile: worker\n    meka: old\n    role: lead\n    owns: [Plan, Implement]\n  - profile: worker\n    role: judge\n    owns: [Review]",
            6,
            11,
            "role still sets `meka:`; its model decides the runtime",
        ),
    ] {
        team_definition(root.path(), TEAM_STAGES, roles, "Pipeline.");
        let loaded = load_checked(root.path());
        assert!(!loaded.teams.0.contains_key("probe"), "{label}");
        assert!(
            !loaded.agent_profiles.0.contains_key("probe.lead"),
            "{label}"
        );
        assert!(
            !loaded.agent_profiles.0.contains_key("probe.judge"),
            "{label}"
        );
        let path = root.path().join("teams/probe.md");
        let err = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("{label}: expected team error, got {:?}", loaded.errors));
        assert_eq!(
            err.message,
            format!("malformed frontmatter at line {line}, column {column}: {expected}"),
            "{label}"
        );
    }

    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: worker\n    role: lead\n    owns: [Plan, Implement]\n    mystery: true\n  - profile: worker\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );
    let loaded = load_checked(root.path());
    let path = root.path().join("teams/probe.md");
    let err = loaded
        .errors
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("expected unknown role key error, got {:?}", loaded.errors));
    let list = err
        .message
        .strip_prefix(
            "malformed frontmatter at line 8, column 5: unknown field `mystery`, expected one of ",
        )
        .unwrap_or_else(|| panic!("unexpected unknown role key error: {:?}", err.message));
    assert!(
        !list.contains(" --> ") && !list.contains("expected one of "),
        "unknown role key error must not include snippet or duplicate list: {err}"
    );
    let fields: Vec<&str> = list
        .split(", ")
        .map(|entry| entry.trim().trim_matches('`'))
        .collect();
    assert!(
        fields.contains(&"profile"),
        "expected profile in {fields:?}"
    );
    assert!(
        !fields.contains(&"agent") && !fields.contains(&"meka"),
        "unknown role key must not advertise retired keys: {err}"
    );
}

#[test]
fn both_keys_precedence_table_grandchild_seat_and_launch_rebuilds() {
    let root = fixture();
    definition(
        root.path(),
        "agents/claude.md",
        "model: sonnet\ntools: [Read]",
        "Claude base.",
    );
    definition(
        root.path(),
        "agents/codex.md",
        "model: astra\ntools: [Read]",
        "Codex base.",
    );
    definition(
        root.path(),
        "agents/opencode.md",
        "model: opus\ntools: [Read]",
        "OpenCode base.",
    );
    definition(
        root.path(),
        "agents/pi.md",
        "model: sonnet\ntools: [Read]",
        "Pi base.",
    );

    definition(
        root.path(),
        "agents/mini_parent.md",
        "harness: opencode-mini\neffort: high\ntools: [Read]",
        "Mini parent prompt.",
    );
    definition(
        root.path(),
        "agents/plain_oc.md",
        "harness: opencode\neffort: low\ntools: [Read]",
        "Plain OC prompt.",
    );
    definition(
        root.path(),
        "agents/claude_opus.md",
        "harness: claude\nmodel: opus\neffort: high\ntools: [Read]",
        "Claude opus prompt.",
    );
    definition(
        root.path(),
        "agents/claude_unowned.md",
        "harness: claude\nmodel: custom-local\neffort: medium\ntools: [Read]",
        "Unowned model prompt.",
    );
    definition(
        root.path(),
        "agents/claude_only.md",
        "harness: claude\neffort: low\ntools: [Read]",
        "Claude only prompt.",
    );
    definition(
        root.path(),
        "agents/tiered_parent.md",
        "tier: junior\neffort: high\ntools: [Read]",
        "Tiered parent prompt.",
    );
    definition(
        root.path(),
        "subagents/inherit_parent.md",
        "model: inherit\neffort: medium\ntools: [Read]",
        "Inherit parent prompt.",
    );

    definition(
        root.path(),
        "agents/plain_over_mini.md",
        "harness: opencode\nextends: mini_parent",
        "Plain child prompt.",
    );
    definition(
        root.path(),
        "agents/plain_grandchild.md",
        "extends: plain_over_mini",
        "Grandchild prompt.",
    );
    definition(
        root.path(),
        "agents/mini_over_plain.md",
        "harness: opencode-mini\nextends: plain_oc",
        "Mini child prompt.",
    );
    definition(
        root.path(),
        "agents/codex_over_claude.md",
        "harness: codex\nextends: claude_opus",
        "Codex child prompt.",
    );
    definition(
        root.path(),
        "agents/codex_over_unowned.md",
        "harness: codex\nextends: claude_unowned",
        "",
    );
    definition(
        root.path(),
        "agents/pi_over_claude.md",
        "harness: pi\nextends: claude_opus",
        "",
    );
    definition(
        root.path(),
        "agents/moved_by_model.md",
        "extends: claude_only\nmodel: astra",
        "",
    );
    definition(
        root.path(),
        "agents/codex_over_tier.md",
        "harness: codex\nextends: tiered_parent",
        "",
    );
    definition(
        root.path(),
        "subagents/codex_inherit.md",
        "harness: codex\nextends: inherit_parent",
        "",
    );
    team_definition(
        root.path(),
        TEAM_STAGES,
        "  - profile: codex_over_claude\n    role: lead\n    owns: [Plan, Implement]\n  - profile: pi_over_claude\n    role: judge\n    owns: [Review]",
        "Pipeline.",
    );

    let claude_only_tiers: crate::config::tiers::TierConfig =
        toml::from_str("intern = []\njunior = ['opus']\nsenior = []\nprincipal = []").unwrap();
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &claude_only_tiers,
        Some(272_000),
    );
    assert!(
        loaded.errors.is_empty(),
        "expected clean load: {:?}",
        loaded.errors
    );

    let plain_child = &loaded.agent_profiles.0["plain_over_mini"];
    assert_eq!(plain_child.agent, "opencode");
    assert_eq!(plain_child.variant, None);
    assert_eq!(plain_child.effort.as_deref(), Some("high"));
    assert_eq!(
        plain_child
            .definition
            .as_ref()
            .unwrap()
            .writers()
            .effort
            .as_deref(),
        Some("mini_parent")
    );
    assert_eq!(plain_child.append_system_prompt_files.len(), 2);

    let grandchild = &loaded.agent_profiles.0["plain_grandchild"];
    assert_eq!(grandchild.agent, "opencode");
    assert_eq!(grandchild.variant, None);
    assert_eq!(grandchild.effort.as_deref(), Some("high"));
    assert_eq!(
        grandchild
            .definition
            .as_ref()
            .unwrap()
            .writers()
            .effort
            .as_deref(),
        Some("mini_parent")
    );
    assert_eq!(grandchild.append_system_prompt_files.len(), 3);

    let mini_child = &loaded.agent_profiles.0["mini_over_plain"];
    assert_eq!(mini_child.agent, "opencode");
    assert_eq!(mini_child.variant.map(|v| v.name), Some("opencode-mini"));
    assert_eq!(mini_child.effort.as_deref(), Some("low"));
    assert_eq!(
        mini_child
            .definition
            .as_ref()
            .unwrap()
            .writers()
            .effort
            .as_deref(),
        Some("plain_oc")
    );

    let codex_child = &loaded.agent_profiles.0["codex_over_claude"];
    assert_eq!(codex_child.agent, "codex");
    assert_eq!(codex_child.model.as_deref(), Some("astra"));
    assert_eq!(codex_child.effort.as_deref(), Some("high"));
    let codex_def = codex_child.definition.as_ref().unwrap();
    assert_eq!(codex_def.writers().effort.as_deref(), Some("claude_opus"));
    assert_eq!(codex_def.preference().model, None);
    assert_eq!(codex_def.preference().family.as_deref(), Some("codex"));

    let seat = &loaded.agent_profiles.0["probe.lead"];
    assert_eq!(seat.agent, "codex");
    assert_eq!(seat.model.as_deref(), Some("astra"));
    assert_eq!(seat.effort.as_deref(), Some("high"));

    let unowned = &loaded.agent_profiles.0["codex_over_unowned"];
    assert_eq!(unowned.agent, "codex");
    assert_eq!(unowned.model.as_deref(), Some("custom-local"));
    assert_eq!(unowned.effort.as_deref(), Some("medium"));

    let pi_child = &loaded.agent_profiles.0["pi_over_claude"];
    assert_eq!(pi_child.agent, "pi");
    assert_eq!(pi_child.model.as_deref(), Some("opus"));
    assert_eq!(pi_child.effort.as_deref(), Some("high"));

    let moved = &loaded.agent_profiles.0["moved_by_model"];
    assert_eq!(moved.agent, "codex");
    assert_eq!(moved.model.as_deref(), Some("astra"));
    assert_eq!(moved.effort.as_deref(), Some("low"));

    let tiered = &loaded.agent_profiles.0["codex_over_tier"];
    assert_eq!(tiered.agent, "claude");
    assert_eq!(tiered.model.as_deref(), Some("opus"));
    assert_eq!(tiered.effort.as_deref(), Some("high"));

    let both_tiers: crate::config::tiers::TierConfig =
        toml::from_str("intern = []\njunior = ['opus', 'astra']\nsenior = []\nprincipal = []")
            .unwrap();
    let loaded_both = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &both_tiers,
        Some(272_000),
    );
    assert!(loaded_both.errors.is_empty(), "{:?}", loaded_both.errors);
    let tiered_both = &loaded_both.agent_profiles.0["codex_over_tier"];
    assert_eq!(tiered_both.agent, "codex");
    assert_eq!(tiered_both.model.as_deref(), Some("astra"));

    let codex_inherit = &loaded.subagent_profiles.0["codex_inherit"];
    assert_eq!(codex_inherit.agent, "codex");
    assert!(codex_inherit.inherit_model);
    let claude_parent = crate::config::engine::ParentEngine::Resolved {
        kind: "claude".to_owned(),
        model: Some("opus".to_owned()),
    };
    let refused = crate::harness::spec::resolve_spec_with_selection(
        Some("codex_inherit"),
        &loaded.subagent_profiles,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
        &TeamsConfig::default(),
        crate::config::engine::Selection::new(&claude_only_tiers)
            .parent(Some(claude_parent.clone())),
    )
    .expect_err("codex-bound inherit subagent must refuse Claude caller without --model")
    .to_string();
    assert!(
        refused.contains(
            "profile `codex_inherit` pins harness `codex` with `model: inherit`, which cannot \
             inherit from a claude parent; pass `--model` or remove `harness`"
        ),
        "unexpected row 9 refusal: {refused}"
    );
    assert!(
        !refused.contains("unknown") && !refused.contains("failed to load"),
        "wrong-cause wording in row 9 refusal: {refused}"
    );
    let overridden = crate::harness::spec::resolve_spec_with_selection(
        Some("codex_inherit"),
        &loaded.subagent_profiles,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
        &TeamsConfig::default(),
        crate::config::engine::Selection::new(&claude_only_tiers)
            .parent(Some(claude_parent))
            .model(Some("astra")),
    )
    .expect("explicit --model astra overrides inherit");
    let cell = overridden.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "codex");
    assert_eq!(cell.launch.model.as_deref(), Some("astra"));

    let plain_launch = crate::harness::spec::resolve_spec_with_selection(
        Some("plain_over_mini"),
        &loaded.agent_profiles,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
        &TeamsConfig::default(),
        crate::config::engine::Selection::new(&claude_only_tiers).model(Some("sonnet")),
    )
    .expect("launch-time rebuild of plain_over_mini");
    let plain_cell = plain_launch.agent_cells().next().unwrap();
    assert_eq!(plain_cell.kind.as_str(), "opencode");
    assert!(
        !plain_cell.args.iter().any(|arg| arg == "mini"),
        "plain_over_mini rebuild must not put back mini prefix: {:?}",
        plain_cell.args
    );

    let mini_launch = crate::harness::spec::resolve_spec_with_selection(
        Some("mini_over_plain"),
        &loaded.agent_profiles,
        &loaded.agent_profiles,
        &CommandsConfig::default(),
        &TeamsConfig::default(),
        crate::config::engine::Selection::new(&claude_only_tiers).model(Some("sonnet")),
    )
    .expect("launch-time rebuild of mini_over_plain");
    let mini_cell = mini_launch.agent_cells().next().unwrap();
    assert_eq!(mini_cell.kind.as_str(), "opencode");
    assert_eq!(
        mini_cell.args.first().map(String::as_str),
        Some("mini"),
        "mini_over_plain rebuild must keep mini prefix: {:?}",
        mini_cell.args
    );

    let rebuilt_codex = codex_def
        .build(None, "codex", None)
        .expect("rebuild codex_over_claude");
    assert_eq!(rebuilt_codex.agent, "codex");
    assert_eq!(rebuilt_codex.model.as_deref(), Some("astra"));

    let effort_preset = crate::agents::LaunchPreset {
        effort: Some("low".to_owned()),
        ..Default::default()
    };
    let models = crate::config::models::ModelsConfig::default();
    let finalize_opts = crate::harness::plan::LaunchFinalizeOptions {
        smart_compact: None,
        harness: None,
        permission_mode: None,
        isolation: None,
        preset: &effort_preset,
        passthrough: &[],
        budget: None,
        max_turns: None,
        models: &models,
    };
    for (profile_name, expected_kind, expected_model) in [
        ("codex_over_claude", "codex", "astra"),
        ("codex_over_unowned", "codex", "custom-local"),
        ("pi_over_claude", "pi", "opus"),
    ] {
        let mut launch = crate::harness::spec::resolve_spec_with_selection(
            Some(profile_name),
            &loaded.agent_profiles,
            &loaded.agent_profiles,
            &CommandsConfig::default(),
            &TeamsConfig::default(),
            crate::config::engine::Selection::new(&claude_only_tiers),
        )
        .unwrap_or_else(|err| panic!("launch {profile_name}: {err}"));
        crate::harness::plan::finalize_launch_layout(&mut launch, finalize_opts)
            .unwrap_or_else(|err| panic!("finalize {profile_name} with --effort: {err}"));
        let cell = launch.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), expected_kind, "{profile_name}");
        assert_eq!(
            cell.launch.model.as_deref(),
            Some(expected_model),
            "{profile_name}"
        );
        assert_eq!(cell.launch.effort.as_deref(), Some("low"), "{profile_name}");
    }

    definition(
        root.path(),
        "agents/bad_own.md",
        "harness: codex\nextends: claude_opus\nmodel: opus",
        "",
    );
    let loaded_bad = load_checked(root.path());
    let bad_path = root.path().join("agents/bad_own.md");
    let err = loaded_bad
        .errors
        .iter()
        .find(|e| e.path == bad_path)
        .unwrap_or_else(|| {
            panic!(
                "expected own harness/model conflict: {:?}",
                loaded_bad.errors
            )
        });
    assert!(
        err.message
            .contains("runs on 'codex' but model 'opus' runs on 'claude'"),
        "{err}"
    );
}

#[test]
fn home_reserved_profile_name_fails_alone_without_blocking_other_launches() {
    let root = fixture();
    let project = tempfile::tempdir().unwrap();
    for (path, fields) in [
        ("agents/leader.md", "harness: claude\ncapabilities: [read]"),
        ("agents/me.md", "harness: claude\ncapabilities: [read]"),
        ("agents/helper.md", "harness: claude\ncapabilities: [read]"),
    ] {
        definition(root.path(), path, fields, "Role.");
    }
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .expect("machine config with reserved home definitions must load");
    let launch = crate::config::effective::load(&machine, project.path())
        .expect("effective config must load");

    assert!(
        launch.block_set_failure().is_ok(),
        "reserved home profile names must fail alone, not set-wide: {:?}",
        launch.block_set_failure()
    );
    assert!(
        launch.profiles.0.contains_key("helper"),
        "profiles: {:?}, errors: {:?}",
        launch.profiles.0.keys().collect::<Vec<_>>(),
        machine.notices.definition_errors
    );
    assert!(!launch.profiles.0.contains_key("leader"));
    assert!(!launch.profiles.0.contains_key("me"));

    let leader_detail = launch
        .definition_failure_for("leader")
        .expect("leader profile failure must be attributed to leader");
    assert!(
        leader_detail.contains("agents/leader.md") && leader_detail.contains("@leader"),
        "{leader_detail}"
    );
    let me_detail = launch
        .definition_failure_for("me")
        .expect("me profile failure must be attributed to me");
    assert!(
        me_detail.contains("agents/me.md") && me_detail.contains("@me"),
        "{me_detail}"
    );
}

#[test]
fn env_key_accepts_strings_and_plain_decimal_ints_and_refuses_other_shapes() {
    let run_load = |root: &Path| {
        load(
            root,
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        )
    };

    type AcceptedCase<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);
    let accepted: &[AcceptedCase<'_>] = &[
        (
            "flow_map",
            "harness: pi\nenv: { KEY: \"value\", NUM: 1 }",
            &[("KEY", "value"), ("NUM", "1")],
        ),
        (
            "block_map",
            "harness: pi\nenv:\n  FOO: bar\n  URL: http://localhost:8080\n  VER: 1.2.3\n  UPPER_HEX: 0X10\n  UPPER_OCT: 0O17\n  UPPER_BIN: 0B10\n  SIGNED_NAN_POS: +.nan\n  SIGNED_NAN_NEG: -.nan",
            &[
                ("FOO", "bar"),
                ("SIGNED_NAN_NEG", "-.nan"),
                ("SIGNED_NAN_POS", "+.nan"),
                ("UPPER_BIN", "0B10"),
                ("UPPER_HEX", "0X10"),
                ("UPPER_OCT", "0O17"),
                ("URL", "http://localhost:8080"),
                ("VER", "1.2.3"),
            ],
        ),
        ("empty_map", "harness: pi\nenv: {}", &[]),
        (
            "quoted_scalars_and_block_and_str_tag",
            "harness: pi\nenv:\n  B1: \"true\"\n  B2: 'false'\n  B3: \"yes\"\n  B4: 'no'\n  B5: \"on\"\n  B6: 'off'\n  B7: \"y\"\n  B8: 'n'\n  F1: \"1.5\"\n  F2: \".inf\"\n  F3: \".nan\"\n  N1: \"null\"\n  N2: \"~\"\n  EMPTY: \"\"\n  H1: \"0x10\"\n  O1: \"0o17\"\n  BIN1: \"0b10\"\n  U1: \"1_000\"\n  P1: \"+1\"\n  Z1: \"007\"\n  Z2: \"-007\"\n  TAGGED: !!str 1\n  MULTILINE: |-\n    line1\n    line2",
            &[
                ("B1", "true"),
                ("B2", "false"),
                ("B3", "yes"),
                ("B4", "no"),
                ("B5", "on"),
                ("B6", "off"),
                ("B7", "y"),
                ("B8", "n"),
                ("BIN1", "0b10"),
                ("EMPTY", ""),
                ("F1", "1.5"),
                ("F2", ".inf"),
                ("F3", ".nan"),
                ("H1", "0x10"),
                ("MULTILINE", "line1\nline2"),
                ("N1", "null"),
                ("N2", "~"),
                ("O1", "0o17"),
                ("P1", "+1"),
                ("TAGGED", "1"),
                ("U1", "1_000"),
                ("Z1", "007"),
                ("Z2", "-007"),
            ],
        ),
        (
            "plain_decimal_ints_and_spans",
            "harness: pi\nenv:\n  ZERO: 0\n  NEG_ZERO: -0\n  ONE: 1\n  NEG_ONE: -1\n  ANSWER: 42   # trailing comment\n  MIN_I64: -9223372036854775808\n  MAX_I64: 9223372036854775807\n  MAX_U64: 18446744073709551615\n  OVER_U64: 18446744073709551616\n  UNDER_I64: -9223372036854775809\n  HUGE_INT: 99999999999999999999999999999999999999999\n  ANCHOR: &port 8080\n  ALIAS: *port",
            &[
                ("ALIAS", "8080"),
                ("ANCHOR", "8080"),
                ("ANSWER", "42"),
                ("HUGE_INT", "99999999999999999999999999999999999999999"),
                ("MAX_I64", "9223372036854775807"),
                ("MAX_U64", "18446744073709551615"),
                ("MIN_I64", "-9223372036854775808"),
                ("NEG_ONE", "-1"),
                ("NEG_ZERO", "-0"),
                ("ONE", "1"),
                ("OVER_U64", "18446744073709551616"),
                ("UNDER_I64", "-9223372036854775809"),
                ("ZERO", "0"),
            ],
        ),
        (
            "bool_like_env_var_names",
            "harness: pi\nenv:\n  ON: \"1\"\n  NO: \"0\"\n  Y: \"1\"\n  N: \"0\"",
            &[("N", "0"), ("NO", "0"), ("ON", "1"), ("Y", "1")],
        ),
    ];
    let mut accepted_mismatches = Vec::new();
    for (label, fields, expected) in accepted {
        let root = fixture();
        definition(root.path(), "agents/probe.md", fields, "Probe.");
        let loaded = run_load(root.path());
        if !loaded.errors.is_empty() {
            accepted_mismatches.push(format!("{label}: unexpected errors {:?}", loaded.errors));
            continue;
        }
        let expected_map: BTreeMap<String, String> = expected
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let actual = &loaded.agent_profiles.0["probe"].env;
        if actual != &expected_map {
            accepted_mismatches.push(format!(
                "{label}: expected {expected_map:?}, got {actual:?}"
            ));
        }
    }
    {
        let root = fixture();
        write(
            root.path(),
            "agents/probe.md",
            "---\r\ndescription: Café € 🚀\r\nharness: pi\r\nenv:\r\n  NUM: 123\r\n---\r\nBody.\r\n",
        );
        let loaded = run_load(root.path());
        if !loaded.errors.is_empty() {
            accepted_mismatches.push(format!("utf8_crlf: unexpected errors {:?}", loaded.errors));
        } else {
            let expected = BTreeMap::from([("NUM".to_owned(), "123".to_owned())]);
            let actual = &loaded.agent_profiles.0["probe"].env;
            if actual != &expected {
                accepted_mismatches
                    .push(format!("utf8_crlf: expected {expected:?}, got {actual:?}"));
            }
        }
    }
    assert!(
        accepted_mismatches.is_empty(),
        "accepted cases failed:\n{}",
        accepted_mismatches.join("\n")
    );

    let top_level_refused = [
        (
            "flow_list",
            "env: [KEY=1]",
            "sets `env:` as a list, not a map; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
        (
            "block_list",
            "env:\n  - KEY=1",
            "sets `env:` as a list, not a map; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
        (
            "null_value",
            "env: null",
            "sets `env:` to a non-map value; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
        (
            "tilde_null",
            "env: ~",
            "sets `env:` to a non-map value; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
        (
            "blank_value",
            "env:",
            "sets `env:` to a non-map value; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
        (
            "scalar_string",
            "env: FOO=1",
            "sets `env:` to a non-map value; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
        (
            "scalar_int",
            "env: 1",
            "sets `env:` to a non-map value; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
        (
            "scalar_bool",
            "env: true",
            "sets `env:` to a non-map value; write `env:` as a YAML mapping of `KEY: value` pairs",
        ),
    ];

    let value_refused = [
        ("bool_true", "KEY: true", "a boolean"),
        ("bool_false", "KEY: false", "a boolean"),
        ("bool_True", "KEY: True", "a boolean"),
        ("bool_FALSE", "KEY: FALSE", "a boolean"),
        ("bool_yes", "KEY: yes", "a boolean"),
        ("bool_no", "KEY: no", "a boolean"),
        ("bool_Yes", "KEY: Yes", "a boolean"),
        ("bool_NO", "KEY: NO", "a boolean"),
        ("bool_on", "KEY: on", "a boolean"),
        ("bool_off", "KEY: off", "a boolean"),
        ("bool_On", "KEY: On", "a boolean"),
        ("bool_OFF", "KEY: OFF", "a boolean"),
        ("bool_y", "KEY: y", "a boolean"),
        ("bool_n", "KEY: n", "a boolean"),
        ("bool_Y", "KEY: Y", "a boolean"),
        ("bool_N", "KEY: N", "a boolean"),
        ("bool_tagged", "KEY: !!bool \"true\"", "a boolean"),
        ("float_pos", "KEY: 1.5", "a float"),
        ("float_neg", "KEY: -0.5", "a float"),
        ("float_whole", "KEY: 1.0", "a float"),
        ("float_sci", "KEY: 1e5", "a float"),
        ("float_neg_sci", "KEY: -1e-2", "a float"),
        ("float_inf", "KEY: .inf", "a float"),
        ("float_neg_inf", "KEY: -.inf", "a float"),
        ("float_pos_inf", "KEY: +.inf", "a float"),
        ("float_Inf", "KEY: .Inf", "a float"),
        ("float_nan", "KEY: .nan", "a float"),
        ("float_NaN", "KEY: .NaN", "a float"),
        ("float_overflow", "KEY: 1e999", "a float"),
        ("float_tagged", "KEY: !!float 1", "a float"),
        ("null_word", "KEY: null", "null"),
        ("null_cap", "KEY: Null", "null"),
        ("null_upper", "KEY: NULL", "null"),
        ("null_tilde", "KEY: ~", "null"),
        ("null_empty", "KEY:", "null"),
        ("null_tagged", "KEY: !!null \"\"", "null"),
        ("int_hex", "KEY: 0x10", "a non-plain integer"),
        ("int_neg_hex", "KEY: -0x10", "a non-plain integer"),
        ("int_oct", "KEY: 0o17", "a non-plain integer"),
        ("int_neg_oct", "KEY: -0o17", "a non-plain integer"),
        ("int_bin", "KEY: 0b10", "a non-plain integer"),
        ("int_neg_bin", "KEY: -0b10", "a non-plain integer"),
        ("int_underscore", "KEY: 1_000", "a non-plain integer"),
        ("int_neg_underscore", "KEY: -1_000", "a non-plain integer"),
        ("int_plus", "KEY: +1", "a non-plain integer"),
        ("int_plus_zero", "KEY: +0", "a non-plain integer"),
        ("int_leading_zero", "KEY: 007", "a non-plain integer"),
        ("int_neg_leading_zero", "KEY: -007", "a non-plain integer"),
        ("int_plus_leading_zero", "KEY: +007", "a non-plain integer"),
        ("int_double_zero", "KEY: 00", "a non-plain integer"),
        (
            "int_tagged_quoted",
            "KEY: !!int \"1\"",
            "a non-plain integer",
        ),
        (
            "int_alias_hex",
            "BAD: &h 0x10\n  KEY: *h",
            "a non-plain integer",
        ),
        ("nested_list", "KEY: [1, 2]", "a list"),
        ("nested_list_nonfinite", "KEY: [.inf]", "a list"),
        ("nested_map", "KEY: { a: 1 }", "a map"),
        ("nested_map_nonfinite", "KEY: { a: .nan }", "a map"),
    ];

    let mut refused_mismatches = Vec::new();
    for (label, env_block, expected) in top_level_refused {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("harness: pi\n{env_block}"),
            "Probe.",
        );
        let loaded = run_load(root.path());
        let path = root.path().join("agents/probe.md");
        if loaded.agent_profiles.0.contains_key("probe") {
            refused_mismatches.push(format!("{label}: unexpectedly loaded"));
            continue;
        }
        let actual = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.message.as_str());
        if actual != Some(expected) {
            refused_mismatches.push(format!(
                "{label}: expected {expected:?}, got {actual:?} (all errors: {:?})",
                loaded.errors
            ));
        }
    }
    for (label, entry, expected_kind) in value_refused {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("harness: pi\nenv:\n  {entry}"),
            "Probe.",
        );
        let loaded = run_load(root.path());
        let path = root.path().join("agents/probe.md");
        if loaded.agent_profiles.0.contains_key("probe") {
            refused_mismatches.push(format!("{label}: unexpectedly loaded"));
            continue;
        }
        let expected_key = if label == "int_alias_hex" {
            "BAD"
        } else {
            "KEY"
        };
        let expected = format!(
            "sets `env.{expected_key}` to {expected_kind}; env values must be strings or plain decimal integers, so quote the value"
        );
        let actual = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.message.as_str());
        if actual != Some(expected.as_str()) {
            refused_mismatches.push(format!(
                "{label}: expected {expected:?}, got {actual:?} (all errors: {:?})",
                loaded.errors
            ));
        }
    }
    {
        let root = fixture();
        write(
            root.path(),
            "agents/probe.md",
            "---\ndescription: &h 0x10\nharness: pi\nenv:\n  KEY: *h\n---\nProbe.\n",
        );
        let loaded = run_load(root.path());
        let path = root.path().join("agents/probe.md");
        let expected = "sets `env.KEY` to a non-plain integer; env values must be strings or plain decimal integers, so quote the value";
        let actual = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.message.as_str());
        if loaded.agent_profiles.0.contains_key("probe") || actual != Some(expected) {
            refused_mismatches.push(format!(
                "int_alias_external_hex: expected {expected:?}, got {actual:?} (all errors: {:?})",
                loaded.errors
            ));
        }
    }
    let key_refused = [
        ("key_empty", "\"\": \"1\"", "\"\""),
        ("key_space", "\"FOO PATH\": \"1\"", "\"FOO PATH\""),
        ("key_tab", "\"FOO\\tBAR\": \"1\"", "\"FOO\\tBAR\""),
        ("key_newline", "\"FOO\\nBAR\": \"1\"", "\"FOO\\nBAR\""),
        ("key_nul", "\"FOO\\0BAR\": \"1\"", "\"FOO\\0BAR\""),
        ("key_equals", "\"FOO=BAR\": \"1\"", "\"FOO=BAR\""),
        ("key_leading_dash", "\"-BAD\": \"1\"", "\"-BAD\""),
    ];
    for (label, entry, expected_key) in key_refused {
        let root = fixture();
        definition(
            root.path(),
            "agents/probe.md",
            &format!("harness: pi\nenv:\n  {entry}"),
            "Probe.",
        );
        let loaded = run_load(root.path());
        let path = root.path().join("agents/probe.md");
        if loaded.agent_profiles.0.contains_key("probe") {
            refused_mismatches.push(format!("{label}: unexpectedly loaded"));
            continue;
        }
        let expected = format!(
            "sets invalid `env` key {expected_key}; env keys must be non-empty, must not start \
             with `-`, and must not contain `=`, whitespace, or NUL"
        );
        let actual = loaded
            .errors
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.message.as_str());
        if actual != Some(expected.as_str()) {
            refused_mismatches.push(format!(
                "{label}: expected {expected:?}, got {actual:?} (all errors: {:?})",
                loaded.errors
            ));
        }
    }
    assert!(
        refused_mismatches.is_empty(),
        "refused cases failed:\n{}",
        refused_mismatches.join("\n")
    );

    {
        let mut customize_mismatches = Vec::new();
        for (label, raw, expected_reason) in [
            (
                "bool",
                "{ DEBUG: true }",
                "sets `env.DEBUG` to a boolean; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "list",
                "[DEBUG=1]",
                "sets `env:` as a list, not a map; write `env:` as a YAML mapping of `KEY: value` pairs",
            ),
            (
                "hex",
                "{ PORT: 0x10 }",
                "sets `env.PORT` to a non-plain integer; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "octal",
                "{ PORT: 0o17 }",
                "sets `env.PORT` to a non-plain integer; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "binary",
                "{ PORT: 0b10 }",
                "sets `env.PORT` to a non-plain integer; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "underscore",
                "{ PORT: 1_000 }",
                "sets `env.PORT` to a non-plain integer; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "plus",
                "{ PORT: +1 }",
                "sets `env.PORT` to a non-plain integer; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "leading_zero",
                "{ PORT: 007 }",
                "sets `env.PORT` to a non-plain integer; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "inf",
                "{ INF: .inf }",
                "sets `env.INF` to a float; env values must be strings or plain decimal integers, so quote the value",
            ),
            (
                "bad_key_space",
                "{ \"FOO PATH\": 1 }",
                "sets invalid `env` key \"FOO PATH\"; env keys must be non-empty, must not start with `-`, and must not contain `=`, whitespace, or NUL",
            ),
        ] {
            let root = fixture();
            let pack = linked_pack(root.path(), "crew");
            definition(
                pack.path(),
                "agents/worker.md",
                "harness: pi",
                "Pack worker.",
            );
            let loaded = run_load(root.path());
            let item = loaded
                .pack_items
                .iter()
                .find(|item| item.name == "worker")
                .unwrap();
            let expected = format!(
                "--set env={raw}: {}: {expected_reason}",
                item.path.display()
            );
            match customization::customize(
                root.path(),
                &[item],
                false,
                &[("env".to_owned(), raw.to_owned())],
            ) {
                Ok(written) => {
                    customize_mismatches.push(format!("{label}: unexpectedly wrote {written:?}"));
                }
                Err(error) => {
                    let actual = error.to_string();
                    if actual != expected {
                        customize_mismatches
                            .push(format!("{label}: expected {expected:?}, got {actual:?}"));
                    }
                }
            }
        }
        let root = fixture();
        let pack = linked_pack(root.path(), "crew");
        definition(
            pack.path(),
            "agents/worker.md",
            "harness: pi",
            "Pack worker.",
        );
        let loaded = run_load(root.path());
        let item = loaded
            .pack_items
            .iter()
            .find(|item| item.name == "worker")
            .unwrap();
        let bad_inject = customization::customize(
            root.path(),
            &[item],
            false,
            &[("env".to_owned(), "{ PORT: 1 }\nmode: yolo".to_owned())],
        )
        .expect_err("customize --set multi-key must refuse")
        .to_string();
        if !bad_inject.starts_with("--set env={ PORT: 1 }\nmode: yolo: is not one YAML value: ") {
            customize_mismatches.push(format!("multi_key: unexpected error {bad_inject:?}"));
        }
        let written = customization::customize(
            root.path(),
            &[item],
            false,
            &[(
                "env".to_owned(),
                "{ DEBUG: \"1\", PORT: 8080, NEG_ZERO: -0, ONE: 1 }".to_owned(),
            )],
        )
        .unwrap();
        assert_eq!(written.len(), 1);
        let stub = std::fs::read_to_string(&written[0]).unwrap();
        if !stub.contains("\"NEG_ZERO\":\"-0\"") || !stub.contains("\"ONE\":\"1\"") {
            customize_mismatches.push(format!(
                "stub did not store validated env values as JSON strings:\n{stub}"
            ));
        }
        let reloaded = clean(root.path());
        let expected_env = BTreeMap::from([
            ("DEBUG".to_owned(), "1".to_owned()),
            ("NEG_ZERO".to_owned(), "-0".to_owned()),
            ("ONE".to_owned(), "1".to_owned()),
            ("PORT".to_owned(), "8080".to_owned()),
        ]);
        if reloaded.agent_profiles.0["worker"].env != expected_env {
            customize_mismatches.push(format!(
                "reloaded env mismatch: expected {expected_env:?}, got {:?}",
                reloaded.agent_profiles.0["worker"].env
            ));
        }
        assert!(
            customize_mismatches.is_empty(),
            "customize --set env cases failed:\n{}",
            customize_mismatches.join("\n")
        );
    }
}

#[test]
fn env_key_is_home_only_across_every_tree_while_inherited_home_env_loads() {
    let run_load = |root: &Path| {
        load(
            root,
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        )
    };

    let root = fixture();
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Claude base\ntools: [Read]\nenv:\n  BASE_KEY: claude\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/home-parent.md",
        "harness: claude\nenv:\n  HOME_PARENT: \"1\"\n  SHARED: parent",
        "Home parent.",
    );
    definition(
        root.path(),
        "agents/home-empty-child.md",
        "extends: home-parent\nenv: {}",
        "Empty env keeps parent.",
    );
    definition(
        root.path(),
        "agents/home-grandchild.md",
        "extends: home-empty-child\nenv:\n  SHARED: grand\n  GRAND: 3",
        "Grandchild.",
    );
    definition(
        root.path(),
        "subagents/home-sub.md",
        "extends: home-parent\nenv:\n  SUB_ONLY: ok",
        "Subagent extending direct parent.",
    );
    definition(
        root.path(),
        "subagents/home-sub-direct.md",
        "harness: pi\nenv: { DIRECT_SUB: 9 }",
        "Direct subagent.",
    );
    definition(
        root.path(),
        "agents/shared-wf.md",
        "harness: pi\nenv: { SAFE: \"yes\" }",
        "Shared home.",
    );
    write(
        root.path(),
        "teams/squad.md",
        "---\ndescription: Squad\nleader: lead\nstages: [Work]\nroles:\n  - profile: home-grandchild\n    role: lead\n    owns: [Work]\n---\nPipeline.",
    );

    let pack = linked_pack(root.path(), "crew");
    write(
        pack.path(),
        "agents/opencode.md",
        "---\ndescription: Pack opencode base\nenv: { BAD_BASE: \"1\" }\n---\nBase.",
    );
    definition(
        pack.path(),
        "agents/pack-env.md",
        "harness: pi\nenv: { PACK_KEY: \"1\" }",
        "Pack agent with env.",
    );
    definition(
        pack.path(),
        "agents/pack-empty-env.md",
        "harness: pi\nenv: {}",
        "Pack agent with empty env.",
    );
    definition(
        pack.path(),
        "agents/pack-nonfinite-env.md",
        "harness: pi\nenv: { BAD: .inf }",
        "Pack agent with non-finite env.",
    );
    definition(
        pack.path(),
        "subagents/pack-sub-env.md",
        "harness: pi\nenv: { SUB_PACK: \"1\" }",
        "Pack subagent with env.",
    );
    definition(
        pack.path(),
        "agents/pack-inherits.md",
        "extends: home-parent",
        "Pack agent inheriting home env.",
    );
    definition(
        pack.path(),
        "subagents/pack-sub-inherits.md",
        "extends: home-parent",
        "Pack subagent inheriting home env.",
    );

    write(root.path(), "workflows/land/workflow.js", "");
    definition(
        root.path(),
        "workflows/land/agents/shared-wf.md",
        "harness: pi\nenv: { WF_KEY: \"1\" }",
        "Embedded agent with env.",
    );
    definition(
        root.path(),
        "workflows/land/subagents/wf-sub-env.md",
        "harness: pi\nenv: { WF_SUB: .nan }",
        "Embedded subagent with env.",
    );
    definition(
        root.path(),
        "workflows/land/agents/wf-inherits.md",
        "extends: home-parent",
        "Embedded agent inheriting home env.",
    );
    write(pack.path(), "workflows/ship/workflow.js", "");
    definition(
        pack.path(),
        "workflows/ship/agents/pack-wf-env.md",
        "harness: pi\nenv: { PACK_WF: \"1\" }",
        "Pack workflow-embedded agent with env.",
    );

    let loaded = run_load(root.path());

    let home_parent_env = BTreeMap::from([
        ("HOME_PARENT".to_owned(), "1".to_owned()),
        ("SHARED".to_owned(), "parent".to_owned()),
    ]);
    assert_eq!(loaded.agent_profiles.0["home-parent"].env, home_parent_env);
    assert_eq!(
        loaded.agent_profiles.0["home-empty-child"].env, home_parent_env,
        "empty child `env: {{}}` must keep parent keys"
    );
    let grand_env = BTreeMap::from([
        ("GRAND".to_owned(), "3".to_owned()),
        ("HOME_PARENT".to_owned(), "1".to_owned()),
        ("SHARED".to_owned(), "grand".to_owned()),
    ]);
    assert_eq!(loaded.agent_profiles.0["home-grandchild"].env, grand_env);
    assert_eq!(
        loaded.agent_profiles.0["squad.lead"].env, grand_env,
        "team seat must inherit its profile chain env without base env"
    );
    assert_eq!(
        loaded.subagent_profiles.0["home-sub"].env,
        BTreeMap::from([
            ("HOME_PARENT".to_owned(), "1".to_owned()),
            ("SHARED".to_owned(), "parent".to_owned()),
            ("SUB_ONLY".to_owned(), "ok".to_owned()),
        ])
    );
    assert_eq!(
        loaded.subagent_profiles.0["home-sub-direct"].env,
        BTreeMap::from([("DIRECT_SUB".to_owned(), "9".to_owned())])
    );
    assert_eq!(
        loaded.agent_profiles.0["shared-wf"].env,
        BTreeMap::from([("SAFE".to_owned(), "yes".to_owned())])
    );
    let rebuilt = loaded.agent_profiles.0["home-grandchild"]
        .definition
        .as_ref()
        .unwrap()
        .build(None, "pi", None)
        .unwrap();
    assert_eq!(rebuilt.env, grand_env);

    assert_eq!(
        loaded.agent_profiles.0["pack-inherits"].env,
        home_parent_env
    );
    assert_eq!(
        loaded.subagent_profiles.0["pack-sub-inherits"].env,
        home_parent_env
    );
    assert_eq!(
        loaded.agent_profiles.0["land~wf-inherits"].env,
        home_parent_env
    );

    let mut tier_mismatches = Vec::new();
    for (name, rel_path, expected_tier, expect_exclude) in [
        ("opencode", "agents/opencode.md", "pack", true),
        ("pack-env", "agents/pack-env.md", "pack", true),
        ("pack-empty-env", "agents/pack-empty-env.md", "pack", true),
        (
            "pack-nonfinite-env",
            "agents/pack-nonfinite-env.md",
            "pack",
            true,
        ),
        ("pack-sub-env", "subagents/pack-sub-env.md", "pack", true),
        (
            "land~shared-wf",
            "workflows/land/agents/shared-wf.md",
            "workflow-embedded",
            false,
        ),
        (
            "land~wf-sub-env",
            "workflows/land/subagents/wf-sub-env.md",
            "workflow-embedded",
            false,
        ),
        (
            "ship~pack-wf-env",
            "workflows/ship/agents/pack-wf-env.md",
            "workflow-embedded",
            false,
        ),
    ] {
        if loaded.agent_profiles.0.contains_key(name)
            || loaded.subagent_profiles.0.contains_key(name)
        {
            tier_mismatches.push(format!("{name}: unexpectedly loaded"));
            continue;
        }
        let err = loaded.errors.iter().find(|e| e.path.ends_with(rel_path));
        match err {
            None => tier_mismatches.push(format!(
                "{name}: missing error for {rel_path}; errors: {:?}",
                loaded.errors
            )),
            Some(e) => {
                let prefix = format!(
                    "sets `env:`, which only home definitions may set; remove `env:` from this {expected_tier} definition and set it in a home definition instead"
                );
                let ok_prefix = if expect_exclude {
                    e.message.starts_with(&prefix) && e.message.contains("rimz packs exclude")
                } else {
                    e.message == prefix
                };
                if !ok_prefix {
                    tier_mismatches.push(format!(
                        "{name}: unexpected message {:?} (expected prefix {prefix:?}, exclude={expect_exclude})",
                        e.message
                    ));
                }
            }
        }
    }
    assert!(
        tier_mismatches.is_empty(),
        "non-home env refusals failed:\n{}",
        tier_mismatches.join("\n")
    );
    for pack_name in [
        "opencode",
        "pack-env",
        "pack-empty-env",
        "pack-nonfinite-env",
        "pack-sub-env",
    ] {
        let fate = &loaded
            .pack_items
            .iter()
            .find(|item| item.name == pack_name)
            .unwrap()
            .fate;
        assert!(
            matches!(fate, ItemFate::Failed { message } if message.contains("only home definitions may set")),
            "{pack_name}: {fate:?}"
        );
    }

    let team_root = fixture();
    definition(team_root.path(), "agents/worker.md", "harness: pi", "W.");
    write(
        team_root.path(),
        "teams/bad.md",
        "---\ndescription: Bad\nleader: lead\nstages: [Work]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Work]\n    env: { FOO: \"1\" }\n---\nBody.",
    );
    let team_loaded = run_load(team_root.path());
    assert!(!team_loaded.teams.0.contains_key("bad"));
    let team_err = team_loaded
        .errors
        .iter()
        .find(|e| e.path.ends_with("teams/bad.md"))
        .expect("team role env must fail");
    assert!(
        team_err.message.contains("unknown field `env`"),
        "{}",
        team_err.message
    );
}

#[test]
fn repo_definition_files_lists_four_namespaces_with_reserved_skips_and_home_exclusion() {
    let outer = tempfile::tempdir().unwrap();
    let project = outer.path().join("repo");
    let home = outer.path().join("rimz-home");
    let rimz_dir = project.join(".rimz");
    for rel in [
        "agents/coder.md",
        "agents/README.md",
        "agents/AGENTS.md",
        "agents/CLAUDE.md",
        "agents/notes.txt",
        "subagents/scout.md",
        "subagents/README.md",
        "teams/review.md",
        "teams/consensus.md",
        "teams/AGENTS.md",
        "traits/concise.md",
        "traits/AGENTS.md",
        "traits/README.md",
        "workflows/ship/workflow.js",
    ] {
        let path = rimz_dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "body").unwrap();
    }
    std::fs::create_dir_all(rimz_dir.join("agents/dir.md")).unwrap();

    let entries = repo_definition_files(&project, &home).expect("enumerate repo definitions");
    let listed: Vec<(crate::packs::ItemType, String)> = entries
        .iter()
        .map(|entry| match entry {
            RepoDefinitionEntry::File { kind, relative, .. } => (*kind, relative.clone()),
            RepoDefinitionEntry::Refused { .. } | RepoDefinitionEntry::Unreadable { .. } => {
                panic!("unexpected refused or unreadable entry: {entry:?}")
            }
        })
        .collect();
    assert_eq!(
        listed,
        vec![
            (crate::packs::ItemType::Agents, "agents/coder.md".to_owned()),
            (
                crate::packs::ItemType::Subagents,
                "subagents/scout.md".to_owned(),
            ),
            (crate::packs::ItemType::Teams, "teams/review.md".to_owned()),
            (
                crate::packs::ItemType::Traits,
                "traits/AGENTS.md".to_owned(),
            ),
            (
                crate::packs::ItemType::Traits,
                "traits/README.md".to_owned(),
            ),
            (
                crate::packs::ItemType::Traits,
                "traits/concise.md".to_owned(),
            ),
        ]
    );

    let home_entries =
        repo_definition_files(&project, &rimz_dir).expect("home-as-project enumerates empty");
    assert!(home_entries.is_empty(), "{home_entries:?}");
}

#[cfg(unix)]
#[test]
fn repo_definition_files_contains_symlinks_to_dot_rimz_without_reading_outside_targets() {
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;

    let outer = tempfile::tempdir().unwrap();
    let project = outer.path().join("repo");
    let home = outer.path().join("rimz-home");
    let outside_dir = outer.path().join("outside-teams");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outer.path().join("secret.md");
    std::fs::write(&outside_file, "secret").unwrap();
    std::fs::write(outside_dir.join("evil.md"), "evil").unwrap();

    let rimz_dir = project.join(".rimz");
    std::fs::create_dir_all(rimz_dir.join("agents")).unwrap();
    std::fs::create_dir_all(rimz_dir.join("shared/subagents")).unwrap();
    std::fs::create_dir_all(rimz_dir.join("traits")).unwrap();
    std::fs::write(rimz_dir.join("agents/coder.md"), "coder").unwrap();
    std::fs::write(rimz_dir.join("shared/subagents/scout.md"), "scout").unwrap();
    std::fs::write(rimz_dir.join("traits/base.md"), "base").unwrap();

    symlink("../traits/base.md", rimz_dir.join("agents/alias.md")).unwrap();
    symlink("shared/subagents", rimz_dir.join("subagents")).unwrap();

    symlink(&outside_file, rimz_dir.join("agents/escape.md")).unwrap();
    symlink("./missing.md", rimz_dir.join("agents/dangling.md")).unwrap();
    let fifo = rimz_dir.join("pipe");
    nix::unistd::mkfifo(
        &fifo,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    symlink("../pipe", rimz_dir.join("agents/fifo.md")).unwrap();
    symlink(&outside_dir, rimz_dir.join("teams")).unwrap();

    assert!(
        files(&rimz_dir, "agents")
            .unwrap()
            .contains(&rimz_dir.join("agents/escape.md"))
    );
    assert!(
        files(&rimz_dir, "teams")
            .unwrap()
            .contains(&rimz_dir.join("teams/evil.md"))
    );

    let project_path = project.clone();
    let home_path = home.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(repo_definition_files(&project_path, &home_path));
    });
    let entries = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("enumerator must not hang on FIFO symlink")
        .expect("enumerate with symlinks");

    let mut allowed = Vec::new();
    let mut refused = Vec::new();
    for entry in entries {
        match entry {
            RepoDefinitionEntry::File {
                relative,
                symlink_target,
                ..
            } => allowed.push((relative, symlink_target)),
            RepoDefinitionEntry::Refused {
                kind,
                is_file,
                relative,
                reason,
                symlink_target,
                ..
            } => {
                assert!(!reason.is_empty(), "{relative}");
                refused.push((kind, is_file, relative, symlink_target));
            }
            RepoDefinitionEntry::Unreadable { .. } => {
                panic!("unexpected unreadable entry: {entry:?}")
            }
        }
    }
    assert_eq!(
        allowed,
        vec![
            (
                "agents/alias.md".to_owned(),
                Some(PathBuf::from("../traits/base.md")),
            ),
            ("agents/coder.md".to_owned(), None),
            ("subagents/scout.md".to_owned(), None),
            ("traits/base.md".to_owned(), None),
        ]
    );

    assert_eq!(
        refused,
        vec![
            (
                crate::packs::ItemType::Agents,
                true,
                "agents/dangling.md".to_owned(),
                PathBuf::from("./missing.md"),
            ),
            (
                crate::packs::ItemType::Agents,
                true,
                "agents/escape.md".to_owned(),
                outside_file.clone(),
            ),
            (
                crate::packs::ItemType::Agents,
                true,
                "agents/fifo.md".to_owned(),
                PathBuf::from("../pipe"),
            ),
            (
                crate::packs::ItemType::Teams,
                false,
                "teams".to_owned(),
                outside_dir.clone(),
            ),
        ]
    );

    let linked_repo = outer.path().join("linked-root");
    std::fs::create_dir_all(&linked_repo).unwrap();
    let linked_rimz = outer.path().join("linked-rimz");
    std::fs::create_dir_all(linked_rimz.join("agents")).unwrap();
    std::fs::write(linked_rimz.join("agents/ok.md"), "ok").unwrap();
    symlink(&outside_file, linked_rimz.join("agents/escape.md")).unwrap();
    symlink(&linked_rimz, linked_repo.join(".rimz")).unwrap();
    let root_entries = repo_definition_files(&linked_repo, &home).expect("linked .rimz");
    assert_eq!(root_entries.len(), 2, "{root_entries:?}");
    assert!(matches!(
        &root_entries[0],
        RepoDefinitionEntry::Refused {
            kind: crate::packs::ItemType::Agents,
            is_file: true,
            relative,
            symlink_target,
            ..
        } if relative == "agents/escape.md" && *symlink_target == outside_file
    ));
    assert!(matches!(
        &root_entries[1],
        RepoDefinitionEntry::File {
            kind: crate::packs::ItemType::Agents,
            relative,
            symlink_target: None,
            ..
        } if relative == "agents/ok.md"
    ));
}

#[test]
fn failed_qualified_foreign_parent_is_attributed_to_launchable_descendants() {
    let root = fixture();
    let pack = linked_pack(root.path(), "one");
    definition(
        pack.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Skill]\nskills: [absent]",
        "Broken pack parent.",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Read]",
        "Working home parent.",
    );
    definition(
        root.path(),
        "agents/direct_child.md",
        "extends: one:parent",
        "Direct child.",
    );
    definition(
        root.path(),
        "subagents/sub_child.md",
        "extends: one:parent",
        "Subagent child.",
    );

    let loaded = load_checked(root.path());
    let pack_parent = crate::packs::resolve(root.path()).packs[0]
        .root
        .join("agents/parent.md");
    assert!(loaded.failed["direct_child"].contains(&pack_parent));
    assert!(loaded.failed["sub_child"].contains(&pack_parent));
    assert!(!loaded.failed.contains_key("one:parent"));
}

#[test]
fn model_inherit_subagent_defers_plus_lists_until_build_and_validates_syntax() {
    let root = fixture();
    definition(
        root.path(),
        "agents/claude.md",
        "tools: [Read, Skill]\nskills: [base_skill]\nmcps: [rimz-lsp]\nallowed-tools: ['Bash(git status)']",
        "Base.",
    );
    definition(
        root.path(),
        "subagents/valid.md",
        "model: inherit\nskills: [+extra_skill]\nmcps: [+rimz-message]\nallowed-tools: ['+Bash(git diff)']",
        "Valid.",
    );

    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let profile = &loaded.subagent_profiles.0["valid"];
    assert_eq!(profile.skills, None);
    assert_eq!(profile.mcps, None);
    assert_eq!(profile.allowed_tools, None);
    let built = profile
        .definition
        .as_ref()
        .expect("definition source")
        .build(None, "claude", None)
        .expect("build on claude");
    let skills: Vec<&str> = built
        .skills
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(SkillName::as_str)
        .collect();
    assert_eq!(skills, ["base_skill", "extra_skill"]);
    let mcps: Vec<String> = built
        .mcps
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(mcps, ["rimz-lsp", "rimz-message"]);
    let allowed: Vec<String> = built
        .allowed_tools
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(allowed, ["Bash(git status)", "Bash(git diff)"]);

    definition(
        root.path(),
        "subagents/bad.md",
        "model: inherit\nskills: ['+bad:mode']",
        "Bad.",
    );
    let bad = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    let bad_path = root.path().join("subagents/bad.md");
    assert!(
        bad.errors
            .iter()
            .any(|err| err.path == bad_path
                && err.message
                    == "lists skill \"bad:mode\"; rimz reads one bare directory name, so a `<name>:<mode>` suffix, a path, or whitespace is refused"),
        "{:?}",
        bad.errors
    );
}

#[test]
fn subagents_refuse_failed_kind_by_unshadowed_alias_only() {
    let root = fixture();
    definition(
        root.path(),
        "subagents/antigravity.md",
        "harness: pi",
        "Fails as runtime name.",
    );
    definition(
        root.path(),
        "agents/caller.md",
        "harness: pi\nsubagents: [agy]",
        "Caller.",
    );
    let caller_path = root.path().join("agents/caller.md");
    let loaded = load_checked(root.path());
    let err = loaded
        .errors
        .iter()
        .find(|err| err.path == caller_path)
        .expect("caller error");
    assert_eq!(
        err.cause,
        DefinitionCause::DependsOnFailed {
            name: "antigravity".to_owned(),
            subagent: true,
        }
    );
    assert!(
        err.message
            .contains("allows subagent 'agy', which failed to load"),
        "{}",
        err.message
    );

    std::fs::remove_file(root.path().join("subagents/antigravity.md")).unwrap();
    definition(
        root.path(),
        "subagents/agy.md",
        "harness: pi",
        "Shadowed alias fails under its own name.",
    );
    let shadowed = load_checked(root.path());
    let err = shadowed
        .errors
        .iter()
        .find(|err| err.path == caller_path)
        .expect("shadowed caller error");
    assert_eq!(
        err.cause,
        DefinitionCause::DependsOnFailed {
            name: "agy".to_owned(),
            subagent: true,
        }
    );
}

#[test]
fn exclude_command_falls_back_to_type_when_item_name_contains_nul() {
    let home = fixture();
    let pack = linked_pack(home.path(), "crew");
    write(
        pack.path(),
        "agents/bad.md",
        "---\nname: \"bad\\0name\"\ndescription: Nul.\n---\nBody.",
    );
    let pack_root = crate::packs::resolve(home.path()).packs[0].root.clone();
    let bad_path = pack_root.join("agents/bad.md");
    let loaded = load_checked(home.path());
    let err = loaded
        .errors
        .iter()
        .find(|err| err.path == bad_path)
        .expect("nul-name pack error");
    assert!(
        err.message
            .ends_with("; run `rimz packs exclude crew --type agents`"),
        "{}",
        err.message
    );
}

#[test]
fn customize_set_writes_valid_yaml_flow_syntax_for_strings_and_lists() {
    let root = fixture();
    let pack = linked_pack(root.path(), "crew");
    definition(
        pack.path(),
        "agents/writer.md",
        "harness: claude\ntools: [Read]",
        "Ship.",
    );
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let item = loaded
        .pack_items
        .iter()
        .find(|item| item.pack.as_str() == "crew" && item.name == "writer")
        .expect("crew:writer pack item");
    let written = customization::customize(
        root.path(),
        &[item],
        false,
        &[
            ("description".to_owned(), "'a: b [c]  trailing'".to_owned()),
            ("tools".to_owned(), "[Read, Edit]".to_owned()),
        ],
    )
    .expect("customize --set");
    assert_eq!(written.len(), 1);
    let stub = std::fs::read_to_string(&written[0]).unwrap();
    assert!(
        stub.contains("description: \"a: b [c]  trailing\"\n"),
        "{stub}"
    );
    assert!(stub.contains("tools: [\"Read\",\"Edit\"]\n"), "{stub}");
    let reloaded = load_checked(root.path());
    assert!(reloaded.errors.is_empty(), "{:?}", reloaded.errors);
    assert_eq!(
        reloaded.agent_profiles.0["writer"].description.as_deref(),
        Some("a: b [c]  trailing")
    );
    assert_eq!(
        reloaded.agent_profiles.0["writer"]
            .tools
            .as_ref()
            .map(crate::agents::ToolSet::bases),
        Some(["Read".to_owned(), "Edit".to_owned()].as_slice())
    );
}

#[test]
fn failed_trees_records_only_names_declared_in_one_non_base_tree() {
    let root = fixture();
    write(
        root.path(),
        "agents/bad_agent.md",
        "---\ndescription: Bad.\nnonsense: 1\n---\nBody.",
    );
    write(
        root.path(),
        "subagents/bad_sub.md",
        "---\ndescription: Bad.\nnonsense: 1\n---\nBody.",
    );
    definition(root.path(), "agents/both.md", "harness: pi", "Agent.");
    definition(root.path(), "subagents/both.md", "harness: pi", "Subagent.");
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Bad base.\nnonsense: 1\n---\nBody.",
    );
    team_definition(root.path(), "stages: []", TEAM_ROLES, "Bad team.");

    let loaded = load_checked(root.path());
    assert_eq!(
        loaded.failed_trees.get("bad_agent"),
        Some(&ProfileScope::Agents)
    );
    assert_eq!(
        loaded.failed_trees.get("bad_sub"),
        Some(&ProfileScope::Subagents)
    );
    assert!(!loaded.failed_trees.contains_key("both"));
    assert!(!loaded.failed_trees.contains_key("claude"));
    assert!(!loaded.failed_trees.contains_key("probe"));
}

#[test]
fn definition_err_new_folds_multiline_whitespace_runs() {
    let err = DefinitionErr::new(
        Path::new("a.md"),
        "  line one\n\t  line two\r\n   line three  ",
    );
    assert_eq!(err.message, "line one line two line three");
}

#[test]
fn failed_pack_item_preserves_typed_cause_over_pack_problem() {
    let home = fixture();
    std::fs::remove_file(home.path().join("agents/claude.md")).unwrap();
    let pack = linked_pack(home.path(), "crew");
    definition(
        pack.path(),
        "agents/claude.md",
        "tools: [Skill]\nskills: [absent]",
        "Pack base with missing skill.",
    );
    let pack_root = crate::packs::resolve(home.path()).packs[0].root.clone();
    let base_path = pack_root.join("agents/claude.md");
    let loaded = load_checked(home.path());
    let err = loaded
        .errors
        .iter()
        .find(|err| err.path == base_path)
        .expect("pack base error");
    assert!(
        matches!(
            &err.cause,
            DefinitionCause::MissingSkill { skill, .. } if skill.as_str() == "absent"
        ),
        "{:?}",
        err.cause
    );
    assert!(
        err.message
            .ends_with("; run `rimz packs exclude crew:claude --type agents`"),
        "{}",
        err.message
    );
}

#[test]
fn harness_base_subagent_probe_cascades_and_preserves_subagent_root_error() {
    let root = fixture();
    definition(
        root.path(),
        "agents/claude.md",
        "subagents: [helper]",
        "Claude base.",
    );
    definition(
        root.path(),
        "subagents/helper.md",
        "harness: claude\ntools: [Skill]\nskills: [absent]",
        "Helper.",
    );
    definition(
        root.path(),
        "agents/codex.md",
        "subagents: [claude_child]",
        "Codex base.",
    );
    definition(
        root.path(),
        "subagents/claude_child.md",
        "harness: claude\ntools: [Read]",
        "Child on claude.",
    );

    let loaded = load_checked(root.path());
    assert!(!loaded.agent_profiles.0.contains_key("claude"));
    assert!(!loaded.agent_profiles.0.contains_key("codex"));
    let helper_path = root.path().join("subagents/helper.md");
    let helper_err = loaded
        .errors
        .iter()
        .find(|err| err.path == helper_path)
        .expect("helper error");
    assert!(
        matches!(
            &helper_err.cause,
            DefinitionCause::MissingSkill { skill, .. } if skill.as_str() == "absent"
        ),
        "{:?}",
        helper_err.cause
    );
}

#[test]
fn empty_home_profiles_equal_default_without_built_in_base_rows() {
    let root = tempfile::tempdir().unwrap();
    let loaded = load_checked(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert_eq!(loaded.agent_profiles, ProfilesConfig::default());
    assert_eq!(loaded.subagent_profiles, ProfilesConfig::default());
}

#[test]
fn harness_base_probe_restores_first_error_for_failed_agent_parent_of_subagent() {
    let root = fixture();
    definition(
        root.path(),
        "agents/claude.md",
        "subagents: [sub_child]",
        "Claude base.",
    );
    definition(
        root.path(),
        "agents/bad_parent.md",
        "harness: claude\ntools: [Skill]\nskills: [absent]",
        "Parent.",
    );
    definition(
        root.path(),
        "subagents/sub_child.md",
        "extends: bad_parent",
        "Child.",
    );

    let loaded = load_checked(root.path());
    assert!(!loaded.agent_profiles.0.contains_key("claude"));
    let parent_path = root.path().join("agents/bad_parent.md");
    let parent_err = loaded
        .errors
        .iter()
        .find(|err| err.path == parent_path)
        .expect("parent error");
    assert!(
        matches!(
            &parent_err.cause,
            DefinitionCause::MissingSkill { skill, .. } if skill.as_str() == "absent"
        ),
        "{:?}",
        parent_err.cause
    );
}

#[test]
fn contested_plus_chain_names_and_fixes_every_contributing_layer() {
    let root = fixture();
    let path = |rel: &str| root.path().join(rel).display().to_string();
    let probe = path("agents/probe.md");
    let parent = path("agents/parent.md");
    let load_all = |root: &Path| {
        load(
            root,
            SkillCheck::Skip,
            &CommandsConfig::default(),
            &root.join("config.toml"),
            &crate::config::tiers::TierConfig::default(),
            Some(272_000),
        )
    };
    let probe_err = |root: &Path| {
        let loaded = load_all(root);
        let probe_path = root.join("agents/probe.md");
        loaded
            .errors
            .into_iter()
            .find(|err| err.path == probe_path)
            .expect("probe refusal")
            .message
    };

    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Read, Agent]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [+Agent(Explore)]\nmcps: [rimz-subagents]",
        "",
    );
    assert_eq!(
        probe_err(root.path()),
        format!(
            "lists `Agent(Explore)` and `Agent` in `tools:` of {probe} and {parent} and names \
             `rimz-subagents` in `mcps:`; each says how this seat delegates, so keep the one it \
             uses: delete the `tools:` line in {probe} and remove `Agent` from `tools:` in \
             {parent}, or remove `rimz-subagents` from `mcps:` in {probe}"
        )
    );

    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [+Agent(Explore), +Bash]",
        "",
    );
    let loaded = clean(root.path());
    let wins: Vec<(crate::mcp::catalog::Capability, String)> = loaded.agent_profiles.0["probe"]
        .native_wins(true)
        .into_iter()
        .map(|win| (win.capability, win.message))
        .collect();
    assert_eq!(
        wins,
        [(
            crate::mcp::catalog::Capability::Subagents,
            format!(
                "{probe} and {parent} list `Agent(Explore)` and `Agent` in `tools:` and get \
                 `rimz-subagents` from RimZ's default (no `mcps`); using native delegation. To \
                 delegate through RimZ instead, remove `Agent(Explore)` from `tools:` in {probe} \
                 (`tools: [+Agent(Explore), +Bash]` becomes `tools: [+Bash]`) and remove `Agent` \
                 from `tools:` in {parent}"
            )
        )]
    );

    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Read]\nmcps: [rimz-subagents, rimz-lsp]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [Read, Agent]\nmcps: [+rimz-subagents]",
        "",
    );
    assert_eq!(
        probe_err(root.path()),
        format!(
            "lists `Agent` in `tools:` and names `rimz-subagents` in `mcps:` of {probe} and \
             {parent}; each says how this seat delegates, so keep the one it uses: remove \
             `Agent` from `tools:` in {probe}, or delete the `mcps:` line in {probe} and remove \
             `rimz-subagents` from `mcps:` in {parent}"
        )
    );

    for name in ["base_sub", "helper", "scout"] {
        definition(
            root.path(),
            &format!("subagents/{name}.md"),
            "harness: claude\ntools: [Read]",
            "",
        );
    }
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Foundation.\nsubagents: [base_sub]\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Read]\nsubagents: [scout]",
        "",
    );
    for child_subagents in ["subagents: [+helper]", "subagents: [helper]"] {
        definition(
            root.path(),
            "agents/probe.md",
            &format!("extends: parent\ntools: [Read, Agent]\n{child_subagents}"),
            "",
        );
        assert_eq!(
            probe_err(root.path()),
            format!(
                "lists `Agent` in `tools:` and sets `subagents:` of {probe} and {parent}; each \
                 says how this seat delegates, so keep the one it uses: remove `Agent` from \
                 `tools:` in {probe}, or drop `subagents:` from {probe} and {parent}"
            ),
            "{child_subagents}"
        );
    }

    definition(
        root.path(),
        "agents/parent.md",
        "harness: claude\ntools: [Read, Agent]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [Bash, Agent]\nmcps: [rimz-subagents]",
        "",
    );
    assert_eq!(
        probe_err(root.path()),
        format!(
            "lists `Agent` in `tools:` and names `rimz-subagents` in `mcps:`; each says how this \
             seat delegates, so keep the one it uses: remove `Agent` from `tools:` in {probe}, \
             or remove `rimz-subagents` from `mcps:` in {probe}"
        )
    );

    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Foundation.\ntools: [Read]\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/grandparent.md",
        "harness: claude\ntools: [Read, Agent]",
        "",
    );
    definition(
        root.path(),
        "agents/parent.md",
        "extends: grandparent\ncapabilities: [read]",
        "",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [+Agent(Explore)]\nmcps: [rimz-subagents]",
        "",
    );
    assert_eq!(
        probe_err(root.path()),
        format!(
            "lists `Agent(Explore)` in `tools:` and names `rimz-subagents` in `mcps:`; each says \
             how this seat delegates, so keep the one it uses: delete the `tools:` line in \
             {probe}, or remove `rimz-subagents` from `mcps:` in {probe}"
        )
    );

    let claude = path("agents/claude.md");
    write(
        root.path(),
        "agents/claude.md",
        "---\ndescription: Foundation.\ntools: [Read, Agent]\n---\nBase.",
    );
    definition(
        root.path(),
        "agents/probe.md",
        "extends: parent\ntools: [+Agent(Explore), +Bash]\nmcps: [rimz-subagents]",
        "",
    );
    assert_eq!(
        probe_err(root.path()),
        format!(
            "lists `Agent(Explore)` and `Agent` in `tools:` of {probe} and {claude} and names \
             `rimz-subagents` in `mcps:`; each says how this seat delegates, so keep the one it \
             uses: remove `Agent(Explore)` from `tools:` in {probe} and remove `Agent` from \
             `tools:` in {claude}, or remove `rimz-subagents` from `mcps:` in {probe}"
        )
    );
}

#[test]
fn pack_team_errors_preserve_depends_on_failed_and_attach_exclusion_fix() {
    let home = fixture();
    definition(home.path(), "agents/worker.md", "harness: pi", "Work.");
    definition(
        home.path(),
        "agents/broken.md",
        "extends: missing",
        "Broken.",
    );
    let pack = linked_pack(home.path(), "crew");
    let other = linked_pack(home.path(), "tools");
    definition(pack.path(), "agents/clash.md", "harness: pi", "Crew.");
    definition(other.path(), "agents/clash.md", "harness: pi", "Tools.");
    write(
        pack.path(),
        "teams/layout_dep.md",
        "---\nleader: lead\nstages: [Build]\nlayout: \"lead,broken\"\n\
         roles:\n  - {role: lead, profile: worker, owns: [Build]}\n---\nBuild.\n",
    );
    write(
        pack.path(),
        "teams/seat_dep.md",
        "---\nleader: lead\nstages: [Build]\n\
         roles:\n  - {role: lead, profile: broken, owns: [Build]}\n---\nBuild.\n",
    );
    write(
        pack.path(),
        "teams/seat_conflict.md",
        "---\nleader: lead\nstages: [Build]\n\
         roles:\n  - {role: lead, profile: clash, owns: [Build]}\n---\nBuild.\n",
    );
    write(
        pack.path(),
        "teams/seat_unknown.md",
        "---\nleader: lead\nstages: [Build]\n\
         roles:\n  - {role: lead, profile: ghost, owns: [Build]}\n---\nBuild.\n",
    );
    let pack_root = crate::packs::resolve(home.path())
        .packs
        .into_iter()
        .find(|resolved| resolved.name.as_str() == "crew")
        .expect("crew pack")
        .root;
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let broken_detail = machine
        .definition_failure_for("broken")
        .expect("broken detail");

    let layout_path = pack_root.join("teams/layout_dep.md");
    let layout_err = machine
        .notices
        .definition_errors
        .iter()
        .find(|error| error.path == layout_path)
        .expect("layout_dep error");
    assert_eq!(
        layout_err.cause,
        DefinitionCause::DependsOnFailed {
            name: "broken".to_owned(),
            subagent: false,
        }
    );
    assert!(
        layout_err
            .message
            .ends_with("; run `rimz packs exclude crew:layout_dep --type teams`"),
        "{}",
        layout_err.message
    );
    let layout_detail = machine
        .definition_failure_for("layout_dep")
        .expect("layout_dep failure detail");
    assert!(
        layout_detail.contains(&format!("\ncaused by: {broken_detail}")),
        "{layout_detail}"
    );

    let seat_dep_path = pack_root.join("teams/seat_dep.md");
    let seat_dep_err = machine
        .notices
        .definition_errors
        .iter()
        .find(|error| error.path == seat_dep_path)
        .expect("seat_dep error");
    assert_eq!(
        seat_dep_err.cause,
        DefinitionCause::DependsOnFailed {
            name: "broken".to_owned(),
            subagent: false,
        }
    );
    assert!(
        !seat_dep_err.message.contains("rimz packs exclude"),
        "{}",
        seat_dep_err.message
    );
    let seat_dep_detail = machine
        .definition_failure_for("seat_dep")
        .expect("seat_dep failure detail");
    assert!(
        seat_dep_detail.contains(&format!("\ncaused by: {broken_detail}")),
        "{seat_dep_detail}"
    );

    let seat_conflict_path = pack_root.join("teams/seat_conflict.md");
    let seat_conflict_err = machine
        .notices
        .definition_errors
        .iter()
        .find(|error| error.path == seat_conflict_path)
        .expect("seat_conflict error");
    assert_eq!(
        seat_conflict_err.cause,
        DefinitionCause::DependsOnFailed {
            name: "clash".to_owned(),
            subagent: false,
        }
    );
    assert!(
        seat_conflict_err
            .message
            .starts_with("pack conflict for `clash`:"),
        "{}",
        seat_conflict_err.message
    );
    assert!(
        !seat_conflict_err
            .message
            .contains("rimz packs exclude crew:seat_conflict --type teams"),
        "{}",
        seat_conflict_err.message
    );

    let seat_unknown_path = pack_root.join("teams/seat_unknown.md");
    let seat_unknown_err = machine
        .notices
        .definition_errors
        .iter()
        .find(|error| error.path == seat_unknown_path)
        .expect("seat_unknown error");
    assert_eq!(seat_unknown_err.cause, DefinitionCause::PackProblem);
    assert!(
        seat_unknown_err
            .message
            .ends_with("; run `rimz packs exclude crew:seat_unknown --type teams`"),
        "{}",
        seat_unknown_err.message
    );
    drop((pack, other));
}

#[test]
fn customize_set_with_copy_distinguishes_inheritable_from_copy_only_items() {
    let root = tempfile::tempdir().unwrap();
    let pack = linked_pack(root.path(), "crew");
    definition(
        pack.path(),
        "agents/worker.md",
        "harness: pi",
        "Pack worker.",
    );
    write(pack.path(), "traits/craft.md", "Craft.");
    write(
        pack.path(),
        "agents/pi.md",
        "---\ndescription: Pack pi base\n---\nBase.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    let item_for = |kind: crate::packs::ItemType, name: &str| {
        loaded
            .pack_items
            .iter()
            .find(|item| item.kind == kind && item.name == name)
            .unwrap()
    };
    let fields = [("model".to_owned(), "x".to_owned())];

    let worker = item_for(crate::packs::ItemType::Agents, "worker");
    let worker_err = customization::customize(root.path(), &[worker], true, &fields)
        .expect_err("copy + set on inheritable agent must fail")
        .to_string();
    assert_eq!(
        worker_err,
        "`--set` needs an inheriting override and cannot be used with `--copy`; \
         run `rimz packs customize crew:worker --type agents` without `--copy`, \
         or `rimz packs customize crew:worker --type agents --copy` without `--set`"
    );

    for (kind, name) in [
        (crate::packs::ItemType::Traits, "craft"),
        (crate::packs::ItemType::Agents, "pi"),
    ] {
        let item = item_for(kind, name);
        let expected = format!(
            "`--set` needs an inheriting override, and this item supports only a copy; \
             run `rimz packs customize crew:{name} --type {} --copy` without `--set`",
            kind.as_str()
        );
        for copy in [false, true] {
            let err = customization::customize(root.path(), &[item], copy, &fields)
                .expect_err("set on copy-only item must fail")
                .to_string();
            assert_eq!(err, expected);
        }
    }
    assert!(!root.path().join("agents/worker.md").exists());
    assert!(!root.path().join("traits/craft.md").exists());
    assert!(!root.path().join("agents/pi.md").exists());
    drop(pack);
}

#[test]
fn customize_set_keeps_trailing_zero_text_on_every_agent_string_and_list_field() {
    let root = tempfile::tempdir().unwrap();
    let pack = linked_pack(root.path(), "crew");
    definition(
        pack.path(),
        "agents/worker.md",
        "harness: pi",
        "Pack worker.",
    );
    let loaded = load(
        root.path(),
        SkillCheck::Skip,
        &CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(272_000),
    );
    let worker = loaded
        .pack_items
        .iter()
        .find(|item| item.kind == crate::packs::ItemType::Agents && item.name == "worker")
        .unwrap();
    let cases = frontmatter::AGENT_STRING_FIELDS
        .iter()
        .map(|field| (*field, "4.50", format!("{field}: \"4.50\"\n")))
        .chain(
            frontmatter::AGENT_LIST_FIELDS
                .iter()
                .map(|field| (*field, "[4.50]", format!("{field}: [\"4.50\"]\n"))),
        );
    for (field, value, expected) in cases {
        let written = customization::customize(
            root.path(),
            &[worker],
            false,
            &[(field.to_owned(), value.to_owned())],
        )
        .unwrap_or_else(|error| panic!("--set {field}={value}: {error}"));
        let text = std::fs::read_to_string(&written[0]).unwrap();
        assert!(
            text.contains(&expected),
            "--set {field}={value} wrote {text}"
        );
        std::fs::remove_file(&written[0]).unwrap();
    }
    drop(pack);
}

#[test]
fn smart_compact_frontmatter_trims_case_insensitive_off() {
    for raw in ["\" off \"", "\" OFF \""] {
        let root = fixture();
        definition(
            root.path(),
            "agents/worker.md",
            &format!("harness: pi\nsmart-compact: {raw}"),
            "Craft.",
        );
        let loaded = load_checked(root.path());
        assert!(loaded.errors.is_empty(), "{raw}: {:?}", loaded.errors);
        assert_eq!(
            loaded.agent_profiles.0["worker"].smart_compact,
            Some(crate::config::FlipCompact::Off),
            "{raw}"
        );
    }
}

#[test]
fn declared_name_containing_replacement_character_refuses_as_unsafe() {
    let root = fixture();
    definition(
        root.path(),
        "agents/worker.md",
        "name: \"bad\u{FFFD}\"\nharness: pi",
        "Craft.",
    );
    let loaded = load_checked(root.path());
    assert!(
        !loaded.agent_profiles.0.contains_key("worker"),
        "unsafe declared name must not load under its file stem: {:?}",
        loaded.agent_profiles.0.keys().collect::<Vec<_>>()
    );
    let path = root.path().join("agents/worker.md");
    let err = loaded
        .errors
        .iter()
        .find(|err| err.path == path)
        .unwrap_or_else(|| panic!("expected unsafe-name refusal, got {:?}", loaded.errors));
    assert_eq!(err.message, "has unsafe definition name \"bad\u{FFFD}\"");
}
