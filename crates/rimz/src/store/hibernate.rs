use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

use crate::StatePaths;
use crate::agents::state::{RestartOrder, WakeRetry};
use crate::disk::parse_cache::ParseCache;
use crate::disk::{atomic, lock};
use crate::ids::{AgentKind, AgentSessionId, PaneId};

#[derive(Debug, thiserror::Error)]
pub enum HibernateRecordErr {
    #[error(transparent)]
    Lock(#[from] lock::LockErr),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error("the hibernation record {} exists but cannot be read, so it was left unchanged", path.display())]
    Unreadable { path: PathBuf },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    #[serde(rename = "unloading")]
    Stopping,
    #[serde(rename = "unloaded")]
    Hibernating,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub pane_id: PaneId,
    pub since: Timestamp,
    pub reclaimed_bytes: u64,
    pub wake_error: Option<String>,
    pub wake_retry: Option<WakeRetry>,
    pub restart: Option<RestartOrder>,
    pub stage: Stage,
    pub wrapper_pid: Option<u32>,
    pub wrapper_start: Option<String>,
}

impl Entry {
    pub fn stage(&self) -> Stage {
        self.stage
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct WireCurrentEntry {
    kind: AgentKind,
    agent_id: AgentSessionId,
    pane_id: PaneId,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    provider_pid: u32,
    frozen_at: Timestamp,
    reclaimed_bytes: u64,
    #[serde(default)]
    wake_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wake_retry: Option<WakeRetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restart: Option<RestartOrder>,
    stage: Stage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unloaded_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wrapper_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wrapper_start: Option<String>,
}

impl From<Entry> for WireCurrentEntry {
    fn from(entry: Entry) -> Self {
        let unloaded_at = (entry.stage == Stage::Hibernating).then_some(entry.since);
        Self {
            kind: entry.kind,
            agent_id: entry.agent_id,
            pane_id: entry.pane_id,
            scope: String::new(),
            provider_pid: 0,
            frozen_at: entry.since,
            reclaimed_bytes: entry.reclaimed_bytes,
            wake_error: entry.wake_error,
            wake_retry: entry.wake_retry,
            restart: entry.restart,
            stage: entry.stage,
            unloaded_at,
            wrapper_pid: entry.wrapper_pid,
            wrapper_start: entry.wrapper_start,
        }
    }
}

impl From<WireCurrentEntry> for Entry {
    fn from(wire: WireCurrentEntry) -> Self {
        Self {
            kind: wire.kind,
            agent_id: wire.agent_id,
            pane_id: wire.pane_id,
            since: wire.unloaded_at.unwrap_or(wire.frozen_at),
            reclaimed_bytes: wire.reclaimed_bytes,
            wake_error: wire.wake_error,
            wake_retry: wire.wake_retry,
            restart: wire.restart,
            stage: wire.stage,
            wrapper_pid: wire.wrapper_pid,
            wrapper_start: wire.wrapper_start,
        }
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
    Current(WireCurrentEntry),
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
                WireEntry::Current(entry) => Some(Entry::from(entry)),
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

fn read_wire_checked(paths: &StatePaths) -> Option<Vec<WireEntry>> {
    match std::fs::read(&paths.hibernation) {
        Ok(bytes) => serde_json::from_slice::<WireRecord>(&bytes)
            .ok()
            .filter(|record| record.version == 1)
            .map(|record| record.entries),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

fn read_wire(paths: &StatePaths) -> Vec<WireEntry> {
    read_wire_checked(paths).unwrap_or_default()
}

pub fn read(paths: &StatePaths) -> Vec<Entry> {
    read_wire(paths)
        .into_iter()
        .filter_map(|entry| match entry {
            WireEntry::Current(entry) => Some(Entry::from(entry)),
            WireEntry::Legacy(_) => None,
        })
        .collect()
}

pub fn read_with_legacy(paths: &StatePaths) -> Option<(Vec<Entry>, bool)> {
    let mut current = Vec::new();
    let mut has_legacy = false;
    for entry in read_wire_checked(paths)? {
        match entry {
            WireEntry::Current(entry) => current.push(Entry::from(entry)),
            WireEntry::Legacy(_) => has_legacy = true,
        }
    }
    Some((current, has_legacy))
}

pub(crate) fn drop_legacy_entries(
    paths: &StatePaths,
    mut on_stripped: impl FnMut(PaneId, AgentKind, AgentSessionId),
) -> Result<usize, HibernateRecordErr> {
    if !read_with_legacy(paths).is_some_and(|(_, has_legacy)| has_legacy) {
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
    let mut entries = read_wire_checked(paths).ok_or_else(|| HibernateRecordErr::Unreadable {
        path: paths.hibernation.clone(),
    })?;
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
        entries.push(WireEntry::Current(entry.into()));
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

    const SAMPLE_RECORD_18C9787075: &str = r#"{"version":1,"entries":[{"kind":"claude","agent_id":"stopping-sess","pane_id":"tmux:%1","scope":"","provider_pid":0,"frozen_at":"2026-12-20T09:00:00Z","reclaimed_bytes":0,"anon_at_freeze":0,"step":0,"wake_error":null,"stage":"unloading","wrapper_pid":4321,"wrapper_start":"98765"},{"kind":"codex","agent_id":"sleeping-sess","pane_id":"tmux:%2","scope":"","provider_pid":0,"frozen_at":"2026-12-20T09:00:00Z","reclaimed_bytes":4096,"anon_at_freeze":0,"step":0,"wake_error":"auth expired","stage":"unloaded","unloaded_at":"2026-12-20T09:05:00Z","wrapper_pid":4322,"wrapper_start":"98766"}]}"#;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Stage18c9787075 {
        #[default]
        Swap,
        Unloading,
        Unloaded,
    }

    fn is_swap_18c9787075(stage: &Stage18c9787075) -> bool {
        *stage == Stage18c9787075::Swap
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Entry18c9787075 {
        kind: AgentKind,
        agent_id: AgentSessionId,
        pane_id: PaneId,
        scope: PathBuf,
        provider_pid: u32,
        frozen_at: Timestamp,
        reclaimed_bytes: u64,
        #[serde(default)]
        anon_at_freeze: u64,
        #[serde(default)]
        step: u32,
        #[serde(default)]
        wake_error: Option<String>,
        #[serde(default, skip_serializing_if = "is_swap_18c9787075")]
        stage: Stage18c9787075,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unloaded_at: Option<Timestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wrapper_pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wrapper_start: Option<String>,
    }

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Record18c9787075 {
        version: u32,
        entries: Vec<Entry18c9787075>,
    }

    fn entry(id: &str) -> Entry {
        Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: id.into(),
            pane_id: "tmux:%3".parse().unwrap(),
            since: Timestamp::UNIX_EPOCH,
            wake_error: None,
            wake_retry: None,
            restart: None,
            reclaimed_bytes: 200,
            stage: Stage::Hibernating,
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
        let wire_entry = WireCurrentEntry::from(entry("a"));
        let bytes =
            serde_json::to_vec(&serde_json::json!({"version": 2, "entries": [&wire_entry]}))
                .unwrap();
        std::fs::write(&paths.hibernation, bytes).unwrap();
        assert!(read(&paths).is_empty());
        assert_eq!(read_with_legacy(&paths), None);
        let mut unknown_stage = serde_json::to_value(&wire_entry).unwrap();
        unknown_stage["stage"] = serde_json::json!("future");
        std::fs::write(
            &paths.hibernation,
            serde_json::to_vec(&serde_json::json!({"version": 1, "entries": [unknown_stage]}))
                .unwrap(),
        )
        .unwrap();
        assert!(read(&paths).is_empty());
        assert_eq!(read_with_legacy(&paths), None);
        std::fs::write(&paths.hibernation, "broken").unwrap();
        assert!(read(&paths).is_empty());
        assert_eq!(read_with_legacy(&paths), None);
        std::fs::remove_file(&paths.hibernation).unwrap();
        assert_eq!(read_with_legacy(&paths), Some((Vec::new(), false)));
    }

    #[test]
    fn a_wake_retry_is_optional_and_an_older_reader_ignores_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let mut refused = entry("a");
        refused.wake_error = Some("auth expired".to_owned());
        refused.wake_retry = Some(WakeRetry {
            refusals: 2,
            next_at: "2026-12-20T09:07:00Z".parse().unwrap(),
        });
        record(&paths, refused.clone()).unwrap();
        assert_eq!(read(&paths), std::slice::from_ref(&refused));
        let bytes = std::fs::read(&paths.hibernation).unwrap();
        let older: Record18c9787075 = serde_json::from_slice(&bytes).unwrap();
        std::fs::write(&paths.hibernation, serde_json::to_vec(&older).unwrap()).unwrap();
        refused.wake_retry = None;
        assert_eq!(read(&paths), [refused]);
    }

    #[test]
    fn a_record_that_exists_but_cannot_be_read_is_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        record(&paths, entry("a")).unwrap();
        for bytes in ["broken", r#"{"version":2,"entries":[]}"#] {
            std::fs::write(&paths.hibernation, bytes).unwrap();
            let error = record(&paths, entry("b")).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&paths.hibernation.display().to_string()),
                "{error}"
            );
            assert_eq!(std::fs::read_to_string(&paths.hibernation).unwrap(), bytes);
        }
        std::fs::remove_file(&paths.hibernation).unwrap();
        record(&paths, entry("b")).unwrap();
        assert_eq!(read(&paths), [entry("b")]);
    }

    #[test]
    fn mixed_v1_record_preserves_legacy_until_dropped_and_keeps_hibernating_readable() {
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
        assert!(read_with_legacy(&paths).is_some_and(|(_, has_legacy)| has_legacy));

        let hibernating_entry = entry("hibernating-sess");
        record(&paths, hibernating_entry.clone()).unwrap();
        let (entries, has_legacy) = read_with_legacy(&paths).unwrap();
        assert!(has_legacy);
        assert_eq!(entries, std::slice::from_ref(&hibernating_entry));

        let mut stripped = Vec::new();
        let dropped = drop_legacy_entries(&paths, |p, k, a| stripped.push((p, k, a))).unwrap();
        assert_eq!(dropped, 1);
        assert!(stripped.is_empty());
        assert!(!read_with_legacy(&paths).is_some_and(|(_, has_legacy)| has_legacy));
        assert_eq!(read(&paths), [hibernating_entry]);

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

    #[test]
    fn reads_18c9787075_hibernation_record_with_stopping_and_hibernating_entries() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let t_stop: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
        let t_hib: Timestamp = "2026-12-20T09:05:00Z".parse().unwrap();
        let expected_old = Record18c9787075 {
            version: 1,
            entries: vec![
                Entry18c9787075 {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: "stopping-sess".into(),
                    pane_id: "tmux:%1".parse().unwrap(),
                    scope: PathBuf::new(),
                    provider_pid: 0,
                    frozen_at: t_stop,
                    reclaimed_bytes: 0,
                    anon_at_freeze: 0,
                    step: 0,
                    wake_error: None,
                    stage: Stage18c9787075::Unloading,
                    unloaded_at: None,
                    wrapper_pid: Some(4321),
                    wrapper_start: Some("98765".to_owned()),
                },
                Entry18c9787075 {
                    kind: AgentKind::new_unchecked("codex"),
                    agent_id: "sleeping-sess".into(),
                    pane_id: "tmux:%2".parse().unwrap(),
                    scope: PathBuf::new(),
                    provider_pid: 0,
                    frozen_at: t_stop,
                    reclaimed_bytes: 4096,
                    anon_at_freeze: 0,
                    step: 0,
                    wake_error: Some("auth expired".to_owned()),
                    stage: Stage18c9787075::Unloaded,
                    unloaded_at: Some(t_hib),
                    wrapper_pid: Some(4322),
                    wrapper_start: Some("98766".to_owned()),
                },
            ],
        };
        assert_eq!(
            serde_json::to_string(&expected_old).unwrap(),
            SAMPLE_RECORD_18C9787075
        );

        std::fs::create_dir_all(paths.hibernation.parent().unwrap()).unwrap();
        std::fs::write(&paths.hibernation, SAMPLE_RECORD_18C9787075).unwrap();
        assert_eq!(
            read(&paths),
            vec![
                Entry {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: "stopping-sess".into(),
                    pane_id: "tmux:%1".parse().unwrap(),
                    since: t_stop,
                    reclaimed_bytes: 0,
                    wake_error: None,
                    wake_retry: None,
                    restart: None,
                    stage: Stage::Stopping,
                    wrapper_pid: Some(4321),
                    wrapper_start: Some("98765".to_owned()),
                },
                Entry {
                    kind: AgentKind::new_unchecked("codex"),
                    agent_id: "sleeping-sess".into(),
                    pane_id: "tmux:%2".parse().unwrap(),
                    since: t_hib,
                    reclaimed_bytes: 4096,
                    wake_error: Some("auth expired".to_owned()),
                    wake_retry: None,
                    restart: None,
                    stage: Stage::Hibernating,
                    wrapper_pid: Some(4322),
                    wrapper_start: Some("98766".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn written_hibernation_record_decodes_with_18c9787075_schema() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let t_stop: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
        let t_hib: Timestamp = "2026-12-20T09:05:00Z".parse().unwrap();

        record(
            &paths,
            Entry {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "stopping-sess".into(),
                pane_id: "tmux:%1".parse().unwrap(),
                since: t_stop,
                reclaimed_bytes: 0,
                wake_error: None,
                wake_retry: None,
                restart: None,
                stage: Stage::Stopping,
                wrapper_pid: Some(4321),
                wrapper_start: Some("98765".to_owned()),
            },
        )
        .unwrap();
        record(
            &paths,
            Entry {
                kind: AgentKind::new_unchecked("codex"),
                agent_id: "sleeping-sess".into(),
                pane_id: "tmux:%2".parse().unwrap(),
                since: t_hib,
                reclaimed_bytes: 4096,
                wake_error: Some("auth expired".to_owned()),
                wake_retry: None,
                restart: None,
                stage: Stage::Hibernating,
                wrapper_pid: Some(4322),
                wrapper_start: Some("98766".to_owned()),
            },
        )
        .unwrap();

        let bytes = std::fs::read(&paths.hibernation).unwrap();
        let decoded: Record18c9787075 = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.entries.len(), 2);

        assert_eq!(decoded.entries[0].stage, Stage18c9787075::Unloading);
        assert_eq!(decoded.entries[0].scope, PathBuf::new());
        assert_eq!(decoded.entries[0].provider_pid, 0);
        assert_eq!(decoded.entries[0].frozen_at, t_stop);
        assert_eq!(decoded.entries[0].unloaded_at, None);
        assert_eq!(decoded.entries[0].reclaimed_bytes, 0);
        assert_eq!(decoded.entries[0].wrapper_pid, Some(4321));
        assert_eq!(decoded.entries[0].wrapper_start.as_deref(), Some("98765"));

        assert_eq!(decoded.entries[1].stage, Stage18c9787075::Unloaded);
        assert_eq!(decoded.entries[1].scope, PathBuf::new());
        assert_eq!(decoded.entries[1].provider_pid, 0);
        assert_eq!(decoded.entries[1].frozen_at, t_hib);
        assert_eq!(decoded.entries[1].unloaded_at, Some(t_hib));
        assert_eq!(decoded.entries[1].reclaimed_bytes, 4096);
        assert_eq!(
            decoded.entries[1].wake_error.as_deref(),
            Some("auth expired")
        );
        assert_eq!(decoded.entries[1].wrapper_pid, Some(4322));
        assert_eq!(decoded.entries[1].wrapper_start.as_deref(), Some("98766"));
    }
}
