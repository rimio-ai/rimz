use std::collections::BTreeMap;

use crate::agents::{
    DisplayTierSource, EffortAuthority, ModelCatalog, ModelEffort, ModelSource, ProviderLogin,
    ShadowedDisplayTier, find_runtime,
};
use crate::config::tiers::{ModelTier, TierConfig, TierProvenance};
use crate::config::{MachineConfig, Profile};
use crate::ids::{AgentKind, LoginKey};
use crate::{RuntimePaths, WorkspaceId};

fn temp_paths() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    (dir, paths)
}

fn no_login(_kind: &str) -> Option<LoginKey> {
    None
}

fn usual() -> Vec<String> {
    ["low", "medium", "high", "xhigh", "max"]
        .map(str::to_owned)
        .to_vec()
}

fn concrete_profile(agent: &str, model: &str) -> Profile {
    Profile {
        agent: agent.to_owned(),
        model: Some(model.to_owned()),
        ..Profile::default()
    }
}

fn write_codex_cache(
    paths: &RuntimePaths,
    login: &LoginKey,
    entries: &[(&str, bool, &[&str])],
    targets: &[(&str, &str)],
) {
    let path = paths.shared_model_catalog_path(login);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let catalog: Vec<_> = entries
        .iter()
        .map(|(id, hidden, efforts)| {
            serde_json::json!({
                "id": id,
                "hidden": hidden,
                "upgrade": serde_json::Value::Null,
                "supportedReasoningEfforts": efforts,
            })
        })
        .collect();
    let targets: BTreeMap<_, _> = targets.iter().copied().collect();
    let payload = serde_json::json!({
        "version": 1,
        "fetched_at": 1_700_000_000_000u64,
        "failed_at": serde_json::Value::Null,
        "failed_error": serde_json::Value::Null,
        "catalog": catalog,
        "targets": targets,
    });
    std::fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
}

#[test]
fn default_config_assigns_tiers_sources_and_group_order() {
    let (_dir, paths) = temp_paths();
    let catalog = ModelCatalog::build(&MachineConfig::default(), &paths, no_login);

    let summary: Vec<_> = catalog
        .entries()
        .iter()
        .map(|e| {
            (
                e.name.as_str(),
                e.provider.as_deref(),
                e.display_tier,
                e.tier_source,
                e.routing_tier,
                e.source,
            )
        })
        .collect();

    assert_eq!(
        summary,
        vec![
            (
                "fable",
                Some("claude"),
                Some(ModelTier::Principal),
                Some(DisplayTierSource::Routing),
                Some(ModelTier::Principal),
                ModelSource::Builtin,
            ),
            (
                "opus",
                Some("claude"),
                Some(ModelTier::Senior),
                Some(DisplayTierSource::Routing),
                Some(ModelTier::Senior),
                ModelSource::Builtin,
            ),
            (
                "astra",
                Some("codex"),
                Some(ModelTier::Senior),
                Some(DisplayTierSource::Routing),
                Some(ModelTier::Senior),
                ModelSource::Builtin,
            ),
            (
                "neon",
                Some("antigravity"),
                Some(ModelTier::Senior),
                Some(DisplayTierSource::BuiltinDisplay),
                None,
                ModelSource::Builtin,
            ),
            (
                "carbon",
                Some("antigravity"),
                Some(ModelTier::Senior),
                Some(DisplayTierSource::BuiltinDisplay),
                None,
                ModelSource::Builtin,
            ),
            (
                "argon",
                Some("antigravity"),
                Some(ModelTier::Senior),
                Some(DisplayTierSource::BuiltinDisplay),
                None,
                ModelSource::Builtin,
            ),
            (
                "sol",
                Some("codex"),
                Some(ModelTier::Junior),
                Some(DisplayTierSource::Routing),
                Some(ModelTier::Junior),
                ModelSource::Builtin,
            ),
            (
                "sonnet",
                Some("claude"),
                Some(ModelTier::Junior),
                Some(DisplayTierSource::Routing),
                Some(ModelTier::Junior),
                ModelSource::Builtin,
            ),
            (
                "terra",
                Some("codex"),
                Some(ModelTier::Junior),
                Some(DisplayTierSource::BuiltinDisplay),
                None,
                ModelSource::Builtin,
            ),
            (
                "helium",
                Some("antigravity"),
                Some(ModelTier::Junior),
                Some(DisplayTierSource::BuiltinDisplay),
                None,
                ModelSource::Builtin,
            ),
            (
                "hydrogen",
                Some("antigravity"),
                Some(ModelTier::Junior),
                Some(DisplayTierSource::BuiltinDisplay),
                None,
                ModelSource::Builtin,
            ),
            (
                "luna",
                Some("codex"),
                Some(ModelTier::Intern),
                Some(DisplayTierSource::Routing),
                Some(ModelTier::Intern),
                ModelSource::Builtin,
            ),
            (
                "haiku",
                Some("claude"),
                Some(ModelTier::Intern),
                Some(DisplayTierSource::Routing),
                Some(ModelTier::Intern),
                ModelSource::Builtin,
            ),
            (
                "flash",
                Some("antigravity"),
                Some(ModelTier::Intern),
                Some(DisplayTierSource::BuiltinDisplay),
                None,
                ModelSource::Builtin,
            ),
            (
                "gemini-pro-orchestrator-neon",
                Some("antigravity"),
                None,
                None,
                None,
                ModelSource::Builtin,
            ),
            (
                "gemini-pro-orchestrator",
                Some("antigravity"),
                None,
                None,
                None,
                ModelSource::Builtin,
            ),
            (
                "gemini-pro-orchestrator-argon",
                Some("antigravity"),
                None,
                None,
                None,
                ModelSource::Builtin,
            ),
        ]
    );
    assert!(catalog.shadowed_display().is_empty());
}

#[test]
fn variant_inherits_base_tier_effort_and_sits_right_after_base() {
    let (_dir, paths) = temp_paths();
    let mut config = MachineConfig::default();
    config.agents.profiles.0.insert(
        "opus-wide".to_owned(),
        concrete_profile("claude", "opus[1m]"),
    );
    let catalog = ModelCatalog::build(&config, &paths, no_login);

    let senior_names: Vec<_> = catalog
        .entries()
        .iter()
        .filter(|e| e.display_tier == Some(ModelTier::Senior))
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(
        senior_names,
        vec!["opus", "opus[1m]", "astra", "neon", "carbon", "argon"]
    );

    let opus = catalog.entry_for("opus").unwrap();
    let variant = catalog.entry_for("opus[1m]").unwrap();
    assert_eq!(variant.provider.as_deref(), Some("claude"));
    assert_eq!(variant.display_tier, Some(ModelTier::Senior));
    assert_eq!(variant.tier_source, Some(DisplayTierSource::Inherited));
    assert_eq!(variant.routing_tier, None);
    assert_eq!(variant.effort, opus.effort);
    assert!(variant.fast);
    assert_eq!(variant.source, ModelSource::Profile);
}

#[test]
fn routing_config_display_shadow_and_unrouted_default_precedence() {
    let (_dir, paths) = temp_paths();
    let mut config = MachineConfig {
        tiers: toml::from_str::<TierConfig>(
            r#"
senior = ["astra"]
junior = ["neon", "sol", "sonnet"]

[display]
argon = "principal"
"deepseek-v4.1-flash" = "junior"
"orphan-display-only" = "intern"
astra = "intern"
"#,
        )
        .unwrap(),
        ..MachineConfig::default()
    };
    config.agents.profiles.0.insert(
        "deepseek-flash-mini".to_owned(),
        concrete_profile("opencode", "deepseek-v4.1-flash"),
    );

    let catalog = ModelCatalog::build(&config, &paths, no_login);

    // Routing beats built-in display (`neon` moved into junior routing).
    let neon = catalog.entry_for("neon").unwrap();
    assert_eq!(neon.display_tier, Some(ModelTier::Junior));
    assert_eq!(neon.tier_source, Some(DisplayTierSource::Routing));
    assert_eq!(neon.routing_tier, Some(ModelTier::Junior));

    // `[tiers.display]` overrides a built-in display tier (`argon` -> Principal).
    let argon = catalog.entry_for("argon").unwrap();
    assert_eq!(argon.display_tier, Some(ModelTier::Principal));
    assert_eq!(argon.tier_source, Some(DisplayTierSource::ConfigDisplay));
    assert_eq!(argon.routing_tier, None);

    // `[tiers.display]` places an unowned model (`deepseek-v4.1-flash` -> Junior) and creates a
    // `TiersConfig` entry when the model appears nowhere else.
    let deepseek = catalog.entry_for("deepseek-v4.1-flash").unwrap();
    assert_eq!(deepseek.provider.as_deref(), Some("opencode"));
    assert_eq!(deepseek.display_tier, Some(ModelTier::Junior));
    assert_eq!(deepseek.tier_source, Some(DisplayTierSource::ConfigDisplay));
    assert_eq!(deepseek.routing_tier, None);
    assert_eq!(deepseek.source, ModelSource::Profile);

    let orphan = catalog.entry_for("orphan-display-only").unwrap();
    assert_eq!(orphan.provider, None);
    assert_eq!(orphan.display_tier, Some(ModelTier::Intern));
    assert_eq!(orphan.tier_source, Some(DisplayTierSource::ConfigDisplay));
    assert_eq!(orphan.routing_tier, None);
    assert_eq!(orphan.source, ModelSource::TiersConfig);

    // Unrouted default-row model keeps its default row as BuiltinDisplay (`opus`).
    let opus = catalog.entry_for("opus").unwrap();
    assert_eq!(opus.display_tier, Some(ModelTier::Senior));
    assert_eq!(opus.tier_source, Some(DisplayTierSource::BuiltinDisplay));
    assert_eq!(opus.routing_tier, None);

    // Routing tier beats `[tiers.display]` and records a shadowed override (`astra`).
    let astra = catalog.entry_for("astra").unwrap();
    assert_eq!(astra.display_tier, Some(ModelTier::Senior));
    assert_eq!(astra.tier_source, Some(DisplayTierSource::Routing));
    assert_eq!(astra.routing_tier, Some(ModelTier::Senior));
    assert_eq!(
        catalog.shadowed_display(),
        &[ShadowedDisplayTier {
            model: "astra".to_owned(),
            display_tier: ModelTier::Intern,
            routing_tier: ModelTier::Senior,
        }]
    );
}

#[test]
fn effort_authority_matches_each_provider_contract() {
    let (_dir, paths) = temp_paths();
    let mut config = MachineConfig::default();
    config.agents.profiles.0.insert(
        "hermes-work".to_owned(),
        concrete_profile("hermes", "hermes-custom"),
    );
    config
        .agents
        .profiles
        .0
        .insert("pi-work".to_owned(), concrete_profile("pi", "pi-custom"));
    config.agents.profiles.0.insert(
        "oc-work".to_owned(),
        concrete_profile("opencode", "deepseek-v4.1-flash"),
    );
    config.agents.profiles.0.insert(
        "ds-work".to_owned(),
        concrete_profile("deepseek", "deepseek-chat"),
    );
    config.tiers = toml::from_str::<TierConfig>(
        r#"
junior = ["unowned-model", "sol", "sonnet"]
"#,
    )
    .unwrap();

    let catalog = ModelCatalog::build(&config, &paths, no_login);

    // Antigravity: authoritative, cut at each model's max_effort, default high, max_runs_as.
    for name in ["helium", "neon"] {
        let entry = catalog.entry_for(name).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(
            entry.effort,
            ModelEffort {
                status: EffortAuthority::Authoritative,
                levels: ["low", "medium", "high", "xhigh"]
                    .map(str::to_owned)
                    .to_vec(),
                default: Some("high".to_owned()),
                max_runs_as: Some("xhigh".to_owned()),
                unlisted_levels_pass_through: false,
            },
            "{name}"
        );
    }
    let carbon = catalog.entry_for("carbon").unwrap();
    assert_eq!(
        carbon.effort,
        ModelEffort {
            status: EffortAuthority::Authoritative,
            levels: ["low", "medium", "high"].map(str::to_owned).to_vec(),
            default: Some("high".to_owned()),
            max_runs_as: Some("high".to_owned()),
            unlisted_levels_pass_through: true,
        }
    );

    // Antigravity Orchestrator: takes no effort.
    let orch = catalog.entry_for("gemini-pro-orchestrator").unwrap();
    assert_eq!(
        orch.effort,
        ModelEffort {
            status: EffortAuthority::None,
            levels: Vec::new(),
            default: None,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );

    // Hermes: authoritative, none..ultra, includes max so max_runs_as is None.
    let hermes = catalog.entry_for("hermes-custom").unwrap();
    assert_eq!(
        hermes.effort,
        ModelEffort {
            status: EffortAuthority::Authoritative,
            levels: [
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"
            ]
            .map(str::to_owned)
            .to_vec(),
            default: None,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );

    // Claude (flag-passing): unchecked with usual list, opus default xhigh, fable default high.
    let opus = catalog.entry_for("opus").unwrap();
    assert_eq!(
        opus.effort,
        ModelEffort {
            status: EffortAuthority::Unchecked,
            levels: usual(),
            default: Some("xhigh".to_owned()),
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );
    let fable = catalog.entry_for("fable").unwrap();
    assert_eq!(fable.effort.default.as_deref(), Some("high"));

    // Pi (another flag-passing kind): unchecked with usual list, default xhigh.
    let pi = catalog.entry_for("pi-custom").unwrap();
    assert_eq!(
        pi.effort,
        ModelEffort {
            status: EffortAuthority::Unchecked,
            levels: usual(),
            default: Some("xhigh".to_owned()),
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );

    // Codex without cache: unchecked with usual list, default xhigh.
    let astra = catalog.entry_for("astra").unwrap();
    assert_eq!(
        astra.effort,
        ModelEffort {
            status: EffortAuthority::Unchecked,
            levels: usual(),
            default: Some("xhigh".to_owned()),
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );

    // OpenCode: unchecked (never spawns opencode serve).
    let oc = catalog.entry_for("deepseek-v4.1-flash").unwrap();
    assert_eq!(
        oc.effort,
        ModelEffort {
            status: EffortAuthority::Unchecked,
            levels: usual(),
            default: None,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );

    // DeepSeek: no effort support.
    let ds = catalog.entry_for("deepseek-chat").unwrap();
    assert_eq!(
        ds.effort,
        ModelEffort {
            status: EffortAuthority::None,
            levels: Vec::new(),
            default: None,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );

    // Providerless model: unchecked with usual list.
    let unowned = catalog.entry_for("unowned-model").unwrap();
    assert_eq!(unowned.provider, None);
    assert_eq!(
        unowned.effort,
        ModelEffort {
            status: EffortAuthority::Unchecked,
            levels: usual(),
            default: None,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    );
}

#[test]
fn codex_cache_makes_efforts_authoritative_and_lists_uncovered_non_hidden_ids() {
    let (_dir, paths) = temp_paths();
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("codex")).key();
    write_codex_cache(
        &paths,
        &login,
        &[
            (
                "gpt-6.1-sol",
                false,
                &["low", "medium", "high", "xhigh", "max", "ultra"],
            ),
            ("gpt-6.2-astra", false, &["medium", "high", "xhigh"]),
            ("gpt-6-luna", false, &["low", "medium", "high"]),
            ("gpt-6-zeta", false, &["low"]),
            ("gpt-6-extra", false, &["low", "high"]),
            ("o3-probe", false, &["low", "medium"]),
            ("gpt-hidden-internal", true, &["low", "high"]),
        ],
        &[("astra", "gpt-6.2-astra")],
    );

    let mut config = MachineConfig {
        tiers: toml::from_str::<TierConfig>(r#"junior = ["o3-probe", "sol", "sonnet"]"#).unwrap(),
        ..MachineConfig::default()
    };
    config
        .models
        .entry(AgentKind::new_unchecked("codex"))
        .or_default()
        .insert("sol".to_owned(), "gpt-6.1-sol".to_owned());

    // Without a login returned, Codex stays unchecked and no provider-catalog entries appear.
    let without_login = ModelCatalog::build(&config, &paths, no_login);
    assert_eq!(
        without_login.entry_for("sol").unwrap().effort.status,
        EffortAuthority::Unchecked
    );
    assert!(without_login.entry_for("gpt-6-extra").is_none());

    // With the login returned, Codex resolves pin -> targets -> baked id against the cache.
    let catalog = ModelCatalog::build(&config, &paths, |kind| {
        (kind == "codex").then(|| login.clone())
    });

    // Pin rung (`sol` pinned to `gpt-6.1-sol`).
    let sol = catalog.entry_for("sol").unwrap();
    assert_eq!(sol.effort.status, EffortAuthority::Authoritative);
    assert_eq!(
        sol.effort.levels,
        ["low", "medium", "high", "xhigh", "max", "ultra"].map(str::to_owned)
    );
    assert_eq!(sol.effort.default.as_deref(), Some("xhigh"));
    // Pinned id joins `sol` aliases and is not duplicated as a provider-catalog entry.
    assert!(sol.aliases.iter().any(|a| a == "gpt-6.1-sol"));
    assert_eq!(catalog.entry_for("gpt-6.1-sol").unwrap().name, "sol");
    assert_eq!(
        catalog
            .entries()
            .iter()
            .filter(|e| e.name == "gpt-6.1-sol")
            .count(),
        0
    );

    // Cache `targets` rung (`astra` -> `gpt-6.2-astra`).
    let astra = catalog.entry_for("astra").unwrap();
    assert_eq!(astra.effort.status, EffortAuthority::Authoritative);
    assert_eq!(
        astra.effort.levels,
        ["medium", "high", "xhigh"].map(str::to_owned)
    );
    assert_eq!(catalog.entry_for("gpt-6.2-astra").unwrap().name, "astra");
    assert_eq!(
        catalog
            .entries()
            .iter()
            .filter(|e| e.name == "gpt-6.2-astra")
            .count(),
        0
    );

    // Baked id rung (`luna` -> `gpt-6-luna`).
    let luna = catalog.entry_for("luna").unwrap();
    assert_eq!(luna.effort.status, EffortAuthority::Authoritative);
    assert_eq!(
        luna.effort.levels,
        ["low", "medium", "high"].map(str::to_owned)
    );

    // Uncovered non-hidden cached id becomes a `ProviderCatalog` entry; hidden id is omitted.
    let extra = catalog.entry_for("gpt-6-extra").unwrap();
    assert_eq!(extra.provider.as_deref(), Some("codex"));
    assert_eq!(extra.display_tier, None);
    assert_eq!(extra.source, ModelSource::ProviderCatalog);
    assert_eq!(extra.effort.status, EffortAuthority::Authoritative);
    assert_eq!(extra.effort.levels, ["low", "high"].map(str::to_owned));
    assert!(catalog.entry_for("gpt-hidden-internal").is_none());

    // Uncovered ids keep the provider catalog's order.
    let from_provider: Vec<_> = catalog
        .entries()
        .iter()
        .filter(|e| e.source == ModelSource::ProviderCatalog)
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(from_provider, ["gpt-6-zeta", "gpt-6-extra"]);

    // A routed id no adapter prefix claims takes the provider whose catalog lists it.
    assert_eq!(without_login.entry_for("o3-probe").unwrap().provider, None);
    let routed = catalog.entry_for("o3-probe").unwrap();
    assert_eq!(routed.provider.as_deref(), Some("codex"));
    assert_eq!(routed.id.as_deref(), Some("o3-probe"));
    assert_eq!(routed.routing_tier, Some(ModelTier::Junior));
    assert_eq!(routed.source, ModelSource::TiersConfig);
    assert_eq!(routed.effort.status, EffortAuthority::Authoritative);
    assert_eq!(routed.effort.levels, ["low", "medium"].map(str::to_owned));
}

#[test]
fn routed_full_id_stays_apart_from_its_alias() {
    let (_dir, paths) = temp_paths();
    let config = MachineConfig {
        tiers: toml::from_str::<TierConfig>(
            r#"
principal = ["gpt-6-sol"]

[display]
"gpt-6-sol" = "intern"
"#,
        )
        .unwrap(),
        ..MachineConfig::default()
    };
    let catalog = ModelCatalog::build(&config, &paths, no_login);

    let full_id = catalog.entry_for("gpt-6-sol").unwrap();
    assert_eq!(full_id.name, "gpt-6-sol");
    assert_eq!(full_id.provider.as_deref(), Some("codex"));
    assert_eq!(full_id.routing_tier, Some(ModelTier::Principal));
    assert_eq!(full_id.display_tier, Some(ModelTier::Principal));
    assert_eq!(full_id.source, ModelSource::TiersConfig);
    assert_eq!(
        catalog.entry_for("sol").unwrap().routing_tier,
        Some(ModelTier::Junior)
    );
    for spelling in ["gpt-6-sol", "sol"] {
        assert_eq!(
            catalog.entry_for(spelling).unwrap().routing_tier,
            config.tiers.tier_for_model("codex", spelling),
            "{spelling}"
        );
    }

    assert_eq!(
        catalog.shadowed_display(),
        &[ShadowedDisplayTier {
            model: "gpt-6-sol".to_owned(),
            display_tier: ModelTier::Intern,
            routing_tier: ModelTier::Principal,
        }]
    );
}

#[test]
fn replaced_id_stops_selecting_the_alias_that_moved_off_it() {
    let (_dir, paths) = temp_paths();
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("codex")).key();
    write_codex_cache(
        &paths,
        &login,
        &[
            ("gpt-6.1-sol", false, &["low", "high"]),
            ("gpt-6-sol", false, &["low"]),
            ("gpt-6.2-astra", false, &["medium"]),
            ("gpt-6-astra", false, &["high"]),
        ],
        &[("astra", "gpt-6.2-astra")],
    );
    let mut config = MachineConfig::default();
    config
        .models
        .entry(AgentKind::new_unchecked("codex"))
        .or_default()
        .insert("sol".to_owned(), "gpt-6.1-sol".to_owned());

    // A pin moves `sol` off its baked id, which launch then runs as written.
    let offline = ModelCatalog::build(&config, &paths, no_login);
    let sol = offline.entry_for("sol").unwrap();
    assert_eq!(sol.id.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(sol.aliases, ["gpt-6.1-sol"]);
    assert!(offline.entry_for("gpt-6-sol").is_none());
    assert_eq!(offline.describe("gpt-6-sol").source, ModelSource::Unlisted);

    // With the account catalog read, each replaced id is listed as its own release.
    let catalog = ModelCatalog::build(&config, &paths, |kind| {
        (kind == "codex").then(|| login.clone())
    });
    for (replaced, alias, efforts) in [
        ("gpt-6-sol", "sol", "low"),
        ("gpt-6-astra", "astra", "high"),
    ] {
        let entry = catalog.entry_for(replaced).unwrap();
        assert_eq!(entry.name, replaced);
        assert_eq!(entry.source, ModelSource::ProviderCatalog);
        assert_eq!(entry.effort.levels, [efforts]);
        let moved = catalog.entry_for(alias).unwrap();
        assert!(!moved.aliases.iter().any(|a| a == replaced), "{alias}");
    }
}

#[test]
fn nested_variants_stay_listed_after_their_base() {
    let (_dir, paths) = temp_paths();
    let config = MachineConfig {
        tiers: toml::from_str::<TierConfig>(
            r#"
[display]
"probe" = "junior"
"probe[a]" = "junior"
"probe[a][b]" = "junior"
"#,
        )
        .unwrap(),
        ..MachineConfig::default()
    };
    let catalog = ModelCatalog::build(&config, &paths, no_login);

    let probes: Vec<_> = catalog
        .entries()
        .iter()
        .filter(|e| e.name.starts_with("probe"))
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(probes, ["probe", "probe[a]", "probe[a][b]"]);
}

#[test]
fn effort_authority_is_classified_for_every_built_in_kind() {
    use EffortAuthority::{Authoritative, None as NoEffort, Unchecked};
    const USUAL: &[&str] = &["low", "medium", "high", "xhigh", "max"];
    let expected: &[(&str, EffortAuthority, &[&str])] = &[
        ("amp", NoEffort, &[]),
        (
            "antigravity",
            Authoritative,
            &["low", "medium", "high", "xhigh"],
        ),
        ("claude", Unchecked, USUAL),
        ("codex", Unchecked, USUAL),
        ("copilot", Unchecked, USUAL),
        ("deepseek", NoEffort, &[]),
        ("droid", NoEffort, &[]),
        ("grok", Unchecked, USUAL),
        (
            "hermes",
            Authoritative,
            &[
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
            ],
        ),
        ("kimi", NoEffort, &[]),
        ("kiro", Unchecked, USUAL),
        ("minimax", NoEffort, &[]),
        ("muse", Unchecked, USUAL),
        ("omp", Unchecked, USUAL),
        ("opencode", Unchecked, USUAL),
        ("pi", Unchecked, USUAL),
        ("qoder", Unchecked, USUAL),
        ("qwen", NoEffort, &[]),
    ];
    let covered: Vec<_> = expected.iter().map(|(kind, ..)| *kind).collect();
    let mut known: Vec<_> = crate::agents::known_kinds().collect();
    known.sort_unstable();
    assert_eq!(covered, known);

    let model_for = |kind: &str| format!("probe-model-for-{kind}");
    let mut config = MachineConfig::default();
    for kind in &covered {
        config.agents.profiles.0.insert(
            format!("{kind}-probe"),
            concrete_profile(kind, &model_for(kind)),
        );
    }
    let (_dir, paths) = temp_paths();
    let catalog = ModelCatalog::build(&config, &paths, no_login);

    for (kind, status, levels) in expected {
        let entry = catalog.entry_for(&model_for(kind)).unwrap();
        assert_eq!(entry.provider.as_deref(), Some(*kind));
        assert_eq!(entry.effort.status, *status, "{kind}");
        assert_eq!(entry.effort.levels, *levels, "{kind}");
    }
}

#[test]
fn aliases_sources_and_tier_profiles_behave_as_specified() {
    let (_dir, paths) = temp_paths();
    let mut config = MachineConfig::default();
    let codex_pins = config
        .models
        .entry(AgentKind::new_unchecked("codex"))
        .or_default();
    codex_pins.insert("sol".to_owned(), "gpt-6.1-sol".to_owned());
    codex_pins.insert("fast-custom".to_owned(), "gpt-6-custom".to_owned());
    config
        .models
        .entry(AgentKind::new_unchecked("antigravity"))
        .or_default()
        .insert("my-carbon".to_owned(), "gemini-4-carbon".to_owned());

    // Concrete profile adds a `Profile` entry; a tier-resolved profile must not add one.
    config.agents.profiles.0.insert(
        "oc-ds".to_owned(),
        concrete_profile("opencode", "deepseek-v4.1-flash"),
    );
    config.agents.profiles.0.insert(
        "tiered-coder".to_owned(),
        Profile {
            agent: "claude".to_owned(),
            model: Some("tier-resolved-only".to_owned()),
            model_tier: Some(TierProvenance {
                tier: ModelTier::Senior,
                fell_back: false,
            }),
            ..Profile::default()
        },
    );

    let catalog = ModelCatalog::build(&config, &paths, no_login);

    // Built-in id acts as alias and resolves back to the entry.
    let neon = catalog.entry_for("gemini-4-neon").unwrap();
    assert_eq!(neon.name, "neon");
    assert_eq!(neon.id.as_deref(), Some("gemini-4-neon"));
    assert!(neon.aliases.iter().any(|a| a == "gemini-4-neon"));

    // Pin on existing alias joins its aliases; pin on unknown alias creates `AliasPin`.
    assert_eq!(catalog.entry_for("gpt-6.1-sol").unwrap().name, "sol");
    let custom = catalog.entry_for("fast-custom").unwrap();
    assert_eq!(custom.source, ModelSource::AliasPin);
    assert_eq!(custom.provider.as_deref(), Some("codex"));
    assert_eq!(custom.id.as_deref(), Some("gpt-6-custom"));
    assert_eq!(
        catalog.entry_for("gpt-6-custom").unwrap().name,
        "fast-custom"
    );

    // ValueFlag alias pin resolves effort ceiling and default from its pinned target id.
    let my_carbon = catalog.entry_for("my-carbon").unwrap();
    assert_eq!(my_carbon.source, ModelSource::AliasPin);
    assert_eq!(my_carbon.provider.as_deref(), Some("antigravity"));
    assert_eq!(my_carbon.id.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(
        my_carbon.effort,
        ModelEffort {
            status: EffortAuthority::Authoritative,
            levels: ["low", "medium", "high"].map(str::to_owned).to_vec(),
            default: Some("high".to_owned()),
            max_runs_as: Some("high".to_owned()),
            unlisted_levels_pass_through: true,
        }
    );

    // Concrete profile entry vs skipped tier-resolved profile.
    let ds = catalog.entry_for("deepseek-v4.1-flash").unwrap();
    assert_eq!(ds.source, ModelSource::Profile);
    assert_eq!(ds.provider.as_deref(), Some("opencode"));
    assert!(catalog.entry_for("tier-resolved-only").is_none());
}

#[test]
fn fast_support_and_provider_switch_follow_adapter_rules() {
    let (_dir, paths) = temp_paths();
    let mut config = MachineConfig::default();
    for (name, agent, model) in [
        ("amp-p", "amp", "amp-smart"),
        ("pi-p", "pi", "pi-custom"),
        ("oc-p", "opencode", "oc-custom"),
        ("ds-p", "deepseek", "ds-custom"),
        ("hermes-p", "hermes", "hermes-custom"),
    ] {
        config
            .agents
            .profiles
            .0
            .insert(name.to_owned(), concrete_profile(agent, model));
    }
    let catalog = ModelCatalog::build(&config, &paths, no_login);

    for supported in ["opus", "astra", "amp-smart", "pi-custom"] {
        assert!(
            catalog.entry_for(supported).unwrap().fast,
            "{supported} should support fast"
        );
    }
    for unsupported in ["neon", "oc-custom", "ds-custom", "hermes-custom"] {
        assert!(
            !catalog.entry_for(unsupported).unwrap().fast,
            "{unsupported} should not support fast"
        );
    }

    let claude = find_runtime("claude").unwrap();
    let codex = find_runtime("codex").unwrap();
    let grok = find_runtime("grok").unwrap();
    let pi = find_runtime("pi").unwrap();
    let opencode = find_runtime("opencode").unwrap();
    let antigravity = find_runtime("antigravity").unwrap();

    // Claude picking a Codex model switches to codex; picking its own stays on claude.
    assert_eq!(
        ModelCatalog::switches_provider(claude, "astra"),
        Some("codex")
    );
    assert_eq!(ModelCatalog::switches_provider(claude, "opus"), None);

    // Pi and OpenCode keep foreign models.
    assert_eq!(ModelCatalog::switches_provider(pi, "astra"), None);
    assert_eq!(ModelCatalog::switches_provider(opencode, "opus"), None);

    // Antigravity keeps `claude-` ids, but switches on Codex models and bare Claude aliases.
    assert_eq!(
        ModelCatalog::switches_provider(antigravity, "claude-sonnet-4-6"),
        None
    );
    assert_eq!(
        ModelCatalog::switches_provider(antigravity, "astra"),
        Some("codex")
    );
    assert_eq!(
        ModelCatalog::switches_provider(antigravity, "opus"),
        Some("claude")
    );
    assert_eq!(
        ModelCatalog::switches_provider(antigravity, "opus[1m]"),
        Some("claude")
    );
    assert_eq!(ModelCatalog::switches_provider(claude, "opus[1m]"), None);
    assert_eq!(ModelCatalog::switches_provider(pi, "opus[1m]"), None);
    assert_eq!(
        ModelCatalog::switches_provider(antigravity, "claude-sonnet-4-6[1m]"),
        None
    );
    for model in ["grok-4.7", "grok-4.7[fast]"] {
        assert_eq!(
            ModelCatalog::switches_provider(claude, model),
            Some("grok"),
            "{model}"
        );
        assert_eq!(
            ModelCatalog::switches_provider(codex, model),
            Some("grok"),
            "{model}"
        );
        assert_eq!(
            ModelCatalog::switches_provider(antigravity, model),
            Some("grok"),
            "{model}"
        );
        assert_eq!(
            ModelCatalog::switches_provider(grok, model),
            None,
            "{model}"
        );
        assert_eq!(ModelCatalog::switches_provider(pi, model), None, "{model}");
        assert_eq!(
            ModelCatalog::switches_provider(opencode, model),
            None,
            "{model}"
        );
    }
    assert_eq!(
        ModelCatalog::switches_provider(grok, "claude-opus-4-6"),
        Some("claude")
    );
    assert_eq!(
        ModelCatalog::switches_provider(grok, "astra"),
        Some("codex")
    );
}

#[test]
fn describe_covers_unlisted_spellings_and_unlisted_variants() {
    let (_dir, paths) = temp_paths();
    let catalog = ModelCatalog::build(&MachineConfig::default(), &paths, no_login);

    // Listed spelling and alias return the listed entry cloned.
    assert_eq!(
        &catalog.describe("opus"),
        catalog.entry_for("opus").unwrap()
    );
    assert_eq!(
        &catalog.describe("gemini-4-neon"),
        catalog.entry_for("neon").unwrap()
    );

    // Unlisted variant of a listed base inherits base tier, effort, provider, fast.
    assert!(catalog.entry_for("sonnet[1m]").is_none());
    let variant = catalog.describe("sonnet[1m]");
    assert_eq!(variant.name, "sonnet[1m]");
    assert_eq!(variant.id, None);
    assert_eq!(variant.provider.as_deref(), Some("claude"));
    assert_eq!(variant.display_tier, Some(ModelTier::Junior));
    assert_eq!(variant.tier_source, Some(DisplayTierSource::Inherited));
    assert_eq!(variant.routing_tier, None);
    assert!(variant.aliases.is_empty());
    assert_eq!(variant.effort.status, EffortAuthority::Unchecked);
    assert_eq!(variant.effort.default.as_deref(), Some("xhigh"));
    assert!(variant.fast);
    assert_eq!(variant.source, ModelSource::Unlisted);

    // Unlisted provider-prefixed id infers provider and effort facts with no tier.
    let claude_id = catalog.describe("claude-sonnet-4-6");
    assert_eq!(claude_id.id, None);
    assert_eq!(claude_id.provider.as_deref(), Some("claude"));
    assert_eq!(claude_id.display_tier, None);
    assert_eq!(claude_id.tier_source, None);
    assert_eq!(claude_id.routing_tier, None);
    assert!(claude_id.aliases.is_empty());
    assert_eq!(claude_id.effort.status, EffortAuthority::Unchecked);
    assert_eq!(claude_id.effort.levels, usual());
    assert!(claude_id.fast);
    assert_eq!(claude_id.source, ModelSource::Unlisted);

    let claude_id_variant = catalog.describe("claude-sonnet-4-6[1m]");
    assert_eq!(claude_id_variant.provider.as_deref(), Some("claude"));
    assert_eq!(claude_id_variant.source, ModelSource::Unlisted);

    let gemini_id = catalog.describe("gemini-4-future");
    assert_eq!(gemini_id.id, None);
    assert_eq!(gemini_id.provider.as_deref(), Some("antigravity"));
    assert_eq!(gemini_id.display_tier, None);
    assert_eq!(gemini_id.routing_tier, None);
    assert!(gemini_id.aliases.is_empty());
    assert_eq!(gemini_id.effort.status, EffortAuthority::Authoritative);
    assert_eq!(
        gemini_id.effort.levels,
        ["low", "medium", "high", "xhigh"].map(str::to_owned)
    );
    assert_eq!(gemini_id.effort.default, None);
    assert_eq!(gemini_id.effort.max_runs_as.as_deref(), Some("xhigh"));
    assert!(!gemini_id.fast);
    assert_eq!(gemini_id.source, ModelSource::Unlisted);

    let grok_id = catalog.describe("grok-4.7");
    assert_eq!(grok_id.id, None);
    assert_eq!(grok_id.provider.as_deref(), Some("grok"));
    assert_eq!(grok_id.display_tier, None);
    assert_eq!(grok_id.tier_source, None);
    assert_eq!(grok_id.routing_tier, None);
    assert!(grok_id.aliases.is_empty());
    assert_eq!(grok_id.effort.status, EffortAuthority::Unchecked);
    assert_eq!(grok_id.effort.levels, usual());
    assert_eq!(grok_id.effort.default, None);
    assert!(!grok_id.fast);
    assert_eq!(grok_id.source, ModelSource::Unlisted);

    let grok_variant = catalog.describe("grok-4.7[fast]");
    assert_eq!(grok_variant.provider.as_deref(), Some("grok"));
    assert_eq!(grok_variant.source, ModelSource::Unlisted);

    let grok_tier_config = MachineConfig {
        tiers: toml::from_str::<TierConfig>(r#"senior = ["grok-4.7"]"#).unwrap(),
        ..MachineConfig::default()
    };
    let grok_tier_catalog = ModelCatalog::build(&grok_tier_config, &paths, no_login);
    let grok_tier_entry = grok_tier_catalog.entry_for("grok-4.7").unwrap();
    assert_eq!(grok_tier_entry.provider.as_deref(), Some("grok"));
    assert_eq!(grok_tier_entry.id.as_deref(), Some("grok-4.7"));
    assert_eq!(grok_tier_entry.routing_tier, Some(ModelTier::Senior));
    assert_eq!(grok_tier_entry.source, ModelSource::TiersConfig);

    // Completely unknown spelling has no provider, no tier, unchecked usual list, unsupported fast.
    let unknown = catalog.describe("totally-custom-model");
    assert_eq!(unknown.id, None);
    assert_eq!(unknown.provider, None);
    assert_eq!(unknown.display_tier, None);
    assert_eq!(unknown.routing_tier, None);
    assert!(unknown.aliases.is_empty());
    assert_eq!(unknown.effort.status, EffortAuthority::Unchecked);
    assert_eq!(unknown.effort.levels, usual());
    assert_eq!(unknown.effort.default, None);
    assert!(!unknown.fast);
    assert_eq!(unknown.source, ModelSource::Unlisted);

    // Owned, thread-safe value suitable for background worker threads.
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ModelCatalog>();
}

#[test]
fn describe_peels_nested_bracketed_variants() {
    let (_dir, paths) = temp_paths();
    let catalog = ModelCatalog::build(&MachineConfig::default(), &paths, no_login);

    let sonnet = catalog.describe("sonnet[1m][fast]");
    assert_eq!(sonnet.name, "sonnet[1m][fast]");
    assert_eq!(sonnet.provider.as_deref(), Some("claude"));
    assert_eq!(sonnet.display_tier, Some(ModelTier::Junior));
    assert_eq!(sonnet.tier_source, Some(DisplayTierSource::Inherited));
    assert_eq!(sonnet.effort.default.as_deref(), Some("xhigh"));
    assert!(sonnet.fast);
    assert_eq!(sonnet.source, ModelSource::Unlisted);

    let carbon = catalog.describe("carbon[1m][fast]");
    assert_eq!(carbon.provider.as_deref(), Some("antigravity"));
    assert_eq!(carbon.display_tier, Some(ModelTier::Senior));
    assert_eq!(carbon.tier_source, Some(DisplayTierSource::Inherited));
    assert_eq!(carbon.effort.levels, ["low", "medium", "high"]);
    assert_eq!(carbon.effort.default.as_deref(), Some("high"));
    assert_eq!(carbon.effort.max_runs_as.as_deref(), Some("high"));

    let fable = catalog.describe("fable[1m][fast]");
    assert_eq!(fable.provider.as_deref(), Some("claude"));
    assert_eq!(fable.effort.default.as_deref(), Some("high"));

    let orch = catalog.describe("gemini-pro-orchestrator[1m][fast]");
    assert_eq!(orch.provider.as_deref(), Some("antigravity"));
    assert_eq!(orch.effort.status, EffortAuthority::None);
    assert!(orch.effort.levels.is_empty());

    let unlisted_nested = catalog.describe("gemini-4-future[1m][fast]");
    assert_eq!(unlisted_nested.provider.as_deref(), Some("antigravity"));
    assert_eq!(
        unlisted_nested.effort.status,
        EffortAuthority::Authoritative
    );
    assert_eq!(
        unlisted_nested.effort.levels,
        ["low", "medium", "high", "xhigh"]
    );
}

#[test]
fn pass_through_effort_marks_cached_and_capped_models() {
    let (_dir, paths) = temp_paths();
    let mut config = MachineConfig::default();
    config.agents.profiles.0.insert(
        "hermes-p".to_owned(),
        concrete_profile("hermes", "hermes-custom"),
    );
    let codex_login = ProviderLogin::default_for(AgentKind::new_unchecked("codex")).key();
    write_codex_cache(
        &paths,
        &codex_login,
        &[
            ("gpt-6.2-astra", false, &["medium", "high", "xhigh"]),
            ("gpt-6-luna", false, &["low", "medium", "high"]),
        ],
        &[("astra", "gpt-6.2-astra")],
    );

    let catalog = ModelCatalog::build(&config, &paths, |kind| {
        (kind == "codex").then(|| codex_login.clone())
    });

    let neon = catalog.entry_for("neon").unwrap();
    assert!(!neon.effort.unlisted_levels_pass_through);
    assert!(!neon.effort.may_refuse("xhigh"));
    assert!(!neon.effort.may_refuse("max"));

    let carbon = catalog.entry_for("carbon").unwrap();
    assert!(carbon.effort.unlisted_levels_pass_through);
    assert!(!carbon.effort.may_refuse("high"));
    assert!(carbon.effort.may_refuse("xhigh"));

    let hermes = catalog.entry_for("hermes-custom").unwrap();
    assert!(!hermes.effort.unlisted_levels_pass_through);
    assert!(!hermes.effort.may_refuse("ultra"));

    let opus = catalog.entry_for("opus").unwrap();
    assert!(!opus.effort.unlisted_levels_pass_through);
    assert!(!opus.effort.may_refuse("ultra"));

    let orch = catalog.entry_for("gemini-pro-orchestrator").unwrap();
    assert!(!orch.effort.unlisted_levels_pass_through);
    assert!(!orch.effort.may_refuse("high"));

    let luna = catalog.entry_for("luna").unwrap();
    assert!(luna.effort.unlisted_levels_pass_through);
    assert!(!luna.effort.may_refuse("high"));
    assert!(luna.effort.may_refuse("xhigh"));

    let astra = catalog.entry_for("astra").unwrap();
    assert!(astra.effort.unlisted_levels_pass_through);
    assert!(astra.effort.may_refuse("low"));
    assert!(!astra.effort.may_refuse("xhigh"));
    assert!(astra.effort.may_refuse("max"));

    let foreign = ModelCatalog::effort_for(&config, None, None, "antigravity", "claude-sonnet-4-6");
    assert_eq!(foreign.status, EffortAuthority::Authoritative);
    assert_eq!(foreign.levels, ["low", "medium", "high"]);
    assert!(foreign.unlisted_levels_pass_through);
    assert!(!foreign.may_refuse("high"));
    assert!(foreign.may_refuse("xhigh"));

    let variant = ModelCatalog::effort_for(&config, None, None, "antigravity", "carbon[1m]");
    assert_eq!(variant.levels, ["low", "medium", "high"]);
    assert!(variant.unlisted_levels_pass_through);
    assert!(variant.may_refuse("xhigh"));

    let cached_luna =
        ModelCatalog::effort_for(&config, Some(&paths), Some(&codex_login), "codex", "luna");
    assert_eq!(cached_luna.status, EffortAuthority::Authoritative);
    assert_eq!(cached_luna.levels, ["low", "medium", "high"]);
    assert!(cached_luna.unlisted_levels_pass_through);
    assert!(cached_luna.may_refuse("xhigh"));

    let uncached_luna = ModelCatalog::effort_for(&config, None, None, "codex", "luna");
    assert_eq!(uncached_luna.status, EffortAuthority::Unchecked);
    assert!(!uncached_luna.unlisted_levels_pass_through);

    let orch_variant = ModelCatalog::effort_for(
        &config,
        None,
        None,
        "antigravity",
        "gemini-pro-orchestrator[1m]",
    );
    assert_eq!(orch_variant.status, EffortAuthority::None);
    assert!(!orch_variant.unlisted_levels_pass_through);

    let mut pinned_config = MachineConfig::default();
    pinned_config
        .models
        .entry(AgentKind::new_unchecked("antigravity"))
        .or_default()
        .insert("my-carbon".to_owned(), "gemini-4-carbon".to_owned());
    let pinned = ModelCatalog::effort_for(&pinned_config, None, None, "antigravity", "my-carbon");
    assert_eq!(pinned.levels, ["low", "medium", "high"]);
    assert!(pinned.may_refuse("xhigh"));
}

#[test]
fn every_catalog_alias_equals_the_entry_id_and_never_its_name() {
    let (_dir, paths) = temp_paths();
    let login = ProviderLogin::default_for(AgentKind::new_unchecked("codex")).key();
    write_codex_cache(
        &paths,
        &login,
        &[
            ("gpt-6.1-sol", false, &["low", "high"]),
            ("gpt-6.2-astra", false, &["medium", "high"]),
            ("gpt-6-extra", false, &["low", "high"]),
            ("o3-probe", false, &["low", "medium"]),
            ("gpt-hidden-internal", true, &["low"]),
        ],
        &[("astra", "gpt-6.2-astra")],
    );

    let mut config = MachineConfig {
        tiers: toml::from_str::<TierConfig>(
            r#"
principal = ["gpt-6-sol"]
junior = ["o3-probe", "sol", "sonnet"]

[display]
argon = "principal"
"orphan-display-only" = "intern"
astra = "intern"
"#,
        )
        .unwrap(),
        ..MachineConfig::default()
    };
    let codex_pins = config
        .models
        .entry(AgentKind::new_unchecked("codex"))
        .or_default();
    codex_pins.insert("sol".to_owned(), "gpt-6.1-sol".to_owned());
    codex_pins.insert("fast-custom".to_owned(), "gpt-6-custom".to_owned());
    config
        .models
        .entry(AgentKind::new_unchecked("antigravity"))
        .or_default()
        .insert("my-carbon".to_owned(), "gemini-4-carbon".to_owned());
    config.agents.profiles.0.insert(
        "opus-wide".to_owned(),
        concrete_profile("claude", "opus[1m]"),
    );
    config.agents.profiles.0.insert(
        "oc-ds".to_owned(),
        concrete_profile("opencode", "deepseek-v4.1-flash"),
    );

    let catalog = ModelCatalog::build(&config, &paths, |kind| {
        (kind == "codex").then(|| login.clone())
    });

    let mut entries_with_aliases = 0;
    for entry in catalog.entries() {
        if !entry.aliases.is_empty() {
            entries_with_aliases += 1;
        }
        for alias in &entry.aliases {
            assert_eq!(
                entry.id.as_deref(),
                Some(alias.as_str()),
                "entry `{}` alias `{alias}` must equal its id `{:?}`",
                entry.name,
                entry.id
            );
            assert_ne!(
                alias, &entry.name,
                "entry `{}` alias must never equal its name",
                entry.name
            );
        }
    }
    assert!(entries_with_aliases > 0);
}
