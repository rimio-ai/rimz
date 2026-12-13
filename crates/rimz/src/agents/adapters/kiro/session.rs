//! Validated Kiro CLI v3 local-session discovery and transcript projection.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jiff::Timestamp;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::agents::capabilities::LaunchCapability;
use crate::agents::context::reading::{ContextReading, Occupancy, OccupancyMeasure};
use crate::agents::lifecycle::TurnPhase;
use crate::agents::local_session_cache::{
    IncrementalCatalog, StableValueCache, StampedPaths, ValueRefreshKind,
    normalized_workspace_inputs,
};
use crate::agents::{
    AgentStatus, AgentTurnError, FieldPatch, LocalContextPatch, LocalSessionObservation,
    LocalSessionProjection, LocalSessionState, TranscriptMessage, TranscriptRole, TurnSettle,
    TurnSettleOutcome, read_transcript_tail,
};
use crate::ids::{AgentKind, AgentSessionId};

const SCHEMA_VERSION: &str = "1.0.0";
const DATA_MODEL_VERSION: u32 = 1;
const MAX_SESSIONS_PER_WORKSPACE: usize = 128;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionMetadata {
    id: String,
    schema_version: String,
    data_model_version: u32,
    workspace_paths: Vec<PathBuf>,
    created_at: String,
    status: Option<String>,
    title: Option<String>,
    model_id: Option<String>,
    effort_level: Option<String>,
}

#[derive(Deserialize)]
struct Envelope {
    id: String,
    timestamp: String,
    payload: Payload,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Payload {
    #[serde(rename = "user")]
    User {
        content: Option<String>,
        #[serde(default)]
        source: UserSource,
    },
    #[serde(rename = "assistant")]
    Assistant {
        content: Option<String>,
        #[serde(rename = "operationType")]
        operation_type: Option<String>,
    },
    #[serde(rename = "turn_start")]
    TurnStart {
        #[serde(rename = "executionId")]
        execution_id: Option<String>,
    },
    #[serde(rename = "turn_end")]
    TurnEnd {
        #[serde(rename = "stopReason")]
        stop_reason: Option<String>,
    },
    #[serde(rename = "tool_call")]
    ToolCall {
        #[serde(rename = "toolCallId")]
        tool_call_id: Option<String>,
        #[serde(rename = "toolName")]
        tool_name: Option<String>,
        status: Option<String>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        #[serde(rename = "toolCallId")]
        tool_call_id: Option<String>,
        success: Option<bool>,
    },
    #[serde(rename = "pending_interaction")]
    PendingInteraction {
        #[serde(rename = "interactionType")]
        interaction_type: Option<String>,
        #[serde(rename = "toolCallId")]
        tool_call_id: Option<String>,
        question: Option<String>,
        #[serde(rename = "consentRound")]
        consent_round: Option<u64>,
    },
    #[serde(rename = "interaction_resolved")]
    InteractionResolved {
        #[serde(rename = "toolCallId")]
        tool_call_id: Option<String>,
        #[serde(rename = "consentRound")]
        consent_round: Option<u64>,
    },
    #[serde(rename = "session_metadata")]
    SessionMetadata {
        key: Option<String>,
        value: Option<ContextUsage>,
    },
    #[serde(rename = "session_event")]
    SessionEvent {
        category: Option<String>,
        context: Option<SessionEventContext>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UserSource {
    Hook,
    Api,
    #[default]
    #[serde(other)]
    User,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextUsage {
    usage_percentage: Option<f64>,
}

#[derive(Deserialize)]
struct SessionEventContext {
    status: Option<String>,
}

struct ValidatedSession {
    metadata: SessionMetadata,
    messages: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiscoveryKey {
    home: PathBuf,
    workspaces: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SessionCandidate {
    workspace: PathBuf,
    bucket: PathBuf,
    session: PathBuf,
}

impl SessionCandidate {
    fn dependencies(&self) -> Vec<PathBuf> {
        vec![
            self.session.clone(),
            self.session.join("session.json"),
            self.session.join("messages.jsonl"),
        ]
    }
}

#[derive(Clone)]
enum ParsedCandidate {
    Invalid,
    Valid(Option<Box<LocalSessionObservation>>),
}

#[derive(Default)]
struct KiroDiscoverySnapshot {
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
    static DISCOVERY: RefCell<KiroDiscoverySnapshot> = RefCell::new(KiroDiscoverySnapshot::default());
}

#[cfg(test)]
pub(super) struct DiscoveryCacheHarness(KiroDiscoverySnapshot);

#[cfg(test)]
impl DiscoveryCacheHarness {
    pub(super) fn new() -> Self {
        Self(KiroDiscoverySnapshot::default())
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

#[derive(Clone, Copy)]
enum TurnState {
    Idle,
    Running(TurnPhase),
    Waiting,
    Success,
    Interrupted(Timestamp),
    Failed(Option<Timestamp>),
}

impl TurnState {
    /// `session.json` `status` is `in_progress` while a turn runs and one of
    /// `waiting_on_user`, `idle`, `completed`, or `failed` once it closes.
    fn from_metadata_status(status: Option<&str>) -> Self {
        match status {
            Some("in_progress") => Self::Running(TurnPhase::Reasoning),
            Some("failed") => Self::Failed(None),
            _ => Self::Idle,
        }
    }

    /// The engine closes every turn from its stop reason: `cancelled` aborts,
    /// `refusal` and `error` fail, and any other reason succeeds.
    fn from_stop_reason(stop_reason: &str, at: Timestamp) -> Self {
        match stop_reason {
            "cancelled" => Self::Interrupted(at),
            "refusal" | "error" => Self::Failed(Some(at)),
            _ => Self::Success,
        }
    }

    fn observation(self) -> (AgentStatus, TurnPhase) {
        match self {
            Self::Idle | Self::Interrupted(_) => (AgentStatus::Idle, TurnPhase::Idle),
            Self::Running(phase) => (AgentStatus::Running, phase),
            Self::Waiting => (AgentStatus::Waiting, TurnPhase::Idle),
            Self::Success => (AgentStatus::Success, TurnPhase::Idle),
            Self::Failed(_) => (AgentStatus::Failed, TurnPhase::Idle),
        }
    }
}

#[derive(Clone)]
struct Waiting {
    since: Timestamp,
    detail: Option<String>,
}

struct FoldedSession {
    first_event_at: Option<Timestamp>,
    last_activity: Timestamp,
    turn: TurnState,
    latest_prompt: Option<String>,
    waiting: Option<Waiting>,
    pending: BTreeMap<(String, u64), Waiting>,
    context_pct: Option<f64>,
}

impl FoldedSession {
    fn new(created_at: Timestamp, metadata_status: Option<&str>) -> Self {
        Self {
            first_event_at: None,
            last_activity: created_at,
            turn: TurnState::from_metadata_status(metadata_status),
            latest_prompt: None,
            waiting: None,
            pending: BTreeMap::new(),
            context_pct: None,
        }
    }

    fn apply(&mut self, at: Timestamp, payload: Payload) {
        self.first_event_at.get_or_insert(at);
        self.last_activity = at;
        match payload {
            Payload::User {
                content,
                source: UserSource::User,
            } => self.latest_prompt = normalized(content),
            Payload::TurnStart { execution_id } => self.start_turn(execution_id),
            Payload::PendingInteraction {
                interaction_type,
                tool_call_id,
                question,
                consent_round,
            } => self.request_approval(at, interaction_type, tool_call_id, question, consent_round),
            Payload::InteractionResolved {
                tool_call_id,
                consent_round,
            } => {
                self.resolve_approval(tool_call_id, consent_round);
            }
            Payload::ToolCall {
                tool_call_id,
                tool_name,
                status,
            } => self.apply_approved_tool(tool_call_id, tool_name, status),
            Payload::ToolResult {
                tool_call_id,
                success,
            } => self.apply_successful_tool_result(tool_call_id, success),
            Payload::SessionMetadata { key, value } => self.apply_context_metadata(key, value),
            Payload::SessionEvent { category, context } => {
                self.apply_successful_pause(category, context);
            }
            Payload::TurnEnd { stop_reason } => self.apply_turn_end(stop_reason, at),
            Payload::User { .. } | Payload::Assistant { .. } | Payload::Unknown => {}
        }
    }

    fn start_turn(&mut self, execution_id: Option<String>) {
        if non_empty(execution_id.as_deref()).is_none() {
            return;
        }
        self.turn = TurnState::Running(TurnPhase::Reasoning);
        self.waiting = None;
        self.pending.clear();
    }

    fn request_approval(
        &mut self,
        at: Timestamp,
        interaction_type: Option<String>,
        tool_call_id: Option<String>,
        question: Option<String>,
        consent_round: Option<u64>,
    ) {
        if !matches!(
            interaction_type.as_deref(),
            Some("tool_approval" | "user_input")
        ) {
            return;
        }
        let Some(tool_call_id) = normalized(tool_call_id) else {
            return;
        };
        let waiting = Waiting {
            since: at,
            detail: question.filter(|question| !question.trim().is_empty()),
        };
        self.pending
            .insert((tool_call_id, consent_round.unwrap_or(0)), waiting.clone());
        self.turn = TurnState::Waiting;
        self.waiting = Some(waiting);
    }

    fn resolve_approval(&mut self, tool_call_id: Option<String>, consent_round: Option<u64>) {
        let Some(tool_call_id) = normalized(tool_call_id) else {
            return;
        };
        if self
            .pending
            .remove(&(tool_call_id, consent_round.unwrap_or(0)))
            .is_none()
        {
            return;
        }
        if let Some((_, waiting)) = self.pending.iter().max_by_key(|(_, waiting)| waiting.since) {
            self.turn = TurnState::Waiting;
            self.waiting = Some(waiting.clone());
        } else {
            self.turn = TurnState::Running(TurnPhase::Reasoning);
            self.waiting = None;
        }
    }

    fn apply_approved_tool(
        &mut self,
        tool_call_id: Option<String>,
        tool_name: Option<String>,
        status: Option<String>,
    ) {
        if non_empty(tool_call_id.as_deref()).is_none()
            || !matches!(
                non_empty(status.as_deref()),
                Some("approved" | "executing" | "completed")
            )
            || !self.pending.is_empty()
        {
            return;
        }
        let phase = if non_empty(tool_name.as_deref()) == Some("fs_write") {
            TurnPhase::Acting
        } else {
            self.active_phase()
        };
        self.turn = TurnState::Running(phase);
    }

    fn apply_successful_tool_result(
        &mut self,
        tool_call_id: Option<String>,
        success: Option<bool>,
    ) {
        if non_empty(tool_call_id.as_deref()).is_none()
            || success != Some(true)
            || !self.pending.is_empty()
        {
            return;
        }
        self.turn = TurnState::Running(self.active_phase());
    }

    fn active_phase(&self) -> TurnPhase {
        match self.turn {
            TurnState::Running(phase) if phase != TurnPhase::Idle => phase,
            _ => TurnPhase::Reasoning,
        }
    }

    fn apply_context_metadata(&mut self, key: Option<String>, value: Option<ContextUsage>) {
        if key.as_deref() != Some("contextUsage") {
            return;
        }
        let Some(context_pct) = value
            .and_then(|value| value.usage_percentage)
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 100.0))
        else {
            return;
        };
        self.context_pct = Some(context_pct);
    }

    fn usage_summary(&self) -> Option<crate::agents::AgentUsageSummary> {
        let occ = Occupancy::percent(self.context_pct?)?;
        let reading = ContextReading::occupancy_only(
            occ,
            OccupancyMeasure::ProviderFigure,
            self.last_activity,
        );
        Some(crate::agents::AgentUsageSummary::from_reading(reading))
    }

    fn apply_successful_pause(
        &mut self,
        category: Option<String>,
        context: Option<SessionEventContext>,
    ) {
        if category.as_deref() == Some("session_pause")
            && context.and_then(|context| context.status).as_deref() == Some("success")
            && self.pending.is_empty()
        {
            self.turn = TurnState::Success;
        }
    }

    fn apply_turn_end(&mut self, stop_reason: Option<String>, at: Timestamp) {
        let Some(stop_reason) = non_empty(stop_reason.as_deref()) else {
            return;
        };
        self.turn = TurnState::from_stop_reason(stop_reason, at);
        if !matches!(self.turn, TurnState::Success) {
            self.pending.clear();
            self.waiting = None;
        }
    }
}

pub(super) fn workspace_bucket(workspace: &Path) -> Option<String> {
    workspace.is_absolute().then(|| {
        let digest = Sha256::digest(workspace.as_os_str().as_encoded_bytes());
        hex::encode(digest)[..16].to_owned()
    })
}

pub(super) fn discover(
    workspaces: &[&Path],
    login_env: &BTreeMap<String, String>,
) -> Vec<LocalSessionObservation> {
    let Some(home) = super::KiroAdapter.config_home(login_env) else {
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

impl KiroDiscoverySnapshot {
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
            topology.record_exact(sessions_root.clone());
            let mut catalog = Vec::new();
            for workspace in &key.workspaces {
                let Some(bucket_name) = workspace_bucket(workspace) else {
                    continue;
                };
                let bucket = sessions_root.join(bucket_name);
                topology.record_exact(bucket.clone());
                if !regular_dir(&sessions_root)
                    || !regular_dir(&bucket)
                    || fs::canonicalize(&bucket)
                        .ok()
                        .and_then(|bucket| bucket.parent().map(Path::to_path_buf))
                        != fs::canonicalize(&sessions_root).ok()
                {
                    continue;
                }
                let Ok(entries) = fs::read_dir(&bucket) else {
                    continue;
                };
                let mut admitted = 0;
                for entry in entries.filter_map(Result::ok) {
                    if admitted >= MAX_SESSIONS_PER_WORKSPACE {
                        break;
                    }
                    let candidate = SessionCandidate {
                        workspace: workspace.clone(),
                        bucket: bucket.clone(),
                        session: entry.path(),
                    };
                    let parsed = candidates.refresh(
                        candidate.clone(),
                        StampedPaths::exact(candidate.dependencies()),
                        true,
                        |_| parse_candidate(&candidate),
                    );
                    #[cfg(test)]
                    if parsed.kind() != ValueRefreshKind::Cached {
                        work.candidate_parses += 1;
                    }
                    match parsed.kind() {
                        ValueRefreshKind::Invalidated => catalog.push(candidate),
                        _ if matches!(parsed.current(), Some(ParsedCandidate::Valid(_))) => {
                            admitted += 1;
                            catalog.push(candidate);
                        }
                        _ => {}
                    }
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
            let result = self.candidates.refresh(
                candidate.clone(),
                StampedPaths::exact(candidate.dependencies()),
                forced,
                |_| parse_candidate(&candidate),
            );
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

fn parse_candidate(candidate: &SessionCandidate) -> ParsedCandidate {
    match validate_session(&candidate.bucket, &candidate.session, &candidate.workspace) {
        Some(session) => {
            ParsedCandidate::Valid(observation(session, &candidate.workspace).map(Box::new))
        }
        None => ParsedCandidate::Invalid,
    }
}

#[cfg(test)]
pub(super) fn discover_under(home: &Path, workspace: &Path) -> Vec<LocalSessionObservation> {
    KiroDiscoverySnapshot::default().refresh(
        DiscoveryKey {
            home: home.to_path_buf(),
            workspaces: normalized_workspace_inputs(&[workspace]),
        },
        Instant::now(),
    )
}

pub(super) fn transcript_for_session_under(home: &Path, session_id: &str) -> Option<PathBuf> {
    valid_session_id(session_id).then_some(())?;
    let sessions_root = home.join("sessions");
    if !regular_dir(&sessions_root) {
        return None;
    }
    let Ok(buckets) = fs::read_dir(&sessions_root) else {
        return None;
    };
    let canonical_root = fs::canonicalize(&sessions_root).ok()?;
    let mut buckets = buckets
        .filter_map(Result::ok)
        .filter(|bucket| {
            bucket
                .file_name()
                .to_str()
                .is_some_and(valid_workspace_bucket)
        })
        .collect::<Vec<_>>();
    buckets.sort_by_key(fs::DirEntry::file_name);
    for bucket in buckets {
        let Ok(file_type) = bucket.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let bucket_path = bucket.path();
        if fs::canonicalize(&bucket_path)
            .ok()
            .and_then(|bucket| bucket.parent().map(Path::to_path_buf))
            != Some(canonical_root.clone())
        {
            continue;
        }
        let candidate = bucket_path.join(session_id);
        if let Some(validated) = validate_unscoped_session(&bucket_path, &candidate) {
            return Some(validated.messages);
        }
    }
    None
}

pub(super) fn transcript_for_session(
    session_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    transcript_for_session_under(&super::KiroAdapter.config_home(login_env)?, session_id)
}

/// The reply that closed the latest turn: the last `Say` record, when no user
/// prompt follows it. Kiro writes the turn's assistant records before it runs
/// the `Stop` hook. The bounded tail keeps the hook's cost flat as the
/// session grows.
pub(super) fn last_reply(session_id: &str, login_env: &BTreeMap<String, String>) -> Option<String> {
    let path = transcript_for_session(session_id, login_env)?;
    last_reply_in(&read_transcript_tail(&path)?)
}

pub(super) fn last_reply_in(lines: &str) -> Option<String> {
    messages(lines)
        .pop()
        .filter(|message| message.role == TranscriptRole::Assistant)
        .map(|message| message.text)
}

pub(super) fn valid_transcript(path: &Path, session_id: &str) -> bool {
    let Some(session) = path.parent() else {
        return false;
    };
    let Some(bucket) = session.parent() else {
        return false;
    };
    session.file_name().and_then(|name| name.to_str()) == Some(session_id)
        && validate_unscoped_session(bucket, session)
            .is_some_and(|validated| validated.messages == path)
}

pub(super) fn refresh_context(path: &Path) -> LocalContextPatch {
    let validated = path.parent().and_then(|directory| {
        let metadata = validate_unscoped_session(directory.parent()?, directory)?.metadata;
        let created_at = metadata.created_at.parse::<Timestamp>().ok()?;
        Some((metadata, created_at))
    });
    let created_at = validated
        .as_ref()
        .map_or(Timestamp::UNIX_EPOCH, |(_, created_at)| *created_at);
    let metadata = validated.map(|(metadata, _)| metadata);
    let folded = fold(
        &read_transcript_tail(path).unwrap_or_default(),
        created_at,
        metadata
            .as_ref()
            .and_then(|metadata| metadata.status.as_deref()),
    );
    let settle = match folded.turn {
        TurnState::Interrupted(at) => Some(TurnSettle::new(at, TurnSettleOutcome::Interrupted)),
        TurnState::Waiting => folded
            .waiting
            .map(|waiting| TurnSettle::new(waiting.since, TurnSettleOutcome::NativeWait)),
        _ => None,
    };
    let turn_error = match folded.turn {
        TurnState::Failed(Some(at)) => Some(AgentTurnError::classified(at, None, None)),
        _ => None,
    };
    let mut patch = LocalContextPatch {
        settle: settle.map_or(FieldPatch::Clear, FieldPatch::Set),
        turn_error: turn_error.map_or(FieldPatch::Clear, FieldPatch::Set),
        ..LocalContextPatch::authoritative_current()
    };
    if let Some(metadata) = metadata {
        patch.model_id = metadata.model_id.map_or(FieldPatch::Clear, FieldPatch::Set);
        patch.effort = metadata
            .effort_level
            .map_or(FieldPatch::Clear, FieldPatch::Set);
        patch.session_name = metadata.title.map_or(FieldPatch::Clear, FieldPatch::Set);
    }
    patch
}

pub(super) fn messages(lines: &str) -> Vec<TranscriptMessage> {
    parse_records(lines)
        .filter_map(|(at, payload)| match payload {
            Payload::User {
                content,
                source: UserSource::User,
            } => normalized(content).map(|text| TranscriptMessage {
                role: TranscriptRole::User,
                at: Some(at),
                text,
            }),
            Payload::Assistant {
                content,
                operation_type,
            } if operation_type.as_deref() == Some("Say") => {
                normalized(content).map(|text| TranscriptMessage {
                    role: TranscriptRole::Assistant,
                    at: Some(at),
                    text,
                })
            }
            _ => None,
        })
        .collect()
}

pub(super) fn resumed_session_id(cmdline: &str) -> Option<AgentSessionId> {
    let mut tokens = cmdline.split_whitespace().peekable();
    let program = tokens.next()?;
    let program = Path::new(program).file_name()?.to_str()?;
    if program == "kiro-cli" {
        if tokens.peek().copied() == Some("chat") {
            tokens.next();
        }
    } else if program != "kiro-cli-chat" {
        return None;
    }
    while let Some(token) = tokens.next() {
        let id = if let Some(id) = token.strip_prefix("--resume-id=") {
            id
        } else if token == "--resume-id" {
            tokens.next()?
        } else {
            continue;
        };
        return valid_session_id(id).then(|| AgentSessionId::from(id));
    }
    None
}

#[cfg(test)]
pub(super) fn fixture_observation() -> LocalSessionObservation {
    let created_at = "2025-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let folded = fold(
        include_str!("tests/fixtures/stock_ping/messages.jsonl"),
        created_at,
        Some("idle"),
    );
    let usage = folded.usage_summary();
    let (status, phase) = folded.turn.observation();
    let (native_prompt_detail, waiting_since) = folded.waiting.map_or((None, None), |waiting| {
        (waiting.detail, Some(waiting.since))
    });
    LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("kiro"),
        session_id: AgentSessionId::from("sess_11111111-1111-4111-8111-111111111111"),
        workspace: PathBuf::from("/workspace/project"),
        transcript_path: PathBuf::from("/workspace/project/messages.jsonl"),
        created_at,
        fresh_binding_at: Some(created_at),
        first_event_at: folded.first_event_at,
        last_activity: folded.last_activity,
        projection: LocalSessionProjection::Lifecycle(Box::new(LocalSessionState {
            status,
            phase,
            latest_prompt: folded.latest_prompt,
            native_prompt_detail,
            waiting_since,
            usage,
        })),
    }
}

fn observation(session: ValidatedSession, workspace: &Path) -> Option<LocalSessionObservation> {
    let created_at = session.metadata.created_at.parse::<Timestamp>().ok()?;
    let lines = read_transcript_tail(&session.messages).unwrap_or_default();
    let folded = fold(&lines, created_at, session.metadata.status.as_deref());
    let usage = folded.usage_summary();
    let (status, phase) = folded.turn.observation();
    let (native_prompt_detail, waiting_since) = folded.waiting.map_or((None, None), |waiting| {
        (waiting.detail, Some(waiting.since))
    });
    Some(LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("kiro"),
        session_id: AgentSessionId::from(session.metadata.id),
        workspace: workspace.to_path_buf(),
        transcript_path: session.messages,
        created_at,
        fresh_binding_at: Some(created_at),
        first_event_at: folded.first_event_at,
        last_activity: folded.last_activity,
        projection: LocalSessionProjection::Lifecycle(Box::new(LocalSessionState {
            status,
            phase,
            latest_prompt: folded.latest_prompt,
            native_prompt_detail,
            waiting_since,
            usage,
        })),
    })
}

fn validate_session(bucket: &Path, session: &Path, workspace: &Path) -> Option<ValidatedSession> {
    let validated = validate_unscoped_session(bucket, session)?;
    validated
        .metadata
        .workspace_paths
        .iter()
        .any(|path| path == workspace)
        .then_some(validated)
}

fn validate_unscoped_session(bucket: &Path, session: &Path) -> Option<ValidatedSession> {
    let id = session.file_name()?.to_str()?;
    valid_session_id(id).then_some(())?;
    fs::symlink_metadata(session)
        .ok()?
        .file_type()
        .is_dir()
        .then_some(())?;
    let canonical_bucket = fs::canonicalize(bucket).ok()?;
    let canonical_session = fs::canonicalize(session).ok()?;
    (canonical_session.parent() == Some(canonical_bucket.as_path())).then_some(())?;
    let metadata_path = session.join("session.json");
    let messages = session.join("messages.jsonl");
    (regular_file(&metadata_path) && regular_file(&messages)).then_some(())?;
    let metadata: SessionMetadata = serde_json::from_slice(&fs::read(metadata_path).ok()?).ok()?;
    let bucket_name = bucket.file_name()?.to_str()?;
    (metadata.id == id
        && metadata.schema_version == SCHEMA_VERSION
        && metadata.data_model_version == DATA_MODEL_VERSION
        && metadata.workspace_paths.iter().any(|workspace| {
            workspace.is_absolute() && workspace_bucket(workspace).as_deref() == Some(bucket_name)
        }))
    .then_some(())?;
    Some(ValidatedSession { metadata, messages })
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}

fn regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn valid_session_id(id: &str) -> bool {
    id.strip_prefix("sess_")
        .is_some_and(|uuid| Uuid::parse_str(uuid).is_ok())
}

fn valid_workspace_bucket(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn parse_records(lines: &str) -> impl Iterator<Item = (Timestamp, Payload)> + '_ {
    lines.lines().filter_map(|line| {
        let envelope: Envelope = serde_json::from_str(line).ok()?;
        (!envelope.id.trim().is_empty()).then_some(())?;
        let at = envelope.timestamp.parse::<Timestamp>().ok()?;
        Some((at, envelope.payload))
    })
}

fn fold(lines: &str, created_at: Timestamp, metadata_status: Option<&str>) -> FoldedSession {
    let mut folded = FoldedSession::new(created_at, metadata_status);
    for (at, payload) in parse_records(lines) {
        folded.apply(at, payload);
    }
    folded
}

#[cfg(test)]
pub(super) fn fold_for_test(
    lines: &str,
) -> (
    AgentStatus,
    TurnPhase,
    Option<String>,
    Option<f64>,
    Option<Timestamp>,
) {
    let folded = fold(lines, Timestamp::UNIX_EPOCH, Some("idle"));
    let (status, phase) = folded.turn.observation();
    let waiting_since = folded.waiting.as_ref().map(|waiting| waiting.since);
    (
        status,
        phase,
        folded.waiting.and_then(|waiting| waiting.detail),
        folded.context_pct,
        waiting_since,
    )
}

fn normalized(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}
