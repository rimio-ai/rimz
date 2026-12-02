//! Grok Build 2.0.x unified session sidecars, read-only `session.sqlite`
//! context-window reads, composite stat gating, and `FullScan` local-session
//! discovery under `$GROK_HOME/agent-host/sessions/`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jiff::Timestamp;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;

use crate::agents::capabilities::LaunchCapability;
use crate::agents::local_session_cache::{
    IncrementalCatalog, StableValueCache, StampedPaths, ValueRefreshKind,
    normalized_workspace_inputs,
};
use crate::agents::{
    LocalSessionObservation, LocalSessionProjection, TranscriptCompanionStat, TranscriptStat,
    non_empty_trimmed,
};
use crate::ids::{AgentKind, AgentSessionId};

use super::paths;

const MAX_DISCOVERED_SESSIONS: usize = 512;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct SessionMeta {
    pub schema_version: Option<u32>,
    pub session_id: Option<String>,
    pub origin: Option<String>,
    pub created_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
    pub title: Option<String>,
    pub is_archived: bool,
    pub workspace_paths: Vec<PathBuf>,
}

impl SessionMeta {
    pub(super) fn title(&self) -> Option<String> {
        self.title.as_deref().and_then(non_empty_trimmed)
    }

    pub(super) fn primary_workspace(&self) -> Option<String> {
        self.workspace_paths
            .iter()
            .find(|path| path.is_absolute())
            .map(|path| path.to_string_lossy().into_owned())
    }

    fn timestamps(&self) -> Option<(Timestamp, Timestamp)> {
        let created = Timestamp::from_millisecond(self.created_at_ms?).ok()?;
        let updated = self
            .updated_at_ms
            .and_then(|ms| Timestamp::from_millisecond(ms).ok())
            .unwrap_or(created)
            .max(created);
        Some((created, updated))
    }
}

/// Read and validate `$GROK_HOME/agent-host/sessions/<id>/meta.json`,
/// requiring its `sessionId` to match `expected_session_id`.
pub(super) fn read_meta(session_dir: &Path, expected_session_id: &str) -> Option<SessionMeta> {
    let expected = expected_session_id.trim();
    if !paths::valid_session_id(expected) {
        return None;
    }
    let bytes = fs::read(session_dir.join("meta.json")).ok()?;
    let meta: SessionMeta = serde_json::from_slice(&bytes).ok()?;
    (meta.session_id.as_deref() == Some(expected)).then_some(meta)
}

/// Read active model id from `grok-session-model`.
pub(super) fn read_model(session_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(session_dir.join("grok-session-model")).ok()?;
    non_empty_trimmed(&text)
}

/// Read effective effort from `grok-session-effort` (line 2 trimmed when
/// non-empty). Returns `None` when the file is missing or unreadable,
/// `Some(None)` when line 2 is empty (such as `grok-4.7\n`), and
/// `Some(Some(level))` when an effort is active.
pub(super) fn read_effort_state(session_dir: &Path) -> Option<Option<String>> {
    let text = fs::read_to_string(session_dir.join("grok-session-effort")).ok()?;
    let effort = text.lines().nth(1).and_then(non_empty_trimmed);
    Some(effort)
}

pub(super) fn read_effort(session_dir: &Path) -> Option<String> {
    read_effort_state(session_dir).flatten()
}

/// Read the plain-text parent session id from `grok-fork`.
pub(super) fn read_fork_parent(session_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(session_dir.join("grok-fork")).ok()?;
    let parent = text.trim();
    paths::valid_session_id(parent).then(|| parent.to_owned())
}

/// Whether `session_id` is marked as a subagent child by
/// `$GROK_HOME/agent-host/grok-task-depths/<session_id>`.
pub(super) fn is_subagent(agent_host_dir: &Path, session_id: &str) -> bool {
    let session_id = session_id.trim();
    paths::valid_session_id(session_id)
        && agent_host_dir
            .join("grok-task-depths")
            .join(session_id)
            .is_file()
}

#[derive(Deserialize)]
struct TurnModelRecord {
    #[serde(default)]
    parameters: Vec<TurnModelParam>,
}

#[derive(Deserialize)]
struct TurnModelParam {
    id: Option<String>,
    value: Option<String>,
}

/// Read the per-session context window size from `session.sqlite`'s
/// `ItemTable` key `agentHost:turnModel` (`parameters` entry `id == "context"`).
///
/// Opens strictly read-only via `file:<path>?mode=ro` without `immutable=1` so
/// live WAL frames are visible without contending with the daemon writer, and
/// sets a zero busy timeout so WAL recovery or checkpoint locks fail fast
/// instead of stalling a hook past Grok's 4-second timeout. Never reads
/// `modelId` from `turnModel` because child sessions can store an effort
/// suffix there (such as `grok-4.7-medium`).
pub(super) fn read_context_window(session_dir: &Path) -> Option<u64> {
    let db_path = session_dir.join("session.sqlite");
    if !db_path.is_file() {
        return None;
    }
    let uri = sqlite_readonly_uri(&db_path)?;
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::ZERO).ok()?;
    let raw: String = conn
        .query_row(
            "SELECT value FROM ItemTable WHERE key = 'agentHost:turnModel'",
            [],
            |row| row.get(0),
        )
        .ok()?;
    parse_turn_model_context_window(&raw)
}

fn sqlite_readonly_uri(path: &Path) -> Option<String> {
    let path_str = path.to_str()?;
    let mut encoded = String::with_capacity(path_str.len() + 16);
    encoded.push_str("file:");
    for ch in path_str.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            other => encoded.push(other),
        }
    }
    encoded.push_str("?mode=ro");
    Some(encoded)
}

fn parse_turn_model_context_window(raw: &str) -> Option<u64> {
    let record: TurnModelRecord = serde_json::from_str(raw).ok()?;
    record
        .parameters
        .into_iter()
        .find(|param| param.id.as_deref() == Some("context"))
        .and_then(|param| param.value)
        .and_then(|value| parse_window_value(&value))
}

pub(super) fn parse_window_value(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (digits, multiplier) = match trimmed.as_bytes().last() {
        Some(b'k' | b'K') => (&trimmed[..trimmed.len() - 1], 1_000_u64),
        Some(b'm' | b'M') => (&trimmed[..trimmed.len() - 1], 1_000_000_u64),
        _ => (trimmed, 1_u64),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits
        .parse::<u64>()
        .ok()?
        .checked_mul(multiplier)
        .filter(|value| *value > 0)
}

const SESSION_STAT_FILES: [&str; 6] = [
    "meta.json",
    "usage.json",
    "grok-session-model",
    "grok-session-effort",
    "session.sqlite",
    "session.sqlite-wal",
];

/// Composite stat gate across the optional transcript file and the session's
/// local metadata, usage, model/effort sidecars, and SQLite DB + WAL.
///
/// Repeated calls over unchanged files return the exact same `TranscriptStat`
/// so `LocalContextRefreshCtx::changed_transcript` suppresses redundant
/// refreshes and leaves `observed_at` untouched.
pub(super) fn combined_stat(
    transcript: Option<&Path>,
    session_dir: Option<&Path>,
) -> Option<TranscriptStat> {
    let transcript_stat = transcript.and_then(TranscriptStat::from_path);
    let session_stats: Vec<TranscriptStat> = session_dir
        .into_iter()
        .flat_map(|dir| {
            SESSION_STAT_FILES
                .into_iter()
                .filter_map(move |name| TranscriptStat::from_path(&dir.join(name)))
        })
        .collect();

    let (mut primary, companions): (TranscriptStat, &[TranscriptStat]) = match transcript_stat {
        Some(stat) => (stat, &session_stats),
        None => {
            let (first, rest) = session_stats.split_first()?;
            (*first, rest)
        }
    };
    if !companions.is_empty() {
        primary.companion = Some(TranscriptCompanionStat {
            mtime_secs: companions
                .iter()
                .fold(0_i64, |sum, value| sum.wrapping_add(value.mtime_secs)),
            mtime_nanos: companions
                .iter()
                .fold(0_u32, |sum, value| sum.wrapping_add(value.mtime_nanos)),
            len: companions
                .iter()
                .fold(0_u64, |sum, value| sum.wrapping_add(value.len)),
        });
    }
    Some(primary)
}

// ── FullScan local session discovery ─────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiscoveryKey {
    home: PathBuf,
    workspaces: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SessionCandidate {
    session_id: String,
    session_dir: PathBuf,
    task_depth: PathBuf,
    projects_dir: PathBuf,
    workspaces: Vec<PathBuf>,
}

impl SessionCandidate {
    fn dependencies(&self) -> Vec<PathBuf> {
        let mut deps = vec![
            self.session_dir.clone(),
            self.session_dir.join("meta.json"),
            self.task_depth.clone(),
        ];
        for workspace in &self.workspaces {
            if let Some(slug) = paths::workspace_slug(workspace) {
                deps.push(
                    self.projects_dir
                        .join(slug)
                        .join("agent-transcripts")
                        .join(&self.session_id)
                        .join(format!("{}.jsonl", self.session_id)),
                );
            }
        }
        deps
    }
}

#[derive(Clone)]
enum ParsedCandidate {
    Invalid,
    Valid(Option<Box<LocalSessionObservation>>),
}

#[derive(Default)]
struct GrokDiscoverySnapshot {
    catalog: IncrementalCatalog<DiscoveryKey, SessionCandidate>,
    candidates: StableValueCache<SessionCandidate, ParsedCandidate>,
    #[cfg(test)]
    work: DiscoveryWork,
}

#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct DiscoveryWork {
    full_scans: usize,
    candidate_parses: usize,
}

thread_local! {
    static DISCOVERY: RefCell<GrokDiscoverySnapshot> = RefCell::new(GrokDiscoverySnapshot::default());
}

pub(super) fn discover(
    workspaces: &[&Path],
    login_env: &BTreeMap<String, String>,
) -> Vec<LocalSessionObservation> {
    let Some(home) = super::GrokAdapter.config_home(login_env) else {
        return Vec::new();
    };
    let key = DiscoveryKey {
        home,
        workspaces: normalized_workspace_inputs(workspaces),
    };
    if key.workspaces.is_empty() {
        return Vec::new();
    }
    DISCOVERY.with(|snapshot| snapshot.borrow_mut().refresh(key, Instant::now()))
}

impl GrokDiscoverySnapshot {
    fn refresh(&mut self, key: DiscoveryKey, now: Instant) -> Vec<LocalSessionObservation> {
        let forced = self.refresh_catalog(&key, now);
        let (mut observations, invalidated) = self.fold_candidates(false);
        if invalidated && !forced {
            self.catalog.invalidate();
            self.refresh_catalog(&key, now);
            (observations, _) = self.fold_candidates(true);
        }
        let catalog = self.catalog.entries().iter().collect::<HashSet<_>>();
        self.candidates
            .retain(|candidate| catalog.contains(candidate));
        observations.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then(left.session_id.cmp(&right.session_id))
        });
        observations
    }

    fn refresh_catalog(&mut self, key: &DiscoveryKey, now: Instant) -> bool {
        let candidates = &mut self.candidates;
        #[cfg(test)]
        let work = &mut self.work;
        let scan = self.catalog.refresh(key.clone(), now, |topology| {
            let agent_host = key.home.join("agent-host");
            let sessions_dir = agent_host.join("sessions");
            let projects_dir = agent_host.join("projects");
            let task_depths_dir = agent_host.join("grok-task-depths");
            topology.record_exact(sessions_dir.clone());
            topology.record_exact(projects_dir.clone());
            topology.record_exact(task_depths_dir.clone());
            if !regular_dir(&sessions_dir) || !regular_dir(&projects_dir) {
                return Vec::new();
            }
            let Ok(canonical_sessions) = fs::canonicalize(&sessions_dir) else {
                return Vec::new();
            };
            let Ok(entries) = crate::agents::local_session_cache::read_dir(&sessions_dir) else {
                return Vec::new();
            };
            let mut dirs = entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let file_type =
                        crate::agents::local_session_cache::entry_file_type(&entry).ok()?;
                    if !file_type.is_dir() {
                        return None;
                    }
                    let session_id = entry
                        .file_name()
                        .to_str()
                        .filter(|id| paths::valid_session_id(id))
                        .map(ToOwned::to_owned)?;
                    let session_dir = entry.path();
                    let modified = fs::symlink_metadata(session_dir.join("meta.json"))
                        .ok()
                        .and_then(|meta| meta.modified().ok());
                    Some((session_id, session_dir, modified))
                })
                .collect::<Vec<_>>();
            dirs.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.0.cmp(&right.0)));
            let mut catalog = Vec::new();
            let mut admitted = 0;
            let mut pending = 0;
            for (session_id, session_dir, _) in dirs {
                if admitted >= MAX_DISCOVERED_SESSIONS {
                    break;
                }
                if fs::canonicalize(&session_dir)
                    .ok()
                    .and_then(|dir| dir.parent().map(Path::to_path_buf))
                    != Some(canonical_sessions.clone())
                {
                    continue;
                }
                let candidate = SessionCandidate {
                    task_depth: task_depths_dir.join(&session_id),
                    session_id,
                    session_dir,
                    projects_dir: projects_dir.clone(),
                    workspaces: key.workspaces.clone(),
                };
                let deps = candidate_dependencies(&candidate);
                let parsed = candidates.refresh(candidate.clone(), deps, true, |_| {
                    parse_candidate(&candidate)
                });
                #[cfg(test)]
                if parsed.kind() != ValueRefreshKind::Cached {
                    work.candidate_parses += 1;
                }
                match parsed.kind() {
                    ValueRefreshKind::Invalidated => catalog.push(candidate),
                    _ => match parsed.current() {
                        Some(ParsedCandidate::Valid(Some(_))) => {
                            admitted += 1;
                            catalog.push(candidate);
                        }
                        Some(ParsedCandidate::Valid(None)) if pending < MAX_DISCOVERED_SESSIONS => {
                            pending += 1;
                            catalog.push(candidate);
                        }
                        _ => {}
                    },
                }
            }
            catalog
        });
        #[cfg(test)]
        if scan {
            self.work.full_scans += 1;
        }
        scan
    }

    fn fold_candidates(&mut self, forced: bool) -> (Vec<LocalSessionObservation>, bool) {
        let catalog = self.catalog.entries().to_vec();
        let mut observations = Vec::new();
        let mut invalidated = false;
        for candidate in catalog {
            let deps = candidate_dependencies(&candidate);
            let result = self
                .candidates
                .refresh(candidate.clone(), deps, forced, |_| {
                    parse_candidate(&candidate)
                });
            #[cfg(test)]
            if result.kind() != ValueRefreshKind::Cached {
                self.work.candidate_parses += 1;
            }
            let prior_observation = matches!(result.prior(), Some(ParsedCandidate::Valid(Some(_))));
            let current_observation =
                matches!(result.current(), Some(ParsedCandidate::Valid(Some(_))));
            invalidated |= result.kind() == ValueRefreshKind::Invalidated
                || (prior_observation && !current_observation);
            if let Some(ParsedCandidate::Valid(Some(observation))) = result.into_current() {
                observations.push(*observation);
            }
        }
        (observations, invalidated)
    }
}

fn candidate_dependencies(candidate: &SessionCandidate) -> StampedPaths {
    StampedPaths::exact(candidate.dependencies())
}

fn parse_candidate(candidate: &SessionCandidate) -> ParsedCandidate {
    if candidate.task_depth.is_file() {
        return ParsedCandidate::Invalid;
    }
    let Some(meta) = read_meta(&candidate.session_dir, &candidate.session_id) else {
        return ParsedCandidate::Invalid;
    };
    let Some(workspace) = matching_workspace(&meta, &candidate.workspaces) else {
        return ParsedCandidate::Invalid;
    };
    if meta.is_archived {
        return ParsedCandidate::Invalid;
    }
    let Some(transcript_path) = paths::transcript_for_session_under(
        &candidate.projects_dir,
        &candidate.session_id,
        Some(&workspace),
    ) else {
        return ParsedCandidate::Valid(None);
    };
    if !regular_file(&transcript_path) {
        return ParsedCandidate::Invalid;
    }
    let Some((created_at, last_activity)) = meta.timestamps() else {
        return ParsedCandidate::Invalid;
    };
    ParsedCandidate::Valid(Some(Box::new(LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("grok"),
        session_id: AgentSessionId::from(candidate.session_id.clone()),
        workspace,
        transcript_path,
        created_at,
        fresh_binding_at: Some(created_at),
        first_event_at: None,
        last_activity,
        projection: LocalSessionProjection::IdentityOnly,
    })))
}

fn matching_workspace(meta: &SessionMeta, workspaces: &[PathBuf]) -> Option<PathBuf> {
    meta.workspace_paths.iter().find_map(|path| {
        if !path.is_absolute() {
            return None;
        }
        let normalized = crate::utils::path::normalize_path_lexical(path);
        workspaces
            .iter()
            .any(|wanted| wanted == &normalized)
            .then_some(normalized)
    })
}

fn regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}

#[cfg(test)]
pub(super) fn fixture_observation() -> LocalSessionObservation {
    let created_at = "2026-12-01T15:10:00Z".parse::<Timestamp>().unwrap();
    let last_activity = "2026-12-01T15:11:27Z".parse::<Timestamp>().unwrap();
    LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("grok"),
        session_id: AgentSessionId::from("019d0000-0000-7000-8000-000000000001"),
        workspace: PathBuf::from("/workspace/project"),
        transcript_path: PathBuf::from(
            "/home/user/.grok/agent-host/projects/workspace-project/agent-transcripts/019d0000-0000-7000-8000-000000000001/019d0000-0000-7000-8000-000000000001.jsonl",
        ),
        created_at,
        fresh_binding_at: Some(created_at),
        first_event_at: None,
        last_activity,
        projection: LocalSessionProjection::IdentityOnly,
    }
}

#[cfg(test)]
#[path = "tests/session.rs"]
mod tests;
