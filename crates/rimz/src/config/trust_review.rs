use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::agents::{PermissionMode, find_runtime, known_kinds};
use crate::config::agents::qualify_profile_spec_with_tables;
use crate::config::definitions::review::EffectiveGrants;
use crate::config::effective::ProfileScope;
use crate::config::tiers::ModelTier;
use crate::config::{
    AgentSpecSources, DefinitionOrigin, Isolation, LaunchKind, MachineConfig, Profile, ProfileKey,
    ProfileReferrer, ProfilesConfig, Selection, TaskEntry, TeamsConfig, public_profile_name,
    repo_profile_key, split_embedded_profile, split_profile_key, split_repo_profile,
};
use crate::disk::paths;
use crate::harness::schedule::{TaskAction, TaskLaunch, TaskShape};
use crate::harness::spec::{
    Cell, LayoutSpec, fold_env_in_launch_chain, resolve_profile, resolve_profile_on_kind,
    resolve_spec_in_scope,
};
use crate::packs::{ClaimResolution, InstalledWorkflows};
use crate::trust::{
    ItemId, ItemKind, ItemPrivilege, ItemReport, ItemState, MachineProfileOrigin,
    MachineProfileRef, MachineProfileRelation, ProfilePrivilege, RepoItemStatus, TaskPrivilege,
    TaskTailFlags, TeamSeatPrivilege, WorkflowEmbeddedPrivilege,
};

const PROJECT_CONFIG_REL: &str = ".rimz/config.toml";

struct ReviewContext {
    machine: MachineConfig,
    machine_sources: AgentSpecSources,
    profiles: ProfilesConfig,
    subagent_profiles: ProfilesConfig,
    teams: TeamsConfig,
    repo_agent_paths: BTreeMap<PathBuf, String>,
    repo_subagent_paths: BTreeMap<PathBuf, String>,
    repo_team_paths: BTreeMap<PathBuf, String>,
    repo_failed_agents: BTreeMap<String, String>,
    repo_failed_subagents: BTreeMap<String, String>,
    repo_failed_teams: BTreeMap<String, String>,
    repo_error_by_path: BTreeMap<PathBuf, String>,
    workflow_embedded_agents: BTreeMap<String, Vec<String>>,
    workflow_embedded_subagents: BTreeMap<String, Vec<String>>,
    workflow_failed_agents: BTreeMap<String, Vec<(String, String)>>,
    workflow_failed_subagents: BTreeMap<String, Vec<(String, String)>>,
    workflow_folders: BTreeMap<String, PathBuf>,
    installed_workflows: Option<InstalledWorkflows>,
    repo_env_keys: BTreeMap<String, BTreeSet<String>>,
}

pub(crate) fn attach_item_privileges(
    project_root: &Path,
    config_root: &Path,
    config_doc: Option<&toml::Value>,
    workflow_folders: &BTreeMap<String, PathBuf>,
    items: &mut [ItemReport],
) {
    let repo_env_keys = collect_repo_env_keys(config_doc);
    let mut needs_context = false;
    let mut compiled_tasks: BTreeMap<String, Result<(TaskEntry, TaskAction), String>> =
        BTreeMap::new();

    for item in items.iter_mut() {
        match item.state {
            ItemState::Removed => {
                item.privilege = None;
                continue;
            }
            ItemState::Unreadable => {
                item.privilege = Some(ItemPrivilege::Uncomputed {
                    reason: item
                        .reason
                        .clone()
                        .unwrap_or_else(|| "unreadable item".to_owned()),
                });
                continue;
            }
            ItemState::Granted | ItemState::New | ItemState::Changed => {}
        }

        match item.id.kind {
            ItemKind::Trait => {
                item.privilege = Some(ItemPrivilege::Trait {
                    summary: "prompt text applied to referencing definitions".to_owned(),
                });
            }
            ItemKind::Lsp => {
                item.privilege = Some(extract_lsp_privilege(config_doc, &item.id.name));
            }
            ItemKind::Env => {
                item.privilege = Some(extract_env_privilege(&repo_env_keys, &item.id.name));
            }
            ItemKind::Account => {
                item.privilege = Some(extract_account_privilege(config_doc, &item.id.name));
            }
            ItemKind::Task => {
                let compiled = compile_repo_task(config_doc, &item.id.name);
                match &compiled {
                    Ok((_, TaskAction::Shell(command))) => {
                        item.privilege = Some(ItemPrivilege::Task(TaskPrivilege {
                            launch_kind: "shell".to_owned(),
                            target: None,
                            command: command.clone(),
                            commands: Vec::new(),
                            tail_flags: TaskTailFlags::default(),
                            seats: Vec::new(),
                            workflow_origin: None,
                        }));
                    }
                    Ok((_, TaskAction::Deliver(target))) => {
                        item.privilege = Some(ItemPrivilege::Task(TaskPrivilege {
                            launch_kind: "deliver".to_owned(),
                            target: Some(target.handle.clone()),
                            command: Vec::new(),
                            commands: Vec::new(),
                            tail_flags: TaskTailFlags::default(),
                            seats: Vec::new(),
                            workflow_origin: None,
                        }));
                    }
                    Ok((_, TaskAction::Launch(_))) => {
                        needs_context = true;
                        compiled_tasks.insert(item.id.name.clone(), compiled);
                    }
                    Err(reason) => {
                        item.privilege = Some(ItemPrivilege::Uncomputed {
                            reason: reason.clone(),
                        });
                    }
                }
            }
            ItemKind::Agent | ItemKind::Subagent | ItemKind::Team | ItemKind::Workflow => {
                needs_context = true;
            }
        }
    }

    if !needs_context {
        return;
    }

    let ctx = build_review_context(
        project_root,
        config_root,
        config_doc,
        workflow_folders,
        items,
        repo_env_keys,
    );

    for item in items.iter_mut() {
        if item.privilege.is_some() || item.state == ItemState::Removed {
            continue;
        }
        let privilege = match item.id.kind {
            ItemKind::Agent => extract_profile_item(&ctx, item, ProfileScope::Agents),
            ItemKind::Subagent => extract_profile_item(&ctx, item, ProfileScope::Subagents),
            ItemKind::Team => extract_team_item(&ctx, item),
            ItemKind::Workflow => extract_workflow_item(&ctx, item),
            ItemKind::Task => match compiled_tasks.remove(&item.id.name) {
                Some(Ok((entry, TaskAction::Launch(launch)))) => {
                    extract_task_launch(&ctx, &entry, &launch)
                }
                Some(Err(reason)) => ItemPrivilege::Uncomputed { reason },
                _ => ItemPrivilege::Uncomputed {
                    reason: "task row unavailable".to_owned(),
                },
            },
            ItemKind::Trait | ItemKind::Lsp | ItemKind::Env | ItemKind::Account => continue,
        };
        item.privilege = Some(privilege);
    }
}

fn build_review_context(
    project_root: &Path,
    config_root: &Path,
    config_doc: Option<&toml::Value>,
    workflow_folders: &BTreeMap<String, PathBuf>,
    items: &[ItemReport],
    repo_env_keys: BTreeMap<String, BTreeSet<String>>,
) -> ReviewContext {
    let agents_home = if config_root == paths::rimz_home() {
        paths::agents_home()
    } else {
        config_root.to_path_buf()
    };
    let (machine, machine_sources) = MachineConfig::load_lenient_with_sources_from(
        &config_root.join("config.toml"),
        &agents_home,
    );
    let installed_workflows = InstalledWorkflows::load(&agents_home).ok();

    let mut provisional_items: BTreeMap<ItemId, RepoItemStatus> = BTreeMap::new();
    for item in items {
        if !matches!(item.state, ItemState::Removed | ItemState::Unreadable) {
            provisional_items.insert(item.id.clone(), RepoItemStatus::Granted);
        }
    }

    let mut failed_definitions = machine.failed_definition_details();
    let mut profiles = machine.agents.profiles.clone();
    let mut subagent_profiles = machine.subagents.profiles.clone();

    let claimed_repo_workflows: BTreeSet<String> = workflow_folders.keys().cloned().collect();
    if !claimed_repo_workflows.is_empty() {
        profiles
            .0
            .retain(|key, _| !is_overridden_embedded_set(key, &claimed_repo_workflows));
        subagent_profiles
            .0
            .retain(|key, _| !is_overridden_embedded_set(key, &claimed_repo_workflows));
        failed_definitions
            .retain(|key, _| !is_overridden_embedded_set(key, &claimed_repo_workflows));
    }

    let config_path = project_root.join(PROJECT_CONFIG_REL);
    let old_toml_agents = config_doc
        .map(|doc| old_toml_profile_names(doc, ProfileScope::Agents))
        .unwrap_or_default();
    let old_toml_subagents = config_doc
        .map(|doc| old_toml_profile_names(doc, ProfileScope::Subagents))
        .unwrap_or_default();
    let old_toml_teams = config_doc.map(old_toml_team_names).unwrap_or_default();

    let resolved = super::definitions::resolve_repo_definitions(
        super::definitions::RepoDefinitionsInput {
            project_root,
            config_root,
            config_path: &config_path,
            contexts: &machine.definition_contexts,
            machine_subagent_profiles: &machine.subagents.profiles,
            commands: &machine.agents.commands,
            old_toml_agents: &old_toml_agents,
            old_toml_subagents: &old_toml_subagents,
            old_toml_teams: &old_toml_teams,
            repo_items: &provisional_items,
        },
        |name| failed_definitions.get(name).cloned(),
    );

    let mut repo_agent_paths = BTreeMap::new();
    for (name, entry) in resolved.agents {
        if !entry.path.as_os_str().is_empty() && !name.contains('.') {
            repo_agent_paths.insert(entry.path.clone(), name.clone());
        }
        profiles.0.insert(name, entry.profile);
    }

    let mut repo_subagent_paths = BTreeMap::new();
    let mut project_subagents_resolved = BTreeSet::new();
    for (name, entry) in resolved.subagents {
        if !entry.path.as_os_str().is_empty() {
            repo_subagent_paths.insert(entry.path.clone(), name.clone());
        }
        project_subagents_resolved.insert(name.clone());
        subagent_profiles.0.insert(name, entry.profile);
    }

    let mut repo_team_paths = BTreeMap::new();
    for (name, path) in resolved.team_sources {
        repo_team_paths.insert(path, name);
    }

    let mut teams = machine.agents.teams.clone();
    for (name, team) in resolved.teams {
        teams.0.insert(name, team);
    }
    for name in resolved.failed_teams.keys() {
        teams.0.remove(name);
    }

    let mut repo_error_by_path: BTreeMap<PathBuf, String> = BTreeMap::new();
    for err in &resolved.errors {
        repo_error_by_path
            .entry(err.path.clone())
            .or_insert_with(|| err.message.clone());
    }

    let mut failed_agents = resolved.failed_agents;
    let mut failed_subagents = resolved.failed_subagents;
    let repo_failed_teams = resolved.failed_teams;
    let repo_failed_agents = failed_agents.clone();
    let repo_failed_subagents = failed_subagents.clone();

    let mut workflow_embedded_agents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut workflow_embedded_subagents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut workflow_failed_agents: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut workflow_failed_subagents: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    if !workflow_folders.is_empty() {
        let embedded = super::definitions::resolve_repo_workflows(
            super::definitions::RepoWorkflowsInput {
                project_root,
                contexts: &machine.definition_contexts,
                project_agents: resolved.agents_tree,
                project_subagents_tree: resolved.subagents_tree,
                project_subagents: &project_subagents_resolved,
                project_failed_subagents: &failed_subagents,
                project_held_agents: &resolved.held_agents,
                project_held_subagents: &resolved.held_subagents,
                held_traits: &resolved.held_traits,
                repo_first_traits: &resolved.repo_first_traits,
                workflows: workflow_folders,
            },
            |name| {
                failed_agents
                    .get(name)
                    .or_else(|| failed_subagents.get(name))
                    .or_else(|| failed_definitions.get(name))
                    .cloned()
            },
        );
        for (name, entry) in embedded.agents {
            if let Some((wf, bare)) = split_embedded_profile(&name) {
                workflow_embedded_agents
                    .entry(wf.to_owned())
                    .or_default()
                    .push(bare.to_owned());
            }
            profiles.0.insert(name, entry.profile);
        }
        for (name, entry) in embedded.subagents {
            if let Some((wf, bare)) = split_embedded_profile(&name) {
                workflow_embedded_subagents
                    .entry(wf.to_owned())
                    .or_default()
                    .push(bare.to_owned());
            }
            subagent_profiles.0.insert(name, entry.profile);
        }
        for (name, detail) in &embedded.failed_agents {
            if let Some((wf, bare)) = split_embedded_profile(name) {
                workflow_failed_agents
                    .entry(wf.to_owned())
                    .or_default()
                    .push((bare.to_owned(), detail.clone()));
            }
        }
        for (name, detail) in &embedded.failed_subagents {
            if let Some((wf, bare)) = split_embedded_profile(name) {
                workflow_failed_subagents
                    .entry(wf.to_owned())
                    .or_default()
                    .push((bare.to_owned(), detail.clone()));
            }
        }
        failed_agents.extend(embedded.failed_agents);
        failed_subagents.extend(embedded.failed_subagents);
    }

    profiles.set_failed_rows(failed_agents);
    subagent_profiles.set_failed_rows(failed_subagents);

    ReviewContext {
        machine,
        machine_sources,
        profiles,
        subagent_profiles,
        teams,
        repo_agent_paths,
        repo_subagent_paths,
        repo_team_paths,
        repo_failed_agents,
        repo_failed_subagents,
        repo_failed_teams,
        repo_error_by_path,
        workflow_embedded_agents,
        workflow_embedded_subagents,
        workflow_failed_agents,
        workflow_failed_subagents,
        workflow_folders: workflow_folders.clone(),
        installed_workflows,
        repo_env_keys,
    }
}

fn is_overridden_embedded_set(key: &str, claimed: &BTreeSet<String>) -> bool {
    split_embedded_profile(key).is_some_and(|(workflow, _)| claimed.contains(workflow))
}

fn old_toml_profile_names(doc: &toml::Value, scope: ProfileScope) -> BTreeSet<String> {
    let table = match scope {
        ProfileScope::Agents => doc.get("profiles").and_then(toml::Value::as_table),
        ProfileScope::Subagents => doc
            .get("subagents")
            .and_then(|sub| sub.get("profiles"))
            .and_then(toml::Value::as_table),
    };
    table
        .map(|entries| entries.keys().cloned().collect())
        .unwrap_or_default()
}

fn old_toml_team_names(doc: &toml::Value) -> BTreeSet<String> {
    doc.get("agents")
        .and_then(|agents| agents.get("teams"))
        .and_then(toml::Value::as_table)
        .map(|entries| entries.keys().cloned().collect())
        .unwrap_or_default()
}

fn collect_repo_env_keys(config_doc: Option<&toml::Value>) -> BTreeMap<String, BTreeSet<String>> {
    let mut keys: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Some(entries) = config_doc
        .and_then(|doc| doc.get("agents"))
        .and_then(toml::Value::as_array)
    else {
        return keys;
    };
    for entry in entries {
        let Some(table) = entry.as_table() else {
            continue;
        };
        let Some(name) = table.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let Some(env_table) = table.get("env").and_then(toml::Value::as_table) else {
            continue;
        };
        if env_table.is_empty() {
            continue;
        }
        keys.entry(name.to_owned())
            .or_default()
            .extend(env_table.keys().cloned());
    }
    keys
}

fn extract_lsp_privilege(config_doc: Option<&toml::Value>, name: &str) -> ItemPrivilege {
    let Some(row) = config_doc
        .and_then(|doc| doc.get("lsp"))
        .and_then(|lsp| lsp.get("servers"))
        .and_then(|servers| servers.get(name))
        .and_then(toml::Value::as_table)
    else {
        return ItemPrivilege::Uncomputed {
            reason: format!("missing [lsp.servers.{name}] table"),
        };
    };
    let Some(values) = row.get("command").and_then(toml::Value::as_array) else {
        return ItemPrivilege::Uncomputed {
            reason: format!("[lsp.servers.{name}] has no string-array `command`"),
        };
    };
    let mut command = Vec::with_capacity(values.len());
    for value in values {
        let Some(word) = value.as_str() else {
            return ItemPrivilege::Uncomputed {
                reason: format!("[lsp.servers.{name}].command contains a non-string entry"),
            };
        };
        command.push(word.to_owned());
    }
    if command.is_empty() {
        return ItemPrivilege::Uncomputed {
            reason: format!("[lsp.servers.{name}].command is empty"),
        };
    }
    ItemPrivilege::Lsp { command }
}

fn extract_env_privilege(
    repo_env_keys: &BTreeMap<String, BTreeSet<String>>,
    agent_kind: &str,
) -> ItemPrivilege {
    match repo_env_keys.get(agent_kind) {
        Some(keys) if !keys.is_empty() => ItemPrivilege::Env {
            agent_kind: agent_kind.to_owned(),
            env_keys: keys.iter().cloned().collect(),
        },
        _ => ItemPrivilege::Uncomputed {
            reason: format!("no [[agents]] env keys found for `{agent_kind}`"),
        },
    }
}

fn extract_account_privilege(config_doc: Option<&toml::Value>, provider: &str) -> ItemPrivilege {
    match config_doc
        .and_then(|doc| doc.get("accounts"))
        .and_then(|accounts| accounts.get(provider))
        .and_then(toml::Value::as_str)
    {
        Some(account) if !account.trim().is_empty() => ItemPrivilege::Account {
            provider: provider.to_owned(),
            account: account.to_owned(),
        },
        _ => ItemPrivilege::Uncomputed {
            reason: format!("[accounts].{provider} must be a non-empty string"),
        },
    }
}

fn compile_repo_task(
    config_doc: Option<&toml::Value>,
    name: &str,
) -> Result<(TaskEntry, TaskAction), String> {
    let Some(row) = config_doc
        .and_then(|doc| doc.get("tasks"))
        .and_then(|tasks| tasks.get(name))
    else {
        return Err(format!("missing [tasks.{name}] row"));
    };
    let entry: TaskEntry = row
        .clone()
        .try_into()
        .map_err(|err: toml::de::Error| err.message().to_owned())?;
    let shape = TaskShape::compile(name, &entry);
    let action = shape.action().cloned().map_err(|err| err.to_string())?;
    Ok((entry, action))
}

fn extract_profile_item(
    ctx: &ReviewContext,
    item: &ItemReport,
    scope: ProfileScope,
) -> ItemPrivilege {
    let (table, path_map, failed_map) = match scope {
        ProfileScope::Agents => (
            &ctx.profiles,
            &ctx.repo_agent_paths,
            &ctx.repo_failed_agents,
        ),
        ProfileScope::Subagents => (
            &ctx.subagent_profiles,
            &ctx.repo_subagent_paths,
            &ctx.repo_failed_subagents,
        ),
    };
    let key = item
        .source_path
        .as_ref()
        .and_then(|path| path_map.get(path))
        .cloned()
        .unwrap_or_else(|| repo_profile_key(&item.id.name));

    if let Some(profile) = table.0.get(&key) {
        return match compute_profile_privilege(ctx, &key, scope, profile, None, None) {
            Ok(priv_) => ItemPrivilege::Profile(priv_),
            Err(reason) => ItemPrivilege::Uncomputed { reason },
        };
    }

    let reason = failed_map
        .get(&key)
        .or_else(|| {
            item.source_path
                .as_ref()
                .and_then(|path| ctx.repo_error_by_path.get(path))
        })
        .cloned()
        .unwrap_or_else(|| format!("definition `{}` failed to resolve", item.id.name));
    ItemPrivilege::Uncomputed { reason }
}

fn compute_profile_privilege(
    ctx: &ReviewContext,
    key: &str,
    scope: ProfileScope,
    profile: &Profile,
    direct_relation: Option<MachineProfileRelation>,
    seat_target_relation: Option<MachineProfileRelation>,
) -> Result<ProfilePrivilege, String> {
    let (own, fallback) = match scope {
        ProfileScope::Agents => (&ctx.profiles, None),
        ProfileScope::Subagents => (&ctx.subagent_profiles, Some(&ctx.profiles)),
    };
    let (grants, resolved_kinds) = if profile.inherit_model && profile.agent.is_empty() {
        let mut by_kind = BTreeMap::new();
        for kind in known_kinds() {
            if let Ok(resolved) = resolve_profile_on_kind(key, kind, own) {
                by_kind.insert(kind.to_owned(), resolved);
            }
        }
        if by_kind.is_empty() {
            return Err(format!(
                "profile `{}` did not resolve for any provider",
                public_profile_name(key)
            ));
        }
        let kinds: Vec<String> = by_kind.keys().cloned().collect();
        (
            EffectiveGrants::summary(&by_kind, ctx.machine.agents.isolation),
            kinds,
        )
    } else {
        let resolved = resolve_profile(key, own).map_err(|err| err.to_string())?;
        let kind = resolved.kind.as_str().to_owned();
        (
            EffectiveGrants::of(&resolved, ctx.machine.agents.isolation),
            vec![kind],
        )
    };

    let mut env_keys = BTreeSet::new();
    for kind in &resolved_kinds {
        let folded = fold_env_in_launch_chain(Some(key), own, fallback, kind);
        env_keys.extend(folded.into_keys());
        if let Some(repo_keys) = ctx.repo_env_keys.get(kind) {
            env_keys.extend(repo_keys.iter().cloned());
        }
    }

    let machine_profiles = machine_profiles_for_profile(
        key,
        scope,
        profile,
        direct_relation,
        seat_target_relation,
        &ctx.machine_sources,
    );

    Ok(profile_privilege_from_grants(
        grants,
        env_keys.into_iter().collect(),
        machine_profiles,
    ))
}

fn profile_privilege_from_grants(
    grants: EffectiveGrants,
    env_keys: Vec<String>,
    machine_profiles: Vec<MachineProfileRef>,
) -> ProfilePrivilege {
    let recorded_mode =
        (grants.recorded_mode != grants.mode).then(|| grants.recorded_mode.to_string());
    ProfilePrivilege {
        agent_kind: grants.kind.as_str().to_owned(),
        mode: grants.mode.to_string(),
        recorded_mode,
        isolation: grants.isolation.to_string(),
        allowed_tools: grants.allowed_tools.into_iter().collect(),
        env_keys,
        machine_profiles,
    }
}

fn machine_profiles_for_profile(
    key: &str,
    scope: ProfileScope,
    profile: &Profile,
    direct_relation: Option<MachineProfileRelation>,
    seat_target_relation: Option<MachineProfileRelation>,
    machine_sources: &AgentSpecSources,
) -> Vec<MachineProfileRef> {
    let mut refs: Vec<MachineProfileRef> = Vec::new();
    let chain: Vec<&str> = profile
        .definition
        .as_ref()
        .map(|def| def.chain().iter().map(String::as_str).collect())
        .unwrap_or_else(|| vec![key]);

    let is_synthetic_repo_seat = chain
        .first()
        .and_then(|first| split_repo_profile(first))
        .is_some_and(|bare| bare.contains('.'));
    for (index, member) in chain.iter().enumerate() {
        let relation = match index {
            0 => {
                let Some(rel) = direct_relation else {
                    continue;
                };
                rel
            }
            1 if is_synthetic_repo_seat => {
                seat_target_relation.unwrap_or(MachineProfileRelation::Parent)
            }
            _ => MachineProfileRelation::Parent,
        };
        if let Some(mref) = classify_machine_profile(member, scope, machine_sources, relation)
            && !refs.contains(&mref)
        {
            refs.push(mref);
        }
    }

    if let Some(subagents) = &profile.subagents {
        for subagent in subagents {
            let trimmed = subagent.trim_start_matches('+');
            if let Some(mref) = classify_machine_profile(
                trimmed,
                ProfileScope::Subagents,
                machine_sources,
                MachineProfileRelation::Subagent,
            ) && !refs.contains(&mref)
            {
                refs.push(mref);
            }
        }
    }

    refs
}

fn classify_machine_profile(
    key: &str,
    scope: ProfileScope,
    machine_sources: &AgentSpecSources,
    relation: MachineProfileRelation,
) -> Option<MachineProfileRef> {
    if matches!(
        split_profile_key(key),
        ProfileKey::Repo(_) | ProfileKey::Workflow { .. }
    ) {
        return None;
    }
    if let Some((pack, name)) = key.split_once(':') {
        return Some(MachineProfileRef {
            name: name.to_owned(),
            origin: MachineProfileOrigin::Pack,
            pack: Some(pack.to_owned()),
            relation,
            runs_with_profile_powers_and_env: true,
        });
    }
    let other_scope = match scope {
        ProfileScope::Agents => ProfileScope::Subagents,
        ProfileScope::Subagents => ProfileScope::Agents,
    };
    let origin = machine_sources
        .profile_origin(scope, key)
        .or_else(|| machine_sources.profile_origin(other_scope, key))?;
    match origin {
        DefinitionOrigin::Mine { .. } => Some(MachineProfileRef {
            name: key.to_owned(),
            origin: MachineProfileOrigin::Home,
            pack: None,
            relation,
            runs_with_profile_powers_and_env: true,
        }),
        DefinitionOrigin::Pack { pack, .. } => Some(MachineProfileRef {
            name: key.to_owned(),
            origin: MachineProfileOrigin::Pack,
            pack: Some(pack.to_string()),
            relation,
            runs_with_profile_powers_and_env: true,
        }),
        DefinitionOrigin::Workflow { .. } | DefinitionOrigin::Project => None,
    }
}

fn extract_team_item(ctx: &ReviewContext, item: &ItemReport) -> ItemPrivilege {
    let team_name = item
        .source_path
        .as_ref()
        .and_then(|path| ctx.repo_team_paths.get(path))
        .cloned()
        .unwrap_or_else(|| item.id.name.clone());

    if let Some(reason) = ctx.repo_failed_teams.get(&team_name) {
        return ItemPrivilege::Uncomputed {
            reason: reason.clone(),
        };
    }

    if !ctx.teams.0.contains_key(&team_name) {
        let reason = item
            .source_path
            .as_ref()
            .and_then(|path| ctx.repo_error_by_path.get(path))
            .cloned()
            .unwrap_or_else(|| format!("team `{team_name}` failed to resolve"));
        return ItemPrivilege::Uncomputed { reason };
    }

    let selection = Selection::new(&ctx.machine.tiers);
    let layout = match resolve_spec_in_scope(
        Some(&team_name),
        &ctx.profiles,
        &ctx.profiles,
        &ctx.machine.agents.commands,
        &ctx.teams,
        &selection,
    ) {
        Ok(layout) => layout,
        Err(err) => {
            return ItemPrivilege::Uncomputed {
                reason: err.to_string(),
            };
        }
    };

    let (seats, commands) = extract_layout_seats(
        ctx,
        layout,
        ProfileScope::Agents,
        None,
        None,
        MachineProfileRelation::TeamSeat,
        Some(MachineProfileRelation::TeamSeat),
    );
    ItemPrivilege::Team { seats, commands }
}

fn extract_layout_seats(
    ctx: &ReviewContext,
    layout: LayoutSpec,
    scope: ProfileScope,
    mode_override: Option<PermissionMode>,
    isolation_override: Option<Isolation>,
    direct_relation: MachineProfileRelation,
    seat_target_relation: Option<MachineProfileRelation>,
) -> (Vec<TeamSeatPrivilege>, Vec<Vec<String>>) {
    let (own, fallback) = match scope {
        ProfileScope::Agents => (&ctx.profiles, None),
        ProfileScope::Subagents => (&ctx.subagent_profiles, Some(&ctx.profiles)),
    };
    let mut seats = Vec::new();
    let mut commands = Vec::new();

    for column in layout.columns {
        for cell in column.rows {
            match cell {
                Cell::Agent(mut agent) => {
                    if let Some(mode) = mode_override {
                        agent.launch.mode = Some(mode);
                    }
                    if let Some(isolation) = isolation_override {
                        agent.launch.isolation = Some(isolation);
                    }
                    let grants =
                        EffectiveGrants::of_agent_cell(&agent, ctx.machine.agents.isolation);
                    let profile_key = agent.launch.profile.as_deref();
                    let mut env_keys: BTreeSet<String> =
                        fold_env_in_launch_chain(profile_key, own, fallback, agent.kind.as_str())
                            .into_keys()
                            .collect();
                    if let Some(repo_keys) = ctx.repo_env_keys.get(agent.kind.as_str()) {
                        env_keys.extend(repo_keys.iter().cloned());
                    }
                    let machine_profiles = profile_key
                        .and_then(|key| own.0.get(own.key(key)).map(|row| (key, row)))
                        .map(|(key, row)| {
                            machine_profiles_for_profile(
                                key,
                                scope,
                                row,
                                Some(direct_relation),
                                seat_target_relation,
                                &ctx.machine_sources,
                            )
                        })
                        .unwrap_or_default();
                    let profile_display = profile_key.map(|k| public_profile_name(k).to_owned());
                    seats.push(TeamSeatPrivilege {
                        role: agent.launch.role.clone(),
                        profile: profile_display,
                        privilege: profile_privilege_from_grants(
                            grants,
                            env_keys.into_iter().collect(),
                            machine_profiles,
                        ),
                    });
                }
                Cell::Command { argv } => {
                    commands.push(argv);
                }
            }
        }
    }

    (seats, commands)
}

fn extract_workflow_item(ctx: &ReviewContext, item: &ItemReport) -> ItemPrivilege {
    let workflow = &item.id.name;
    let script = ctx
        .workflow_folders
        .get(workflow)
        .map(|dir| {
            if dir.join("workflow.js").is_file() {
                "workflow.js".to_owned()
            } else if dir.join("workflow.toml").is_file() {
                "workflow.toml".to_owned()
            } else {
                "workflow.js".to_owned()
            }
        })
        .unwrap_or_else(|| "workflow.js".to_owned());

    let mut embedded_profiles = Vec::new();
    for (scope_name, scope, ok_map, fail_map, table) in [
        (
            "agent",
            ProfileScope::Agents,
            &ctx.workflow_embedded_agents,
            &ctx.workflow_failed_agents,
            &ctx.profiles,
        ),
        (
            "subagent",
            ProfileScope::Subagents,
            &ctx.workflow_embedded_subagents,
            &ctx.workflow_failed_subagents,
            &ctx.subagent_profiles,
        ),
    ] {
        if let Some(names) = ok_map.get(workflow) {
            for bare in names {
                let stored = format!("{workflow}~{bare}");
                let entry = match table.0.get(&stored) {
                    Some(profile) => {
                        match compute_profile_privilege(ctx, &stored, scope, profile, None, None) {
                            Ok(priv_) => WorkflowEmbeddedPrivilege {
                                name: bare.clone(),
                                scope: scope_name.to_owned(),
                                privilege: Some(priv_),
                                uncomputed_reason: None,
                            },
                            Err(reason) => WorkflowEmbeddedPrivilege {
                                name: bare.clone(),
                                scope: scope_name.to_owned(),
                                privilege: None,
                                uncomputed_reason: Some(reason),
                            },
                        }
                    }
                    None => WorkflowEmbeddedPrivilege {
                        name: bare.clone(),
                        scope: scope_name.to_owned(),
                        privilege: None,
                        uncomputed_reason: Some(format!("embedded profile `{bare}` missing")),
                    },
                };
                embedded_profiles.push(entry);
            }
        }
        if let Some(failed) = fail_map.get(workflow) {
            for (bare, reason) in failed {
                embedded_profiles.push(WorkflowEmbeddedPrivilege {
                    name: bare.clone(),
                    scope: scope_name.to_owned(),
                    privilege: None,
                    uncomputed_reason: Some(reason.clone()),
                });
            }
        }
    }

    embedded_profiles.sort_by(|a, b| (&a.scope, &a.name).cmp(&(&b.scope, &b.name)));

    ItemPrivilege::Workflow {
        script,
        embedded_profiles,
    }
}

fn extract_task_launch(
    ctx: &ReviewContext,
    entry: &TaskEntry,
    launch: &TaskLaunch,
) -> ItemPrivilege {
    match launch.kind {
        LaunchKind::Workflow => {
            let workflow_origin = Some(resolve_workflow_origin(ctx, &launch.target));
            ItemPrivilege::Task(TaskPrivilege {
                launch_kind: "workflow".to_owned(),
                target: Some(launch.target.clone()),
                command: Vec::new(),
                commands: Vec::new(),
                tail_flags: TaskTailFlags::default(),
                seats: Vec::new(),
                workflow_origin,
            })
        }
        LaunchKind::Agent => extract_agent_task(ctx, entry, launch),
        LaunchKind::Team => extract_team_task(ctx, entry, launch),
        LaunchKind::Shell => ItemPrivilege::Uncomputed {
            reason: "unexpected shell launch action".to_owned(),
        },
    }
}

fn resolve_workflow_origin(ctx: &ReviewContext, target: &str) -> String {
    if ctx.workflow_folders.contains_key(target) {
        return "repo".to_owned();
    }
    let Some(installed) = &ctx.installed_workflows else {
        return "unknown".to_owned();
    };
    match installed
        .entries()
        .find_map(|(name, resolution, _)| (name == target).then_some(resolution))
    {
        Some(ClaimResolution::Home(_)) => "home".to_owned(),
        Some(ClaimResolution::Pack(claim)) => format!("pack:{}", claim.pack),
        Some(ClaimResolution::Conflict { .. }) => "conflict".to_owned(),
        None => "unknown".to_owned(),
    }
}

struct ParsedTail {
    flags: TaskTailFlags,
    mode_override: Option<PermissionMode>,
    isolation_override: Option<Isolation>,
}

fn parse_task_tail(args: &[String], allow_agent_flags: bool) -> Result<ParsedTail, String> {
    let mut flags = TaskTailFlags::default();
    let mut mode_override: Option<PermissionMode> = None;
    let mut isolation_override: Option<Isolation> = None;

    let set_mode =
        |current: &mut Option<PermissionMode>, next: PermissionMode| -> Result<(), String> {
            if let Some(prev) = *current
                && prev != next
            {
                return Err(format!(
                    "conflicting permission flags (`{prev}` and `{next}`)"
                ));
            }
            *current = Some(next);
            Ok(())
        };

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            flags.passthrough = args[i + 1..].to_vec();
            break;
        }
        if allow_agent_flags {
            match arg {
                "--ask" => {
                    set_mode(&mut mode_override, PermissionMode::Ask)?;
                    flags.mode = Some("ask".to_owned());
                    i += 1;
                    continue;
                }
                "--auto-approve" => {
                    set_mode(&mut mode_override, PermissionMode::AutoApprove)?;
                    flags.mode = Some("auto-approve".to_owned());
                    i += 1;
                    continue;
                }
                "--yolo" => {
                    set_mode(&mut mode_override, PermissionMode::Yolo)?;
                    flags.mode = Some("yolo".to_owned());
                    i += 1;
                    continue;
                }
                "--subagent-profile" => {
                    flags.subagent_profile = true;
                    i += 1;
                    continue;
                }
                _ => {}
            }
        }

        if let Some((flag, value)) = split_flag_value(args, &mut i, "--isolation")? {
            let parsed = value
                .parse::<Isolation>()
                .map_err(|_| format!("invalid `{flag}` value `{value}`"))?;
            isolation_override = Some(parsed);
            flags.isolation = Some(parsed.to_string());
            continue;
        }
        if let Some((_, value)) = split_flag_value(args, &mut i, "--account")? {
            flags.account = Some(value);
            continue;
        }
        if let Some((_, value)) = split_flag_value(args, &mut i, "--harness")? {
            flags.harness = Some(value);
            continue;
        }
        if let Some((_, value)) = split_flag_value(args, &mut i, "--model")? {
            flags.model = Some(value);
            continue;
        }
        if let Some((_, value)) = split_flag_value(args, &mut i, "--tier")? {
            flags.tier = Some(value);
            continue;
        }
        if allow_agent_flags && let Some((_, value)) = split_flag_value(args, &mut i, "--verify")? {
            flags.verify = Some(value);
            continue;
        }

        if matches!(
            arg,
            "-p" | "--prompt"
                | "--cwd"
                | "-n"
                | "--name"
                | "--description"
                | "--channel"
                | "--budget"
                | "--timeout"
                | "--stay"
                | "--schema"
                | "--output-format"
                | "--input-format"
                | "--max-turns"
                | "--retries"
                | "--max-attempts"
                | "--system-prompt-file"
                | "--append-system-prompt-file"
                | "--effort"
                | "--agent"
                | "--add-dir"
                | "--fast"
                | "--code-mode"
                | "--auto-compact"
                | "--idle-compact"
        ) {
            i = (i + 2).min(args.len());
            continue;
        }
        if matches!(
            arg,
            "-w" | "--worktree" | "--resume" | "--from-pr" | "--fresh" | "--detach"
        ) {
            if args.get(i + 1).is_some_and(|next| !next.starts_with('-')) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        i += 1;
    }

    Ok(ParsedTail {
        flags,
        mode_override,
        isolation_override,
    })
}

fn split_flag_value(
    args: &[String],
    index: &mut usize,
    flag: &str,
) -> Result<Option<(String, String)>, String> {
    let arg = args[*index].as_str();
    if arg == flag {
        let Some(value) = args.get(*index + 1) else {
            return Err(format!("`{flag}` requires a value"));
        };
        *index += 2;
        return Ok(Some((flag.to_owned(), value.clone())));
    }
    if let Some(rest) = arg.strip_prefix(flag).and_then(|s| s.strip_prefix('=')) {
        *index += 1;
        return Ok(Some((flag.to_owned(), rest.to_owned())));
    }
    Ok(None)
}

fn build_selection(ctx: &ReviewContext, flags: &TaskTailFlags) -> Result<Selection, String> {
    let harness = match flags.harness.as_deref() {
        Some(raw) => Some(find_runtime(raw).ok_or_else(|| format!("unknown harness `{raw}`"))?),
        None => None,
    };
    let tier = match flags.tier.as_deref() {
        Some(raw) => Some(raw.parse::<ModelTier>().map_err(|err| err.to_string())?),
        None => None,
    };
    Ok(Selection::new(&ctx.machine.tiers)
        .harness(harness)
        .model(flags.model.as_deref())
        .tier(tier))
}

fn extract_agent_task(
    ctx: &ReviewContext,
    entry: &TaskEntry,
    launch: &TaskLaunch,
) -> ItemPrivilege {
    let mut parsed = match parse_task_tail(&launch.args, true) {
        Ok(parsed) => parsed,
        Err(reason) => return ItemPrivilege::Uncomputed { reason },
    };
    if parsed.flags.account.is_none()
        && let Some(account) = &entry.account
    {
        parsed.flags.account = Some(account.as_str().to_owned());
    }

    if launch.target == "resume" {
        return ItemPrivilege::Task(TaskPrivilege {
            launch_kind: "agent".to_owned(),
            target: Some(launch.target.clone()),
            command: Vec::new(),
            commands: Vec::new(),
            tail_flags: parsed.flags,
            seats: Vec::new(),
            workflow_origin: None,
        });
    }

    let selection = match build_selection(ctx, &parsed.flags) {
        Ok(selection) => selection,
        Err(reason) => return ItemPrivilege::Uncomputed { reason },
    };

    let scope = if parsed.flags.subagent_profile {
        ProfileScope::Subagents
    } else {
        ProfileScope::Agents
    };
    let primary = match scope {
        ProfileScope::Agents => &ctx.profiles,
        ProfileScope::Subagents => &ctx.subagent_profiles,
    };
    let claims = |key: &str| {
        if let Some(bare) = split_repo_profile(key)
            && let Some((team, _)) = bare.split_once('.')
        {
            return ctx.profiles.0.contains_key(key)
                || ctx.profiles.failed(key).is_some()
                || ctx.teams.0.get(team).is_some_and(|t| t.is_repo())
                || ctx.repo_failed_teams.contains_key(team);
        }
        ctx.profiles.0.contains_key(key)
            || ctx.subagent_profiles.0.contains_key(key)
            || ctx.profiles.failed(key).is_some()
            || ctx.subagent_profiles.failed(key).is_some()
    };
    let qualified = qualify_profile_spec_with_tables(
        ProfileReferrer::Repo,
        primary,
        &ctx.machine.agents.commands,
        claims,
        &launch.target,
    );
    let empty_teams = TeamsConfig::default();
    let teams_for_spec = if parsed.flags.subagent_profile {
        &empty_teams
    } else {
        &ctx.teams
    };
    let layout = match resolve_spec_in_scope(
        Some(qualified.as_ref()),
        primary,
        &ctx.profiles,
        &ctx.machine.agents.commands,
        teams_for_spec,
        &selection,
    ) {
        Ok(layout) => layout,
        Err(err) => {
            return ItemPrivilege::Uncomputed {
                reason: err.to_string(),
            };
        }
    };

    let (seats, commands) = extract_layout_seats(
        ctx,
        layout,
        scope,
        parsed.mode_override,
        parsed.isolation_override,
        MachineProfileRelation::TaskTarget,
        None,
    );
    ItemPrivilege::Task(TaskPrivilege {
        launch_kind: "agent".to_owned(),
        target: Some(launch.target.clone()),
        command: Vec::new(),
        commands,
        tail_flags: parsed.flags,
        seats,
        workflow_origin: None,
    })
}

fn extract_team_task(ctx: &ReviewContext, entry: &TaskEntry, launch: &TaskLaunch) -> ItemPrivilege {
    let mut parsed = match parse_task_tail(&launch.args, false) {
        Ok(parsed) => parsed,
        Err(reason) => return ItemPrivilege::Uncomputed { reason },
    };
    if parsed.flags.account.is_none()
        && let Some(account) = &entry.account
    {
        parsed.flags.account = Some(account.as_str().to_owned());
    }

    let selection = match build_selection(ctx, &parsed.flags) {
        Ok(selection) => selection,
        Err(reason) => return ItemPrivilege::Uncomputed { reason },
    };
    let team_name = launch
        .target
        .split_once('#')
        .map_or(launch.target.as_str(), |(name, _)| name);
    if let Some(reason) = ctx.repo_failed_teams.get(team_name) {
        return ItemPrivilege::Uncomputed {
            reason: reason.clone(),
        };
    }

    let layout = match resolve_spec_in_scope(
        Some(team_name),
        &ctx.profiles,
        &ctx.profiles,
        &ctx.machine.agents.commands,
        &ctx.teams,
        &selection,
    ) {
        Ok(layout) => layout,
        Err(err) => {
            return ItemPrivilege::Uncomputed {
                reason: err.to_string(),
            };
        }
    };

    let (seats, commands) = extract_layout_seats(
        ctx,
        layout,
        ProfileScope::Agents,
        None,
        parsed.isolation_override,
        MachineProfileRelation::TeamSeat,
        Some(MachineProfileRelation::TeamSeat),
    );
    ItemPrivilege::Task(TaskPrivilege {
        launch_kind: "team".to_owned(),
        target: Some(launch.target.clone()),
        command: Vec::new(),
        commands,
        tail_flags: parsed.flags,
        seats,
        workflow_origin: None,
    })
}
