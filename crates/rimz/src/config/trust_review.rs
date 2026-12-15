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
    refused_workflows: BTreeSet<String>,
    installed_workflows: Option<InstalledWorkflows>,
    repo_env_keys: BTreeMap<String, BTreeSet<String>>,
    repo_claimed_profiles: BTreeSet<String>,
}

pub(crate) fn attach_item_privileges(
    project_root: &Path,
    config_root: &Path,
    config_doc: Option<&toml::Value>,
    workflow_folders: &BTreeMap<String, PathBuf>,
    refused_workflows: &BTreeMap<String, String>,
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
        refused_workflows,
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
    refused_workflows: &BTreeMap<String, String>,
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
    let mut repo_claimed_profiles: BTreeSet<String> = BTreeSet::new();
    for item in items {
        if item.state != ItemState::Removed
            && matches!(item.id.kind, ItemKind::Agent | ItemKind::Subagent)
        {
            repo_claimed_profiles.insert(item.id.name.clone());
        }
        if !matches!(item.state, ItemState::Removed | ItemState::Unreadable) {
            provisional_items.insert(item.id.clone(), RepoItemStatus::Granted);
        }
    }

    let mut failed_definitions = machine.failed_definition_details();
    let mut profiles = machine.agents.profiles.clone();
    let mut subagent_profiles = machine.subagents.profiles.clone();

    let mut claimed_repo_workflows: BTreeSet<String> = workflow_folders.keys().cloned().collect();
    claimed_repo_workflows.extend(refused_workflows.keys().cloned());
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

    let empty_unreadable_names = BTreeMap::new();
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
            unreadable_granted_names: &empty_unreadable_names,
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
        refused_workflows: refused_workflows.keys().cloned().collect(),
        installed_workflows,
        repo_env_keys,
        repo_claimed_profiles,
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
    let entry = super::effective::deserialize_project_task_entry(row)?;
    if let Some(refused) = &entry.refused {
        return Err(refused.detail.clone());
    }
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
        ctx,
        key,
        scope,
        profile,
        direct_relation,
        seat_target_relation,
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
    ctx: &ReviewContext,
    key: &str,
    scope: ProfileScope,
    profile: &Profile,
    direct_relation: Option<MachineProfileRelation>,
    seat_target_relation: Option<MachineProfileRelation>,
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
        if let Some(mref) = classify_machine_profile(ctx, member, scope, relation)
            && !refs.contains(&mref)
        {
            refs.push(mref);
        }
    }

    let (subagents, from_written) = match profile.subagents.as_deref() {
        Some(list) => (Some(list), false),
        None => (
            profile
                .definition
                .as_ref()
                .and_then(|def| def.written_subagents()),
            true,
        ),
    };
    if let Some(subagents) = subagents {
        let embedded_workflow = match split_profile_key(key) {
            ProfileKey::Workflow { workflow, .. } => Some(workflow),
            _ => None,
        };
        for subagent in subagents {
            let trimmed = subagent.trim().trim_start_matches('+').trim();
            if trimmed.is_empty() {
                continue;
            }
            if from_written {
                if ctx.repo_claimed_profiles.contains(trimmed) {
                    continue;
                }
                if let Some(workflow) = embedded_workflow {
                    let embedded_key = format!("{workflow}~{trimmed}");
                    if ctx.subagent_profiles.0.contains_key(&embedded_key)
                        || ctx.profiles.0.contains_key(&embedded_key)
                    {
                        continue;
                    }
                }
            }
            if let Some(mref) = classify_machine_profile(
                ctx,
                trimmed,
                ProfileScope::Subagents,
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
    ctx: &ReviewContext,
    key: &str,
    scope: ProfileScope,
    relation: MachineProfileRelation,
) -> Option<MachineProfileRef> {
    if matches!(
        split_profile_key(key),
        ProfileKey::Repo(_) | ProfileKey::Workflow { .. }
    ) {
        return None;
    }
    let other_scope = match scope {
        ProfileScope::Agents => ProfileScope::Subagents,
        ProfileScope::Subagents => ProfileScope::Agents,
    };
    if let Some((_, name)) = key.split_once(':') {
        let pack = match ctx
            .machine_sources
            .profile_origin(scope, key)
            .or_else(|| ctx.machine_sources.profile_origin(other_scope, key))
        {
            Some(DefinitionOrigin::Pack { pack, .. }) => Some(pack.to_string()),
            _ => ctx
                .machine
                .definition_contexts
                .pack_definition_pack(scope, key)
                .or_else(|| {
                    ctx.machine
                        .definition_contexts
                        .pack_definition_pack(other_scope, key)
                }),
        }?;
        return Some(MachineProfileRef {
            name: name.to_owned(),
            origin: MachineProfileOrigin::Pack,
            pack: Some(pack),
            relation,
            runs_with_profile_powers_and_env: true,
        });
    }
    let origin = ctx
        .machine_sources
        .profile_origin(scope, key)
        .or_else(|| ctx.machine_sources.profile_origin(other_scope, key))?;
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
                                ctx,
                                key,
                                scope,
                                row,
                                Some(direct_relation),
                                seat_target_relation,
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

fn has_contained_entry_file(dir: &Path, path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return meta.is_file();
    }
    let Ok(root) = dir.canonicalize() else {
        return false;
    };
    matches!(
        crate::config::definitions::contained_symlink(
            path,
            &root,
            crate::config::definitions::SymlinkTarget::File,
            "the workflow's directory",
            "repository workflows",
        ),
        Ok(crate::config::definitions::ContainedSymlink::Contained { .. })
    )
}

fn extract_workflow_item(ctx: &ReviewContext, item: &ItemReport) -> ItemPrivilege {
    let workflow = &item.id.name;
    let script = ctx
        .workflow_folders
        .get(workflow)
        .map(|dir| {
            if has_contained_entry_file(dir, &dir.join("workflow.js")) {
                "workflow.js".to_owned()
            } else if has_contained_entry_file(dir, &paths::workflow_spec_file(dir)) {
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
            let mut parsed = match parse_task_tail(&launch.args, LaunchKind::Workflow, false) {
                Ok(parsed) => parsed,
                Err(reason) => return ItemPrivilege::Uncomputed { reason },
            };
            if parsed.flags.account.is_none()
                && let Some(account) = &entry.account
            {
                parsed.flags.account = Some(account.as_str().to_owned());
            }
            let workflow_origin = Some(resolve_workflow_origin(ctx, &launch.target));
            ItemPrivilege::Task(TaskPrivilege {
                launch_kind: "workflow".to_owned(),
                target: Some(launch.target.clone()),
                command: Vec::new(),
                commands: Vec::new(),
                tail_flags: parsed.flags,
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
    if ctx.workflow_folders.contains_key(target) || ctx.refused_workflows.contains(target) {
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

const AGENTS_LAUNCH_REQUIRED_VALUE_FLAGS: &[&str] = &[
    "--isolation",
    "--account",
    "--harness",
    "--model",
    "--tier",
    "--verify",
    "--cwd",
    "--prompt",
    "--description",
    "--channel",
    "--budget",
    "-n",
    "--name",
    "--system-prompt-file",
    "--append-system-prompt-file",
    "--effort",
    "--timeout",
    "--stay",
    "--schema",
    "--output-format",
    "--input-format",
    "--max-turns",
    "--retries",
    "--max-attempts",
    "--mux",
    "--root",
    "--color",
];

const AGENTS_LAUNCH_OPTIONAL_VALUE_FLAGS: &[&str] = &[
    "--resume",
    "-w",
    "--worktree",
    "--from-pr",
    "--fresh",
    "--detach",
    "--agent",
];

const AGENTS_RESUME_REQUIRED_VALUE_FLAGS: &[&str] = &[
    "--isolation",
    "--account",
    "--harness",
    "--model",
    "--tier",
    "-w",
    "--worktree",
    "--effort",
    "--mux",
    "--root",
    "--color",
];

const AGENTS_RESUME_OPTIONAL_VALUE_FLAGS: &[&str] = &["--agent"];

const TEAMS_LAUNCH_REQUIRED_VALUE_FLAGS: &[&str] = &[
    "--isolation",
    "--description",
    "--channel",
    "--budget",
    "--timeout",
    "--mux",
    "--root",
    "--color",
];

const TEAMS_LAUNCH_OPTIONAL_VALUE_FLAGS: &[&str] = &[
    "-w",
    "--worktree",
    "--from-pr",
    "--fresh",
    "--detach",
    "--resume",
];

const WORKFLOW_RUN_REQUIRED_VALUE_FLAGS: &[&str] = &[
    "-w",
    "--worktree",
    "--args",
    "--timeout",
    "--max-launches",
    "--give-up",
    "--loop-fire-json",
    "--mux",
    "--root",
    "--color",
];

fn task_tail_flag_tables(
    kind: LaunchKind,
    resume_subcommand: bool,
) -> (&'static [&'static str], &'static [&'static str]) {
    match (kind, resume_subcommand) {
        (LaunchKind::Agent, false) => (
            AGENTS_LAUNCH_REQUIRED_VALUE_FLAGS,
            AGENTS_LAUNCH_OPTIONAL_VALUE_FLAGS,
        ),
        (LaunchKind::Agent, true) => (
            AGENTS_RESUME_REQUIRED_VALUE_FLAGS,
            AGENTS_RESUME_OPTIONAL_VALUE_FLAGS,
        ),
        (LaunchKind::Team, _) => (
            TEAMS_LAUNCH_REQUIRED_VALUE_FLAGS,
            TEAMS_LAUNCH_OPTIONAL_VALUE_FLAGS,
        ),
        (LaunchKind::Workflow, _) => (WORKFLOW_RUN_REQUIRED_VALUE_FLAGS, &[]),
        (LaunchKind::Shell, _) => (&[], &[]),
    }
}

#[cfg(feature = "testkit")]
pub fn task_tail_value_flags(
    kind: LaunchKind,
    resume_subcommand: bool,
) -> (&'static [&'static str], &'static [&'static str]) {
    task_tail_flag_tables(kind, resume_subcommand)
}

pub(super) fn agent_tail_uses_subagent_profile(args: &[String]) -> bool {
    let (required_value_flags, optional_value_flags) =
        task_tail_flag_tables(LaunchKind::Agent, false);
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            break;
        }
        if arg == "--subagent-profile" {
            return true;
        }
        if required_value_flags.contains(&arg) {
            i = (i + 2).min(args.len());
            continue;
        }
        if optional_value_flags.contains(&arg) {
            if args.get(i + 1).is_some_and(|next| !next.starts_with('-')) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    false
}

struct ParsedTail {
    flags: TaskTailFlags,
    mode_override: Option<PermissionMode>,
    isolation_override: Option<Isolation>,
}

fn parse_task_tail(
    args: &[String],
    kind: LaunchKind,
    resume_subcommand: bool,
) -> Result<ParsedTail, String> {
    let allow_agent_flags = kind == LaunchKind::Agent;
    let (required_value_flags, optional_value_flags) =
        task_tail_flag_tables(kind, resume_subcommand);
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
                "--subagent-profile" if !resume_subcommand => {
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
        if allow_agent_flags
            && !resume_subcommand
            && let Some((_, value)) = split_flag_value(args, &mut i, "--verify")?
        {
            flags.verify = Some(value);
            continue;
        }

        if required_value_flags.contains(&arg) {
            i = (i + 2).min(args.len());
            continue;
        }
        if optional_value_flags.contains(&arg) {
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
    let resume_subcommand = launch.target == "resume";
    let mut parsed = match parse_task_tail(&launch.args, LaunchKind::Agent, resume_subcommand) {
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

    let scope = ProfileScope::for_subagent_profile(parsed.flags.subagent_profile);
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
        Some(MachineProfileRelation::TeamSeat),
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
    let mut parsed = match parse_task_tail(&launch.args, LaunchKind::Team, false) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_machine_profile_rejects_uninstalled_pack_name() {
        let project = tempfile::tempdir().expect("project");
        let home = tempfile::tempdir().expect("home");
        let source = tempfile::tempdir().expect("pack source");
        std::fs::write(
            source.path().join("rimz-packs.toml"),
            "[[pack]]\nname = 'crew'\ndescription = 'Test pack'\npath = 'crew'\n",
        )
        .expect("manifest");
        let agent_dir = source.path().join("crew/agents");
        std::fs::create_dir_all(&agent_dir).expect("mkdir");
        std::fs::write(
            agent_dir.join("auditor.md"),
            "---\ndescription: Pack auditor\nharness: claude\n---\nAudit.\n",
        )
        .expect("write pack agent");
        crate::packs::install(home.path(), source.path()).expect("install pack");

        let ctx = build_review_context(
            project.path(),
            home.path(),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &[],
            BTreeMap::new(),
        );
        assert_eq!(
            classify_machine_profile(
                &ctx,
                "bogus:missing",
                ProfileScope::Subagents,
                MachineProfileRelation::Subagent,
            ),
            None
        );
        assert_eq!(
            classify_machine_profile(
                &ctx,
                "crew:auditor",
                ProfileScope::Agents,
                MachineProfileRelation::Parent,
            ),
            Some(MachineProfileRef {
                name: "auditor".to_owned(),
                origin: MachineProfileOrigin::Pack,
                pack: Some("crew".to_owned()),
                relation: MachineProfileRelation::Parent,
                runs_with_profile_powers_and_env: true,
            })
        );
    }

    #[test]
    fn additive_subagents_and_kindless_profile_report_machine_subagents() {
        let project = tempfile::tempdir().expect("project");
        let home = tempfile::tempdir().expect("home");
        let source = tempfile::tempdir().expect("pack source");
        std::fs::write(
            source.path().join("rimz-packs.toml"),
            "[[pack]]\nname = 'crew'\ndescription = 'Test pack'\npath = 'crew'\n",
        )
        .expect("manifest");
        let pack_subagents = source.path().join("crew/subagents");
        std::fs::create_dir_all(&pack_subagents).expect("mkdir pack subagents");
        std::fs::write(
            pack_subagents.join("scout.md"),
            "---\ndescription: Pack scout\nharness: codex\n---\nScout.\n",
        )
        .expect("write pack subagent");
        crate::packs::install(home.path(), source.path()).expect("install pack");

        let home_subagents = home.path().join("subagents");
        std::fs::create_dir_all(&home_subagents).expect("mkdir home subagents");
        std::fs::write(
            home_subagents.join("helper.md"),
            "---\ndescription: Home helper\nharness: codex\n---\nHelp.\n",
        )
        .expect("write home subagent");
        std::fs::write(
            home_subagents.join("local_sub.md"),
            "---\ndescription: Home namesake shadowed by repo\nharness: codex\n---\nShadowed.\n",
        )
        .expect("write shadowed home subagent");

        let repo_subagents = project.path().join(".rimz/subagents");
        std::fs::create_dir_all(&repo_subagents).expect("mkdir repo subagents");
        std::fs::write(
            repo_subagents.join("local_sub.md"),
            "---\ndescription: Repo subagent\nharness: codex\n---\nLocal.\n",
        )
        .expect("write repo subagent");

        let repo_agents = project.path().join(".rimz/agents");
        std::fs::create_dir_all(&repo_agents).expect("mkdir repo agents");
        let additive_path = repo_agents.join("additive.md");
        std::fs::write(
            &additive_path,
            "---\ndescription: Repo additive\nharness: codex\nsubagents: ['+helper', '+scout', '+local_sub']\n---\nWork.\n",
        )
        .expect("write repo agent");

        let mut items = vec![
            ItemReport {
                id: ItemId::new(ItemKind::Subagent, "local_sub"),
                state: ItemState::New,
                current_digest: Some("sha256:sub".to_owned()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: None,
                source_path: Some(repo_subagents.join("local_sub.md")),
            },
            ItemReport {
                id: ItemId::new(ItemKind::Agent, "additive"),
                state: ItemState::New,
                current_digest: Some("sha256:add".to_owned()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: None,
                source_path: Some(additive_path.clone()),
            },
        ];

        attach_item_privileges(
            project.path(),
            home.path(),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &mut items,
        );

        let additive_priv = match items[1].privilege.as_ref() {
            Some(ItemPrivilege::Profile(profile)) => profile,
            other => panic!("expected profile privilege for additive agent, got {other:?}"),
        };
        assert_eq!(
            additive_priv.machine_profiles,
            vec![
                MachineProfileRef {
                    name: "helper".to_owned(),
                    origin: MachineProfileOrigin::Home,
                    pack: None,
                    relation: MachineProfileRelation::Subagent,
                    runs_with_profile_powers_and_env: true,
                },
                MachineProfileRef {
                    name: "scout".to_owned(),
                    origin: MachineProfileOrigin::Pack,
                    pack: Some("crew".to_owned()),
                    relation: MachineProfileRelation::Subagent,
                    runs_with_profile_powers_and_env: true,
                },
            ],
            "additive +subagents list must report home and pack subagents and skip repo subagents"
        );

        let ctx = build_review_context(
            project.path(),
            home.path(),
            None,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &items,
            BTreeMap::new(),
        );
        let mut kindless_like = ctx
            .profiles
            .0
            .get("~additive")
            .expect("loaded ~additive profile")
            .clone();
        kindless_like.agent.clear();
        kindless_like.inherit_model = true;
        kindless_like.subagents = None;
        let kindless_refs = machine_profiles_for_profile(
            &ctx,
            "~additive",
            ProfileScope::Agents,
            &kindless_like,
            None,
            None,
        );
        assert_eq!(
            kindless_refs, additive_priv.machine_profiles,
            "kindless profile with profile.subagents == None must still report written machine subagents"
        );
    }

    #[test]
    fn agent_task_targeting_team_seat_labels_machine_profile_as_team_seat() {
        let project = tempfile::tempdir().expect("project");
        let home = tempfile::tempdir().expect("home");

        let home_agents = home.path().join("agents");
        std::fs::create_dir_all(&home_agents).expect("mkdir home agents");
        std::fs::write(
            home_agents.join("home_base.md"),
            "---\ndescription: Home base\nharness: claude\n---\nBase.\n",
        )
        .expect("write home base");

        let repo_teams = project.path().join(".rimz/teams");
        std::fs::create_dir_all(&repo_teams).expect("mkdir repo teams");
        let team_path = repo_teams.join("review.md");
        std::fs::write(
            &team_path,
            "---\nleader: lead\nstages: [Review]\nroles:\n  - role: lead\n    profile: home_base\n    owns: [Review]\n---\nTeam.\n",
        )
        .expect("write repo team");

        let config_doc: toml::Value = toml::from_str(
            "[tasks.lead_check]\ncron = '0 * * * *'\nkind = 'agent'\ntarget = 'review.lead'\n",
        )
        .expect("parse config");

        let mut items = vec![
            ItemReport {
                id: ItemId::new(ItemKind::Team, "review"),
                state: ItemState::New,
                current_digest: Some("sha256:team".to_owned()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: None,
                source_path: Some(team_path),
            },
            ItemReport {
                id: ItemId::new(ItemKind::Task, "lead_check"),
                state: ItemState::New,
                current_digest: Some("sha256:task".to_owned()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: None,
                source_path: None,
            },
        ];

        attach_item_privileges(
            project.path(),
            home.path(),
            Some(&config_doc),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &mut items,
        );

        let task_priv = match items[1].privilege.as_ref() {
            Some(ItemPrivilege::Task(task)) => task,
            other => panic!("expected task privilege for lead_check, got {other:?}"),
        };
        assert_eq!(task_priv.seats.len(), 1, "{task_priv:?}");
        assert_eq!(
            task_priv.seats[0].privilege.machine_profiles,
            vec![MachineProfileRef {
                name: "home_base".to_owned(),
                origin: MachineProfileOrigin::Home,
                pack: None,
                relation: MachineProfileRelation::TeamSeat,
                runs_with_profile_powers_and_env: true,
            }],
            "agent task targeting a repo team seat must report team_seat relation"
        );
    }

    #[cfg(unix)]
    #[test]
    fn extract_workflow_item_does_not_follow_escaping_workflow_toml_symlink() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().expect("outer");
        let project = outer.path().join("project");
        let home = outer.path().join("home");
        let outside_toml = outer.path().join("outside.toml");
        std::fs::create_dir_all(&project).expect("mkdir project");
        std::fs::create_dir_all(&home).expect("mkdir home");
        std::fs::write(&outside_toml, "name = 'outside'\n").expect("write outside toml");

        let legacy_evil = project.join(".rimz/workflows/legacy_evil");
        std::fs::create_dir_all(&legacy_evil).expect("mkdir legacy_evil");
        symlink(&outside_toml, legacy_evil.join("workflow.toml")).expect("escaping workflow.toml");

        let legacy_ok = project.join(".rimz/workflows/legacy_ok");
        std::fs::create_dir_all(legacy_ok.join("spec")).expect("mkdir legacy_ok");
        std::fs::write(legacy_ok.join("spec/main.toml"), "name = 'ok'\n").expect("write main.toml");
        symlink("spec/main.toml", legacy_ok.join("workflow.toml"))
            .expect("in-folder workflow.toml");

        let script_ok = project.join(".rimz/workflows/script_ok");
        std::fs::create_dir_all(script_ok.join("scripts")).expect("mkdir script_ok");
        std::fs::write(
            script_ok.join("scripts/main.js"),
            "export default () => 1;\n",
        )
        .expect("write main.js");
        symlink("scripts/main.js", script_ok.join("workflow.js")).expect("in-folder workflow.js");

        let workflow_folders = BTreeMap::from([
            ("legacy_evil".to_owned(), legacy_evil.clone()),
            ("legacy_ok".to_owned(), legacy_ok.clone()),
            ("script_ok".to_owned(), script_ok.clone()),
        ]);
        let mut items = ["legacy_evil", "legacy_ok", "script_ok"]
            .into_iter()
            .map(|name| ItemReport {
                id: ItemId::new(ItemKind::Workflow, name),
                state: ItemState::New,
                current_digest: Some(format!("sha256:{name}")),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: None,
                source_path: workflow_folders.get(name).cloned(),
            })
            .collect::<Vec<_>>();

        attach_item_privileges(
            &project,
            &home,
            None,
            &workflow_folders,
            &BTreeMap::new(),
            &mut items,
        );

        let scripts: Vec<(&str, Option<&str>)> = items
            .iter()
            .map(|item| {
                let script = match item.privilege.as_ref() {
                    Some(ItemPrivilege::Workflow { script, .. }) => Some(script.as_str()),
                    _ => None,
                };
                (item.id.name.as_str(), script)
            })
            .collect();
        assert_eq!(
            scripts,
            vec![
                ("legacy_evil", Some("workflow.js")),
                ("legacy_ok", Some("workflow.toml")),
                ("script_ok", Some("workflow.js")),
            ]
        );
    }
}
