use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::ConfigFileDiagnosis;
use crate::config::definitions::{
    ContainedSymlink, RepoDefinitionEntry, SymlinkTarget, contained_symlink, encode_path_component,
    repo_definition_files, repo_dot_rimz,
};

use super::cache::{
    self, CachedConfigItem, CachedConfigKind, CachedConfigOutcome, ItemGrantHeader,
};
use super::diff::diff_item_content;
use super::item::{
    ItemId, ItemKind, ItemReport, ItemState, sha256_prefixed, toml_to_canonical_json,
};
use super::store::{self, GrantedContent, WorkflowFileSnapshot};
use super::{
    CONFIG_REL, Result, TrustErr, UnreadableRepoFile, WORKFLOW_SCRIPT, WORKFLOWS_REL, display_path,
};

const SPECIAL_PREFIX: &str = "special:";

#[derive(Clone, Debug)]
pub(super) enum ScanContent {
    Config,
    Definition {
        resolved: PathBuf,
        symlink_target: Option<PathBuf>,
    },
    Workflow {
        dir: PathBuf,
    },
}

#[derive(Clone, Debug)]
pub(super) enum ScannedItem {
    Ready {
        digest: String,
        content: ScanContent,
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
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_repo_file_read();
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
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return Ok(None);
    }
    let path = project_root.join(CONFIG_REL);
    let outcome = cache::read_config_cached(&path).map_err(|source| TrustErr::Io {
        path: path.clone(),
        source,
    })?;
    match outcome.as_deref() {
        None => Ok(None),
        Some(CachedConfigOutcome::Parsed(parsed)) => Ok(Some(parsed.doc.clone())),
        Some(CachedConfigOutcome::ParseError { diagnosis, .. }) => Err(TrustErr::ConfigParse {
            path,
            diagnosis: Box::new(diagnosis.clone()),
        }),
    }
}

pub(super) fn read_config_kind_strict(
    project_root: &Path,
    config_root: &Path,
    kind: ItemKind,
) -> Result<Option<(toml::Value, CachedConfigKind)>> {
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_config_scan();
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return Ok(None);
    }
    let path = project_root.join(CONFIG_REL);
    let outcome = cache::read_config_cached(&path).map_err(|source| TrustErr::Io {
        path: path.clone(),
        source,
    })?;
    match outcome.as_deref() {
        None => Ok(None),
        Some(CachedConfigOutcome::Parsed(parsed)) => {
            let extracted = parsed.kind(kind, &path).cloned().unwrap_or_default();
            Ok(Some((parsed.doc.clone(), extracted)))
        }
        Some(CachedConfigOutcome::ParseError { diagnosis, .. }) => Err(TrustErr::ConfigParse {
            path,
            diagnosis: Box::new(diagnosis.clone()),
        }),
    }
}

pub(super) fn scan_config_kind_only(
    project_root: &Path,
    config_root: &Path,
    kind: ItemKind,
) -> ScannedProject {
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_config_scan();
    let mut scanned = ScannedProject::default();
    scan_config_items(project_root, config_root, &[kind], &mut scanned);
    scanned
}

pub(super) fn scan_workflows_only(project_root: &Path, config_root: &Path) -> ScannedProject {
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_workflow_scan();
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
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_project_scan();
    let mut scanned = ScannedProject::default();
    scan_config_items(
        project_root,
        config_root,
        &ItemKind::CONFIG_KINDS,
        &mut scanned,
    );
    scan_definition_items(project_root, config_root, &mut scanned);
    scan_workflow_items(project_root, config_root, &mut scanned);
    scanned.definitions.sort();
    scanned
        .unreadable_files
        .sort_by(|left, right| (&left.path, &left.workflow).cmp(&(&right.path, &right.workflow)));
    scanned
}

fn scan_config_items(
    project_root: &Path,
    config_root: &Path,
    kinds: &[ItemKind],
    scanned: &mut ScannedProject,
) {
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return;
    }
    let config_path = project_root.join(CONFIG_REL);
    let outcome = match cache::read_config_cached(&config_path) {
        Ok(Some(outcome)) => outcome,
        Ok(None) => return,
        Err(source) => {
            let reason = format!("cannot read {}: {source}", display_path(&config_path));
            mark_config_scope_unreadable(scanned, &config_path, &source.to_string(), reason);
            return;
        }
    };
    match outcome.as_ref() {
        CachedConfigOutcome::ParseError {
            diagnosis, detail, ..
        } => {
            let reason = format!("cannot parse {}: {detail}", display_path(&config_path));
            scanned.config_diagnosis = Some(diagnosis.clone());
            mark_config_scope_unreadable(scanned, &config_path, detail, reason);
        }
        CachedConfigOutcome::Parsed(parsed) => {
            for &kind in kinds {
                let Some(extracted) = parsed.kind(kind, &config_path) else {
                    continue;
                };
                for (id, item) in &extracted.items {
                    let scanned_item = match item {
                        CachedConfigItem::Ready { digest } => ScannedItem::Ready {
                            digest: digest.clone(),
                            content: ScanContent::Config,
                            source_path: Some(config_path.clone()),
                        },
                        CachedConfigItem::Unreadable { reason } => ScannedItem::Unreadable {
                            reason: reason.clone(),
                            source_path: Some(config_path.clone()),
                        },
                    };
                    scanned.items.insert(id.clone(), scanned_item);
                }
                if let Some(reason) = &extracted.unreadable_scope {
                    scanned.unreadable_scopes.insert(kind, reason.clone());
                }
                scanned.warnings.extend(extracted.warnings.iter().cloned());
            }
            scanned.config_doc = Some(parsed.doc.clone());
        }
    }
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

pub(super) fn extract_config_kind(
    doc: &toml::Value,
    config_path: &Path,
    kind: ItemKind,
) -> CachedConfigKind {
    let mut extracted = CachedConfigKind::default();
    match kind {
        ItemKind::Task => {
            if let Some(tasks_value) = doc.get("tasks") {
                if let Some(tasks) = tasks_value.as_table() {
                    for (name, row) in tasks {
                        let (json, _) = toml_to_canonical_json(row);
                        #[cfg(any(test, feature = "testkit"))]
                        super::testkit::count_hash();
                        let digest = sha256_prefixed(json.as_bytes());
                        extracted.items.insert(
                            ItemId::new(ItemKind::Task, name),
                            CachedConfigItem::Ready { digest },
                        );
                    }
                } else {
                    let reason = format!(
                        "{}: invalid type for `tasks`: expected a table",
                        display_path(config_path)
                    );
                    extracted.unreadable_scope = Some(reason.clone());
                    extracted.warnings.push(reason);
                }
            }
        }
        ItemKind::Lsp => {
            if let Some(lsp_value) = doc.get("lsp") {
                if let Some(lsp_table) = lsp_value.as_table() {
                    if let Some(servers_value) = lsp_table.get("servers") {
                        if let Some(servers) = servers_value.as_table() {
                            for (name, row) in servers {
                                let (json, _) = toml_to_canonical_json(row);
                                #[cfg(any(test, feature = "testkit"))]
                                super::testkit::count_hash();
                                let digest = sha256_prefixed(json.as_bytes());
                                extracted.items.insert(
                                    ItemId::new(ItemKind::Lsp, name),
                                    CachedConfigItem::Ready { digest },
                                );
                            }
                        } else {
                            let reason = format!(
                                "{}: invalid type for `lsp.servers`: expected a table",
                                display_path(config_path)
                            );
                            extracted.unreadable_scope = Some(reason.clone());
                            extracted.warnings.push(reason);
                        }
                    }
                } else {
                    let reason = format!(
                        "{}: invalid type for `lsp`: expected a table",
                        display_path(config_path)
                    );
                    extracted.unreadable_scope = Some(reason.clone());
                    extracted.warnings.push(reason);
                }
            }
        }
        ItemKind::Env => {
            if let Some(agents_value) = doc.get("agents")
                && let Some(entries) = agents_value.as_array()
            {
                let (merged, bad_kinds) = merge_agent_env_tables(entries);
                for (kind_name, reason) in bad_kinds {
                    extracted.items.insert(
                        ItemId::new(ItemKind::Env, &kind_name),
                        CachedConfigItem::Unreadable {
                            reason: reason.clone(),
                        },
                    );
                    extracted.warnings.push(format!(
                        "{}: env:{}: {reason}",
                        display_path(config_path),
                        crate::packs::one_line(&kind_name),
                    ));
                }
                for (kind_name, env_table) in merged {
                    let id = ItemId::new(ItemKind::Env, &kind_name);
                    if extracted.items.contains_key(&id) {
                        continue;
                    }
                    let (json, _) = toml_to_canonical_json(&toml::Value::Table(env_table));
                    #[cfg(any(test, feature = "testkit"))]
                    super::testkit::count_hash();
                    let digest = sha256_prefixed(json.as_bytes());
                    extracted
                        .items
                        .insert(id, CachedConfigItem::Ready { digest });
                }
            }
        }
        ItemKind::Account => {
            if let Some(accounts_value) = doc.get("accounts") {
                if let Some(accounts) = accounts_value.as_table() {
                    for (provider, value) in accounts {
                        if value.is_table() {
                            continue;
                        }
                        let (json, _) = toml_to_canonical_json(value);
                        #[cfg(any(test, feature = "testkit"))]
                        super::testkit::count_hash();
                        let digest = sha256_prefixed(json.as_bytes());
                        extracted.items.insert(
                            ItemId::new(ItemKind::Account, provider),
                            CachedConfigItem::Ready { digest },
                        );
                    }
                } else {
                    let reason = format!(
                        "{}: invalid type for `accounts`: expected a table",
                        display_path(config_path)
                    );
                    extracted.unreadable_scope = Some(reason.clone());
                    extracted.warnings.push(reason);
                }
            }
        }
        _ => {}
    }
    extracted
}

fn extract_single_config_content(doc: &toml::Value, id: &ItemId) -> Option<GrantedContent> {
    let json = match id.kind {
        ItemKind::Task => {
            let row = doc.get("tasks")?.as_table()?.get(&id.name)?;
            toml_to_canonical_json(row).0
        }
        ItemKind::Lsp => {
            let row = doc
                .get("lsp")?
                .as_table()?
                .get("servers")?
                .as_table()?
                .get(&id.name)?;
            toml_to_canonical_json(row).0
        }
        ItemKind::Env => {
            let entries = doc.get("agents")?.as_array()?;
            let (mut merged, bad_kinds) = merge_agent_env_tables(entries);
            if bad_kinds.contains_key(&id.name) {
                return None;
            }
            let env_table = merged.remove(&id.name)?;
            toml_to_canonical_json(&toml::Value::Table(env_table)).0
        }
        ItemKind::Account => {
            let value = doc.get("accounts")?.as_table()?.get(&id.name)?;
            if value.is_table() {
                return None;
            }
            toml_to_canonical_json(value).0
        }
        _ => return None,
    };
    Some(GrantedContent::Config { json })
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
                    .and_then(|meta| cache::read_file_digest_cached(&resolved, &meta))
                {
                    Ok(cached) => {
                        let digest = match &symlink_target {
                            Some(link_target) => {
                                format_symlink("symlink-file", Some(&cached.digest), link_target)
                            }
                            None => cached.digest,
                        };
                        scanned.definitions.push(relative);
                        scanned.items.insert(
                            id,
                            ScannedItem::Ready {
                                digest,
                                content: ScanContent::Definition {
                                    resolved,
                                    symlink_target,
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
        match snapshot_workflow_dir_digest(&wf_dir) {
            Ok(digest) => {
                scanned
                    .workflow_folders
                    .insert(name.clone(), wf_dir.clone());
                scanned.items.insert(
                    ItemId::new(ItemKind::Workflow, name),
                    ScannedItem::Ready {
                        digest,
                        content: ScanContent::Workflow {
                            dir: wf_dir.clone(),
                        },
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

fn symlink_file_mode(file_mode: &str) -> String {
    if file_mode == "file+x" {
        "symlink-file+x".to_owned()
    } else {
        "symlink-file".to_owned()
    }
}

enum WorkflowEntries {
    Digests(BTreeMap<String, String>),
    Full(BTreeMap<String, WorkflowFileSnapshot>),
}

impl WorkflowEntries {
    fn insert_regular_file(
        &mut self,
        rel: String,
        path: &Path,
        meta: &std::fs::Metadata,
    ) -> std::io::Result<()> {
        match self {
            Self::Digests(map) => {
                let cached = cache::read_file_digest_cached(path, meta)?;
                map.insert(rel, cached.digest);
            }
            Self::Full(map) => {
                let (cached, text) = cache::read_file_with_text(path)?;
                map.insert(
                    rel,
                    WorkflowFileSnapshot {
                        digest: cached.digest,
                        mode: cached.mode,
                        text,
                    },
                );
            }
        }
        Ok(())
    }

    fn insert_symlink_file(
        &mut self,
        rel: String,
        target: &Path,
        target_meta: &std::fs::Metadata,
        link_target: &Path,
    ) -> std::io::Result<()> {
        match self {
            Self::Digests(map) => {
                let cached = cache::read_file_digest_cached(target, target_meta)?;
                map.insert(
                    rel,
                    format_symlink("symlink-file", Some(&cached.digest), link_target),
                );
            }
            Self::Full(map) => {
                let (cached, text) = cache::read_file_with_text(target)?;
                map.insert(
                    rel,
                    WorkflowFileSnapshot {
                        digest: format_symlink("symlink-file", Some(&cached.digest), link_target),
                        mode: symlink_file_mode(&cached.mode),
                        text,
                    },
                );
            }
        }
        Ok(())
    }

    fn insert_non_file(&mut self, rel: String, digest: String, mode: String) {
        match self {
            Self::Digests(map) => {
                map.insert(rel, digest);
            }
            Self::Full(map) => {
                map.insert(
                    rel,
                    WorkflowFileSnapshot {
                        digest,
                        mode,
                        text: None,
                    },
                );
            }
        }
    }
}

fn snapshot_workflow_dir_digest(
    wf_dir: &Path,
) -> std::result::Result<String, (PathBuf, std::io::Error)> {
    let root = wf_dir
        .canonicalize()
        .map_err(|source| (wf_dir.to_path_buf(), source))?;
    let mut entries = WorkflowEntries::Digests(BTreeMap::new());
    if let Err((err_path, source)) =
        snapshot_workflow_tree(&root, &root, "", &mut Vec::new(), &mut entries)
    {
        let reported = match err_path.strip_prefix(&root) {
            Ok(rel) => wf_dir.join(rel),
            Err(_) => err_path,
        };
        return Err((reported, source));
    }
    let WorkflowEntries::Digests(digests) = entries else {
        return Ok(String::new());
    };
    Ok(cache::workflow_tree_digest_cached(&root, &digests))
}

fn snapshot_workflow_dir_full(
    wf_dir: &Path,
) -> std::result::Result<(String, BTreeMap<String, WorkflowFileSnapshot>), (PathBuf, std::io::Error)>
{
    let root = wf_dir
        .canonicalize()
        .map_err(|source| (wf_dir.to_path_buf(), source))?;
    let mut entries = WorkflowEntries::Full(BTreeMap::new());
    if let Err((err_path, source)) =
        snapshot_workflow_tree(&root, &root, "", &mut Vec::new(), &mut entries)
    {
        let reported = match err_path.strip_prefix(&root) {
            Ok(rel) => wf_dir.join(rel),
            Err(_) => err_path,
        };
        return Err((reported, source));
    }
    let WorkflowEntries::Full(files) = entries else {
        return Ok((String::new(), BTreeMap::new()));
    };
    let digests: BTreeMap<String, String> = files
        .iter()
        .map(|(path, snap)| (path.clone(), snap.digest.clone()))
        .collect();
    let digest = cache::workflow_tree_digest_cached(&root, &digests);
    Ok((digest, files))
}

fn snapshot_workflow_tree(
    root: &Path,
    from: &Path,
    rel_prefix: &str,
    seen: &mut Vec<PathBuf>,
    entries_out: &mut WorkflowEntries,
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
                        entries_out.insert_non_file(
                            rel.clone(),
                            format_symlink("symlink-dir", None, &link_target),
                            "symlink-dir".to_owned(),
                        );
                        if !seen.contains(&target) {
                            snapshot_workflow_tree(root, &target, &rel, seen, entries_out)?;
                        }
                    } else if target_type.is_file() {
                        entries_out
                            .insert_symlink_file(rel, &target, &target_meta, &link_target)
                            .map_err(|source| (target.clone(), source))?;
                    } else {
                        let kind = special_file_kind(&target_type);
                        entries_out.insert_non_file(
                            rel,
                            format_symlink("symlink-special", Some(kind), &link_target),
                            format!("symlink-special:{kind}"),
                        );
                    }
                }
                Ok(_) | Err(_) => {
                    entries_out.insert_non_file(
                        rel,
                        format_symlink("symlink", None, &link_target),
                        "symlink".to_owned(),
                    );
                }
            }
        } else if file_type.is_dir() {
            snapshot_workflow_tree(root, &path, &rel, seen, entries_out)?;
        } else if file_type.is_file() {
            entries_out
                .insert_regular_file(rel, &path, &link_meta)
                .map_err(|source| (path.clone(), source))?;
        } else {
            let kind = special_file_kind(&file_type);
            entries_out.insert_non_file(
                rel,
                format!("{SPECIAL_PREFIX}{kind}"),
                format!("{SPECIAL_PREFIX}{kind}"),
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

pub(super) fn materialize_item_content(
    scanned: &ScannedProject,
    id: &ItemId,
    scanned_digest: &str,
    content: &ScanContent,
) -> std::result::Result<(String, GrantedContent), String> {
    match content {
        ScanContent::Config => {
            let doc = scanned
                .config_doc
                .as_ref()
                .ok_or_else(|| "missing parsed repository config".to_owned())?;
            let content = extract_single_config_content(doc, id)
                .ok_or_else(|| format!("missing config item `{}`", id.display_escaped()))?;
            Ok((scanned_digest.to_owned(), content))
        }
        ScanContent::Definition {
            resolved,
            symlink_target,
        } => {
            let (cached, text) =
                cache::read_file_with_text(resolved).map_err(|err| err.to_string())?;
            let (digest, mode, link_text) = match symlink_target {
                Some(link_target) => (
                    format_symlink("symlink-file", Some(&cached.digest), link_target),
                    symlink_file_mode(&cached.mode),
                    Some(link_target.display().to_string()),
                ),
                None => (cached.digest, cached.mode, None),
            };
            Ok((
                digest,
                GrantedContent::File {
                    mode,
                    symlink_target: link_text,
                    text,
                },
            ))
        }
        ScanContent::Workflow { dir } => {
            let (digest, files) =
                snapshot_workflow_dir_full(dir).map_err(|(_, err)| err.to_string())?;
            Ok((digest, GrantedContent::Workflow { files }))
        }
    }
}

pub(super) fn scan_single_item_digest(
    project_root: &Path,
    config_root: &Path,
    id: &ItemId,
) -> Option<String> {
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_single_scan();
    if crate::disk::paths::holds_rimz_home(project_root, config_root) {
        return None;
    }
    if id.kind.is_config_item() {
        let config_path = project_root.join(CONFIG_REL);
        let outcome = cache::read_config_cached(&config_path).ok()??;
        let CachedConfigOutcome::Parsed(parsed) = outcome.as_ref() else {
            return None;
        };
        let extracted = parsed.kind(id.kind, &config_path)?;
        return match extracted.items.get(id) {
            Some(CachedConfigItem::Ready { digest }) => Some(digest.clone()),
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
                let cached = cache::read_file_digest_cached(&resolved, &meta).ok()?;
                return Some(match symlink_target {
                    Some(link_target) => {
                        format_symlink("symlink-file", Some(&cached.digest), &link_target)
                    }
                    None => cached.digest,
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
    let cached = cache::read_file_digest_cached(&resolved, &file_meta).ok()?;
    Some(match symlink_target {
        Some(link_target) => format_symlink("symlink-file", Some(&cached.digest), &link_target),
        None => cached.digest,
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
    snapshot_workflow_dir_digest(&wf_path).ok()
}

pub(super) fn build_item_reports(
    scanned: &ScannedProject,
    records: &BTreeMap<ItemId, (PathBuf, Arc<ItemGrantHeader>)>,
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
                Some((record_path, _)),
            ) => {
                let Some(full_record) = store::read_item_record(record_path)? else {
                    reports.push(ItemReport {
                        id: id.clone(),
                        state: ItemState::New,
                        current_digest: Some(digest.clone()),
                        granted_digest: None,
                        granted_at: None,
                        diff: None,
                        reason: None,
                        privilege: None,
                        source_path: source_path.clone(),
                    });
                    continue;
                };
                if full_record.digest == *digest {
                    ItemReport {
                        id: id.clone(),
                        state: ItemState::Granted,
                        current_digest: Some(digest.clone()),
                        granted_digest: Some(full_record.digest),
                        granted_at: Some(full_record.granted_at),
                        diff: None,
                        reason: None,
                        privilege: None,
                        source_path: source_path.clone(),
                    }
                } else {
                    match materialize_item_content(scanned, id, digest, content) {
                        Ok((_, live_content)) => ItemReport {
                            id: id.clone(),
                            state: ItemState::Changed,
                            current_digest: Some(digest.clone()),
                            granted_digest: Some(full_record.digest),
                            granted_at: Some(full_record.granted_at),
                            diff: Some(diff_item_content(
                                record_path,
                                &full_record.content,
                                &live_content,
                            )?),
                            reason: None,
                            privilege: None,
                            source_path: source_path.clone(),
                        },
                        Err(reason) => ItemReport {
                            id: id.clone(),
                            state: ItemState::Unreadable,
                            current_digest: None,
                            granted_digest: Some(full_record.digest),
                            granted_at: Some(full_record.granted_at),
                            diff: None,
                            reason: Some(reason),
                            privilege: None,
                            source_path: source_path.clone(),
                        },
                    }
                }
            }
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
