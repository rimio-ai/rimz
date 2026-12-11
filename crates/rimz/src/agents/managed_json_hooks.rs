//! Strict JSON-object settings I/O plus managed `hooks.<Event>` merge semantics.

use std::path::Path;

use serde_json::{Map, Value};

use super::hook_types::HookEventSpec;
use super::managed_env_list::ManagedEnvPath;
use super::managed_statusline::{self, ManagedStatusLineSpec};
use super::settings_json;
use super::{
    AgentErr, HookInstallFilePreview, HookInstallFileReport, HookInstallPreview, HookInstallReport,
    HookUninstallReport, Result, read_optional_file,
};

const HOOKS_KEY: &str = "hooks";
const RIMZ_MANAGED_KEY: &str = "_rimz_managed";
const RIMZ_SYNC_KEY: &str = "_rimz_sync";

#[derive(Clone, Copy)]
pub(super) enum SyncEncoding {
    EntryMarker,
    HandlerAsync,
    None,
}

pub(super) struct ManagedJsonHookSpec {
    pub agent: &'static str,
    pub catalog: &'static [HookEventSpec],
    pub command: &'static str,
    pub legacy_command_marker: &'static str,
    pub timeout: u64,
    pub sync: SyncEncoding,
    pub status_lines: &'static [&'static ManagedStatusLineSpec],
    pub retired_status_lines: &'static [&'static ManagedStatusLineSpec],
}

impl ManagedJsonHookSpec {
    pub(super) fn install_into(&self, path: &Path) -> Result<HookInstallReport> {
        self.install_into_with(path, &[])
    }

    /// [`Self::install_into`], also listing each wanted entry of `env_paths` in
    /// the settings `env` block and removing each unwanted one.
    pub(super) fn install_into_with(
        &self,
        path: &Path,
        env_paths: &[ManagedEnvPath<'_>],
    ) -> Result<HookInstallReport> {
        let existed = path.exists();
        let (root, installed_events) = self.candidate_from(self.read_json(path)?, env_paths)?;
        self.write_json(path, &root)?;
        Ok(HookInstallReport {
            plugin_dir: None,
            agent: self.agent,
            files: vec![HookInstallFileReport {
                path: path.to_path_buf(),
                existed,
            }],
            installed_events,
        })
    }

    pub(super) fn preview_at(&self, path: &Path) -> Result<HookInstallPreview> {
        self.preview_at_with(path, &[])
    }

    pub(super) fn preview_at_with(
        &self,
        path: &Path,
        env_paths: &[ManagedEnvPath<'_>],
    ) -> Result<HookInstallPreview> {
        let original = read_optional_file(self.agent, path)?;
        let existed = original.is_some();
        let existing = match original.as_deref() {
            Some(text) => settings_json::parse_json_object(self.agent, path, text)?,
            None => Map::new(),
        };
        let status_line_change = self
            .status_lines
            .first()
            .and_then(|spec| managed_statusline::classify(&existing, spec));
        let (candidate, planned_events) = self.candidate_from(existing, env_paths)?;
        Ok(HookInstallPreview {
            agent: self.agent,
            files: vec![HookInstallFilePreview {
                path: path.to_path_buf(),
                existed,
                original,
                candidate: self.render_json(&candidate)?,
            }],
            planned_events,
            status_line_change,
            plugin_dir: None,
        })
    }

    pub(super) fn uninstall_from(&self, path: &Path) -> Result<HookUninstallReport> {
        self.uninstall_from_with(path, &[])
    }

    /// [`Self::uninstall_from`], also removing each of `env_paths` from the
    /// settings `env` block.
    pub(super) fn uninstall_from_with(
        &self,
        path: &Path,
        env_paths: &[ManagedEnvPath<'_>],
    ) -> Result<HookUninstallReport> {
        let existed = path.exists();
        if !existed {
            return Ok(HookUninstallReport {
                agent: self.agent,
                files: vec![HookInstallFileReport {
                    path: path.to_path_buf(),
                    existed,
                }],
                removed_events: Vec::new(),
            });
        }
        let mut root = self.read_json(path)?;
        let removed_events = self.strip_owned(&mut root);
        for spec in self.status_lines.iter().chain(self.retired_status_lines) {
            managed_statusline::strip(&mut root, spec);
        }
        for entry in env_paths {
            entry.strip(&mut root);
        }
        self.write_json(path, &root)?;
        Ok(HookUninstallReport {
            agent: self.agent,
            files: vec![HookInstallFileReport {
                path: path.to_path_buf(),
                existed,
            }],
            removed_events,
        })
    }

    pub(super) fn installed_at(&self, path: &Path) -> bool {
        let Ok(root) = self.read_json(path) else {
            return false;
        };
        let Some(hooks) = root.get(HOOKS_KEY).and_then(Value::as_object) else {
            return false;
        };
        self.catalog.iter().all(|hook| {
            hooks
                .get(hook.event)
                .and_then(Value::as_array)
                .is_some_and(|entries| {
                    entries.iter().any(|entry| {
                        entry
                            .as_object()
                            .is_some_and(|entry| self.canonical_entry_is_installed(entry, hook))
                    })
                })
        }) && self
            .status_lines
            .iter()
            .all(|spec| managed_statusline::install_satisfied(&root, spec))
    }

    pub(super) fn managed_artifacts_at(&self, path: &Path) -> bool {
        self.managed_artifacts_at_with(path, &[])
    }

    pub(super) fn managed_artifacts_at_with(
        &self,
        path: &Path,
        env_paths: &[ManagedEnvPath<'_>],
    ) -> bool {
        let Ok(root) = self.read_json(path) else {
            return false;
        };
        root.get(HOOKS_KEY)
            .and_then(Value::as_object)
            .is_some_and(|hooks| {
                hooks.values().any(|entries| {
                    entries.as_array().is_some_and(|entries| {
                        entries.iter().any(|entry| {
                            entry
                                .as_object()
                                .is_some_and(|entry| self.entry_is_owned(entry))
                        })
                    })
                })
            })
            || self
                .status_lines
                .iter()
                .chain(self.retired_status_lines)
                .any(|spec| managed_statusline::is_managed(&root, spec))
            || env_paths.iter().any(|entry| entry.is_listed(&root))
    }

    pub(super) fn outdated_at(&self, path: &Path) -> bool {
        self.outdated_at_with(path, &[])
    }

    /// [`Self::outdated_at`], where an owned install that lacks one of the
    /// wanted `env_paths`, or still lists an unwanted one, is outdated too.
    pub(super) fn outdated_at_with(&self, path: &Path, env_paths: &[ManagedEnvPath<'_>]) -> bool {
        let Ok(root) = self.read_json(path) else {
            return false;
        };
        let owned = self.owned_hooks(&root);
        let has_owned = !owned.is_empty()
            || self
                .status_lines
                .iter()
                .chain(self.retired_status_lines)
                .any(|spec| managed_statusline::is_managed(&root, spec));
        if !has_owned {
            return false;
        }
        let Ok((candidate, _)) = self.candidate_from(root.clone(), env_paths) else {
            return false;
        };
        owned != self.owned_hooks(&candidate)
            || self
                .status_lines
                .iter()
                .chain(self.retired_status_lines)
                .any(|spec| {
                    managed_statusline::managed_value(&root, spec)
                        != managed_statusline::managed_value(&candidate, spec)
                })
            || env_paths
                .iter()
                .any(|entry| entry.is_listed(&root) != entry.wanted)
    }

    fn owned_hooks(&self, root: &Map<String, Value>) -> Map<String, Value> {
        root.get(HOOKS_KEY)
            .and_then(Value::as_object)
            .map_or_else(Map::new, |hooks| {
                owned_hook_entries(hooks, |entry| {
                    entry
                        .as_object()
                        .filter(|entry| self.entry_is_owned(entry))
                        .map(|_| entry.clone())
                })
            })
    }

    pub(super) fn read_json(&self, path: &Path) -> Result<Map<String, Value>> {
        settings_json::read_json_object(self.agent, path)
    }

    fn render_json(&self, root: &Map<String, Value>) -> Result<String> {
        settings_json::render_json(self.agent, root)
    }

    pub(super) fn wrapped_status_line_command_at(
        &self,
        path: &Path,
        index: usize,
    ) -> Option<String> {
        let spec = *self.status_lines.get(index)?;
        let root = self.read_json(path).ok()?;
        managed_statusline::wrapped_command(&root, spec)
    }

    fn candidate_from(
        &self,
        mut root: Map<String, Value>,
        env_paths: &[ManagedEnvPath<'_>],
    ) -> Result<(Map<String, Value>, Vec<String>)> {
        self.reject_async_blocking(&root)?;
        self.strip_owned(&mut root);
        for hook in self.catalog {
            self.upsert(&mut root, hook);
        }
        for spec in self.status_lines {
            managed_statusline::upsert(&mut root, spec);
        }
        for spec in self.retired_status_lines {
            managed_statusline::strip(&mut root, spec);
        }
        for entry in env_paths {
            if !entry.wanted {
                entry.strip(&mut root);
                continue;
            }
            entry
                .upsert(&mut root)
                .map_err(|reason| AgentErr::Install {
                    agent: self.agent,
                    reason: format!("{reason}; refusing to install"),
                })?;
        }
        Ok((
            root,
            self.catalog
                .iter()
                .map(|hook| event_label(hook.event, hook.matcher))
                .collect(),
        ))
    }

    fn write_json(&self, path: &Path, root: &Map<String, Value>) -> Result<()> {
        settings_json::write_json(self.agent, path, root)
    }

    fn reject_async_blocking(&self, root: &Map<String, Value>) -> Result<()> {
        let Some(hooks) = root.get(HOOKS_KEY).and_then(Value::as_object) else {
            return Ok(());
        };
        for hook in self.catalog.iter().filter(|hook| hook.synchronous) {
            let Some(entries) = hooks.get(hook.event).and_then(Value::as_array) else {
                continue;
            };
            for entry in entries {
                let Some(entry) = entry.as_object().filter(|entry| is_marked(entry)) else {
                    continue;
                };
                let actual_matcher = entry.get("matcher").and_then(Value::as_str);
                if !matcher_matches(hook.matcher, actual_matcher) {
                    continue;
                }
                let invalid = match self.sync {
                    SyncEncoding::EntryMarker => {
                        entry.get(RIMZ_SYNC_KEY).and_then(Value::as_bool) != Some(true)
                    }
                    SyncEncoding::HandlerAsync => entry
                        .get(HOOKS_KEY)
                        .and_then(Value::as_array)
                        .is_some_and(|handlers| {
                            handlers.iter().any(|handler| {
                                handler.get("async").and_then(Value::as_bool) == Some(true)
                            })
                        }),
                    SyncEncoding::None => false,
                };
                if invalid {
                    return Err(AgentErr::Install {
                        agent: self.agent,
                        reason: format!(
                            "existing config marks blocking hook `{}` as async; refusing to install",
                            event_label(hook.event, hook.matcher)
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    fn upsert(&self, root: &mut Map<String, Value>, hook: &HookEventSpec) {
        let hooks = root
            .entry(HOOKS_KEY.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !hooks.is_object() {
            *hooks = Value::Object(Map::new());
        }
        let hooks = hooks.as_object_mut().expect("hooks shape established");
        let entries = hooks
            .entry(hook.event.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !entries.is_array() {
            *entries = Value::Array(Vec::new());
        }
        entries
            .as_array_mut()
            .expect("event collection shape established")
            .push(self.build_entry(hook));
    }

    fn build_entry(&self, hook: &HookEventSpec) -> Value {
        let mut entry = Map::new();
        if let Some(matcher) = hook.matcher {
            entry.insert("matcher".to_owned(), Value::String(matcher.to_owned()));
        }
        entry.insert(RIMZ_MANAGED_KEY.to_owned(), Value::Bool(true));
        if matches!(self.sync, SyncEncoding::EntryMarker) {
            entry.insert(RIMZ_SYNC_KEY.to_owned(), Value::Bool(hook.synchronous));
        }
        let mut handler = Map::new();
        handler.insert("type".to_owned(), Value::String("command".to_owned()));
        handler.insert("command".to_owned(), Value::String(self.command.to_owned()));
        handler.insert("timeout".to_owned(), Value::Number(self.timeout.into()));
        entry.insert(
            HOOKS_KEY.to_owned(),
            Value::Array(vec![Value::Object(handler)]),
        );
        Value::Object(entry)
    }

    fn canonical_entry_is_installed(
        &self,
        entry: &Map<String, Value>,
        hook: &HookEventSpec,
    ) -> bool {
        if !matcher_matches(hook.matcher, entry.get("matcher").and_then(Value::as_str))
            || !self.entry_is_owned(entry)
        {
            return false;
        }
        let Some(handlers) = entry
            .get(HOOKS_KEY)
            .and_then(Value::as_array)
            .filter(|handlers| !handlers.is_empty())
        else {
            return false;
        };
        let sync_ok = match self.sync {
            SyncEncoding::EntryMarker if hook.synchronous => {
                match entry.get(RIMZ_SYNC_KEY).and_then(Value::as_bool) {
                    Some(value) => value,
                    None => !is_marked(entry),
                }
            }
            SyncEncoding::HandlerAsync if hook.synchronous => handlers
                .iter()
                .all(|handler| handler.get("async").and_then(Value::as_bool) != Some(true)),
            _ => true,
        };
        if !sync_ok {
            return false;
        }
        match self.sync {
            SyncEncoding::None => self.entry_has_exact_handler(entry, hook, handlers),
            SyncEncoding::EntryMarker | SyncEncoding::HandlerAsync => handlers
                .iter()
                .any(|handler| self.handler_is_compatible(handler)),
        }
    }

    fn handler_is_compatible(&self, handler: &Value) -> bool {
        handler.as_object().is_some_and(|handler| {
            handler.get("type").and_then(Value::as_str) == Some("command")
                && handler
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|command| command.contains(self.legacy_command_marker))
        })
    }

    fn entry_has_exact_handler(
        &self,
        entry: &Map<String, Value>,
        hook: &HookEventSpec,
        handlers: &[Value],
    ) -> bool {
        if hook.matcher.is_none() && entry.contains_key("matcher") {
            return false;
        }
        handlers.len() == 1
            && handlers[0].as_object().is_some_and(|handler| {
                handler.get("type").and_then(Value::as_str) == Some("command")
                    && handler.get("command").and_then(Value::as_str) == Some(self.command)
                    && handler.get("timeout").and_then(Value::as_u64) == Some(self.timeout)
            })
    }

    fn entry_is_owned(&self, entry: &Map<String, Value>) -> bool {
        if is_marked(entry) {
            return true;
        }
        let Some(handlers) = entry.get(HOOKS_KEY).and_then(Value::as_array) else {
            return false;
        };
        !handlers.is_empty()
            && handlers.iter().all(|handler| {
                handler
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|command| command.contains(self.legacy_command_marker))
            })
    }

    fn strip_owned(&self, root: &mut Map<String, Value>) -> Vec<String> {
        let mut removed = Vec::new();
        let Some(hooks) = root.get_mut(HOOKS_KEY).and_then(Value::as_object_mut) else {
            return removed;
        };
        let events: Vec<String> = hooks.keys().cloned().collect();
        for event in events {
            let Some(entries) = hooks.get_mut(&event).and_then(Value::as_array_mut) else {
                continue;
            };
            entries.retain(|entry| {
                let Some(entry) = entry.as_object() else {
                    return true;
                };
                if self.entry_is_owned(entry) {
                    removed.push(event_label(
                        &event,
                        entry.get("matcher").and_then(Value::as_str),
                    ));
                    false
                } else {
                    true
                }
            });
            if entries.is_empty() {
                hooks.remove(&event);
            }
        }
        if hooks.is_empty() {
            root.remove(HOOKS_KEY);
        }
        removed
    }
}

pub(super) fn owned_hook_entries(
    hooks: &Map<String, Value>,
    project: impl Fn(&Value) -> Option<Value>,
) -> Map<String, Value> {
    hooks
        .iter()
        .filter_map(|(event, entries)| {
            let owned: Vec<_> = entries.as_array()?.iter().filter_map(&project).collect();
            (!owned.is_empty()).then(|| (event.clone(), Value::Array(owned)))
        })
        .collect()
}

fn matcher_matches(expected: Option<&str>, actual: Option<&str>) -> bool {
    match (expected, actual) {
        (None, None | Some("")) => true,
        (Some(expected), Some(actual)) => expected == actual,
        _ => false,
    }
}

fn event_label(event: &str, matcher: Option<&str>) -> String {
    matcher
        .filter(|matcher| !matcher.is_empty())
        .map_or_else(|| event.to_owned(), |matcher| format!("{event}:{matcher}"))
}

fn is_marked(entry: &Map<String, Value>) -> bool {
    entry
        .get(RIMZ_MANAGED_KEY)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agents::AskKind;
    use crate::agents::hook_types::HookEventSpec;

    const TEST_HOOKS: &[HookEventSpec] = &[
        HookEventSpec::lifecycle("Stop", "{}"),
        HookEventSpec::blocking("PermissionRequest", "{}", AskKind::Permission).synchronous(),
    ];

    const ENCODINGS: [(&str, SyncEncoding); 3] = [
        ("EntryMarker", SyncEncoding::EntryMarker),
        ("HandlerAsync", SyncEncoding::HandlerAsync),
        ("None", SyncEncoding::None),
    ];

    fn spec(sync: SyncEncoding) -> ManagedJsonHookSpec {
        ManagedJsonHookSpec {
            agent: "test",
            catalog: TEST_HOOKS,
            command: "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source test",
            legacy_command_marker: "rimz hooks feed --source test",
            timeout: 2,
            sync,
            status_lines: &[],
            retired_status_lines: &[],
        }
    }

    fn marked_entry(
        sync: SyncEncoding,
        synchronous: bool,
        hooks: Option<Value>,
    ) -> Map<String, Value> {
        let mut entry = Map::new();
        entry.insert(RIMZ_MANAGED_KEY.to_owned(), Value::Bool(true));
        if matches!(sync, SyncEncoding::EntryMarker) {
            entry.insert(RIMZ_SYNC_KEY.to_owned(), Value::Bool(synchronous));
        }
        if let Some(hooks) = hooks {
            entry.insert(HOOKS_KEY.to_owned(), hooks);
        }
        entry
    }

    #[test]
    fn canonical_entry_rejects_missing_empty_and_unrunnable_handlers_for_every_encoding() {
        let mut results = Vec::new();
        for (encoding_name, encoding) in ENCODINGS {
            let spec = spec(encoding);
            for hook in TEST_HOOKS {
                for (case, hooks) in [
                    ("missing_hooks", None),
                    ("empty_hooks", Some(json!([]))),
                    ("non_array_hooks", Some(json!({}))),
                    ("empty_handler_object", Some(json!([{}]))),
                    (
                        "wrong_handler_type",
                        Some(json!([{ "type": "prompt", "command": spec.command }])),
                    ),
                    (
                        "unrelated_command",
                        Some(json!([{ "type": "command", "command": "echo other" }])),
                    ),
                ] {
                    let entry = marked_entry(encoding, hook.synchronous, hooks);
                    results.push((
                        encoding_name,
                        hook.synchronous,
                        case,
                        spec.canonical_entry_is_installed(&entry, hook),
                    ));
                }
            }
        }
        let expected: Vec<_> = results
            .iter()
            .map(|(encoding, sync, case, _)| (*encoding, *sync, *case, false))
            .collect();
        assert_eq!(results, expected);
    }

    #[test]
    fn canonical_and_legacy_entries_match_each_sync_encoding() {
        for (encoding_name, encoding) in ENCODINGS {
            let spec = spec(encoding);
            let compatible = !matches!(encoding, SyncEncoding::None);
            for hook in TEST_HOOKS {
                let canonical = spec.build_entry(hook);
                assert!(
                    spec.canonical_entry_is_installed(canonical.as_object().unwrap(), hook),
                    "{encoding_name} sync={} canonical",
                    hook.synchronous
                );
                let legacy = json!({"hooks": [{"type": "command", "command": format!("RIMZ_AGENT_PID=$PPID exec {}", spec.legacy_command_marker)}]});
                assert_eq!(
                    spec.canonical_entry_is_installed(legacy.as_object().unwrap(), hook),
                    compatible,
                    "{encoding_name} sync={} legacy",
                    hook.synchronous
                );
                // Marked entry carrying a user's handler alongside RimZ's own handler.
                let mixed = marked_entry(
                    encoding,
                    hook.synchronous,
                    Some(json!([
                        {"type": "command", "command": "echo user"},
                        {"type": "command", "command": spec.command},
                    ])),
                );
                assert_eq!(
                    spec.canonical_entry_is_installed(&mixed, hook),
                    compatible,
                    "{encoding_name} sync={} mixed",
                    hook.synchronous
                );
                let mixed_async = marked_entry(
                    encoding,
                    hook.synchronous,
                    Some(json!([
                        {"type": "command", "command": "echo user", "async": true},
                        {"type": "command", "command": spec.command},
                    ])),
                );
                assert_eq!(
                    spec.canonical_entry_is_installed(&mixed_async, hook),
                    compatible
                        && !(matches!(encoding, SyncEncoding::HandlerAsync) && hook.synchronous),
                    "{encoding_name} sync={} mixed_async",
                    hook.synchronous
                );
            }
        }
    }
}
