//! Local session discovery and lifecycle folding for DeepSeek `dsh` sessions.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jiff::Timestamp;

use super::DEEPSEEK_SPEC;
use super::log::{
    PLAIN_LOG_FILENAME, RecordKind, SessionLog, TurnEndReason, ZSTD_LOG_FILENAME,
    read_session_header, read_session_header_result, read_session_log, resolve_log_path,
    valid_log_for_session,
};
use crate::agents::capabilities::LaunchCapability;
use crate::agents::lifecycle::TurnPhase;
use crate::agents::local_session_cache::{
    IncrementalCatalog, StableValueCache, StampedPaths, ValueRefreshKind, entry_file_type,
    normalized_workspace_inputs, read_dir,
};
use crate::agents::session::LocalSessionLookup;
use crate::agents::{
    AgentStatus, LocalSessionObservation, LocalSessionProjection, LocalSessionState,
    sanitize_user_prompt,
};
use crate::ids::{AgentKind, AgentSessionId};

const MAX_DISCOVERED_SESSIONS: usize = 512;

pub(super) struct FoldedSession {
    pub(super) first_event_at: Option<Timestamp>,
    pub(super) last_activity: Timestamp,
    pub(super) adoption_at: Option<Timestamp>,
    pub(super) state: LocalSessionState,
}

#[derive(Clone, Copy)]
enum TurnState {
    Idle,
    Running(TurnPhase),
    Success,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PendingKey {
    Approval(String),
    ToolCall(String),
}

#[derive(Clone)]
struct PendingWait {
    since: Timestamp,
    seq: u64,
    detail: Option<String>,
}

pub(super) enum TurnEndOutcome {
    Completed,
    Idle,
    Failed(Option<String>),
}

pub(super) fn classify_turn_end(reason: &TurnEndReason) -> TurnEndOutcome {
    match reason {
        TurnEndReason::Completed => TurnEndOutcome::Completed,
        TurnEndReason::Aborted | TurnEndReason::Interrupted | TurnEndReason::Unknown => {
            TurnEndOutcome::Idle
        }
        TurnEndReason::Blocked => TurnEndOutcome::Failed(Some("blocked".to_owned())),
        TurnEndReason::MaxTokens => TurnEndOutcome::Failed(Some("max-tokens".to_owned())),
        TurnEndReason::Forked => TurnEndOutcome::Failed(Some("forked".to_owned())),
        TurnEndReason::Error { code, message } => {
            TurnEndOutcome::Failed(format_error_detail(code.as_deref(), message.as_deref()))
        }
    }
}

pub(super) fn fold_log(log: &SessionLog) -> FoldedSession {
    let mut first_event_at: Option<Timestamp> = None;
    let mut last_activity = log.header.created_at;
    // Unseeded sessions bind at `createdAt`. A plain `session/end-seed` (`{}`)
    // flushed at restore/resume advances adoption to its time. An
    // `{ inherited: true }` marker clears every earlier piece of evidence
    // copied from the source session so a detached fork or rewind waits for its
    // own first `turn/start` or a later plain `session/end-seed`.
    let mut adoption_at = Some(log.header.created_at);
    let mut turn = TurnState::Idle;
    let mut latest_prompt: Option<String> = None;
    let mut pending: BTreeMap<PendingKey, PendingWait> = BTreeMap::new();
    let mut error_detail: Option<String> = None;

    for record in log.records_from(0) {
        let at = record.time;
        match &record.kind {
            RecordKind::SessionEndSeed { inherited } => {
                pending.clear();
                if *inherited {
                    adoption_at = None;
                } else {
                    adoption_at = Some(adoption_at.map_or(at, |prev| prev.max(at)));
                }
            }
            RecordKind::UserMessage { source_kind, text } => {
                if !record.is_append_surface || source_kind.as_deref() != Some("user") {
                    continue;
                }
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
                if let Some(prompt) = sanitize_user_prompt(text.as_deref()) {
                    latest_prompt = Some(prompt);
                }
            }
            RecordKind::TurnStart => {
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
                adoption_at.get_or_insert(at);
                pending.clear();
                error_detail = None;
                turn = TurnState::Running(TurnPhase::Reasoning);
            }
            RecordKind::ToolCall {
                call_id,
                name,
                wait_detail,
            } => {
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
                if name
                    .as_deref()
                    .is_some_and(|tool| DEEPSEEK_SPEC.tools.editing.contains(&tool))
                    && matches!(turn, TurnState::Running(_))
                {
                    turn = TurnState::Running(TurnPhase::Acting);
                }
                if let Some(call_id) = call_id
                    && let Some(tool_name) = name.as_deref()
                    && matches!(tool_name, "ask_user_question" | "exit_plan_mode")
                {
                    let detail = wait_detail.as_deref().and_then(clean_detail).or_else(|| {
                        (tool_name == "exit_plan_mode").then(|| "Plan review".to_owned())
                    });
                    pending.insert(
                        PendingKey::ToolCall(call_id.clone()),
                        PendingWait {
                            since: at,
                            seq: record.seq,
                            detail,
                        },
                    );
                    error_detail = None;
                    if !matches!(turn, TurnState::Running(_)) {
                        turn = TurnState::Running(TurnPhase::Reasoning);
                    }
                }
            }
            RecordKind::ToolResult { call_id } => {
                if !record.is_append_surface {
                    continue;
                }
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
                if let Some(call_id) = call_id {
                    pending.remove(&PendingKey::ToolCall(call_id.clone()));
                }
            }
            RecordKind::ApprovalAsked {
                id,
                tool_name,
                reason,
            } => {
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
                if !id.is_empty() {
                    let detail = format_approval_detail(tool_name.as_deref(), reason.as_deref());
                    pending.insert(
                        PendingKey::Approval(id.clone()),
                        PendingWait {
                            since: at,
                            seq: record.seq,
                            detail,
                        },
                    );
                    error_detail = None;
                    if !matches!(turn, TurnState::Running(_)) {
                        turn = TurnState::Running(TurnPhase::Reasoning);
                    }
                }
            }
            RecordKind::ApprovalDecided { id } => {
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
                pending.remove(&PendingKey::Approval(id.clone()));
            }
            RecordKind::AssistantMessage { .. } => {
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
            }
            RecordKind::RequestHeader { .. }
            | RecordKind::RequestContext { .. }
            | RecordKind::ModelSelection { .. }
            | RecordKind::CompactionSummary { .. }
            | RecordKind::AssistantAttempt { .. }
            | RecordKind::SubagentCatalog { .. }
            | RecordKind::SubagentDescriptor { .. } => {}
            RecordKind::TurnEnd { reason } => {
                first_event_at.get_or_insert(at);
                last_activity = last_activity.max(at);
                pending.clear();
                match classify_turn_end(reason) {
                    TurnEndOutcome::Completed => {
                        error_detail = None;
                        turn = TurnState::Success;
                    }
                    TurnEndOutcome::Idle => {
                        error_detail = None;
                        turn = TurnState::Idle;
                    }
                    TurnEndOutcome::Failed(detail) => {
                        error_detail = detail;
                        turn = TurnState::Failed;
                    }
                }
            }
        }
    }

    let (status, phase, native_prompt_detail, waiting_since) =
        if let Some(wait) = latest_pending(&pending) {
            (
                AgentStatus::Waiting,
                TurnPhase::Idle,
                wait.detail.clone(),
                Some(wait.since),
            )
        } else {
            match turn {
                TurnState::Idle => (AgentStatus::Idle, TurnPhase::Idle, None, None),
                TurnState::Running(phase) => (AgentStatus::Running, phase, None, None),
                TurnState::Success => (AgentStatus::Success, TurnPhase::Idle, None, None),
                TurnState::Failed => (AgentStatus::Failed, TurnPhase::Idle, error_detail, None),
            }
        };

    FoldedSession {
        first_event_at,
        last_activity,
        adoption_at,
        state: LocalSessionState {
            status,
            phase,
            latest_prompt,
            native_prompt_detail,
            waiting_since,
            usage: super::context::folded_context_pct(log).map(|pct| {
                crate::agents::AgentUsageSummary {
                    context_pct: Some(pct),
                    ..Default::default()
                }
            }),
        },
    }
}

fn latest_pending(pending: &BTreeMap<PendingKey, PendingWait>) -> Option<&PendingWait> {
    pending
        .values()
        .max_by(|left, right| left.since.cmp(&right.since).then(left.seq.cmp(&right.seq)))
}

pub(super) fn format_approval_detail(
    tool_name: Option<&str>,
    reason: Option<&str>,
) -> Option<String> {
    match (
        tool_name.and_then(clean_detail),
        reason.and_then(clean_detail),
    ) {
        (Some(tool), Some(reason)) => Some(format!("{tool}: {reason}")),
        (Some(tool), None) => Some(tool),
        (None, Some(reason)) => Some(reason),
        (None, None) => None,
    }
}

fn format_error_detail(code: Option<&str>, message: Option<&str>) -> Option<String> {
    message
        .and_then(clean_detail)
        .or_else(|| code.and_then(clean_detail))
}

fn clean_detail(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

// ── FullScan local session discovery ─────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiscoveryKey {
    home: PathBuf,
    workspaces: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SessionCandidate {
    session_dir: PathBuf,
    workspaces: Vec<PathBuf>,
}

impl SessionCandidate {
    fn dependencies(&self) -> Vec<PathBuf> {
        vec![
            self.session_dir.clone(),
            self.session_dir.join(ZSTD_LOG_FILENAME),
            self.session_dir.join(PLAIN_LOG_FILENAME),
        ]
    }
}

#[derive(Clone)]
enum ParsedCandidate {
    /// Header parsed and proved this session is a child or belongs to another workspace.
    Rejected,
    /// Directory has no complete readable v4 log yet; stays in the catalog so writing or
    /// completing the file invalidates its stamp immediately without waiting for the backstop.
    Pending,
    Matched(Box<LocalSessionObservation>),
}

#[derive(Default)]
struct DeepSeekDiscoverySnapshot {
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
    static DISCOVERY: RefCell<DeepSeekDiscoverySnapshot> =
        RefCell::new(DeepSeekDiscoverySnapshot::default());
}

pub(super) fn discover(
    workspaces: &[&Path],
    login_env: &BTreeMap<String, String>,
) -> Vec<LocalSessionObservation> {
    let Some(home) = super::DeepSeekAdapter.config_home(login_env) else {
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

impl DeepSeekDiscoverySnapshot {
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
            let sessions_root = key.home.join("sessions");
            topology.record_exact(sessions_root);
            let SessionsRoot::Ready {
                path: sessions_root,
                canonical: canonical_root,
            } = open_sessions_root(&key.home)
            else {
                return Vec::new();
            };
            let Ok(buckets) = read_dir(&sessions_root) else {
                return Vec::new();
            };

            let mut dirs = Vec::new();
            for bucket_entry in buckets.filter_map(Result::ok) {
                let DirCheck::Valid(canonical_bucket) =
                    validated_entry_dir(&bucket_entry, &canonical_root)
                else {
                    continue;
                };
                let bucket_path = bucket_entry.path();
                topology.record_exact(bucket_path.clone());
                let Ok(session_entries) = read_dir(&bucket_path) else {
                    continue;
                };
                for session_entry in session_entries.filter_map(Result::ok) {
                    if !matches!(
                        validated_entry_dir(&session_entry, &canonical_bucket),
                        DirCheck::Valid(_)
                    ) {
                        continue;
                    }
                    let session_dir = session_entry.path();
                    let modified = latest_log_mtime(&session_dir);
                    dirs.push((session_dir, modified));
                }
            }

            dirs.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));

            let mut catalog = Vec::new();
            let mut admitted = 0;
            let mut pending = 0;
            for (session_dir, _) in dirs {
                if admitted >= MAX_DISCOVERED_SESSIONS {
                    break;
                }
                let candidate = SessionCandidate {
                    session_dir,
                    workspaces: key.workspaces.clone(),
                };
                let deps = StampedPaths::exact(candidate.dependencies());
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
                        Some(ParsedCandidate::Matched(_)) => {
                            admitted += 1;
                            catalog.push(candidate);
                        }
                        Some(ParsedCandidate::Pending) if pending < MAX_DISCOVERED_SESSIONS => {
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
            let deps = StampedPaths::exact(candidate.dependencies());
            let result = self
                .candidates
                .refresh(candidate.clone(), deps, forced, |_| {
                    parse_candidate(&candidate)
                });
            #[cfg(test)]
            if result.kind() != ValueRefreshKind::Cached {
                self.work.candidate_parses += 1;
            }
            let prior_observation = matches!(result.prior(), Some(ParsedCandidate::Matched(_)));
            let current_observation = matches!(result.current(), Some(ParsedCandidate::Matched(_)));
            invalidated |= result.kind() == ValueRefreshKind::Invalidated
                || (prior_observation && !current_observation);
            if let Some(ParsedCandidate::Matched(observation)) = result.into_current() {
                observations.push(*observation);
            }
        }
        (observations, invalidated)
    }
}

fn parse_candidate(candidate: &SessionCandidate) -> ParsedCandidate {
    let Some(log_path) = resolve_log_path(&candidate.session_dir) else {
        return ParsedCandidate::Pending;
    };
    let Some(header) = read_session_header(&log_path) else {
        return ParsedCandidate::Pending;
    };
    if header.is_child()
        || matching_workspace(header.cwd.as_deref(), &candidate.workspaces).is_none()
    {
        return ParsedCandidate::Rejected;
    }
    let Some(log) = read_session_log(&log_path) else {
        return ParsedCandidate::Pending;
    };
    if log.header.is_child() {
        return ParsedCandidate::Rejected;
    }
    let Some(workspace) = matching_workspace(log.header.cwd.as_deref(), &candidate.workspaces)
    else {
        return ParsedCandidate::Rejected;
    };
    ParsedCandidate::Matched(Box::new(build_observation(log, workspace, log_path)))
}

/// Whether `id` is a bare canonical UUID (`8-4-4-4-12` ASCII hex).
///
/// `dsh-tui` mints bare `randomUUID()` session ids (`dsh-adapter/plugin.js`,
/// `channel/session-{fork,rewind,resume}.js`), while `dsh-headless` mints
/// `session-${randomUUID()}` or `--session <id>` (`dsh-headless/lib/index.js`).
/// Non-UUID ids never fresh-bind a TUI pane, from `createdAt`, `turn/start`,
/// or `session/end-seed` alike.
fn is_bare_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(idx, byte)| {
            if matches!(idx, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn build_observation(
    log: SessionLog,
    workspace: PathBuf,
    transcript_path: PathBuf,
) -> LocalSessionObservation {
    let folded = fold_log(&log);
    let fresh_binding_at = folded.adoption_at.filter(|_| is_bare_uuid(&log.header.id));
    // `fresh_pane_allows_bind` requires both `fresh_binding_at` and `last_activity`
    // to be at or after the pane's launch clock; adoption itself is activity on the pane.
    let last_activity = fresh_binding_at.map_or(folded.last_activity, |fresh| {
        folded.last_activity.max(fresh)
    });
    LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("deepseek"),
        session_id: AgentSessionId::from(log.header.id),
        workspace,
        transcript_path,
        created_at: log.header.created_at,
        fresh_binding_at,
        first_event_at: folded.first_event_at,
        last_activity,
        projection: LocalSessionProjection::Lifecycle(Box::new(folded.state)),
    }
}

fn matching_workspace(cwd: Option<&Path>, workspaces: &[PathBuf]) -> Option<PathBuf> {
    let cwd = cwd?;
    if !cwd.is_absolute() {
        return None;
    }
    let normalized = crate::utils::path::normalize_path_lexical(cwd);
    workspaces
        .iter()
        .any(|wanted| wanted == &normalized)
        .then_some(normalized)
}

fn latest_log_mtime(session_dir: &Path) -> Option<std::time::SystemTime> {
    [ZSTD_LOG_FILENAME, PLAIN_LOG_FILENAME]
        .into_iter()
        .filter_map(|name| {
            fs::symlink_metadata(session_dir.join(name))
                .ok()
                .and_then(|meta| meta.modified().ok())
        })
        .max()
}

enum SessionsRoot {
    Ready { path: PathBuf, canonical: PathBuf },
    Absent,
    Unreadable,
}

pub(super) enum DirCheck {
    Valid(PathBuf),
    Skip,
    Error,
}

fn open_sessions_root(home: &Path) -> SessionsRoot {
    let path = home.join("sessions");
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return SessionsRoot::Unreadable,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return SessionsRoot::Absent,
        Err(_) => return SessionsRoot::Unreadable,
    }
    match fs::canonicalize(&path) {
        Ok(canonical) => SessionsRoot::Ready { path, canonical },
        Err(_) => SessionsRoot::Unreadable,
    }
}

pub(super) fn validated_entry_dir(entry: &fs::DirEntry, canonical_parent: &Path) -> DirCheck {
    let Ok(file_type) = entry_file_type(entry) else {
        return DirCheck::Error;
    };
    if !file_type.is_dir() {
        return DirCheck::Skip;
    }
    canonical_child_dir(&entry.path(), canonical_parent)
}

pub(super) fn validated_child_dir(path: &Path, canonical_parent: &Path) -> DirCheck {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => canonical_child_dir(path, canonical_parent),
        Ok(_) => DirCheck::Skip,
        Err(err) if err.kind() == io::ErrorKind::NotFound => DirCheck::Skip,
        Err(_) => DirCheck::Error,
    }
}

fn canonical_child_dir(path: &Path, canonical_parent: &Path) -> DirCheck {
    let Ok(canonical) = fs::canonicalize(path) else {
        return DirCheck::Error;
    };
    if canonical.parent() == Some(canonical_parent) {
        DirCheck::Valid(canonical)
    } else {
        DirCheck::Skip
    }
}

// ── Resume presence & session transcript lookup ──────────────────────────────

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SessionLogLookup {
    Found(PathBuf),
    Absent,
    Unknown,
}

/// Mirror `encodeSegment` from `@deepseek-ai/dsh-session-persistence-jsonl/lib/index.js`:
/// encode `.` and `..`, and any UTF-16 code unit outside ASCII `[A-Za-z0-9._-]`
/// (including `~`), as `~XXXX` uppercase hex.
pub(super) fn encode_segment(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw == "." {
        return Some("~002E".to_owned());
    }
    if raw == ".." {
        return Some("~002E~002E".to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    for unit in raw.encode_utf16() {
        let safe = matches!(
            unit,
            0x0041..=0x005A // A-Z
                | 0x0061..=0x007A // a-z
                | 0x0030..=0x0039 // 0-9
                | 0x002E // .
                | 0x005F // _
                | 0x002D // -
        );
        if safe {
            out.push(char::from(unit as u8));
        } else {
            let _ = write!(out, "~{unit:04X}");
        }
    }
    Some(out)
}

/// Resolve one session id across every project bucket under `$DSH_HOME/sessions`,
/// matching `findLog` in `@deepseek-ai/dsh-session-persistence-jsonl/lib/index.js`
/// (which ignores cwd and throws if two project directories hold the same id).
/// Returns `Unknown` when `DSH_HOME` is unavailable, multiple project buckets hold
/// the id, or an I/O error prevents proving a unique match or absence.
pub(super) fn locate_session_log(
    session_id: &str,
    login_env: &BTreeMap<String, String>,
) -> SessionLogLookup {
    if session_id.trim().is_empty() {
        return SessionLogLookup::Absent;
    }
    let Some(encoded_id) = encode_segment(session_id) else {
        return SessionLogLookup::Absent;
    };
    let Some(home) = super::DeepSeekAdapter.config_home(login_env) else {
        return SessionLogLookup::Unknown;
    };
    if !home.is_dir() {
        return SessionLogLookup::Unknown;
    }
    let (sessions_root, canonical_root) = match open_sessions_root(&home) {
        SessionsRoot::Ready { path, canonical } => (path, canonical),
        SessionsRoot::Absent => return SessionLogLookup::Absent,
        SessionsRoot::Unreadable => return SessionLogLookup::Unknown,
    };
    let Ok(buckets) = fs::read_dir(&sessions_root) else {
        return SessionLogLookup::Unknown;
    };

    let mut found: Option<PathBuf> = None;
    let mut saw_unreadable = false;
    for bucket_entry in buckets {
        let Ok(bucket_entry) = bucket_entry else {
            saw_unreadable = true;
            continue;
        };
        let canonical_bucket = match validated_entry_dir(&bucket_entry, &canonical_root) {
            DirCheck::Valid(canonical) => canonical,
            DirCheck::Skip => continue,
            DirCheck::Error => {
                saw_unreadable = true;
                continue;
            }
        };
        let session_dir = bucket_entry.path().join(&encoded_id);
        match validated_child_dir(&session_dir, &canonical_bucket) {
            DirCheck::Valid(_) => {}
            DirCheck::Skip => continue,
            DirCheck::Error => {
                saw_unreadable = true;
                continue;
            }
        }
        let mut bucket_match: Option<PathBuf> = None;
        for name in [ZSTD_LOG_FILENAME, PLAIN_LOG_FILENAME] {
            let candidate = session_dir.join(name);
            match fs::symlink_metadata(&candidate) {
                Ok(meta) if meta.file_type().is_file() => {
                    match read_session_header_result(&candidate) {
                        Ok(Some(header)) if header.id == session_id => {
                            bucket_match = Some(candidate);
                            break;
                        }
                        Ok(_) => {}
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Err(_) => saw_unreadable = true,
                    }
                }
                Ok(_) => continue,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => saw_unreadable = true,
            }
        }
        if let Some(candidate) = bucket_match {
            if found.is_some() {
                return SessionLogLookup::Unknown;
            }
            found = Some(candidate);
        }
    }

    if saw_unreadable {
        SessionLogLookup::Unknown
    } else if let Some(path) = found {
        SessionLogLookup::Found(path)
    } else {
        SessionLogLookup::Absent
    }
}

/// Locate one exact root session id in the passed login's `DSH_HOME` so
/// `rimz agents deepseek --resume=<id>` can adopt store-only sessions.
pub(super) fn locate_session(
    session_id: &AgentSessionId,
    login_env: &BTreeMap<String, String>,
) -> LocalSessionLookup {
    let SessionLogLookup::Found(log_path) = locate_session_log(session_id.as_str(), login_env)
    else {
        return LocalSessionLookup::NotFound;
    };
    let Some(log) = read_session_log(&log_path) else {
        return LocalSessionLookup::NotFound;
    };
    if log.header.id != session_id.as_str() || log.header.is_child() {
        return LocalSessionLookup::NotFound;
    }
    let Some(cwd) = log.header.cwd.as_deref().filter(|cwd| cwd.is_absolute()) else {
        return LocalSessionLookup::NotFound;
    };
    let workspace = crate::utils::path::normalize_path_lexical(cwd);
    LocalSessionLookup::Found(Box::new(build_observation(log, workspace, log_path)))
}

pub(super) fn local_conversation_present(
    session_id: &AgentSessionId,
    login_env: &BTreeMap<String, String>,
) -> Option<bool> {
    match locate_session_log(session_id.as_str(), login_env) {
        SessionLogLookup::Found(_) => Some(true),
        SessionLogLookup::Absent => Some(false),
        SessionLogLookup::Unknown => None,
    }
}

pub(super) fn session_transcript(
    session_id: &str,
    prior_path: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    if let Some(path) = prior_path.filter(|path| valid_log_for_session(path, session_id)) {
        return Some(path.to_path_buf());
    }
    match locate_session_log(session_id, login_env) {
        SessionLogLookup::Found(path) => Some(path),
        SessionLogLookup::Absent | SessionLogLookup::Unknown => None,
    }
}

#[cfg(test)]
pub(super) struct DiscoveryCacheHarness(DeepSeekDiscoverySnapshot);

#[cfg(test)]
impl DiscoveryCacheHarness {
    pub(super) fn new() -> Self {
        Self(DeepSeekDiscoverySnapshot::default())
    }

    pub(super) fn refresh(
        &mut self,
        home: &Path,
        workspaces: &[&Path],
        now: Instant,
    ) -> Vec<LocalSessionObservation> {
        self.0.refresh(
            DiscoveryKey {
                home: home.to_path_buf(),
                workspaces: normalized_workspace_inputs(workspaces),
            },
            now,
        )
    }

    pub(super) fn work(&self) -> (usize, usize) {
        (self.0.work.full_scans, self.0.work.candidate_parses)
    }
}

#[cfg(test)]
pub(super) fn fixture_observation() -> LocalSessionObservation {
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};

    let mut bytes = Vec::new();
    let frame1 = concat!(
        r#"{"type":"session","version":4,"id":"11111111-1111-4111-8111-111111111111","createdAt":1760000000000,"cwd":"/workspace/project","isSeeded":false,"delegationDepth":0}"#,
        "\n"
    );
    let frame2 = concat!(
        r#"{"type":"turn/start","seq":0,"time":1760000001000,"data":{"turn":1}}"#,
        "\n",
        r#"{"type":"user/message","seq":1,"time":1760000001100,"surfaceOp":"append","data":{"id":"m1","role":"user","content":[{"type":"text","text":"hello deepseek"}],"source":{"kind":"user"}}}"#,
        "\n",
        r#"{"type":"turn/end","seq":2,"time":1760000003000,"data":{"turn":1,"reason":{"kind":"completed"}}}"#,
        "\n"
    );
    bytes.extend_from_slice(&compress_to_vec(
        frame1.as_bytes(),
        CompressionLevel::Fastest,
    ));
    bytes.extend_from_slice(&compress_to_vec(
        frame2.as_bytes(),
        CompressionLevel::Fastest,
    ));

    let log = super::log::read_zstd_bytes(&bytes).expect("synthetic zstd fixture must decode");
    let workspace = log.header.cwd.clone().expect("fixture header carries cwd");
    build_observation(
        log,
        workspace,
        PathBuf::from(
            "/home/user/.dsh/sessions/--workspace-project--/11111111-1111-4111-8111-111111111111/session.v4.jsonl.zstd",
        ),
    )
}
