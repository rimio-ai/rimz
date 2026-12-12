use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::config::ConfigFileDiagnosis;
use crate::disk::atomic::write_bytes_atomically;
use crate::ids::WorkspaceId;

pub(super) use super::cache::ItemGrantHeader;
use super::item::{ItemId, ItemKind, item_record_filename};
use super::{Result, TrustErr};

pub const LEGACY_TRUST_NOTICE: &str =
    "this RimZ version trusts per item; grant this repo once with `rimz trust grant`";

pub(super) const TRUST_SUBDIR: &str = "trust";
pub(super) const ITEMS_SUBDIR: &str = "items";
pub(super) const LEGACY_TRUST_FILE: &str = "trust.toml";
pub(super) const BIRTH_PROMPT_FILE: &str = "birth-prompt.toml";
pub(super) const FOLDER_TRUST_PROMPT_FILE: &str = "folder-trust-prompt.toml";
pub(super) const MAX_STORED_TEXT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ItemGrantRecord {
    pub project_root: PathBuf,
    pub item: ItemId,
    pub digest: String,
    pub granted_at: Timestamp,
    pub content: GrantedContent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case")]
pub(super) enum GrantedContent {
    Config {
        json: String,
    },
    File {
        mode: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        symlink_target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Workflow {
        files: BTreeMap<String, WorkflowFileSnapshot>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WorkflowFileSnapshot {
    pub digest: String,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct BirthPromptDismissal {
    pub dismissed_hash: String,
    pub dismissed_at: Timestamp,
}

#[derive(Serialize, Deserialize)]
struct FolderTrustDismissal {
    dismissed_kinds: Vec<String>,
    dismissed_at: Timestamp,
}

pub(super) fn project_record_path(
    config_root: &Path,
    workspace_id: &WorkspaceId,
    file: &str,
) -> PathBuf {
    config_root
        .join(TRUST_SUBDIR)
        .join(workspace_id.as_str())
        .join(file)
}

pub(super) fn items_dir(config_root: &Path, workspace_id: &WorkspaceId) -> PathBuf {
    project_record_path(config_root, workspace_id, ITEMS_SUBDIR)
}

pub(super) fn item_record_path(
    config_root: &Path,
    workspace_id: &WorkspaceId,
    id: &ItemId,
) -> PathBuf {
    items_dir(config_root, workspace_id).join(item_record_filename(id))
}

pub(super) fn legacy_trust_path(config_root: &Path, workspace_id: &WorkspaceId) -> PathBuf {
    project_record_path(config_root, workspace_id, LEGACY_TRUST_FILE)
}

pub(super) fn birth_prompt_path(config_root: &Path, workspace_id: &WorkspaceId) -> PathBuf {
    project_record_path(config_root, workspace_id, BIRTH_PROMPT_FILE)
}

pub(super) fn legacy_notice_due(config_root: &Path, workspace_id: &WorkspaceId) -> bool {
    legacy_trust_path(config_root, workspace_id).exists()
}

pub(super) fn remove_legacy_trust_file(
    config_root: &Path,
    workspace_id: &WorkspaceId,
) -> Result<bool> {
    let path = legacy_trust_path(config_root, workspace_id);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(TrustErr::Io { path, source }),
    }
}

pub(super) fn read_item_record(path: &Path) -> Result<Option<ItemGrantRecord>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            #[cfg(any(test, feature = "testkit"))]
            super::testkit::count_record_read();
            let record = toml::from_str::<ItemGrantRecord>(&text).map_err(|source| {
                TrustErr::RecordParse {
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

pub(super) fn read_item_record_header(path: &Path) -> Result<Option<Arc<ItemGrantHeader>>> {
    super::cache::read_item_record_header_cached(path)
}

pub(super) fn read_all_item_record_headers(
    config_root: &Path,
    workspace_id: &WorkspaceId,
) -> Result<BTreeMap<ItemId, (PathBuf, Arc<ItemGrantHeader>)>> {
    read_item_record_headers_filtered(config_root, workspace_id, None)
}

pub(super) fn read_item_record_headers_for_kind(
    config_root: &Path,
    workspace_id: &WorkspaceId,
    kind: ItemKind,
) -> Result<BTreeMap<ItemId, (PathBuf, Arc<ItemGrantHeader>)>> {
    read_item_record_headers_filtered(config_root, workspace_id, Some(kind))
}

fn read_item_record_headers_filtered(
    config_root: &Path,
    workspace_id: &WorkspaceId,
    kind: Option<ItemKind>,
) -> Result<BTreeMap<ItemId, (PathBuf, Arc<ItemGrantHeader>)>> {
    let dir = items_dir(config_root, workspace_id);
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_record_dir_scan();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(source) => return Err(TrustErr::Io { path: dir, source }),
    };
    let prefix = kind.map(|k| format!("{}-", k.as_str()));
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| TrustErr::Io {
            path: dir.clone(),
            source,
        })?;
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext == "toml") {
            continue;
        }
        if let Some(prefix) = &prefix
            && !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        {
            continue;
        }
        paths.push(path);
    }
    paths.sort();
    let mut records = BTreeMap::new();
    for path in paths {
        if let Some(header) = read_item_record_header(&path)? {
            if kind.is_some_and(|expected| header.item.kind != expected) {
                continue;
            }
            records.insert(header.item.clone(), (path, header));
        }
    }
    Ok(records)
}

pub(super) fn write_item_record(
    config_root: &Path,
    workspace_id: &WorkspaceId,
    record: &ItemGrantRecord,
) -> Result<PathBuf> {
    let path = item_record_path(config_root, workspace_id, &record.item);
    let text = toml::to_string_pretty(record).map_err(TrustErr::RecordSerialize)?;
    write_bytes_atomically(&path, text.as_bytes())?;
    super::cache::invalidate_record(&path);
    Ok(path)
}

pub(super) fn remove_item_record(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {
            super::cache::invalidate_record(path);
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            super::cache::invalidate_record(path);
            Ok(())
        }
        Err(source) => Err(TrustErr::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(super) fn remove_item_grant_record_with_roots(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Result<()> {
    let workspace_id = WorkspaceId::from_project_root(project_root);
    let path = item_record_path(config_root, &workspace_id, id);
    remove_item_record(&path)
}

pub(super) fn remove_all_item_records(
    config_root: &Path,
    workspace_id: &WorkspaceId,
) -> Result<()> {
    let dir = items_dir(config_root, workspace_id);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(TrustErr::Io { path: dir, source }),
    };
    for entry in entries {
        let entry = entry.map_err(|source| TrustErr::Io {
            path: dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "toml") {
            remove_item_record(&path)?;
        }
    }
    Ok(())
}

pub(super) fn granted_roots_with_config(config_root: &Path) -> Result<Vec<PathBuf>> {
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
        let items_path = match entry {
            Ok(entry) => entry.path().join(ITEMS_SUBDIR),
            Err(err) => {
                tracing::debug!(error = %err, "skipping unreadable project trust entry");
                continue;
            }
        };
        let item_entries = match std::fs::read_dir(&items_path) {
            Ok(item_entries) => item_entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::debug!(
                    path = %items_path.display(),
                    error = %err,
                    "skipping unreadable project trust items directory"
                );
                continue;
            }
        };
        for item_entry in item_entries {
            let path = match item_entry {
                Ok(entry) => entry.path(),
                Err(err) => {
                    tracing::debug!(error = %err, "skipping unreadable project trust item");
                    continue;
                }
            };
            if !path.extension().is_some_and(|ext| ext == "toml") {
                continue;
            }
            if !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("task-"))
            {
                continue;
            }
            match read_item_record_header(&path) {
                Ok(Some(record)) if record.item.kind == ItemKind::Task => {
                    roots.insert(record.project_root.clone());
                    break;
                }
                Ok(Some(_) | None) => {}
                Err(err) => {
                    tracing::debug!(
                        path = %path.display(),
                        error = %err,
                        "skipping unreadable project trust item record"
                    );
                }
            }
        }
    }
    Ok(roots.into_iter().collect())
}

pub(super) fn read_birth_prompt_dismissal(path: &Path) -> Result<Option<BirthPromptDismissal>> {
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

pub(super) fn write_birth_prompt_dismissal(
    config_root: &Path,
    workspace_id: &WorkspaceId,
    dismissed_hash: &str,
) -> Result<()> {
    let record = BirthPromptDismissal {
        dismissed_hash: dismissed_hash.to_owned(),
        dismissed_at: Timestamp::now(),
    };
    let text = toml::to_string_pretty(&record).map_err(TrustErr::BirthPromptSerialize)?;
    write_bytes_atomically(
        &birth_prompt_path(config_root, workspace_id),
        text.as_bytes(),
    )?;
    Ok(())
}

pub(super) fn remove_birth_prompt_dismissal(path: &Path) {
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

pub(super) fn read_folder_trust_dismissal(project_root: &Path, config_root: &Path) -> Vec<String> {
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

pub(super) fn write_folder_trust_dismissal(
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
    let text = toml::to_string_pretty(&record).map_err(TrustErr::FolderTrustSerialize)?;
    write_bytes_atomically(&path, text.as_bytes())?;
    Ok(())
}

pub(super) fn remove_folder_trust_dismissal(project_root: &Path, config_root: &Path) -> Result<()> {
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
