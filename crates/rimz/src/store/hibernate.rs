use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

use crate::StatePaths;
use crate::disk::parse_cache::ParseCache;
use crate::disk::{atomic, lock};
use crate::ids::{AgentKind, AgentSessionId, PaneId};

#[derive(Debug, thiserror::Error)]
pub enum HibernateRecordErr {
    #[error(transparent)]
    Lock(#[from] lock::LockErr),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Unloading,
    Unloaded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub pane_id: PaneId,
    pub scope: PathBuf,
    pub provider_pid: u32,
    pub frozen_at: Timestamp,
    pub reclaimed_bytes: u64,
    #[serde(default)]
    pub wake_error: Option<String>,
    pub stage: Stage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unloaded_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper_start: Option<String>,
}

impl Entry {
    pub fn stage(&self) -> Stage {
        self.stage
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyStage {
    #[default]
    Swap,
}

const fn always_skip(_: &LegacyStage) -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LegacyEntry {
    kind: AgentKind,
    agent_id: AgentSessionId,
    pane_id: PaneId,
    scope: PathBuf,
    provider_pid: u32,
    frozen_at: Timestamp,
    reclaimed_bytes: u64,
    #[serde(default, skip_serializing_if = "always_skip")]
    stage: LegacyStage,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl LegacyEntry {
    fn is_stripped(&self) -> bool {
        self.scope.as_os_str().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum WireEntry {
    Current(Entry),
    Legacy(LegacyEntry),
}

#[derive(Serialize, Deserialize)]
struct WireRecord {
    version: u32,
    entries: Vec<WireEntry>,
}

struct CachedRecord {
    version: u32,
    entries: Arc<Vec<Entry>>,
}

impl<'de> Deserialize<'de> for CachedRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireRecord::deserialize(deserializer)?;
        let entries = wire
            .entries
            .into_iter()
            .filter_map(|entry| match entry {
                WireEntry::Current(entry) => Some(entry),
                WireEntry::Legacy(_) => None,
            })
            .collect();
        Ok(Self {
            version: wire.version,
            entries: Arc::new(entries),
        })
    }
}

thread_local! {
    static HIBERNATION_CACHE: ParseCache<CachedRecord> = const { ParseCache::new() };
}

fn read_wire(paths: &StatePaths) -> Vec<WireEntry> {
    std::fs::read(&paths.hibernation)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<WireRecord>(&bytes).ok())
        .filter(|record| record.version == 1)
        .map(|record| record.entries)
        .unwrap_or_default()
}

pub fn read(paths: &StatePaths) -> Vec<Entry> {
    read_wire(paths)
        .into_iter()
        .filter_map(|entry| match entry {
            WireEntry::Current(entry) => Some(entry),
            WireEntry::Legacy(_) => None,
        })
        .collect()
}

pub fn read_with_legacy(paths: &StatePaths) -> (Vec<Entry>, bool) {
    let mut current = Vec::new();
    let mut has_legacy = false;
    for entry in read_wire(paths) {
        match entry {
            WireEntry::Current(entry) => current.push(entry),
            WireEntry::Legacy(_) => has_legacy = true,
        }
    }
    (current, has_legacy)
}

pub(crate) fn drop_legacy_entries(
    paths: &StatePaths,
    mut on_stripped: impl FnMut(PaneId, AgentKind, AgentSessionId),
) -> Result<usize, HibernateRecordErr> {
    if !read_with_legacy(paths).1 {
        return Ok(0);
    }
    let _guard = lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
    let wire = read_wire(paths);
    let mut kept = Vec::with_capacity(wire.len());
    let mut dropped = 0;
    let mut stripped_panes = Vec::new();
    for entry in wire {
        match entry {
            WireEntry::Current(entry) => kept.push(WireEntry::Current(entry)),
            WireEntry::Legacy(legacy) => {
                dropped += 1;
                if legacy.is_stripped() {
                    stripped_panes.push((legacy.pane_id, legacy.kind, legacy.agent_id));
                }
            }
        }
    }
    if dropped == 0 {
        return Ok(0);
    }
    atomic::write_temp_then_rename(
        &paths.hibernation,
        &WireRecord {
            version: 1,
            entries: kept,
        },
    )?;
    for (pane, kind, agent_id) in stripped_panes {
        on_stripped(pane, kind, agent_id);
    }
    Ok(dropped)
}

pub(crate) fn read_cached(paths: &StatePaths) -> Arc<Vec<Entry>> {
    HIBERNATION_CACHE
        .with(|cache| cache.read_stamped_json(&paths.hibernation))
        .filter(|record| record.version == 1)
        .map(|record| Arc::clone(&record.entries))
        .unwrap_or_default()
}

pub fn record(paths: &StatePaths, entry: Entry) -> Result<(), HibernateRecordErr> {
    update(
        paths,
        &entry.kind.clone(),
        &entry.agent_id.clone(),
        Some(entry),
    )?;
    Ok(())
}

pub fn withdraw(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Result<bool, HibernateRecordErr> {
    if !read_wire(paths).iter().any(|entry| match entry {
        WireEntry::Current(entry) => entry.kind == *kind && entry.agent_id == *agent_id,
        WireEntry::Legacy(legacy) => {
            legacy.is_stripped() && legacy.kind == *kind && legacy.agent_id == *agent_id
        }
    }) {
        return Ok(false);
    }
    update(paths, kind, agent_id, None)
}

fn update(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    replacement: Option<Entry>,
) -> Result<bool, HibernateRecordErr> {
    let _guard = lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut entries = read_wire(paths);
    let before = entries.len();
    entries.retain(|entry| match entry {
        WireEntry::Current(entry) => entry.kind != *kind || entry.agent_id != *agent_id,
        WireEntry::Legacy(legacy) => {
            !legacy.is_stripped() || legacy.kind != *kind || legacy.agent_id != *agent_id
        }
    });
    let dropped = entries.len() != before;
    if !dropped && replacement.is_none() {
        return Ok(false);
    }
    if let Some(entry) = replacement {
        entries.push(WireEntry::Current(entry));
    }
    atomic::write_temp_then_rename(
        &paths.hibernation,
        &WireRecord {
            version: 1,
            entries,
        },
    )?;
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;

    fn entry(id: &str) -> Entry {
        Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: id.into(),
            pane_id: "tmux:%3".parse().unwrap(),
            scope: PathBuf::new(),
            provider_pid: 0,
            frozen_at: Timestamp::UNIX_EPOCH,
            wake_error: None,
            reclaimed_bytes: 200,
            stage: Stage::Unloaded,
            unloaded_at: Some(Timestamp::UNIX_EPOCH),
            wrapper_pid: Some(4321),
            wrapper_start: Some("98765".to_owned()),
        }
    }

    #[test]
    fn records_replace_only_the_same_session_and_withdraw() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        record(&paths, entry("a")).unwrap();
        record(&paths, entry("b")).unwrap();
        assert_eq!(read(&paths), [entry("a"), entry("b")]);
        let mut replacement = entry("a");
        replacement.reclaimed_bytes = 400;
        record(&paths, replacement.clone()).unwrap();
        assert_eq!(read(&paths), [entry("b"), replacement]);
        assert!(!withdraw(&paths, &AgentKind::new_unchecked("codex"), &"a".into()).unwrap());
        assert!(withdraw(&paths, &entry("a").kind, &"a".into()).unwrap());
        assert_eq!(read(&paths), [entry("b")]);
        let wire: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.hibernation).unwrap()).unwrap();
        assert_eq!(wire["version"], 1);
        assert_eq!(wire["entries"][0]["pane_id"], "tmux:%3");
        assert_eq!(wire["entries"][0]["stage"], "unloaded");
        assert_eq!(wire["entries"][0]["scope"], "");
        assert_eq!(wire["entries"][0]["provider_pid"], 0);
        assert!(wire["entries"][0].get("frozen_at").is_some());
        assert_eq!(wire["entries"][0]["reclaimed_bytes"], 200);
    }

    #[test]
    fn cached_reads_share_the_parse_until_replacement_and_follow_withdrawal() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        record(&paths, entry("a")).unwrap();
        let first = read_cached(&paths);
        assert!(std::sync::Arc::ptr_eq(&first, &read_cached(&paths)));
        record(&paths, entry("b")).unwrap();
        assert_eq!(*read_cached(&paths), [entry("a"), entry("b")]);
        withdraw(&paths, &entry("a").kind, &"a".into()).unwrap();
        assert_eq!(*read_cached(&paths), [entry("b")]);
        assert_eq!(*first, [entry("a")]);
    }

    #[test]
    fn unknown_version_unknown_stage_and_corruption_read_empty() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        record(&paths, entry("a")).unwrap();
        assert_eq!(read(&paths), [entry("a")]);
        let bytes = serde_json::to_vec(&serde_json::json!({"version": 2, "entries": [entry("a")]}))
            .unwrap();
        std::fs::write(&paths.hibernation, bytes).unwrap();
        assert!(read(&paths).is_empty());
        let mut unknown_stage = serde_json::to_value(entry("a")).unwrap();
        unknown_stage["stage"] = serde_json::json!("future");
        std::fs::write(
            &paths.hibernation,
            serde_json::to_vec(&serde_json::json!({"version": 1, "entries": [unknown_stage]}))
                .unwrap(),
        )
        .unwrap();
        assert!(read(&paths).is_empty());
        std::fs::write(&paths.hibernation, "broken").unwrap();
        assert!(read(&paths).is_empty());
    }

    #[test]
    fn mixed_v1_record_preserves_legacy_until_dropped_and_keeps_unloaded_readable() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let legacy = serde_json::json!({
            "version": 1,
            "entries": [{
                "kind": "claude",
                "agent_id": "legacy-sess",
                "pane_id": "tmux:%1",
                "scope": "/sys/fs/cgroup/rimz-agent-test.scope",
                "provider_pid": 100,
                "frozen_at": "1970-01-01T00:00:00Z",
                "reclaimed_bytes": 512
            }]
        });
        std::fs::create_dir_all(paths.hibernation.parent().unwrap()).unwrap();
        std::fs::write(&paths.hibernation, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(read(&paths).is_empty());
        assert!(read_with_legacy(&paths).1);

        let unload_entry = entry("unload-sess");
        record(&paths, unload_entry.clone()).unwrap();
        let (entries, has_legacy) = read_with_legacy(&paths);
        assert!(has_legacy);
        assert_eq!(entries, std::slice::from_ref(&unload_entry));

        let mut stripped = Vec::new();
        let dropped = drop_legacy_entries(&paths, |p, k, a| stripped.push((p, k, a))).unwrap();
        assert_eq!(dropped, 1);
        assert!(stripped.is_empty());
        assert!(!read_with_legacy(&paths).1);
        assert_eq!(read(&paths), [unload_entry]);

        let wire: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.hibernation).unwrap()).unwrap();
        assert_eq!(wire["version"], 1);
        assert_eq!(wire["entries"].as_array().unwrap().len(), 1);
        assert_eq!(wire["entries"][0]["stage"], "unloaded");
        assert_eq!(wire["entries"][0]["scope"], "");
        assert_eq!(wire["entries"][0]["provider_pid"], 0);
        assert_eq!(wire["entries"][0]["reclaimed_bytes"], 200);
        assert!(wire["entries"][0].get("frozen_at").is_some());
        assert!(wire["entries"][0].get("unloaded_at").is_some());
    }
}
