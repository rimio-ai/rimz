//! Loads and resolves repository Markdown definitions under
//! `<project_root>/.rimz/{agents,subagents,teams,traits}/` and trusted repository workflow
//! embedded definitions through the shared Markdown definition loader without caching repository
//! files in the machine memo.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::packs::{ClaimResolution, ItemType};

use super::frontmatter::AgentFrontmatter;
use super::{
    BaseLoad, CommandsConfig, Definition, DefinitionCause, DefinitionErr, DefinitionOrigin,
    EmbeddedFolderTarget, EmbeddedLoadError, EmbeddedScope, LoadContext, LoadContexts, LoadScope,
    Namespace, Profile, ProfilesConfig, RepoDefinitionEntry, SharedLoadState, SkillCatalog,
    SkillCheck, SubagentCheck, TeamsConfig, TextRead, agent, check_definition_name, frontmatter,
    load_embedded_workflow_folder, refuse_embedded_frontmatter, refuse_non_home_env,
    repo_definition_files, team,
};

#[derive(serde::Deserialize)]
struct FrontmatterName {
    name: Option<String>,
}

fn probe_frontmatter_name(
    path: &Path,
    read_text: &impl Fn(&Path) -> TextRead,
    stem: String,
) -> String {
    read_text(path)
        .ok()
        .and_then(|text| {
            let (yaml, _) = frontmatter::split(path, &text).ok()?;
            frontmatter::from_yaml::<FrontmatterName>(yaml).ok()?.name
        })
        .unwrap_or(stem)
}

/// Bare definition names claimed by `.rimz/{agents,subagents,teams}/` (regular files and refused
/// file symlinks, skipping repository harness-base stems which claim nothing).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::config) struct RepoClaimedNames {
    pub agents: BTreeSet<String>,
    pub subagents: BTreeSet<String>,
    pub teams: BTreeSet<String>,
}

/// Scan `<project_root>/.rimz/{agents,subagents,teams}/` through the shared enumerator to list the
/// bare names claimed by repository Markdown definitions without building profiles.
pub(in crate::config) fn probe_repo_claimed_names(
    project_root: &Path,
    config_root: &Path,
) -> RepoClaimedNames {
    let Ok(entries) = repo_definition_files(project_root, config_root) else {
        return RepoClaimedNames::default();
    };
    let read_text = |path: &Path| -> TextRead {
        std::fs::read_to_string(path)
            .map(Arc::from)
            .map_err(Arc::new)
    };
    let mut claimed = RepoClaimedNames::default();
    for entry in entries {
        match entry {
            RepoDefinitionEntry::File { kind, path, .. } => {
                let stem = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .to_owned();
                if kind == ItemType::Agents && crate::agents::find_definition(&stem).is_some() {
                    continue;
                }
                match kind {
                    ItemType::Agents => {
                        let name = probe_frontmatter_name(&path, &read_text, stem);
                        if crate::agents::find_runtime(&name).is_none()
                            && super::is_safe_name(&name)
                        {
                            claimed.agents.insert(name);
                        }
                    }
                    ItemType::Subagents => {
                        let name = probe_frontmatter_name(&path, &read_text, stem);
                        if crate::agents::find_runtime(&name).is_none()
                            && super::is_safe_name(&name)
                        {
                            claimed.subagents.insert(name);
                        }
                    }
                    ItemType::Teams => {
                        let name = probe_frontmatter_name(&path, &read_text, stem);
                        if super::is_safe_name(&name) {
                            claimed.teams.insert(name);
                        }
                    }
                    ItemType::Traits | ItemType::Skills | ItemType::Workflows => {}
                }
            }
            RepoDefinitionEntry::Refused(refused) => {
                if !refused.is_file {
                    continue;
                }
                let stem = refused
                    .path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .to_owned();
                match refused.kind {
                    Some(ItemType::Agents)
                        if crate::agents::find_definition(&stem).is_none()
                            && crate::agents::find_runtime(&stem).is_none()
                            && super::is_safe_name(&stem) =>
                    {
                        claimed.agents.insert(stem);
                    }
                    Some(ItemType::Subagents)
                        if crate::agents::find_runtime(&stem).is_none()
                            && super::is_safe_name(&stem) =>
                    {
                        claimed.subagents.insert(stem);
                    }
                    Some(ItemType::Teams) if super::is_safe_name(&stem) => {
                        claimed.teams.insert(stem);
                    }
                    _ => {}
                }
            }
        }
    }
    claimed
}

fn old_toml_row_err(config_path: &Path, section: &str, dir: &str, name: &str) -> DefinitionErr {
    DefinitionErr::new(
        config_path,
        format!(
            "[{section}.{name}] is no longer read from .rimz/config.toml; move this definition to \
             .rimz/{dir}/{name}.md"
        ),
    )
}

/// Formatted D2 refusal line for an old TOML definition row in `.rimz/config.toml`.
pub(in crate::config) fn old_toml_row_detail(
    config_path: &Path,
    section: &str,
    dir: &str,
    name: &str,
) -> String {
    old_toml_row_err(config_path, section, dir, name).to_string()
}

/// Trusted repository roots, machine context, and unclaimed TOML row names handed from
/// `config::effective::load_with_roots`.
pub(in crate::config) struct RepoDefinitionsInput<'a> {
    pub project_root: &'a Path,
    pub config_root: &'a Path,
    pub config_path: &'a Path,
    pub contexts: Option<&'a LoadContexts>,
    pub tiers: &'a super::super::tiers::TierConfig,
    pub auto_compact_default: Option<super::super::AutoCompactDefault>,
    pub machine_agents: &'a ProfilesConfig,
    pub machine_subagent_profiles: &'a ProfilesConfig,
    pub commands: &'a CommandsConfig,
    pub old_toml_agents: &'a BTreeSet<String>,
    pub old_toml_subagents: &'a BTreeSet<String>,
    pub old_toml_teams: &'a BTreeSet<String>,
}

/// Resolved repository definitions (keyed `~<name>` / `~<team>.<role>` for profiles and `<name>`
/// for teams), per-name formatted failure details, combined namespaces for repository workflows,
/// and ordered diagnostics.
pub(in crate::config) struct RepoDefinitionsOutput {
    pub agents: BTreeMap<String, agent::EmbeddedResolved>,
    pub subagents: BTreeMap<String, agent::EmbeddedResolved>,
    pub teams: BTreeMap<String, super::super::Team>,
    pub team_sources: BTreeMap<String, PathBuf>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    pub failed_teams: BTreeMap<String, String>,
    /// Combined machine + repository namespaces (failed repo rows moved to `.failed`) so
    /// repository workflow embedded definitions resolve `W~name -> ~name -> name`.
    pub agents_tree: Namespace,
    pub subagents_tree: Namespace,
    /// Machine trait claims overlaid with repository traits (repo > home > pack).
    pub repo_first_traits: BTreeMap<String, ClaimResolution>,
    pub errors: Vec<DefinitionErr>,
}

fn format_detail(
    start_name: &str,
    first: &DefinitionErr,
    agent_errors: &BTreeMap<String, DefinitionErr>,
    subagent_errors: &BTreeMap<String, DefinitionErr>,
    machine_failure: &impl Fn(&str) -> Option<String>,
) -> String {
    let mut detail = format!("{}: {}", first.path.display(), first.message);
    let mut seen = BTreeSet::from([start_name]);
    let mut cur = first;
    while let DefinitionCause::DependsOnFailed {
        name: dep,
        subagent,
    } = &cur.cause
    {
        let next = if *subagent {
            subagent_errors.get(dep.as_str())
        } else if crate::agents::find_definition(dep).is_none() {
            agent_errors
                .get(dep.as_str())
                .or_else(|| subagent_errors.get(dep.as_str()))
        } else {
            None
        };
        if let Some(next_err) = next {
            if !seen.insert(dep.as_str()) {
                break;
            }
            if !cur.message.contains(&next_err.message) {
                detail.push_str("\ncaused by: ");
                detail.push_str(&format!(
                    "{}: {}",
                    next_err.path.display(),
                    next_err.message
                ));
            }
            cur = next_err;
            continue;
        }
        if let Some(machine_detail) = machine_failure(dep)
            && !detail.contains(&machine_detail)
        {
            detail.push_str("\ncaused by: ");
            detail.push_str(&machine_detail);
        }
        break;
    }
    detail
}

/// A repository or workflow agent row with its on-demand builds checking against `context` and
/// naming the detail in `failed_subagents` of a failed subagent it depends on.
fn in_project(
    row: &Profile,
    context: &Arc<LoadContext>,
    failed_subagents: &Arc<BTreeMap<String, String>>,
) -> Profile {
    let mut row = row.clone();
    row.definition = row
        .definition
        .map(|definition| definition.in_project(context, failed_subagents));
    row
}

fn fallback_contexts(
    agents_home: &Path,
    tiers: &super::super::tiers::TierConfig,
    auto_compact_default: Option<super::super::AutoCompactDefault>,
    machine_agents: &ProfilesConfig,
    machine_subagent_profiles: &ProfilesConfig,
) -> LoadContexts {
    let packs = crate::packs::ResolvedPacks::default();
    let catalog = Arc::new(SkillCatalog::new(SkillCheck::Skip, agents_home, &packs));
    let mut bases = BTreeMap::new();
    let mut failed_bases = BTreeMap::new();
    let built_in = BaseLoad {
        home: agents_home,
        skills: &catalog,
        tiers,
        auto_compact_default,
        traits: &BTreeMap::new(),
    }
    .built_ins(&mut bases, &mut failed_bases, None);
    let shared = Arc::new(SharedLoadState {
        home: agents_home.to_owned(),
        bases,
        base_paths: BTreeMap::new(),
        built_in,
        failed_bases,
        skills: catalog,
        tiers: tiers.clone(),
        auto_compact_default,
    });
    let allowed: BTreeSet<String> = machine_subagent_profiles.0.keys().cloned().collect();
    let subagents = Arc::new(LoadContext {
        shared: Arc::clone(&shared),
        subagents: None,
    });
    let agents = Arc::new(LoadContext {
        shared,
        subagents: Some(Arc::new(SubagentCheck {
            defined: BTreeSet::new(),
            failed: BTreeSet::new(),
            problems: BTreeMap::new(),
            packs: BTreeSet::new(),
            allowed,
            machine_dir: agents_home.join("subagents"),
            project_subagents_dir: None,
        })),
    });
    LoadContexts {
        agents,
        subagents,
        agents_ns: Arc::new(Namespace::default()),
        subagents_ns: Arc::new(Namespace::default()),
        agent_profiles: Arc::new(machine_agents.clone()),
        traits: Arc::new(BTreeMap::new()),
    }
}

/// Load and resolve trusted repository Markdown definitions under
/// `<project_root>/.rimz/{agents,subagents,teams,traits}/` plus per-name refusals for unclaimed
/// legacy TOML rows in `.rimz/config.toml`.
pub(in crate::config) fn resolve_repo_definitions(
    input: RepoDefinitionsInput<'_>,
    machine_failure: impl Fn(&str) -> Option<String>,
) -> RepoDefinitionsOutput {
    let fallback;
    let contexts = match input.contexts {
        Some(contexts) => contexts,
        None => {
            fallback = fallback_contexts(
                input.config_root,
                input.tiers,
                input.auto_compact_default,
                input.machine_agents,
                input.machine_subagent_profiles,
            );
            &fallback
        }
    };

    let mut agents_ns = (*contexts.agents_ns).clone();
    let mut subagents_ns = (*contexts.subagents_ns).clone();
    let mut repo_first_traits = (*contexts.traits).clone();
    let mut repo_trait_paths: BTreeSet<PathBuf> = BTreeSet::new();

    let mut extra_errors: Vec<DefinitionErr> = Vec::new();
    let entries = match repo_definition_files(input.project_root, input.config_root) {
        Ok(entries) => entries,
        Err((path, err)) => {
            extra_errors.push(DefinitionErr::new(&path, err.to_string()));
            Vec::new()
        }
    };

    // Per-call file cache so repository files read fresh on every effective load while each file
    // is still read once per call (name probe + full parse + trait render).
    let texts: RefCell<BTreeMap<PathBuf, TextRead>> = RefCell::new(BTreeMap::new());
    let read_repo_text = |path: &Path| -> TextRead {
        texts
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                std::fs::read_to_string(path)
                    .map(Arc::from)
                    .map_err(Arc::new)
            })
            .clone()
    };

    let mut claimed_agents: BTreeSet<String> = BTreeSet::new();
    let mut claimed_subagents: BTreeSet<String> = BTreeSet::new();
    let mut claimed_teams: BTreeSet<String> = BTreeSet::new();
    // Bare name -> (is_agent_tree, declaring_path) across repo `agents/` and `subagents/`.
    let mut repo_names: BTreeMap<String, (bool, PathBuf)> = BTreeMap::new();
    let mut team_files: Vec<(String, PathBuf)> = Vec::new();
    let mut agent_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let mut subagent_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let mut team_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let validate_teams = TeamsConfig::default();

    fn record_pre(
        map: &mut BTreeMap<String, DefinitionErr>,
        extra_errors: &mut Vec<DefinitionErr>,
        key: String,
        err: DefinitionErr,
    ) {
        match map.entry(key) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(err);
            }
            std::collections::btree_map::Entry::Occupied(_) => {
                extra_errors.push(err);
            }
        }
    }

    for entry in entries {
        match entry {
            RepoDefinitionEntry::Refused(refused) => {
                let err = DefinitionErr::new(&refused.path, &refused.reason);
                if !refused.is_file {
                    extra_errors.push(err);
                    continue;
                }
                let stem = refused
                    .path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .to_owned();
                match refused.kind {
                    Some(ItemType::Agents) => {
                        if crate::agents::find_definition(&stem).is_some()
                            || crate::agents::find_runtime(&stem).is_some()
                            || !super::is_safe_name(&stem)
                        {
                            extra_errors.push(err);
                        } else {
                            claimed_agents.insert(stem.clone());
                            let key = super::super::repo_profile_key(&stem);
                            agents_ns.failed.insert(key.clone());
                            record_pre(&mut agent_pre_errors, &mut extra_errors, key, err);
                        }
                    }
                    Some(ItemType::Subagents) => {
                        if crate::agents::find_runtime(&stem).is_some()
                            || !super::is_safe_name(&stem)
                        {
                            extra_errors.push(err);
                        } else {
                            claimed_subagents.insert(stem.clone());
                            let key = super::super::repo_profile_key(&stem);
                            subagents_ns.failed.insert(key.clone());
                            record_pre(&mut subagent_pre_errors, &mut extra_errors, key, err);
                        }
                    }
                    Some(ItemType::Teams) => {
                        if !super::is_safe_name(&stem) {
                            extra_errors.push(err);
                        } else {
                            claimed_teams.insert(stem.clone());
                            record_pre(&mut team_pre_errors, &mut extra_errors, stem, err);
                        }
                    }
                    Some(ItemType::Traits) => {
                        let message = err.to_string();
                        extra_errors.push(err);
                        repo_first_traits.insert(
                            stem,
                            ClaimResolution::Conflict {
                                claims: Vec::new(),
                                message,
                            },
                        );
                    }
                    None | Some(ItemType::Skills | ItemType::Workflows) => extra_errors.push(err),
                }
            }
            RepoDefinitionEntry::File { kind, path, .. } => {
                let stem = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .to_owned();
                match kind {
                    ItemType::Traits => {
                        repo_trait_paths.insert(path.clone());
                        repo_first_traits.insert(stem, ClaimResolution::Home(path));
                    }
                    ItemType::Teams => {
                        let name = probe_frontmatter_name(&path, &read_repo_text, stem.clone());
                        if super::is_safe_name(&name) {
                            claimed_teams.insert(name);
                        }
                        team_files.push((stem, path));
                    }
                    ItemType::Agents | ItemType::Subagents => {
                        if kind == ItemType::Agents
                            && let Some(def) = crate::agents::find_definition(&stem)
                        {
                            let kind_name = def.spec().kind;
                            extra_errors.push(DefinitionErr::new(
                                &path,
                                format!(
                                    "harness base for {kind_name} cannot be declared in a \
                                     repository; declare it in ~/.rimz/agents/{kind_name}.md or \
                                     remove this file"
                                ),
                            ));
                            continue;
                        }
                        let is_agent = kind == ItemType::Agents;
                        let bare_name = probe_frontmatter_name(&path, &read_repo_text, stem);
                        let stored_key = super::super::repo_profile_key(&bare_name);
                        let can_claim = crate::agents::find_runtime(&bare_name).is_none()
                            && super::is_safe_name(&bare_name);
                        if can_claim {
                            if is_agent {
                                claimed_agents.insert(bare_name.clone());
                            } else {
                                claimed_subagents.insert(bare_name.clone());
                            }
                        }
                        let mut duplicate_other: Option<bool> = None;
                        let result = (|| -> Result<Definition, DefinitionErr> {
                            check_definition_name(&path, &bare_name, &validate_teams)?;
                            if let Some((prev_is_agent, previous)) = repo_names.get(&bare_name) {
                                duplicate_other = Some(*prev_is_agent);
                                return Err(DefinitionErr::new(
                                    &path,
                                    format!(
                                        "definition '{bare_name}' is declared by both {} and {}",
                                        previous.display(),
                                        path.display()
                                    ),
                                ));
                            }
                            repo_names.insert(bare_name.clone(), (is_agent, path.clone()));
                            let text = read_repo_text(&path)
                                .map_err(|error| DefinitionErr::new(&path, error.to_string()))?;
                            let (yaml, body) = frontmatter::split(&path, &text)?;
                            refuse_non_home_env(&path, yaml, "repo")?;
                            let fm: AgentFrontmatter = frontmatter::parse(&path, yaml)?;
                            fm.check_plus()
                                .map_err(|message| DefinitionErr::new(&path, message))?;
                            frontmatter::description(&path, fm.description.as_deref())?;
                            refuse_embedded_frontmatter(&path, &fm)?;
                            Ok(Definition {
                                path: path.clone(),
                                pack: None,
                                workflow: None,
                                body: body.trim().to_owned(),
                                frontmatter: fm,
                            })
                        })();
                        match result {
                            Ok(definition) => {
                                let tree = if is_agent {
                                    &mut agents_ns
                                } else {
                                    &mut subagents_ns
                                };
                                tree.definitions.insert(stored_key, definition);
                            }
                            Err(error) => {
                                if !can_claim {
                                    extra_errors.push(error);
                                    continue;
                                }
                                if let Some(prev_is_agent) = duplicate_other {
                                    agents_ns.definitions.remove(&stored_key);
                                    subagents_ns.definitions.remove(&stored_key);
                                    if is_agent || prev_is_agent {
                                        agents_ns.failed.insert(stored_key.clone());
                                        record_pre(
                                            &mut agent_pre_errors,
                                            &mut extra_errors,
                                            stored_key.clone(),
                                            error.clone(),
                                        );
                                    }
                                    if !is_agent || !prev_is_agent {
                                        subagents_ns.failed.insert(stored_key.clone());
                                        record_pre(
                                            &mut subagent_pre_errors,
                                            &mut extra_errors,
                                            stored_key,
                                            error,
                                        );
                                    }
                                } else if is_agent {
                                    agents_ns.failed.insert(stored_key.clone());
                                    record_pre(
                                        &mut agent_pre_errors,
                                        &mut extra_errors,
                                        stored_key,
                                        error,
                                    );
                                } else {
                                    subagents_ns.failed.insert(stored_key.clone());
                                    record_pre(
                                        &mut subagent_pre_errors,
                                        &mut extra_errors,
                                        stored_key,
                                        error,
                                    );
                                }
                            }
                        }
                    }
                    ItemType::Skills | ItemType::Workflows => {}
                }
            }
        }
    }

    // Two repo files claiming the same bare name across `agents/`/`subagents/` and `teams/` fail
    // each other as within one tier, leaving home or pack namesakes untouched for home referrers.
    team_files.retain(|(stem, team_path)| {
        let team_name = probe_frontmatter_name(team_path, &read_repo_text, stem.clone());
        let Some((prev_is_agent, profile_path)) = repo_names.get(&team_name) else {
            return true;
        };
        let err = DefinitionErr::new(
            team_path,
            format!(
                "definition '{team_name}' is declared by both {} and {}",
                profile_path.display(),
                team_path.display()
            ),
        );
        let stored_key = super::super::repo_profile_key(&team_name);
        agents_ns.definitions.remove(&stored_key);
        subagents_ns.definitions.remove(&stored_key);
        if *prev_is_agent || claimed_agents.contains(&team_name) {
            agents_ns.failed.insert(stored_key.clone());
            record_pre(
                &mut agent_pre_errors,
                &mut extra_errors,
                stored_key.clone(),
                err.clone(),
            );
        }
        if !*prev_is_agent || claimed_subagents.contains(&team_name) {
            subagents_ns.failed.insert(stored_key.clone());
            record_pre(
                &mut subagent_pre_errors,
                &mut extra_errors,
                stored_key,
                err.clone(),
            );
        }
        record_pre(&mut team_pre_errors, &mut extra_errors, team_name, err);
        false
    });

    // D2: every legacy TOML definition row not superseded by a repo Markdown file of the same name
    // in that namespace refuses per name as a failed repository claim.
    for name in input.old_toml_agents {
        if claimed_agents.contains(name) {
            continue;
        }
        let err = old_toml_row_err(input.config_path, "profiles", "agents", name);
        if crate::agents::find_runtime(name).is_none() && super::is_safe_name(name) {
            let key = super::super::repo_profile_key(name);
            agents_ns.failed.insert(key.clone());
            record_pre(&mut agent_pre_errors, &mut extra_errors, key, err);
        } else {
            extra_errors.push(err);
        }
    }
    for name in input.old_toml_subagents {
        if claimed_subagents.contains(name) {
            continue;
        }
        let err = old_toml_row_err(input.config_path, "subagents.profiles", "subagents", name);
        if crate::agents::find_runtime(name).is_none() && super::is_safe_name(name) {
            let key = super::super::repo_profile_key(name);
            subagents_ns.failed.insert(key.clone());
            record_pre(&mut subagent_pre_errors, &mut extra_errors, key, err);
        } else {
            extra_errors.push(err);
        }
    }
    for name in input.old_toml_teams {
        if claimed_teams.contains(name) {
            continue;
        }
        let err = old_toml_row_err(input.config_path, "agents.teams", "teams", name);
        if super::is_safe_name(name) {
            record_pre(&mut team_pre_errors, &mut extra_errors, name.clone(), err);
        } else {
            extra_errors.push(err);
        }
    }

    let read_trait_text = |path: &Path| -> TextRead {
        if repo_trait_paths.contains(path) {
            read_repo_text(path)
        } else {
            contexts.agents.shared.skills.read_text(path)
        }
    };

    // Resolve repository subagents first so repository agents validate `subagents:` against them.
    let subagents_scope = LoadScope {
        context: &contexts.subagents,
        traits: &repo_first_traits,
    };
    let (resolved_subagents, subagent_resolve_errors, foreign_agent_errors) =
        agent::resolve_repo_namespace(
            agent::Resolver::new(subagents_scope, "subagents", [&subagents_ns, &agents_ns])
                .with_machine_traits(&contexts.traits)
                .with_trait_reader(&read_trait_text),
        );

    let subagent_errors: BTreeMap<String, DefinitionErr> = subagent_pre_errors
        .into_iter()
        .chain(subagent_resolve_errors)
        .collect();

    // Start from shared machine subagents only (strip machine workflow embedded rows), then
    // overlay repository `~<name>` subagents.
    let mut subagent_check = contexts
        .agents
        .subagents
        .as_deref()
        .cloned()
        .unwrap_or_default();
    subagent_check.project_subagents_dir = Some(input.project_root.join(".rimz/subagents"));
    subagent_check.defined.retain(|name| !name.contains('~'));
    subagent_check.failed.retain(|name| !name.contains('~'));
    subagent_check
        .problems
        .retain(|name, _| !name.contains('~'));
    subagent_check.allowed.retain(|name| !name.contains('~'));
    for name in resolved_subagents.keys() {
        subagent_check.defined.insert(name.clone());
        subagent_check.allowed.insert(name.clone());
        subagent_check.failed.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in subagent_errors.keys() {
        subagent_check.failed.insert(name.clone());
        subagent_check.allowed.remove(name);
        subagent_check.defined.remove(name);
        subagent_check.problems.remove(name);
    }

    let agents_ctx = Arc::new(LoadContext {
        shared: Arc::clone(&contexts.agents.shared),
        subagents: Some(Arc::new(subagent_check)),
    });
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: &repo_first_traits,
    };
    let (mut resolved_agents, mut agent_resolve_errors, _) = agent::resolve_repo_namespace(
        agent::Resolver::new(agents_scope, "agents", [&agents_ns, &subagents_ns])
            .with_machine_traits(&contexts.traits)
            .with_trait_reader(&read_trait_text),
    );
    // Preserve an agent's own non-subagent error found while resolving a subagent child so mutual
    // `subagents`/`extends` edges end at the line to fix instead of cycling.
    for (name, err) in foreign_agent_errors {
        agent_resolve_errors.insert(name, err);
    }

    let agent_errors: BTreeMap<String, DefinitionErr> = agent_pre_errors
        .into_iter()
        .chain(agent_resolve_errors)
        .collect();

    for name in agent_errors.keys() {
        agents_ns.definitions.remove(name);
        agents_ns.failed.insert(name.clone());
    }
    for name in subagent_errors.keys() {
        subagents_ns.definitions.remove(name);
        subagents_ns.failed.insert(name.clone());
    }

    let mut failed_agents: BTreeMap<String, String> = agent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &machine_failure),
            )
        })
        .collect();
    let failed_subagents: BTreeMap<String, String> = subagent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &machine_failure),
            )
        })
        .collect();

    // Build combined profile tables (`home > pack` + resolved repo `~*`) for repository team load.
    let mut combined_profiles = (*contexts.agent_profiles).clone();
    for (name, entry) in &resolved_agents {
        combined_profiles
            .0
            .insert(name.clone(), entry.profile.clone());
    }
    let mut combined_failed_agents: BTreeMap<String, String> = combined_profiles
        .failed_rows()
        .iter()
        .filter(|(name, _)| super::super::split_embedded_profile(name).is_none())
        .map(|(name, detail)| (name.clone(), detail.clone()))
        .collect();
    combined_failed_agents.extend(failed_agents.clone());
    combined_profiles.set_failed_rows(combined_failed_agents);

    let mut combined_subagents = input.machine_subagent_profiles.clone();
    combined_subagents
        .0
        .retain(|name, _| super::super::split_embedded_profile(name).is_none());
    for (name, entry) in &resolved_subagents {
        combined_subagents
            .0
            .insert(name.clone(), entry.profile.clone());
    }
    let mut combined_failed_subagents: BTreeMap<String, String> = combined_subagents
        .failed_rows()
        .iter()
        .filter(|(name, _)| super::super::split_embedded_profile(name).is_none())
        .map(|(name, detail)| (name.clone(), detail.clone()))
        .collect();
    combined_failed_subagents.extend(failed_subagents.clone());
    combined_subagents.set_failed_rows(combined_failed_subagents);

    let read_team_text = |path: &Path| -> TextRead {
        if path.starts_with(input.project_root) || repo_trait_paths.contains(path) {
            read_repo_text(path)
        } else {
            contexts.agents.shared.skills.read_text(path)
        }
    };

    let team_pre_error_list: Vec<DefinitionErr> = team_pre_errors.values().cloned().collect();
    let team_output = team::load_repo(team::RepoTeamsInput {
        scope: agents_scope,
        machine_traits: &contexts.traits,
        agents: &agents_ns,
        subagents: &subagents_ns,
        resolved_profiles: &combined_profiles,
        resolved_subagents: &combined_subagents,
        commands: input.commands,
        files: &team_files,
        pre_failed: team_pre_errors,
        read_text: &read_team_text,
    });

    let mut all_agent_errors = agent_errors.clone();
    for (seat_key, err) in &team_output.failed_seats {
        all_agent_errors
            .entry(seat_key.clone())
            .or_insert_with(|| err.clone());
    }
    for (seat_key, err) in &team_output.failed_seats {
        failed_agents.insert(
            seat_key.clone(),
            format_detail(
                seat_key,
                err,
                &all_agent_errors,
                &subagent_errors,
                &machine_failure,
            ),
        );
    }
    let failed_teams: BTreeMap<String, String> = team_output
        .failed_teams
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(
                    name,
                    err,
                    &all_agent_errors,
                    &subagent_errors,
                    &machine_failure,
                ),
            )
        })
        .collect();

    for (seat_key, profile) in team_output.seat_profiles {
        let path = team_output
            .seat_sources
            .get(&seat_key)
            .cloned()
            .unwrap_or_default();
        resolved_agents.insert(
            seat_key,
            agent::EmbeddedResolved {
                path,
                origin: DefinitionOrigin::Project,
                profile,
            },
        );
    }

    if !failed_subagents.is_empty() {
        let failed_children = Arc::new(failed_subagents.clone());
        for entry in resolved_agents.values_mut() {
            entry.profile = in_project(&entry.profile, &agents_ctx, &failed_children);
        }
    }

    let mut errors = extra_errors;
    errors.extend(agent_errors.into_values());
    errors.extend(subagent_errors.into_values());
    errors.extend(team_pre_error_list);
    errors.extend(team_output.errors);

    RepoDefinitionsOutput {
        agents: resolved_agents,
        subagents: resolved_subagents,
        teams: team_output.teams,
        team_sources: team_output.team_sources,
        failed_agents,
        failed_subagents,
        failed_teams,
        agents_tree: agents_ns,
        subagents_tree: subagents_ns,
        repo_first_traits,
        errors,
    }
}

/// Trusted repository workflow folders and combined machine/repository context handed from
/// `config::effective::load_with_roots`.
pub(in crate::config) struct RepoWorkflowsInput<'a> {
    pub project_root: &'a Path,
    pub contexts: Option<&'a LoadContexts>,
    pub agents_home: &'a Path,
    pub tiers: &'a super::super::tiers::TierConfig,
    pub auto_compact_default: Option<super::super::AutoCompactDefault>,
    pub machine_agents: &'a ProfilesConfig,
    pub machine_subagent_profiles: &'a ProfilesConfig,
    pub project_agents: Namespace,
    pub project_subagents_tree: Namespace,
    pub project_subagents: &'a BTreeSet<String>,
    pub project_failed_subagents: &'a BTreeMap<String, String>,
    pub repo_first_traits: &'a BTreeMap<String, ClaimResolution>,
    pub workflows: &'a BTreeMap<String, PathBuf>,
}

/// Resolved repository workflow embedded definitions, per-name formatted failure details,
/// per-workflow ordered failure lines, and ordered diagnostics.
pub(in crate::config) struct RepoWorkflowsOutput {
    pub agents: BTreeMap<String, agent::EmbeddedResolved>,
    pub subagents: BTreeMap<String, agent::EmbeddedResolved>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    pub workflow_failures: BTreeMap<String, Vec<String>>,
    pub errors: Vec<DefinitionErr>,
}

/// Load and resolve embedded `agents/` and `subagents/` definitions of trusted repository
/// workflow folders against `own > repo > home > pack` without caching repository files in the
/// machine memo.
pub(in crate::config) fn resolve_repo_workflows(
    input: RepoWorkflowsInput<'_>,
    failure_lookup: impl Fn(&str) -> Option<String>,
) -> RepoWorkflowsOutput {
    let fallback;
    let contexts = match input.contexts {
        Some(contexts) => contexts,
        None => {
            fallback = fallback_contexts(
                input.agents_home,
                input.tiers,
                input.auto_compact_default,
                input.machine_agents,
                input.machine_subagent_profiles,
            );
            &fallback
        }
    };

    let mut agents_ns = input.project_agents;
    let mut subagents_ns = input.project_subagents_tree;
    let mut names = BTreeMap::new();
    let validate_teams = super::super::AgentsConfig::default().teams;
    let mut errors = Vec::new();
    let mut agent_pre_errors = BTreeMap::new();
    let mut subagent_pre_errors = BTreeMap::new();
    let mut key_workflow: BTreeMap<String, String> = BTreeMap::new();
    let mut extra_workflow_errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Per-call file cache so `.rimz/workflows/` reads fresh on every effective load while each
    // file is still read once per call (name probe + full parse + repo trait render).
    let texts: RefCell<BTreeMap<PathBuf, TextRead>> = RefCell::new(BTreeMap::new());
    let read_text = |path: &Path| -> TextRead {
        texts
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                std::fs::read_to_string(path)
                    .map(Arc::from)
                    .map_err(Arc::new)
            })
            .clone()
    };

    {
        let mut target = EmbeddedFolderTarget {
            validate_teams: &validate_teams,
            agents: &mut agents_ns,
            subagents: &mut subagents_ns,
            names: &mut names,
        };
        for (workflow, dir) in input.workflows {
            load_embedded_workflow_folder(
                workflow,
                dir,
                EmbeddedScope::Repo,
                &DefinitionCause::WorkflowProblem,
                &mut target,
                &read_text,
                |err| match err {
                    EmbeddedLoadError::Tree(error) => {
                        extra_workflow_errors
                            .entry(workflow.clone())
                            .or_default()
                            .push(error.to_string());
                        errors.push(error);
                    }
                    EmbeddedLoadError::File {
                        namespace,
                        key,
                        error,
                        ..
                    } => {
                        errors.push(error.clone());
                        let pre = if namespace == "agents" {
                            &mut agent_pre_errors
                        } else {
                            &mut subagent_pre_errors
                        };
                        match pre.entry(key) {
                            std::collections::btree_map::Entry::Vacant(slot) => {
                                key_workflow.insert(slot.key().clone(), workflow.clone());
                                slot.insert(error);
                            }
                            std::collections::btree_map::Entry::Occupied(_) => {
                                extra_workflow_errors
                                    .entry(workflow.clone())
                                    .or_default()
                                    .push(error.to_string());
                            }
                        }
                    }
                },
            );
        }
    }

    // A workflow-embedded name declared in both `agents/` and `subagents/` fails in both trees.
    let embedded_agents: Vec<String> = agents_ns
        .definitions
        .keys()
        .filter(|name| super::super::split_embedded_profile(name).is_some())
        .cloned()
        .collect();
    for name in embedded_agents {
        if subagents_ns.failed.contains(&name) || subagents_ns.definitions.contains_key(&name) {
            agents_ns.failed.insert(name.clone());
            subagents_ns.failed.insert(name.clone());
            if let Some(error) = subagent_pre_errors.get(&name).cloned() {
                agent_pre_errors.entry(name).or_insert(error);
            }
        }
    }

    let read_trait_text = |path: &Path| -> TextRead {
        if path.starts_with(input.project_root) {
            read_text(path)
        } else {
            contexts.agents.shared.skills.read_text(path)
        }
    };

    // Resolve embedded subagents first so embedded agents validate `subagents:` against them.
    let repo_workflow_names: BTreeSet<String> = input.workflows.keys().cloned().collect();
    let subagents_scope = LoadScope {
        context: &contexts.subagents,
        traits: input.repo_first_traits,
    };
    let (resolved_subagents, subagent_resolve_errors, foreign_agent_errors) =
        agent::resolve_embedded_namespace(
            agent::Resolver::new(subagents_scope, "subagents", [&subagents_ns, &agents_ns])
                .with_repo_workflows(repo_workflow_names.clone())
                .with_machine_traits(&contexts.traits)
                .with_trait_reader(&read_trait_text),
        );
    errors.extend(subagent_resolve_errors.values().cloned());
    let subagent_errors: BTreeMap<String, DefinitionErr> = subagent_pre_errors
        .into_iter()
        .chain(subagent_resolve_errors)
        .collect();

    // Start from shared machine subagents only (drop every machine embedded row so an overridden
    // home or pack workflow's subagents never bleed into a repository workflow), then overlay
    // repository `~<name>` subagents and this call's repository workflow subagents.
    let mut subagent_check = contexts
        .agents
        .subagents
        .as_deref()
        .cloned()
        .unwrap_or_default();
    subagent_check.project_subagents_dir = Some(input.project_root.join(".rimz/subagents"));
    subagent_check.defined.retain(|name| !name.contains('~'));
    subagent_check.failed.retain(|name| !name.contains('~'));
    subagent_check
        .problems
        .retain(|name, _| !name.contains('~'));
    subagent_check.allowed.retain(|name| !name.contains('~'));
    for name in input.project_subagents {
        subagent_check.defined.insert(name.clone());
        subagent_check.allowed.insert(name.clone());
        subagent_check.failed.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in input.project_failed_subagents.keys() {
        subagent_check.failed.insert(name.clone());
        subagent_check.allowed.remove(name);
        subagent_check.defined.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in resolved_subagents.keys() {
        subagent_check.defined.insert(name.clone());
        subagent_check.allowed.insert(name.clone());
        subagent_check.failed.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in subagent_errors.keys() {
        subagent_check.failed.insert(name.clone());
        subagent_check.allowed.remove(name);
        subagent_check.defined.remove(name);
        subagent_check.problems.remove(name);
    }

    let agents_ctx = Arc::new(LoadContext {
        shared: Arc::clone(&contexts.agents.shared),
        subagents: Some(Arc::new(subagent_check)),
    });
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: input.repo_first_traits,
    };
    let (mut resolved_agents, mut agent_resolve_errors, _) = agent::resolve_embedded_namespace(
        agent::Resolver::new(agents_scope, "agents", [&agents_ns, &subagents_ns])
            .with_repo_workflows(repo_workflow_names)
            .with_machine_traits(&contexts.traits)
            .with_trait_reader(&read_trait_text),
    );
    // Preserve an agent's own non-subagent error found while resolving a subagent child so mutual
    // `subagents`/`extends` edges end at the line to fix instead of cycling.
    for (name, err) in foreign_agent_errors {
        agent_resolve_errors.insert(name, err);
    }
    errors.extend(agent_resolve_errors.values().cloned());
    let agent_errors: BTreeMap<String, DefinitionErr> = agent_pre_errors
        .into_iter()
        .chain(agent_resolve_errors)
        .collect();

    let failed_agents: BTreeMap<String, String> = agent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &failure_lookup),
            )
        })
        .collect();
    let failed_subagents: BTreeMap<String, String> = subagent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &failure_lookup),
            )
        })
        .collect();

    let mut workflow_failures: BTreeMap<String, Vec<String>> = input
        .workflows
        .keys()
        .map(|workflow| (workflow.clone(), Vec::new()))
        .collect();
    let mut push_failure = |workflow: &str, detail: &str| {
        if let Some(list) = workflow_failures.get_mut(workflow)
            && !list.iter().any(|existing| existing == detail)
        {
            list.push(detail.to_owned());
        }
    };
    for (key, detail) in &failed_agents {
        if let Some(workflow) = agents_ns
            .definitions
            .get(key)
            .and_then(|def| def.workflow.as_deref())
            .or_else(|| key_workflow.get(key).map(String::as_str))
        {
            push_failure(workflow, detail);
        }
    }
    for (key, detail) in &failed_subagents {
        if let Some(workflow) = subagents_ns
            .definitions
            .get(key)
            .and_then(|def| def.workflow.as_deref())
            .or_else(|| key_workflow.get(key).map(String::as_str))
        {
            push_failure(workflow, detail);
        }
    }
    for (workflow, extras) in extra_workflow_errors {
        for detail in extras {
            push_failure(&workflow, &detail);
        }
    }

    if !failed_subagents.is_empty() || !input.project_failed_subagents.is_empty() {
        let mut combined_failed_subagents = input.project_failed_subagents.clone();
        combined_failed_subagents.extend(failed_subagents.clone());
        let failed_children = Arc::new(combined_failed_subagents);
        for entry in resolved_agents.values_mut() {
            entry.profile = in_project(&entry.profile, &agents_ctx, &failed_children);
        }
    }

    RepoWorkflowsOutput {
        agents: resolved_agents,
        subagents: resolved_subagents,
        failed_agents,
        failed_subagents,
        workflow_failures,
        errors,
    }
}
