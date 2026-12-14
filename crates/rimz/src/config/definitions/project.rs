use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::packs::{ClaimResolution, ItemType};
use crate::trust::{HeldItemRefusal, ItemId, ItemKind, ItemState, RepoItemStatus};

use super::{
    CommandsConfig, DefinitionCause, DefinitionErr, DefinitionOrigin, EmbeddedFolderTarget,
    EmbeddedLoadError, EmbeddedScope, LoadContext, LoadContexts, LoadScope, Namespace,
    OrdinaryOrigin, Profile, ProfilesConfig, RepoDefinitionEntry, TextRead, agent, frontmatter,
    load_embedded_workflow_folder, load_ordinary_definition, repo_definition_files, team, traits,
};

struct TextCache(RefCell<BTreeMap<PathBuf, TextRead>>);

impl TextCache {
    fn with_overrides(overrides: Option<&BTreeMap<PathBuf, TextRead>>) -> Self {
        let initial = overrides.cloned().unwrap_or_default();
        Self(RefCell::new(initial))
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

fn file_stem(path: &Path) -> Option<&str> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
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

#[derive(Default)]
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
                let stem = file_stem(&path);
                if kind == ItemType::Agents
                    && stem.is_some_and(|stem| crate::agents::find_definition(stem).is_some())
                {
                    continue;
                }
                let name =
                    frontmatter::probe_name(&path, read_text, stem.unwrap_or_default().to_owned());
                (kind, repo_claim(kind, stem, &name, commands))
            }
            RepoDefinitionEntry::Refused {
                kind,
                is_file,
                path,
                ..
            }
            | RepoDefinitionEntry::Unreadable {
                kind,
                is_file,
                path,
                ..
            } => {
                if !is_file {
                    continue;
                }
                let Some(stem) = file_stem(&path) else {
                    continue;
                };
                (kind, repo_claim(kind, Some(stem), stem, commands))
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

fn unreadable_claimed_name(
    item_id: Option<&ItemId>,
    stem: &str,
    unreadable_granted_names: &BTreeMap<ItemId, String>,
) -> String {
    item_id
        .and_then(|id| unreadable_granted_names.get(id))
        .cloned()
        .unwrap_or_else(|| stem.to_owned())
}

pub(in crate::config) struct RepoDefinitionsInput<'a> {
    pub project_root: &'a Path,
    pub config_root: &'a Path,
    pub config_path: &'a Path,
    pub contexts: &'a LoadContexts,
    pub machine_subagent_profiles: &'a ProfilesConfig,
    pub commands: &'a CommandsConfig,
    pub old_toml_agents: &'a BTreeSet<String>,
    pub old_toml_subagents: &'a BTreeSet<String>,
    pub old_toml_teams: &'a BTreeSet<String>,
    pub repo_items: &'a BTreeMap<ItemId, RepoItemStatus>,
    pub unreadable_granted_names: &'a BTreeMap<ItemId, String>,
    pub materialized: Option<&'a crate::config::trust_review::MaterializedReview>,
}

pub(in crate::config) struct RepoDefinitionsOutput {
    pub agents: BTreeMap<String, agent::EmbeddedResolved>,
    pub subagents: BTreeMap<String, agent::EmbeddedResolved>,
    pub teams: BTreeMap<String, super::super::Team>,
    pub team_sources: BTreeMap<String, PathBuf>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    pub failed_teams: BTreeMap<String, String>,
    pub held_agents: BTreeMap<String, HeldItemRefusal>,
    pub held_subagents: BTreeMap<String, HeldItemRefusal>,
    pub held_teams: BTreeMap<String, HeldItemRefusal>,
    pub held_traits: BTreeMap<String, HeldItemRefusal>,
    pub held_items: BTreeMap<ItemId, HeldItemRefusal>,
    pub agents_tree: Namespace,
    pub subagents_tree: Namespace,
    pub repo_first_traits: BTreeMap<String, ClaimResolution>,
    pub errors: Vec<DefinitionErr>,
}

fn find_held_root(
    start_name: &str,
    first: &DefinitionErr,
    agent_errors: &BTreeMap<String, DefinitionErr>,
    subagent_errors: &BTreeMap<String, DefinitionErr>,
    team_errors: &BTreeMap<String, DefinitionErr>,
    external_held_agents: &BTreeMap<String, HeldItemRefusal>,
    external_held_subagents: &BTreeMap<String, HeldItemRefusal>,
) -> Option<HeldItemRefusal> {
    let mut seen = BTreeSet::from([start_name]);
    let mut cur = first;
    loop {
        match &cur.cause {
            DefinitionCause::HeldItem(refusal) => return Some(refusal.clone()),
            DefinitionCause::DependsOnFailed {
                name: dep,
                subagent,
            } => {
                if !seen.insert(dep.as_str()) {
                    return None;
                }
                if *subagent {
                    if let Some(refusal) = external_held_subagents.get(dep.as_str()) {
                        return Some(refusal.clone());
                    }
                    if let Some(next_err) = subagent_errors.get(dep.as_str()) {
                        cur = next_err;
                        continue;
                    }
                    return None;
                }
                if let Some(refusal) = external_held_agents
                    .get(dep.as_str())
                    .or_else(|| external_held_subagents.get(dep.as_str()))
                {
                    return Some(refusal.clone());
                }
                let next_err = agent_errors
                    .get(dep.as_str())
                    .or_else(|| team_errors.get(dep.as_str()))
                    .or_else(|| subagent_errors.get(dep.as_str()))?;
                cur = next_err;
            }
            _ => return None,
        }
    }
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

fn overlay_repo_profiles(
    mut base: ProfilesConfig,
    resolved: &BTreeMap<String, agent::EmbeddedResolved>,
    failed: &BTreeMap<String, String>,
) -> ProfilesConfig {
    for (name, entry) in resolved {
        base.0.insert(name.clone(), entry.profile.clone());
    }
    let mut failed_rows: BTreeMap<String, String> = base
        .failed_rows()
        .iter()
        .filter(|(name, _)| super::super::split_embedded_profile(name).is_none())
        .map(|(name, detail)| (name.clone(), detail.clone()))
        .collect();
    failed_rows.extend(failed.clone());
    base.set_failed_rows(failed_rows);
    base
}

pub(in crate::config) fn resolve_repo_definitions(
    input: RepoDefinitionsInput<'_>,
    machine_failure: impl Fn(&str) -> Option<String>,
) -> RepoDefinitionsOutput {
    let contexts = input.contexts;

    let mut agents_ns = (*contexts.agents_ns).clone();
    let mut subagents_ns = (*contexts.subagents_ns).clone();
    let mut repo_first_traits = (*contexts.traits).clone();
    let mut repo_trait_paths: BTreeSet<PathBuf> = BTreeSet::new();

    let mut errors: Vec<DefinitionErr> = Vec::new();
    let mut entries = match repo_definition_files(input.project_root, input.config_root) {
        Ok(entries) => entries,
        Err((path, err)) => {
            errors.push(DefinitionErr::new(&path, err.to_string()));
            Vec::new()
        }
    };
    if let Some(materialized) = input.materialized
        && !materialized.definitions.is_empty()
    {
        entries.retain(|existing| !materialized.definitions.contains_key(existing.path()));
        entries.extend(materialized.definitions.values().cloned());
        super::sort_repo_definition_entries(&mut entries);
    }

    let texts = TextCache::with_overrides(input.materialized.map(|m| &m.texts));
    let read_repo_text = |path: &Path| texts.read(path);

    let mut claimed_agents: BTreeSet<String> = BTreeSet::new();
    let mut claimed_subagents: BTreeSet<String> = BTreeSet::new();
    let mut claimed_teams: BTreeSet<String> = BTreeSet::new();
    let mut repo_names: BTreeMap<String, RepoClaimEntry> = BTreeMap::new();
    let mut team_files: Vec<(Option<String>, String, PathBuf)> = Vec::new();
    let mut agent_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let mut subagent_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let mut team_pre_errors: BTreeMap<String, DefinitionErr> = BTreeMap::new();
    let mut held_traits: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    let mut held_items: BTreeMap<ItemId, HeldItemRefusal> = BTreeMap::new();
    let mut agent_item_ids: BTreeMap<String, ItemId> = BTreeMap::new();
    let mut subagent_item_ids: BTreeMap<String, ItemId> = BTreeMap::new();
    let mut team_item_ids: BTreeMap<String, ItemId> = BTreeMap::new();
    let mut unreadable_paths: BTreeSet<PathBuf> = BTreeSet::new();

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
            RepoDefinitionEntry::Refused {
                kind,
                is_file,
                path,
                reason,
                ..
            } => {
                let err = DefinitionErr::new(&path, &reason);
                if !is_file {
                    errors.push(err);
                    continue;
                }
                let stem = file_stem(&path);
                match kind {
                    ItemType::Agents | ItemType::Subagents | ItemType::Teams => {
                        let claim_kind = match kind {
                            ItemType::Agents => RepoClaimKind::Agent,
                            ItemType::Subagents => RepoClaimKind::Subagent,
                            _ => RepoClaimKind::Team,
                        };
                        let Some(name) = stem
                            .and_then(|stem| repo_claim(kind, Some(stem), stem, input.commands))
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
                                let dup_err = collision_err(&path, &name, &first.path);
                                errors.push(dup_err.clone());
                                fail_repo_claim!(first.kind, &name, dup_err);
                            }
                        } else {
                            repo_names.insert(
                                name,
                                RepoClaimEntry {
                                    kind: claim_kind,
                                    path,
                                    refused: true,
                                },
                            );
                        }
                    }
                    ItemType::Traits => {
                        let message = err.to_string();
                        errors.push(err);
                        if let Some(stem) = stem {
                            repo_first_traits.insert(
                                stem.to_owned(),
                                ClaimResolution::Conflict {
                                    claims: Vec::new(),
                                    message,
                                },
                            );
                        }
                    }
                    ItemType::Skills | ItemType::Workflows => errors.push(err),
                }
            }
            RepoDefinitionEntry::Unreadable {
                kind,
                is_file,
                path,
                relative,
                reason,
            } => {
                let plain_err = DefinitionErr::new(&path, &reason);
                if !is_file {
                    unreadable_paths.insert(path);
                    errors.push(plain_err);
                    continue;
                }
                unreadable_paths.insert(path.clone());
                let stem = file_stem(&path);
                let item_id = crate::trust::definition_item_id(kind, &relative);
                let refusal = item_id.as_ref().map(|id| match input.repo_items.get(id) {
                    Some(RepoItemStatus::Held(refusal)) => refusal.clone(),
                    _ => HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::Unreadable,
                        Some(format!(
                            "{}: {}",
                            crate::packs::one_line(&path.display().to_string()),
                            crate::packs::one_line(&reason),
                        )),
                        Some(input.project_root.to_path_buf()),
                    ),
                });
                let held_err = match &refusal {
                    Some(refusal) => {
                        held_items.insert(refusal.held().clone(), refusal.clone());
                        plain_err
                            .clone()
                            .with_cause(DefinitionCause::HeldItem(refusal.clone()))
                    }
                    None => plain_err.clone(),
                };
                match kind {
                    ItemType::Agents | ItemType::Subagents | ItemType::Teams => {
                        let claim_kind = match kind {
                            ItemType::Agents => RepoClaimKind::Agent,
                            ItemType::Subagents => RepoClaimKind::Subagent,
                            _ => RepoClaimKind::Team,
                        };
                        let claimed_name = unreadable_claimed_name(
                            item_id.as_ref(),
                            stem.unwrap_or_default(),
                            input.unreadable_granted_names,
                        );
                        let Some(name) = repo_claim(kind, stem, &claimed_name, input.commands)
                        else {
                            errors.push(plain_err);
                            continue;
                        };
                        match claim_kind {
                            RepoClaimKind::Agent => {
                                claimed_agents.insert(name.clone());
                                if let Some(id) = item_id {
                                    agent_item_ids
                                        .insert(super::super::repo_profile_key(&name), id);
                                }
                            }
                            RepoClaimKind::Subagent => {
                                claimed_subagents.insert(name.clone());
                                if let Some(id) = item_id {
                                    subagent_item_ids
                                        .insert(super::super::repo_profile_key(&name), id);
                                }
                            }
                            RepoClaimKind::Team => {
                                claimed_teams.insert(name.clone());
                                if let Some(id) = item_id {
                                    team_item_ids.insert(name.clone(), id);
                                }
                            }
                        }
                        errors.push(plain_err);
                        fail_repo_claim!(claim_kind, &name, held_err.clone());
                        if let Some(first) = repo_names.get(&name) {
                            if !first.refused {
                                fail_repo_claim!(first.kind, &name, held_err);
                            }
                        } else {
                            repo_names.insert(
                                name,
                                RepoClaimEntry {
                                    kind: claim_kind,
                                    path,
                                    refused: true,
                                },
                            );
                        }
                    }
                    ItemType::Traits => {
                        errors.push(plain_err);
                        if let Some(stem) = stem
                            && let Some(refusal) = refusal
                        {
                            held_traits.insert(stem.to_owned(), refusal);
                        }
                    }
                    ItemType::Skills | ItemType::Workflows => errors.push(plain_err),
                }
            }
            RepoDefinitionEntry::File {
                kind,
                path,
                relative,
                ..
            } => {
                let stem = file_stem(&path);
                let item_id = crate::trust::definition_item_id(kind, &relative);
                let held_refusal = item_id
                    .as_ref()
                    .and_then(|id| match input.repo_items.get(id) {
                        Some(RepoItemStatus::Granted) => None,
                        Some(RepoItemStatus::Held(refusal)) => Some(refusal.clone()),
                        None => Some(HeldItemRefusal::direct(
                            id.clone(),
                            ItemState::New,
                            None,
                            Some(input.project_root.to_path_buf()),
                        )),
                    });
                if let Some(refusal) = held_refusal {
                    let is_unreadable = refusal.state() == ItemState::Unreadable;
                    if is_unreadable {
                        unreadable_paths.insert(path.clone());
                        errors.push(DefinitionErr::new(
                            &path,
                            refusal.reason().unwrap_or("unreadable"),
                        ));
                    }
                    held_items.insert(refusal.held().clone(), refusal.clone());
                    match kind {
                        ItemType::Traits => {
                            if let Some(stem) = stem {
                                held_traits.insert(stem.to_owned(), refusal);
                            } else if !is_unreadable {
                                errors.push(DefinitionErr::new(
                                    &path,
                                    "has a non-UTF-8 file name; rename it",
                                ));
                            }
                        }
                        ItemType::Teams => {
                            let name = if is_unreadable {
                                unreadable_claimed_name(
                                    item_id.as_ref(),
                                    stem.unwrap_or_default(),
                                    input.unreadable_granted_names,
                                )
                            } else {
                                frontmatter::probe_name(
                                    &path,
                                    read_repo_text,
                                    stem.unwrap_or_default().to_owned(),
                                )
                            };
                            if let Some(claimed_name) =
                                repo_claim(ItemType::Teams, stem, &name, input.commands)
                            {
                                claimed_teams.insert(claimed_name.clone());
                                if let Some(id) = item_id {
                                    team_item_ids.insert(claimed_name.clone(), id);
                                }
                                let err = DefinitionErr::new(&path, refusal.to_string())
                                    .with_cause(DefinitionCause::HeldItem(refusal));
                                if let Some(first) = repo_names.get(&claimed_name) {
                                    if !first.refused {
                                        fail_repo_claim!(first.kind, &claimed_name, err.clone());
                                    }
                                } else {
                                    repo_names.insert(
                                        claimed_name.clone(),
                                        RepoClaimEntry {
                                            kind: RepoClaimKind::Team,
                                            path,
                                            refused: true,
                                        },
                                    );
                                }
                                fail_repo_claim!(RepoClaimKind::Team, &claimed_name, err);
                            }
                        }
                        ItemType::Agents | ItemType::Subagents => {
                            if kind == ItemType::Agents
                                && stem.is_some_and(|stem| {
                                    crate::agents::find_definition(stem).is_some()
                                })
                            {
                                continue;
                            }
                            let claim_kind = if kind == ItemType::Agents {
                                RepoClaimKind::Agent
                            } else {
                                RepoClaimKind::Subagent
                            };
                            let bare_name = if is_unreadable {
                                unreadable_claimed_name(
                                    item_id.as_ref(),
                                    stem.unwrap_or_default(),
                                    input.unreadable_granted_names,
                                )
                            } else {
                                frontmatter::probe_name(
                                    &path,
                                    read_repo_text,
                                    stem.unwrap_or_default().to_owned(),
                                )
                            };
                            if repo_claim(kind, stem, &bare_name, input.commands).is_some() {
                                let stored_key = super::super::repo_profile_key(&bare_name);
                                if kind == ItemType::Agents {
                                    claimed_agents.insert(bare_name.clone());
                                    if let Some(id) = item_id {
                                        agent_item_ids.insert(stored_key, id);
                                    }
                                } else {
                                    claimed_subagents.insert(bare_name.clone());
                                    if let Some(id) = item_id {
                                        subagent_item_ids.insert(stored_key, id);
                                    }
                                }
                                let err = DefinitionErr::new(&path, refusal.to_string())
                                    .with_cause(DefinitionCause::HeldItem(refusal));
                                if let Some(first) = repo_names.get(&bare_name) {
                                    if !first.refused {
                                        fail_repo_claim!(first.kind, &bare_name, err.clone());
                                    }
                                } else {
                                    repo_names.insert(
                                        bare_name.clone(),
                                        RepoClaimEntry {
                                            kind: claim_kind,
                                            path,
                                            refused: true,
                                        },
                                    );
                                }
                                fail_repo_claim!(claim_kind, &bare_name, err);
                            }
                        }
                        ItemType::Skills | ItemType::Workflows => {}
                    }
                    continue;
                }
                match kind {
                    ItemType::Traits => {
                        if let Some(stem) = stem {
                            repo_trait_paths.insert(path.clone());
                            repo_first_traits.insert(stem.to_owned(), ClaimResolution::Home(path));
                        } else {
                            errors.push(DefinitionErr::new(
                                &path,
                                "has a non-UTF-8 file name; rename it",
                            ));
                        }
                    }
                    ItemType::Teams => {
                        let stem_owned = stem.unwrap_or_default().to_owned();
                        let name =
                            frontmatter::probe_name(&path, read_repo_text, stem_owned.clone());
                        let claim = repo_claim(ItemType::Teams, stem, &name, input.commands);
                        if let Some(claimed_name) = claim {
                            claimed_teams.insert(claimed_name.clone());
                            if let Some(id) = item_id {
                                team_item_ids.insert(claimed_name.clone(), id);
                            }
                            if let Some(first) = repo_names.get(&claimed_name) {
                                if first.kind == RepoClaimKind::Team && !first.refused {
                                    team_files.push((Some(claimed_name), stem_owned, path));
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
                                team_files.push((Some(claimed_name), stem_owned, path));
                            }
                        } else {
                            team_files.push((None, stem_owned, path));
                        }
                    }
                    ItemType::Agents | ItemType::Subagents => {
                        if kind == ItemType::Agents
                            && let Some(def) = stem.and_then(crate::agents::find_definition)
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
                        let bare_name = frontmatter::probe_name(
                            &path,
                            read_repo_text,
                            stem.unwrap_or_default().to_owned(),
                        );
                        let stored_key = super::super::repo_profile_key(&bare_name);
                        let can_claim =
                            repo_claim(kind, stem, &bare_name, input.commands).is_some();
                        if can_claim {
                            if is_agent {
                                claimed_agents.insert(bare_name.clone());
                                if let Some(id) = item_id {
                                    agent_item_ids.insert(stored_key.clone(), id);
                                }
                            } else {
                                claimed_subagents.insert(bare_name.clone());
                                if let Some(id) = item_id {
                                    subagent_item_ids.insert(stored_key.clone(), id);
                                }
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
                            OrdinaryOrigin {
                                non_home_env_tier: Some("repo"),
                                pack: None,
                                workflow: None,
                                trait_scope: traits::TraitScope::Repo,
                            },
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

    for (id, status) in input.repo_items {
        let RepoItemStatus::Held(refusal) = status else {
            continue;
        };
        if refusal.state() != ItemState::Unreadable {
            continue;
        }
        match id.kind {
            ItemKind::Trait => {
                held_traits
                    .entry(id.name.clone())
                    .or_insert_with(|| refusal.clone());
                held_items
                    .entry(id.clone())
                    .or_insert_with(|| refusal.clone());
            }
            ItemKind::Team => {
                let path = input
                    .project_root
                    .join(".rimz/teams")
                    .join(format!("{}.md", id.name));
                let claimed_name =
                    unreadable_claimed_name(Some(id), &id.name, input.unreadable_granted_names);
                let Some(name) = repo_claim(
                    ItemType::Teams,
                    Some(&id.name),
                    &claimed_name,
                    input.commands,
                ) else {
                    continue;
                };
                if !claimed_teams.contains(&name) {
                    claimed_teams.insert(name.clone());
                    team_item_ids.insert(name.clone(), id.clone());
                    held_items
                        .entry(id.clone())
                        .or_insert_with(|| refusal.clone());
                    let err = DefinitionErr::new(&path, refusal.to_string())
                        .with_cause(DefinitionCause::HeldItem(refusal.clone()));
                    fail_repo_claim!(RepoClaimKind::Team, &name, err);
                }
            }
            ItemKind::Agent => {
                let path = input
                    .project_root
                    .join(".rimz/agents")
                    .join(format!("{}.md", id.name));
                let claimed_name =
                    unreadable_claimed_name(Some(id), &id.name, input.unreadable_granted_names);
                let Some(name) = repo_claim(
                    ItemType::Agents,
                    Some(&id.name),
                    &claimed_name,
                    input.commands,
                ) else {
                    continue;
                };
                let key = super::super::repo_profile_key(&name);
                if let std::collections::btree_map::Entry::Vacant(entry) = agent_item_ids.entry(key)
                {
                    claimed_agents.insert(name.clone());
                    entry.insert(id.clone());
                    held_items
                        .entry(id.clone())
                        .or_insert_with(|| refusal.clone());
                    let err = DefinitionErr::new(&path, refusal.to_string())
                        .with_cause(DefinitionCause::HeldItem(refusal.clone()));
                    fail_repo_claim!(RepoClaimKind::Agent, &name, err);
                }
            }
            ItemKind::Subagent => {
                let path = input
                    .project_root
                    .join(".rimz/subagents")
                    .join(format!("{}.md", id.name));
                let claimed_name =
                    unreadable_claimed_name(Some(id), &id.name, input.unreadable_granted_names);
                let Some(name) = repo_claim(
                    ItemType::Subagents,
                    Some(&id.name),
                    &claimed_name,
                    input.commands,
                ) else {
                    continue;
                };
                let key = super::super::repo_profile_key(&name);
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    subagent_item_ids.entry(key)
                {
                    claimed_subagents.insert(name.clone());
                    entry.insert(id.clone());
                    held_items
                        .entry(id.clone())
                        .or_insert_with(|| refusal.clone());
                    let err = DefinitionErr::new(&path, refusal.to_string())
                        .with_cause(DefinitionCause::HeldItem(refusal.clone()));
                    fail_repo_claim!(RepoClaimKind::Subagent, &name, err);
                }
            }
            ItemKind::Workflow
            | ItemKind::Task
            | ItemKind::Lsp
            | ItemKind::Env
            | ItemKind::Account => {}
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
        held_traits: &held_traits,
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
        contexts,
        input.project_root,
        resolved_subagents.keys().map(String::as_str),
        subagent_errors.keys().map(String::as_str),
    );
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: &repo_first_traits,
        held_traits: &held_traits,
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
    let mut failed_subagents = format_error_map(
        &subagent_errors,
        &agent_errors,
        &subagent_errors,
        &machine_failure,
    );

    let combined_profiles = overlay_repo_profiles(
        (*contexts.agent_profiles).clone(),
        &resolved_agents,
        &failed_agents,
    );

    let mut combined_subagents = input.machine_subagent_profiles.clone();
    combined_subagents
        .0
        .retain(|name, _| super::super::split_embedded_profile(name).is_none());
    let combined_subagents =
        overlay_repo_profiles(combined_subagents, &resolved_subagents, &failed_subagents);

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
    let mut failed_teams = format_error_map(
        &team_output.failed_teams,
        &all_agent_errors,
        &subagent_errors,
        &machine_failure,
    );

    let empty_held = BTreeMap::new();
    let mut held_agents: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    let mut held_subagents: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    let mut held_teams: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    let mut held_error_paths: BTreeSet<PathBuf> = BTreeSet::new();

    for (name, err) in &subagent_errors {
        if let Some(root) = find_held_root(
            name,
            err,
            &all_agent_errors,
            &subagent_errors,
            &team_output.failed_teams,
            &empty_held,
            &empty_held,
        ) {
            let refusal = match subagent_item_ids.get(name) {
                Some(id) => {
                    let r = root.for_requester(id.clone());
                    held_items.insert(id.clone(), r.clone());
                    r
                }
                None => root,
            };
            held_error_paths.insert(err.path.clone());
            held_subagents.insert(name.clone(), refusal);
            failed_subagents.remove(name);
        }
    }
    for (name, err) in &team_output.failed_teams {
        if let Some(root) = find_held_root(
            name,
            err,
            &all_agent_errors,
            &subagent_errors,
            &team_output.failed_teams,
            &empty_held,
            &empty_held,
        ) {
            let refusal = match team_item_ids.get(name) {
                Some(id) => {
                    let r = root.for_requester(id.clone());
                    held_items.insert(id.clone(), r.clone());
                    r
                }
                None => root,
            };
            held_error_paths.insert(err.path.clone());
            held_teams.insert(name.clone(), refusal);
            failed_teams.remove(name);
        }
    }
    for (name, err) in &all_agent_errors {
        if let Some(root) = find_held_root(
            name,
            err,
            &all_agent_errors,
            &subagent_errors,
            &team_output.failed_teams,
            &empty_held,
            &empty_held,
        ) {
            let own_id = agent_item_ids.get(name).cloned().or_else(|| {
                super::super::split_repo_profile(name)
                    .and_then(|bare| bare.split_once('.'))
                    .and_then(|(team, _)| team_item_ids.get(team).cloned())
            });
            let refusal = match own_id {
                Some(id) => {
                    let r = root.for_requester(id.clone());
                    if agent_item_ids.contains_key(name) {
                        held_items.insert(id, r.clone());
                    }
                    r
                }
                None => root,
            };
            held_error_paths.insert(err.path.clone());
            held_agents.insert(name.clone(), refusal);
            failed_agents.remove(name);
        }
    }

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
    errors.retain(|err| {
        unreadable_paths.contains(&err.path)
            || (!matches!(err.cause, DefinitionCause::HeldItem(_))
                && !held_error_paths.contains(&err.path))
    });

    RepoDefinitionsOutput {
        agents: resolved_agents,
        subagents: resolved_subagents,
        teams: team_output.teams,
        team_sources: team_output.team_sources,
        failed_agents,
        failed_subagents,
        failed_teams,
        held_agents,
        held_subagents,
        held_teams,
        held_traits,
        held_items,
        agents_tree: agents_ns,
        subagents_tree: subagents_ns,
        repo_first_traits,
        errors,
    }
}

pub(in crate::config) struct RepoWorkflowsInput<'a> {
    pub project_root: &'a Path,
    pub contexts: &'a LoadContexts,
    pub project_agents: Namespace,
    pub project_subagents_tree: Namespace,
    pub project_subagents: &'a BTreeSet<String>,
    pub project_failed_subagents: &'a BTreeMap<String, String>,
    pub project_held_agents: &'a BTreeMap<String, HeldItemRefusal>,
    pub project_held_subagents: &'a BTreeMap<String, HeldItemRefusal>,
    pub held_traits: &'a BTreeMap<String, HeldItemRefusal>,
    pub repo_first_traits: &'a BTreeMap<String, ClaimResolution>,
    pub workflows: &'a BTreeMap<String, PathBuf>,
    pub materialized: Option<&'a crate::config::trust_review::MaterializedReview>,
}

pub(in crate::config) struct RepoWorkflowsOutput {
    pub agents: BTreeMap<String, agent::EmbeddedResolved>,
    pub subagents: BTreeMap<String, agent::EmbeddedResolved>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    pub held_agents: BTreeMap<String, HeldItemRefusal>,
    pub held_subagents: BTreeMap<String, HeldItemRefusal>,
    pub workflow_failures: BTreeMap<String, Vec<String>>,
    pub errors: Vec<DefinitionErr>,
}

pub(in crate::config) fn resolve_repo_workflows(
    input: RepoWorkflowsInput<'_>,
    failure_lookup: impl Fn(&str) -> Option<String>,
) -> RepoWorkflowsOutput {
    let contexts = input.contexts;

    let mut agents_ns = input.project_agents;
    let mut subagents_ns = input.project_subagents_tree;
    let mut names = BTreeMap::new();
    let mut errors = Vec::new();
    let mut agent_pre_errors = BTreeMap::new();
    let mut subagent_pre_errors = BTreeMap::new();
    let mut key_workflow: BTreeMap<String, String> = BTreeMap::new();
    let mut extra_workflow_errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let texts = TextCache::with_overrides(input.materialized.map(|m| &m.texts));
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
                input
                    .materialized
                    .and_then(|materialized| materialized.workflows.get(workflow)),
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
    let embedded_subagents: Vec<String> = subagents_ns
        .definitions
        .keys()
        .filter(|name| super::super::split_embedded_profile(name).is_some())
        .cloned()
        .collect();
    for name in embedded_subagents {
        if agents_ns.failed.contains(&name) {
            subagents_ns.failed.insert(name.clone());
            if let Some(error) = agent_pre_errors.get(&name).cloned() {
                subagent_pre_errors.entry(name).or_insert(error);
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
        held_traits: input.held_traits,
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
        contexts,
        input.project_root,
        input
            .project_subagents
            .iter()
            .chain(resolved_subagents.keys())
            .map(String::as_str),
        input
            .project_failed_subagents
            .keys()
            .chain(input.project_held_subagents.keys())
            .chain(subagent_errors.keys())
            .map(String::as_str),
    );
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: input.repo_first_traits,
        held_traits: input.held_traits,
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

    let mut failed_agents = format_error_map(
        &agent_errors,
        &agent_errors,
        &subagent_errors,
        &failure_lookup,
    );
    let mut failed_subagents = format_error_map(
        &subagent_errors,
        &agent_errors,
        &subagent_errors,
        &failure_lookup,
    );

    let empty_teams = BTreeMap::new();
    let mut held_agents: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    let mut held_subagents: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    let mut held_error_paths: BTreeSet<PathBuf> = BTreeSet::new();

    for (key, err) in &subagent_errors {
        if let Some(root) = find_held_root(
            key,
            err,
            &agent_errors,
            &subagent_errors,
            &empty_teams,
            input.project_held_agents,
            input.project_held_subagents,
        ) {
            let refusal = match super::super::split_embedded_profile(key) {
                Some((wf, _)) => root.for_requester(ItemId::new(ItemKind::Workflow, wf)),
                None => root,
            };
            held_error_paths.insert(err.path.clone());
            held_subagents.insert(key.clone(), refusal);
            failed_subagents.remove(key);
        }
    }
    for (key, err) in &agent_errors {
        if let Some(root) = find_held_root(
            key,
            err,
            &agent_errors,
            &subagent_errors,
            &empty_teams,
            input.project_held_agents,
            input.project_held_subagents,
        ) {
            let refusal = match super::super::split_embedded_profile(key) {
                Some((wf, _)) => root.for_requester(ItemId::new(ItemKind::Workflow, wf)),
                None => root,
            };
            held_error_paths.insert(err.path.clone());
            held_agents.insert(key.clone(), refusal);
            failed_agents.remove(key);
        }
    }
    errors.retain(|err| {
        !matches!(err.cause, DefinitionCause::HeldItem(_)) && !held_error_paths.contains(&err.path)
    });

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
        held_agents,
        held_subagents,
        workflow_failures,
        errors,
    }
}
