mod bridge;
mod diff;
mod item;
mod scan;
mod store;

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Serialize;

use crate::config::ConfigFileDiagnosis;
use crate::disk::atomic;
use crate::disk::paths::rimz_home;
use crate::ids::WorkspaceId;

pub(crate) use bridge::{
    AgentEnv, ProjectLogins, blocked_project_logins, repo_workflows_with_roots,
};
pub use bridge::{BirthPromptOffer, RepoWorkflows, SurfaceSummary, room_trust_state_bridge};
pub use diff::{
    BINARY_OR_LARGE_CHANGED, ItemDiff, SurfaceDiffEntry, SurfaceDiffKind, WorkflowFileDiff,
};
pub use item::{ItemId, ItemKind, ItemReport, ItemSelectorErr, ItemState};
pub use store::LEGACY_TRUST_NOTICE;

const CONFIG_REL: &str = ".rimz/config.toml";
const WORKFLOWS_REL: &str = ".rimz/workflows";
const WORKFLOW_SCRIPT: &str = "workflow.js";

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
    #[error("cannot load {} — the file has a TOML error", display_path(path))]
    ConfigParse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error("cannot load {} — the file has a TOML error", display_path(path))]
    RecordParse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error("cannot load {} — the file has a TOML error", display_path(path))]
    BirthPromptParse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error(
        "parsing stored content json in trust record at {}: {source}",
        display_path(path)
    )]
    RecordSurfaceJson {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("serializing trust record: {0}")]
    RecordSerialize(#[source] toml::ser::Error),
    #[error("serializing birth prompt dismissal: {0}")]
    BirthPromptSerialize(#[source] toml::ser::Error),
    #[error("serializing folder trust dismissal: {0}")]
    FolderTrustSerialize(#[source] toml::ser::Error),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error("unknown trust item `{}`", item.display_escaped())]
    UnknownItem { item: ItemId },
    #[error(
        "item `{}` was removed from the repository; run `rimz trust revoke {}` or `rimz trust grant` to clear its record",
        item.display_escaped(),
        item.display_escaped()
    )]
    RemovedItem { item: ItemId },
    #[error(
        "item `{}` is unreadable and cannot be granted until readable: {}",
        item.display_escaped(),
        crate::packs::one_line(reason)
    )]
    UnreadableItem { item: ItemId, reason: String },
}

impl TrustErr {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustState {
    NoConfig,
    Untrusted,
    Trusted,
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

pub fn blocked_fix(state: TrustState) -> &'static str {
    match state {
        TrustState::Stale => {
            "the executable surface changed since your last grant\nreview the change with `rimz trust`, then approve with `rimz trust grant`"
        }
        _ => {
            "review the project's command paths with `rimz trust`, then approve with `rimz trust grant`"
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableRepoFile {
    pub path: PathBuf,
    pub workflow: Option<String>,
    pub reason: String,
}

impl UnreadableRepoFile {
    pub fn reason_message(&self) -> String {
        let reason = crate::packs::one_line(&self.reason);
        match &self.workflow {
            Some(workflow) => format!(
                "repository workflow '{}' withheld: {reason}",
                crate::packs::one_line(workflow)
            ),
            None => reason,
        }
    }
}

impl std::fmt::Display for UnreadableRepoFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = display_path(&self.path);
        let reason = crate::packs::one_line(&self.reason);
        match &self.workflow {
            Some(workflow) => write!(
                f,
                "repository workflow '{}' withheld: cannot read {path}: {reason}",
                crate::packs::one_line(workflow)
            ),
            None => write!(f, "cannot read {path}: {reason}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TrustReport {
    pub state: TrustState,
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    pub config_path: PathBuf,
    pub record_dir: PathBuf,
    pub items: Vec<ItemReport>,
    pub granted_at: Option<Timestamp>,
    pub definitions: Vec<String>,
    pub workflows: Vec<String>,
    pub unreadable_files: Vec<UnreadableRepoFile>,
    pub warnings: Vec<String>,
    pub legacy_notice_due: bool,
}

pub fn status(project_root: &Path) -> Result<TrustReport> {
    status_with_roots(project_root, &rimz_home())
}

pub fn grant(project_root: &Path) -> Result<TrustReport> {
    grant_with_roots(project_root, &rimz_home())
}

pub fn grant_item(project_root: &Path, id: &ItemId) -> Result<TrustReport> {
    grant_item_with_roots(project_root, &rimz_home(), id)
}

pub fn revoke(project_root: &Path) -> Result<TrustReport> {
    revoke_with_roots(project_root, &rimz_home())
}

pub fn revoke_item(project_root: &Path, id: &ItemId) -> Result<TrustReport> {
    revoke_item_with_roots(project_root, &rimz_home(), id)
}

pub fn is_item_granted(project_root: &Path, id: &ItemId) -> Result<bool> {
    is_item_granted_with_roots(project_root, &rimz_home(), id)
}

pub fn consume_legacy_notice(project_root: &Path) -> Result<bool> {
    consume_legacy_notice_with_roots(project_root, &rimz_home())
}

pub fn consume_legacy_notice_with_roots(project_root: &Path, config_root: &Path) -> Result<bool> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    store::remove_legacy_trust_file(config_root, &workspace_id)
}

pub fn status_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let scanned = scan::scan_project(project_root, config_root);
    let records = store::read_all_item_records(config_root, &workspace_id)?;
    assemble_report(project_root, config_root, workspace_id, scanned, &records)
}

pub fn grant_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let scanned = scan::scan_project(project_root, config_root);
    let mut records = store::read_all_item_records(config_root, &workspace_id)?;
    let now = Timestamp::now();

    for (id, item) in &scanned.items {
        let scan::ScannedItem::Ready {
            digest, content, ..
        } = item
        else {
            continue;
        };
        let unchanged = records
            .get(id)
            .is_some_and(|(_, existing)| existing.digest == *digest);
        if unchanged {
            continue;
        }
        let record = store::ItemGrantRecord {
            project_root: project_root.to_path_buf(),
            item: id.clone(),
            digest: digest.clone(),
            granted_at: now,
            content: content.clone(),
        };
        let path = store::write_item_record(config_root, &workspace_id, &record)?;
        records.insert(id.clone(), (path, record));
    }

    let removed_ids: Vec<ItemId> = records
        .keys()
        .filter(|id| {
            !scanned.items.contains_key(*id) && !scanned.unreadable_scopes.contains_key(&id.kind)
        })
        .cloned()
        .collect();
    for id in removed_ids {
        if let Some((path, _)) = records.remove(&id) {
            store::remove_item_record(&path)?;
        }
    }

    let _ = store::remove_legacy_trust_file(config_root, &workspace_id)?;
    store::remove_birth_prompt_dismissal(&store::birth_prompt_path(config_root, &workspace_id));

    assemble_report(project_root, config_root, workspace_id, scanned, &records)
}

pub fn grant_item_with_roots(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let scanned = scan::scan_project(project_root, config_root);
    let mut records = store::read_all_item_records(config_root, &workspace_id)?;

    match scanned.items.get(id) {
        Some(scan::ScannedItem::Ready {
            digest, content, ..
        }) => {
            let record = store::ItemGrantRecord {
                project_root: project_root.to_path_buf(),
                item: id.clone(),
                digest: digest.clone(),
                granted_at: Timestamp::now(),
                content: content.clone(),
            };
            let path = store::write_item_record(config_root, &workspace_id, &record)?;
            records.insert(id.clone(), (path, record));
            let _ = store::remove_legacy_trust_file(config_root, &workspace_id)?;
            store::remove_birth_prompt_dismissal(&store::birth_prompt_path(
                config_root,
                &workspace_id,
            ));
            assemble_report(project_root, config_root, workspace_id, scanned, &records)
        }
        Some(scan::ScannedItem::Unreadable { reason, .. }) => Err(TrustErr::UnreadableItem {
            item: id.clone(),
            reason: reason.clone(),
        }),
        None => {
            if let Some(reason) = scanned.unreadable_scopes.get(&id.kind) {
                Err(TrustErr::UnreadableItem {
                    item: id.clone(),
                    reason: reason.clone(),
                })
            } else if records.contains_key(id) {
                Err(TrustErr::RemovedItem { item: id.clone() })
            } else {
                Err(TrustErr::UnknownItem { item: id.clone() })
            }
        }
    }
}

pub fn revoke_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    store::remove_all_item_records(config_root, &workspace_id)?;
    let _ = store::remove_legacy_trust_file(config_root, &workspace_id)?;
    status_with_roots(project_root, config_root)
}

pub fn revoke_item_with_roots(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let scanned = scan::scan_project(project_root, config_root);
    let mut records = store::read_all_item_records(config_root, &workspace_id)?;
    if !scanned.items.contains_key(id) && !records.contains_key(id) {
        return Err(TrustErr::UnknownItem { item: id.clone() });
    }
    if let Some((path, _)) = records.remove(id) {
        store::remove_item_record(&path)?;
    }
    let _ = store::remove_legacy_trust_file(config_root, &workspace_id)?;
    assemble_report(project_root, config_root, workspace_id, scanned, &records)
}

pub fn is_item_granted_with_roots(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Result<bool> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let path = store::item_record_path(config_root, &workspace_id, id);
    let Some(record) = store::read_item_record(&path)? else {
        return Ok(false);
    };
    Ok(scan::scan_single_item_digest(project_root, config_root, id)
        .is_some_and(|digest| digest == record.digest))
}

fn assemble_report(
    project_root: &Path,
    config_root: &Path,
    workspace_id: WorkspaceId,
    scanned: scan::ScannedProject,
    records: &std::collections::BTreeMap<ItemId, (PathBuf, store::ItemGrantRecord)>,
) -> Result<TrustReport> {
    let items = scan::build_item_reports(&scanned, records)?;
    let state = room_trust_state_bridge(&items, scanned.has_unreadable_scope());
    let granted_at = items.iter().filter_map(|item| item.granted_at).max();
    let record_dir = store::items_dir(config_root, &workspace_id);
    let legacy_notice_due = store::legacy_notice_due(config_root, &workspace_id);
    Ok(TrustReport {
        state,
        workspace_id,
        project_root: project_root.to_path_buf(),
        config_path: project_root.join(CONFIG_REL),
        record_dir,
        items,
        granted_at,
        definitions: scanned.definitions,
        workflows: scanned.workflow_folders.into_keys().collect(),
        unreadable_files: scanned.unreadable_files,
        warnings: scanned.warnings,
        legacy_notice_due,
    })
}

pub fn repo_workflows(project_root: &Path) -> Result<RepoWorkflows> {
    repo_workflows_with_roots(project_root, &rimz_home())
}

pub fn birth_prompt(project_root: &Path) -> Result<Option<BirthPromptOffer>> {
    bridge::birth_prompt_with_roots(project_root, &rimz_home())
}

pub fn dismiss_birth_prompt_offer(project_root: &Path, offer: &BirthPromptOffer) -> Result<()> {
    bridge::dismiss_birth_prompt_offer_with_roots(project_root, &rimz_home(), offer)
}

pub fn dismissed_folder_trust_kinds(project_root: &Path) -> Vec<String> {
    store::read_folder_trust_dismissal(project_root, &rimz_home())
}

pub fn dismiss_folder_trust_prompt(project_root: &Path, kinds: &[String]) -> Result<()> {
    store::write_folder_trust_dismissal(project_root, &rimz_home(), kinds)
}

pub fn clear_folder_trust_dismissal(project_root: &Path) -> Result<()> {
    store::remove_folder_trust_dismissal(project_root, &rimz_home())
}

pub fn granted_roots() -> Result<Vec<PathBuf>> {
    store::granted_roots_with_config(&rimz_home())
}

pub(crate) fn agent_env(project_root: &Path, kind: &str) -> Result<AgentEnv> {
    bridge::agent_env_with_roots(project_root, &rimz_home(), kind)
}

pub(crate) fn project_logins(project_root: &Path) -> Result<ProjectLogins> {
    bridge::project_logins_with_roots(project_root, &rimz_home())
}

pub(crate) fn project_packs(project_root: &Path) -> Result<Option<toml::Value>> {
    Ok(scan::read_repo_config_value(project_root, &rimz_home())?
        .and_then(|value| value.get("packs").cloned()))
}

pub(crate) fn project_config_text(project_root: &Path) -> Result<Option<String>> {
    scan::read_repo_config_text(project_root, &rimz_home())
}

#[cfg(test)]
mod tests;
