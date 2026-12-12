use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::ConfigFileDiagnosis;
use crate::ids::{AgentKind, LoginKey, LoginName, RoomLogins, WorkspaceId};

use super::item::{ItemReport, ItemState, sha256_prefixed};
use super::scan::{
    ScannedItem, ScannedProject, build_item_reports, read_repo_config_value, scan_project,
};
use super::store::{
    birth_prompt_path, read_all_item_records, read_birth_prompt_dismissal,
    write_birth_prompt_dismissal,
};
use super::{CONFIG_REL, Result, TrustErr, TrustState, UnreadableRepoFile, status_with_roots};

pub fn room_trust_state_bridge(items: &[ItemReport], has_unreadable_scope: bool) -> TrustState {
    if items.is_empty() && !has_unreadable_scope {
        return TrustState::NoConfig;
    }
    if !has_unreadable_scope && items.iter().all(|item| item.state == ItemState::Granted) {
        return TrustState::Trusted;
    }
    if items.iter().all(|item| item.granted_digest.is_none()) {
        return TrustState::Untrusted;
    }
    TrustState::Stale
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BirthPromptOffer {
    pub current_hash: String,
    pub has_config: bool,
    pub summary: SurfaceSummary,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceSummary {
    pub lsp_servers: Vec<String>,
    pub task_names: Vec<String>,
    pub env_agents: Vec<String>,
    pub accounts: Vec<String>,
    pub definitions: Vec<String>,
    pub workflows: Vec<String>,
}

impl SurfaceSummary {
    pub(super) fn from_scanned(scanned: &ScannedProject) -> Self {
        let mut summary = Self {
            definitions: scanned.definitions.clone(),
            workflows: scanned.workflow_folders.keys().cloned().collect(),
            ..Self::default()
        };
        let Some(doc) = scanned.config_doc.as_ref() else {
            return summary;
        };
        if let Some(servers) = doc
            .get("lsp")
            .and_then(|lsp| lsp.get("servers"))
            .and_then(toml::Value::as_table)
        {
            for (name, row) in servers {
                let command: Vec<String> = row
                    .get("command")
                    .and_then(toml::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let rendered = shlex::try_join(command.iter().map(String::as_str))
                    .unwrap_or_else(|_| format!("{command:?}"));
                summary.lsp_servers.push(format!("{name}: {rendered}"));
            }
        }
        if let Some(tasks) = doc.get("tasks").and_then(toml::Value::as_table) {
            summary.task_names = tasks.keys().cloned().collect();
        }
        if let Some(entries) = doc.get("agents").and_then(toml::Value::as_array) {
            let mut env_agents = BTreeSet::new();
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
                if table
                    .get("env")
                    .and_then(toml::Value::as_table)
                    .is_some_and(|env| !env.is_empty())
                {
                    env_agents.insert(name.to_owned());
                }
            }
            summary.env_agents = env_agents.into_iter().collect();
        }
        if let Some(accounts) = doc.get("accounts").and_then(toml::Value::as_table) {
            for (provider, value) in accounts {
                if let Some(login) = value.as_str() {
                    if let Ok(parsed) = login.parse::<LoginName>() {
                        summary.accounts.push(
                            LoginKey::new(AgentKind::new_unchecked(provider.clone()), parsed)
                                .to_string(),
                        );
                    } else {
                        summary.accounts.push(format!("{provider}@{login}"));
                    }
                }
            }
        }
        summary
    }
}

pub(super) fn birth_prompt_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<BirthPromptOffer>> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let records = read_all_item_records(config_root, &workspace_id)?;
    if !records.is_empty() {
        return Ok(None);
    }
    let scanned = scan_project(project_root, config_root);
    let ready: BTreeMap<String, &str> = scanned
        .items
        .iter()
        .filter_map(|(id, item)| match item {
            ScannedItem::Ready { digest, .. } => Some((id.selector(), digest.as_str())),
            ScannedItem::Unreadable { .. } => None,
        })
        .collect();
    if ready.is_empty() {
        return Ok(None);
    }
    // BTreeMap<String, &str> always serializes to canonical JSON.
    let json = serde_json::to_string(&ready).expect("birth offer map serializes");
    let current_hash = sha256_prefixed(json.as_bytes());
    if read_birth_prompt_dismissal(&birth_prompt_path(config_root, &workspace_id))?
        .is_some_and(|record| record.dismissed_hash == current_hash)
    {
        return Ok(None);
    }
    let has_config = scanned
        .items
        .iter()
        .any(|(id, item)| id.kind.is_config_item() && matches!(item, ScannedItem::Ready { .. }));
    Ok(Some(BirthPromptOffer {
        current_hash,
        has_config,
        summary: SurfaceSummary::from_scanned(&scanned),
    }))
}

pub(super) fn dismiss_birth_prompt_offer_with_roots(
    project_root: &Path,
    config_root: &Path,
    offer: &BirthPromptOffer,
) -> Result<()> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    write_birth_prompt_dismissal(config_root, &workspace_id, &offer.current_hash)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoWorkflows {
    pub state: TrustState,
    pub folders: BTreeMap<String, PathBuf>,
    pub(crate) refused: BTreeMap<String, String>,
    pub(crate) refused_dir: Option<String>,
    pub(crate) unreadable_files: Vec<UnreadableRepoFile>,
    pub(crate) surface_hash: Option<String>,
    pub(crate) config_hash: Option<[u8; 32]>,
}

pub(crate) fn repo_workflows_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<RepoWorkflows> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let scanned = scan_project(project_root, config_root);
    let records = read_all_item_records(config_root, &workspace_id)?;
    let items = build_item_reports(&scanned, &records)?;
    let state = room_trust_state_bridge(&items, scanned.has_unreadable_scope());
    let ready: BTreeMap<String, &str> = scanned
        .items
        .iter()
        .filter_map(|(id, item)| match item {
            ScannedItem::Ready { digest, .. } => Some((id.selector(), digest.as_str())),
            ScannedItem::Unreadable { .. } => None,
        })
        .collect();
    let surface_hash = (!ready.is_empty()).then(|| {
        // BTreeMap<String, &str> always serializes to canonical JSON.
        let json = serde_json::to_string(&ready).expect("bridge surface map serializes");
        sha256_prefixed(json.as_bytes())
    });
    let config_hash = super::scan::read_repo_config_text(project_root, config_root)?
        .map(|text| <sha2::Sha256 as sha2::Digest>::digest(text.as_bytes()).into());
    Ok(RepoWorkflows {
        state,
        folders: scanned.workflow_folders,
        refused: scanned.refused_workflows,
        refused_dir: scanned.refused_workflows_dir,
        unreadable_files: scanned.unreadable_files,
        surface_hash,
        config_hash,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgentEnv {
    Unconfigured,
    Apply(BTreeMap<String, String>),
    Blocked(TrustState),
}

pub(super) fn agent_env_with_roots(
    project_root: &Path,
    config_root: &Path,
    kind: &str,
) -> Result<AgentEnv> {
    let Some(doc) = read_repo_config_value(project_root, config_root)? else {
        return Ok(AgentEnv::Unconfigured);
    };
    let mut env = BTreeMap::new();
    if let Some(entries) = doc.get("agents").and_then(toml::Value::as_array) {
        for entry in entries {
            let Some(table) = entry.as_table() else {
                continue;
            };
            if table.get("name").and_then(toml::Value::as_str) != Some(kind) {
                continue;
            }
            if let Some(env_table) = table.get("env").and_then(toml::Value::as_table) {
                for (key, value) in env_table {
                    if let Some(val) = value.as_str() {
                        env.insert(key.clone(), val.to_owned());
                    }
                }
            }
        }
    }
    if env.is_empty() {
        return Ok(AgentEnv::Unconfigured);
    }
    match status_with_roots(project_root, config_root)?.state {
        TrustState::Trusted => Ok(AgentEnv::Apply(env)),
        TrustState::NoConfig => Ok(AgentEnv::Unconfigured),
        state => Ok(AgentEnv::Blocked(state)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProjectLogins {
    Unconfigured,
    Apply(RoomLogins),
    Blocked(TrustState),
}

pub(crate) fn blocked_project_logins(state: TrustState) -> String {
    format!(
        "project account selections in .rimz/config.toml are {}; {}",
        state.as_str(),
        super::blocked_fix(state)
    )
}

pub(super) fn project_logins_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<ProjectLogins> {
    let Some(doc) = read_repo_config_value(project_root, config_root)? else {
        return Ok(ProjectLogins::Unconfigured);
    };
    let Some(accounts_value) = doc.get("accounts") else {
        return Ok(ProjectLogins::Unconfigured);
    };
    let path = project_root.join(CONFIG_REL);
    let Some(accounts_table) = accounts_value.as_table() else {
        return Err(TrustErr::ConfigParse {
            path: path.clone(),
            diagnosis: Box::new(ConfigFileDiagnosis::spanless(
                &path,
                "invalid type for `accounts`: expected a table",
            )),
        });
    };
    let mut logins = RoomLogins::new();
    for (provider, value) in accounts_table {
        if value.is_table() {
            continue;
        }
        let Some(raw) = value.as_str() else {
            return Err(TrustErr::ConfigParse {
                path: path.clone(),
                diagnosis: Box::new(ConfigFileDiagnosis::spanless(
                    &path,
                    format!("invalid type for `accounts.{provider}`: expected a login name string"),
                )),
            });
        };
        let login = raw
            .parse::<LoginName>()
            .map_err(|err| TrustErr::ConfigParse {
                path: path.clone(),
                diagnosis: Box::new(ConfigFileDiagnosis::spanless(&path, err.to_string())),
            })?;
        logins.insert(AgentKind::new_unchecked(provider.clone()), login);
    }
    if logins.is_empty() {
        return Ok(ProjectLogins::Unconfigured);
    }
    match status_with_roots(project_root, config_root)?.state {
        TrustState::Trusted => Ok(ProjectLogins::Apply(logins)),
        TrustState::NoConfig => Ok(ProjectLogins::Unconfigured),
        state => Ok(ProjectLogins::Blocked(state)),
    }
}
