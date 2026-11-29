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
        .nameable()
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
mod tests;
