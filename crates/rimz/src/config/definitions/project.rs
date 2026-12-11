use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(test, feature = "testkit"))]
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::packs::{ClaimResolution, ItemType};

#[cfg(any(test, feature = "testkit"))]
use super::{BaseLoad, SharedLoadState, SkillCatalog, SkillCheck};
use super::{
    CommandsConfig, DefinitionCause, DefinitionErr, DefinitionOrigin, EmbeddedFolderTarget,
    EmbeddedLoadError, EmbeddedScope, LoadContext, LoadContexts, LoadScope, Namespace, Profile,
    ProfilesConfig, RepoDefinitionEntry, SubagentCheck, TextRead, agent, frontmatter,
    load_embedded_workflow_folder, load_ordinary_definition, repo_definition_files, team,
};

struct TextCache(RefCell<BTreeMap<PathBuf, TextRead>>);

impl TextCache {
    fn new() -> Self {
        Self(RefCell::new(BTreeMap::new()))
    }

    fn read(&self, path: &Path) -> TextRead {
        self.0
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                std::fs::read_to_string(path)
                    .map(Arc::from)
                    .map_err(Arc::new)
            })
            .clone()
    }
}

#[cfg(any(test, feature = "testkit"))]
enum ResolvedContexts<'a> {
    Borrowed(&'a LoadContexts),
    Owned(LoadContexts),
}

#[cfg(any(test, feature = "testkit"))]
impl Deref for ResolvedContexts<'_> {
    type Target = LoadContexts;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(contexts) => contexts,
            Self::Owned(contexts) => contexts,
        }
    }
}

#[cfg(any(test, feature = "testkit"))]
fn resolve_contexts<'a>(
    contexts: Option<&'a LoadContexts>,
    agents_home: &Path,
    tiers: &super::super::tiers::TierConfig,
    auto_compact_default: Option<super::super::AutoCompactDefault>,
    machine_agents: &ProfilesConfig,
    machine_subagent_profiles: &ProfilesConfig,
) -> ResolvedContexts<'a> {
    match contexts {
        Some(contexts) => ResolvedContexts::Borrowed(contexts),
        None => ResolvedContexts::Owned(fallback_contexts(
            agents_home,
            tiers,
            auto_compact_default,
            machine_agents,
            machine_subagent_profiles,
        )),
    }
}

#[cfg(not(any(test, feature = "testkit")))]
fn resolve_contexts<'a>(
    contexts: Option<&'a LoadContexts>,
    _agents_home: &Path,
    _tiers: &super::super::tiers::TierConfig,
    _auto_compact_default: Option<super::super::AutoCompactDefault>,
    _machine_agents: &ProfilesConfig,
    _machine_subagent_profiles: &ProfilesConfig,
) -> &'a LoadContexts {
    // Every production MachineConfig reaching effective::load goes through load_definitions.
    contexts.expect("machine config loaded without definition contexts")
}

fn file_stem_string(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_owned()
}

fn repo_claim(
    kind: ItemType,
    stem: Option<&str>,
    name: &str,
    commands: &CommandsConfig,
) -> Option<String> {
    match kind {
        ItemType::Agents => (stem.is_none_or(|s| crate::agents::find_definition(s).is_none())
            && crate::agents::find_runtime(name).is_none()
            && super::is_safe_name(name))
        .then(|| name.to_owned()),
        ItemType::Subagents => (crate::agents::find_runtime(name).is_none()
            && super::is_safe_name(name))
        .then(|| name.to_owned()),
        ItemType::Teams => (super::is_safe_name(name)
            && crate::harness::spec::validate_team_name(
                name,
                &ProfilesConfig::default(),
                commands,
            )
            .is_ok())
        .then(|| name.to_owned()),
        ItemType::Traits | ItemType::Skills | ItemType::Workflows => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::config) struct RepoClaimedNames {
    pub agents: BTreeSet<String>,
    pub subagents: BTreeSet<String>,
    pub teams: BTreeSet<String>,
}

pub(in crate::config) fn probe_repo_claimed_names(
    project_root: &Path,
    config_root: &Path,
    commands: &CommandsConfig,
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
        let (kind, claim) = match entry {
            RepoDefinitionEntry::File { kind, path, .. } => {
                if !matches!(
                    kind,
                    ItemType::Agents | ItemType::Subagents | ItemType::Teams
                ) {
                    continue;
                }
                let stem = file_stem_string(&path);
                if kind == ItemType::Agents && crate::agents::find_definition(&stem).is_some() {
                    continue;
                }
                let name = frontmatter::probe_name(&path, read_text, stem.clone());
                (kind, repo_claim(kind, Some(&stem), &name, commands))
            }
            RepoDefinitionEntry::Refused(refused) => {
                if !refused.is_file {
                    continue;
                }
                let stem = file_stem_string(&refused.path);
                (
                    refused.kind,
                    repo_claim(refused.kind, Some(&stem), &stem, commands),
                )
            }
        };
        if let Some(name) = claim {
            match kind {
                ItemType::Agents => claimed.agents.insert(name),
                ItemType::Subagents => claimed.subagents.insert(name),
                ItemType::Teams => claimed.teams.insert(name),
                ItemType::Traits | ItemType::Skills | ItemType::Workflows => false,
            };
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

pub(in crate::config) fn old_toml_row_detail(
    config_path: &Path,
    section: &str,
    dir: &str,
    name: &str,
) -> String {
    old_toml_row_err(config_path, section, dir, name).to_string()
}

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

pub(in crate::config) struct RepoDefinitionsOutput {
    pub agents: BTreeMap<String, agent::EmbeddedResolved>,
    pub subagents: BTreeMap<String, agent::EmbeddedResolved>,
    pub teams: BTreeMap<String, super::super::Team>,
    pub team_sources: BTreeMap<String, PathBuf>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    pub failed_teams: BTreeMap<String, String>,
    pub agents_tree: Namespace,
    pub subagents_tree: Namespace,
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

fn format_error_map(
    source: &BTreeMap<String, DefinitionErr>,
    agent_errors: &BTreeMap<String, DefinitionErr>,
    subagent_errors: &BTreeMap<String, DefinitionErr>,
    failure_lookup: &impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    source
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, agent_errors, subagent_errors, failure_lookup),
            )
        })
        .collect()
}

fn build_repo_subagent_context<'a>(
    contexts: &LoadContexts,
    project_root: &Path,
    defined: impl IntoIterator<Item = &'a str>,
    failed: impl IntoIterator<Item = &'a str>,
) -> Arc<LoadContext> {
    let mut subagent_check = contexts
        .agents
        .subagents
        .as_deref()
        .cloned()
        .unwrap_or_default();
    subagent_check.project_subagents_dir = Some(project_root.join(".rimz/subagents"));
    subagent_check.defined.retain(|name| !name.contains('~'));
    subagent_check.failed.retain(|name| !name.contains('~'));
    subagent_check
        .problems
        .retain(|name, _| !name.contains('~'));
    subagent_check.allowed.retain(|name| !name.contains('~'));
    for name in defined {
        subagent_check.defined.insert(name.to_owned());
        subagent_check.allowed.insert(name.to_owned());
        subagent_check.failed.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in failed {
        subagent_check.failed.insert(name.to_owned());
        subagent_check.allowed.remove(name);
        subagent_check.defined.remove(name);
        subagent_check.problems.remove(name);
    }
    Arc::new(LoadContext {
        shared: Arc::clone(&contexts.agents.shared),
        subagents: Some(Arc::new(subagent_check)),
    })
}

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

#[cfg(any(test, feature = "testkit"))]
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum RepoClaimKind {
    Agent,
    Subagent,
    Team,
}

struct RepoClaimEntry {
    kind: RepoClaimKind,
    path: PathBuf,
    refused: bool,
}

fn collision_err(path: &Path, name: &str, previous: &Path) -> DefinitionErr {
    DefinitionErr::new(
        path,
        format!(
            "definition '{name}' is declared by both {} and {}",
            previous.display(),
            path.display()
        ),
    )
}

pub(in crate::config) fn resolve_repo_definitions(
    input: RepoDefinitionsInput<'_>,
    machine_failure: impl Fn(&str) -> Option<String>,
) -> RepoDefinitionsOutput {
    let contexts = resolve_contexts(
        input.contexts,
        input.config_root,
        input.tiers,
        input.auto_compact_default,
        input.machine_agents,
        input.machine_subagent_profiles,
    );

    let mut agents_ns = (*contexts.agents_ns).clone();
    let mut subagents_ns = (*contexts.subagents_ns).clone();
    let mut repo_first_traits = (*contexts.traits).clone();
    let mut repo_trait_paths: BTreeSet<PathBuf> = BTreeSet::new();

    let mut errors: Vec<DefinitionErr> = Vec::new();
    let entries = match repo_definition_files(input.project_root, input.config_root) {
        Ok(entries) => entries,
        Err((path, err)) => {
            errors.push(DefinitionErr::new(&path, err.to_string()));
            Vec::new()
        }
    };

    let texts = TextCache::new();
    let read_repo_text = |path: &Path| texts.read(path);

    let mut claimed_agents: BTreeSet<String> = BTreeSet::new();
    let mut claimed_subagents: BTreeSet<String> = BTreeSet::new();
    let mut claimed_teams: BTreeSet<String> = BTreeSet::new();
    let mut repo_names: BTreeMap<String, RepoClaimEntry> = BTreeMap::new();
    let mut team_files: Vec<(Option<String>, String, PathBuf)> = Vec::new();
    let mut agent_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let mut subagent_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let mut team_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();

    macro_rules! fail_repo_claim {
        ($kind:expr, $bare_name:expr, $err:expr) => {{
            let bare_name: &str = $bare_name;
            let err: DefinitionErr = $err;
            match $kind {
                RepoClaimKind::Agent => {
                    let key = super::super::repo_profile_key(bare_name);
                    agents_ns.definitions.remove(&key);
                    agents_ns.failed.insert(key.clone());
                    agent_pre_errors.entry(key).or_insert(err);
                }
                RepoClaimKind::Subagent => {
                    let key = super::super::repo_profile_key(bare_name);
                    subagents_ns.definitions.remove(&key);
                    subagents_ns.failed.insert(key.clone());
                    subagent_pre_errors.entry(key).or_insert(err);
                }
                RepoClaimKind::Team => {
                    team_files.retain(|(claimed, _, _)| claimed.as_deref() != Some(bare_name));
                    team_pre_errors.entry(bare_name.to_owned()).or_insert(err);
                }
            }
        }};
    }

    for entry in entries {
        match entry {
            RepoDefinitionEntry::Refused(refused) => {
                let err = DefinitionErr::new(&refused.path, &refused.reason);
                if !refused.is_file {
                    errors.push(err);
                    continue;
                }
                let stem = file_stem_string(&refused.path);
                match refused.kind {
                    ItemType::Agents | ItemType::Subagents | ItemType::Teams => {
                        let claim_kind = match refused.kind {
                            ItemType::Agents => RepoClaimKind::Agent,
                            ItemType::Subagents => RepoClaimKind::Subagent,
                            _ => RepoClaimKind::Team,
                        };
                        let Some(name) =
                            repo_claim(refused.kind, Some(&stem), &stem, input.commands)
                        else {
                            errors.push(err);
                            continue;
                        };
                        match claim_kind {
                            RepoClaimKind::Agent => claimed_agents.insert(name.clone()),
                            RepoClaimKind::Subagent => claimed_subagents.insert(name.clone()),
                            RepoClaimKind::Team => claimed_teams.insert(name.clone()),
                        };
                        errors.push(err.clone());
                        fail_repo_claim!(claim_kind, &name, err);
                        if let Some(first) = repo_names.get(&name) {
                            if !first.refused {
                                let dup_err = collision_err(&refused.path, &name, &first.path);
                                errors.push(dup_err.clone());
                                fail_repo_claim!(first.kind, &name, dup_err);
                            }
                        } else {
                            repo_names.insert(
                                name,
                                RepoClaimEntry {
                                    kind: claim_kind,
                                    path: refused.path,
                                    refused: true,
                                },
                            );
                        }
                    }
                    ItemType::Traits => {
                        let message = err.to_string();
                        errors.push(err);
                        repo_first_traits.insert(
                            stem,
                            ClaimResolution::Conflict {
                                claims: Vec::new(),
                                message,
                            },
                        );
                    }
                    ItemType::Skills | ItemType::Workflows => errors.push(err),
                }
            }
            RepoDefinitionEntry::File { kind, path, .. } => {
                let stem = file_stem_string(&path);
                match kind {
                    ItemType::Traits => {
                        repo_trait_paths.insert(path.clone());
                        repo_first_traits.insert(stem, ClaimResolution::Home(path));
                    }
                    ItemType::Teams => {
                        let name = frontmatter::probe_name(&path, read_repo_text, stem.clone());
                        let claim = repo_claim(ItemType::Teams, Some(&stem), &name, input.commands);
                        if let Some(claimed_name) = claim {
                            claimed_teams.insert(claimed_name.clone());
                            if let Some(first) = repo_names.get(&claimed_name) {
                                if first.kind == RepoClaimKind::Team && !first.refused {
                                    team_files.push((Some(claimed_name), stem, path));
                                } else {
                                    let dup_err = collision_err(&path, &claimed_name, &first.path);
                                    errors.push(dup_err.clone());
                                    if !first.refused {
                                        fail_repo_claim!(
                                            first.kind,
                                            &claimed_name,
                                            dup_err.clone()
                                        );
                                    }
                                    fail_repo_claim!(RepoClaimKind::Team, &claimed_name, dup_err);
                                }
                            } else {
                                repo_names.insert(
                                    claimed_name.clone(),
                                    RepoClaimEntry {
                                        kind: RepoClaimKind::Team,
                                        path: path.clone(),
                                        refused: false,
                                    },
                                );
                                team_files.push((Some(claimed_name), stem, path));
                            }
                        } else {
                            team_files.push((None, stem, path));
                        }
                    }
                    ItemType::Agents | ItemType::Subagents => {
                        if kind == ItemType::Agents
                            && let Some(def) = crate::agents::find_definition(&stem)
                        {
                            let kind_name = def.spec().kind;
                            errors.push(DefinitionErr::new(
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
                        let claim_kind = if is_agent {
                            RepoClaimKind::Agent
                        } else {
                            RepoClaimKind::Subagent
                        };
                        let bare_name =
                            frontmatter::probe_name(&path, read_repo_text, stem.clone());
                        let stored_key = super::super::repo_profile_key(&bare_name);
                        let can_claim =
                            repo_claim(kind, Some(&stem), &bare_name, input.commands).is_some();
                        if can_claim {
                            if is_agent {
                                claimed_agents.insert(bare_name.clone());
                            } else {
                                claimed_subagents.insert(bare_name.clone());
                            }
                        }
                        let mut duplicate_first: Option<(RepoClaimKind, bool)> = None;
                        let result = load_ordinary_definition(
                            &path,
                            &bare_name,
                            read_repo_text,
                            || {
                                if let Some(first) = repo_names.get(&bare_name) {
                                    duplicate_first = Some((first.kind, first.refused));
                                    return Err(collision_err(&path, &bare_name, &first.path));
                                }
                                repo_names.insert(
                                    bare_name.clone(),
                                    RepoClaimEntry {
                                        kind: claim_kind,
                                        path: path.clone(),
                                        refused: false,
                                    },
                                );
                                Ok(())
                            },
                            Some("repo"),
                            None,
                            None,
                        );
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
                                errors.push(error.clone());
                                if !can_claim {
                                    continue;
                                }
                                if let Some((first_kind, first_refused)) = duplicate_first {
                                    if !first_refused && first_kind != claim_kind {
                                        fail_repo_claim!(first_kind, &bare_name, error.clone());
                                    }
                                    fail_repo_claim!(claim_kind, &bare_name, error);
                                } else {
                                    fail_repo_claim!(claim_kind, &bare_name, error);
                                }
                            }
                        }
                    }
                    ItemType::Skills | ItemType::Workflows => {}
                }
            }
        }
    }

    for (old_names, claimed, kind, section, dir, claim_kind) in [
        (
            input.old_toml_agents,
            &claimed_agents,
            ItemType::Agents,
            "profiles",
            "agents",
            RepoClaimKind::Agent,
        ),
        (
            input.old_toml_subagents,
            &claimed_subagents,
            ItemType::Subagents,
            "subagents.profiles",
            "subagents",
            RepoClaimKind::Subagent,
        ),
        (
            input.old_toml_teams,
            &claimed_teams,
            ItemType::Teams,
            "agents.teams",
            "teams",
            RepoClaimKind::Team,
        ),
    ] {
        for name in old_names {
            if claimed.contains(name) {
                continue;
            }
            let err = old_toml_row_err(input.config_path, section, dir, name);
            errors.push(err.clone());
            if repo_claim(kind, None, name, input.commands).is_some() {
                fail_repo_claim!(claim_kind, name, err);
            }
        }
    }

    let read_trait_text = |path: &Path| -> TextRead {
        if repo_trait_paths.contains(path) {
            read_repo_text(path)
        } else {
            contexts.agents.shared.skills.read_text(path)
        }
    };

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
    errors.extend(subagent_resolve_errors.values().cloned());

    let subagent_errors: BTreeMap<String, DefinitionErr> = subagent_pre_errors
        .into_iter()
        .chain(subagent_resolve_errors)
        .collect();

    let agents_ctx = build_repo_subagent_context(
        &contexts,
        input.project_root,
        resolved_subagents.keys().map(String::as_str),
        subagent_errors.keys().map(String::as_str),
    );
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: &repo_first_traits,
    };
    let (mut resolved_agents, mut agent_resolve_errors, _) = agent::resolve_repo_namespace(
        agent::Resolver::new(agents_scope, "agents", [&agents_ns, &subagents_ns])
            .with_machine_traits(&contexts.traits)
            .with_trait_reader(&read_trait_text),
    );
    for (name, err) in foreign_agent_errors {
        agent_resolve_errors.insert(name, err);
    }
    errors.extend(agent_resolve_errors.values().cloned());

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

    let mut failed_agents = format_error_map(
        &agent_errors,
        &agent_errors,
        &subagent_errors,
        &machine_failure,
    );
    let failed_subagents = format_error_map(
        &subagent_errors,
        &agent_errors,
        &subagent_errors,
        &machine_failure,
    );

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

    let team_paths: Vec<(String, PathBuf)> = team_files
        .into_iter()
        .map(|(_, stem, path)| (stem, path))
        .collect();
    let team_output = team::load_repo(team::RepoTeamsInput {
        scope: agents_scope,
        machine_traits: &contexts.traits,
        agents: &agents_ns,
        subagents: &subagents_ns,
        resolved_profiles: &combined_profiles,
        resolved_subagents: &combined_subagents,
        commands: input.commands,
        files: &team_paths,
        pre_failed: team_pre_errors,
        read_text: &read_team_text,
    });

    let mut all_agent_errors = agent_errors.clone();
    for (seat_key, err) in &team_output.failed_seats {
        all_agent_errors
            .entry(seat_key.clone())
            .or_insert_with(|| err.clone());
    }
    failed_agents.extend(format_error_map(
        &team_output.failed_seats,
        &all_agent_errors,
        &subagent_errors,
        &machine_failure,
    ));
    let failed_teams = format_error_map(
        &team_output.failed_teams,
        &all_agent_errors,
        &subagent_errors,
        &machine_failure,
    );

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

pub(in crate::config) struct RepoWorkflowsOutput {
    pub agents: BTreeMap<String, agent::EmbeddedResolved>,
    pub subagents: BTreeMap<String, agent::EmbeddedResolved>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    pub workflow_failures: BTreeMap<String, Vec<String>>,
    pub errors: Vec<DefinitionErr>,
}

pub(in crate::config) fn resolve_repo_workflows(
    input: RepoWorkflowsInput<'_>,
    failure_lookup: impl Fn(&str) -> Option<String>,
) -> RepoWorkflowsOutput {
    let contexts = resolve_contexts(
        input.contexts,
        input.agents_home,
        input.tiers,
        input.auto_compact_default,
        input.machine_agents,
        input.machine_subagent_profiles,
    );

    let mut agents_ns = input.project_agents;
    let mut subagents_ns = input.project_subagents_tree;
    let mut names = BTreeMap::new();
    let mut errors = Vec::new();
    let mut agent_pre_errors = BTreeMap::new();
    let mut subagent_pre_errors = BTreeMap::new();
    let mut key_workflow: BTreeMap<String, String> = BTreeMap::new();
    let mut extra_workflow_errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let texts = TextCache::new();
    let read_text = |path: &Path| texts.read(path);

    {
        let mut target = EmbeddedFolderTarget {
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

    let agents_ctx = build_repo_subagent_context(
        &contexts,
        input.project_root,
        input
            .project_subagents
            .iter()
            .chain(resolved_subagents.keys())
            .map(String::as_str),
        input
            .project_failed_subagents
            .keys()
            .chain(subagent_errors.keys())
            .map(String::as_str),
    );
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
    for (name, err) in foreign_agent_errors {
        agent_resolve_errors.insert(name, err);
    }
    errors.extend(agent_resolve_errors.values().cloned());
    let agent_errors: BTreeMap<String, DefinitionErr> = agent_pre_errors
        .into_iter()
        .chain(agent_resolve_errors)
        .collect();

    let failed_agents = format_error_map(
        &agent_errors,
        &agent_errors,
        &subagent_errors,
        &failure_lookup,
    );
    let failed_subagents = format_error_map(
        &subagent_errors,
        &agent_errors,
        &subagent_errors,
        &failure_lookup,
    );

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
