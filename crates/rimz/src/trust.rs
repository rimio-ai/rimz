//! Project trust — the executable-surface hash and the grant record.
//!
//! Command-running config at `<project_root>/.rimz/config.toml` is inert until
//! the workspace is trusted. A trust grant pins a SHA-256 of every command-running
//! field; every later [`status`] call re-hashes the live config and demotes
//! the state to `stale` when the hash drifts. That re-hash is the
//! "auto-revoke" half of the contract — no separate sweep is required.
//!
//! Adding a new command-running field that isn't projected by
//! `ExecutableSurface` is a CI invariant violation per
//! [`docs/guide/security.md`](../../docs/guide/security.md).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::agents::PermissionMode;
use crate::config::{ConfigFileDiagnosis, Team};
use crate::disk::atomic::{self, write_bytes_atomically};
use crate::disk::paths::rimz_home;
use crate::ids::{RoomLogins, WorkspaceId};

const CONFIG_REL: &str = ".rimz/config.toml";
const TRUST_SUBDIR: &str = "trust";
const TRUST_FILE: &str = "trust.toml";
const BIRTH_PROMPT_FILE: &str = "birth-prompt.toml";
const FOLDER_TRUST_PROMPT_FILE: &str = "folder-trust-prompt.toml";
const HASH_PREFIX: &str = "sha256:";

#[derive(Debug, thiserror::Error)]
pub enum TrustErr {
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot load {path} — the file has a TOML error")]
    ConfigParse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error("cannot load {path} — the file has a TOML error")]
    RecordParse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error("cannot load {path} — the file has a TOML error")]
    BirthPromptParse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error("parsing stored surface json in trust record at {path}: {source}")]
    RecordSurfaceJson {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("removed project config table in {path}: {detail}")]
    RemovedProjectTable { path: PathBuf, detail: String },
    #[error("removed project config key in {path}: {detail}")]
    RemovedProjectKey { path: PathBuf, detail: String },
    #[error("serializing trust record: {0}")]
    RecordSerialize(#[from] toml::ser::Error),
    #[error("serializing birth prompt dismissal: {0}")]
    BirthPromptSerialize(toml::ser::Error),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
}

impl TrustErr {
    /// The classified TOML failure for a project-trust file.
    pub fn diagnosis(&self) -> Option<&ConfigFileDiagnosis> {
        match self {
            Self::ConfigParse { diagnosis, .. }
            | Self::RecordParse { diagnosis, .. }
            | Self::BirthPromptParse { diagnosis, .. } => Some(diagnosis),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, TrustErr>;

/// Trust state for a project workspace. Derived from the executable-surface
/// hash and the on-disk grant record; never written as state directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustState {
    /// No `.rimz/config.toml` exists — the project has no executable surface.
    NoConfig,
    /// Config present, no grant record on this machine.
    Untrusted,
    /// Config present, grant record present, hashes match.
    Trusted,
    /// Config present, grant record present, surface hash drifted.
    Stale,
}

impl TrustState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoConfig => "no_config",
            Self::Untrusted => "untrusted",
            Self::Trusted => "trusted",
            Self::Stale => "stale",
        }
    }
}

/// Human fix lines for a blocked trust state, shared by every trust-gated refusal.
pub fn blocked_fix(state: TrustState) -> &'static str {
    match state {
        TrustState::Stale => {
            "the executable surface changed since your last grant\nreview the change with `rimz trust`, then approve with `rimz trust grant`"
        }
        _ => "review the project config with `rimz trust`, then approve with `rimz trust grant`",
    }
}

#[derive(Clone, Debug)]
pub struct TrustReport {
    pub state: TrustState,
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    pub config_path: PathBuf,
    pub record_path: PathBuf,
    pub current_hash: Option<String>,
    pub granted_hash: Option<String>,
    pub granted_at: Option<Timestamp>,
    pub surface_diff: Option<Vec<SurfaceDiffEntry>>,
}

/// Offer shown by a fresh interactive `rimz start` for a never-granted project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BirthPromptOffer {
    pub current_hash: String,
    pub summary: SurfaceSummary,
}

/// Human summary of the executable surface in project config.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceSummary {
    pub lsp_servers: Vec<String>,
    pub task_names: Vec<String>,
    pub profiles: Vec<String>,
    pub subagent_profiles: Vec<String>,
    pub teams: Vec<String>,
    pub env_agents: Vec<String>,
    pub accounts: Vec<String>,
    pub hooks: usize,
}

impl SurfaceSummary {
    fn from_config(config: &ProjectConfig) -> Self {
        Self {
            lsp_servers: config
                .lsp
                .servers
                .iter()
                .map(|(name, server)| {
                    format!(
                        "{name}: {}",
                        shlex::try_join(server.command.iter().map(String::as_str))
                            .unwrap_or_else(|_| format!("{:?}", server.command))
                    )
                })
                .collect(),
            task_names: config.tasks.keys().cloned().collect(),
            profiles: config.profiles.keys().cloned().collect(),
            subagent_profiles: config.subagents.profiles.keys().cloned().collect(),
            teams: config.teams().keys().cloned().collect(),
            env_agents: config
                .agent_entries()
                .iter()
                .filter(|agent| !agent.env.is_empty() && !agent.name.is_empty())
                .map(|agent| agent.name.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            accounts: config
                .accounts
                .iter()
                .map(|(kind, name)| {
                    crate::ids::LoginKey::new(kind.clone(), name.clone()).to_string()
                })
                .collect(),
            hooks: config.hooks.len(),
        }
    }
}

/// Leaf-level change from the granted surface to the current surface.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SurfaceDiffEntry {
    pub kind: SurfaceDiffKind,
    pub path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceDiffKind {
    Added,
    Removed,
    Changed,
}

/// Read the current trust state for `project_root`. The executable-surface
/// hash is recomputed every call; that's the auto-revoke contract.
pub fn status(project_root: &Path) -> Result<TrustReport> {
    status_with_roots(project_root, &rimz_home())
}

/// Pin the current executable-surface hash as trusted on this machine.
pub fn grant(project_root: &Path) -> Result<TrustReport> {
    grant_with_roots(project_root, &rimz_home())
}

/// Delete the trust record. The state reverts to `Untrusted`, or `NoConfig`
/// when `.rimz/config.toml` is absent.
pub fn revoke(project_root: &Path) -> Result<TrustReport> {
    revoke_with_roots(project_root, &rimz_home())
}

/// Return the one-time birth trust offer for an untrusted project, when due.
pub fn birth_prompt(project_root: &Path) -> Result<Option<BirthPromptOffer>> {
    birth_prompt_with_roots(project_root, &rimz_home())
}

/// Mark a shown birth prompt as declined using its already-computed surface hash.
pub fn dismiss_birth_prompt_offer(project_root: &Path, offer: &BirthPromptOffer) -> Result<()> {
    dismiss_birth_prompt_offer_with_roots(project_root, &rimz_home(), offer)
}

#[derive(Serialize, Deserialize)]
struct FolderTrustDismissal {
    dismissed_kinds: Vec<String>,
    dismissed_at: Timestamp,
}

/// Provider kinds whose folder-trust birth offer the user declined.
pub fn dismissed_folder_trust_kinds(project_root: &Path) -> Vec<String> {
    read_folder_trust_dismissal(project_root, &rimz_home())
}

fn read_folder_trust_dismissal(project_root: &Path, config_root: &Path) -> Vec<String> {
    let path = project_record_path(
        config_root,
        &WorkspaceId::from_project_root(project_root),
        FOLDER_TRUST_PROMPT_FILE,
    );
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<FolderTrustDismissal>(&text).ok())
        .map_or_else(Vec::new, |record| record.dismissed_kinds)
}

/// Remember an attended decline without suppressing newly detected kinds.
pub fn dismiss_folder_trust_prompt(project_root: &Path, kinds: &[String]) -> Result<()> {
    write_folder_trust_dismissal(project_root, &rimz_home(), kinds)
}

fn write_folder_trust_dismissal(
    project_root: &Path,
    config_root: &Path,
    kinds: &[String],
) -> Result<()> {
    let mut dismissed_kinds = read_folder_trust_dismissal(project_root, config_root);
    dismissed_kinds.extend_from_slice(kinds);
    dismissed_kinds.sort();
    dismissed_kinds.dedup();
    let record = FolderTrustDismissal {
        dismissed_kinds,
        dismissed_at: Timestamp::now(),
    };
    let path = project_record_path(
        config_root,
        &WorkspaceId::from_project_root(project_root),
        FOLDER_TRUST_PROMPT_FILE,
    );
    write_bytes_atomically(&path, toml::to_string_pretty(&record)?.as_bytes())?;
    Ok(())
}

/// Re-open the folder-trust birth offer after an explicit trust grant.
pub fn clear_folder_trust_dismissal(project_root: &Path) -> Result<()> {
    remove_folder_trust_dismissal(project_root, &rimz_home())
}

fn remove_folder_trust_dismissal(project_root: &Path, config_root: &Path) -> Result<()> {
    let path = project_record_path(
        config_root,
        &WorkspaceId::from_project_root(project_root),
        FOLDER_TRUST_PROMPT_FILE,
    );
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(TrustErr::Io { path, source }),
    }
}

/// Project roots with a durable trust grant on this machine.
///
/// Callers still re-evaluate each root's current trust state before executing
/// its configuration; this is only the discovery index for roots that have
/// ever been granted.
pub fn granted_roots() -> Result<Vec<PathBuf>> {
    granted_roots_with_config(&rimz_home())
}

fn granted_roots_with_config(config_root: &Path) -> Result<Vec<PathBuf>> {
    let trust_root = config_root.join(TRUST_SUBDIR);
    let entries = match std::fs::read_dir(&trust_root) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(TrustErr::Io {
                path: trust_root,
                source,
            });
        }
    };
    let mut roots = BTreeSet::new();
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path().join(TRUST_FILE),
            Err(err) => {
                tracing::debug!(error = %err, "skipping unreadable project trust entry");
                continue;
            }
        };
        match read_trust_record(&path) {
            Ok(Some(record)) => {
                roots.insert(record.project_root);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(path = %path.display(), error = %err, "skipping unreadable project trust record");
            }
        }
    }
    Ok(roots.into_iter().collect())
}

pub fn status_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let config_path = project_root.join(CONFIG_REL);
    let record_path = trust_record_path(config_root, &workspace_id);

    let current_surface =
        read_project_config_at(project_root, config_root)?.map(|config| surface_snapshot(&config));
    let current_hash = current_surface.as_ref().map(|surface| surface.hash.clone());
    let record = read_trust_record(&record_path)?;

    let state = match (&current_hash, &record) {
        (None, _) => TrustState::NoConfig,
        (Some(_), None) => TrustState::Untrusted,
        (Some(now), Some(rec)) if &rec.surface_hash == now => TrustState::Trusted,
        (Some(_), Some(_)) => TrustState::Stale,
    };

    let surface_diff = match (&current_surface, &record, state) {
        (Some(current), Some(record), TrustState::Stale) => Some(surface_diff_for_record(
            &record_path,
            record,
            &current.value,
        )?),
        _ => None,
    };

    Ok(TrustReport {
        state,
        workspace_id,
        project_root: project_root.to_path_buf(),
        config_path,
        record_path,
        current_hash,
        granted_hash: record.as_ref().map(|r| r.surface_hash.clone()),
        granted_at: record.as_ref().map(|r| r.granted_at),
        surface_diff,
    })
}

pub(crate) fn grant_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let config_path = project_root.join(CONFIG_REL);
    let record_path = trust_record_path(config_root, &workspace_id);

    let Some(config) = read_project_config_at(project_root, config_root)? else {
        return Ok(TrustReport {
            state: TrustState::NoConfig,
            workspace_id,
            project_root: project_root.to_path_buf(),
            config_path,
            record_path,
            current_hash: None,
            granted_hash: None,
            granted_at: None,
            surface_diff: None,
        });
    };

    let current_surface = surface_snapshot(&config);
    let previous_record = read_trust_record(&record_path)?;
    let surface_diff = match previous_record.as_ref() {
        Some(record) if record.surface_hash != current_surface.hash => Some(
            surface_diff_for_record(&record_path, record, &current_surface.value)?,
        ),
        _ => None,
    };
    let granted_at = Timestamp::now();
    let record = TrustRecord {
        project_root: project_root.to_path_buf(),
        surface_hash: current_surface.hash.clone(),
        surface_json: current_surface.json.clone(),
        granted_at,
    };
    let text = toml::to_string_pretty(&record)?;
    write_bytes_atomically(&record_path, text.as_bytes())?;
    remove_birth_prompt_dismissal(&birth_prompt_path(config_root, &workspace_id));

    Ok(TrustReport {
        state: TrustState::Trusted,
        workspace_id,
        project_root: project_root.to_path_buf(),
        config_path,
        record_path,
        current_hash: Some(current_surface.hash.clone()),
        granted_hash: Some(current_surface.hash),
        granted_at: Some(granted_at),
        surface_diff,
    })
}

fn revoke_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let record_path = trust_record_path(config_root, &workspace_id);
    match std::fs::remove_file(&record_path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(TrustErr::Io {
                path: record_path,
                source,
            });
        }
    }
    status_with_roots(project_root, config_root)
}

fn birth_prompt_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<BirthPromptOffer>> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let Some(config) = read_project_config_at(project_root, config_root)? else {
        return Ok(None);
    };
    let current_surface = surface_snapshot(&config);
    if read_trust_record(&trust_record_path(config_root, &workspace_id))?.is_some() {
        return Ok(None);
    }
    if read_birth_prompt_dismissal(&birth_prompt_path(config_root, &workspace_id))?
        .is_some_and(|record| record.dismissed_hash == current_surface.hash)
    {
        return Ok(None);
    }
    Ok(Some(BirthPromptOffer {
        current_hash: current_surface.hash,
        summary: SurfaceSummary::from_config(&config),
    }))
}

fn dismiss_birth_prompt_offer_with_roots(
    project_root: &Path,
    config_root: &Path,
    offer: &BirthPromptOffer,
) -> Result<()> {
    dismiss_birth_prompt_hash_with_roots(project_root, config_root, &offer.current_hash)
}

fn dismiss_birth_prompt_hash_with_roots(
    project_root: &Path,
    config_root: &Path,
    current_hash: &str,
) -> Result<()> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let record = BirthPromptDismissal {
        dismissed_hash: current_hash.to_owned(),
        dismissed_at: Timestamp::now(),
    };
    let text = toml::to_string_pretty(&record).map_err(TrustErr::BirthPromptSerialize)?;
    write_bytes_atomically(
        &birth_prompt_path(config_root, &workspace_id),
        text.as_bytes(),
    )?;
    Ok(())
}

/// Launch-time `[[agents]]` env for one agent kind, resolved under the trust
/// gate. [`AgentEnv::Apply`] carries the vars an agent launcher injects into
/// the agent process; [`AgentEnv::Blocked`] names the trust state so the
/// launcher refuses at the entry point with the fix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgentEnv {
    /// No `[[agents]]` entry with env vars names this kind.
    Unconfigured,
    /// The workspace is trusted; inject these vars into the agent process.
    Apply(BTreeMap<String, String>),
    /// Env is configured but the trust gate is closed.
    Blocked(TrustState),
}

/// Resolve the `[[agents]]` env for `kind` under the trust gate. Entries
/// sharing a name merge in declaration order; later entries win on key
/// collisions. Values are injected literally — no shell expansion.
pub(crate) fn agent_env(project_root: &Path, kind: &str) -> Result<AgentEnv> {
    agent_env_with_roots(project_root, &rimz_home(), kind)
}

fn agent_env_with_roots(project_root: &Path, config_root: &Path, kind: &str) -> Result<AgentEnv> {
    let Some(config) = read_project_config_at(project_root, config_root)? else {
        return Ok(AgentEnv::Unconfigured);
    };
    let mut env = BTreeMap::new();
    for agent in config
        .agent_entries()
        .iter()
        .filter(|agent| agent.name == kind)
    {
        env.extend(
            agent
                .env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    if env.is_empty() {
        return Ok(AgentEnv::Unconfigured);
    }
    match status_with_roots(project_root, config_root)?.state {
        TrustState::Trusted => Ok(AgentEnv::Apply(env)),
        // The config vanished between the read above and the status re-read;
        // nothing remains to apply.
        TrustState::NoConfig => Ok(AgentEnv::Unconfigured),
        state => Ok(AgentEnv::Blocked(state)),
    }
}

/// The project's `[accounts]` room selection, resolved under the trust gate.
/// [`ProjectLogins::Apply`] is the default a fresh room births with;
/// [`ProjectLogins::Blocked`] names the trust state so room entry warns and
/// account-following launches refuse rather than selecting the provider's own account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProjectLogins {
    /// The project names no account for any kind.
    Unconfigured,
    /// The workspace is trusted; birth selects these accounts by default.
    Apply(RoomLogins),
    /// Accounts are selected but the trust gate is closed.
    Blocked(TrustState),
}

pub(crate) fn project_logins(project_root: &Path) -> Result<ProjectLogins> {
    project_logins_with_roots(project_root, &rimz_home())
}

/// The refusal for a project account selection behind a closed trust gate.
pub(crate) fn blocked_project_logins(state: TrustState) -> String {
    format!(
        "project account selections in .rimz/config.toml are {}; {}",
        state.as_str(),
        blocked_fix(state)
    )
}

fn project_logins_with_roots(project_root: &Path, config_root: &Path) -> Result<ProjectLogins> {
    let Some(config) = read_project_config_at(project_root, config_root)? else {
        return Ok(ProjectLogins::Unconfigured);
    };
    if config.accounts.is_empty() {
        return Ok(ProjectLogins::Unconfigured);
    }
    match status_with_roots(project_root, config_root)?.state {
        TrustState::Trusted => Ok(ProjectLogins::Apply(config.accounts)),
        TrustState::NoConfig => Ok(ProjectLogins::Unconfigured),
        state => Ok(ProjectLogins::Blocked(state)),
    }
}

fn trust_record_path(config_root: &Path, workspace_id: &WorkspaceId) -> PathBuf {
    project_record_path(config_root, workspace_id, TRUST_FILE)
}

fn birth_prompt_path(config_root: &Path, workspace_id: &WorkspaceId) -> PathBuf {
    project_record_path(config_root, workspace_id, BIRTH_PROMPT_FILE)
}

fn project_record_path(config_root: &Path, workspace_id: &WorkspaceId, file: &str) -> PathBuf {
    config_root
        .join(TRUST_SUBDIR)
        .join(workspace_id.as_str())
        .join(file)
}

/// The project layer at `project_root`; none where its `.rimz` is the RimZ
/// home, whose `config.toml` is the machine config.
fn read_project_config_at(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<ProjectConfig>> {
    Ok(read_project_file_at(project_root, config_root)?.map(|(_, config)| config))
}

/// [`read_project_config_at`] with the text the config was parsed from.
fn read_project_file_at(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<(String, ProjectConfig)>> {
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return Ok(None);
    }
    read_project_file(&project_root.join(CONFIG_REL))
}

pub(crate) fn project_packs(project_root: &Path) -> Result<Option<toml::Value>> {
    Ok(read_project_config_at(project_root, &rimz_home())?.and_then(|config| config.packs))
}

/// The project config text at `project_root`, as the trust read accepted it, for the unread-key
/// check in `crate::config::project_key_notices`.
pub(crate) fn project_config_text(project_root: &Path) -> Result<Option<String>> {
    Ok(read_project_file_at(project_root, &rimz_home())?.map(|(text, _)| text))
}

#[cfg(test)]
fn read_project_config(path: &Path) -> Result<Option<ProjectConfig>> {
    Ok(read_project_file(path)?.map(|(_, config)| config))
}

fn read_project_file(path: &Path) -> Result<Option<(String, ProjectConfig)>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            check_project_config_removed_tables(path, &text)?;
            let config =
                toml::from_str::<ProjectConfig>(&text).map_err(|source| TrustErr::ConfigParse {
                    path: path.to_path_buf(),
                    diagnosis: Box::new(ConfigFileDiagnosis::from_toml_de(path, &text, &source)),
                })?;
            Ok(Some((text, config)))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(TrustErr::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn check_project_config_removed_tables(path: &Path, text: &str) -> Result<()> {
    let Ok(doc) = toml::from_str::<toml::Table>(text) else {
        return Ok(());
    };
    if doc.contains_key("layout") {
        return Err(TrustErr::RemovedProjectTable {
            path: path.to_path_buf(),
            detail: "`[layout]` (with `[[layout.initial_panes]]`) was removed — set `placement` under `[agents]` in ~/.rimz/config.toml and declare teams in <agents_home>/teams/<name>.md"
                .to_owned(),
        });
    }
    if let Some(detail) = crate::config::retired_agents_key(&doc) {
        return Err(TrustErr::RemovedProjectKey {
            path: path.to_path_buf(),
            detail,
        });
    }
    Ok(())
}

fn read_trust_record(path: &Path) -> Result<Option<TrustRecord>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let record =
                toml::from_str::<TrustRecord>(&text).map_err(|source| TrustErr::RecordParse {
                    path: path.to_path_buf(),
                    diagnosis: Box::new(ConfigFileDiagnosis::from_toml_de(path, &text, &source)),
                })?;
            Ok(Some(record))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(TrustErr::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn read_birth_prompt_dismissal(path: &Path) -> Result<Option<BirthPromptDismissal>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let record = toml::from_str::<BirthPromptDismissal>(&text).map_err(|source| {
                TrustErr::BirthPromptParse {
                    path: path.to_path_buf(),
                    diagnosis: Box::new(ConfigFileDiagnosis::from_toml_de(path, &text, &source)),
                }
            })?;
            Ok(Some(record))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(TrustErr::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn remove_birth_prompt_dismissal(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => tracing::warn!(
            path = %path.display(),
            error = %err,
            "failed to remove birth prompt dismissal after trust grant"
        ),
    }
}

/// Hash the executable surface — every field that can cause a process to run.
///
/// The hash input is canonical JSON over `ExecutableSurface`, so struct
/// field order is fixed, `BTreeMap` keys sort, and `Option::None` serializes
/// as `null`. Empty subagent profiles are omitted for compatibility with
/// grants made before that collection existed. The wire format is
/// `sha256:<hex>`. Changing this projection is a product-invariant change that must land alongside
/// a doc update in [`docs/internals/harness/trust.md`](../../docs/internals/harness/trust.md).
pub fn executable_surface_hash(config: &ProjectConfig) -> String {
    surface_snapshot(config).hash
}

struct SurfaceSnapshot {
    hash: String,
    json: String,
    value: Value,
}

fn surface_snapshot(config: &ProjectConfig) -> SurfaceSnapshot {
    let surface = ExecutableSurface::from(config);
    let json = serde_json::to_string(&surface).expect("ExecutableSurface serializes");
    let digest = Sha256::digest(json.as_bytes());
    let value = serde_json::from_str(&json).expect("ExecutableSurface parses as JSON value");
    SurfaceSnapshot {
        hash: format!("{HASH_PREFIX}{}", hex::encode(digest)),
        json,
        value,
    }
}

/// On-disk trust record at
/// `$RIMZ_HOME/trust/<workspace_id>/trust.toml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct TrustRecord {
    project_root: PathBuf,
    surface_hash: String,
    surface_json: String,
    granted_at: Timestamp,
}

/// One-time decline record for the fresh-room trust prompt.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct BirthPromptDismissal {
    dismissed_hash: String,
    dismissed_at: Timestamp,
}

/// Project config schema for the trust subsystem. Lenient on unknown keys, which deserialize
/// without affecting the hash, but exact on the command-running fields documented in
/// `docs/guide/security.md`. The project file's full shape, which decides the keys that warn as
/// unread, is `crate::config::project_file::ProjectFile`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    lsp: ProjectLsp,
    packs: Option<toml::Value>,
    pub agents: ProjectAgents,
    pub profiles: BTreeMap<String, ProjectProfile>,
    pub subagents: ProjectSubagents,
    pub tasks: BTreeMap<String, ProjectTask>,
    pub hooks: Vec<HookConfig>,
    pub env: BTreeMap<String, String>,
    /// `[accounts] <kind> = "<name>"`: which provider account a fresh room
    /// launches into. Hashed because it redirects every agent's credentials.
    pub accounts: RoomLogins,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct ProjectLsp {
    servers: BTreeMap<String, ProjectLspServer>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct ProjectLspServer {
    command: Vec<String>,
    init_options: Option<Value>,
    editor_check_on_save: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectSubagents {
    pub profiles: BTreeMap<String, ProjectProfile>,
}

impl ProjectConfig {
    fn agent_entries(&self) -> &[AgentConfig] {
        match &self.agents {
            ProjectAgents::Entries(entries) => entries,
            ProjectAgents::Table(_) | ProjectAgents::Empty => &[],
        }
    }

    fn teams(&self) -> &BTreeMap<String, Team> {
        match &self.agents {
            ProjectAgents::Entries(_) | ProjectAgents::Empty => {
                static EMPTY: std::sync::LazyLock<BTreeMap<String, Team>> =
                    std::sync::LazyLock::new(BTreeMap::new);
                &EMPTY
            }
            ProjectAgents::Table(table) => &table.teams,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(untagged)]
pub enum ProjectAgents {
    Entries(Vec<AgentConfig>),
    Table(ProjectAgentsTable),
    #[default]
    Empty,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectAgentsTable {
    pub teams: BTreeMap<String, Team>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub name: String,
    pub launch_command: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectProfile {
    /// Retired `agent` key kept raw so a non-string value still hashes and leaves trust status
    /// readable while the profile loader refuses that row alone.
    pub agent: Option<toml::Value>,
    pub harness: Option<String>,
    pub extends: Option<String>,
    pub skills: Option<Vec<crate::config::SkillName>>,
    pub mcps: Option<Vec<crate::config::McpName>>,
    pub mode: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(rename = "auto-compact")]
    pub auto_compact: Option<String>,
    #[serde(rename = "system-prompt-file")]
    pub system_prompt_file: Option<String>,
    #[serde(rename = "append-system-prompt-files")]
    pub append_system_prompt_files: Option<Vec<String>>,
    pub args: Option<String>,
    pub fast: Option<crate::agents::Toggle>,
    #[serde(rename = "code-mode")]
    pub code_mode: Option<crate::agents::Toggle>,
}

/// A project loop row as the trust hash reads it. Its command-executing fields stay raw TOML: a
/// mistyped one is the loop loader's to refuse for that row alone, and the hash covers the value
/// as written.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectTask {
    pub command: Option<toml::Value>,
    pub kind: Option<toml::Value>,
    pub target: Option<toml::Value>,
    pub args: Option<toml::Value>,
    pub worktree: Option<toml::Value>,
    pub root: Option<PathBuf>,
    pub timeout: Option<toml::Value>,
    // `at`, `every`, `signal`, and `match` are keys the loader refuses on a project row; they
    // stay hashed so a row that carries one still changes the hash it was granted under.
    pub at: Option<String>,
    pub every: Option<String>,
    pub cron: Option<String>,
    pub signal: Option<String>,
    #[serde(rename = "match")]
    pub matches: Option<BTreeMap<String, String>>,
    pub repeat: Option<toml::Value>,
    pub deadline: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct HookConfig {
    pub event: String,
    pub command: String,
}

/// Canonical projection of [`ProjectConfig`] into just the fields the trust
/// hash covers. Serialized as JSON so the byte order is stable across runs
/// (struct field order is fixed, `BTreeMap` keys sort, `Option::None`
/// serializes as `null`). The subagent profile collection is omitted when
/// empty to preserve the pre-collection wire.
#[derive(Serialize)]
struct ExecutableSurface<'a> {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lsp_servers: Vec<ExecutableLspServer<'a>>,
    agents: Vec<ExecutableAgent<'a>>,
    profiles: Vec<ExecutableProfile<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    subagent_profiles: Vec<ExecutableProfile<'a>>,
    teams: Vec<ExecutableTeam<'a>>,
    tasks: Vec<ExecutableTask<'a>>,
    hooks: Vec<ExecutableHook<'a>>,
    env: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    accounts: &'a RoomLogins,
}

#[derive(Serialize)]
struct ExecutableLspServer<'a> {
    name: &'a str,
    command: &'a [String],
    init_options: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    editor_check_on_save: Option<bool>,
}

#[derive(Serialize)]
struct ExecutableAgent<'a> {
    name: &'a str,
    launch_command: Option<&'a str>,
    env: &'a BTreeMap<String, String>,
}

fn serialize_retired_agent<S: serde::Serializer>(
    value: &Option<&toml::Value>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    match value {
        // A written `agent = ""` refuses its row while an absent key launches, so it must not
        // share the absent key's "". `NaN` and infinity also serialize as JSON null; all of those
        // rows refuse, so no launching row shares a hash with a refusing row.
        Some(toml::Value::String(raw)) if raw.is_empty() => serializer.serialize_unit(),
        Some(raw) => raw.serialize(serializer),
        None => serializer.serialize_str(""),
    }
}

#[derive(Serialize)]
struct ExecutableProfile<'a> {
    name: &'a str,
    #[serde(serialize_with = "serialize_retired_agent")]
    agent: Option<&'a toml::Value>,
    // `harness` and `extends` replace `agent`; serialized only when set, so
    // unconverted rows keep their pinned hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    harness: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extends: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skills: Option<&'a [crate::config::SkillName]>,
    // MCP servers shape provider argv; serialized only when set, so pinned
    // hashes hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    mcps: Option<&'a [crate::config::McpName]>,
    mode: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_compact: Option<&'a str>,
    system_prompt_file: Option<&'a str>,
    // Keep the legacy singular projection key so configs without fragments
    // retain their pinned executable-surface hash.
    #[serde(rename = "append_system_prompt_file")]
    append_system_prompt_files: Option<&'a [String]>,
    args: Option<&'a str>,
    // Fast shapes provider argv and cost, and an explicit off differs from
    // unset; serialized only when set, so pinned hashes hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    fast: Option<crate::agents::Toggle>,
    // Code mode shapes provider argv and env; serialized only when set, so
    // pinned hashes hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    code_mode: Option<crate::agents::Toggle>,
}

#[derive(Serialize)]
struct ExecutableTeam<'a> {
    name: &'a str,
    layout: Option<&'a str>,
    roles: Vec<ExecutableRole<'a>>,
    // The team prompt layer is skipped when absent so configs without it keep
    // their pinned hash; `scratch-files` is neither a prompt nor a command.
    #[serde(skip_serializing_if = "Option::is_none")]
    consensus_file: Option<String>,
    // Trait names, not repo files; skipped when empty so pinned hashes hold.
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    consensus: &'a [String],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    append_system_prompt_files: Vec<String>,
}

// `owns`, `flip-compact`, and profile/role `smart_compact` deliberately stay outside the
// executable projection: they shape RimZ policy, not a launched command.
#[derive(Serialize)]
struct ExecutableRole<'a> {
    role: &'a str,
    profile: &'a str,
    #[serde(skip_serializing_if = "<[crate::config::TeamSignalBinding]>::is_empty")]
    signals: &'a [crate::config::TeamSignalBinding],
    mode: Option<&'static str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_compact: Option<&'a str>,
    system_prompt_file: Option<String>,
    // Keep the legacy singular projection key so configs without fragments
    // retain their pinned executable-surface hash.
    #[serde(rename = "append_system_prompt_file")]
    append_system_prompt_files: Option<Vec<String>>,
    args: Option<&'a str>,
    // A role's `fast` override; serialized only when set, so pinned hashes hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    fast: Option<crate::agents::Toggle>,
}

#[derive(Serialize)]
struct ExecutableHook<'a> {
    event: &'a str,
    command: &'a str,
}

#[derive(Serialize)]
struct ExecutableTask<'a> {
    name: &'a str,
    command: Option<&'a toml::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'a toml::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'a toml::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    args: Option<&'a toml::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<&'a toml::Value>,
    timeout: Option<&'a toml::Value>,
    at: Option<&'a str>,
    every: Option<&'a str>,
    cron: Option<&'a str>,
    signal: Option<&'a str>,
    #[serde(rename = "match")]
    matches: Option<&'a BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat: Option<&'a toml::Value>,
}

fn permission_mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "auto",
        PermissionMode::AutoApprove => "auto-approve",
        PermissionMode::Ask => "ask",
        PermissionMode::Yolo => "yolo",
        PermissionMode::Plan => "plan",
    }
}

impl<'a> ExecutableProfile<'a> {
    fn from_profile(name: &'a str, p: &'a ProjectProfile) -> Self {
        Self {
            name,
            agent: p.agent.as_ref(),
            harness: p.harness.as_deref(),
            extends: p.extends.as_deref(),
            skills: p.skills.as_deref(),
            mcps: p.mcps.as_deref(),
            mode: p.mode.as_deref(),
            model: p.model.as_deref(),
            effort: p.effort.as_deref(),
            auto_compact: p.auto_compact.as_deref(),
            system_prompt_file: p.system_prompt_file.as_deref(),
            append_system_prompt_files: p.append_system_prompt_files.as_deref(),
            args: p.args.as_deref(),
            fast: p.fast,
            code_mode: p.code_mode,
        }
    }
}

impl<'a> From<&'a ProjectConfig> for ExecutableSurface<'a> {
    fn from(config: &'a ProjectConfig) -> Self {
        Self {
            lsp_servers: config
                .lsp
                .servers
                .iter()
                .map(|(name, server)| ExecutableLspServer {
                    name,
                    command: &server.command,
                    editor_check_on_save: server.editor_check_on_save,
                    init_options: server.init_options.as_ref().map(|value| {
                        // JSON values always serialize; recursively sorting also covers
                        // preserve_order builds.
                        let mut value = value.clone();
                        value.sort_all_objects();
                        value.to_string()
                    }),
                })
                .collect(),
            agents: config
                .agent_entries()
                .iter()
                .map(|a| ExecutableAgent {
                    name: a.name.as_str(),
                    launch_command: a.launch_command.as_deref(),
                    env: &a.env,
                })
                .collect(),
            profiles: config
                .profiles
                .iter()
                .map(|(name, p)| ExecutableProfile::from_profile(name.as_str(), p))
                .collect(),
            subagent_profiles: config
                .subagents
                .profiles
                .iter()
                .map(|(name, p)| ExecutableProfile::from_profile(name.as_str(), p))
                .collect(),
            teams: config
                .teams()
                .iter()
                .map(|(name, team)| ExecutableTeam {
                    name: name.as_str(),
                    layout: team.layout.as_deref(),
                    roles: team
                        .roles
                        .iter()
                        .map(|role| ExecutableRole {
                            role: role.role.as_str(),
                            profile: role.profile.as_str(),
                            signals: &role.signals,
                            mode: role.mode.map(permission_mode_name),
                            model: role.model.as_deref(),
                            effort: role.effort.as_deref(),
                            auto_compact: role.auto_compact.as_deref(),
                            system_prompt_file: role
                                .system_prompt_file
                                .as_ref()
                                .map(|path| path.origin().to_string_lossy().into_owned()),
                            append_system_prompt_files: (!role
                                .append_system_prompt_files
                                .is_empty())
                            .then(|| {
                                role.append_system_prompt_files
                                    .iter()
                                    .map(|path| path.origin().to_string_lossy().into_owned())
                                    .collect()
                            }),
                            args: role.args.as_deref(),
                            fast: role.fast,
                        })
                        .collect(),
                    consensus_file: team
                        .consensus_file
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned()),
                    consensus: &team.consensus,
                    append_system_prompt_files: team
                        .append_system_prompt_files
                        .iter()
                        .map(|path| path.origin().to_string_lossy().into_owned())
                        .collect(),
                })
                .collect(),
            tasks: config
                .tasks
                .iter()
                .map(|(name, task)| ExecutableTask {
                    name: name.as_str(),
                    command: task.command.as_ref(),
                    kind: task.kind.as_ref(),
                    target: task.target.as_ref(),
                    args: task.args.as_ref(),
                    worktree: task.worktree.as_ref(),
                    timeout: task.timeout.as_ref(),
                    at: task.at.as_deref(),
                    every: task.every.as_deref(),
                    cron: task.cron.as_deref(),
                    signal: task.signal.as_deref(),
                    matches: task.matches.as_ref(),
                    repeat: task.repeat.as_ref(),
                })
                .collect(),
            hooks: config
                .hooks
                .iter()
                .map(|h| ExecutableHook {
                    event: h.event.as_str(),
                    command: h.command.as_str(),
                })
                .collect(),
            env: &config.env,
            accounts: &config.accounts,
        }
    }
}

fn surface_diff_for_record(
    record_path: &Path,
    record: &TrustRecord,
    current: &Value,
) -> Result<Vec<SurfaceDiffEntry>> {
    let granted = serde_json::from_str::<Value>(&record.surface_json).map_err(|source| {
        TrustErr::RecordSurfaceJson {
            path: record_path.to_path_buf(),
            source,
        }
    })?;
    Ok(executable_surface_diff(&granted, current))
}

fn executable_surface_diff(granted: &Value, current: &Value) -> Vec<SurfaceDiffEntry> {
    let mut entries = Vec::new();
    diff_value(&mut Vec::new(), Some(granted), Some(current), &mut entries);
    entries
}

fn diff_value(
    path: &mut Vec<String>,
    granted: Option<&Value>,
    current: Option<&Value>,
    entries: &mut Vec<SurfaceDiffEntry>,
) {
    match (granted, current) {
        (Some(Value::Object(left)), Some(Value::Object(right))) => {
            let keys: BTreeSet<_> = left.keys().chain(right.keys()).collect();
            for key in keys {
                path.push(key.to_owned());
                diff_value(path, left.get(key), right.get(key), entries);
                path.pop();
            }
        }
        (Some(Value::Array(left)), Some(Value::Array(right))) => {
            for index in 0..left.len().max(right.len()) {
                path.push(format!("[{index}]"));
                diff_value(path, left.get(index), right.get(index), entries);
                path.pop();
            }
        }
        (Some(left), Some(right)) if left == right => {}
        (Some(left), Some(right)) => entries.push(SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: path.clone(),
            granted: Some(left.clone()),
            current: Some(right.clone()),
        }),
        (None, Some(right)) => push_missing(path, right, SurfaceDiffKind::Added, entries),
        (Some(left), None) => push_missing(path, left, SurfaceDiffKind::Removed, entries),
        (None, None) => {}
    }
}

fn push_missing(
    path: &mut Vec<String>,
    value: &Value,
    kind: SurfaceDiffKind,
    entries: &mut Vec<SurfaceDiffEntry>,
) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, child) in map {
                path.push(key.clone());
                push_missing(path, child, kind, entries);
                path.pop();
            }
        }
        Value::Array(values) if !values.is_empty() => {
            for (index, child) in values.iter().enumerate() {
                path.push(format!("[{index}]"));
                push_missing(path, child, kind, entries);
                path.pop();
            }
        }
        _ => entries.push(SurfaceDiffEntry {
            kind,
            path: path.clone(),
            granted: (kind != SurfaceDiffKind::Added).then(|| value.clone()),
            current: (kind == SurfaceDiffKind::Added).then(|| value.clone()),
        }),
    }
}

#[cfg(test)]
mod tests;
