use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::ConfigFileDiagnosis;
use crate::config::definitions::{
    ContainedSymlink, RepoDefinitionEntry, SymlinkTarget, contained_symlink, encode_path_component,
    repo_definition_files, repo_dot_rimz,
};

use super::diff::diff_item_content;
use super::item::{
    HASH_PREFIX, ItemId, ItemKind, ItemReport, ItemState, sha256_prefixed, toml_to_canonical_json,
};
use super::store::{GrantedContent, ItemGrantRecord, MAX_STORED_TEXT_BYTES, WorkflowFileSnapshot};
use super::{
    CONFIG_REL, Result, TrustErr, UnreadableRepoFile, WORKFLOW_SCRIPT, WORKFLOWS_REL, display_path,
};

const SPECIAL_PREFIX: &str = "special:";

#[derive(Clone, Debug)]
pub(super) enum ScannedItem {
    Ready {
        digest: String,
        content: GrantedContent,
        source_path: Option<PathBuf>,
    },
    Unreadable {
        reason: String,
        source_path: Option<PathBuf>,
    },
}

#[derive(Default)]
pub(super) struct ScannedProject {
    pub items: BTreeMap<ItemId, ScannedItem>,
    pub unreadable_scopes: BTreeMap<ItemKind, String>,
    pub config_doc: Option<toml::Value>,
    pub config_diagnosis: Option<ConfigFileDiagnosis>,
    pub definitions: Vec<String>,
    pub workflow_folders: BTreeMap<String, PathBuf>,
    pub refused_workflows: BTreeMap<String, String>,
    pub refused_workflows_dir: Option<String>,
    pub unreadable_files: Vec<UnreadableRepoFile>,
    pub warnings: Vec<String>,
}

pub(super) fn read_repo_config_text(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<String>> {
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return Ok(None);
    }
    let path = project_root.join(CONFIG_REL);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(TrustErr::Io { path, source }),
    }
}

pub(super) fn read_repo_config_value(
    project_root: &Path,
    config_root: &Path,
) -> Result<Option<toml::Value>> {
    let Some(text) = read_repo_config_text(project_root, config_root)? else {
        return Ok(None);
    };
    let path = project_root.join(CONFIG_REL);
    let value = toml::from_str::<toml::Value>(&text).map_err(|source| TrustErr::ConfigParse {
        path: path.clone(),
        diagnosis: Box::new(ConfigFileDiagnosis::from_toml_de(&path, &text, &source)),
    })?;
    Ok(Some(value))
}

pub(super) fn scan_config_only(project_root: &Path, config_root: &Path) -> ScannedProject {
    let mut scanned = ScannedProject::default();
    scan_config_items(project_root, config_root, &mut scanned);
    scanned
}

pub(super) fn scan_workflows_only(project_root: &Path, config_root: &Path) -> ScannedProject {
    let mut scanned = ScannedProject::default();
    scan_workflow_items(project_root, config_root, &mut scanned);
    scanned
        .unreadable_files
        .sort_by(|left, right| (&left.path, &left.workflow).cmp(&(&right.path, &right.workflow)));
    scanned
}

pub(super) fn scan_seat_policy_items(project_root: &Path, config_root: &Path) -> ScannedProject {
    let mut scanned = ScannedProject::default();
    scan_definition_items(project_root, config_root, &mut scanned);
    scan_workflow_items(project_root, config_root, &mut scanned);
    scanned
        .unreadable_files
        .sort_by(|left, right| (&left.path, &left.workflow).cmp(&(&right.path, &right.workflow)));
    scanned
}

pub(super) fn unreadable_reason(reason: &str, source_path: Option<&Path>) -> String {
    let reason = crate::packs::one_line(reason);
    match source_path {
        Some(path) => format!("{}: {reason}", display_path(path)),
        None => reason,
    }
}

pub(super) fn extract_kind_env(doc: &toml::Value, kind: &str) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let Some(entries) = doc.get("agents").and_then(toml::Value::as_array) else {
        return env;
    };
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
    env
}

pub(super) fn scan_project(project_root: &Path, config_root: &Path) -> ScannedProject {
    let mut scanned = ScannedProject::default();
    scan_config_items(project_root, config_root, &mut scanned);
    scan_definition_items(project_root, config_root, &mut scanned);
    scan_workflow_items(project_root, config_root, &mut scanned);
    scanned.definitions.sort();
    scanned
        .unreadable_files
        .sort_by(|left, right| (&left.path, &left.workflow).cmp(&(&right.path, &right.workflow)));
    scanned
}

fn scan_config_items(project_root: &Path, config_root: &Path, scanned: &mut ScannedProject) {
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return;
    }
    let config_path = project_root.join(CONFIG_REL);
    let text = match std::fs::read_to_string(&config_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(source) => {
            let reason = format!("cannot read {}: {source}", display_path(&config_path));
            mark_config_scope_unreadable(scanned, &config_path, &source.to_string(), reason);
            return;
        }
    };
    let doc = match toml::from_str::<toml::Value>(&text) {
        Ok(doc) => doc,
        Err(source) => {
            let diagnosis = ConfigFileDiagnosis::from_toml_de(&config_path, &text, &source);
            let detail = crate::packs::one_line(&diagnosis.summary());
            let reason = format!("cannot parse {}: {detail}", display_path(&config_path),);
            scanned.config_diagnosis = Some(diagnosis);
            mark_config_scope_unreadable(scanned, &config_path, &detail, reason);
            return;
        }
    };
    extract_config_items(&doc, &config_path, scanned);
    scanned.config_doc = Some(doc);
}

fn mark_config_scope_unreadable(
    scanned: &mut ScannedProject,
    config_path: &Path,
    file_reason: &str,
    warning: String,
) {
    for kind in ItemKind::CONFIG_KINDS {
        scanned.unreadable_scopes.insert(kind, warning.clone());
    }
    scanned.unreadable_files.push(UnreadableRepoFile {
        path: config_path.to_path_buf(),
        workflow: None,
        reason: file_reason.to_owned(),
    });
    scanned.warnings.push(warning);
}

fn extract_config_items(doc: &toml::Value, config_path: &Path, scanned: &mut ScannedProject) {
    if let Some(tasks_value) = doc.get("tasks") {
        if let Some(tasks) = tasks_value.as_table() {
            for (name, row) in tasks {
                let (json, _) = toml_to_canonical_json(row);
                let digest = sha256_prefixed(json.as_bytes());
                scanned.items.insert(
                    ItemId::new(ItemKind::Task, name),
                    ScannedItem::Ready {
                        digest,
                        content: GrantedContent::Config { json },
                        source_path: Some(config_path.to_path_buf()),
                    },
                );
            }
        } else {
            let reason = format!(
                "{}: invalid type for `tasks`: expected a table",
                display_path(config_path)
            );
            scanned
                .unreadable_scopes
                .insert(ItemKind::Task, reason.clone());
            scanned.warnings.push(reason);
        }
    }

    if let Some(lsp_value) = doc.get("lsp") {
        if let Some(lsp_table) = lsp_value.as_table() {
            if let Some(servers_value) = lsp_table.get("servers") {
                if let Some(servers) = servers_value.as_table() {
                    for (name, row) in servers {
                        let (json, _) = toml_to_canonical_json(row);
                        let digest = sha256_prefixed(json.as_bytes());
                        scanned.items.insert(
                            ItemId::new(ItemKind::Lsp, name),
                            ScannedItem::Ready {
                                digest,
                                content: GrantedContent::Config { json },
                                source_path: Some(config_path.to_path_buf()),
                            },
                        );
                    }
                } else {
                    let reason = format!(
                        "{}: invalid type for `lsp.servers`: expected a table",
                        display_path(config_path)
                    );
                    scanned
                        .unreadable_scopes
                        .insert(ItemKind::Lsp, reason.clone());
                    scanned.warnings.push(reason);
                }
            }
        } else {
            let reason = format!(
                "{}: invalid type for `lsp`: expected a table",
                display_path(config_path)
            );
            scanned
                .unreadable_scopes
                .insert(ItemKind::Lsp, reason.clone());
            scanned.warnings.push(reason);
        }
    }

    if let Some(agents_value) = doc.get("agents")
        && let Some(entries) = agents_value.as_array()
    {
        let (merged, bad_kinds) = merge_agent_env_tables(entries);
        for (kind_name, reason) in bad_kinds {
            scanned.items.insert(
                ItemId::new(ItemKind::Env, &kind_name),
                ScannedItem::Unreadable {
                    reason: reason.clone(),
                    source_path: Some(config_path.to_path_buf()),
                },
            );
            scanned.warnings.push(format!(
                "{}: env:{}: {reason}",
                display_path(config_path),
                crate::packs::one_line(&kind_name),
            ));
        }
        for (kind_name, env_table) in merged {
            let id = ItemId::new(ItemKind::Env, &kind_name);
            if scanned.items.contains_key(&id) {
                continue;
            }
            let (json, _) = toml_to_canonical_json(&toml::Value::Table(env_table));
            let digest = sha256_prefixed(json.as_bytes());
            scanned.items.insert(
                id,
                ScannedItem::Ready {
                    digest,
                    content: GrantedContent::Config { json },
                    source_path: Some(config_path.to_path_buf()),
                },
            );
        }
    }

    if let Some(accounts_value) = doc.get("accounts") {
        if let Some(accounts) = accounts_value.as_table() {
            for (provider, value) in accounts {
                if value.is_table() {
                    continue;
                }
                let (json, _) = toml_to_canonical_json(value);
                let digest = sha256_prefixed(json.as_bytes());
                scanned.items.insert(
                    ItemId::new(ItemKind::Account, provider),
                    ScannedItem::Ready {
                        digest,
                        content: GrantedContent::Config { json },
                        source_path: Some(config_path.to_path_buf()),
                    },
                );
            }
        } else {
            let reason = format!(
                "{}: invalid type for `accounts`: expected a table",
                display_path(config_path)
            );
            scanned
                .unreadable_scopes
                .insert(ItemKind::Account, reason.clone());
            scanned.warnings.push(reason);
        }
    }
}

fn merge_agent_env_tables(
    entries: &[toml::Value],
) -> (
    BTreeMap<String, toml::map::Map<String, toml::Value>>,
    BTreeMap<String, String>,
) {
    let mut merged: BTreeMap<String, toml::map::Map<String, toml::Value>> = BTreeMap::new();
    let mut bad_kinds: BTreeMap<String, String> = BTreeMap::new();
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
        let Some(env_value) = table.get("env") else {
            continue;
        };
        let Some(env_table) = env_value.as_table() else {
            bad_kinds.insert(
                name.to_owned(),
                "invalid type for `agents[].env`: expected a table".to_owned(),
            );
            continue;
        };
        if env_table.is_empty() {
            continue;
        }
        let target = merged.entry(name.to_owned()).or_default();
        for (key, value) in env_table {
            target.insert(key.clone(), value.clone());
        }
    }
    (merged, bad_kinds)
}

fn definition_item_name(namespace: &str, relative: &str) -> String {
    let prefix = format!("{namespace}/");
    let stripped = relative.strip_prefix(&prefix).unwrap_or(relative);
    stripped.strip_suffix(".md").unwrap_or(stripped).to_owned()
}

pub(crate) fn definition_item_id(kind: crate::packs::ItemType, relative: &str) -> Option<ItemId> {
    let item_kind = ItemKind::from_definition_item_type(kind)?;
    let namespace = item_kind.definition_namespace()?;
    Some(ItemId::new(
        item_kind,
        definition_item_name(namespace, relative),
    ))
}

fn scan_definition_items(project_root: &Path, config_root: &Path, scanned: &mut ScannedProject) {
    let entries = match repo_definition_files(project_root, config_root) {
        Ok(entries) => entries,
        Err((path, source)) => {
            let reason = format!("cannot read {}: {source}", display_path(&path));
            for kind in ItemKind::DEFINITION_KINDS {
                scanned.unreadable_scopes.insert(kind, reason.clone());
            }
            scanned.unreadable_files.push(UnreadableRepoFile {
                path,
                workflow: None,
                reason: source.to_string(),
            });
            scanned.warnings.push(reason);
            return;
        }
    };

    for entry in entries {
        match entry {
            RepoDefinitionEntry::File {
                kind,
                path,
                resolved,
                relative,
                symlink_target,
            } => {
                let Some(id) = definition_item_id(kind, &relative) else {
                    continue;
                };
                match std::fs::metadata(&resolved)
                    .and_then(|meta| read_and_hash_file(&resolved, &meta))
                {
                    Ok((file_digest, file_mode, text)) => {
                        let (digest, mode, link_text) = match symlink_target {
                            Some(link_target) => (
                                format_symlink("symlink-file", Some(&file_digest), &link_target),
                                if file_mode == "file+x" {
                                    "symlink-file+x".to_owned()
                                } else {
                                    "symlink-file".to_owned()
                                },
                                Some(link_target.display().to_string()),
                            ),
                            None => (file_digest, file_mode, None),
                        };
                        scanned.definitions.push(relative);
                        scanned.items.insert(
                            id,
                            ScannedItem::Ready {
                                digest,
                                content: GrantedContent::File {
                                    mode,
                                    symlink_target: link_text,
                                    text,
                                },
                                source_path: Some(path),
                            },
                        );
                    }
                    Err(source) => {
                        let reason = source.to_string();
                        scanned.unreadable_files.push(UnreadableRepoFile {
                            path: path.clone(),
                            workflow: None,
                            reason: reason.clone(),
                        });
                        scanned.items.insert(
                            id,
                            ScannedItem::Unreadable {
                                reason,
                                source_path: Some(path),
                            },
                        );
                    }
                }
            }
            RepoDefinitionEntry::Refused {
                path,
                reason,
                symlink_target,
                ..
            } => {
                scanned.warnings.push(format!(
                    "repository definition at {} links to {} ({})",
                    display_path(&path),
                    display_path(&symlink_target),
                    crate::packs::one_line(&reason),
                ));
            }
            RepoDefinitionEntry::Unreadable {
                kind,
                is_file,
                path,
                relative,
                reason,
            } => {
                let Some(item_kind) = ItemKind::from_definition_item_type(kind) else {
                    continue;
                };
                scanned.unreadable_files.push(UnreadableRepoFile {
                    path: path.clone(),
                    workflow: None,
                    reason: reason.clone(),
                });
                if is_file {
                    let Some(id) = definition_item_id(kind, &relative) else {
                        continue;
                    };
                    scanned.items.insert(
                        id,
                        ScannedItem::Unreadable {
                            reason,
                            source_path: Some(path),
                        },
                    );
                } else {
                    let warning = format!(
                        "cannot read {}: {}",
                        display_path(&path),
                        crate::packs::one_line(&reason)
                    );
                    scanned.unreadable_scopes.insert(item_kind, warning.clone());
                    scanned.warnings.push(warning);
                }
            }
        }
    }
}

enum WorkflowClaim {
    Claims,
    NoClaim,
    Unreadable(std::io::Error),
}

fn probe_workflow_claim(dir: &Path) -> WorkflowClaim {
    let mut unreadable = None;
    for path in [
        crate::disk::paths::workflow_spec_file(dir),
        dir.join(WORKFLOW_SCRIPT),
    ] {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => return WorkflowClaim::Claims,
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                unreadable.get_or_insert(err);
            }
        }
    }
    match unreadable {
        Some(err) => WorkflowClaim::Unreadable(err),
        None => WorkflowClaim::NoClaim,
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

fn repo_workflow_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    (!name.starts_with('.')).then(|| name.to_owned())
}

fn record_unreadable_workflow(
    scanned: &mut ScannedProject,
    name: String,
    path: PathBuf,
    source: &std::io::Error,
) {
    let detail = format!("cannot read {}: {source}", display_path(&path));
    scanned.refused_workflows.insert(name.clone(), detail);
    scanned.unreadable_files.push(UnreadableRepoFile {
        path: path.clone(),
        workflow: Some(name.clone()),
        reason: source.to_string(),
    });
    scanned.items.insert(
        ItemId::new(ItemKind::Workflow, name),
        ScannedItem::Unreadable {
            reason: source.to_string(),
            source_path: Some(path),
        },
    );
}

fn mark_workflows_scope_unreadable(
    scanned: &mut ScannedProject,
    dir: &Path,
    file_reason: &str,
    warning: String,
) {
    scanned
        .unreadable_scopes
        .insert(ItemKind::Workflow, warning.clone());
    scanned.refused_workflows_dir = Some(warning.clone());
    scanned.unreadable_files.push(UnreadableRepoFile {
        path: dir.to_path_buf(),
        workflow: None,
        reason: file_reason.to_owned(),
    });
    scanned.warnings.push(warning);
}

fn scan_workflow_items(project_root: &Path, config_root: &Path, scanned: &mut ScannedProject) {
    let canon_rimz = match repo_dot_rimz(project_root, config_root) {
        Ok(Some((_, canon_rimz))) => canon_rimz,
        Ok(None) => return,
        Err((path, source)) => {
            let reason = format!("cannot read {}: {source}", display_path(&path));
            scanned
                .unreadable_scopes
                .insert(ItemKind::Workflow, reason.clone());
            scanned.refused_workflows_dir = Some(reason);
            return;
        }
    };

    let dir = project_root.join(WORKFLOWS_REL);
    let dir_meta = match std::fs::symlink_metadata(&dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(source) => {
            let warning = format!("cannot read {}: {source}", display_path(&dir));
            mark_workflows_scope_unreadable(scanned, &dir, &source.to_string(), warning);
            return;
        }
    };
    let read_target = if dir_meta.file_type().is_symlink() {
        match contained_symlink(
            &dir,
            &canon_rimz,
            SymlinkTarget::Dir,
            ".rimz/",
            "repository workflows",
        ) {
            Ok(ContainedSymlink::Contained { target, .. }) => target,
            Ok(ContainedSymlink::Refused {
                link_target,
                reason,
            }) => {
                let msg = format_refused_workflow_link(&dir, &link_target, &reason);
                scanned.refused_workflows_dir = Some(msg.clone());
                scanned.warnings.push(msg);
                return;
            }
            Err((err_path, source)) => {
                let warning = format!("cannot read {}: {source}", display_path(&err_path));
                mark_workflows_scope_unreadable(scanned, &err_path, &source.to_string(), warning);
                return;
            }
        }
    } else {
        dir.clone()
    };

    if same_path(
        &read_target,
        &crate::disk::paths::workflows_dir_under(&crate::disk::paths::agents_home()),
    ) {
        return;
    }

    let entries = match std::fs::read_dir(&read_target) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(source) => {
            let warning = format!("cannot read {}: {source}", display_path(&dir));
            mark_workflows_scope_unreadable(scanned, &dir, &source.to_string(), warning);
            return;
        }
    };

    let mut candidates = BTreeMap::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(source) => {
                let warning = format!("cannot read {}: {source}", display_path(&dir));
                mark_workflows_scope_unreadable(scanned, &dir, &source.to_string(), warning);
                return;
            }
        };
        let path = dir.join(entry.file_name());
        let Some(name) = repo_workflow_name(&path) else {
            continue;
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(source) => {
                record_unreadable_workflow(scanned, name, path, &source);
                continue;
            }
        };
        if file_type.is_symlink() {
            match contained_symlink(
                &path,
                &canon_rimz,
                SymlinkTarget::Any,
                ".rimz/",
                "repository workflows",
            ) {
                Ok(ContainedSymlink::Contained { target, .. }) => {
                    if !target.is_dir() {
                        continue;
                    }
                    match probe_workflow_claim(&target) {
                        WorkflowClaim::Claims => {
                            candidates.insert(name, path);
                        }
                        WorkflowClaim::NoClaim => continue,
                        WorkflowClaim::Unreadable(source) => {
                            record_unreadable_workflow(scanned, name, path, &source);
                        }
                    }
                }
                Ok(ContainedSymlink::Refused {
                    link_target,
                    reason,
                }) => {
                    let msg = format_refused_workflow_link(&path, &link_target, &reason);
                    scanned.refused_workflows.insert(name, msg.clone());
                    scanned.warnings.push(msg);
                }
                Err((err_path, source)) => {
                    record_unreadable_workflow(scanned, name, err_path, &source);
                }
            }
        } else if file_type.is_dir() {
            match probe_workflow_claim(&path) {
                WorkflowClaim::Claims => {
                    candidates.insert(name, path);
                }
                WorkflowClaim::NoClaim => continue,
                WorkflowClaim::Unreadable(source) => {
                    record_unreadable_workflow(scanned, name, path, &source);
                }
            }
        }
    }

    for (name, wf_dir) in candidates {
        match snapshot_workflow_dir(&wf_dir) {
            Ok((digest, files)) => {
                scanned
                    .workflow_folders
                    .insert(name.clone(), wf_dir.clone());
                scanned.items.insert(
                    ItemId::new(ItemKind::Workflow, name),
                    ScannedItem::Ready {
                        digest,
                        content: GrantedContent::Workflow { files },
                        source_path: Some(wf_dir),
                    },
                );
            }
            Err((err_path, source)) => {
                record_unreadable_workflow(scanned, name, err_path, &source);
            }
        }
    }
}

fn snapshot_workflow_dir(
    wf_dir: &Path,
) -> std::result::Result<(String, BTreeMap<String, WorkflowFileSnapshot>), (PathBuf, std::io::Error)>
{
    let root = wf_dir
        .canonicalize()
        .map_err(|source| (wf_dir.to_path_buf(), source))?;
    let mut files = BTreeMap::new();
    if let Err((err_path, source)) =
        snapshot_workflow_tree(&root, &root, "", &mut Vec::new(), &mut files)
    {
        let reported = match err_path.strip_prefix(&root) {
            Ok(rel) => wf_dir.join(rel),
            Err(_) => err_path,
        };
        return Err((reported, source));
    }
    let digest = workflow_tree_digest(&files);
    Ok((digest, files))
}

fn workflow_tree_digest(files: &BTreeMap<String, WorkflowFileSnapshot>) -> String {
    let digest_map: BTreeMap<&String, &String> = files
        .iter()
        .map(|(path, snap)| (path, &snap.digest))
        .collect();
    // BTreeMap<String, String> always serializes to canonical JSON.
    let json = serde_json::to_string(&digest_map).expect("workflow digest map serializes");
    sha256_prefixed(json.as_bytes())
}

fn snapshot_workflow_tree(
    root: &Path,
    from: &Path,
    rel_prefix: &str,
    seen: &mut Vec<PathBuf>,
    files: &mut BTreeMap<String, WorkflowFileSnapshot>,
) -> std::result::Result<(), (PathBuf, std::io::Error)> {
    seen.push(from.to_path_buf());
    let read_dir = std::fs::read_dir(from).map_err(|source| (from.to_path_buf(), source))?;
    let mut entries = Vec::new();
    for entry in read_dir {
        entries.push(entry.map_err(|source| (from.to_path_buf(), source))?);
    }
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let component = encode_path_component(&entry.file_name());
        let rel = if rel_prefix.is_empty() {
            component
        } else {
            format!("{rel_prefix}/{component}")
        };
        let link_meta =
            std::fs::symlink_metadata(&path).map_err(|source| (path.clone(), source))?;
        let file_type = link_meta.file_type();
        if file_type.is_symlink() {
            let link_target = std::fs::read_link(&path).map_err(|source| (path.clone(), source))?;
            match path.canonicalize() {
                Ok(target) if target.starts_with(root) => {
                    let target_meta =
                        std::fs::metadata(&target).map_err(|source| (target.clone(), source))?;
                    let target_type = target_meta.file_type();
                    if target_type.is_dir() {
                        files.insert(
                            rel.clone(),
                            WorkflowFileSnapshot {
                                digest: format_symlink("symlink-dir", None, &link_target),
                                mode: "symlink-dir".to_owned(),
                                text: None,
                            },
                        );
                        if !seen.contains(&target) {
                            snapshot_workflow_tree(root, &target, &rel, seen, files)?;
                        }
                    } else if target_type.is_file() {
                        let (file_digest, file_mode, text) =
                            read_and_hash_file(&target, &target_meta)
                                .map_err(|source| (target.clone(), source))?;
                        files.insert(
                            rel,
                            WorkflowFileSnapshot {
                                digest: format_symlink(
                                    "symlink-file",
                                    Some(&file_digest),
                                    &link_target,
                                ),
                                mode: if file_mode == "file+x" {
                                    "symlink-file+x".to_owned()
                                } else {
                                    "symlink-file".to_owned()
                                },
                                text,
                            },
                        );
                    } else {
                        let kind = special_file_kind(&target_type);
                        files.insert(
                            rel,
                            WorkflowFileSnapshot {
                                digest: format_symlink("symlink-special", Some(kind), &link_target),
                                mode: format!("symlink-special:{kind}"),
                                text: None,
                            },
                        );
                    }
                }
                Ok(_) | Err(_) => {
                    files.insert(
                        rel,
                        WorkflowFileSnapshot {
                            digest: format_symlink("symlink", None, &link_target),
                            mode: "symlink".to_owned(),
                            text: None,
                        },
                    );
                }
            }
        } else if file_type.is_dir() {
            snapshot_workflow_tree(root, &path, &rel, seen, files)?;
        } else if file_type.is_file() {
            let (digest, mode, text) =
                read_and_hash_file(&path, &link_meta).map_err(|source| (path.clone(), source))?;
            files.insert(rel, WorkflowFileSnapshot { digest, mode, text });
        } else {
            let kind = special_file_kind(&file_type);
            files.insert(
                rel,
                WorkflowFileSnapshot {
                    digest: format!("{SPECIAL_PREFIX}{kind}"),
                    mode: format!("{SPECIAL_PREFIX}{kind}"),
                    text: None,
                },
            );
        }
    }
    seen.pop();
    Ok(())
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

fn read_and_hash_file(
    path: &Path,
    metadata: &std::fs::Metadata,
) -> std::io::Result<(String, String, Option<String>)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut text_buf = Vec::new();
    let mut too_large = false;
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        if !too_large {
            if text_buf.len() + read <= MAX_STORED_TEXT_BYTES {
                text_buf.extend_from_slice(&buf[..read]);
            } else {
                too_large = true;
                text_buf.clear();
            }
        }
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
    let digest = format!(
        "{HASH_PREFIX}{}{mode_suffix}",
        hex::encode(hasher.finalize())
    );
    let mode = if executable {
        "file+x".to_owned()
    } else {
        "file".to_owned()
    };
    let text = if too_large {
        None
    } else {
        String::from_utf8(text_buf).ok()
    };
    Ok((digest, mode, text))
}

pub(super) fn scan_single_item_digest(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Option<String> {
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return None;
    }
    if id.kind.is_config_item() {
        let doc = read_repo_config_value(project_root, config_root).ok()??;
        let mut scanned = ScannedProject::default();
        extract_config_items(&doc, &project_root.join(CONFIG_REL), &mut scanned);
        return match scanned.items.get(id) {
            Some(ScannedItem::Ready { digest, .. }) => Some(digest.clone()),
            _ => None,
        };
    }
    if id.kind.is_definition_item() {
        return scan_single_definition_digest(project_root, config_root, id);
    }
    scan_single_workflow_digest(project_root, config_root, &id.name)
}

fn is_safe_single_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

fn scan_single_definition_digest(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Option<String> {
    let namespace = id.kind.definition_namespace()?;
    let (dot_rimz, canon_rimz) = repo_dot_rimz(project_root, config_root).ok()??;
    if id.name.starts_with("/raw:") {
        let entries = repo_definition_files(project_root, config_root).ok()?;
        for entry in entries {
            if let RepoDefinitionEntry::File {
                kind,
                resolved,
                relative,
                symlink_target,
                ..
            } = entry
                && ItemKind::from_definition_item_type(kind) == Some(id.kind)
                && definition_item_name(namespace, &relative) == id.name
            {
                let meta = std::fs::metadata(&resolved).ok()?;
                let (file_digest, _, _) = read_and_hash_file(&resolved, &meta).ok()?;
                return Some(match symlink_target {
                    Some(link_target) => {
                        format_symlink("symlink-file", Some(&file_digest), &link_target)
                    }
                    None => file_digest,
                });
            }
        }
        return None;
    }
    if !is_safe_single_component(&id.name) {
        return None;
    }
    let dir = dot_rimz.join(namespace);
    let dir_meta = std::fs::symlink_metadata(&dir).ok()?;
    let target_dir = if dir_meta.file_type().is_symlink() {
        match contained_symlink(
            &dir,
            &canon_rimz,
            SymlinkTarget::Dir,
            ".rimz/",
            "repository definitions",
        )
        .ok()?
        {
            ContainedSymlink::Contained { target, .. } => target,
            ContainedSymlink::Refused { .. } => return None,
        }
    } else if dir_meta.file_type().is_dir() {
        dir.canonicalize().ok()?
    } else {
        return None;
    };
    let file_name = format!("{}.md", id.name);
    let path = dir.join(&file_name);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    let (resolved, symlink_target) = if meta.file_type().is_symlink() {
        match contained_symlink(
            &path,
            &canon_rimz,
            SymlinkTarget::File,
            ".rimz/",
            "repository definitions",
        )
        .ok()?
        {
            ContainedSymlink::Contained {
                target,
                link_target,
            } => (target, Some(link_target)),
            ContainedSymlink::Refused { .. } => return None,
        }
    } else if meta.file_type().is_file() {
        (target_dir.join(&file_name), None)
    } else {
        return None;
    };
    let file_meta = std::fs::metadata(&resolved).ok()?;
    let (file_digest, _, _) = read_and_hash_file(&resolved, &file_meta).ok()?;
    Some(match symlink_target {
        Some(link_target) => format_symlink("symlink-file", Some(&file_digest), &link_target),
        None => file_digest,
    })
}

fn scan_single_workflow_digest(
    project_root: &Path,
    config_root: &Path,
    name: &str,
) -> Option<String> {
    if !is_safe_single_component(name) || name.starts_with('.') {
        return None;
    }
    let (_, canon_rimz) = repo_dot_rimz(project_root, config_root).ok()??;
    let dir = project_root.join(WORKFLOWS_REL);
    let dir_meta = std::fs::symlink_metadata(&dir).ok()?;
    let read_target = if dir_meta.file_type().is_symlink() {
        match contained_symlink(
            &dir,
            &canon_rimz,
            SymlinkTarget::Dir,
            ".rimz/",
            "repository workflows",
        )
        .ok()?
        {
            ContainedSymlink::Contained { target, .. } => target,
            ContainedSymlink::Refused { .. } => return None,
        }
    } else if dir_meta.file_type().is_dir() {
        dir.clone()
    } else {
        return None;
    };
    if same_path(
        &read_target,
        &crate::disk::paths::workflows_dir_under(&crate::disk::paths::agents_home()),
    ) {
        return None;
    }
    let wf_path = dir.join(name);
    let wf_meta = std::fs::symlink_metadata(&wf_path).ok()?;
    let claim_target = if wf_meta.file_type().is_symlink() {
        match contained_symlink(
            &wf_path,
            &canon_rimz,
            SymlinkTarget::Any,
            ".rimz/",
            "repository workflows",
        )
        .ok()?
        {
            ContainedSymlink::Contained { target, .. } if target.is_dir() => target,
            _ => return None,
        }
    } else if wf_meta.file_type().is_dir() {
        wf_path.clone()
    } else {
        return None;
    };
    if !matches!(probe_workflow_claim(&claim_target), WorkflowClaim::Claims) {
        return None;
    }
    let (digest, _) = snapshot_workflow_dir(&wf_path).ok()?;
    Some(digest)
}

pub(super) fn build_item_reports(
    scanned: &ScannedProject,
    records: &BTreeMap<ItemId, (PathBuf, ItemGrantRecord)>,
) -> Result<Vec<ItemReport>> {
    let ids: BTreeSet<&ItemId> = scanned.items.keys().chain(records.keys()).collect();
    let mut reports = Vec::with_capacity(ids.len());
    for id in ids {
        let report = match (scanned.items.get(id), records.get(id)) {
            (
                Some(ScannedItem::Ready {
                    digest,
                    source_path,
                    ..
                }),
                None,
            ) => ItemReport {
                id: id.clone(),
                state: ItemState::New,
                current_digest: Some(digest.clone()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: None,
                source_path: source_path.clone(),
            },
            (
                Some(ScannedItem::Ready {
                    digest,
                    source_path,
                    ..
                }),
                Some((_, record)),
            ) if record.digest == *digest => ItemReport {
                id: id.clone(),
                state: ItemState::Granted,
                current_digest: Some(digest.clone()),
                granted_digest: Some(record.digest.clone()),
                granted_at: Some(record.granted_at),
                diff: None,
                reason: None,
                privilege: None,
                source_path: source_path.clone(),
            },
            (
                Some(ScannedItem::Ready {
                    digest,
                    content,
                    source_path,
                }),
                Some((record_path, record)),
            ) => ItemReport {
                id: id.clone(),
                state: ItemState::Changed,
                current_digest: Some(digest.clone()),
                granted_digest: Some(record.digest.clone()),
                granted_at: Some(record.granted_at),
                diff: Some(diff_item_content(record_path, &record.content, content)?),
                reason: None,
                privilege: None,
                source_path: source_path.clone(),
            },
            (
                Some(ScannedItem::Unreadable {
                    reason,
                    source_path,
                }),
                record,
            ) => ItemReport {
                id: id.clone(),
                state: ItemState::Unreadable,
                current_digest: None,
                granted_digest: record.map(|(_, rec)| rec.digest.clone()),
                granted_at: record.map(|(_, rec)| rec.granted_at),
                diff: None,
                reason: Some(reason.clone()),
                privilege: None,
                source_path: source_path.clone(),
            },
            (None, Some((_, record))) => {
                if let Some(reason) = scanned.unreadable_scopes.get(&id.kind) {
                    ItemReport {
                        id: id.clone(),
                        state: ItemState::Unreadable,
                        current_digest: None,
                        granted_digest: Some(record.digest.clone()),
                        granted_at: Some(record.granted_at),
                        diff: None,
                        reason: Some(reason.clone()),
                        privilege: None,
                        source_path: None,
                    }
                } else {
                    ItemReport {
                        id: id.clone(),
                        state: ItemState::Removed,
                        current_digest: None,
                        granted_digest: Some(record.digest.clone()),
                        granted_at: Some(record.granted_at),
                        diff: None,
                        reason: None,
                        privilege: None,
                        source_path: None,
                    }
                }
            }
            (None, None) => continue,
        };
        reports.push(report);
    }
    Ok(reports)
}
