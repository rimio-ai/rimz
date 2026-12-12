mod cache;
mod diff;
mod item;
mod privilege;
mod scan;
mod store;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;

use crate::config::ConfigFileDiagnosis;
use crate::disk::atomic;
use crate::disk::paths::rimz_home;
use crate::ids::{AgentKind, LoginName, WorkspaceId};

pub use diff::{
    BINARY_OR_LARGE_CHANGED, ItemDiff, SurfaceDiffEntry, SurfaceDiffKind, WorkflowFileDiff,
};
pub use item::{HeldItemRefusal, ItemId, ItemKind, ItemReport, ItemSelectorErr, ItemState};
pub use privilege::{
    ItemPrivilege, MachineProfileOrigin, MachineProfileRef, MachineProfileRelation,
    ProfilePrivilege, TaskPrivilege, TaskTailFlags, TeamSeatPrivilege, WorkflowEmbeddedPrivilege,
};
pub(crate) use scan::definition_item_id;
pub use store::LEGACY_TRUST_NOTICE;

#[cfg(any(test, feature = "testkit"))]
pub(crate) mod testkit {
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct TrustCounts {
        pub project_scans: u64,
        pub config_scans: u64,
        pub workflow_scans: u64,
        pub single_scans: u64,
        pub repo_file_reads: u64,
        pub hashes: u64,
        pub record_reads: u64,
        pub record_dir_scans: u64,
        pub privilege_extractions: u64,
    }

    impl TrustCounts {
        pub const fn total_scans(self) -> u64 {
            self.project_scans + self.config_scans + self.workflow_scans + self.single_scans
        }

        pub const fn delta(self, before: Self) -> Self {
            Self {
                project_scans: self.project_scans - before.project_scans,
                config_scans: self.config_scans - before.config_scans,
                workflow_scans: self.workflow_scans - before.workflow_scans,
                single_scans: self.single_scans - before.single_scans,
                repo_file_reads: self.repo_file_reads - before.repo_file_reads,
                hashes: self.hashes - before.hashes,
                record_reads: self.record_reads - before.record_reads,
                record_dir_scans: self.record_dir_scans - before.record_dir_scans,
                privilege_extractions: self.privilege_extractions - before.privilege_extractions,
            }
        }
    }

    static PROJECT_SCANS: AtomicU64 = AtomicU64::new(0);
    static CONFIG_SCANS: AtomicU64 = AtomicU64::new(0);
    static WORKFLOW_SCANS: AtomicU64 = AtomicU64::new(0);
    static SINGLE_SCANS: AtomicU64 = AtomicU64::new(0);
    static REPO_FILE_READS: AtomicU64 = AtomicU64::new(0);
    static HASHES: AtomicU64 = AtomicU64::new(0);
    static RECORD_READS: AtomicU64 = AtomicU64::new(0);
    static RECORD_DIR_SCANS: AtomicU64 = AtomicU64::new(0);
    static PRIVILEGE_EXTRACTIONS: AtomicU64 = AtomicU64::new(0);

    pub fn counts() -> TrustCounts {
        TrustCounts {
            project_scans: PROJECT_SCANS.load(Ordering::Relaxed),
            config_scans: CONFIG_SCANS.load(Ordering::Relaxed),
            workflow_scans: WORKFLOW_SCANS.load(Ordering::Relaxed),
            single_scans: SINGLE_SCANS.load(Ordering::Relaxed),
            repo_file_reads: REPO_FILE_READS.load(Ordering::Relaxed),
            hashes: HASHES.load(Ordering::Relaxed),
            record_reads: RECORD_READS.load(Ordering::Relaxed),
            record_dir_scans: RECORD_DIR_SCANS.load(Ordering::Relaxed),
            privilege_extractions: PRIVILEGE_EXTRACTIONS.load(Ordering::Relaxed),
        }
    }

    pub fn clear_cache() {
        super::cache::clear_cache();
    }

    pub(super) fn count_project_scan() {
        PROJECT_SCANS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_config_scan() {
        CONFIG_SCANS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_workflow_scan() {
        WORKFLOW_SCANS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_single_scan() {
        SINGLE_SCANS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_repo_file_read() {
        REPO_FILE_READS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_hash() {
        HASHES.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_record_read() {
        RECORD_READS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_record_dir_scan() {
        RECORD_DIR_SCANS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_privilege_extraction() {
        PRIVILEGE_EXTRACTIONS.fetch_add(1, Ordering::Relaxed);
    }
}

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
    pub config_diagnosis: Option<ConfigFileDiagnosis>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrustOffer {
    pub project_root: PathBuf,
    pub config_path: PathBuf,
    pub items: Vec<ItemReport>,
    pub offer_hash: String,
    pub legacy_notice_due: bool,
}

impl TrustOffer {
    fn item_ids(&self) -> Vec<ItemId> {
        self.items.iter().map(|item| item.id.clone()).collect()
    }
}

pub fn item_offer(project_root: &Path, ids: &[ItemId]) -> Result<Option<TrustOffer>> {
    item_offer_with_roots(project_root, &rimz_home(), ids)
}

fn item_offer_with_roots(
    project_root: &Path,
    config_root: &Path,
    ids: &[ItemId],
) -> Result<Option<TrustOffer>> {
    let report = status_with_roots(project_root, config_root)?;
    let selected = report
        .items
        .into_iter()
        .filter(|item| ids.contains(&item.id));
    Ok(build_offer(
        project_root,
        report.config_path,
        selected,
        report.legacy_notice_due,
    ))
}

pub fn grant_offer(offer: &TrustOffer) -> Result<TrustReport> {
    grant_offer_with_roots(&rimz_home(), offer)
}

fn grant_offer_with_roots(config_root: &Path, offer: &TrustOffer) -> Result<TrustReport> {
    grant_items_with_roots(&offer.project_root, config_root, &offer.item_ids())
}

fn birth_prompt_with_roots(project_root: &Path, config_root: &Path) -> Result<Option<TrustOffer>> {
    let report = status_with_roots(project_root, config_root)?;
    let Some(offer) = build_offer(
        project_root,
        report.config_path,
        report.items.into_iter(),
        report.legacy_notice_due,
    ) else {
        return Ok(None);
    };
    let dismissed = store::read_birth_prompt_dismissal(&store::birth_prompt_path(
        config_root,
        &report.workspace_id,
    ))?;
    if dismissed.is_some_and(|record| record.dismissed_hash == offer.offer_hash) {
        return Ok(None);
    }
    Ok(Some(offer))
}

fn dismiss_birth_prompt_offer_with_roots(
    project_root: &Path,
    config_root: &Path,
    offer: &TrustOffer,
) -> Result<()> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    store::write_birth_prompt_dismissal(config_root, &workspace_id, &offer.offer_hash)
}

fn build_offer(
    project_root: &Path,
    config_path: PathBuf,
    items: impl Iterator<Item = ItemReport>,
    legacy_notice_due: bool,
) -> Option<TrustOffer> {
    let pending: Vec<ItemReport> = items
        .filter(|item| {
            matches!(item.state, ItemState::New | ItemState::Changed)
                && item.current_digest.is_some()
        })
        .collect();
    if pending.is_empty() {
        return None;
    }
    let digests: BTreeMap<String, &str> = pending
        .iter()
        .filter_map(|item| {
            item.current_digest
                .as_deref()
                .map(|digest| (item.id.selector(), digest))
        })
        .collect();
    // BTreeMap<String, &str> always serializes to canonical JSON.
    let json = serde_json::to_string(&digests).expect("trust offer digest map serializes");
    let offer_hash = item::sha256_prefixed(json.as_bytes());
    Some(TrustOffer {
        project_root: project_root.to_path_buf(),
        config_path,
        items: pending,
        offer_hash,
        legacy_notice_due,
    })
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

#[cfg(test)]
pub(crate) fn revoke_item_for_test(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Result<TrustReport> {
    revoke_item_with_roots(project_root, config_root, id)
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
    let records = store::read_all_item_record_headers(config_root, &workspace_id)?;
    assemble_report(project_root, config_root, workspace_id, scanned, &records)
}

pub fn grant_with_roots(project_root: &Path, config_root: &Path) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let mut scanned = scan::scan_project(project_root, config_root);
    let mut records = store::read_all_item_record_headers(config_root, &workspace_id)?;
    let now = Timestamp::now();

    let ready_items: Vec<(ItemId, String, scan::ScanContent)> = scanned
        .items
        .iter()
        .filter_map(|(id, item)| match item {
            scan::ScannedItem::Ready {
                digest, content, ..
            } => Some((id.clone(), digest.clone(), content.clone())),
            scan::ScannedItem::Unreadable { .. } => None,
        })
        .collect();

    for (id, digest, content) in ready_items {
        let unchanged = records
            .get(&id)
            .is_some_and(|(_, existing)| existing.digest == digest);
        if unchanged {
            continue;
        }
        let (fresh_digest, granted_content) =
            match scan::materialize_item_content(&scanned, &id, &digest, &content) {
                Ok(materialized) => materialized,
                Err(_) => continue,
            };
        let record = store::ItemGrantRecord {
            project_root: project_root.to_path_buf(),
            item: id.clone(),
            digest: fresh_digest.clone(),
            granted_at: now,
            content: granted_content,
        };
        let path = store::write_item_record(config_root, &workspace_id, &record)?;
        if fresh_digest != digest
            && let Some(scan::ScannedItem::Ready {
                digest: scanned_digest,
                ..
            }) = scanned.items.get_mut(&id)
        {
            *scanned_digest = fresh_digest;
        }
        let header = Arc::new(store::ItemGrantHeader::from(&record));
        records.insert(id, (path, header));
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
    grant_items_with_roots(project_root, config_root, std::slice::from_ref(id))
}

fn grant_items_with_roots(
    project_root: &Path,
    config_root: &Path,
    ids: &[ItemId],
) -> Result<TrustReport> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let mut scanned = scan::scan_project(project_root, config_root);
    let mut records = store::read_all_item_record_headers(config_root, &workspace_id)?;
    let now = Timestamp::now();

    for id in ids {
        match scanned.items.get(id).cloned() {
            Some(scan::ScannedItem::Ready {
                digest, content, ..
            }) => {
                let (fresh_digest, granted_content) = scan::materialize_item_content(
                    &scanned, id, &digest, &content,
                )
                .map_err(|reason| TrustErr::UnreadableItem {
                    item: id.clone(),
                    reason,
                })?;
                let record = store::ItemGrantRecord {
                    project_root: project_root.to_path_buf(),
                    item: id.clone(),
                    digest: fresh_digest.clone(),
                    granted_at: now,
                    content: granted_content,
                };
                let path = store::write_item_record(config_root, &workspace_id, &record)?;
                if fresh_digest != digest
                    && let Some(scan::ScannedItem::Ready {
                        digest: scanned_digest,
                        ..
                    }) = scanned.items.get_mut(id)
                {
                    *scanned_digest = fresh_digest;
                }
                let header = Arc::new(store::ItemGrantHeader::from(&record));
                records.insert(id.clone(), (path, header));
            }
            Some(scan::ScannedItem::Unreadable { reason, .. }) => {
                return Err(TrustErr::UnreadableItem {
                    item: id.clone(),
                    reason,
                });
            }
            None => {
                if let Some(reason) = scanned.unreadable_scopes.get(&id.kind) {
                    return Err(TrustErr::UnreadableItem {
                        item: id.clone(),
                        reason: reason.clone(),
                    });
                } else if records.contains_key(id) {
                    return Err(TrustErr::RemovedItem { item: id.clone() });
                } else {
                    return Err(TrustErr::UnknownItem { item: id.clone() });
                }
            }
        }
    }

    let _ = store::remove_legacy_trust_file(config_root, &workspace_id)?;
    store::remove_birth_prompt_dismissal(&store::birth_prompt_path(config_root, &workspace_id));
    assemble_report(project_root, config_root, workspace_id, scanned, &records)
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
    let mut records = store::read_all_item_record_headers(config_root, &workspace_id)?;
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
    let Some(record) = store::read_item_record_header(&path)? else {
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
    records: &BTreeMap<ItemId, (PathBuf, Arc<store::ItemGrantHeader>)>,
) -> Result<TrustReport> {
    let mut items = scan::build_item_reports(&scanned, records)?;
    #[cfg(any(test, feature = "testkit"))]
    testkit::count_privilege_extraction();
    crate::config::trust_review::attach_item_privileges(
        project_root,
        config_root,
        scanned.config_doc.as_ref(),
        &scanned.workflow_folders,
        &mut items,
    );
    let granted_at = items.iter().filter_map(|item| item.granted_at).max();
    let record_dir = store::items_dir(config_root, &workspace_id);
    let legacy_notice_due = store::legacy_notice_due(config_root, &workspace_id);
    Ok(TrustReport {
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
        config_diagnosis: scanned.config_diagnosis,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RepoItemStatus {
    Granted,
    Held(HeldItemRefusal),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RepoTrustSnapshot {
    pub items: BTreeMap<ItemId, RepoItemStatus>,
    pub config_doc: Option<toml::Value>,
    pub workflow_folders: BTreeMap<String, PathBuf>,
    pub refused_workflows: BTreeMap<String, String>,
    pub unreadable_files: Vec<UnreadableRepoFile>,
    pub unreadable_scopes: BTreeMap<ItemKind, String>,
}

pub(crate) fn project_snapshot_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<RepoTrustSnapshot> {
    let scanned = scan::scan_project(project_root, config_root);
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let mut items = BTreeMap::new();
    for (id, item) in &scanned.items {
        let status = match item {
            scan::ScannedItem::Ready { digest, .. } => {
                let record = store::read_item_record_header(&store::item_record_path(
                    config_root,
                    &workspace_id,
                    id,
                ))?;
                match record {
                    Some(rec) if rec.digest == *digest => RepoItemStatus::Granted,
                    Some(_) => RepoItemStatus::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::Changed,
                        None,
                        Some(project_root.to_path_buf()),
                    )),
                    None => RepoItemStatus::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::New,
                        None,
                        Some(project_root.to_path_buf()),
                    )),
                }
            }
            scan::ScannedItem::Unreadable {
                reason,
                source_path,
            } => RepoItemStatus::Held(HeldItemRefusal::direct(
                id.clone(),
                ItemState::Unreadable,
                Some(scan::unreadable_reason(reason, source_path.as_deref())),
                Some(project_root.to_path_buf()),
            )),
        };
        items.insert(id.clone(), status);
    }
    for (kind, reason) in &scanned.unreadable_scopes {
        let kind_records =
            store::read_item_record_headers_for_kind(config_root, &workspace_id, *kind)?;
        for id in kind_records.keys() {
            if !items.contains_key(id) {
                items.insert(
                    id.clone(),
                    RepoItemStatus::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::Unreadable,
                        Some(reason.clone()),
                        Some(project_root.to_path_buf()),
                    )),
                );
            }
        }
    }
    Ok(RepoTrustSnapshot {
        items,
        config_doc: scanned.config_doc,
        workflow_folders: scanned.workflow_folders,
        refused_workflows: scanned.refused_workflows,
        unreadable_files: scanned.unreadable_files,
        unreadable_scopes: scanned.unreadable_scopes,
    })
}

pub(crate) struct ProjectTaskStatuses {
    pub config_doc: toml::Value,
    pub statuses: BTreeMap<ItemId, RepoItemStatus>,
    pub unreadable_scope: Option<String>,
}

pub(crate) fn project_config_value_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<toml::Value>> {
    scan::read_repo_config_value(project_root, config_root)
}

pub(crate) fn project_task_statuses_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<ProjectTaskStatuses>> {
    let Some((config_doc, extracted)) =
        scan::read_config_kind_strict(project_root, config_root, ItemKind::Task)?
    else {
        return Ok(None);
    };
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let mut statuses = BTreeMap::new();
    for (id, item) in extracted.items {
        let status = match item {
            cache::CachedConfigItem::Ready { digest } => {
                let record = store::read_item_record_header(&store::item_record_path(
                    config_root,
                    &workspace_id,
                    &id,
                ))?;
                match record {
                    Some(rec) if rec.digest == digest => RepoItemStatus::Granted,
                    Some(_) => RepoItemStatus::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::Changed,
                        None,
                        Some(project_root.to_path_buf()),
                    )),
                    None => RepoItemStatus::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::New,
                        None,
                        Some(project_root.to_path_buf()),
                    )),
                }
            }
            cache::CachedConfigItem::Unreadable { reason } => {
                RepoItemStatus::Held(HeldItemRefusal::direct(
                    id.clone(),
                    ItemState::Unreadable,
                    Some(reason),
                    Some(project_root.to_path_buf()),
                ))
            }
        };
        statuses.insert(id, status);
    }
    Ok(Some(ProjectTaskStatuses {
        config_doc,
        statuses,
        unreadable_scope: extracted.unreadable_scope,
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SeatPolicyConfigProbe {
    Hash([u8; 32]),
    Unreadable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SeatPolicyItemProbe {
    Ready {
        digest: String,
        granted: bool,
    },
    Unreadable {
        reason: String,
        granted_digest: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SeatPolicyRepoKey {
    config: Option<SeatPolicyConfigProbe>,
    items: BTreeMap<ItemId, SeatPolicyItemProbe>,
    unreadable_scopes: BTreeMap<ItemKind, String>,
    unreadable_scope_grants: BTreeMap<ItemId, String>,
    refused_workflows: BTreeMap<String, String>,
    refused_workflows_dir: Option<String>,
    unreadable_files: Vec<UnreadableRepoFile>,
    warnings: Vec<String>,
}

impl SeatPolicyRepoKey {
    pub(crate) fn probe(project_root: &Path, config_root: &Path) -> Result<Option<Self>> {
        if crate::disk::paths::holds_rimz_home(project_root, config_root) {
            return Ok(None);
        }
        let config_path = project_root.join(CONFIG_REL);
        let config = match cache::read_config_cached(&config_path) {
            Ok(Some(outcome)) => Some(SeatPolicyConfigProbe::Hash(outcome.raw_hash())),
            Ok(None) => None,
            Err(source) => Some(SeatPolicyConfigProbe::Unreadable(source.to_string())),
        };
        let scanned = scan::scan_seat_policy_items(project_root, config_root);
        if config.is_none()
            && scanned.items.is_empty()
            && scanned.unreadable_scopes.is_empty()
            && scanned.refused_workflows.is_empty()
            && scanned.refused_workflows_dir.is_none()
            && scanned.unreadable_files.is_empty()
            && scanned.warnings.is_empty()
        {
            return Ok(None);
        }
        let workspace_id = WorkspaceId::from_project_root(project_root);
        let mut items = BTreeMap::new();
        for (id, item) in &scanned.items {
            let path = store::item_record_path(config_root, &workspace_id, id);
            let record = store::read_item_record_header(&path)?;
            let probe = match item {
                scan::ScannedItem::Ready { digest, .. } => SeatPolicyItemProbe::Ready {
                    digest: digest.clone(),
                    granted: record.is_some_and(|rec| rec.digest == *digest),
                },
                scan::ScannedItem::Unreadable {
                    reason,
                    source_path,
                } => SeatPolicyItemProbe::Unreadable {
                    reason: scan::unreadable_reason(reason, source_path.as_deref()),
                    granted_digest: record.map(|rec| rec.digest.clone()),
                },
            };
            items.insert(id.clone(), probe);
        }
        let mut unreadable_scope_grants = BTreeMap::new();
        for kind in scanned.unreadable_scopes.keys() {
            let records =
                store::read_item_record_headers_for_kind(config_root, &workspace_id, *kind)?;
            for (id, (_, rec)) in records {
                if !items.contains_key(&id) {
                    unreadable_scope_grants.insert(id, rec.digest.clone());
                }
            }
        }
        Ok(Some(Self {
            config,
            items,
            unreadable_scopes: scanned.unreadable_scopes,
            unreadable_scope_grants,
            refused_workflows: scanned.refused_workflows,
            refused_workflows_dir: scanned.refused_workflows_dir,
            unreadable_files: scanned.unreadable_files,
            warnings: scanned.warnings,
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RepoWorkflowEntry {
    Granted(PathBuf),
    Held(HeldItemRefusal),
    Refused(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RepoWorkflowScan {
    pub entries: BTreeMap<String, RepoWorkflowEntry>,
    pub refused_dir: Option<String>,
    pub unreadable_files: Vec<UnreadableRepoFile>,
}

pub(crate) fn repo_workflow_scan_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<RepoWorkflowScan> {
    let scanned = scan::scan_workflows_only(project_root, config_root);
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let mut entries = BTreeMap::new();
    for (id, item) in &scanned.items {
        if id.kind != ItemKind::Workflow {
            continue;
        }
        let entry = match item {
            scan::ScannedItem::Ready {
                digest,
                source_path,
                ..
            } => {
                let record = store::read_item_record_header(&store::item_record_path(
                    config_root,
                    &workspace_id,
                    id,
                ))?;
                match (source_path, record) {
                    (Some(path), Some(record)) if record.digest == *digest => {
                        RepoWorkflowEntry::Granted(path.clone())
                    }
                    (_, Some(_)) => RepoWorkflowEntry::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::Changed,
                        None,
                        Some(project_root.to_path_buf()),
                    )),
                    (_, None) => RepoWorkflowEntry::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::New,
                        None,
                        Some(project_root.to_path_buf()),
                    )),
                }
            }
            scan::ScannedItem::Unreadable {
                reason,
                source_path,
            } => RepoWorkflowEntry::Held(HeldItemRefusal::direct(
                id.clone(),
                ItemState::Unreadable,
                Some(scan::unreadable_reason(reason, source_path.as_deref())),
                Some(project_root.to_path_buf()),
            )),
        };
        entries.insert(id.name.clone(), entry);
    }
    for (name, reason) in scanned.refused_workflows {
        entries
            .entry(name)
            .or_insert(RepoWorkflowEntry::Refused(reason));
    }
    if let Some(reason) = scanned.unreadable_scopes.get(&ItemKind::Workflow) {
        let records = store::read_item_record_headers_for_kind(
            config_root,
            &workspace_id,
            ItemKind::Workflow,
        )?;
        for id in records.keys() {
            if !entries.contains_key(&id.name) {
                entries.insert(
                    id.name.clone(),
                    RepoWorkflowEntry::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::Unreadable,
                        Some(reason.clone()),
                        Some(project_root.to_path_buf()),
                    )),
                );
            }
        }
    }
    Ok(RepoWorkflowScan {
        entries,
        refused_dir: scanned.refused_workflows_dir,
        unreadable_files: scanned.unreadable_files,
    })
}

pub fn birth_prompt(project_root: &Path) -> Result<Option<TrustOffer>> {
    birth_prompt_with_roots(project_root, &rimz_home())
}

pub fn dismiss_birth_prompt_offer(project_root: &Path, offer: &TrustOffer) -> Result<()> {
    dismiss_birth_prompt_offer_with_roots(project_root, &rimz_home(), offer)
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
    granted_roots_with_roots(&rimz_home())
}

pub(crate) fn granted_roots_with_roots(config_root: &Path) -> Result<Vec<PathBuf>> {
    store::granted_roots_with_config(config_root)
}

pub(crate) fn remove_item_grant_record(project_root: &Path, id: &ItemId) -> Result<()> {
    store::remove_item_grant_record_with_roots(project_root, &rimz_home(), id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgentEnv {
    Unconfigured,
    Apply(BTreeMap<String, String>),
    Held(HeldItemRefusal),
}

pub(crate) fn agent_env(project_root: &Path, kind: &str) -> Result<AgentEnv> {
    agent_env_with_roots(project_root, &rimz_home(), kind)
}

pub(crate) fn agent_env_with_roots(
    project_root: &Path,
    config_root: &Path,
    kind: &str,
) -> Result<AgentEnv> {
    let scanned = scan::scan_config_kind_only(project_root, config_root, ItemKind::Env);
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let id = ItemId::new(ItemKind::Env, kind);
    let record =
        store::read_item_record_header(&store::item_record_path(config_root, &workspace_id, &id))?;
    match (scanned.items.get(&id), record) {
        (
            Some(scan::ScannedItem::Unreadable {
                reason,
                source_path,
            }),
            _,
        ) => Ok(AgentEnv::Held(HeldItemRefusal::direct(
            id,
            ItemState::Unreadable,
            Some(scan::unreadable_reason(reason, source_path.as_deref())),
            Some(project_root.to_path_buf()),
        ))),
        (Some(scan::ScannedItem::Ready { digest, .. }), Some(rec)) if rec.digest == *digest => {
            let env = scanned
                .config_doc
                .as_ref()
                .map(|doc| scan::extract_kind_env(doc, kind))
                .unwrap_or_default();
            if env.is_empty() {
                Ok(AgentEnv::Unconfigured)
            } else {
                Ok(AgentEnv::Apply(env))
            }
        }
        (Some(scan::ScannedItem::Ready { .. }), Some(_)) => {
            Ok(AgentEnv::Held(HeldItemRefusal::direct(
                id,
                ItemState::Changed,
                None,
                Some(project_root.to_path_buf()),
            )))
        }
        (Some(scan::ScannedItem::Ready { .. }), None) => Ok(AgentEnv::Held(
            HeldItemRefusal::direct(id, ItemState::New, None, Some(project_root.to_path_buf())),
        )),
        (None, Some(_)) => {
            if let Some(reason) = scanned.unreadable_scopes.get(&ItemKind::Env) {
                Ok(AgentEnv::Held(HeldItemRefusal::direct(
                    id,
                    ItemState::Unreadable,
                    Some(reason.clone()),
                    Some(project_root.to_path_buf()),
                )))
            } else {
                Ok(AgentEnv::Unconfigured)
            }
        }
        (None, None) => Ok(AgentEnv::Unconfigured),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProjectLoginEntry {
    Apply(LoginName),
    Held(HeldItemRefusal),
    Invalid { path: PathBuf, detail: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProjectLogins {
    pub entries: BTreeMap<AgentKind, ProjectLoginEntry>,
    pub warning: Option<String>,
}

impl ProjectLogins {
    pub(crate) fn applied(&self, kind: &AgentKind) -> Option<&LoginName> {
        match self.entries.get(kind) {
            Some(ProjectLoginEntry::Apply(login)) => Some(login),
            _ => None,
        }
    }

    pub(crate) fn applied_entries(&self) -> impl Iterator<Item = (&AgentKind, &LoginName)> {
        self.entries.iter().filter_map(|(kind, entry)| match entry {
            ProjectLoginEntry::Apply(login) => Some((kind, login)),
            _ => None,
        })
    }

    #[cfg(test)]
    pub(crate) fn from_applied(logins: crate::ids::RoomLogins) -> Self {
        Self {
            entries: logins
                .into_iter()
                .map(|(kind, login)| (kind, ProjectLoginEntry::Apply(login)))
                .collect(),
            warning: None,
        }
    }
}

pub(crate) fn project_logins(project_root: &Path) -> Result<ProjectLogins> {
    project_logins_with_roots(project_root, &rimz_home())
}

pub(crate) fn project_logins_with_roots(
    project_root: &Path,
    config_root: &Path,
) -> Result<ProjectLogins> {
    let scanned = scan::scan_config_kind_only(project_root, config_root, ItemKind::Account);
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let warning = scanned.unreadable_scopes.get(&ItemKind::Account).cloned();
    let mut entries = BTreeMap::new();

    if let Some(reason) = &warning {
        let records = store::read_item_record_headers_for_kind(
            config_root,
            &workspace_id,
            ItemKind::Account,
        )?;
        for id in records.keys() {
            if !scanned.items.contains_key(id) {
                entries.insert(
                    AgentKind::new_unchecked(id.name.clone()),
                    ProjectLoginEntry::Held(HeldItemRefusal::direct(
                        id.clone(),
                        ItemState::Unreadable,
                        Some(reason.clone()),
                        Some(project_root.to_path_buf()),
                    )),
                );
            }
        }
    }

    let config_path = project_root.join(CONFIG_REL);
    if let Some(accounts) = scanned
        .config_doc
        .as_ref()
        .and_then(|doc| doc.get("accounts"))
        .and_then(toml::Value::as_table)
    {
        for (provider, value) in accounts {
            if value.is_table() {
                continue;
            }
            let kind = AgentKind::new_unchecked(provider.clone());
            let parsed_login = match value.as_str() {
                Some(raw) => raw.parse::<LoginName>().map_err(|err| err.to_string()),
                None => Err(format!(
                    "invalid type for `accounts.{provider}`: expected a login name string"
                )),
            };
            let login = match parsed_login {
                Ok(login) => login,
                Err(detail) => {
                    entries.insert(
                        kind,
                        ProjectLoginEntry::Invalid {
                            path: config_path.clone(),
                            detail,
                        },
                    );
                    continue;
                }
            };
            let id = ItemId::new(ItemKind::Account, provider);
            let entry = match scanned.items.get(&id) {
                Some(scan::ScannedItem::Ready { digest, .. }) => {
                    let record = store::read_item_record_header(&store::item_record_path(
                        config_root,
                        &workspace_id,
                        &id,
                    ))?;
                    match record {
                        Some(rec) if rec.digest == *digest => ProjectLoginEntry::Apply(login),
                        Some(_) => ProjectLoginEntry::Held(HeldItemRefusal::direct(
                            id,
                            ItemState::Changed,
                            None,
                            Some(project_root.to_path_buf()),
                        )),
                        None => ProjectLoginEntry::Held(HeldItemRefusal::direct(
                            id,
                            ItemState::New,
                            None,
                            Some(project_root.to_path_buf()),
                        )),
                    }
                }
                Some(scan::ScannedItem::Unreadable {
                    reason,
                    source_path,
                }) => ProjectLoginEntry::Held(HeldItemRefusal::direct(
                    id,
                    ItemState::Unreadable,
                    Some(scan::unreadable_reason(reason, source_path.as_deref())),
                    Some(project_root.to_path_buf()),
                )),
                None => continue,
            };
            entries.insert(kind, entry);
        }
    }

    Ok(ProjectLogins { entries, warning })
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
