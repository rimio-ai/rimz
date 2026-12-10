use super::*;
use crate::agents::AgentStatus;
use crate::config::Profile;
use std::collections::BTreeMap;

fn caller(allowed: Option<Vec<&str>>) -> (AgentState, ProfilesConfig) {
    let mut caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.profile = Some("planner".to_owned());
    let profiles = ProfilesConfig::from(BTreeMap::from([(
        "planner".to_owned(),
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
            isolation: None,
            auto_compact: None,
            agent: "claude".to_owned(),
            description: None,
            model_reminder: None,
            keep_warm: None,
            headroom: None,
            idle_compact: None,
            smart_compact: None,
            subagents: allowed.map(|values| values.into_iter().map(str::to_owned).collect()),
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
        },
    )]));
    (caller, profiles)
}

#[test]
fn allowlist_checks_spec_and_agent_override() {
    let (caller, profiles) = caller(Some(vec!["explorer", "designer"]));
    let empty = ProfilesConfig::default();
    assert!(check_allowed(&caller, &profiles, &empty, " explorer ").is_ok());

    let error = check_allowed(&caller, &profiles, &empty, "codex").unwrap_err();
    assert!(error.to_string().contains("profile `planner`"));
    assert!(error.to_string().contains("[explorer, designer]"));
}

#[test]
fn caller_actual_kind_base_governs_allowlist_and_catalog() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/antigravity.md",
            "---\ndescription: Antigravity base\nsubagents: [other]\ntools: [Read]\n---\nAntigravity.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\nsubagents: [advisor]\ntools: [Read]\n---\nCodex.",
        ),
        (
            "agents/pi.md",
            "---\ndescription: Pi base\nsubagents: []\n---\nPi.",
        ),
        (
            "agents/mute.md",
            "---\ndescription: Mute\nharness: codex\nsubagents: []\n---\nMute.",
        ),
        (
            "agents/reviewer.md",
            "---\ndescription: Reviewer\nharness: antigravity\n---\nReviewer.",
        ),
        (
            "subagents/advisor.md",
            "---\ndescription: Advisor\nharness: antigravity\n---\nAdvisor.",
        ),
        (
            "subagents/other.md",
            "---\ndescription: Other\nharness: codex\n---\nOther.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let machine = crate::config::MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    let profiles = definitions.agent_profiles;
    let subagents = definitions.subagent_profiles;

    let make_caller = |kind: &str, profile: Option<&str>, legacy_agent: Option<&str>| {
        let mut agent = AgentState::stub(kind, "parent", AgentStatus::Running);
        agent.profile = profile.map(str::to_owned);
        if let Some(base) = legacy_agent {
            agent.record = Some(Box::new(crate::agents::LaunchRecord {
                agent: Some(base.to_owned()),
                ..Default::default()
            }));
        }
        agent
    };
    let reviewer_codex = make_caller("codex", Some("reviewer"), None);
    let reviewer_codex_legacy = make_caller("codex", Some("reviewer"), Some("mute"));
    let bare_codex = make_caller("codex", None, None);
    let bare_pi = make_caller("pi", None, None);
    let reviewer_agy = make_caller("antigravity", Some("reviewer"), None);
    let actual = vec![
        (
            "reviewer on codex allows advisor",
            check_allowed(&reviewer_codex, &profiles, &subagents, "advisor").is_ok(),
        ),
        (
            "reviewer on codex refuses other",
            check_allowed(&reviewer_codex, &profiles, &subagents, "other").is_err(),
        ),
        (
            "reviewer on codex ignores legacy record.agent",
            check_allowed(&reviewer_codex_legacy, &profiles, &subagents, "advisor").is_ok(),
        ),
        (
            "bare codex allows advisor",
            check_allowed(&bare_codex, &profiles, &subagents, "advisor").is_ok(),
        ),
        (
            "bare codex refuses other",
            check_allowed(&bare_codex, &profiles, &subagents, "other").is_err(),
        ),
        (
            "bare pi refuses advisor",
            check_allowed(&bare_pi, &profiles, &subagents, "advisor").is_err(),
        ),
        (
            "reviewer on antigravity allows other",
            check_allowed(&reviewer_agy, &profiles, &subagents, "other").is_ok(),
        ),
    ];
    assert_eq!(
        actual,
        vec![
            ("reviewer on codex allows advisor", true),
            ("reviewer on codex refuses other", true),
            ("reviewer on codex ignores legacy record.agent", true),
            ("bare codex allows advisor", true),
            ("bare codex refuses other", true),
            ("bare pi refuses advisor", true),
            ("reviewer on antigravity allows other", true),
        ]
    );
}

#[test]
fn missing_policy_allows_all_and_empty_policy_allows_none() {
    let (unrestricted, profiles) = caller(None);
    let empty = ProfilesConfig::default();
    assert!(check_allowed(&unrestricted, &profiles, &empty, "codex").is_ok());

    let mut bare = unrestricted;
    bare.profile = None;
    assert!(check_allowed(&bare, &profiles, &empty, "codex").is_ok());

    let (caller, profiles) = caller(Some(Vec::new()));
    assert!(check_allowed(&caller, &profiles, &empty, "explorer").is_err());
}

#[test]
fn mini_catalog_and_allowlist_keep_literal_runtime_names() {
    let (mut agent, profiles) = caller(Some(vec!["opencode-mini"]));
    let children: ProfilesConfig = toml::from_str("[opencode]\nagent = 'opencode'").unwrap();
    let listed = catalog(
        Some("planner"),
        None,
        ProfileScope::Agents,
        &profiles,
        &children,
        |_| false,
        |_| false,
    );
    assert!(matches!(listed, SubagentCatalog::Available(specs)
                if specs.len() == 1 && specs[0].name == "opencode-mini"
                    && specs[0].agent.as_deref() == Some("opencode")));
    agent.profile = Some("planner".into());
    assert!(check_allowed(&agent, &profiles, &children, "opencode-mini").is_ok());
    assert!(check_allowed(&agent, &profiles, &children, "opencode").is_err());
    let (agent, profiles) = caller(Some(vec!["opencode"]));
    assert!(check_allowed(&agent, &profiles, &children, "opencode-mini").is_err());
}

#[test]
fn alias_allowlists_name_their_kinds_base() {
    let children: ProfilesConfig =
        toml::from_str("[minimax]\nagent = 'minimax'\n[antigravity]\nagent = 'antigravity'")
            .unwrap();
    for (alias, kind) in [("mcode", "minimax"), ("agy", "antigravity")] {
        for (allowed, requested) in [(alias, kind), (kind, alias)] {
            let (agent, profiles) = caller(Some(vec![allowed]));
            let listed = catalog(
                Some("planner"),
                None,
                ProfileScope::Agents,
                &profiles,
                &children,
                |_| false,
                |_| false,
            );
            assert!(
                matches!(&listed, SubagentCatalog::Available(specs)
                        if specs.len() == 1 && specs[0].name == kind),
                "{allowed}: {listed:?}"
            );
            assert!(
                check_allowed(&agent, &profiles, &children, requested).is_ok(),
                "{allowed}"
            );
        }
    }

    let (agent, profiles) = caller(Some(vec!["agy"]));
    let listed = catalog(
        Some("planner"),
        None,
        ProfileScope::Agents,
        &profiles,
        &ProfilesConfig::default(),
        |_| false,
        |_| false,
    );
    assert_eq!(listed, SubagentCatalog::Disabled);
    assert!(check_allowed(&agent, &profiles, &ProfilesConfig::default(), "agy").is_ok());
}

#[test]
fn catalog_lists_subagent_profiles() {
    let (_, profiles) = caller(None);
    let subagent_profiles = ProfilesConfig::from(BTreeMap::from([(
        "explorer".to_owned(),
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
            isolation: None,
            auto_compact: None,
            agent: "claude".to_owned(),
            description: Some("Finds files and traces code paths".to_owned()),
            subagents: None,
            model_reminder: None,
            keep_warm: None,
            headroom: None,
            idle_compact: None,
            smart_compact: None,
            mode: None,
            model: Some("sonnet".to_owned()),
            inherit_model: false,
            effort: Some("low".to_owned()),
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
        },
    )]));

    let SubagentCatalog::Available(specs) = catalog(
        None,
        None,
        ProfileScope::Agents,
        &profiles,
        &subagent_profiles,
        |_| false,
        |_| false,
    ) else {
        panic!("unrestricted catalog is available");
    };
    assert_eq!(
        specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>(),
        ["explorer"]
    );
}

#[test]
fn catalog_filters_by_literal_name_and_distinguishes_disabled() {
    let (_, profiles) = caller(Some(vec!["explorer"]));
    let subagent_profiles: ProfilesConfig =
        toml::from_str("[explorer]\nagent = 'claude'\n[reviewer]\nagent = 'codex'").unwrap();
    let SubagentCatalog::Available(specs) = catalog(
        Some("planner"),
        None,
        ProfileScope::Agents,
        &profiles,
        &subagent_profiles,
        |_| false,
        |_| false,
    ) else {
        panic!("non-empty allowlist is available");
    };
    assert_eq!(
        specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>(),
        ["explorer"]
    );

    let (_, profiles) = caller(Some(Vec::new()));
    for subagent_profiles in [ProfilesConfig::default(), subagent_profiles] {
        assert_eq!(
            catalog(
                Some("planner"),
                None,
                ProfileScope::Agents,
                &profiles,
                &subagent_profiles,
                |_| false,
                |_| false,
            ),
            SubagentCatalog::NoneAllowed
        );
    }
}

#[test]
fn catalog_without_profiles_is_disabled() {
    let (_, profiles) = caller(None);
    assert_eq!(
        catalog(
            Some("planner"),
            None,
            ProfileScope::Agents,
            &profiles,
            &ProfilesConfig::default(),
            |_| false,
            |_| false,
        ),
        SubagentCatalog::Disabled
    );
}

#[test]
fn catalog_with_no_matching_allowed_specs_is_disabled() {
    let (_, profiles) = caller(Some(vec!["missing"]));
    let subagent_profiles: ProfilesConfig = toml::from_str("[explorer]\nagent = 'claude'").unwrap();
    assert_eq!(
        catalog(
            Some("planner"),
            None,
            ProfileScope::Agents,
            &profiles,
            &subagent_profiles,
            |_| false,
            |_| false,
        ),
        SubagentCatalog::Disabled
    );
}

#[test]
fn reminder_renders_available_specs_and_disabled_policy() {
    let available = SubagentCatalog::Available(vec![
        SubagentProfile {
            name: "explorer".to_owned(),
            key: "explorer".to_owned(),
            agent: Some("claude".to_owned()),
            model: Some("sonnet".to_owned()),
            effort: Some("low".to_owned()),
            description: Some("Finds files and traces code paths".to_owned()),
        },
        SubagentProfile {
            name: "coder".to_owned(),
            key: "coder".to_owned(),
            agent: Some("codex".to_owned()),
            model: None,
            effort: None,
            description: None,
        },
    ]);
    let text = reminder(&available, "skill(rimz-subagents)");
    assert_eq!(
        text,
        format!(
            "{AVAILABLE_PREAMBLE}Launch them through skill(rimz-subagents). `subagent(x)` in \
                 any text means the profile `x` in this list:\n\n\
                 - `explorer`: Finds files and traces code paths\n\
                 - `coder`"
        )
    );
    assert_eq!(
        reminder(&available, "mcp(subagent)"),
        format!(
            "{AVAILABLE_PREAMBLE}Launch them through mcp(subagent). `subagent(x)` in any text \
                 means the profile `x` in this list:\n\n\
                 - `explorer`: Finds files and traces code paths\n\
                 - `coder`"
        )
    );
    assert_eq!(
        reminder(&SubagentCatalog::Disabled, "skill(rimz-subagents)"),
        "### Subagents\n\nNo subagent profile is configured for you, so none is listed here. Do the work yourself with your direct tools."
    );
    assert_eq!(
        reminder(&SubagentCatalog::NoneAllowed, "skill(rimz-subagents)"),
        "### Subagents\n\nSubagents are disabled for this agent: its profile allows none, so any subagent launch is refused. Do the work yourself with your direct tools."
    );
}

#[test]
fn profile_without_own_subagents_falls_back_to_kind_base_unless_native_agent_tool_is_set() {
    let home = tempfile::tempdir().unwrap();
    let def = |rel: &str, yaml: &str| {
        let path = home.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("---\ndescription: d\n{yaml}\n---\nB.\n")).unwrap();
    };
    def("agents/claude.md", "tools: [Read]\nsubagents: [other]");
    def("subagents/advisor.md", "harness: claude");
    def("subagents/other.md", "harness: claude");
    def("agents/parent.md", "harness: claude\nsubagents: [advisor]");
    def("agents/child.md", "extends: parent");
    def("agents/native.md", "harness: claude\ntools: [Agent]");
    let loaded = crate::config::definitions::load(
        home.path(),
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    let mut profiles = loaded.agent_profiles;
    assert_eq!(
        profiles.0["child"].definition.as_ref().unwrap().chain(),
        &["child", "parent"]
    );
    // Clear `child`'s own allowlist: under A11's unified seat rule, a profile without its own
    // `subagents:` reads the actual harness base; a Markdown profile listing native `Agent` still
    // blocks the harness base's allowlist.
    profiles.0.get_mut("child").unwrap().subagents = None;
    let empty = ProfilesConfig::default();
    let check = |name| {
        allowed_specs(
            Some(name),
            Some("claude"),
            ProfileScope::Agents,
            &profiles,
            &empty,
        )
    };
    assert_eq!(check("child"), Some(vec!["other".to_owned()]));
    assert_eq!(check("native"), None);
    assert_eq!(check("parent"), Some(vec!["advisor".to_owned()]));
}

#[test]
fn embedded_caller_catalog_shows_own_subagents_bare_and_hides_embedded_from_other_callers() {
    let home = tempfile::tempdir().unwrap();
    let write = |rel: &str, body: &str| {
        let path = home.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write(
        "subagents/helper.md",
        "---\ndescription: Shared helper\nharness: claude\neffort: low\ntools: [Read]\n---\nShared.",
    );
    write(
        "subagents/scout.md",
        "---\ndescription: Shared scout\nharness: claude\ntools: [Read]\n---\nScout.",
    );
    write(
        "agents/parent_with_helper.md",
        "---\ndescription: Shared parent\nharness: claude\nsubagents: [helper, scout]\n---\nParent.",
    );
    write(
        "workflows/land/workflow.js",
        "export const meta = { name: 'land' }\nexport default async function () {}\n",
    );
    write(
        "workflows/land/subagents/helper.md",
        "---\ndescription: Land helper\nharness: codex\neffort: high\nfast: true\ntools: [Read]\n---\nLand helper.",
    );
    write(
        "workflows/land/agents/triager.md",
        "---\ndescription: Land triager\nharness: claude\nsubagents: [helper, scout]\n---\nTriager.",
    );
    write(
        "workflows/land/agents/open_triager.md",
        "---\ndescription: Open triager\nharness: claude\n---\nOpen.",
    );
    write(
        "workflows/land/agents/inherited_triager.md",
        "---\ndescription: Inherited triager\nextends: parent_with_helper\n---\nInherited.",
    );
    write(
        "workflows/other/workflow.js",
        "export const meta = { name: 'other' }\nexport default async function () {}\n",
    );
    write(
        "workflows/other/subagents/secret.md",
        "---\ndescription: Other secret\nharness: claude\ntools: [Read]\n---\nSecret.",
    );
    write(
        "workflows/other/agents/worker.md",
        "---\ndescription: Other worker\nharness: claude\n---\nWorker.",
    );
    let loaded = crate::config::definitions::load(
        home.path(),
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    let entries = |caller: Option<&str>| {
        let SubagentCatalog::Available(specs) = catalog(
            caller,
            Some("claude"),
            ProfileScope::Agents,
            &loaded.agent_profiles,
            &loaded.subagent_profiles,
            |key| loaded.failed.contains_key(key),
            |_| false,
        ) else {
            panic!("expected available catalog for {caller:?}");
        };
        specs
    };

    let triager = entries(Some("land~triager"));
    let helper = triager
        .iter()
        .find(|spec| spec.name == "helper")
        .expect("land~triager sees bare helper");
    assert_eq!(helper.key, "land~helper");
    assert_eq!(helper.agent.as_deref(), Some("codex"));
    assert_eq!(helper.effort.as_deref(), Some("high"));
    assert_eq!(helper.description.as_deref(), Some("Land helper"));
    let names: Vec<&str> = triager.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, ["helper", "scout"]);

    let open = entries(Some("land~open_triager"));
    let open_keys: Vec<(&str, &str)> = open
        .iter()
        .map(|spec| (spec.name.as_str(), spec.key.as_str()))
        .collect();
    assert_eq!(open_keys, [("helper", "land~helper"), ("scout", "scout")]);

    let inherited = entries(Some("land~inherited_triager"));
    let inherited_keys: Vec<(&str, &str)> = inherited
        .iter()
        .map(|spec| (spec.name.as_str(), spec.key.as_str()))
        .collect();
    assert_eq!(inherited_keys, [("helper", "helper"), ("scout", "scout")]);

    let outsider = entries(None);
    let outsider_keys: Vec<(&str, &str)> = outsider
        .iter()
        .map(|spec| (spec.name.as_str(), spec.key.as_str()))
        .collect();
    assert_eq!(outsider_keys, [("helper", "helper"), ("scout", "scout")]);

    let other = entries(Some("other~worker"));
    let other_keys: Vec<(&str, &str)> = other
        .iter()
        .map(|spec| (spec.name.as_str(), spec.key.as_str()))
        .collect();
    assert_eq!(
        other_keys,
        [
            ("helper", "helper"),
            ("scout", "scout"),
            ("secret", "other~secret")
        ]
    );
}

#[test]
fn embedded_catalog_hides_shared_subagents_claimed_by_workflow_agent_tree_or_broken_file() {
    let home = tempfile::tempdir().unwrap();
    let write = |rel: &str, body: &str| {
        let path = home.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write(
        "subagents/reviewer.md",
        "---\ndescription: Shared reviewer\nharness: claude\ntools: [Read]\n---\nShared reviewer.",
    );
    write(
        "subagents/helper.md",
        "---\ndescription: Shared helper\nharness: claude\ntools: [Read]\n---\nShared helper.",
    );
    write(
        "subagents/scout.md",
        "---\ndescription: Shared scout\nharness: claude\ntools: [Read]\n---\nShared scout.",
    );
    write(
        "workflows/land/workflow.js",
        "export const meta = { name: 'land' }\nexport default async function () {}\n",
    );
    write(
        "workflows/land/agents/open_triager.md",
        "---\ndescription: Open triager\nharness: claude\n---\nOpen.",
    );
    write(
        "workflows/land/agents/reviewer.md",
        "---\ndescription: Land agent reviewer\nharness: claude\n---\nAgent reviewer.",
    );
    write(
        "workflows/land/subagents/helper.md",
        "---\ndescription: Broken land helper\nextends: nonexistent_parent\n---\nBroken.",
    );
    let loaded = crate::config::definitions::load(
        home.path(),
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.failed.contains_key("land~helper"));

    let SubagentCatalog::Available(land_specs) = catalog(
        Some("land~open_triager"),
        Some("claude"),
        ProfileScope::Agents,
        &loaded.agent_profiles,
        &loaded.subagent_profiles,
        |key| loaded.failed.contains_key(key),
        |_| false,
    ) else {
        panic!("expected available catalog for land~open_triager");
    };
    let land_names: Vec<&str> = land_specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(land_names, ["scout"]);

    let SubagentCatalog::Available(outsider_specs) = catalog(
        None,
        Some("claude"),
        ProfileScope::Agents,
        &loaded.agent_profiles,
        &loaded.subagent_profiles,
        |key| loaded.failed.contains_key(key),
        |_| false,
    ) else {
        panic!("expected available catalog for outsider");
    };
    let outsider_names: Vec<&str> = outsider_specs
        .iter()
        .map(|spec| spec.name.as_str())
        .collect();
    assert_eq!(outsider_names, ["helper", "reviewer", "scout"]);
}

#[test]
fn bare_harness_seat_reads_actual_kind_base_allowlist_and_catalog() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/codex.md",
            "---\ndescription: Codex base\ntools: [Read]\nsubagents: [scout]\n---\nCodex.\n",
        ),
        (
            "subagents/scout.md",
            "---\ndescription: Scout\nharness: codex\ntools: [Read]\n---\nScout.\n",
        ),
        (
            "subagents/other.md",
            "---\ndescription: Other\nharness: codex\ntools: [Read]\n---\nOther.\n",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let machine = crate::config::MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);

    let bare_codex = AgentState::stub("codex", "bare-codex", AgentStatus::Running);
    assert!(
        check_allowed(
            &bare_codex,
            &definitions.agent_profiles,
            &definitions.subagent_profiles,
            "scout"
        )
        .is_ok()
    );
    assert!(
        check_allowed(
            &bare_codex,
            &definitions.agent_profiles,
            &definitions.subagent_profiles,
            "other"
        )
        .is_err(),
        "bare codex seat must inherit subagents allowlist from codex harness base"
    );
}

#[test]
fn repo_catalog_follows_referrer_tiers() {
    let mut profiles = ProfilesConfig::default();
    let mut subagents = ProfilesConfig::default();
    let make = |agent: &str, desc: &str| Profile {
        agent: agent.to_owned(),
        description: Some(desc.to_owned()),
        ..Profile::default()
    };
    profiles
        .0
        .insert("home_lead".to_owned(), make("claude", "Home lead"));
    profiles
        .0
        .insert("~repo_lead".to_owned(), make("claude", "Repo lead"));
    profiles
        .0
        .insert("ship~lead".to_owned(), make("claude", "Ship lead"));
    profiles
        .0
        .insert("homewf~lead".to_owned(), make("claude", "Home wf lead"));

    subagents
        .0
        .insert("shared".to_owned(), make("claude", "Home shared"));
    subagents
        .0
        .insert("home_only".to_owned(), make("claude", "Home only"));
    subagents
        .0
        .insert("~shared".to_owned(), make("codex", "Repo shared"));
    subagents
        .0
        .insert("~repo_only".to_owned(), make("codex", "Repo only"));
    subagents
        .0
        .insert("ship~wf_only".to_owned(), make("codex", "Ship only"));
    subagents
        .0
        .insert("homewf~wf_only".to_owned(), make("codex", "Homewf only"));
    subagents
        .0
        .insert("broken_in_repo".to_owned(), make("claude", "Home intact"));

    let failed = |key: &str| key == "~broken_in_repo";
    let is_repo_wf = |wf: &str| wf == "ship";

    let entries = |profile: Option<&str>, kind: Option<&str>| {
        let SubagentCatalog::Available(specs) = catalog(
            profile,
            kind,
            ProfileScope::Agents,
            &profiles,
            &subagents,
            failed,
            is_repo_wf,
        ) else {
            panic!("expected available catalog for ({profile:?}, {kind:?})");
        };
        specs
            .into_iter()
            .map(|spec| (spec.name, spec.key))
            .collect::<Vec<_>>()
    };

    // Doorway (no caller) and repo caller see repo rows shadowing home, and failed repo claims hide
    // home.
    for (profile, kind) in [(None, None), (Some("~repo_lead"), Some("claude"))] {
        assert_eq!(
            entries(profile, kind),
            vec![
                ("home_only".to_owned(), "home_only".to_owned()),
                ("repo_only".to_owned(), "~repo_only".to_owned()),
                ("shared".to_owned(), "~shared".to_owned()),
            ],
            "({profile:?}, {kind:?})"
        );
    }

    // Repo workflow caller sees own > repo > machine, and failed repo claims hide home.
    assert_eq!(
        entries(Some("ship~lead"), Some("claude")),
        vec![
            ("home_only".to_owned(), "home_only".to_owned()),
            ("repo_only".to_owned(), "~repo_only".to_owned()),
            ("shared".to_owned(), "~shared".to_owned()),
            ("wf_only".to_owned(), "ship~wf_only".to_owned()),
        ]
    );

    // Home workflow caller sees own > machine ONLY; never repo rows or repo failures.
    assert_eq!(
        entries(Some("homewf~lead"), Some("claude")),
        vec![
            ("broken_in_repo".to_owned(), "broken_in_repo".to_owned()),
            ("home_only".to_owned(), "home_only".to_owned()),
            ("shared".to_owned(), "shared".to_owned()),
            ("wf_only".to_owned(), "homewf~wf_only".to_owned()),
        ]
    );

    // Home profile and bare kind callers see machine ONLY; never repo rows or repo failures.
    for (profile, kind) in [(Some("home_lead"), Some("claude")), (None, Some("claude"))] {
        assert_eq!(
            entries(profile, kind),
            vec![
                ("broken_in_repo".to_owned(), "broken_in_repo".to_owned()),
                ("home_only".to_owned(), "home_only".to_owned()),
                ("shared".to_owned(), "shared".to_owned()),
            ],
            "({profile:?}, {kind:?})"
        );
    }

    // Refusal text strips `~` so users never see internal keys.
    let mut repo_caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    repo_caller.profile = Some("~repo_lead".to_owned());
    profiles.0.get_mut("~repo_lead").unwrap().subagents = Some(vec!["~repo_only".to_owned()]);
    let err = check_allowed(&repo_caller, &profiles, &subagents, "~shared")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("profile `repo_lead`")
            && err.contains("[repo_only]")
            && err.contains("`shared`")
            && !err.contains('~'),
        "{err}"
    );
}
