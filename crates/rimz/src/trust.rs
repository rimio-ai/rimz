//! Project trust — the executable-surface hash and the grant record.
//!
//! Command-running config at `<project_root>/.rimz/config.toml`, repository
//! Markdown definitions under
//! `<project_root>/.rimz/{agents,subagents,teams,traits}/*.md`, and claiming
//! repository workflows under `<project_root>/.rimz/workflows/<name>/` are
//! inert until the workspace is trusted. A trust grant pins a SHA-256 of every
//! command-running field, hashed definition file, and hashed workflow file;
//! every later [`status`] call re-hashes the live surface and demotes the state
//! to `stale` when the hash drifts. That re-hash is the "auto-revoke" half of
//! the contract — no separate sweep is required.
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
const WORKFLOWS_REL: &str = ".rimz/workflows";
const WORKFLOW_SCRIPT: &str = "workflow.js";
const TRUST_SUBDIR: &str = "trust";
const TRUST_FILE: &str = "trust.toml";
const BIRTH_PROMPT_FILE: &str = "birth-prompt.toml";
const FOLDER_TRUST_PROMPT_FILE: &str = "folder-trust-prompt.toml";
const HASH_PREFIX: &str = "sha256:";
const SPECIAL_PREFIX: &str = "special:";

fn display_path(path: &Path) -> String {
    crate::packs::one_line(&path.display().to_string())
}

#[derive(Debug, thiserror::Error)]
pub enum TrustErr {
    #[error("cannot access {}: {source}", display_path(path))]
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
/// hash (`.rimz/config.toml`, repository Markdown definitions under
/// `.rimz/{agents,subagents,teams,traits}/*.md`, and claiming
/// `.rimz/workflows/<name>/` folders) and the on-disk grant record; never
/// written as state directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustState {
    /// None of `.rimz/config.toml`, repository Markdown definition files, or
    /// claiming `.rimz/workflows/<name>/` folders exists — the project has no
    /// executable surface.
    NoConfig,
    /// Executable surface present, no grant record on this machine.
    Untrusted,
    /// Executable surface present, grant record present, hashes match.
    Trusted,
    /// Executable surface present, grant record present, surface hash drifted.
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
    pub definitions: Vec<String>,
    pub workflows: Vec<String>,
}

/// Offer shown by a fresh interactive `rimz start` for a never-granted project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BirthPromptOffer {
    pub current_hash: String,
    pub has_config: bool,
    pub summary: SurfaceSummary,
}

/// Human summary of the project's executable surface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceSummary {
    pub lsp_servers: Vec<String>,
    pub task_names: Vec<String>,
    pub profiles: Vec<String>,
    pub subagent_profiles: Vec<String>,
    pub teams: Vec<String>,
    pub env_agents: Vec<String>,
    pub accounts: Vec<String>,
    pub definitions: Vec<String>,
    pub workflows: Vec<String>,
    pub hooks: usize,
}

/// Trust state and claiming repository workflow folders (`name -> dir`) at a project root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoWorkflows {
    pub state: TrustState,
    pub folders: BTreeMap<String, PathBuf>,
    pub(crate) refused: BTreeMap<String, String>,
    pub(crate) refused_dir: Option<String>,
}

/// Evaluate project trust and list claiming repository workflow folders at `project_root`.
pub fn repo_workflows(project_root: &Path) -> Result<RepoWorkflows> {
    repo_workflows_with_roots(project_root, &rimz_home())
}

/// Evaluate project trust and list claiming repository workflow folders at `project_root` against
/// an explicit RimZ config root.
pub(crate) fn repo_workflows_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<RepoWorkflows> {
    let loaded = load_project_surface(project_root, config_root)?;
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let record = read_trust_record(&trust_record_path(config_root, &workspace_id))?;
    let state = trust_state(
        loaded
            .surface
            .as_ref()
            .map(|surface| surface.snapshot.hash.as_str()),
        record.as_ref(),
    );
    let folders = loaded
        .surface
        .map_or_else(BTreeMap::new, |surface| surface.folders);
    Ok(RepoWorkflows {
        state,
        folders,
        refused: loaded.refused_workflows,
        refused_dir: loaded.refused_workflows_dir,
    })
}

impl SurfaceSummary {
    fn from_surface(
        config: Option<&ProjectConfig>,
        definitions: &[String],
        workflows: &BTreeMap<String, PathBuf>,
    ) -> Self {
        let mut summary = config.map_or_else(Self::default, Self::from_config);
        summary.definitions = definitions.to_vec();
        summary.workflows = workflows.keys().cloned().collect();
        summary
    }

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
            definitions: Vec::new(),
            workflows: Vec::new(),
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
/// when none of `.rimz/config.toml`, repository Markdown definition files, or
/// claiming `.rimz/workflows/<name>/` folders exists.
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

    let loaded = load_project_surface(project_root, config_root)?.surface;
    let current_hash = loaded.as_ref().map(|surface| surface.snapshot.hash.clone());
    let record = read_trust_record(&record_path)?;
    let state = trust_state(current_hash.as_deref(), record.as_ref());

    let surface_diff = match (&loaded, &record, state) {
        (Some(current), Some(record), TrustState::Stale) => Some(surface_diff_for_record(
            &record_path,
            record,
            &current.snapshot.value,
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
        definitions: loaded
            .as_ref()
            .map_or_else(Vec::new, |surface| surface.definitions.clone()),
        workflows: loaded.map_or_else(Vec::new, |surface| surface.folders.into_keys().collect()),
    })
}

pub(crate) fn grant_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let config_path = project_root.join(CONFIG_REL);
    let record_path = trust_record_path(config_root, &workspace_id);

    let Some(loaded) = load_project_surface(project_root, config_root)?.surface else {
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
            definitions: Vec::new(),
            workflows: Vec::new(),
        });
    };

    let current_surface = loaded.snapshot;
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
        definitions: loaded.definitions,
        workflows: loaded.folders.into_keys().collect(),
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
    let Some(loaded) = load_project_surface(project_root, config_root)?.surface else {
        return Ok(None);
    };
    if read_trust_record(&trust_record_path(config_root, &workspace_id))?.is_some() {
        return Ok(None);
    }
    if read_birth_prompt_dismissal(&birth_prompt_path(config_root, &workspace_id))?
        .is_some_and(|record| record.dismissed_hash == loaded.snapshot.hash)
    {
        return Ok(None);
    }
    Ok(Some(BirthPromptOffer {
        current_hash: loaded.snapshot.hash,
        has_config: loaded.config.is_some(),
        summary: SurfaceSummary::from_surface(
            loaded.config.as_ref(),
            &loaded.definitions,
            &loaded.folders,
        ),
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
    if let Some(detail) = crate::config::retired_project_agents_key(&doc) {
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

/// Hash the executable surface of `config` — every field that can cause a process to run.
///
/// The hash input is canonical JSON over `ExecutableSurface`, so struct
/// field order is fixed, `BTreeMap` keys sort, and `Option::None` serializes
/// as `null`. Empty `lsp_servers`, `subagent_profiles`, `accounts`,
/// `definitions`, and `workflows` collections are omitted for compatibility
/// with grants made before they existed. The wire format is `sha256:<hex>`.
/// Changing this projection is a product-invariant change that must land
/// alongside a doc update in
/// [`docs/internals/harness/trust.md`](../../docs/internals/harness/trust.md).
pub fn executable_surface_hash(config: &ProjectConfig) -> String {
    surface_snapshot(config, &BTreeMap::new(), &BTreeMap::new()).hash
}

struct SurfaceSnapshot {
    hash: String,
    json: String,
    value: Value,
}

struct LoadedSurface {
    config: Option<ProjectConfig>,
    definitions: Vec<String>,
    folders: BTreeMap<String, PathBuf>,
    snapshot: SurfaceSnapshot,
}

struct ProjectSurfaceLoad {
    surface: Option<LoadedSurface>,
    refused_workflows: BTreeMap<String, String>,
    refused_workflows_dir: Option<String>,
}

#[derive(Default)]
struct DiscoveredWorkflows {
    canon_rimz: Option<PathBuf>,
    folders: BTreeMap<String, PathBuf>,
    refused: BTreeMap<String, String>,
    refused_dir: Option<String>,
}

fn trust_state(current_hash: Option<&str>, record: Option<&TrustRecord>) -> TrustState {
    match (current_hash, record) {
        (None, _) => TrustState::NoConfig,
        (Some(_), None) => TrustState::Untrusted,
        (Some(now), Some(rec)) if rec.surface_hash == now => TrustState::Trusted,
        (Some(_), Some(_)) => TrustState::Stale,
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (a.canonicalize(), b.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

fn format_refused_workflow_link(path: &Path, link_target: &Path, reason: &str) -> String {
    format!(
        "repository workflow at {} links to {} ({reason})",
        display_path(path),
        display_path(link_target),
    )
}

fn load_project_surface(project_root: &Path, config_root: &Path) -> Result<ProjectSurfaceLoad> {
    let config = read_project_config_at(project_root, config_root)?;
    let definition_entries =
        crate::config::definitions::repo_definition_files(project_root, config_root)
            .map_err(|(path, source)| TrustErr::Io { path, source })?;
    let discovered = discover_repo_workflows(project_root, config_root)?;
    if config.is_none() && definition_entries.is_empty() && discovered.folders.is_empty() {
        return Ok(ProjectSurfaceLoad {
            surface: None,
            refused_workflows: discovered.refused,
            refused_workflows_dir: discovered.refused_dir,
        });
    }
    let definitions = hash_definition_files(&definition_entries)?;
    let workflows = hash_workflow_folders(discovered.canon_rimz.as_deref(), &discovered.folders)?;
    let snapshot = match config.as_ref() {
        Some(config) => surface_snapshot(config, &definitions, &workflows),
        None => surface_snapshot(&ProjectConfig::default(), &definitions, &workflows),
    };
    Ok(ProjectSurfaceLoad {
        surface: Some(LoadedSurface {
            config,
            definitions: definitions.into_keys().collect(),
            folders: discovered.folders,
            snapshot,
        }),
        refused_workflows: discovered.refused,
        refused_workflows_dir: discovered.refused_dir,
    })
}

fn hash_definition_files(
    entries: &[crate::config::definitions::RepoDefinitionEntry],
) -> Result<BTreeMap<String, String>> {
    use crate::config::definitions::RepoDefinitionEntry;

    let mut hashed = BTreeMap::new();
    for entry in entries {
        match entry {
            RepoDefinitionEntry::File {
                resolved,
                relative,
                symlink_target,
                ..
            } => {
                let meta = std::fs::metadata(resolved).map_err(|source| TrustErr::Io {
                    path: resolved.clone(),
                    source,
                })?;
                let digest = hash_file(resolved, &meta)?;
                let value = match symlink_target {
                    Some(link_target) => format_symlink("symlink-file", Some(&digest), link_target),
                    None => digest,
                };
                hashed.insert(relative.clone(), value);
            }
            RepoDefinitionEntry::Refused(refused) => {
                hashed.insert(
                    refused.relative.clone(),
                    format_symlink("symlink", None, &refused.symlink_target),
                );
            }
        }
    }
    Ok(hashed)
}

/// The one listing of claiming repository workflow folders at `project_root`.
///
/// Mirrors `packs::workflows::InstalledWorkflows::from_packs`: a subfolder
/// `<project_root>/.rimz/workflows/<name>/` claims `<name>` when `<name>` is
/// UTF-8, does not start with `.`, resolves inside the canonical repo `.rimz/`,
/// and holds `workflow.js` or `workflow.toml`. A `.rimz/workflows` directory or
/// folder symlink that resolves outside the canonical repo `.rimz/` (or dangles)
/// is recorded as refused without reading its target. Excluded when
/// `<project_root>/.rimz` is the RimZ home or its workflows directory is the
/// agents home's own workflows directory.
fn discover_repo_workflows(project_root: &Path, config_root: &Path) -> Result<DiscoveredWorkflows> {
    if crate::disk::paths::holds_rimz_home(project_root, config_root)
        || crate::disk::paths::holds_rimz_home(project_root, &crate::disk::paths::agents_home())
    {
        return Ok(DiscoveredWorkflows::default());
    }
    let dot_rimz = project_root.join(".rimz");
    let dot_meta = match std::fs::symlink_metadata(&dot_rimz) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DiscoveredWorkflows::default());
        }
        Err(source) => {
            return Err(TrustErr::Io {
                path: dot_rimz,
                source,
            });
        }
    };
    let canon_rimz = if dot_meta.file_type().is_symlink() {
        let link_target = std::fs::read_link(&dot_rimz).map_err(|source| TrustErr::Io {
            path: dot_rimz.clone(),
            source,
        })?;
        let canon_project = project_root.canonicalize().map_err(|source| TrustErr::Io {
            path: project_root.to_path_buf(),
            source,
        })?;
        match dot_rimz.canonicalize() {
            Ok(target) if target.starts_with(&canon_project) => match std::fs::metadata(&target) {
                Ok(meta) if meta.is_dir() => target,
                Ok(_) => return Ok(DiscoveredWorkflows::default()),
                Err(error) => {
                    return Ok(DiscoveredWorkflows {
                        refused_dir: Some(format_refused_workflow_link(
                            &dot_rimz,
                            &link_target,
                            &format!("symlink does not resolve inside the repository: {error}"),
                        )),
                        ..DiscoveredWorkflows::default()
                    });
                }
            },
            Ok(_) => {
                return Ok(DiscoveredWorkflows {
                    refused_dir: Some(format_refused_workflow_link(
                        &dot_rimz,
                        &link_target,
                        "links outside the repository; keep .rimz/ inside the repository",
                    )),
                    ..DiscoveredWorkflows::default()
                });
            }
            Err(error) => {
                return Ok(DiscoveredWorkflows {
                    refused_dir: Some(format_refused_workflow_link(
                        &dot_rimz,
                        &link_target,
                        &format!("symlink does not resolve inside the repository: {error}"),
                    )),
                    ..DiscoveredWorkflows::default()
                });
            }
        }
    } else if dot_meta.file_type().is_dir() {
        dot_rimz.canonicalize().map_err(|source| TrustErr::Io {
            path: dot_rimz.clone(),
            source,
        })?
    } else {
        return Ok(DiscoveredWorkflows::default());
    };

    let dir = project_root.join(WORKFLOWS_REL);
    let dir_meta = match std::fs::symlink_metadata(&dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DiscoveredWorkflows {
                canon_rimz: Some(canon_rimz),
                ..DiscoveredWorkflows::default()
            });
        }
        Err(source) => return Err(TrustErr::Io { path: dir, source }),
    };
    let read_target = if dir_meta.file_type().is_symlink() {
        let link_target = std::fs::read_link(&dir).map_err(|source| TrustErr::Io {
            path: dir.clone(),
            source,
        })?;
        match dir.canonicalize() {
            Ok(target) if target.starts_with(&canon_rimz) => match std::fs::metadata(&target) {
                Ok(meta) if meta.is_dir() => target,
                Ok(_) => {
                    return Ok(DiscoveredWorkflows {
                        canon_rimz: Some(canon_rimz),
                        refused_dir: Some(format_refused_workflow_link(
                            &dir,
                            &link_target,
                            "links to a non-directory; keep repository workflows in a directory \
                             inside .rimz/",
                        )),
                        ..DiscoveredWorkflows::default()
                    });
                }
                Err(error) => {
                    return Ok(DiscoveredWorkflows {
                        canon_rimz: Some(canon_rimz),
                        refused_dir: Some(format_refused_workflow_link(
                            &dir,
                            &link_target,
                            &format!("symlink does not resolve inside .rimz/: {error}"),
                        )),
                        ..DiscoveredWorkflows::default()
                    });
                }
            },
            Ok(_) => {
                return Ok(DiscoveredWorkflows {
                    canon_rimz: Some(canon_rimz),
                    refused_dir: Some(format_refused_workflow_link(
                        &dir,
                        &link_target,
                        "links outside .rimz/; keep repository workflows inside .rimz/",
                    )),
                    ..DiscoveredWorkflows::default()
                });
            }
            Err(error) => {
                return Ok(DiscoveredWorkflows {
                    canon_rimz: Some(canon_rimz),
                    refused_dir: Some(format_refused_workflow_link(
                        &dir,
                        &link_target,
                        &format!("symlink does not resolve inside .rimz/: {error}"),
                    )),
                    ..DiscoveredWorkflows::default()
                });
            }
        }
    } else {
        dir.clone()
    };

    if same_path(
        &read_target,
        &crate::disk::paths::workflows_dir_under(&crate::disk::paths::agents_home()),
    ) {
        return Ok(DiscoveredWorkflows {
            canon_rimz: Some(canon_rimz),
            ..DiscoveredWorkflows::default()
        });
    }
    let entries = match std::fs::read_dir(&read_target) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DiscoveredWorkflows {
                canon_rimz: Some(canon_rimz),
                ..DiscoveredWorkflows::default()
            });
        }
        Err(source) => return Err(TrustErr::Io { path: dir, source }),
    };
    let mut folders = BTreeMap::new();
    let mut refused = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|source| TrustErr::Io {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join(entry.file_name());
        let Some(name) = repo_workflow_name(&path) else {
            continue;
        };
        let file_type = entry.file_type().map_err(|source| TrustErr::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_symlink() {
            let link_target = std::fs::read_link(&path).map_err(|source| TrustErr::Io {
                path: path.clone(),
                source,
            })?;
            match path.canonicalize() {
                Ok(target) if target.starts_with(&canon_rimz) => {
                    if !target.is_dir() {
                        continue;
                    }
                    if !crate::disk::paths::workflow_spec_file(&target).is_file()
                        && !target.join(WORKFLOW_SCRIPT).is_file()
                    {
                        continue;
                    }
                    folders.insert(name, path);
                }
                Ok(_) => {
                    refused.insert(
                        name,
                        format_refused_workflow_link(
                            &path,
                            &link_target,
                            "links outside .rimz/; keep repository workflows inside .rimz/",
                        ),
                    );
                }
                Err(error) => {
                    refused.insert(
                        name,
                        format_refused_workflow_link(
                            &path,
                            &link_target,
                            &format!("symlink does not resolve inside .rimz/: {error}"),
                        ),
                    );
                }
            }
        } else if file_type.is_dir() {
            if !crate::disk::paths::workflow_spec_file(&path).is_file()
                && !path.join(WORKFLOW_SCRIPT).is_file()
            {
                continue;
            }
            folders.insert(name, path);
        }
    }
    Ok(DiscoveredWorkflows {
        canon_rimz: Some(canon_rimz),
        folders,
        refused,
        refused_dir: None,
    })
}

fn repo_workflow_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    (!name.starts_with('.')).then(|| name.to_owned())
}

fn hash_workflow_folders(
    canon_rimz: Option<&Path>,
    folders: &BTreeMap<String, PathBuf>,
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let mut hashed = BTreeMap::new();
    for (name, dir) in folders {
        let root = dir.canonicalize().map_err(|source| TrustErr::Io {
            path: dir.clone(),
            source,
        })?;
        if let Some(rimz) = canon_rimz
            && !root.starts_with(rimz)
        {
            continue;
        }
        let mut files = BTreeMap::new();
        hash_workflow_tree(&root, &root, "", &mut Vec::new(), &mut files)?;
        hashed.insert(name.clone(), files);
    }
    Ok(hashed)
}

/// Walk `from` with the same file set and symlink rule as `store::workflow_run::copy_tree`:
/// follow links resolving inside `root`, skip directory cycles already in `seen`, record every
/// symlink entry by its link text (whether followed or refused), fold the Unix executable bit into
/// file digests, and record special files (FIFO, socket, device) by kind without opening them.
fn hash_workflow_tree(
    root: &Path,
    from: &Path,
    rel_prefix: &str,
    seen: &mut Vec<PathBuf>,
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    seen.push(from.to_path_buf());
    let entries = std::fs::read_dir(from).map_err(|source| TrustErr::Io {
        path: from.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| TrustErr::Io {
            path: from.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let component = encode_workflow_component(&entry.file_name());
        let rel = if rel_prefix.is_empty() {
            component
        } else {
            format!("{rel_prefix}/{component}")
        };
        let link_meta = std::fs::symlink_metadata(&path).map_err(|source| TrustErr::Io {
            path: path.clone(),
            source,
        })?;
        let file_type = link_meta.file_type();
        if file_type.is_symlink() {
            let link_target = std::fs::read_link(&path).map_err(|source| TrustErr::Io {
                path: path.clone(),
                source,
            })?;
            match path.canonicalize() {
                Ok(target) if target.starts_with(root) => {
                    let target_meta =
                        std::fs::metadata(&target).map_err(|source| TrustErr::Io {
                            path: target.clone(),
                            source,
                        })?;
                    let target_type = target_meta.file_type();
                    if target_type.is_dir() {
                        files.insert(
                            rel.clone(),
                            format_symlink("symlink-dir", None, &link_target),
                        );
                        if !seen.contains(&target) {
                            hash_workflow_tree(root, &target, &rel, seen, files)?;
                        }
                    } else if target_type.is_file() {
                        let digest = hash_file(&target, &target_meta)?;
                        files.insert(
                            rel,
                            format_symlink("symlink-file", Some(&digest), &link_target),
                        );
                    } else {
                        let kind = special_file_kind(&target_type);
                        files.insert(
                            rel,
                            format_symlink("symlink-special", Some(kind), &link_target),
                        );
                    }
                }
                Ok(_) | Err(_) => {
                    files.insert(rel, format_symlink("symlink", None, &link_target));
                }
            }
        } else if file_type.is_dir() {
            hash_workflow_tree(root, &path, &rel, seen, files)?;
        } else if file_type.is_file() {
            files.insert(rel, hash_file(&path, &link_meta)?);
        } else {
            files.insert(
                rel,
                format!("{SPECIAL_PREFIX}{}", special_file_kind(&file_type)),
            );
        }
    }
    seen.pop();
    Ok(())
}

/// Encode one directory-entry name injectively for the `/`-joined workflow file key. Real entry
/// names never contain `/` and are non-empty, so a leading `/raw:<hex>` marks non-UTF-8 bytes
/// without colliding with any literal UTF-8 name at any depth.
fn encode_workflow_component(name: &std::ffi::OsStr) -> String {
    match name.to_str() {
        Some(valid) => valid.to_owned(),
        None => format!("/raw:{}", hex::encode(name.as_encoded_bytes())),
    }
}

fn format_symlink(prefix: &str, value: Option<&str>, target: &Path) -> String {
    match (value, target.to_str()) {
        (None, Some(utf8)) => format!("{prefix}:{utf8}"),
        (None, None) => format!(
            "{prefix}-raw:{}",
            hex::encode(target.as_os_str().as_encoded_bytes())
        ),
        (Some(val), Some(utf8)) => format!("{prefix}:{val}:{utf8}"),
        (Some(val), None) => format!(
            "{prefix}-raw:{val}:{}",
            hex::encode(target.as_os_str().as_encoded_bytes())
        ),
    }
}

fn special_file_kind(file_type: &std::fs::FileType) -> &'static str {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if file_type.is_fifo() {
            return "fifo";
        }
        if file_type.is_socket() {
            return "socket";
        }
        if file_type.is_char_device() {
            return "char-device";
        }
        if file_type.is_block_device() {
            return "block-device";
        }
    }
    #[cfg(not(unix))]
    let _ = file_type;
    "other"
}

fn hash_file(path: &Path, metadata: &std::fs::Metadata) -> Result<String> {
    use std::io::Read;

    let mut file = std::fs::File::open(path).map_err(|source| TrustErr::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf).map_err(|source| TrustErr::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = {
        let _ = metadata;
        false
    };
    let mode_suffix = if executable { "+x" } else { "" };
    Ok(format!(
        "{HASH_PREFIX}{}{mode_suffix}",
        hex::encode(hasher.finalize())
    ))
}

fn surface_snapshot(
    config: &ProjectConfig,
    definitions: &BTreeMap<String, String>,
    workflows: &BTreeMap<String, BTreeMap<String, String>>,
) -> SurfaceSnapshot {
    let surface = ExecutableSurface::from_parts(config, definitions, workflows);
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
    #[serde(rename = "each-worktree")]
    pub each_worktree: Option<toml::Value>,
    pub root: Option<PathBuf>,
    pub timeout: Option<toml::Value>,
    // `at`, `every`, `signal`, and `match` are keys the loader refuses on a project row; they
    // stay hashed so a row that carries one still changes the hash it was granted under.
    pub at: Option<String>,
    pub every: Option<String>,
    pub cron: Option<String>,
    pub when: Option<toml::Value>,
    #[serde(rename = "for")]
    pub hold: Option<toml::Value>,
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

/// Canonical projection of [`ProjectConfig`], repository Markdown definition
/// files, and claiming repository workflows into just the fields and file
/// digests the trust hash covers. Serialized as JSON so the byte order is
/// stable across runs (struct field order is fixed, `BTreeMap` keys sort,
/// `Option::None` serializes as `null`). Empty `lsp_servers`,
/// `subagent_profiles`, `accounts`, `definitions`, and `workflows` collections
/// are omitted to preserve existing grants.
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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    definitions: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    workflows: &'a BTreeMap<String, BTreeMap<String, String>>,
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
    #[serde(rename = "each-worktree", skip_serializing_if = "Option::is_none")]
    each_worktree: Option<&'a toml::Value>,
    timeout: Option<&'a toml::Value>,
    at: Option<&'a str>,
    every: Option<&'a str>,
    cron: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    when: Option<&'a toml::Value>,
    #[serde(rename = "for", skip_serializing_if = "Option::is_none")]
    hold: Option<&'a toml::Value>,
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

impl<'a> ExecutableSurface<'a> {
    fn from_parts(
        config: &'a ProjectConfig,
        definitions: &'a BTreeMap<String, String>,
        workflows: &'a BTreeMap<String, BTreeMap<String, String>>,
    ) -> Self {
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
                    each_worktree: task.each_worktree.as_ref(),
                    timeout: task.timeout.as_ref(),
                    at: task.at.as_deref(),
                    every: task.every.as_deref(),
                    cron: task.cron.as_deref(),
                    when: task.when.as_ref(),
                    hold: task.hold.as_ref(),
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
            definitions,
            workflows,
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
