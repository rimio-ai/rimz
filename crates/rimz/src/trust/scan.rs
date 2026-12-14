use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::ConfigFileDiagnosis;
use crate::config::definitions::{
    ContainedSymlink, RepoDefinitionEntry, SymlinkTarget, contained_symlink, encode_path_component,
    repo_definition_files, repo_dot_rimz,
};
use crate::config::trust_review::{
    MaterializedEmbeddedNamespace, MaterializedReview, MaterializedWorkflowReview,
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
        kind: crate::packs::ItemType,
        relative: String,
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

impl ScannedItem {
    pub(super) fn source_path(&self) -> Option<&PathBuf> {
        match self {
            Self::Ready { source_path, .. } | Self::Unreadable { source_path, .. } => {
                source_path.as_ref()
            }
        }
    }
}

pub(super) enum LiveItem<'a> {
    Ready { digest: &'a str },
    Unreadable { reason: String },
}

pub(super) struct ItemDecision {
    pub state: ItemState,
    pub current_digest: Option<String>,
    pub granted_digest: Option<String>,
    pub granted_at: Option<jiff::Timestamp>,
    pub reason: Option<String>,
}

pub(super) fn decide_item_state(
    live: Option<LiveItem<'_>>,
    unreadable_scope: Option<&str>,
    record: Option<&ItemGrantHeader>,
) -> Option<ItemDecision> {
    match (live, record) {
        (Some(LiveItem::Ready { digest }), Some(rec)) if rec.digest == digest => {
            Some(ItemDecision {
                state: ItemState::Granted,
                current_digest: Some(digest.to_owned()),
                granted_digest: Some(rec.digest.clone()),
                granted_at: Some(rec.granted_at),
                reason: None,
            })
        }
        (Some(LiveItem::Ready { digest }), Some(rec)) => Some(ItemDecision {
            state: ItemState::Changed,
            current_digest: Some(digest.to_owned()),
            granted_digest: Some(rec.digest.clone()),
            granted_at: Some(rec.granted_at),
            reason: None,
        }),
        (Some(LiveItem::Ready { digest }), None) => Some(ItemDecision {
            state: ItemState::New,
            current_digest: Some(digest.to_owned()),
            granted_digest: None,
            granted_at: None,
            reason: None,
        }),
        (Some(LiveItem::Unreadable { reason }), rec) => Some(ItemDecision {
            state: ItemState::Unreadable,
            current_digest: None,
            granted_digest: rec.map(|r| r.digest.clone()),
            granted_at: rec.map(|r| r.granted_at),
            reason: Some(reason),
        }),
        (None, Some(rec)) => match unreadable_scope {
            Some(reason) => Some(ItemDecision {
                state: ItemState::Unreadable,
                current_digest: None,
                granted_digest: Some(rec.digest.clone()),
                granted_at: Some(rec.granted_at),
                reason: Some(reason.to_owned()),
            }),
            None => Some(ItemDecision {
                state: ItemState::Removed,
                current_digest: None,
                granted_digest: Some(rec.digest.clone()),
                granted_at: Some(rec.granted_at),
                reason: None,
            }),
        },
        (None, None) => None,
    }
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
    let Some(entries) = doc.get("agents").and_then(toml::Value::as_array) else {
        return BTreeMap::new();
    };
    let (mut merged, _) = merge_agent_env_tables(entries);
    merged.remove(kind).unwrap_or_default()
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
        scope: super::UnreadableScope::Config,
    });
    scanned.warnings.push(warning);
}

#[derive(Default)]
struct ConfigExtractErrors {
    bad_items: BTreeMap<String, String>,
    unreadable_scope: Option<String>,
}

pub(super) fn extract_config_kind_cached(
    doc: &toml::Value,
    config_path: &Path,
    kind: ItemKind,
) -> CachedConfigKind {
    let mut extracted = CachedConfigKind::default();
    let errors = extract_config_kind(doc, Some(config_path), kind, |name, value| {
        let (json, _) = toml_to_canonical_json(value);
        #[cfg(any(test, feature = "testkit"))]
        super::testkit::count_hash();
        let digest = sha256_prefixed(json.as_bytes());
        extracted
            .items
            .insert(ItemId::new(kind, name), CachedConfigItem::Ready { digest });
    });
    for (name, reason) in errors.bad_items {
        let id = ItemId::new(kind, &name);
        extracted.warnings.push(format!(
            "{}: {}: {reason}",
            display_path(config_path),
            id.display_escaped(),
        ));
        extracted
            .items
            .insert(id, CachedConfigItem::Unreadable { reason });
    }
    if let Some(reason) = errors.unreadable_scope {
        extracted.unreadable_scope = Some(reason.clone());
        extracted.warnings.push(reason);
    }
    extracted
}

fn extract_config_kind(
    doc: &toml::Value,
    config_path: Option<&Path>,
    kind: ItemKind,
    mut on_item: impl FnMut(&str, &toml::Value),
) -> ConfigExtractErrors {
    let mut errors = ConfigExtractErrors::default();
    let scope_error = |msg: &str| {
        config_path.map_or_else(
            || msg.to_owned(),
            |path| format!("{}: {msg}", display_path(path)),
        )
    };
    match kind {
        ItemKind::Task => {
            if let Some(tasks_value) = doc.get("tasks") {
                if let Some(tasks) = tasks_value.as_table() {
                    for (name, row) in tasks {
                        if name.is_empty() {
                            errors
                                .bad_items
                                .insert(String::new(), "empty task name".to_owned());
                            continue;
                        }
                        on_item(name, row);
                    }
                } else {
                    errors.unreadable_scope =
                        Some(scope_error("invalid type for `tasks`: expected a table"));
                }
            }
        }
        ItemKind::Lsp => {
            if let Some(lsp_value) = doc.get("lsp") {
                if let Some(lsp_table) = lsp_value.as_table() {
                    if let Some(servers_value) = lsp_table.get("servers") {
                        if let Some(servers) = servers_value.as_table() {
                            for (name, row) in servers {
                                if name.is_empty() {
                                    errors.bad_items.insert(
                                        String::new(),
                                        "empty language server name".to_owned(),
                                    );
                                    continue;
                                }
                                on_item(name, row);
                            }
                        } else {
                            errors.unreadable_scope = Some(scope_error(
                                "invalid type for `lsp.servers`: expected a table",
                            ));
                        }
                    }
                } else {
                    errors.unreadable_scope =
                        Some(scope_error("invalid type for `lsp`: expected a table"));
                }
            }
        }
        ItemKind::Env => {
            if let Some(agents_value) = doc.get("agents")
                && let Some(entries) = agents_value.as_array()
            {
                let (merged, bad_kinds) = merge_agent_env_tables(entries);
                for (kind_name, env_map) in merged {
                    let env_table = env_map
                        .into_iter()
                        .map(|(key, val)| (key, toml::Value::String(val)))
                        .collect();
                    on_item(&kind_name, &toml::Value::Table(env_table));
                }
                errors.bad_items = bad_kinds;
            }
        }
        ItemKind::Account => {
            if let Some(accounts_value) = doc.get("accounts") {
                if let Some(accounts) = accounts_value.as_table() {
                    for (provider, value) in accounts {
                        if !value.is_table() {
                            if provider.is_empty() {
                                errors.bad_items.insert(
                                    String::new(),
                                    "empty account provider name".to_owned(),
                                );
                                continue;
                            }
                            on_item(provider, value);
                        }
                    }
                } else {
                    errors.unreadable_scope =
                        Some(scope_error("invalid type for `accounts`: expected a table"));
                }
            }
        }
        _ => {}
    }
    errors
}

fn extract_single_config_content(doc: &toml::Value, id: &ItemId) -> Option<GrantedContent> {
    let mut found = None;
    extract_config_kind(doc, None, id.kind, |name, value| {
        if name == id.name {
            found = Some(toml_to_canonical_json(value).0);
        }
    });
    found.map(|json| GrantedContent::Config { json })
}

fn merge_agent_env_tables(
    entries: &[toml::Value],
) -> (
    BTreeMap<String, BTreeMap<String, String>>,
    BTreeMap<String, String>,
) {
    let mut merged: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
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
            bad_kinds
                .entry(name.to_owned())
                .or_insert_with(|| "invalid type for `agents[].env`: expected a table".to_owned());
            continue;
        };
        if env_table.is_empty() {
            continue;
        }
        let target = merged.entry(name.to_owned()).or_default();
        for (key, value) in env_table {
            if let Some(val) = value.as_str() {
                target.insert(key.clone(), val.to_owned());
            } else {
                bad_kinds.entry(name.to_owned()).or_insert_with(|| {
                    format!(
                        "invalid type for `agents[].env.{}`: expected a string",
                        crate::packs::one_line(key)
                    )
                });
            }
        }
    }
    for kind in bad_kinds.keys() {
        merged.remove(kind);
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
                scope: super::UnreadableScope::DotRimz,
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
                        scanned.definitions.push(relative.clone());
                        scanned.items.insert(
                            id,
                            ScannedItem::Ready {
                                digest,
                                content: ScanContent::Definition {
                                    kind,
                                    relative,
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
                            scope: super::UnreadableScope::Item(id.clone()),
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
                kind,
                is_file,
                path,
                reason,
                symlink_target,
                ..
            } => {
                let warning = format!(
                    "repository definition at {} links to {} ({})",
                    display_path(&path),
                    display_path(&symlink_target),
                    crate::packs::one_line(&reason),
                );
                if !is_file && let Some(item_kind) = ItemKind::from_definition_item_type(kind) {
                    scanned.unreadable_files.push(UnreadableRepoFile {
                        path,
                        workflow: None,
                        reason,
                        scope: super::UnreadableScope::Kind(item_kind),
                    });
                    scanned.unreadable_scopes.insert(item_kind, warning.clone());
                }
                scanned.warnings.push(warning);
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
                if is_file {
                    let Some(id) = definition_item_id(kind, &relative) else {
                        scanned.unreadable_files.push(UnreadableRepoFile {
                            path,
                            workflow: None,
                            reason,
                            scope: super::UnreadableScope::Kind(item_kind),
                        });
                        continue;
                    };
                    scanned.unreadable_files.push(UnreadableRepoFile {
                        path: path.clone(),
                        workflow: None,
                        reason: reason.clone(),
                        scope: super::UnreadableScope::Item(id.clone()),
                    });
                    scanned.items.insert(
                        id,
                        ScannedItem::Unreadable {
                            reason,
                            source_path: Some(path),
                        },
                    );
                } else {
                    scanned.unreadable_files.push(UnreadableRepoFile {
                        path: path.clone(),
                        workflow: None,
                        reason: reason.clone(),
                        scope: super::UnreadableScope::Kind(item_kind),
                    });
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
    let id = ItemId::new(ItemKind::Workflow, name.clone());
    scanned.unreadable_files.push(UnreadableRepoFile {
        path: path.clone(),
        workflow: Some(name),
        reason: source.to_string(),
        scope: super::UnreadableScope::Item(id.clone()),
    });
    scanned.items.insert(
        id,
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
        scope: super::UnreadableScope::Kind(ItemKind::Workflow),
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
                mark_workflows_scope_unreadable(scanned, &dir, &reason, msg);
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
        let probe_dir = if file_type.is_symlink() {
            match contained_symlink(
                &path,
                &canon_rimz,
                SymlinkTarget::Any,
                ".rimz/",
                "repository workflows",
            ) {
                Ok(ContainedSymlink::Contained { target, .. }) if target.is_dir() => target,
                Ok(ContainedSymlink::Contained { .. }) => continue,
                Ok(ContainedSymlink::Refused {
                    link_target,
                    reason,
                }) => {
                    let msg = format_refused_workflow_link(&path, &link_target, &reason);
                    scanned.refused_workflows.insert(name, msg.clone());
                    scanned.warnings.push(msg);
                    continue;
                }
                Err((err_path, source)) => {
                    record_unreadable_workflow(scanned, name, err_path, &source);
                    continue;
                }
            }
        } else if file_type.is_dir() {
            path.clone()
        } else {
            continue;
        };
        match probe_workflow_claim(&probe_dir) {
            WorkflowClaim::Claims => {
                candidates.insert(name, path);
            }
            WorkflowClaim::NoClaim => {}
            WorkflowClaim::Unreadable(source) => {
                record_unreadable_workflow(scanned, name, path, &source);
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

struct WorkflowReviewRecorder {
    wf_dir: PathBuf,
    review: MaterializedWorkflowReview,
    texts: BTreeMap<PathBuf, cache::ReviewText>,
}

impl WorkflowReviewRecorder {
    fn new(wf_dir: &Path) -> Self {
        Self {
            wf_dir: wf_dir.to_path_buf(),
            review: MaterializedWorkflowReview::default(),
            texts: BTreeMap::new(),
        }
    }

    fn slot_mut(&mut self, namespace: &str) -> Option<&mut Option<MaterializedEmbeddedNamespace>> {
        match namespace {
            "agents" => Some(&mut self.review.agents),
            "subagents" => Some(&mut self.review.subagents),
            _ => None,
        }
    }

    fn mark_script(&mut self, file_name: &str) {
        if file_name == WORKFLOW_SCRIPT {
            self.review.has_workflow_js = true;
        } else if file_name == "workflow.toml" {
            self.review.has_workflow_toml = true;
        }
    }

    fn begin_namespace(&mut self, namespace: &str) {
        if let Some(slot) = self.slot_mut(namespace) {
            *slot = Some(MaterializedEmbeddedNamespace::Entries(Vec::new()));
        }
    }

    fn refuse_namespace(&mut self, namespace: &str, reason: String) {
        let path = self.wf_dir.join(namespace);
        if let Some(slot) = self.slot_mut(namespace) {
            *slot = Some(MaterializedEmbeddedNamespace::Refused { path, reason });
        }
    }

    fn record_embedded_ok(
        &mut self,
        namespace: &str,
        file_name: &std::ffi::OsStr,
        text: Option<cache::ReviewText>,
    ) {
        let path = self.wf_dir.join(namespace).join(file_name);
        if let Some(text) = text {
            self.texts.insert(path.clone(), text);
        }
        if let Some(slot) = self.slot_mut(namespace) {
            match slot {
                Some(MaterializedEmbeddedNamespace::Entries(entries)) => {
                    entries.push((path, Ok(())));
                }
                _ => {
                    *slot = Some(MaterializedEmbeddedNamespace::Entries(vec![(path, Ok(()))]));
                }
            }
        }
    }

    fn record_embedded_err(
        &mut self,
        namespace: &str,
        file_name: &std::ffi::OsStr,
        reason: String,
    ) {
        let path = self.wf_dir.join(namespace).join(file_name);
        if let Some(slot) = self.slot_mut(namespace) {
            match slot {
                Some(MaterializedEmbeddedNamespace::Entries(entries)) => {
                    entries.push((path, Err(reason)));
                }
                _ => {
                    *slot = Some(MaterializedEmbeddedNamespace::Entries(vec![(
                        path,
                        Err(reason),
                    )]));
                }
            }
        }
    }
}

fn is_embedded_md_file(file_name: &std::ffi::OsStr) -> bool {
    Path::new(file_name)
        .extension()
        .is_some_and(|extension| extension == "md")
        && !matches!(
            file_name.to_str(),
            Some("AGENTS.md" | "CLAUDE.md" | "README.md")
        )
}

enum WorkflowEntries {
    Digests(BTreeMap<String, String>),
    Full {
        files: BTreeMap<String, WorkflowFileSnapshot>,
        recorder: Option<WorkflowReviewRecorder>,
    },
}

impl WorkflowEntries {
    fn recorder_mut(&mut self) -> Option<&mut WorkflowReviewRecorder> {
        match self {
            Self::Digests(_) => None,
            Self::Full { recorder, .. } => recorder.as_mut(),
        }
    }

    fn insert_regular_file(
        &mut self,
        rel: String,
        path: &Path,
        meta: &std::fs::Metadata,
        embedded: Option<(&str, &std::ffi::OsStr)>,
    ) -> std::io::Result<()> {
        match self {
            Self::Digests(map) => {
                let cached = cache::read_file_digest_cached(path, meta)?;
                map.insert(rel, cached.digest);
            }
            Self::Full { files, recorder } => {
                let (cached, text) =
                    if let (Some((ns, file_name)), Some(rec)) = (embedded, recorder.as_mut()) {
                        let (cached, text, review_text) = cache::read_file_with_review_text(path)?;
                        rec.record_embedded_ok(ns, file_name, review_text);
                        (cached, text)
                    } else {
                        cache::read_file_with_text(path)?
                    };
                files.insert(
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
        embedded: Option<(&str, &std::ffi::OsStr)>,
    ) -> std::io::Result<()> {
        match self {
            Self::Digests(map) => {
                let cached = cache::read_file_digest_cached(target, target_meta)?;
                map.insert(
                    rel,
                    format_symlink("symlink-file", Some(&cached.digest), link_target),
                );
            }
            Self::Full { files, recorder } => {
                let (cached, text) = if let (Some((ns, file_name)), Some(rec)) =
                    (embedded, recorder.as_mut())
                {
                    let (cached, text, review_text) = cache::read_file_with_review_text(target)?;
                    rec.record_embedded_ok(ns, file_name, review_text);
                    (cached, text)
                } else {
                    cache::read_file_with_text(target)?
                };
                files.insert(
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
            Self::Full { files, .. } => {
                files.insert(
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

struct WorkflowFullSnapshot {
    digest: String,
    files: BTreeMap<String, WorkflowFileSnapshot>,
    recorded: Option<(
        MaterializedWorkflowReview,
        BTreeMap<PathBuf, cache::ReviewText>,
    )>,
}

fn snapshot_workflow_dir_full(
    wf_dir: &Path,
    record_review: bool,
) -> std::result::Result<WorkflowFullSnapshot, (PathBuf, std::io::Error)> {
    let root = wf_dir
        .canonicalize()
        .map_err(|source| (wf_dir.to_path_buf(), source))?;
    let mut entries = WorkflowEntries::Full {
        files: BTreeMap::new(),
        recorder: record_review.then(|| WorkflowReviewRecorder::new(wf_dir)),
    };
    if let Err((err_path, source)) =
        snapshot_workflow_tree(&root, &root, "", &mut Vec::new(), &mut entries)
    {
        let reported = match err_path.strip_prefix(&root) {
            Ok(rel) => wf_dir.join(rel),
            Err(_) => err_path,
        };
        return Err((reported, source));
    }
    let WorkflowEntries::Full { files, recorder } = entries else {
        return Ok(WorkflowFullSnapshot {
            digest: String::new(),
            files: BTreeMap::new(),
            recorded: None,
        });
    };
    let digests: BTreeMap<String, String> = files
        .iter()
        .map(|(path, snap)| (path.clone(), snap.digest.clone()))
        .collect();
    let digest = cache::workflow_tree_digest_cached(&root, &digests);
    let recorded = recorder.map(|rec| (rec.review, rec.texts));
    Ok(WorkflowFullSnapshot {
        digest,
        files,
        recorded,
    })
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
    let top_level = rel_prefix.is_empty();
    let embedded_ns = matches!(rel_prefix, "agents" | "subagents");
    for entry in entries {
        let path = entry.path();
        let entry_name = entry.file_name();
        let entry_name_str = entry_name.to_str();
        let component = encode_path_component(&entry_name);
        let rel = if top_level {
            component
        } else {
            format!("{rel_prefix}/{component}")
        };
        let is_embedded_md = embedded_ns && is_embedded_md_file(&entry_name);
        let embedded = is_embedded_md.then_some((rel_prefix, entry_name.as_os_str()));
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
                        if let Some(rec) = entries_out.recorder_mut() {
                            if top_level && let Some(ns @ ("agents" | "subagents")) = entry_name_str
                            {
                                rec.begin_namespace(ns);
                            } else if is_embedded_md {
                                rec.record_embedded_err(
                                    rel_prefix,
                                    &entry_name,
                                    "links to a non-regular file; embedded definitions must be regular files inside the workflow's directory".to_owned(),
                                );
                            }
                        }
                        entries_out.insert_non_file(
                            rel.clone(),
                            format_symlink("symlink-dir", None, &link_target),
                            "symlink-dir".to_owned(),
                        );
                        if !seen.contains(&target) {
                            snapshot_workflow_tree(root, &target, &rel, seen, entries_out)?;
                        }
                    } else if target_type.is_file() {
                        if top_level
                            && let (Some(name), Some(rec)) =
                                (entry_name_str, entries_out.recorder_mut())
                        {
                            rec.mark_script(name);
                        }
                        entries_out
                            .insert_symlink_file(rel, &target, &target_meta, &link_target, embedded)
                            .map_err(|source| (target.clone(), source))?;
                    } else {
                        if is_embedded_md && let Some(rec) = entries_out.recorder_mut() {
                            rec.record_embedded_err(
                                rel_prefix,
                                &entry_name,
                                "links to a non-regular file; embedded definitions must be regular files inside the workflow's directory".to_owned(),
                            );
                        }
                        let kind = special_file_kind(&target_type);
                        entries_out.insert_non_file(
                            rel,
                            format_symlink("symlink-special", Some(kind), &link_target),
                            format!("symlink-special:{kind}"),
                        );
                    }
                }
                Ok(_) => {
                    if let Some(rec) = entries_out.recorder_mut() {
                        let reason = "links outside the workflow's directory; keep embedded definitions inside the workflow's directory".to_owned();
                        if top_level && let Some(ns @ ("agents" | "subagents")) = entry_name_str {
                            rec.refuse_namespace(ns, reason);
                        } else if is_embedded_md {
                            rec.record_embedded_err(rel_prefix, &entry_name, reason);
                        }
                    }
                    entries_out.insert_non_file(
                        rel,
                        format_symlink("symlink", None, &link_target),
                        "symlink".to_owned(),
                    );
                }
                Err(error) => {
                    if let Some(rec) = entries_out.recorder_mut() {
                        let reason = if error.kind() == std::io::ErrorKind::NotFound {
                            format!(
                                "symlink does not resolve inside the workflow's directory: {error}"
                            )
                        } else {
                            error.to_string()
                        };
                        if top_level && let Some(ns @ ("agents" | "subagents")) = entry_name_str {
                            rec.refuse_namespace(ns, reason);
                        } else if is_embedded_md {
                            rec.record_embedded_err(rel_prefix, &entry_name, reason);
                        }
                    }
                    entries_out.insert_non_file(
                        rel,
                        format_symlink("symlink", None, &link_target),
                        "symlink".to_owned(),
                    );
                }
            }
        } else if file_type.is_dir() {
            if top_level
                && let (Some(ns @ ("agents" | "subagents")), Some(rec)) =
                    (entry_name_str, entries_out.recorder_mut())
            {
                rec.begin_namespace(ns);
            }
            snapshot_workflow_tree(root, &path, &rel, seen, entries_out)?;
        } else if file_type.is_file() {
            if top_level
                && let (Some(name), Some(rec)) = (entry_name_str, entries_out.recorder_mut())
            {
                rec.mark_script(name);
            }
            entries_out
                .insert_regular_file(rel, &path, &link_meta, embedded)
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
    materialize_item_content_inner(scanned, id, scanned_digest, content, None, None)
}

pub(super) fn materialize_item_content_for_grant(
    scanned: &ScannedProject,
    id: &ItemId,
    scanned_digest: &str,
    content: &ScanContent,
    source_path: Option<&Path>,
    review: &mut MaterializedReview,
) -> std::result::Result<(String, GrantedContent), String> {
    materialize_item_content_inner(
        scanned,
        id,
        scanned_digest,
        content,
        source_path,
        Some(review),
    )
}

fn materialize_item_content_inner(
    scanned: &ScannedProject,
    id: &ItemId,
    scanned_digest: &str,
    content: &ScanContent,
    source_path: Option<&Path>,
    review: Option<&mut MaterializedReview>,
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
            kind,
            relative,
            resolved,
            symlink_target,
        } => {
            let probe_name = matches!(
                id.kind,
                ItemKind::Agent | ItemKind::Subagent | ItemKind::Team
            );
            let read = if review.is_some() {
                cache::read_definition_file_for_grant(resolved, probe_name)
            } else {
                cache::read_definition_file_with_text(resolved, probe_name)
            }
            .map_err(|err| err.to_string())?;
            if let (Some(review), Some(source_path), Some(review_text)) =
                (review, source_path, read.review_text)
            {
                review.definitions.insert(
                    source_path.to_path_buf(),
                    RepoDefinitionEntry::File {
                        kind: *kind,
                        path: source_path.to_path_buf(),
                        resolved: resolved.clone(),
                        relative: relative.clone(),
                        symlink_target: symlink_target.clone(),
                    },
                );
                review.texts.insert(source_path.to_path_buf(), review_text);
            }
            let (digest, mode, link_text) = match symlink_target {
                Some(link_target) => (
                    format_symlink("symlink-file", Some(&read.cached.digest), link_target),
                    symlink_file_mode(&read.cached.mode),
                    Some(link_target.display().to_string()),
                ),
                None => (read.cached.digest, read.cached.mode, None),
            };
            Ok((
                digest,
                GrantedContent::File {
                    mode,
                    symlink_target: link_text,
                    declared_name: read.declared_name,
                    text: read.text,
                },
            ))
        }
        ScanContent::Workflow { dir } => {
            let snapshot = snapshot_workflow_dir_full(dir, review.is_some())
                .map_err(|(_, err)| err.to_string())?;
            if let (Some(review), Some((wf_review, wf_texts))) = (review, snapshot.recorded) {
                review.texts.extend(wf_texts);
                review.workflows.insert(id.name.clone(), wf_review);
            }
            Ok((
                snapshot.digest,
                GrantedContent::Workflow {
                    files: snapshot.files,
                },
            ))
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
    let scanned = if id.kind == ItemKind::Workflow {
        scan_workflows_only(project_root, config_root)
    } else {
        let mut scanned = ScannedProject::default();
        scan_definition_items(project_root, config_root, &mut scanned);
        scanned
    };
    match scanned.items.get(id) {
        Some(ScannedItem::Ready { digest, .. }) => Some(digest.clone()),
        _ => None,
    }
}

pub(super) fn build_item_reports(
    scanned: &ScannedProject,
    records: &BTreeMap<ItemId, (PathBuf, Arc<ItemGrantHeader>)>,
    extra_corrupt: &mut Vec<store::CorruptRecord>,
) -> Result<Vec<ItemReport>> {
    build_item_reports_with_materialized(scanned, records, None, extra_corrupt)
}

pub(super) fn build_item_reports_with_materialized(
    scanned: &ScannedProject,
    records: &BTreeMap<ItemId, (PathBuf, Arc<ItemGrantHeader>)>,
    materialized: Option<&BTreeMap<ItemId, (String, GrantedContent)>>,
    extra_corrupt: &mut Vec<store::CorruptRecord>,
) -> Result<Vec<ItemReport>> {
    let ids: BTreeSet<&ItemId> = scanned.items.keys().chain(records.keys()).collect();
    let mut reports = Vec::with_capacity(ids.len());
    for id in ids {
        let live_item = scanned.items.get(id);
        let source_path = live_item.and_then(ScannedItem::source_path).cloned();
        let live = live_item.map(|item| match item {
            ScannedItem::Ready { digest, .. } => LiveItem::Ready { digest },
            ScannedItem::Unreadable { reason, .. } => LiveItem::Unreadable {
                reason: reason.clone(),
            },
        });
        let record = records.get(id);
        let Some(mut decision) = decide_item_state(
            live,
            scanned.unreadable_scopes.get(&id.kind).map(String::as_str),
            record.map(|(_, rec)| rec.as_ref()),
        ) else {
            continue;
        };
        let mut diff = None;
        if decision.state == ItemState::Changed
            && let (
                Some(ScannedItem::Ready {
                    digest, content, ..
                }),
                Some((record_path, _)),
            ) = (live_item, record)
        {
            let pre_materialized = match materialized {
                Some(map) => match map.get(id) {
                    Some(entry) => Some(entry),
                    None => {
                        reports.push(ItemReport {
                            id: id.clone(),
                            state: decision.state,
                            current_digest: decision.current_digest,
                            granted_digest: decision.granted_digest,
                            granted_at: decision.granted_at,
                            diff: None,
                            reason: decision.reason,
                            privilege: None,
                            source_path,
                        });
                        continue;
                    }
                },
                None => None,
            };
            match store::read_item_record(record_path)? {
                store::RecordRead::Missing => {
                    decision = ItemDecision {
                        state: ItemState::New,
                        current_digest: Some(digest.clone()),
                        granted_digest: None,
                        granted_at: None,
                        reason: None,
                    };
                }
                store::RecordRead::Corrupt { detail } => {
                    extra_corrupt.push(store::CorruptRecord {
                        path: record_path.clone(),
                        detail,
                    });
                    decision = ItemDecision {
                        state: ItemState::New,
                        current_digest: Some(digest.clone()),
                        granted_digest: None,
                        granted_at: None,
                        reason: None,
                    };
                }
                store::RecordRead::Valid(full_record) if full_record.digest == *digest => {
                    decision = ItemDecision {
                        state: ItemState::Granted,
                        current_digest: Some(digest.clone()),
                        granted_digest: Some(full_record.digest),
                        granted_at: Some(full_record.granted_at),
                        reason: None,
                    };
                }
                store::RecordRead::Valid(full_record) => {
                    decision.granted_digest = Some(full_record.digest);
                    decision.granted_at = Some(full_record.granted_at);
                    if let Some((live_digest, live_content)) = pre_materialized {
                        decision.current_digest = Some(live_digest.clone());
                        diff = Some(diff_item_content(
                            &full_record.content,
                            live_content,
                            decision.granted_digest.as_deref(),
                            Some(live_digest.as_str()),
                        ));
                    } else {
                        match materialize_item_content(scanned, id, digest, content) {
                            Ok((live_digest, live_content)) => {
                                if Some(live_digest.as_str()) == decision.granted_digest.as_deref()
                                {
                                    decision = ItemDecision {
                                        state: ItemState::Granted,
                                        current_digest: Some(live_digest),
                                        granted_digest: decision.granted_digest,
                                        granted_at: decision.granted_at,
                                        reason: None,
                                    };
                                } else {
                                    decision.current_digest = Some(live_digest.clone());
                                    diff = Some(diff_item_content(
                                        &full_record.content,
                                        &live_content,
                                        decision.granted_digest.as_deref(),
                                        Some(live_digest.as_str()),
                                    ));
                                }
                            }
                            Err(reason) => {
                                decision.state = ItemState::Unreadable;
                                decision.current_digest = None;
                                decision.reason = Some(reason);
                            }
                        }
                    }
                }
            }
        }
        reports.push(ItemReport {
            id: id.clone(),
            state: decision.state,
            current_digest: decision.current_digest,
            granted_digest: decision.granted_digest,
            granted_at: decision.granted_at,
            diff,
            reason: decision.reason,
            privilege: None,
            source_path,
        });
    }
    Ok(reports)
}
