use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use serde::Serialize;

use super::render;
use rimz::config::DefinitionOrigin;
use rimz::config::effective::ProfileScope;
use rimz::harness::subagent_policy::{SubagentCatalog, SubagentProfile, SubagentProfileSource};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct AgentProfileReport {
    pub(crate) name: String,
    pub(crate) source: &'static str,
    #[serde(flatten)]
    origin: DefinitionOrigin,
    #[serde(skip)]
    brand_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tier: Option<rimz::config::tiers::ModelTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tier_fallback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) effort: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) fast: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    allowed_tools: Vec<rimz::config::ToolRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<PathBuf>,
}

pub(crate) fn available_profiles(
    profiles: &rimz::config::ProfilesConfig,
    commands: &rimz::config::CommandsConfig,
    sources: &rimz::config::AgentSpecSources,
    scope: ProfileScope,
) -> Vec<AgentProfileReport> {
    let mut reports = profiles
        .0
        .iter()
        .map(|(name, profile)| (name.as_str(), profile))
        .chain(rimz::agents::runtime_names().filter_map(|name| {
            let runtime = rimz::agents::find_runtime(name)?;
            runtime.variant?;
            if profiles.0.contains_key(name) {
                return None;
            }
            profiles
                .0
                .get(runtime.kind())
                .map(|profile| (name, profile))
        }))
        .map(|(name, profile)| {
            let (effort, fast) = rimz::harness::spec::listed_tuning(name, profiles);
            AgentProfileReport {
                name: name.to_owned(),
                source: "profile",
                origin: sources
                    .profile_origin(scope, name)
                    .cloned()
                    .unwrap_or_default(),
                brand_kind: (!profile.agent.is_empty())
                    .then(|| provider_brand_kind(&profile.agent, profiles).to_owned()),
                agent: (!profile.agent.is_empty()).then(|| profile.agent.clone()),
                model: profile.model.clone().or_else(|| {
                    profile
                        .inherit_model
                        .then(|| rimz::config::INHERIT_MODEL.to_owned())
                }),
                tier: profile.model_tier.as_ref().map(|tier| tier.tier),
                tier_fallback: profile.model_tier.as_ref().map(|tier| tier.fell_back),
                effort,
                fast,
                description: profile.description.clone(),
                allowed_tools: profile.allowed_tools.clone().unwrap_or_default(),
                path: sources.profile(scope, name).map(PathBuf::from),
            }
        })
        .collect::<Vec<_>>();
    reports.extend(commands.0.keys().map(|name| AgentProfileReport {
        name: name.clone(),
        source: "command",
        origin: DefinitionOrigin::default(),
        brand_kind: None,
        agent: None,
        model: None,
        allowed_tools: Vec::new(),
        tier: None,
        tier_fallback: None,
        effort: None,
        fast: false,
        description: None,
        path: sources.command(name).map(PathBuf::from),
    }));
    reports
}

/// Splits off the profiles named `<team>.<role>` for a configured team. The
/// launch grammar resolves those names as team roles, so they belong to
/// `rimz teams profiles` rather than the standalone agent catalog.
pub(crate) fn partition_team_profiles(
    reports: Vec<AgentProfileReport>,
    teams: &rimz::config::TeamsConfig,
) -> (Vec<AgentProfileReport>, Vec<AgentProfileReport>) {
    reports
        .into_iter()
        .partition(|report| report.source == "profile" && teams.role_spec(&report.name).is_some())
}

pub(crate) fn subagent_reports(
    catalog: SubagentCatalog,
    profiles: &rimz::config::ProfilesConfig,
    sources: &rimz::config::AgentSpecSources,
) -> Vec<AgentProfileReport> {
    let SubagentCatalog::Available(specs) = catalog else {
        return Vec::new();
    };
    specs
        .into_iter()
        .map(|spec| subagent_report(spec, profiles, sources))
        .collect()
}

fn subagent_report(
    profile: SubagentProfile,
    profiles: &rimz::config::ProfilesConfig,
    sources: &rimz::config::AgentSpecSources,
) -> AgentProfileReport {
    let lookup = profile.key.as_str();
    let (source, path, origin) = match profile.source {
        SubagentProfileSource::Profile => (
            "profile",
            sources
                .profile(ProfileScope::Subagents, lookup)
                .map(PathBuf::from),
            sources
                .profile_origin(ProfileScope::Subagents, lookup)
                .cloned()
                .unwrap_or_default(),
        ),
        SubagentProfileSource::Command => (
            "command",
            sources.command(lookup).map(PathBuf::from),
            DefinitionOrigin::default(),
        ),
    };
    let brand_kind = profile
        .agent
        .as_deref()
        .map(|agent| provider_brand_kind(agent, profiles).to_owned());
    let tier = profiles
        .0
        .get(lookup)
        .and_then(|profile| profile.model_tier.as_ref());
    let (_, fast) = rimz::harness::spec::listed_tuning(lookup, profiles);
    AgentProfileReport {
        allowed_tools: profiles
            .0
            .get(lookup)
            .and_then(|profile| profile.allowed_tools.clone())
            .unwrap_or_default(),
        tier: tier.map(|tier| tier.tier),
        tier_fallback: tier.map(|tier| tier.fell_back),
        name: profile.name,
        source,
        origin,
        brand_kind,
        agent: profile.agent,
        model: profile.model,
        effort: profile.effort,
        fast,
        description: profile.description,
        path,
    }
}

fn provider_brand_kind<'a>(
    raw_agent: &'a str,
    profiles: &'a rimz::config::ProfilesConfig,
) -> &'a str {
    let mut current = raw_agent;
    let mut seen = HashSet::new();
    while seen.insert(current) {
        let Some(profile) = profiles.0.get(current) else {
            return rimz::agents::find_runtime(current).map_or(raw_agent, |runtime| runtime.kind());
        };
        let next = profile.agent.as_str();
        if next == current
            && let Some(runtime) = rimz::agents::find_runtime(next)
        {
            return runtime.kind();
        }
        current = next;
    }
    raw_agent
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ProfileListing {
    Agents { team_profiles_hidden: bool },
    Subagents,
    Teams,
}

pub(crate) fn list_profiles(
    mut reports: Vec<AgentProfileReport>,
    listing: ProfileListing,
    json: bool,
    show_path: bool,
) -> Result<()> {
    apply_path_visibility(&mut reports, show_path);
    if json {
        return render::json_pretty(&reports);
    }
    render::finish(profile_cards(&reports, listing, &mut render::out()))
}

fn apply_path_visibility(reports: &mut [AgentProfileReport], show_path: bool) {
    if !show_path {
        for report in reports {
            report.path = None;
        }
    }
}

pub(super) fn profile_summary(
    agent: &str,
    model: Option<&str>,
    tier: Option<rimz::config::tiers::ModelTier>,
    fallback: Option<bool>,
    effort: Option<&str>,
    fast: bool,
) -> String {
    let model = model.map(|model| model_label(model, tier, fallback));
    let mut segments = Vec::new();
    if !agent.is_empty() {
        segments.push(agent);
    }
    segments.extend(model.as_deref());
    segments.extend(effort);
    if fast {
        segments.push("fast");
    }
    segments.join(" · ")
}

pub(super) fn origin_label(origin: &DefinitionOrigin) -> String {
    let (label, inherits) = match origin {
        DefinitionOrigin::Mine { inherits } => (std::borrow::Cow::Borrowed("mine"), inherits),
        DefinitionOrigin::Pack { pack, inherits } => {
            (std::borrow::Cow::Borrowed(pack.as_str()), inherits)
        }
        DefinitionOrigin::Workflow { workflow, inherits } => (
            std::borrow::Cow::Owned(format!("workflow:{workflow}")),
            inherits,
        ),
        DefinitionOrigin::Project => return "project".to_owned(),
    };
    match inherits.as_deref().and_then(|key| key.split_once(':')) {
        Some((pack, _)) => format!("{label} → {pack}"),
        None => label.into_owned(),
    }
}

fn profile_cards(
    reports: &[AgentProfileReport],
    listing: ProfileListing,
    out: &mut impl Write,
) -> std::io::Result<()> {
    if reports.is_empty() {
        let profile_directory = match listing {
            ProfileListing::Agents { .. } => "agents",
            ProfileListing::Subagents => "subagents",
            ProfileListing::Teams => {
                writeln!(out, "No team profiles configured.")?;
                writeln!(out, "Install teams with `rimz packs install crew`.")?;
                return Ok(());
            }
        };
        writeln!(out, "No profiles or commands configured.")?;
        writeln!(
            out,
            "Add {profile_directory}/<name>.md in your agents home, or [agents.commands] in config.toml."
        )?;
        if let ProfileListing::Agents {
            team_profiles_hidden: true,
        } = listing
        {
            writeln!(
                out,
                "Team role profiles are hidden; list them with `rimz teams profiles`."
            )?;
        }
        return Ok(());
    }

    for (index, report) in reports.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }

        let (name_style, summary) = if report.source == "command" {
            (render::palette::muted(), "command".to_owned())
        } else {
            let style = report
                .brand_kind
                .as_deref()
                .or(report.agent.as_deref())
                .map_or_else(render::palette::muted, render::palette::identity)
                .bold();
            (
                style,
                profile_summary(
                    report.agent.as_deref().unwrap_or(""),
                    report.model.as_deref(),
                    report.tier,
                    report.tier_fallback,
                    report.effort.as_deref(),
                    report.fast,
                ),
            )
        };
        writeln!(
            out,
            "{} — {} {}",
            render::paint(name_style, &report.name),
            summary,
            render::paint(
                render::palette::muted(),
                &format!("[{}]", origin_label(&report.origin))
            )
        )?;
        if let Some(description) = &report.description {
            writeln!(out, "  {description}")?;
        }
        if !report.allowed_tools.is_empty() {
            writeln!(
                out,
                "  allowed-tools: {}",
                report
                    .allowed_tools
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )?;
        }
        if let Some(path) = &report.path {
            writeln!(out, "  {}", render::home_relative(&path.to_string_lossy()))?;
        }
    }
    Ok(())
}

pub(crate) fn tier_note(tier: rimz::config::tiers::ModelTier, fallback: Option<bool>) -> String {
    if fallback == Some(true) {
        format!("{tier}, fallback")
    } else {
        tier.to_string()
    }
}

pub(crate) fn model_label(
    model: &str,
    tier: Option<rimz::config::tiers::ModelTier>,
    fallback: Option<bool>,
) -> String {
    match tier {
        Some(tier) => format!("{model} ({})", tier_note(tier, fallback)),
        None => model.to_owned(),
    }
}

#[cfg(test)]
mod tests {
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
            && report.agent.as_deref() == Some("opencode")
            && report.brand_kind.as_deref() == Some("opencode")));
        assert_eq!(provider_brand_kind("opencode-mini", &profiles), "opencode");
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
                agent: Some("codex".to_owned()),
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
                agent: Some("claude".to_owned()),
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
                agent: Some("codex".to_owned()),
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
                agent: None,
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
            agent: Some("codex".to_owned()),
            model: None,
            effort: None,
            fast: false,
            description: None,
            path: Some(PathBuf::from("/tmp/.agents/agents/planner.md")),
        }];

        let json = serde_json::to_value(&reports).expect("serialize profile reports with paths");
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
            "No profiles or commands configured.\n\
             Add subagents/<name>.md in your agents home, or [agents.commands] in config.toml.\n"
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
            let profiles =
                rimz::config::ProfilesConfig::from(std::collections::BTreeMap::from([(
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
                None,
                ProfileScope::Agents,
                &Default::default(),
                &profiles,
                &commands,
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
                let mut output = Vec::new();
                profile_cards(&reports, listing, &mut output).unwrap();
                let output = String::from_utf8(output).unwrap();
                if shown {
                    assert_eq!(
                        json[0]["allowed_tools"],
                        serde_json::json!(["Bash(git *)", "Read"])
                    );
                    assert!(
                        output.contains(
                            "  Keeps branch current\n  allowed-tools: Bash(git *), Read\n"
                        ),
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
            "---\ndescription: Planner\nagent: claude\n---\n",
        )
        .expect("write planner");
        std::fs::write(
            home.path().join("agents/deep.md"),
            "---\ndescription: Deep\nagent: planner\n---\n",
        )
        .expect("write deep");
        let machine = rimz::config::MachineConfig::parse_text(
            &home.path().join("config.toml"),
            "",
            home.path(),
        )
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
        assert_eq!(deep.agent.as_deref(), Some("claude"));
        assert_eq!(deep.brand_kind.as_deref(), Some("claude"));
        assert!(
            serde_json::to_value(deep)
                .expect("serialize profile")
                .get("brand_kind")
                .is_none()
        );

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
            "---\ndescription: Shared helper\nagent: claude\ntools: [Read]\n---\nShared.",
        );
        write(
            "workflows/land/workflow.js",
            "export const meta = { name: 'land' }\nexport default async function () {}\n",
        );
        write(
            "workflows/land/agents/triager.md",
            "---\ndescription: Triager\nagent: claude\nsubagents: [helper]\n---\nTriager.",
        );
        write(
            "workflows/land/subagents/helper.md",
            "---\ndescription: Land helper\nagent: codex\neffort: high\nfast: true\nallowed-tools: [Read]\n---\nLand helper.",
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
            None,
            Some("claude"),
            ProfileScope::Agents,
            &loaded.agent_profiles,
            &loaded.subagent_profiles,
            &commands,
            |key| loaded.failed.contains_key(key),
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
    }
}
