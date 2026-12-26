use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{
    AgentSpecSources, CommandsConfig, ConfigFileDiagnosis, MachineConfig, Profile, ProfileSource,
    ProfilesConfig, Tasks, TeamsConfig,
};
use crate::harness::schedule::{self, ScheduleErr};
use crate::harness::spec::{self as agents_spec, LayoutErr};
use crate::trust::{self, HeldItemRefusal, ItemId, ItemKind, ItemState, RepoItemStatus};

const PROJECT_CONFIG_REL: &str = ".rimz/config.toml";

#[derive(Debug, thiserror::Error)]
pub enum EffectiveConfigErr {
    #[error("{0}")]
    FailedDefinition(String),
    #[error(transparent)]
    Trust(#[from] trust::TrustErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot load {path} — the file has a TOML error")]
    Parse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error(transparent)]
    Held(#[from] HeldItemRefusal),
}

impl EffectiveConfigErr {
    fn diagnosis(&self) -> Option<&ConfigFileDiagnosis> {
        match self {
            Self::Trust(source) => source.diagnosis(),
            Self::Parse { diagnosis, .. } => Some(diagnosis),
            _ => None,
        }
    }
}

type Result<T> = std::result::Result<T, EffectiveConfigErr>;

#[derive(Debug)]
pub struct ProjectTasks {
    pub tasks: Tasks,
    pub held: BTreeMap<String, HeldItemRefusal>,
    pub config_path: PathBuf,
    pub(crate) source_unavailable: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ProjectTaskFailures {
    pub config_path: PathBuf,
    pub load_error: Option<String>,
    pub refused_rows: BTreeMap<String, String>,
}

#[derive(Clone, Default)]
pub struct LaunchAgents {
    pub(crate) env_reminder: bool,
    pub runtime_env: bool,
    pub allow_routine_rimz: bool,
    pub lsp_servers: BTreeMap<String, super::LspServerConfig>,
    pub held_lsp_servers: BTreeMap<String, HeldItemRefusal>,
    pub(crate) held_lsp_root_markers: BTreeMap<String, Vec<String>>,
    pub lsp_config_unreadable: Option<String>,
    pub profiles: ProfilesConfig,
    pub subagent_profiles: ProfilesConfig,
    pub teams: TeamsConfig,
    pub(crate) machine_teams: TeamsConfig,
    repo_teams: TeamsConfig,
    failed_definitions: BTreeMap<String, String>,
    failed_trees: BTreeMap<String, ProfileScope>,
    failed_teams: BTreeMap<String, String>,
    repo_failed_teams: BTreeMap<String, String>,
    held_agents: BTreeMap<String, HeldItemRefusal>,
    held_subagents: BTreeMap<String, HeldItemRefusal>,
    held_teams: BTreeMap<String, HeldItemRefusal>,
    held_workflows: BTreeMap<String, HeldItemRefusal>,
    held_items: BTreeMap<ItemId, HeldItemRefusal>,
    claimed_repo_workflows: BTreeSet<String>,
    project_definition_errors: Vec<super::definitions::DefinitionErr>,
    repo_workflow_definition_errors: Vec<super::definitions::DefinitionErr>,
    unreadable_repo_files: Vec<trust::UnreadableRepoFile>,
    set_failure: Option<String>,
    repo_sources: AgentSpecSources,
    repo_workflow_failures: BTreeMap<String, Vec<String>>,
}

fn safe_root_markers(row: &toml::Value) -> Option<Vec<String>> {
    let array = row.get("root-markers")?.as_array()?;
    let markers: Vec<String> = array
        .iter()
        .map(|value| {
            let marker = value.as_str()?;
            super::LspServerConfig::is_checkout_relative_marker(marker).then(|| marker.to_owned())
        })
        .collect::<Option<Vec<_>>>()?;
    (!markers.is_empty()).then_some(markers)
}

fn is_overridden_embedded_set(key: &str, overridden: &BTreeSet<String>) -> bool {
    key.split_once('~')
        .is_some_and(|(workflow, _)| overridden.contains(workflow))
}

fn is_team_seat_key(bare: &str, team: &str) -> bool {
    bare.split_once('.')
        .is_some_and(|(prefix, role)| prefix == team && !role.is_empty())
}

pub(crate) fn is_seat_key_of(profile: &str, team: &str) -> bool {
    match super::split_profile_key(profile) {
        super::ProfileKey::Repo(bare) | super::ProfileKey::Machine(bare) => {
            is_team_seat_key(bare, team)
        }
        super::ProfileKey::Workflow { .. } => false,
    }
}

pub fn load(machine: &MachineConfig, project_root: &Path) -> Result<LaunchAgents> {
    load_with_roots(machine, project_root, &crate::disk::paths::rimz_home())
}

pub(crate) fn load_seat_tables(
    machine: &MachineConfig,
    project_root: Option<&Path>,
) -> LaunchAgents {
    project_root
        .and_then(|root| load(machine, root).ok())
        .unwrap_or_else(|| LaunchAgents::from_machine(machine))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TeamLeaderSeat {
    Role(String),
    Ordinal { label: String, index: usize },
}

impl TeamLeaderSeat {
    pub(crate) fn matches_member(&self, role: Option<&str>, launch_ordinal: Option<u32>) -> bool {
        match self {
            Self::Role(expected) => role == Some(expected.as_str()),
            Self::Ordinal { index, .. } => {
                launch_ordinal.is_some_and(|ordinal| usize::try_from(ordinal) == Ok(*index))
            }
        }
    }
}

pub(crate) struct LoadedTeam {
    name: String,
    pub team: super::Team,
    profiles: ProfilesConfig,
    commands: CommandsConfig,
}

impl LoadedTeam {
    pub(crate) fn leader_seat(&self) -> agents_spec::Result<Option<TeamLeaderSeat>> {
        let Some(leader) = self.team.leader.as_deref() else {
            return Ok(None);
        };
        if !self.team.roles.is_empty() {
            return Ok(Some(TeamLeaderSeat::Role(leader.to_owned())));
        }
        let teams = TeamsConfig(BTreeMap::from([(self.name.clone(), self.team.clone())]));
        let layout = agents_spec::resolve_team(&self.name, &teams, &self.profiles, &self.commands)?;
        let index = agents_spec::prompt_leader(&layout)?;
        Ok(Some(TeamLeaderSeat::Ordinal {
            label: leader.to_owned(),
            index,
        }))
    }
}

pub(crate) fn load_effective_team<'a>(
    machine: &MachineConfig,
    project_root: Option<&Path>,
    name: &str,
    member_profiles: impl IntoIterator<Item = Option<&'a str>>,
) -> Result<Option<LoadedTeam>> {
    load_effective_team_with_roots(
        machine,
        project_root,
        &crate::disk::paths::rimz_home(),
        name,
        member_profiles,
    )
}

fn load_effective_team_with_roots<'a>(
    machine: &MachineConfig,
    project_root: Option<&Path>,
    config_root: &Path,
    name: &str,
    member_profiles: impl IntoIterator<Item = Option<&'a str>>,
) -> Result<Option<LoadedTeam>> {
    if let Some(root) = project_root {
        let effective = load_with_roots(machine, root, config_root)?;
        let teams = effective.teams_for_cohort(Some(name), member_profiles);
        if let Some(team) = effective.cohort_team(name, teams, &machine.agents.commands)? {
            return Ok(Some(LoadedTeam {
                name: name.to_owned(),
                team: team.clone(),
                profiles: effective.profiles,
                commands: machine.agents.commands.clone(),
            }));
        }
        return Ok(None);
    }
    if let Some(team) = machine.agents.teams.0.get(name) {
        return Ok(Some(LoadedTeam {
            name: name.to_owned(),
            team: team.clone(),
            profiles: machine.agents.profiles.clone(),
            commands: machine.agents.commands.clone(),
        }));
    }
    if machine.notices.failed_teams.contains(name)
        && let Some(detail) = machine.definition_failure_for(name)
    {
        return Err(EffectiveConfigErr::FailedDefinition(detail));
    }
    Ok(None)
}

pub(crate) fn load_team_leader_seat<'a>(
    machine: &MachineConfig,
    project_root: Option<&Path>,
    name: &str,
    member_profiles: impl IntoIterator<Item = Option<&'a str>>,
) -> std::result::Result<Option<TeamLeaderSeat>, String> {
    load_team_leader_seat_with_roots(
        machine,
        project_root,
        &crate::disk::paths::rimz_home(),
        name,
        member_profiles,
    )
}

fn load_team_leader_seat_with_roots<'a>(
    machine: &MachineConfig,
    project_root: Option<&Path>,
    config_root: &Path,
    name: &str,
    member_profiles: impl IntoIterator<Item = Option<&'a str>>,
) -> std::result::Result<Option<TeamLeaderSeat>, String> {
    let Some(loaded) =
        load_effective_team_with_roots(machine, project_root, config_root, name, member_profiles)
            .map_err(|err| err.to_string())?
    else {
        return Ok(None);
    };
    let seat = loaded
        .leader_seat()
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "declares no `leader`".to_owned())?;
    Ok(Some(seat))
}

pub fn load_with_roots(
    machine: &MachineConfig,
    project_root: &Path,
    config_root: &Path,
) -> Result<LaunchAgents> {
    let snapshot = trust::project_snapshot_with_roots(project_root, config_root)?;
    load_with_snapshot(machine, project_root, config_root, snapshot)
}

fn load_with_snapshot(
    machine: &MachineConfig,
    project_root: &Path,
    config_root: &Path,
    snapshot: trust::RepoTrustSnapshot,
) -> Result<LaunchAgents> {
    let machine_config = machine;
    let mut failed_definitions = machine.failed_definition_details();
    let machine_failed_teams: BTreeMap<String, String> = machine
        .notices
        .failed_teams
        .iter()
        .filter_map(|name| Some((name.clone(), failed_definitions.get(name)?.clone())))
        .collect();
    let mut failed_trees = machine.notices.failed_trees.clone();
    let set_failure = machine.unattributed_definition_failure();
    let machine_subagent_profiles = &machine.subagents.profiles;
    let mut lsp_servers = machine.lsp.servers.clone();
    let machine = &machine.agents;

    let config_path = project_root.join(PROJECT_CONFIG_REL);

    let mut held_items: BTreeMap<ItemId, HeldItemRefusal> = BTreeMap::new();
    let mut held_workflows: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    let mut held_lsp_servers: BTreeMap<String, HeldItemRefusal> = BTreeMap::new();
    for (id, status) in &snapshot.items {
        let RepoItemStatus::Held(refusal) = status else {
            continue;
        };
        held_items.insert(id.clone(), refusal.clone());
        match id.kind {
            ItemKind::Workflow => {
                held_workflows.insert(id.name.clone(), refusal.clone());
            }
            ItemKind::Lsp => {
                held_lsp_servers.insert(id.name.clone(), refusal.clone());
            }
            _ => {}
        }
    }

    let mut granted_workflows: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (name, dir) in snapshot.workflow_folders {
        let id = ItemId::new(ItemKind::Workflow, &name);
        if matches!(snapshot.items.get(&id), Some(RepoItemStatus::Granted)) {
            granted_workflows.insert(name, dir);
        }
    }

    let mut claimed_repo_workflows: BTreeSet<String> = granted_workflows.keys().cloned().collect();
    claimed_repo_workflows.extend(held_workflows.keys().cloned());
    claimed_repo_workflows.extend(snapshot.refused_workflows.keys().cloned());

    let mut profiles = machine.profiles.clone();
    let mut subagent_profiles = machine_subagent_profiles.clone();
    if !claimed_repo_workflows.is_empty() {
        profiles
            .0
            .retain(|key, _| !is_overridden_embedded_set(key, &claimed_repo_workflows));
        subagent_profiles
            .0
            .retain(|key, _| !is_overridden_embedded_set(key, &claimed_repo_workflows));
        failed_definitions
            .retain(|key, _| !is_overridden_embedded_set(key, &claimed_repo_workflows));
        failed_trees.retain(|key, _| !is_overridden_embedded_set(key, &claimed_repo_workflows));
    }

    let mut held_lsp_root_markers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut old_toml_agents = BTreeSet::new();
    let mut old_toml_subagents = BTreeSet::new();
    let mut old_toml_teams = BTreeSet::new();
    if let Some(repo_value) = snapshot.config_doc.as_ref() {
        if let Some(servers) = repo_value
            .get("lsp")
            .and_then(|lsp| lsp.get("servers"))
            .and_then(toml::Value::as_table)
        {
            for (name, row_value) in servers {
                let id = ItemId::new(ItemKind::Lsp, name);
                if matches!(snapshot.items.get(&id), Some(RepoItemStatus::Granted)) {
                    match row_value.clone().try_into::<super::LspServerConfig>() {
                        Ok(server) => {
                            lsp_servers.insert(name.clone(), server);
                        }
                        Err(source) => {
                            let refusal = HeldItemRefusal::direct(
                                id.clone(),
                                ItemState::Unreadable,
                                Some(format!(
                                    "invalid [lsp.servers.{name}] in {}: {}",
                                    config_path.display(),
                                    source.message()
                                )),
                                Some(project_root.to_path_buf()),
                            );
                            held_items.insert(id, refusal.clone());
                            held_lsp_servers.insert(name.clone(), refusal);
                            if let Some(markers) = safe_root_markers(row_value) {
                                held_lsp_root_markers.insert(name.clone(), markers);
                            }
                        }
                    }
                } else if held_lsp_servers.contains_key(name)
                    && let Some(markers) = safe_root_markers(row_value)
                {
                    held_lsp_root_markers.insert(name.clone(), markers);
                }
            }
        }
        old_toml_agents = profile_names(repo_value, ProfileScope::Agents);
        old_toml_subagents = profile_names(repo_value, ProfileScope::Subagents);
        old_toml_teams = team_names(repo_value);
    }

    let lsp_config_unreadable = snapshot.unreadable_scopes.get(&ItemKind::Lsp).cloned();

    let resolved = super::definitions::resolve_repo_definitions(
        super::definitions::RepoDefinitionsInput {
            project_root,
            config_root,
            config_path: &config_path,
            contexts: &machine_config.definition_contexts,
            machine_subagent_profiles,
            commands: &machine.commands,
            old_toml_agents: &old_toml_agents,
            old_toml_subagents: &old_toml_subagents,
            old_toml_teams: &old_toml_teams,
            repo_items: &snapshot.items,
            unreadable_granted_names: &snapshot.unreadable_granted_names,
        },
        |name| failed_definitions.get(name).cloned(),
    );

    let mut repo_sources = AgentSpecSources::default();
    for (name, entry) in resolved.agents {
        repo_sources.agent_profiles.insert(
            name.clone(),
            ProfileSource {
                path: entry.path,
                origin: entry.origin,
            },
        );
        profiles.0.insert(name, entry.profile);
    }
    let mut project_subagents_resolved = BTreeSet::new();
    for (name, entry) in resolved.subagents {
        repo_sources.subagent_profiles.insert(
            name.clone(),
            ProfileSource {
                path: entry.path,
                origin: entry.origin,
            },
        );
        project_subagents_resolved.insert(name.clone());
        subagent_profiles.0.insert(name, entry.profile);
    }
    repo_sources.teams = resolved.team_sources;

    let mut teams = machine.teams.clone();
    let machine_teams = machine.teams.clone();
    let repo_teams = TeamsConfig(resolved.teams);
    for (name, team) in &repo_teams.0 {
        teams.0.insert(name.clone(), team.clone());
    }
    let repo_failed_teams = resolved.failed_teams;
    let held_teams = resolved.held_teams;
    for name in repo_failed_teams.keys().chain(held_teams.keys()) {
        teams.0.remove(name);
    }

    let mut failed_agents = resolved.failed_agents;
    let mut failed_subagents = resolved.failed_subagents;
    let mut held_agents = resolved.held_agents;
    let mut held_subagents = resolved.held_subagents;
    held_items.extend(resolved.held_items);
    profiles.set_failed_rows(failed_agents.clone());
    subagent_profiles.set_failed_rows(failed_subagents.clone());
    let project_definition_errors = resolved.errors;

    let mut repo_workflow_failures = BTreeMap::new();
    let mut repo_workflow_definition_errors = Vec::new();
    if !granted_workflows.is_empty() {
        let repo_embedded = super::definitions::resolve_repo_workflows(
            super::definitions::RepoWorkflowsInput {
                project_root,
                contexts: &machine_config.definition_contexts,
                project_agents: resolved.agents_tree,
                project_subagents_tree: resolved.subagents_tree,
                project_subagents: &project_subagents_resolved,
                project_failed_subagents: &failed_subagents,
                project_held_agents: &held_agents,
                project_held_subagents: &held_subagents,
                held_traits: &resolved.held_traits,
                repo_first_traits: &resolved.repo_first_traits,
                workflows: &granted_workflows,
            },
            |name| {
                failed_agents
                    .get(name)
                    .or_else(|| failed_subagents.get(name))
                    .or_else(|| failed_definitions.get(name))
                    .cloned()
            },
        );
        for (name, entry) in repo_embedded.agents {
            repo_sources.agent_profiles.insert(
                name.clone(),
                ProfileSource {
                    path: entry.path,
                    origin: entry.origin,
                },
            );
            profiles.0.insert(name, entry.profile);
        }
        for (name, entry) in repo_embedded.subagents {
            repo_sources.subagent_profiles.insert(
                name.clone(),
                ProfileSource {
                    path: entry.path,
                    origin: entry.origin,
                },
            );
            subagent_profiles.0.insert(name, entry.profile);
        }
        failed_agents.extend(repo_embedded.failed_agents);
        failed_subagents.extend(repo_embedded.failed_subagents);
        held_agents.extend(repo_embedded.held_agents);
        held_subagents.extend(repo_embedded.held_subagents);
        profiles.set_failed_rows(failed_agents);
        subagent_profiles.set_failed_rows(failed_subagents);
        repo_workflow_failures = repo_embedded.workflow_failures;
        repo_workflow_definition_errors = repo_embedded.errors;
    }

    Ok(LaunchAgents {
        env_reminder: machine.env_reminder,
        runtime_env: machine.runtime_env,
        allow_routine_rimz: machine.allow_routine_rimz,
        lsp_servers,
        held_lsp_servers,
        held_lsp_root_markers,
        lsp_config_unreadable,
        profiles,
        subagent_profiles,
        teams,
        machine_teams,
        repo_teams,
        failed_definitions,
        failed_trees,
        failed_teams: machine_failed_teams,
        repo_failed_teams,
        held_agents,
        held_subagents,
        held_teams,
        held_workflows,
        held_items,
        claimed_repo_workflows,
        project_definition_errors,
        repo_workflow_definition_errors,
        unreadable_repo_files: snapshot.unreadable_files,
        set_failure,
        repo_sources,
        repo_workflow_failures,
    })
}

fn unreadable_project_tasks(
    project_root: &Path,
    config_path: &Path,
    statuses: &BTreeMap<ItemId, trust::RepoItemStatus>,
) -> ProjectTasks {
    let mut tasks = Tasks::default();
    let mut held = BTreeMap::new();
    for (id, status) in statuses {
        if id.kind == ItemKind::Task
            && let trust::RepoItemStatus::Held(refusal) = status
        {
            tasks.0.insert(
                id.name.clone(),
                super::TaskEntry {
                    root: project_root.to_path_buf(),
                    ..super::TaskEntry::default()
                },
            );
            held.insert(id.name.clone(), refusal.clone());
        }
    }
    ProjectTasks {
        tasks,
        held,
        config_path: config_path.to_path_buf(),
        source_unavailable: true,
    }
}

pub fn project_tasks(project_root: &Path, config_root: &Path) -> Result<Option<ProjectTasks>> {
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return Ok(None);
    }
    let config_path = project_root.join(PROJECT_CONFIG_REL);
    let Some(task_trust) = trust::project_task_statuses_with_roots(project_root, config_root)?
    else {
        return Ok(None);
    };
    if task_trust.unreadable_scope.is_some() {
        return Ok(Some(unreadable_project_tasks(
            project_root,
            &config_path,
            &task_trust.statuses,
        )));
    }
    let Some(config_doc) = task_trust.config_doc.as_ref() else {
        return Ok(Some(unreadable_project_tasks(
            project_root,
            &config_path,
            &task_trust.statuses,
        )));
    };
    let Some(mut project) = project_tasks_from_value(project_root, &config_path, config_doc)?
    else {
        return Ok(None);
    };
    let mut launch_targets = Vec::new();
    for (name, entry) in &project.tasks.0 {
        let task_id = ItemId::new(ItemKind::Task, name);
        match task_trust.statuses.get(&task_id) {
            Some(RepoItemStatus::Granted) => {
                if entry.refused.is_none()
                    && let Some(kind) = entry.kind
                    && let Some(target) =
                        entry.target.as_deref().filter(|target| !target.is_empty())
                    && matches!(
                        kind,
                        super::LaunchKind::Workflow
                            | super::LaunchKind::Team
                            | super::LaunchKind::Agent
                    )
                    && !(kind == super::LaunchKind::Agent && target == "resume")
                {
                    let scope = ProfileScope::for_agent_task_args(&entry.args);
                    launch_targets.push((name.clone(), kind, target.to_owned(), scope));
                }
            }
            Some(RepoItemStatus::Held(refusal)) => {
                project.held.insert(name.clone(), refusal.clone());
            }
            None => {
                let refusal = match &task_trust.unreadable_scope {
                    Some(reason) => HeldItemRefusal::direct(
                        task_id,
                        ItemState::Unreadable,
                        Some(reason.clone()),
                        Some(project_root.to_path_buf()),
                    ),
                    None => HeldItemRefusal::direct(
                        task_id,
                        ItemState::New,
                        None,
                        Some(project_root.to_path_buf()),
                    ),
                };
                project.held.insert(name.clone(), refusal);
            }
        }
    }
    if !launch_targets.is_empty() {
        let machine = MachineConfig::load_lenient_from_root(config_root);
        let launch = load_with_roots(&machine, project_root, config_root)?;
        for (name, kind, target, scope) in launch_targets {
            let task_id = ItemId::new(ItemKind::Task, &name);
            let check = match kind {
                super::LaunchKind::Workflow => {
                    launch.check_workflow_runnable(&target, Some(&task_id))
                }
                super::LaunchKind::Team => {
                    let team = target.split_once('#').map_or(target.as_str(), |(t, _)| t);
                    launch.check_team_runnable(team, &machine.agents.commands, Some(&task_id))
                }
                super::LaunchKind::Agent => launch.check_target_runnable(
                    scope,
                    &target,
                    &machine.agents.commands,
                    Some(&task_id),
                ),
                super::LaunchKind::Shell => Ok(()),
            };
            if let Err(EffectiveConfigErr::Held(refusal)) = check {
                project.held.insert(name, refusal);
            }
        }
    }
    Ok(Some(project))
}

pub fn project_task_failures(project_root: &Path, config_root: &Path) -> ProjectTaskFailures {
    let config_path = project_root.join(PROJECT_CONFIG_REL);
    let parsed = trust::project_config_value_with_roots(project_root, config_root)
        .map_err(EffectiveConfigErr::from)
        .and_then(|value| match value {
            Some(doc) => project_tasks_from_value(project_root, &config_path, &doc),
            None => Ok(None),
        });
    match parsed {
        Ok(Some(project)) => ProjectTaskFailures {
            config_path: project.config_path,
            load_error: None,
            refused_rows: project
                .tasks
                .0
                .into_iter()
                .filter_map(|(name, entry)| {
                    entry
                        .refused
                        .map(|refused| (name, crate::packs::one_line(&refused.detail)))
                })
                .collect(),
        },
        Ok(None) => ProjectTaskFailures {
            config_path,
            load_error: None,
            refused_rows: BTreeMap::new(),
        },
        Err(error) => {
            let detail = error
                .diagnosis()
                .map(|diagnosis| crate::packs::one_line(&diagnosis.summary()))
                .unwrap_or_else(|| crate::packs::one_line(&error.to_string()));
            ProjectTaskFailures {
                config_path,
                load_error: Some(detail),
                refused_rows: BTreeMap::new(),
            }
        }
    }
}

pub(crate) fn project_tasks_from_value(
    project_root: &Path,
    config_path: &Path,
    value: &toml::Value,
) -> Result<Option<ProjectTasks>> {
    let Some(tasks_value) = value.get("tasks") else {
        return Ok(None);
    };
    let Some(tasks_table) = tasks_value.as_table() else {
        return Err(EffectiveConfigErr::Parse {
            path: config_path.to_path_buf(),
            diagnosis: Box::new(ConfigFileDiagnosis::spanless(
                config_path,
                "invalid type for `tasks`: expected a table",
            )),
        });
    };
    let mut tasks = Tasks::default();
    for (name, row_value) in tasks_table {
        let entry = decode_project_task(project_root, name, row_value);
        tasks.0.insert(name.clone(), entry);
    }
    Ok(Some(ProjectTasks {
        tasks,
        held: BTreeMap::new(),
        config_path: config_path.to_path_buf(),
        source_unavailable: false,
    }))
}

fn decode_project_task(
    project_root: &Path,
    name: &str,
    row_value: &toml::Value,
) -> super::TaskEntry {
    let raw = serde_json::to_value(row_value).unwrap_or(serde_json::Value::Null);
    let refuse = |detail: String| super::TaskEntry {
        root: project_root.to_path_buf(),
        refused: Some(super::RefusedRow {
            raw: raw.clone(),
            detail,
        }),
        ..super::TaskEntry::default()
    };
    if let Err(err) = crate::harness::name::validate_name(name) {
        return refuse(ScheduleErr::from(err).to_string());
    }
    let mut entry = match deserialize_project_task_entry(row_value) {
        Ok(entry) => entry,
        Err(detail) => return refuse(detail),
    };
    entry.root = project_root.to_path_buf();
    if let Some(refused) = entry.refused.as_mut() {
        refused.raw = raw;
        return entry;
    }
    if !schedule::repeats(&entry) {
        return refuse(format!(
            "task `{name}` must repeat: a repository cannot delete its own one-shot row; set \
             `cron`, or `repeat = true` beside `when`"
        ));
    }
    if let Some(detail) = schedule::TaskShape::compile(name, &entry).project_refusal_detail() {
        return refuse(detail);
    }
    entry
}

pub(super) fn deserialize_project_task_entry(
    row_value: &toml::Value,
) -> std::result::Result<super::TaskEntry, String> {
    strip_project_task_state_fields(row_value)
        .try_into::<super::TaskEntry>()
        .map_err(|err| err.message().to_owned())
}

fn strip_project_task_state_fields(row: &toml::Value) -> toml::Value {
    let mut cleaned = row.clone();
    if let Some(table) = cleaned.as_table_mut() {
        for &(field, _) in super::project_file::PROJECT_TASK_STATE_FIELDS {
            table.remove(field);
        }
    }
    cleaned
}

impl LaunchAgents {
    pub fn definition_failure_for(&self, name: &str) -> Option<String> {
        self.repo_failed_teams
            .get(name)
            .or_else(|| self.failed_teams.get(name))
            .or_else(|| self.profiles.failed_rows().get(name))
            .or_else(|| self.subagent_profiles.failed_rows().get(name))
            .or_else(|| self.failed_definitions.get(name))
            .cloned()
    }

    pub fn has_profile_failure(&self, name: &str) -> bool {
        self.profiles.failed_rows().contains_key(name)
            || self.subagent_profiles.failed_rows().contains_key(name)
            || self.failed_definitions.contains_key(name)
            || self.held_agents.contains_key(name)
            || self.held_subagents.contains_key(name)
    }

    pub fn team_source(&self, name: &str) -> Option<&Path> {
        self.repo_sources.teams.get(name).map(PathBuf::as_path)
    }

    pub fn held_item(&self, item: &ItemId) -> Option<&HeldItemRefusal> {
        self.held_items.get(item)
    }

    pub(crate) fn held_workflow(&self, name: &str) -> Option<&HeldItemRefusal> {
        let lookup = installed_workflow_name(Path::new(name)).unwrap_or(name);
        self.held_workflows.get(lookup)
    }

    fn check_workflow_runnable(&self, name: &str, requester: Option<&ItemId>) -> Result<()> {
        let Some(refusal) = self.held_workflow(name) else {
            return Ok(());
        };
        Err(EffectiveConfigErr::Held(match requester {
            Some(req) => refusal.for_requester(req.clone()),
            None => refusal.clone(),
        }))
    }

    pub fn check_team_runnable(
        &self,
        name: &str,
        commands: &CommandsConfig,
        requester: Option<&ItemId>,
    ) -> Result<()> {
        let trimmed = name.trim();
        let bare = super::split_repo_profile(trimmed).unwrap_or(trimmed);
        let team = bare.split_once('.').map_or(bare, |(team, _)| team);
        if commands.0.contains_key(team) {
            return Ok(());
        }
        let Some(refusal) = self.held_teams.get(team) else {
            return Ok(());
        };
        Err(EffectiveConfigErr::Held(match requester {
            Some(req) => refusal.for_requester(req.clone()),
            None => refusal.clone(),
        }))
    }

    fn check_target_runnable(
        &self,
        scope: ProfileScope,
        spec: &str,
        commands: &CommandsConfig,
        requester: Option<&ItemId>,
    ) -> Result<()> {
        let Some(refusal) = self.first_held_in_spec(scope, spec, commands) else {
            return Ok(());
        };
        Err(EffectiveConfigErr::Held(match requester {
            Some(req) => refusal.for_requester(req.clone()),
            None => refusal.clone(),
        }))
    }

    fn from_machine(machine: &MachineConfig) -> Self {
        Self {
            env_reminder: machine.agents.env_reminder,
            runtime_env: machine.agents.runtime_env,
            allow_routine_rimz: machine.agents.allow_routine_rimz,
            lsp_servers: machine.lsp.servers.clone(),
            held_lsp_servers: BTreeMap::new(),
            held_lsp_root_markers: BTreeMap::new(),
            lsp_config_unreadable: None,
            profiles: machine.agents.profiles.clone(),
            subagent_profiles: machine.subagents.profiles.clone(),
            teams: machine.agents.teams.clone(),
            machine_teams: machine.agents.teams.clone(),
            repo_teams: TeamsConfig::default(),
            failed_definitions: BTreeMap::new(),
            failed_trees: BTreeMap::new(),
            failed_teams: BTreeMap::new(),
            repo_failed_teams: BTreeMap::new(),
            held_agents: BTreeMap::new(),
            held_subagents: BTreeMap::new(),
            held_teams: BTreeMap::new(),
            held_workflows: BTreeMap::new(),
            held_items: BTreeMap::new(),
            claimed_repo_workflows: BTreeSet::new(),
            project_definition_errors: Vec::new(),
            repo_workflow_definition_errors: Vec::new(),
            unreadable_repo_files: Vec::new(),
            set_failure: None,
            repo_sources: AgentSpecSources::default(),
            repo_workflow_failures: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_test_teams(teams: TeamsConfig) -> Self {
        let mut machine = MachineConfig::default();
        machine.agents.teams = teams;
        Self::from_machine(&machine)
    }

    pub fn teams_for_cohort<'a>(
        &self,
        team: Option<&str>,
        profiles: impl IntoIterator<Item = Option<&'a str>>,
    ) -> &TeamsConfig {
        let Some(team_name) = team.filter(|team| !team.is_empty()) else {
            return &self.teams;
        };
        let mut saw_member = false;
        let mut saw_home_seat = false;
        let mut saw_repo_profile = false;
        for profile in profiles {
            saw_member = true;
            let Some(profile) = profile else {
                continue;
            };
            match super::split_profile_key(profile) {
                super::ProfileKey::Repo(bare) if is_team_seat_key(bare, team_name) => {
                    return &self.repo_teams;
                }
                super::ProfileKey::Machine(bare) if is_team_seat_key(bare, team_name) => {
                    saw_home_seat = true;
                }
                super::ProfileKey::Repo(_) => {
                    saw_repo_profile = true;
                }
                super::ProfileKey::Machine(_) | super::ProfileKey::Workflow { .. } => {}
            }
        }
        if saw_home_seat
            || (saw_member
                && !saw_repo_profile
                && self
                    .machine_teams
                    .0
                    .get(team_name)
                    .is_some_and(|team| team.roles.is_empty()))
        {
            &self.machine_teams
        } else if saw_repo_profile && self.repo_claims_team(team_name) {
            &self.repo_teams
        } else {
            &self.teams
        }
    }

    pub fn teams_for_agent<'a>(
        &self,
        agent: &crate::agents::AgentState,
        peers: impl IntoIterator<Item = &'a crate::agents::AgentState>,
    ) -> &TeamsConfig {
        let Some(team) = agent.team.as_deref().filter(|team| !team.is_empty()) else {
            return &self.teams;
        };
        if agent
            .profile
            .as_deref()
            .is_some_and(|profile| is_seat_key_of(profile, team))
        {
            return self.teams_for_cohort(Some(team), [agent.profile.as_deref()]);
        }
        let instance = agent.team_instance();
        let peer_profiles = peers
            .into_iter()
            .filter(|peer| {
                peer.team_instance() == instance
                    && if agent.ended_at.is_none() {
                        peer.ended_at.is_none()
                    } else if agent.launch_group.is_some() {
                        peer.launch_group == agent.launch_group
                    } else {
                        true
                    }
            })
            .map(|peer| peer.profile.as_deref());
        self.teams_for_cohort(
            Some(team),
            std::iter::once(agent.profile.as_deref()).chain(peer_profiles),
        )
    }

    pub fn project_definition_errors(&self) -> &[super::definitions::DefinitionErr] {
        &self.project_definition_errors
    }

    pub fn repo_workflow_definition_errors(&self) -> &[super::definitions::DefinitionErr] {
        &self.repo_workflow_definition_errors
    }

    pub(crate) fn unreadable_repo_files(&self) -> &[trust::UnreadableRepoFile] {
        &self.unreadable_repo_files
    }

    pub(super) fn repo_claims_team(&self, team: &str) -> bool {
        self.repo_teams.0.contains_key(team)
            || self.repo_failed_teams.contains_key(team)
            || self.held_teams.contains_key(team)
    }

    pub fn is_repo_workflow(&self, workflow: &str) -> bool {
        self.repo_workflow_failures.contains_key(workflow)
    }

    pub(crate) fn repo_claims_workflow(&self, workflow: &str) -> bool {
        self.claimed_repo_workflows.contains(workflow)
    }

    pub fn workflow_embedded_failures(&self, workflow: &str) -> &[String] {
        self.repo_workflow_failures
            .get(workflow)
            .map_or(&[], Vec::as_slice)
    }

    pub fn workflow_embedded_held(&self, workflow: &str) -> Vec<&HeldItemRefusal> {
        let mut refusals = Vec::new();
        for (key, refusal) in self.held_agents.iter().chain(self.held_subagents.iter()) {
            if super::split_embedded_profile(key).is_some_and(|(owner, _)| owner == workflow)
                && !refusals.contains(&refusal)
            {
                refusals.push(refusal);
            }
        }
        refusals
    }

    pub(crate) fn machine_failed_definitions(&self) -> BTreeMap<String, String> {
        let mut map = self.failed_definitions.clone();
        map.extend(self.failed_teams.clone());
        map
    }

    pub fn block_set_failure(&self) -> Result<()> {
        match &self.set_failure {
            Some(detail) => Err(EffectiveConfigErr::FailedDefinition(detail.clone())),
            None => Ok(()),
        }
    }

    pub(crate) fn block_failed_team_with_repo(&self, spec: &str, include_repo: bool) -> Result<()> {
        fn lookup<'a>(table: &'a BTreeMap<String, String>, target: &str) -> Option<&'a String> {
            table
                .get(target)
                .or_else(|| target.split_once('.').and_then(|(team, _)| table.get(team)))
        }
        let spec = spec.trim();
        if let Some(bare) = super::split_repo_profile(spec) {
            if let Some(detail) = lookup(&self.repo_failed_teams, bare) {
                return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
            }
            return Ok(());
        }
        if include_repo {
            if let Some(detail) = lookup(&self.repo_failed_teams, spec) {
                return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
            }
            let team_name = spec.split_once('.').map_or(spec, |(team, _)| team);
            if self
                .teams
                .0
                .get(team_name)
                .is_some_and(super::Team::is_repo)
            {
                return Ok(());
            }
        }
        if let Some(detail) = lookup(&self.failed_teams, spec) {
            return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
        }
        Ok(())
    }

    pub(crate) fn block_failed_profile(
        &self,
        name: &str,
        target_kind: Option<&str>,
        scope: ProfileScope,
    ) -> Result<()> {
        let profiles = self.profiles_for(scope);
        let name = name.trim();
        if let Some(detail) = profiles.failed(name) {
            return Err(EffectiveConfigErr::FailedDefinition(detail.to_owned()));
        }
        self.block_failed_team_with_repo(name, false)?;
        if !profiles.0.contains_key(name) {
            if let Some(detail) = self.machine_failure(scope, name).or_else(|| {
                name.split_once('.')
                    .and_then(|(team, _)| self.failed_definitions.get(team))
            }) {
                return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
            }
            if let Some(kind) = crate::agents::find_runtime(name)
                .map(crate::agents::Runtime::kind)
                .filter(|kind| !profiles.0.contains_key(*kind))
                && let Some(detail) = self.failed_definitions.get(kind)
            {
                return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
            }
            return Ok(());
        }
        let resolved_kind = match target_kind {
            Some(kind) => match agents_spec::resolve_profile_on_kind(name, kind, profiles) {
                Ok(profile) => Some(profile.kind.to_string()),
                Err(LayoutErr::CannotRun { kind, .. }) => Some(kind),
                Err(_) => None,
            },
            None => agents_spec::resolve_profile(name, profiles)
                .ok()
                .map(|profile| profile.kind.to_string()),
        };
        if let Some(resolved_kind) = resolved_kind
            && !profiles.0.contains_key(resolved_kind.as_str())
            && let Some(detail) = self.failed_definitions.get(resolved_kind.as_str())
        {
            return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
        }
        Ok(())
    }

    pub(crate) fn block_failed_harness_base(
        &self,
        scope: ProfileScope,
        harness: crate::agents::Runtime,
    ) -> Result<()> {
        let name = harness.name();
        let own = self.profiles_for(scope);
        if let Some(detail) = own.failed(name) {
            return Err(EffectiveConfigErr::FailedDefinition(detail.to_owned()));
        }
        let scope = if own.0.contains_key(own.key(name)) {
            scope
        } else if scope == ProfileScope::Subagents {
            if let Some(detail) = self.profiles.failed(name) {
                return Err(EffectiveConfigErr::FailedDefinition(detail.to_owned()));
            }
            if self.profiles.0.contains_key(self.profiles.key(name)) {
                ProfileScope::Agents
            } else {
                scope
            }
        } else {
            scope
        };
        self.block_failed_profile(name, None, scope)
    }

    pub fn block_failed_launch(
        &self,
        kind: &crate::ids::AgentKind,
        profile: Option<&str>,
        record: Option<&crate::agents::LaunchRecord>,
        scope: ProfileScope,
    ) -> Result<()> {
        if let Some(name) = profile {
            self.block_held_recorded_profile(name, scope)?;
        }
        let (table_scope, profiles) =
            scope.resolve_launch(profile, &self.profiles, &self.subagent_profiles);
        if let Some(name) = profile.or_else(|| record.map(|_| kind.as_str())) {
            self.block_failed_profile(name, Some(kind.as_str()), table_scope)?;
        }
        let kind_name = kind.as_str();
        let profile_valid_on_kind = profile.is_some_and(|name| {
            profiles
                .0
                .get(profiles.key(name))
                .is_some_and(|row| row.agent == kind_name)
        });
        if (profile.is_some() || record.is_some())
            && !profile_valid_on_kind
            && let Some(detail) = profiles
                .failed(kind_name)
                .or_else(|| self.profiles.failed(kind_name))
                .or_else(|| {
                    (!profiles.0.contains_key(kind_name)
                        && !self.profiles.0.contains_key(kind_name))
                    .then(|| {
                        self.machine_failure(ProfileScope::Agents, kind_name)
                            .map(String::as_str)
                    })
                    .flatten()
                })
        {
            return Err(EffectiveConfigErr::FailedDefinition(detail.to_owned()));
        }
        Ok(())
    }

    pub fn block_failed_reference(&self, scope: ProfileScope, spec: Option<&str>) -> Result<()> {
        self.block_failed_reference_with_repo(scope, spec, true)
    }

    pub(crate) fn block_failed_reference_with_repo(
        &self,
        scope: ProfileScope,
        spec: Option<&str>,
        include_repo: bool,
    ) -> Result<()> {
        let spec = spec.map(str::trim).filter(|spec| !spec.is_empty());
        let spec_cell = spec.and_then(|spec| spec.split_once(':').map(|(cell, _)| cell));
        let spec_fast = spec_cell
            .or(spec)
            .and_then(|name| name.strip_suffix("-fast"))
            .filter(|base| !base.is_empty());
        if let Some(spec) = spec {
            self.block_failed_team_with_repo(spec, include_repo)?;
        }
        for name in [spec, spec_cell, spec_fast].into_iter().flatten() {
            self.block_failed_row(name, scope, include_repo)?;
        }
        if let Some(team) = spec.and_then(|spec| spec.split_once('.').map(|(team, _)| team))
            && !(include_repo && self.teams.0.get(team).is_some_and(super::Team::is_repo))
            && let Some(detail) = self.failed_definitions.get(team)
        {
            return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
        }
        Ok(())
    }

    fn block_failed_row(&self, name: &str, scope: ProfileScope, include_repo: bool) -> Result<()> {
        let bare = matches!(
            super::split_profile_key(name),
            super::ProfileKey::Machine(_)
        );
        let repo_key = (include_repo && bare).then(|| super::repo_profile_key(name));
        let table = self.profiles_for(scope);
        if let Some(key) = repo_key.as_deref() {
            if let Some(detail) = table.failed(key) {
                return Err(EffectiveConfigErr::FailedDefinition(detail.to_owned()));
            }
            if table.0.contains_key(key) {
                return Ok(());
            }
        }
        if let Some(detail) = table.failed(name) {
            return Err(EffectiveConfigErr::FailedDefinition(detail.to_owned()));
        }
        if table.0.contains_key(table.key(name)) {
            return Ok(());
        }
        if let Some(detail) = self.machine_failure(scope, name) {
            return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
        }
        let teams = if include_repo {
            &self.teams
        } else {
            &self.machine_teams
        };
        if teams.0.contains_key(name) || teams.role_spec(name).is_some() {
            return Ok(());
        }
        let other = scope.other();
        let other_table = self.profiles_for(other);
        if let Some(key) = repo_key.as_deref() {
            if other_table.0.contains_key(key) {
                return Ok(());
            }
            if let Some(detail) = other_table.failed(key) {
                return Err(EffectiveConfigErr::FailedDefinition(detail.to_owned()));
            }
        }
        if other_table.0.contains_key(other_table.key(name)) {
            return Ok(());
        }
        match other_table
            .failed_rows()
            .get(name)
            .map(String::as_str)
            .or_else(|| self.machine_failure(other, name).map(String::as_str))
        {
            Some(detail) => Err(EffectiveConfigErr::FailedDefinition(detail.to_owned())),
            None => Ok(()),
        }
    }

    fn machine_failure(&self, scope: ProfileScope, name: &str) -> Option<&String> {
        self.failed_definitions.get(name).filter(|_| {
            self.failed_trees
                .get(name)
                .is_none_or(|tree| *tree == scope)
        })
    }

    pub fn overlay_profile_sources(&self, sources: &mut AgentSpecSources) {
        if !self.claimed_repo_workflows.is_empty() {
            sources
                .agent_profiles
                .retain(|key, _| !is_overridden_embedded_set(key, &self.claimed_repo_workflows));
            sources
                .subagent_profiles
                .retain(|key, _| !is_overridden_embedded_set(key, &self.claimed_repo_workflows));
        }
        sources
            .agent_profiles
            .extend(self.repo_sources.agent_profiles.clone());
        sources
            .subagent_profiles
            .extend(self.repo_sources.subagent_profiles.clone());
        sources.teams.extend(self.repo_sources.teams.clone());
    }

    pub(crate) fn profiles_for(&self, scope: ProfileScope) -> &ProfilesConfig {
        match scope {
            ProfileScope::Agents => &self.profiles,
            ProfileScope::Subagents => &self.subagent_profiles,
        }
    }

    pub fn profiles_for_launch(
        &self,
        scope: ProfileScope,
        profile: Option<&str>,
    ) -> &ProfilesConfig {
        scope
            .resolve_launch(profile, &self.profiles, &self.subagent_profiles)
            .1
    }

    pub fn cohort_team<'a>(
        &'a self,
        name: &str,
        teams: &'a TeamsConfig,
        commands: &CommandsConfig,
    ) -> Result<Option<&'a super::Team>> {
        if std::ptr::eq(teams, &self.machine_teams) {
            if let Some(team) = teams.0.get(name) {
                return Ok(Some(team));
            }
            self.block_failed_team_with_repo(name, false)?;
            return Ok(None);
        }
        if std::ptr::eq(teams, &self.repo_teams) {
            if let Some(team) = teams.0.get(name) {
                return Ok(Some(team));
            }
            if let Some(refusal) = self.held_teams.get(name) {
                return Err(EffectiveConfigErr::Held(refusal.clone()));
            }
            if let Some(detail) = self.repo_failed_teams.get(name) {
                return Err(EffectiveConfigErr::FailedDefinition(detail.clone()));
            }
            return Err(EffectiveConfigErr::FailedDefinition(format!(
                "repository team `{name}` is no longer configured"
            )));
        }
        self.check_team_runnable(name, commands, None)?;
        if let Some(team) = teams.0.get(name) {
            return Ok(Some(team));
        }
        self.block_failed_team_with_repo(name, true)?;
        Ok(None)
    }

    pub fn block_untrusted_reference(
        &self,
        scope: ProfileScope,
        spec: Option<&str>,
        commands: &CommandsConfig,
    ) -> Result<()> {
        let Some(spec) = spec.map(str::trim).filter(|spec| !spec.is_empty()) else {
            return Ok(());
        };
        self.check_target_runnable(scope, spec, commands, None)
    }

    pub fn teams_with_repo(&self, include_repo: bool) -> &TeamsConfig {
        if include_repo {
            &self.teams
        } else {
            &self.machine_teams
        }
    }

    pub fn block_unavailable_team(&self, name: &str, commands: &CommandsConfig) -> Result<()> {
        self.block_unavailable_team_with_repo(name, commands, true)
    }

    pub fn block_unavailable_team_with_repo(
        &self,
        name: &str,
        commands: &CommandsConfig,
        include_repo: bool,
    ) -> Result<()> {
        if !include_repo {
            let team = name.split_once('.').map_or(name, |(team, _)| team);
            if self.machine_teams.0.contains_key(team) {
                return Ok(());
            }
            return self.block_failed_team_with_repo(name, false);
        }
        self.check_team_runnable(name, commands, None)?;
        let team = name.split_once('.').map_or(name, |(team, _)| team);
        if self.teams.0.contains_key(team) {
            return Ok(());
        }
        if let Some(detail) = self.definition_failure_for(team).or_else(|| {
            (team != name)
                .then(|| self.definition_failure_for(name))
                .flatten()
        }) {
            return Err(EffectiveConfigErr::FailedDefinition(detail));
        }
        Ok(())
    }

    pub(crate) fn block_held_recorded_profile(
        &self,
        name: &str,
        scope: ProfileScope,
    ) -> Result<()> {
        let name = name.trim();
        let cell = name.split_once(':').map_or(name, |(cell, _)| cell);
        let primary = self.profiles_for(scope);
        let check_profile = |key: &str| -> Result<()> {
            if let Some(refusal) = self.held_profile_exact(scope, key) {
                return Err(EffectiveConfigErr::Held(refusal.clone()));
            }
            if !primary.0.contains_key(key)
                && primary.failed(key).is_none()
                && (scope != ProfileScope::Subagents
                    || (!self.profiles.0.contains_key(key) && self.profiles.failed(key).is_none()))
                && let Some(base) = agents_spec::fast_suffix_base(key)
                && let Some(refusal) = self.held_profile_exact(scope, base)
            {
                return Err(EffectiveConfigErr::Held(refusal.clone()));
            }
            Ok(())
        };
        match super::split_profile_key(cell) {
            super::ProfileKey::Repo(bare) => {
                if let Some((team, _)) = bare.split_once('.')
                    && let Some(refusal) = self.held_teams.get(team)
                {
                    return Err(EffectiveConfigErr::Held(refusal.clone()));
                }
                check_profile(cell)?;
            }
            super::ProfileKey::Workflow { workflow, .. } => {
                if let Some(refusal) = self.held_workflows.get(workflow) {
                    return Err(EffectiveConfigErr::Held(refusal.clone()));
                }
                check_profile(cell)?;
            }
            super::ProfileKey::Machine(_) => {}
        }
        Ok(())
    }

    fn held_profile_exact(&self, scope: ProfileScope, name: &str) -> Option<&HeldItemRefusal> {
        match scope {
            ProfileScope::Agents => self.held_agents.get(name),
            ProfileScope::Subagents => self
                .held_subagents
                .get(name)
                .or_else(|| self.held_agents.get(name)),
        }
    }

    fn lookup_held_profile(&self, scope: ProfileScope, name: &str) -> Option<&HeldItemRefusal> {
        let (primary_held, other_held, primary_profiles) = match scope {
            ProfileScope::Agents => (&self.held_agents, &self.held_subagents, &self.profiles),
            ProfileScope::Subagents => (
                &self.held_subagents,
                &self.held_agents,
                &self.subagent_profiles,
            ),
        };
        let lookup = |key: &str| {
            primary_held.get(key).or_else(|| {
                (!primary_profiles.0.contains_key(key) && primary_profiles.failed(key).is_none())
                    .then(|| other_held.get(key))
                    .flatten()
            })
        };
        if let Some(refusal) = lookup(name) {
            return Some(refusal);
        }
        match super::split_profile_key(name) {
            super::ProfileKey::Machine(bare) => {
                let repo_key = super::repo_profile_key(bare);
                lookup(&repo_key)
            }
            super::ProfileKey::Workflow { workflow, .. } => self.held_workflows.get(workflow),
            super::ProfileKey::Repo(_) => None,
        }
    }

    fn exact_cell_resolves(
        &self,
        scope: ProfileScope,
        cell: &str,
        commands: &CommandsConfig,
    ) -> bool {
        if commands.0.contains_key(cell)
            || cell == "term"
            || crate::agents::find_runtime(cell).is_some()
        {
            return true;
        }
        let has_profile = |table: &ProfilesConfig, word: &str| {
            table.0.contains_key(table.key(word))
                || table.failed(word).is_some()
                || matches!(
                    super::split_profile_key(word),
                    super::ProfileKey::Machine(bare) if {
                        let repo_key = super::repo_profile_key(bare);
                        table.0.contains_key(&repo_key) || table.failed(&repo_key).is_some()
                    }
                )
        };
        if has_profile(self.profiles_for(scope), cell)
            || (scope == ProfileScope::Subagents && has_profile(&self.profiles, cell))
        {
            return true;
        }
        let bare = super::split_repo_profile(cell).unwrap_or(cell);
        if self.teams.0.contains_key(bare) {
            return true;
        }
        if let Some((team, role)) = bare.split_once('.')
            && self
                .teams
                .0
                .get(team)
                .is_some_and(|team| team.roles.iter().any(|entry| entry.role == role))
        {
            return true;
        }
        false
    }

    fn held_for_cell(
        &self,
        scope: ProfileScope,
        candidate: &str,
        commands: &CommandsConfig,
    ) -> Option<&HeldItemRefusal> {
        if commands.0.contains_key(candidate) {
            return None;
        }
        if let Some(refusal) = self.lookup_held_profile(scope, candidate) {
            return Some(refusal);
        }
        let bare = super::split_repo_profile(candidate).unwrap_or(candidate);
        if let Some((team, _)) = bare.split_once('.')
            && !commands.0.contains_key(team)
            && let Some(refusal) = self.held_teams.get(team)
        {
            return Some(refusal);
        }
        None
    }

    fn first_held_in_spec(
        &self,
        scope: ProfileScope,
        spec: &str,
        commands: &CommandsConfig,
    ) -> Option<&HeldItemRefusal> {
        let spec = spec.trim();
        if spec.is_empty() || commands.0.contains_key(spec) {
            return None;
        }
        let bare_spec = super::split_repo_profile(spec).unwrap_or(spec);
        let team_head = bare_spec
            .split_once('.')
            .map_or(bare_spec, |(team, _)| team);
        if !commands.0.contains_key(team_head)
            && let Some(refusal) = self.held_teams.get(team_head)
        {
            return Some(refusal);
        }
        if let Some(refusal) = self.lookup_held_profile(scope, spec) {
            return Some(refusal);
        }
        let primary = self.profiles_for(scope);
        for token in layout_cells(spec) {
            if commands.0.contains_key(token) {
                continue;
            }
            let (cell, _) = agents_spec::split_inline_role(token, primary, commands);
            if let Some(refusal) = self.held_for_cell(scope, cell, commands) {
                return Some(refusal);
            }
            if !self.exact_cell_resolves(scope, cell, commands)
                && let Some(cell_base) = agents_spec::fast_suffix_base(cell)
                && let Some(refusal) = self.held_for_cell(scope, cell_base, commands)
            {
                return Some(refusal);
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileScope {
    Agents,
    Subagents,
}

pub(crate) fn resolve_seat_setting<T>(
    profile: Option<&str>,
    target_kind: Option<&str>,
    scope: ProfileScope,
    profiles: &ProfilesConfig,
    subagent_profiles: &ProfilesConfig,
    pick: impl Fn(&Profile) -> Option<T>,
) -> Option<T> {
    let (resolved_scope, own) = scope.resolve_launch(profile, profiles, subagent_profiles);
    let subagent_scope = resolved_scope == ProfileScope::Subagents;
    let fallback = subagent_scope.then_some(profiles);
    agents_spec::pick_in_launch_chain(profile, own, fallback, target_kind, subagent_scope, pick)
}

pub(crate) struct ConfiguredSeat<'a> {
    pub team: Option<&'a str>,
    pub role: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub scope: ProfileScope,
    pub launched_child: bool,
}

impl<'a> From<&'a crate::agents::AgentState> for ConfiguredSeat<'a> {
    fn from(agent: &'a crate::agents::AgentState) -> Self {
        Self {
            team: agent.team.as_deref(),
            role: agent.role.as_deref(),
            profile: agent.profile.as_deref(),
            kind: Some(agent.kind.as_str()),
            scope: ProfileScope::for_launch(agent.profile_scope, agent.is_launched_child()),
            launched_child: agent.is_launched_child(),
        }
    }
}

impl ConfiguredSeat<'_> {
    pub fn declared_horizon(
        &self,
        teams: &TeamsConfig,
        profiles: &ProfilesConfig,
        subagent_profiles: &ProfilesConfig,
        harness: &super::HarnessConfig,
    ) -> Option<(std::time::Duration, Option<String>)> {
        if self.launched_child {
            return None;
        }
        let setting = match self.team {
            Some(team) => teams
                .0
                .get(team)?
                .keep_warm_with_default(self.role, harness.keep_warm)?,
            None => super::KeepWarmFields {
                max: Some(
                    resolve_seat_setting(
                        self.profile,
                        self.kind,
                        self.scope,
                        profiles,
                        subagent_profiles,
                        |profile| {
                            profile
                                .keep_warm
                                .as_ref()
                                .and_then(|policy| policy.fields().max)
                        },
                    )
                    .unwrap_or(harness.keep_warm),
                ),
                while_clause: None,
            },
        };
        let horizon = match setting.max {
            Some(super::KeepWarm::For(max)) => Some(max),
            _ => setting
                .while_clause
                .as_ref()
                .and(harness.cache_keepalive_max),
        }?;
        Some((horizon, setting.while_clause))
    }

    pub fn idle_compact_floor(
        &self,
        teams: &TeamsConfig,
        profiles: &ProfilesConfig,
        subagent_profiles: &ProfilesConfig,
        harness: &super::HarnessConfig,
    ) -> Option<u64> {
        if self.launched_child {
            return None;
        }
        let role = self.team.and_then(|team| {
            let role = self.role?;
            teams
                .0
                .get(team)?
                .roles
                .iter()
                .find(|binding| binding.role == role)?
                .idle_compact
        });
        let setting = role
            .or_else(|| {
                resolve_seat_setting(
                    self.profile,
                    self.kind,
                    self.scope,
                    profiles,
                    subagent_profiles,
                    |profile| profile.idle_compact,
                )
            })
            .unwrap_or(harness.idle_compact);
        match setting {
            super::IdleCompact::Off => None,
            super::IdleCompact::Tokens(floor) => Some(floor),
        }
    }

    pub fn smart_compact_explicit(
        &self,
        teams: &TeamsConfig,
        profiles: &ProfilesConfig,
        subagent_profiles: &ProfilesConfig,
    ) -> Option<super::FlipCompact> {
        let role = self.team.and_then(|team| {
            let role = self.role?;
            teams
                .0
                .get(team)?
                .roles
                .iter()
                .find(|binding| binding.role == role)?
                .smart_compact
        });
        role.or_else(|| {
            resolve_seat_setting(
                self.profile,
                self.kind,
                self.scope,
                profiles,
                subagent_profiles,
                |profile| profile.smart_compact,
            )
        })
    }

    pub fn smart_compact(
        &self,
        teams: &TeamsConfig,
        profiles: &ProfilesConfig,
        subagent_profiles: &ProfilesConfig,
        harness: &super::HarnessConfig,
    ) -> Option<crate::store::message::AutoCompact> {
        match self.smart_compact_explicit(teams, profiles, subagent_profiles) {
            Some(super::FlipCompact::Off) => None,
            Some(super::FlipCompact::Threshold(line)) => Some(line),
            None => harness.smart_compact,
        }
    }
}

impl ProfileScope {
    fn other(self) -> Self {
        match self {
            Self::Agents => Self::Subagents,
            Self::Subagents => Self::Agents,
        }
    }

    pub const fn for_subagent_profile(subagent_profile: bool) -> Self {
        if subagent_profile {
            Self::Subagents
        } else {
            Self::Agents
        }
    }

    fn for_agent_task_args(args: &[String]) -> Self {
        Self::for_subagent_profile(super::trust_review::agent_tail_uses_subagent_profile(args))
    }

    pub fn for_launch(recorded: Option<Self>, child: bool) -> Self {
        recorded.unwrap_or_else(|| Self::for_subagent_profile(child))
    }

    pub fn resolve_launch<'a>(
        self,
        profile: Option<&str>,
        profiles: &'a ProfilesConfig,
        subagent_profiles: &'a ProfilesConfig,
    ) -> (Self, &'a ProfilesConfig) {
        let agents_only = profile.is_some_and(|name| {
            subagent_profiles.failed(name).is_none()
                && !subagent_profiles.0.contains_key(name)
                && profiles.0.contains_key(name)
        });
        if self == Self::Subagents && !agents_only {
            (Self::Subagents, subagent_profiles)
        } else {
            (Self::Agents, profiles)
        }
    }
}

fn profile_names(value: &toml::Value, scope: ProfileScope) -> BTreeSet<String> {
    let profiles = match scope {
        ProfileScope::Agents => value.get("profiles"),
        ProfileScope::Subagents => value
            .get("subagents")
            .and_then(toml::Value::as_table)
            .and_then(|subagents| subagents.get("profiles")),
    };
    profiles
        .and_then(toml::Value::as_table)
        .map(|profiles| profiles.keys().cloned().collect())
        .unwrap_or_default()
}

fn team_names(value: &toml::Value) -> BTreeSet<String> {
    value
        .get("agents")
        .and_then(toml::Value::as_table)
        .and_then(|agents| agents.get("teams"))
        .and_then(toml::Value::as_table)
        .map(|teams| teams.keys().cloned().collect())
        .unwrap_or_default()
}

pub(crate) fn installed_workflow_name(target: &Path) -> Option<&str> {
    let mut components = target.components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => name.to_str(),
        _ => None,
    }
}

fn layout_cells(raw: &str) -> impl Iterator<Item = &str> {
    agents_spec::parse_layout_structure(raw)
        .ok()
        .into_iter()
        .flat_map(|layout| layout.cells().collect::<Vec<_>>())
}

#[cfg(test)]
mod tests;
