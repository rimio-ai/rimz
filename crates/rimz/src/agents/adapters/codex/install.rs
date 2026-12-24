use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use sha2::{Digest, Sha256};
use toml_edit::{
    ArrayOfTables, Decor, DocumentMut, InlineTable, Item, Key, KeyMut, RawString, Table, TableLike,
    Value,
};

use crate::agents::capabilities::LaunchCapability;
use crate::agents::managed_source::{ManagedSource, RIMZ_MANAGED_MARKER};
use crate::agents::provider_file;
use crate::agents::{
    AgentErr, HookInstallFilePreview, HookInstallFileReport, HookInstallPreview, HookInstallReport,
    HookUninstallReport, ManagedIntegration, Result, read_optional_file,
};

use super::super::hook_types::HookEventSpec;
use super::{
    CODEX_HOOK_TIMEOUT_SECS, CODEX_HOOKS, HOOKS_TABLE, RIMZ_BLOCK, RIMZ_HOOK_COMMAND,
    RIMZ_HOOK_MARKER,
};

pub(super) static MANAGED_INTEGRATION: CodexManagedIntegration = CodexManagedIntegration;

pub(super) struct CodexManagedIntegration;

static RULES_TEXT: LazyLock<String> = LazyLock::new(|| {
    let mut rules = format!(
        "# {RIMZ_MANAGED_MARKER}\n# RimZ rewrites this file; controlled by [agents] allow-routine-rimz.\n"
    );
    for prefix in crate::agents::ROUTINE_RIMZ_PREFIXES {
        let words = prefix
            .split_whitespace()
            .map(|word| serde_json::Value::String(word.to_owned()).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        rules.push_str(&format!(
            "prefix_rule(pattern=[{words}], decision=\"allow\")\n"
        ));
    }
    rules
});

static RULES_SOURCE: LazyLock<ManagedSource> =
    LazyLock::new(|| ManagedSource::new("codex", &RULES_TEXT, &[], "rules file", codex_rules_path));

fn codex_rules_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    super::CodexAdapter
        .config_home(login_env)
        .map(|home| home.join("rules/rimz.rules"))
        .ok_or_else(|| AgentErr::Install {
            agent: "codex",
            reason: "$CODEX_HOME and $HOME are not set; cannot resolve Codex rules".to_owned(),
        })
}

impl ManagedIntegration for CodexManagedIntegration {
    fn install(
        &self,
        login_env: &BTreeMap<String, String>,
        options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallReport> {
        let rules_path = if options.allow_routine_rimz {
            Some(codex_rules_path(login_env)?)
        } else {
            codex_rules_path(login_env).ok()
        };
        let mut report = install_into(&codex_config_path(login_env)?)?;
        if let Some(rules_path) = rules_path {
            let managed = RULES_SOURCE.installed_at(&rules_path);
            let files = if options.allow_routine_rimz && (!rules_path.exists() || managed) {
                RULES_SOURCE.install_into(&rules_path)?.files
            } else if !options.allow_routine_rimz && managed {
                RULES_SOURCE.uninstall_from(&rules_path)?.files
            } else {
                Vec::new()
            };
            report.files.extend(files);
        }
        Ok(report)
    }

    fn preview(
        &self,
        login_env: &BTreeMap<String, String>,
        options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        let rules_path = if options.allow_routine_rimz {
            Some(codex_rules_path(login_env)?)
        } else {
            codex_rules_path(login_env).ok()
        };
        let mut preview = preview_install_at(&codex_config_path(login_env)?)?;
        if let Some(path) = rules_path {
            let managed = RULES_SOURCE.installed_at(&path);
            if options.allow_routine_rimz && (!path.exists() || managed) {
                preview.files.extend(RULES_SOURCE.preview_at(&path)?.files);
            } else if !options.allow_routine_rimz && managed {
                preview.files.push(HookInstallFilePreview {
                    original: read_optional_file("codex", &path)?,
                    path,
                    candidate: String::new(),
                    existed: true,
                });
            }
        }
        Ok(preview)
    }

    fn uninstall(&self, login_env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        let mut report = uninstall_from(&codex_config_path(login_env)?)?;
        if let Ok(path) = codex_rules_path(login_env)
            && RULES_SOURCE.installed_at(&path)
        {
            report
                .files
                .extend(RULES_SOURCE.uninstall_from(&path)?.files);
        }
        Ok(report)
    }

    fn installed(&self, login_env: &BTreeMap<String, String>) -> bool {
        codex_config_path(login_env).is_ok_and(|path| hooks_installed_at(&path))
    }

    fn managed_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        codex_config_path(login_env).is_ok_and(|path| managed_artifacts_at(&path))
            || RULES_SOURCE.installed(login_env)
    }

    fn outdated_files(
        &self,
        login_env: &BTreeMap<String, String>,
        options: crate::agents::HookInstallOptions,
    ) -> Vec<PathBuf> {
        let mut files = Vec::new();
        if let Ok(path) = codex_config_path(login_env)
            && hook_definition_drift_at(&path)
        {
            files.push(path);
        }
        let Ok(path) = codex_rules_path(login_env) else {
            return files;
        };
        let outdated = if options.allow_routine_rimz {
            matches!(read_optional_file("codex", &path), Ok(None))
                || !RULES_SOURCE.outdated_files_at(&path).is_empty()
        } else {
            RULES_SOURCE.installed_at(&path)
        };
        if outdated {
            files.push(path);
        }
        files
    }

    fn wiring_input_paths(
        &self,
        _descriptor: &super::super::AgentSpec,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        codex_config_path(login_env).into_iter().collect()
    }

    fn untrusted_installed_hooks(&self, login_env: &BTreeMap<String, String>) -> Vec<String> {
        codex_config_path(login_env)
            .map(|path| untrusted_hook_events_at(&path))
            .unwrap_or_default()
    }

    fn untrusted_preflight_hooks(&self, login_env: &BTreeMap<String, String>) -> Vec<String> {
        codex_config_path(login_env)
            .map(|path| untrusted_preflight_hook_events_at(&path))
            .unwrap_or_default()
    }
}

pub(super) fn codex_config_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    if let Some(raw) = login_env.get("RIMZ_CODEX_CONFIG").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(raw));
    }
    super::CodexAdapter
        .config_home(login_env)
        .map(|home| home.join("config.toml"))
        .ok_or_else(|| AgentErr::Install {
            agent: "codex",
            reason: "$CODEX_HOME and $HOME are not set; cannot resolve Codex config".to_owned(),
        })
}

pub(super) fn install_into(path: &Path) -> Result<HookInstallReport> {
    let existed = path.exists();
    let (candidate, installed) = install_candidate(path)?;
    provider_file::write_bytes(path, candidate.as_bytes())?;

    Ok(HookInstallReport {
        plugin_dir: None,
        agent: "codex",
        files: vec![HookInstallFileReport {
            path: path.to_path_buf(),
            existed,
        }],
        installed_events: installed,
    })
}

fn preview_install_at(path: &Path) -> Result<HookInstallPreview> {
    let existed = path.exists();
    let original_config = read_optional_file("codex", path)?;
    let (candidate, installed) = install_candidate(path)?;
    Ok(HookInstallPreview {
        agent: "codex",
        files: vec![HookInstallFilePreview {
            path: path.to_path_buf(),
            original: original_config,
            candidate,
            existed,
        }],
        planned_events: installed,
        status_line_change: None,
        plugin_dir: None,
    })
}

fn install_candidate(path: &Path) -> Result<(String, Vec<String>)> {
    let mut doc = read_existing_document(path)?;

    strip_all_rimz_hooks_doc(&mut doc);
    ensure_hooks_table_doc(&mut doc);

    let mut ordered: Vec<&HookEventSpec> = CODEX_HOOKS.iter().collect();
    ordered.sort_by_key(|hook| hook.event);
    for hook in ordered {
        insert_rimz_hook_group_doc(&mut doc, hook);
    }

    let installed = CODEX_HOOKS
        .iter()
        .map(|hook| hook.event.to_owned())
        .collect();
    Ok((doc.to_string(), installed))
}

pub(super) fn uninstall_from(path: &Path) -> Result<HookUninstallReport> {
    let existed = path.exists();
    let removed_events = if existed {
        let mut doc = read_existing_document(path)?;
        let (mut removed, changed) = strip_all_rimz_hooks_doc(&mut doc);
        removed.sort();
        removed.dedup();
        if changed {
            let text = doc.to_string();
            provider_file::write_bytes(path, text.as_bytes())?;
        }
        removed
    } else {
        Vec::new()
    };

    Ok(HookUninstallReport {
        agent: "codex",
        files: vec![HookInstallFileReport {
            path: path.to_path_buf(),
            existed,
        }],
        removed_events,
    })
}

pub(super) fn hooks_installed_at(path: &Path) -> bool {
    let Ok(root) = read_existing_table(path) else {
        return false;
    };
    CODEX_HOOKS
        .iter()
        .all(|hook| has_rimz_hook_command(&root, hook.event))
}

fn managed_artifacts_at(path: &Path) -> bool {
    read_existing_table(path).is_ok_and(|root| {
        has_any_rimz_hook_command(&root)
            || root
                .get(HOOKS_TABLE)
                .and_then(toml::Value::as_table)
                .is_some_and(|hooks| hooks.contains_key(RIMZ_BLOCK))
    })
}

pub(super) fn untrusted_hook_events_at(path: &Path) -> Vec<String> {
    untrusted_hook_events(path, |_| true)
}

pub(super) fn untrusted_preflight_hook_events_at(path: &Path) -> Vec<String> {
    untrusted_hook_events(path, |hook| hook.required_for_preflight)
}

fn untrusted_hook_events(path: &Path, include: impl Fn(&HookEventSpec) -> bool) -> Vec<String> {
    let Ok(root) = read_existing_table(path) else {
        return Vec::new();
    };
    let state = root
        .get(HOOKS_TABLE)
        .and_then(toml::Value::as_table)
        .and_then(|hooks| hooks.get("state"))
        .and_then(toml::Value::as_table);
    let canonical = path
        .parent()
        .and_then(|home| home.canonicalize().ok())
        .zip(path.file_name())
        .map(|(home, name)| home.join(name));
    CODEX_HOOKS
        .iter()
        .filter(|hook| include(hook))
        .filter(|hook| {
            let slots = rimz_hook_slots(&root, hook.event);
            let token = snake_event_token(hook.event);
            let is_trusted = |slot: &HookSlot<'_>| {
                let Some(hash) = hook_hash(hook.event, slot.group, slot.handler) else {
                    return false;
                };
                [Some(path), canonical.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|prefix| {
                        let key = format!(
                            "{}:{token}:{}:{}",
                            prefix.display(),
                            slot.group_index,
                            slot.handler_index
                        );
                        state
                            .and_then(|state| state.get(&key))
                            .and_then(toml::Value::as_table)
                            .is_some_and(|entry| {
                                entry.get("trusted_hash").and_then(toml::Value::as_str)
                                    == Some(hash.as_str())
                                    && entry.get("enabled").and_then(toml::Value::as_bool)
                                        != Some(false)
                            })
                    })
            };
            !slots.is_empty() && !slots.iter().any(is_trusted)
        })
        .map(|hook| hook.event.to_owned())
        .collect()
}

pub(super) fn snake_event_token(event: &str) -> String {
    let mut out = String::with_capacity(event.len() + 4);
    for (i, c) in event.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) fn hook_hash(event: &str, group: &toml::Value, handler: &toml::Value) -> Option<String> {
    let handler = handler.as_table()?;
    if handler.get("type")?.as_str()? != "command" {
        return None;
    }
    let command = handler.get("command")?.as_str()?;
    let timeout = match handler.get("timeout") {
        Some(value) => u64::try_from(value.as_integer()?).ok()?,
        None if event == "Interrupt" => 1,
        None => 600,
    };
    let timeout = if event == "Interrupt" {
        timeout.clamp(1, 3)
    } else {
        timeout.max(1)
    };
    let run_async = match handler.get("async") {
        Some(value) => value.as_bool()?,
        None => false,
    };
    let mut normalized = BTreeMap::from([
        ("type", serde_json::Value::from("command")),
        ("command", command.into()),
        ("timeout", timeout.into()),
        ("async", run_async.into()),
    ]);
    if let Some(status) = handler.get("statusMessage") {
        normalized.insert("statusMessage", status.as_str()?.into());
    }
    if let Some(on_failure) = handler.get("onFailure") {
        let mode = on_failure.as_str()?;
        if !matches!(mode, "continue" | "block") {
            return None;
        }
        normalized.insert("onFailure", mode.into());
    }
    if let Some(limit) = handler.get("additionalContextLimit") {
        let limit = u64::try_from(limit.as_integer()?).ok()?;
        if matches!(
            event,
            "PreToolUse" | "PostToolUse" | "SessionStart" | "UserPromptSubmit" | "SubagentStart"
        ) && limit != 2500
        {
            normalized.insert("additionalContextLimit", limit.into());
        }
    }
    let matcher = match group.as_table()?.get("matcher") {
        Some(value) => Some(value.as_str()?),
        None => None,
    };
    let mut identity = BTreeMap::from([
        (
            "event_name",
            serde_json::Value::from(snake_event_token(event)),
        ),
        ("hooks", serde_json::to_value([normalized]).ok()?),
    ]);
    if !matches!(event, "UserPromptSubmit" | "Stop" | "Interrupt")
        && let Some(matcher) = matcher
    {
        identity.insert("matcher", matcher.into());
    }
    let json = serde_json::to_vec(&identity).ok()?;
    Some(format!("sha256:{}", hex::encode(Sha256::digest(json))))
}

fn hook_definition_drift_at(path: &Path) -> bool {
    let Ok(root) = read_existing_table(path) else {
        return false;
    };
    CODEX_HOOKS.iter().any(|hook| {
        let frozen = frozen_hook_group(hook);
        let expected = hook_hash(hook.event, &frozen, &frozen["hooks"][0]);
        rimz_hook_slots(&root, hook.event).iter().any(|slot| {
            hook_hash(hook.event, slot.group, slot.handler)
                .is_none_or(|hash| Some(hash) != expected)
        })
    })
}

#[cfg(any(test, feature = "testkit"))]
pub(in crate::agents) fn trust_hook_config_for_test(
    path: &Path,
    excluded_events: &[&str],
) -> Result<()> {
    let fixture_err = |reason: String| AgentErr::Install {
        agent: "codex",
        reason,
    };
    if let Some(unknown) = excluded_events
        .iter()
        .find(|event| !CODEX_HOOKS.iter().any(|hook| hook.event == **event))
    {
        return Err(fixture_err(format!(
            "excluded event {unknown} is not a Codex hook"
        )));
    }
    let root = read_existing_table(path)?;
    let mut entries = Vec::new();
    for hook in CODEX_HOOKS
        .iter()
        .filter(|hook| !excluded_events.contains(&hook.event))
    {
        let slots = rimz_hook_slots(&root, hook.event);
        if slots.is_empty() {
            return Err(fixture_err(format!(
                "test hook {} is not installed; install before trusting",
                hook.event
            )));
        }
        for slot in slots {
            let hash = hook_hash(hook.event, slot.group, slot.handler)
                .ok_or_else(|| fixture_err(format!("test hook {} cannot be hashed", hook.event)))?;
            let key = format!(
                "{}:{}:{}:{}",
                path.display(),
                snake_event_token(hook.event),
                slot.group_index,
                slot.handler_index
            );
            entries.push((key, hash));
        }
    }
    if entries.is_empty() {
        return Ok(());
    }
    let mut doc = read_existing_document(path)?;
    let invalid = || fixture_err(format!("hooks.state in {} must be a table", path.display()));
    let mut state = ensure_hooks_state_mut(&mut doc, invalid)?;
    for (key, hash) in entries {
        let entry = toml::Value::Table(toml::Table::from_iter([(
            "trusted_hash".into(),
            toml::Value::String(hash),
        )]));
        state.insert_toml_value(&key, &entry);
    }
    let text = doc.to_string();
    provider_file::write_bytes(path, text.as_bytes())?;
    Ok(())
}

pub(super) fn read_existing_table(path: &Path) -> Result<toml::Table> {
    match read_optional_file("codex", path)? {
        None => Ok(toml::Table::new()),
        Some(text) if text.trim().is_empty() => Ok(toml::Table::new()),
        Some(text) => {
            toml::from_str::<toml::Table>(&text).map_err(|source| AgentErr::InstallParse {
                agent: "codex",
                path: path.to_path_buf(),
                source: Box::new(source),
            })
        }
    }
}

fn read_existing_document(path: &Path) -> Result<DocumentMut> {
    match read_optional_file("codex", path)? {
        None => Ok(DocumentMut::new()),
        Some(text) => text
            .parse::<DocumentMut>()
            .map_err(|source| AgentErr::InstallParse {
                agent: "codex",
                path: path.to_path_buf(),
                source: Box::new(source),
            }),
    }
}

pub(super) fn adopt_config(existing: &Path, target: &Path) -> Result<Option<String>> {
    let original = read_existing_table(existing)?;
    let Some(state) = original
        .get(HOOKS_TABLE)
        .and_then(|hooks| hooks.get("state"))
        .and_then(toml::Value::as_table)
        .filter(|state| !state.is_empty())
    else {
        return Ok(None);
    };
    let mut doc = read_existing_document(target)?;
    let invalid = || AgentErr::Install {
        agent: "codex",
        reason: format!("hooks.state in {} must be a table", target.display()),
    };
    let mut target_state = ensure_hooks_state_mut(&mut doc, invalid)?;
    let mut carried = 0;
    for (key, value) in state {
        if !target_state.contains_key(key) {
            target_state.insert_toml_value(key, value);
            carried += 1;
        }
    }
    if carried == 0 {
        return Ok(None);
    }
    let text = doc.to_string();
    provider_file::write_bytes(target, text.as_bytes())?;
    let entries = if carried == 1 { "entry" } else { "entries" };
    Ok(Some(format!(
        "carried {carried} hook trust {entries} from {} into {}",
        existing.display(),
        target.display()
    )))
}

enum StateTableMut<'a> {
    Table(&'a mut Table),
    Inline(&'a mut InlineTable),
}

impl StateTableMut<'_> {
    fn contains_key(&self, key: &str) -> bool {
        match self {
            Self::Table(table) => table.contains_key(key),
            Self::Inline(inline) => inline.contains_key(key),
        }
    }

    fn insert_toml_value(&mut self, key: &str, value: &toml::Value) {
        match self {
            Self::Table(table) => {
                table.insert(key, toml_value_to_item(value));
            }
            Self::Inline(inline) => {
                inline.insert(key, toml_value_to_value(value));
            }
        }
    }
}

fn ensure_hooks_state_mut(
    doc: &mut DocumentMut,
    invalid: impl Fn() -> AgentErr,
) -> Result<StateTableMut<'_>> {
    if !doc.contains_key(HOOKS_TABLE) {
        let mut hooks = Table::new();
        hooks.set_implicit(true);
        doc.insert(HOOKS_TABLE, Item::Table(hooks));
    }
    let hooks = doc.get_mut(HOOKS_TABLE).ok_or_else(&invalid)?;
    match hooks {
        Item::Table(hooks_table) => {
            if !hooks_table.contains_key("state") {
                let mut state = Table::new();
                state.set_implicit(true);
                hooks_table.insert("state", Item::Table(state));
            }
            match hooks_table.get_mut("state") {
                Some(Item::Table(state)) => Ok(StateTableMut::Table(state)),
                Some(Item::Value(Value::InlineTable(state))) => Ok(StateTableMut::Inline(state)),
                _ => Err(invalid()),
            }
        }
        Item::Value(Value::InlineTable(hooks_inline)) => {
            if !hooks_inline.contains_key("state") {
                hooks_inline.insert("state", Value::InlineTable(InlineTable::new()));
            }
            match hooks_inline.get_mut("state") {
                Some(Value::InlineTable(state)) => Ok(StateTableMut::Inline(state)),
                _ => Err(invalid()),
            }
        }
        _ => Err(invalid()),
    }
}

fn toml_value_to_item(value: &toml::Value) -> Item {
    match value {
        toml::Value::Table(map) => Item::Table(toml_table_to_doc_table(map)),
        other => Item::Value(toml_value_to_value(other)),
    }
}

fn toml_table_to_doc_table(map: &toml::Table) -> Table {
    let mut table = Table::new();
    for (k, v) in map {
        if !matches!(v, toml::Value::Table(_)) && !is_non_empty_table_array(v) {
            table.insert(k, Item::Value(toml_value_to_value(v)));
        }
    }
    for (k, v) in map {
        match v {
            toml::Value::Table(sub) => {
                table.insert(k, Item::Table(toml_table_to_doc_table(sub)));
            }
            toml::Value::Array(items) if is_non_empty_table_array(v) => {
                let mut arr = ArrayOfTables::new();
                for item in items {
                    if let toml::Value::Table(sub) = item {
                        arr.push(toml_table_to_doc_table(sub));
                    }
                }
                table.insert(k, Item::ArrayOfTables(arr));
            }
            _ => {}
        }
    }
    table
}

fn is_non_empty_table_array(value: &toml::Value) -> bool {
    matches!(
        value,
        toml::Value::Array(items) if !items.is_empty() && items.iter().all(toml::Value::is_table)
    )
}

fn toml_value_to_value(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(s) => Value::from(s.as_str()),
        toml::Value::Integer(i) => Value::from(*i),
        toml::Value::Float(f) => Value::from(*f),
        toml::Value::Boolean(b) => Value::from(*b),
        toml::Value::Datetime(dt) => dt
            .to_string()
            .parse::<toml_edit::Datetime>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::from(dt.to_string())),
        toml::Value::Array(items) => {
            let mut arr = toml_edit::Array::new();
            for item in items {
                arr.push(toml_value_to_value(item));
            }
            Value::Array(arr)
        }
        toml::Value::Table(map) => {
            let mut inline = InlineTable::new();
            for (k, v) in map {
                inline.insert(k, toml_value_to_value(v));
            }
            Value::InlineTable(inline)
        }
    }
}

fn ensure_hooks_table_doc(doc: &mut DocumentMut) {
    let mut rescued = Vec::new();
    match doc.get(HOOKS_TABLE) {
        None => {
            let mut hooks = Table::new();
            hooks.set_implicit(true);
            doc.insert(HOOKS_TABLE, Item::Table(hooks));
        }
        Some(Item::Table(_)) => {}
        Some(Item::Value(Value::InlineTable(_))) => {
            let next_value = next_value_key(doc.as_table(), HOOKS_TABLE);
            if let Some((key, item)) = doc.as_table_mut().remove_entry(HOOKS_TABLE) {
                let mut comments = String::new();
                collect_key_comments(&key, &mut comments);
                if let Item::Value(Value::InlineTable(inline)) = item {
                    collect_decor_comments(inline.decor(), &mut comments);
                    collect_raw_comments(inline.trailing().as_str(), &mut comments);
                    let mut converted = inline.into_table();
                    if converted
                        .iter()
                        .all(|(_, item)| matches!(item, Item::Table(_) | Item::ArrayOfTables(_)))
                    {
                        converted.set_implicit(true);
                    }
                    doc.insert(HOOKS_TABLE, Item::Table(converted));
                }
                route_value_comments(
                    doc.as_table_mut(),
                    next_value.as_deref(),
                    0,
                    comments,
                    &mut rescued,
                );
            }
        }
        Some(_) => {
            let next_value = next_value_key(doc.as_table(), HOOKS_TABLE);
            if let Some((key, item)) = doc.as_table_mut().remove_entry(HOOKS_TABLE) {
                let mut comments = String::new();
                collect_item_comments(Some(&key), &item, &mut comments);
                route_value_comments(
                    doc.as_table_mut(),
                    next_value.as_deref(),
                    0,
                    comments,
                    &mut rescued,
                );
            }
            let mut hooks = Table::new();
            hooks.set_implicit(true);
            doc.insert(HOOKS_TABLE, Item::Table(hooks));
        }
    }
    place_rescued_comments(doc, rescued);
}

fn insert_rimz_hook_group_doc(doc: &mut DocumentMut, hook: &HookEventSpec) {
    let frozen = frozen_hook_group(hook);
    let frozen_table = || {
        frozen
            .as_table()
            .map(toml_table_to_doc_table)
            .unwrap_or_default()
    };
    let mut rescued = Vec::new();
    if let Some(Item::Table(hooks)) = doc.get_mut(HOOKS_TABLE) {
        match hooks.get_mut(hook.event) {
            Some(Item::ArrayOfTables(groups)) => {
                groups.push(frozen_table());
            }
            Some(Item::Value(Value::Array(groups))) => {
                groups.push(toml_value_to_value(&frozen));
            }
            Some(_) => {
                let hooks_pos = hooks.position().unwrap_or(0);
                let mut tail = String::new();
                remove_table_key_preserving_comments(
                    hooks,
                    hook.event,
                    hooks_pos,
                    &mut tail,
                    &mut rescued,
                );
                if !tail.is_empty() {
                    rescued.push(RescuedComment {
                        pos: hooks_pos,
                        text: tail,
                    });
                }
                let mut groups = ArrayOfTables::new();
                groups.push(frozen_table());
                hooks.insert(hook.event, Item::ArrayOfTables(groups));
            }
            None => {
                let mut groups = ArrayOfTables::new();
                groups.push(frozen_table());
                hooks.insert(hook.event, Item::ArrayOfTables(groups));
            }
        }
    }
    place_rescued_comments(doc, rescued);
}

fn frozen_hook_group(hook: &HookEventSpec) -> toml::Value {
    let handler = toml::Table::from_iter([
        ("type".to_owned(), toml::Value::String("command".to_owned())),
        (
            "command".to_owned(),
            toml::Value::String(RIMZ_HOOK_COMMAND.to_owned()),
        ),
        (
            "timeout".to_owned(),
            toml::Value::Integer(CODEX_HOOK_TIMEOUT_SECS),
        ),
    ]);
    let mut group = toml::Table::from_iter([(
        "hooks".to_owned(),
        toml::Value::Array(vec![toml::Value::Table(handler)]),
    )]);
    if let Some(matcher) = hook.matcher {
        group.insert(
            "matcher".to_owned(),
            toml::Value::String(matcher.to_owned()),
        );
    }
    toml::Value::Table(group)
}

struct RescuedComment {
    pos: isize,
    text: String,
}

#[derive(Clone)]
enum TableStep {
    Key(String),
    ArrayIndex(String, usize),
}

fn strip_all_rimz_hooks_doc(doc: &mut DocumentMut) -> (Vec<String>, bool) {
    let mut rescued = Vec::new();
    let (mut removed, stripped) = strip_rimz_hook_commands_doc(doc, &mut rescued);
    let (legacy_removed, removed_block) = remove_rimz_block_doc(doc, &mut rescued);
    removed.extend(legacy_removed);
    place_rescued_comments(doc, rescued);
    (removed, stripped || removed_block)
}

fn strip_rimz_hook_commands_doc(
    doc: &mut DocumentMut,
    rescued: &mut Vec<RescuedComment>,
) -> (Vec<String>, bool) {
    let mut removed = Vec::new();
    let mut changed = false;
    let mut tail_value_comments = String::new();
    let mut hooks_pos = 0;

    let hooks_empty = match doc.get_mut(HOOKS_TABLE) {
        Some(Item::Table(hooks_table)) => {
            hooks_pos = hooks_table.position().unwrap_or(0);
            let event_names: Vec<String> =
                hooks_table.iter().map(|(key, _)| key.to_owned()).collect();
            for event in event_names {
                let mut event_changed = false;
                let mut remove_event = false;
                match hooks_table.get_mut(&event) {
                    Some(Item::ArrayOfTables(groups)) => {
                        for idx in (0..groups.len()).rev() {
                            let Some(group) = groups.get_mut(idx) else {
                                continue;
                            };
                            let group_pos = group.position().unwrap_or(hooks_pos);
                            if strip_rimz_handlers_from_table_like(group, group_pos, rescued) {
                                event_changed = true;
                                changed = true;
                                removed.push(event.clone());
                                if group_has_empty_handlers(group) {
                                    let removed_group = groups.remove(idx);
                                    rescue_table_comments(&removed_group, hooks_pos, rescued);
                                }
                            }
                        }
                        remove_event = event_changed && groups.is_empty();
                    }
                    Some(Item::Value(Value::Array(groups))) => {
                        let group_changed =
                            strip_inline_groups(groups, &event, hooks_pos, &mut removed, rescued);
                        changed |= group_changed;
                        remove_event = group_changed && groups.is_empty();
                    }
                    _ => {}
                }
                if remove_event {
                    remove_table_key_preserving_comments(
                        hooks_table,
                        &event,
                        hooks_pos,
                        &mut tail_value_comments,
                        rescued,
                    );
                }
            }
            changed && hooks_table.is_empty()
        }
        Some(Item::Value(Value::InlineTable(hooks_inline))) => {
            let event_names: Vec<String> =
                hooks_inline.iter().map(|(key, _)| key.to_owned()).collect();
            for event in event_names {
                let remove_event = if let Some(Value::Array(groups)) = hooks_inline.get_mut(&event)
                {
                    let group_changed =
                        strip_inline_groups(groups, &event, 0, &mut removed, rescued);
                    changed |= group_changed;
                    group_changed && groups.is_empty()
                } else {
                    false
                };
                if remove_event {
                    remove_inline_table_key_preserving_comments(hooks_inline, &event);
                }
            }
            changed && hooks_inline.is_empty()
        }
        _ => return (Vec::new(), false),
    };

    if hooks_empty {
        remove_hooks_table_preserving_comments(doc, hooks_pos, tail_value_comments, rescued);
    } else if !tail_value_comments.is_empty() {
        rescued.push(RescuedComment {
            pos: hooks_pos,
            text: tail_value_comments,
        });
    }
    (removed, changed)
}

fn strip_inline_groups(
    groups: &mut toml_edit::Array,
    event: &str,
    fallback_pos: isize,
    removed: &mut Vec<String>,
    rescued: &mut Vec<RescuedComment>,
) -> bool {
    let mut event_changed = false;
    for idx in (0..groups.len()).rev() {
        let Some(Value::InlineTable(group)) = groups.get_mut(idx) else {
            continue;
        };
        if strip_rimz_handlers_from_table_like(group, fallback_pos, rescued) {
            event_changed = true;
            removed.push(event.to_owned());
            if group_has_empty_handlers(group) {
                let removed_group = groups.remove(idx);
                rescue_removed_array_value(groups, idx, &removed_group);
            }
        }
    }
    event_changed
}

fn strip_rimz_handlers_from_table_like(
    group: &mut dyn TableLike,
    group_pos: isize,
    rescued: &mut Vec<RescuedComment>,
) -> bool {
    let mut removed = false;
    match group.get_mut("hooks") {
        Some(Item::ArrayOfTables(handlers)) => {
            for idx in (0..handlers.len()).rev() {
                if handlers
                    .get(idx)
                    .is_some_and(|handler| is_rimz_doc_handler(handler))
                {
                    let removed_handler = handlers.remove(idx);
                    rescue_table_comments(&removed_handler, group_pos, rescued);
                    removed = true;
                }
            }
        }
        Some(Item::Value(Value::Array(handlers))) => {
            for idx in (0..handlers.len()).rev() {
                if let Some(Value::InlineTable(handler)) = handlers.get(idx)
                    && is_rimz_doc_handler(handler)
                {
                    let removed_handler = handlers.remove(idx);
                    rescue_removed_array_value(handlers, idx, &removed_handler);
                    removed = true;
                }
            }
        }
        _ => {}
    }
    removed
}

fn group_has_empty_handlers(group: &dyn TableLike) -> bool {
    match group.get("hooks") {
        Some(Item::ArrayOfTables(handlers)) => handlers.is_empty(),
        Some(Item::Value(Value::Array(handlers))) => handlers.is_empty(),
        _ => false,
    }
}

fn is_rimz_doc_handler(handler: &dyn TableLike) -> bool {
    handler
        .get("command")
        .and_then(Item::as_str)
        .is_some_and(|command| command.contains(RIMZ_HOOK_MARKER))
}

pub(super) fn has_rimz_hook_command(root: &toml::Table, event: &str) -> bool {
    !rimz_hook_slots(root, event).is_empty()
}

struct HookSlot<'a> {
    group_index: usize,
    handler_index: usize,
    group: &'a toml::Value,
    handler: &'a toml::Value,
}

fn rimz_hook_slots<'a>(root: &'a toml::Table, event: &str) -> Vec<HookSlot<'a>> {
    let Some(groups) = root
        .get(HOOKS_TABLE)
        .and_then(toml::Value::as_table)
        .and_then(|hooks| hooks.get(event))
        .and_then(toml::Value::as_array)
    else {
        return Vec::new();
    };
    groups
        .iter()
        .enumerate()
        .filter_map(|(group_index, value)| {
            let handlers = value.as_table()?.get("hooks")?.as_array()?;
            Some((group_index, value, handlers))
        })
        .flat_map(|(group_index, group, handlers)| {
            handlers
                .iter()
                .enumerate()
                .filter(|(_, handler)| is_current_rimz_hook_handler(handler))
                .map(move |(handler_index, handler)| HookSlot {
                    group_index,
                    handler_index,
                    group,
                    handler,
                })
        })
        .collect()
}

fn has_any_rimz_hook_command(root: &toml::Table) -> bool {
    root.get(HOOKS_TABLE)
        .and_then(toml::Value::as_table)
        .is_some_and(|hooks| {
            hooks.values().any(|value| {
                value.as_array().is_some_and(|groups| {
                    groups.iter().any(|group| {
                        group
                            .as_table()
                            .and_then(|table| table.get("hooks"))
                            .and_then(toml::Value::as_array)
                            .is_some_and(|handlers| handlers.iter().any(is_rimz_hook_handler))
                    })
                })
            })
        })
}

fn handler_command(handler: &toml::Value) -> Option<&str> {
    handler
        .as_table()
        .and_then(|table| table.get("command"))
        .and_then(toml::Value::as_str)
}

fn is_current_rimz_hook_handler(handler: &toml::Value) -> bool {
    handler_command(handler).is_some_and(|command| command == RIMZ_HOOK_COMMAND)
}

fn is_rimz_hook_handler(handler: &toml::Value) -> bool {
    handler_command(handler).is_some_and(|command| command.contains(RIMZ_HOOK_MARKER))
}

fn remove_rimz_block_doc(
    doc: &mut DocumentMut,
    rescued: &mut Vec<RescuedComment>,
) -> (Vec<String>, bool) {
    let mut removed_events = Vec::new();
    let mut removed = false;
    let mut hooks_pos = 0;
    let mut tail_value_comments = String::new();

    let hooks_empty = match doc.get_mut(HOOKS_TABLE) {
        Some(Item::Table(hooks_table)) => {
            hooks_pos = hooks_table.position().unwrap_or(0);
            if let Some(removed_item) = remove_table_key_preserving_comments(
                hooks_table,
                RIMZ_BLOCK,
                hooks_pos,
                &mut tail_value_comments,
                rescued,
            ) {
                removed = true;
                removed_events = removed_item
                    .as_table_like()
                    .map(extract_legacy_events)
                    .unwrap_or_default();
                hooks_table.is_empty()
            } else {
                false
            }
        }
        Some(Item::Value(Value::InlineTable(hooks_inline))) => {
            if hooks_inline.contains_key(RIMZ_BLOCK) {
                if let Some(table) = hooks_inline
                    .get(RIMZ_BLOCK)
                    .and_then(Value::as_inline_table)
                {
                    removed_events = extract_legacy_events(table);
                }
                remove_inline_table_key_preserving_comments(hooks_inline, RIMZ_BLOCK);
                removed = true;
                hooks_inline.is_empty()
            } else {
                false
            }
        }
        _ => return (Vec::new(), false),
    };

    if hooks_empty {
        remove_hooks_table_preserving_comments(doc, hooks_pos, tail_value_comments, rescued);
    } else if !tail_value_comments.is_empty() {
        rescued.push(RescuedComment {
            pos: hooks_pos,
            text: tail_value_comments,
        });
    }
    (removed_events, removed)
}

fn remove_table_key_preserving_comments(
    table: &mut Table,
    key: &str,
    fallback_pos: isize,
    tail_value_comments: &mut String,
    rescued: &mut Vec<RescuedComment>,
) -> Option<Item> {
    let next_value = next_value_key(table, key);
    let (removed_key, item) = table.remove_entry(key)?;
    let mut comments = String::new();
    collect_item_comments(Some(&removed_key), &item, &mut comments);
    if !comments.is_empty() {
        if is_value_rendering_entry(&item) {
            if let Some(next_key) = next_value.as_deref() {
                prepend_to_first_leaf_key(table, next_key, &comments);
            } else {
                tail_value_comments.push_str(&comments);
            }
        } else {
            rescued.push(RescuedComment {
                pos: item_position(&item, fallback_pos),
                text: comments,
            });
        }
    }
    Some(item)
}

fn extract_legacy_events(table: &dyn TableLike) -> Vec<String> {
    table
        .get("events")
        .and_then(Item::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn remove_hooks_table_preserving_comments(
    doc: &mut DocumentMut,
    hooks_pos: isize,
    tail_value_comments: String,
    rescued: &mut Vec<RescuedComment>,
) {
    let next_root_value = next_value_key(doc.as_table(), HOOKS_TABLE);
    let Some((key, item)) = doc.as_table_mut().remove_entry(HOOKS_TABLE) else {
        if !tail_value_comments.is_empty() {
            rescued.push(RescuedComment {
                pos: hooks_pos,
                text: tail_value_comments,
            });
        }
        return;
    };
    let mut comments = String::new();
    collect_item_comments(Some(&key), &item, &mut comments);
    comments.push_str(&tail_value_comments);
    if is_value_rendering_entry(&item) {
        route_value_comments(
            doc.as_table_mut(),
            next_root_value.as_deref(),
            0,
            comments,
            rescued,
        );
    } else if !comments.is_empty() {
        let pos = item_position(&item, hooks_pos);
        rescued.push(RescuedComment {
            pos,
            text: comments,
        });
    }
}

fn route_value_comments(
    table: &mut Table,
    next_value: Option<&str>,
    fallback_pos: isize,
    comments: String,
    rescued: &mut Vec<RescuedComment>,
) {
    if comments.is_empty() {
        return;
    }
    if let Some(next_key) = next_value {
        prepend_to_first_leaf_key(table, next_key, &comments);
    } else {
        rescued.push(RescuedComment {
            pos: fallback_pos,
            text: comments,
        });
    }
}

fn is_value_rendering_entry(item: &Item) -> bool {
    match item {
        Item::Value(_) => true,
        Item::Table(table) => table.is_dotted(),
        _ => false,
    }
}

fn item_position(item: &Item, fallback: isize) -> isize {
    match item {
        Item::Table(table) => table.position().unwrap_or(fallback),
        Item::ArrayOfTables(arr) => arr
            .iter()
            .next()
            .and_then(Table::position)
            .unwrap_or(fallback),
        _ => fallback,
    }
}

fn next_value_key(table: &Table, after_key: &str) -> Option<String> {
    let mut seen = false;
    for (key, item) in table.iter() {
        if seen {
            if is_value_rendering_entry(item) {
                return Some(key.to_owned());
            }
        } else if key == after_key {
            seen = true;
        }
    }
    None
}

fn prepend_to_first_leaf_key(table: &mut Table, key: &str, comments: &str) {
    let nested_first = match table.get(key) {
        Some(Item::Table(sub)) if sub.is_dotted() => sub
            .iter()
            .find(|(_, item)| is_value_rendering_entry(item))
            .map(|(k, _)| k.to_owned()),
        _ => None,
    };
    if let Some(child_key) = nested_first
        && let Some(Item::Table(sub)) = table.get_mut(key)
    {
        prepend_to_first_leaf_key(sub, &child_key, comments);
        return;
    }
    if let Some(mut key_mut) = table.key_mut(key) {
        prepend_key_decor_comments(&mut key_mut, comments, false);
    }
}

fn prepend_key_decor_comments(key: &mut KeyMut<'_>, comments: &str, inline_table: bool) {
    let existing = key
        .leaf_decor()
        .prefix()
        .and_then(RawString::as_str)
        .unwrap_or("");
    let next = if inline_table && !existing.starts_with('\n') && !existing.starts_with("\r\n") {
        format!("\n{comments}{existing}")
    } else {
        format!("{comments}{existing}")
    };
    key.leaf_decor_mut().set_prefix(next);
}

fn remove_inline_table_key_preserving_comments(inline: &mut InlineTable, target: &str) {
    let next_key = {
        let mut seen = false;
        let mut found = None;
        for (key, _) in inline.iter() {
            if seen {
                found = Some(key.to_owned());
                break;
            }
            if key == target {
                seen = true;
            }
        }
        found
    };
    let Some((key, value)) = inline.remove_entry(target) else {
        return;
    };
    let mut comments = String::new();
    collect_key_comments(&key, &mut comments);
    collect_value_comments(&value, &mut comments);
    if comments.is_empty() {
        return;
    }
    if let Some(next_key) = next_key
        && let Some(mut key_mut) = inline.key_mut(&next_key)
    {
        prepend_key_decor_comments(&mut key_mut, &comments, true);
    } else {
        let existing = inline.trailing().as_str().unwrap_or("");
        let rest = strip_leading_newline(existing);
        inline.set_trailing(format!("\n{comments}{rest}"));
    }
}

fn rescue_removed_array_value(array: &mut toml_edit::Array, idx: usize, removed: &Value) {
    let mut comments = String::new();
    collect_value_comments(removed, &mut comments);
    if comments.is_empty() {
        return;
    }
    if let Some(next_val) = array.get_mut(idx) {
        let next = {
            let existing = next_val
                .decor()
                .prefix()
                .and_then(RawString::as_str)
                .unwrap_or("");
            let rest = strip_leading_newline(existing);
            format!("\n{comments}{rest}")
        };
        next_val.decor_mut().set_prefix(next);
    } else {
        let existing = array.trailing().as_str().unwrap_or("");
        let rest = strip_leading_newline(existing);
        array.set_trailing(format!("\n{comments}{rest}"));
    }
}

fn strip_leading_newline(text: &str) -> &str {
    text.strip_prefix("\r\n")
        .or_else(|| text.strip_prefix('\n'))
        .unwrap_or(text)
}

fn rescue_table_comments(table: &Table, fallback_pos: isize, rescued: &mut Vec<RescuedComment>) {
    let mut comments = String::new();
    collect_table_comments(table, &mut comments);
    if !comments.is_empty() {
        rescued.push(RescuedComment {
            pos: table.position().unwrap_or(fallback_pos),
            text: comments,
        });
    }
}

fn extract_comment_lines(raw: &str) -> Option<String> {
    let mut first_start = None;
    let mut last_end = None;
    let mut offset = 0;
    for line in raw.split_inclusive('\n') {
        if line.trim_start().starts_with('#') {
            first_start.get_or_insert(offset);
            last_end = Some(offset + line.len());
        }
        offset += line.len();
    }
    let (start, end) = (first_start?, last_end?);
    let mut block = raw[start..end].to_owned();
    if !block.ends_with('\n') {
        block.push('\n');
    }
    Some(block)
}

fn collect_raw_comments(raw: Option<&str>, out: &mut String) {
    if let Some(raw) = raw
        && let Some(comments) = extract_comment_lines(raw)
    {
        out.push_str(&comments);
    }
}

fn collect_decor_comments(decor: &Decor, out: &mut String) {
    collect_raw_comments(decor.prefix().and_then(RawString::as_str), out);
    if let Some(suffix) = decor.suffix().and_then(RawString::as_str)
        && let Some(pos) = suffix.find('#')
    {
        out.push_str(suffix[pos..].trim_end());
        out.push('\n');
    }
}

fn collect_key_comments(key: &Key, out: &mut String) {
    collect_decor_comments(key.leaf_decor(), out);
    collect_decor_comments(key.dotted_decor(), out);
}

fn collect_table_comments(table: &Table, out: &mut String) {
    collect_decor_comments(table.decor(), out);
    for (k, _) in table.iter() {
        if let Some((key, item)) = table.get_key_value(k) {
            collect_item_comments(Some(key), item, out);
        }
    }
}

fn collect_item_comments(key: Option<&Key>, item: &Item, out: &mut String) {
    if let Some(key) = key {
        collect_key_comments(key, out);
    }
    match item {
        Item::Table(table) => collect_table_comments(table, out),
        Item::ArrayOfTables(arr) => {
            for table in arr.iter() {
                collect_table_comments(table, out);
            }
        }
        Item::Value(value) => collect_value_comments(value, out),
        Item::None => {}
    }
}

fn collect_value_comments(value: &Value, out: &mut String) {
    collect_decor_comments(value.decor(), out);
    match value {
        Value::Array(arr) => {
            for elem in arr.iter() {
                collect_value_comments(elem, out);
            }
            collect_raw_comments(arr.trailing().as_str(), out);
        }
        Value::InlineTable(inline) => {
            for (k, _) in inline.iter() {
                if let Some((key, item)) = inline.get_key_value(k) {
                    collect_item_comments(Some(key), item, out);
                }
            }
            collect_raw_comments(inline.trailing().as_str(), out);
        }
        _ => {}
    }
}

fn place_rescued_comments(doc: &mut DocumentMut, mut rescued: Vec<RescuedComment>) {
    if rescued.is_empty() {
        return;
    }
    rescued.sort_by_key(|comment| comment.pos);

    let mut visible = Vec::new();
    let mut path = Vec::new();
    let mut last_position = 0;
    collect_visible_tables(
        doc.as_table(),
        &mut path,
        false,
        &mut last_position,
        &mut visible,
    );
    visible.sort_by_key(|(pos, _)| *pos);

    let mut by_target: BTreeMap<Option<usize>, String> = BTreeMap::new();
    for comment in rescued {
        let target = visible.iter().position(|(pos, _)| *pos > comment.pos);
        by_target.entry(target).or_default().push_str(&comment.text);
    }

    let root_has_values = !doc.as_table().get_values().is_empty();
    let doc_has_content = root_has_values || !visible.is_empty();

    for (target, comments) in by_target {
        match target {
            Some(idx) => {
                let is_first_in_doc = idx == 0 && !root_has_values;
                if let Some(table) = table_at_path_mut(doc.as_table_mut(), &visible[idx].1) {
                    prepend_table_comments(table, &comments, is_first_in_doc);
                }
            }
            None => {
                prepend_doc_trailing_comments(doc, &comments, doc_has_content);
            }
        }
    }
}

fn collect_visible_tables(
    table: &Table,
    path: &mut Vec<TableStep>,
    is_array: bool,
    last_position: &mut isize,
    visible: &mut Vec<(isize, Vec<TableStep>)>,
) {
    if !table.is_dotted() {
        if let Some(pos) = table.position() {
            *last_position = pos;
        }
        if !path.is_empty() && (is_array || !(table.is_implicit() && table.get_values().is_empty()))
        {
            visible.push((*last_position, path.clone()));
        }
    }
    for (key, item) in table.iter() {
        match item {
            Item::Table(sub) => {
                path.push(TableStep::Key(key.to_owned()));
                collect_visible_tables(sub, path, false, last_position, visible);
                path.pop();
            }
            Item::ArrayOfTables(arr) => {
                for (idx, sub) in arr.iter().enumerate() {
                    path.push(TableStep::ArrayIndex(key.to_owned(), idx));
                    collect_visible_tables(sub, path, true, last_position, visible);
                    path.pop();
                }
            }
            _ => {}
        }
    }
}

fn table_at_path_mut<'a>(mut table: &'a mut Table, path: &[TableStep]) -> Option<&'a mut Table> {
    for step in path {
        table = match step {
            TableStep::Key(key) => table.get_mut(key)?.as_table_mut()?,
            TableStep::ArrayIndex(key, idx) => table
                .get_mut(key)?
                .as_array_of_tables_mut()?
                .get_mut(*idx)?,
        };
    }
    Some(table)
}

fn prepend_table_comments(table: &mut Table, comments: &str, is_first_in_doc: bool) {
    let lead = if is_first_in_doc { "" } else { "\n" };
    let next = match table.decor().prefix().and_then(RawString::as_str) {
        Some(existing) => format!("{lead}{comments}{existing}"),
        None => {
            let sep = if is_first_in_doc { "" } else { "\n" };
            format!("{lead}{comments}{sep}")
        }
    };
    table.decor_mut().set_prefix(next);
}

fn prepend_doc_trailing_comments(doc: &mut DocumentMut, comments: &str, has_content: bool) {
    let lead = if has_content { "\n" } else { "" };
    let existing = doc.trailing().as_str().unwrap_or("");
    let next = if existing.trim().is_empty() {
        format!("{lead}{comments}")
    } else {
        format!("{lead}{comments}{existing}")
    };
    doc.set_trailing(next);
}
