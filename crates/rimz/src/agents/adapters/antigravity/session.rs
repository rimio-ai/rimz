//! Validated Antigravity CLI local-session discovery and transcript projection.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use jiff::Timestamp;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use url::Url;

use crate::agents::lifecycle::TurnPhase;
#[cfg(test)]
use crate::agents::local_session_cache::ValueRefreshKind;
use crate::agents::local_session_cache::{
    IncrementalCatalog, ProviderPathStamp, StableValueCache, StampedPaths, full_scan_due,
    normalized_workspace_inputs, read_dir,
};
use crate::agents::session::PaneSessionDemand;
use crate::agents::{
    AgentStatus, BackgroundShell, LocalSessionObservation, LocalSessionProjection,
    LocalSessionState, SpawnedSubagent, TranscriptMessage, TranscriptRole, non_empty_trimmed,
    read_transcript_tail, read_transcript_tail_with_status, sanitize_user_prompt,
};
use crate::ids::{AgentKind, AgentSessionId};

/// The standalone account's data directory in a login's environment. RimZ reads it; agy does not.
pub(super) const HOME_ENV: &str = "RIMZ_ANTIGRAVITY_HOME";
/// The shared account's own directory in a login's environment, holding only
/// its login files while history and settings live in the default directory.
pub(super) const LOGIN_HOME_ENV: &str = "RIMZ_ANTIGRAVITY_LOGIN_HOME";
pub(super) const BRAIN_DIR: &str = "brain";
pub(super) const GENERATED_DIR: &str = ".system_generated";
pub(super) const LOGS_DIR: &str = "logs";
const LOGS_REL_PATH: &str = ".system_generated/logs";
pub(super) const FULL_TRANSCRIPT: &str = "transcript_full.jsonl";
pub(super) const SOURCE_MODEL: &str = "MODEL";
pub(super) const SOURCE_SYSTEM: &str = "SYSTEM";
pub(super) const TYPE_PLANNER_RESPONSE: &str = "PLANNER_RESPONSE";
pub(super) const TYPE_CHECKPOINT: &str = "CHECKPOINT";
pub(super) const TYPE_GENERIC: &str = "GENERIC";
pub(super) const MAX_DISCOVERED_SESSIONS: usize = 512;
const STEP_KEY_MARKER: &str = ":step:";
const TRANSCRIPT_BASENAMES: [&str; 2] = [FULL_TRANSCRIPT, "transcript.jsonl"];

#[derive(Deserialize)]
struct StepRow {
    step_index: u64,
    source: String,
    #[serde(rename = "type")]
    record_type: String,
    status: String,
    #[serde(default, deserialize_with = "deserialize_tool_call_count")]
    tool_calls: usize,
}

#[derive(Deserialize)]
struct TranscriptRecord {
    step_index: u64,
    source: String,
    #[serde(rename = "type")]
    record_type: String,
    status: String,
    created_at: String,
    content: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tool_calls")]
    tool_calls: Vec<ToolCall>,
}

#[derive(Deserialize)]
struct ToolCall {
    name: String,
    #[serde(default)]
    args: ToolCallArgs,
}

#[derive(Default, Deserialize)]
struct ToolCallArgs {
    #[serde(default, deserialize_with = "deserialize_questions")]
    questions: Vec<ToolQuestion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CorrelatedSubagent {
    pub type_name: String,
    pub role: String,
    pub prompt: String,
}

#[derive(Deserialize)]
struct CorrelationRecord {
    step_index: u64,
    source: String,
    #[serde(rename = "type")]
    record_type: String,
    status: String,
    error: Option<String>,
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<Value>,
}

struct PendingSubagentCall {
    step_index: u64,
    specs: Vec<InvokeSubagentSpec>,
}

#[derive(Deserialize)]
struct InvokeSubagentCall {
    args: InvokeSubagentArgs,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum InvokeSubagentArgs {
    Batched {
        #[serde(rename = "Subagents")]
        subagents: Vec<InvokeSubagentSpec>,
    },
    Flat(InvokeSubagentSpec),
}

impl InvokeSubagentArgs {
    fn into_specs(self) -> Vec<InvokeSubagentSpec> {
        match self {
            Self::Batched { subagents } => subagents,
            Self::Flat(spec) => vec![spec],
        }
    }
}

#[derive(Clone, Deserialize)]
struct InvokeSubagentSpec {
    #[serde(rename = "Prompt")]
    prompt: String,
    #[serde(rename = "Role")]
    role: String,
    #[serde(rename = "TypeName")]
    type_name: String,
    #[serde(rename = "Workspace")]
    workspace: Option<String>,
}

#[derive(Deserialize)]
struct InvokeSubagentResult {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(rename = "logAbsoluteUri")]
    log_absolute_uri: String,
    #[serde(rename = "workspaceUris")]
    workspace_uris: Option<Vec<String>>,
}

struct ValidatedSubagent {
    spec: InvokeSubagentSpec,
    result: InvokeSubagentResult,
    expected_workspace: PathBuf,
    finished: bool,
}

#[derive(Deserialize)]
struct ToolQuestion {
    question: String,
}

#[derive(Clone)]
struct FoldedSession {
    first_event_at: Option<Timestamp>,
    last_activity: Option<Timestamp>,
    status: AgentStatus,
    phase: TurnPhase,
    latest_prompt: Option<String>,
    native_prompt_detail: Option<String>,
    waiting_since: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiscoveryKey {
    home: PathBuf,
    workspaces: Vec<PathBuf>,
}

#[derive(Clone)]
struct ConversationCandidate {
    id: String,
    session_dir: PathBuf,
    generated_dir: PathBuf,
    logs_dir: PathBuf,
    preferred: PathBuf,
    fallback: PathBuf,
}

impl ConversationCandidate {
    fn from_id(home: &Path, id: String) -> Self {
        let session_dir = home.join(BRAIN_DIR).join(&id);
        let generated_dir = session_dir.join(GENERATED_DIR);
        let logs_dir = generated_dir.join(LOGS_DIR);
        Self {
            id,
            session_dir,
            generated_dir,
            preferred: logs_dir.join(TRANSCRIPT_BASENAMES[0]),
            fallback: logs_dir.join(TRANSCRIPT_BASENAMES[1]),
            logs_dir,
        }
    }

    fn dependencies(&self) -> Vec<PathBuf> {
        vec![
            self.session_dir.clone(),
            self.generated_dir.clone(),
            self.logs_dir.clone(),
            self.preferred.clone(),
            self.fallback.clone(),
        ]
    }

    fn selected_path(&self, stamps: &StampedPaths) -> Option<PathBuf> {
        stamps
            .iter()
            .find(|(path, stamp)| *path == self.preferred && stamp.is_file())
            .or_else(|| {
                stamps
                    .iter()
                    .find(|(path, stamp)| *path == self.fallback && stamp.is_file())
            })
            .map(|(path, _)| path.to_path_buf())
    }
}

#[derive(Clone)]
struct DiscoveredConversation {
    session_id: String,
    transcript_path: PathBuf,
    created_at: Timestamp,
    first_event_at: Option<Timestamp>,
    last_activity: Timestamp,
    projection: LocalSessionProjection,
}

#[derive(Default)]
struct AntigravityDiscoverySnapshot {
    catalog: IncrementalCatalog<DiscoveryKey, ConversationCandidate>,
    conversations: StableValueCache<String, Option<DiscoveredConversation>>,
    index: StableValueCache<(), BTreeMap<PathBuf, String>>,
    #[cfg(test)]
    work: DiscoveryWork,
}

#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct DiscoveryWork {
    full_scans: usize,
    index_parses: usize,
    tail_folds: usize,
}

#[derive(Default)]
struct AntigravityPaneDiscovery {
    conversations: StableValueCache<String, Option<Arc<DiscoveredConversation>>>,
    index: StableValueCache<(), Arc<BTreeMap<PathBuf, String>>>,
    last_backstop: Option<Instant>,
}

thread_local! {
    static DISCOVERY: RefCell<AntigravityDiscoverySnapshot> =
        RefCell::new(AntigravityDiscoverySnapshot::default());
    static PANE_DISCOVERY: RefCell<HashMap<PathBuf, (Instant, AntigravityPaneDiscovery)>> =
        RefCell::new(HashMap::new());
}

#[cfg(test)]
pub(super) struct DiscoveryCacheHarness(AntigravityDiscoverySnapshot);

#[cfg(test)]
impl DiscoveryCacheHarness {
    pub(super) fn new() -> Self {
        Self(AntigravityDiscoverySnapshot::default())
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

    pub(super) fn work(&self) -> (usize, usize, usize) {
        (
            self.0.work.full_scans,
            self.0.work.index_parses,
            self.0.work.tail_folds,
        )
    }
}

/// Every validated conversation directory under the CLI's `brain` store, with
/// its preferred and fallback transcript paths resolved.
fn enumerate_conversations(home: &Path, topology: &mut StampedPaths) -> Vec<ConversationCandidate> {
    let brain = home.join(BRAIN_DIR);
    topology.record_exact(brain.clone());
    let readable = topology
        .iter()
        .find(|(path, _)| *path == brain)
        .is_some_and(|(_, stamp)| stamp.is_dir());
    if !readable {
        return Vec::new();
    }
    let Ok(entries) = read_dir(&brain) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_dir()))
        .filter_map(|entry| {
            let id = entry.file_name().into_string().ok()?;
            if !valid_conversation_id(&id) {
                return None;
            }
            Some(ConversationCandidate::from_id(home, id))
        })
        .collect()
}

#[cfg(test)]
pub(super) struct PaneDiscoveryCacheHarness(AntigravityPaneDiscovery);

#[cfg(test)]
impl PaneDiscoveryCacheHarness {
    pub(super) fn new() -> Self {
        Self(AntigravityPaneDiscovery::default())
    }

    pub(super) fn refresh(
        &mut self,
        home: &Path,
        demand: &[PaneSessionDemand],
        now: Instant,
    ) -> Vec<LocalSessionObservation> {
        self.0.refresh(home, demand, now)
    }
}

pub(super) fn discover_panes(
    demand: &[PaneSessionDemand],
    login_env: &BTreeMap<String, String>,
) -> Vec<LocalSessionObservation> {
    if demand.is_empty() {
        return Vec::new();
    }
    let Some(home) = login_home(login_env) else {
        return Vec::new();
    };
    let now = Instant::now();
    PANE_DISCOVERY.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|_, (last_used, _)| !full_scan_due(Some(*last_used), now));
        let (last_used, snapshot) = cache
            .entry(home.clone())
            .or_insert_with(|| (now, AntigravityPaneDiscovery::default()));
        *last_used = now;
        snapshot.refresh(&home, demand, now)
    })
}

impl AntigravityPaneDiscovery {
    fn refresh(
        &mut self,
        home: &Path,
        demands: &[PaneSessionDemand],
        now: Instant,
    ) -> Vec<LocalSessionObservation> {
        let brain_stamp = ProviderPathStamp::read(&home.join(BRAIN_DIR));
        if !brain_stamp.is_dir() {
            self.conversations.retain(|_| false);
            self.last_backstop = None;
            return Vec::new();
        }

        let forced = full_scan_due(self.last_backstop, now);
        let index = self.refresh_index(home, forced);
        let mut checked = HashMap::<String, Option<Arc<DiscoveredConversation>>>::new();
        let mut seen = HashSet::<(PathBuf, AgentSessionId)>::new();
        let mut observations = Vec::new();

        for demand in demands {
            let workspace = &demand.workspace;
            let current = index
                .get(workspace)
                .filter(|id| valid_conversation_id(id))
                .map(String::as_str);

            let mut workspace_observations = Vec::new();
            for session in demand
                .panes
                .iter()
                .flat_map(|pane| pane.own.iter().chain(&pane.named))
                .chain(&demand.recorded)
            {
                let Some(conversation) =
                    self.check_conversation(home, session.id.as_str(), forced, &mut checked)
                else {
                    continue;
                };
                if seen.insert((workspace.clone(), session.id.clone())) {
                    workspace_observations.push(materialize(&conversation, workspace, current));
                }
            }

            if let Some(since) =
                demand.fresh_window(|id| seen.contains(&(workspace.clone(), id.clone())))
                && let Some(current_id) = current
                && let Some(conversation) =
                    self.check_conversation(home, current_id, forced, &mut checked)
                && conversation.created_at >= since
            {
                let session_id = AgentSessionId::from(conversation.session_id.clone());
                if seen.insert((workspace.clone(), session_id)) {
                    workspace_observations.push(materialize(
                        &conversation,
                        workspace,
                        Some(current_id),
                    ));
                }
            }

            workspace_observations.sort_by(|left, right| {
                left.created_at
                    .cmp(&right.created_at)
                    .then_with(|| left.session_id.cmp(&right.session_id))
            });
            observations.extend(workspace_observations);
        }

        if forced {
            self.conversations.retain(|id| checked.contains_key(id));
            self.last_backstop = Some(now);
        }

        observations
    }

    fn check_conversation(
        &mut self,
        home: &Path,
        id: &str,
        forced: bool,
        checked: &mut HashMap<String, Option<Arc<DiscoveredConversation>>>,
    ) -> Option<Arc<DiscoveredConversation>> {
        if !valid_conversation_id(id) {
            return None;
        }
        if let Some(found) = checked.get(id) {
            return found.clone();
        }
        let candidate = ConversationCandidate::from_id(home, id.to_owned());
        let dependencies = StampedPaths::exact(candidate.dependencies());
        let result = self.conversations.refresh(
            candidate.id.clone(),
            dependencies,
            forced,
            |dependencies| {
                candidate
                    .selected_path(dependencies)
                    .as_deref()
                    .and_then(|path| discover_conversation(home, path, &candidate.id))
                    .map(Arc::new)
            },
        );
        let found = result.into_current().flatten();
        checked.insert(candidate.id, found.clone());
        found
    }

    fn refresh_index(&mut self, home: &Path, forced: bool) -> Arc<BTreeMap<PathBuf, String>> {
        let path = home.join("cache/last_conversations.json");
        let result = self.index.refresh(
            (),
            StampedPaths::exact([path.clone()]),
            forced,
            |dependencies| Arc::new(read_last_conversations(&path, dependencies)),
        );
        result.into_current().unwrap_or_default()
    }
}

fn read_last_conversations(path: &Path, dependencies: &StampedPaths) -> BTreeMap<PathBuf, String> {
    if dependencies
        .iter()
        .next()
        .is_some_and(|(_, stamp)| stamp.is_file())
    {
        fs::read(path)
            .ok()
            .and_then(|body| serde_json::from_slice::<BTreeMap<PathBuf, String>>(&body).ok())
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    }
}

pub(super) fn discover(
    workspaces: &[&Path],
    login_env: &BTreeMap<String, String>,
) -> Vec<LocalSessionObservation> {
    let Some(home) = login_home(login_env) else {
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

impl AntigravityDiscoverySnapshot {
    fn refresh(&mut self, key: DiscoveryKey, now: Instant) -> Vec<LocalSessionObservation> {
        let forced = self.catalog.refresh(key.clone(), now, |topology| {
            enumerate_conversations(&key.home, topology)
        });
        #[cfg(test)]
        if forced {
            self.work.full_scans += 1;
        }

        let selected = self.select_candidates();
        let conversations = selected
            .into_iter()
            .filter_map(|(candidate, dependencies, _)| {
                self.refresh_conversation(&key.home, candidate, dependencies, forced)
            })
            .collect::<Vec<_>>();
        let index = self.refresh_index(&key.home, forced);

        let catalog_ids = self
            .catalog
            .entries()
            .iter()
            .map(|candidate| candidate.id.clone())
            .collect::<std::collections::HashSet<_>>();
        self.conversations.retain(|id| catalog_ids.contains(id));

        let mut observations = Vec::new();
        for workspace in &key.workspaces {
            let current = index
                .get(workspace)
                .filter(|id| valid_conversation_id(id))
                .map(String::as_str);
            let mut workspace_observations = conversations
                .iter()
                .map(|conversation| materialize(conversation, workspace, current))
                .collect::<Vec<_>>();
            workspace_observations.sort_by(|left, right| {
                left.created_at
                    .cmp(&right.created_at)
                    .then(left.session_id.cmp(&right.session_id))
            });
            observations.extend(workspace_observations);
        }
        observations
    }

    /// The freshest readable conversations, newest first and capped, each paired
    /// with the stamps its selection was proved against.
    fn select_candidates(&self) -> Vec<(ConversationCandidate, StampedPaths, Option<SystemTime>)> {
        let mut selected = self
            .catalog
            .entries()
            .iter()
            .cloned()
            .filter_map(|candidate| {
                let dependencies = StampedPaths::exact(candidate.dependencies());
                let path = candidate.selected_path(&dependencies)?;
                let modified = dependencies
                    .iter()
                    .find(|(candidate, _)| *candidate == path)
                    .and_then(|(_, stamp)| stamp.modified);
                Some((candidate, dependencies, modified))
            })
            .collect::<Vec<_>>();
        selected.sort_by(|left, right| {
            right
                .2
                .cmp(&left.2)
                .then_with(|| left.0.id.cmp(&right.0.id))
        });
        selected.truncate(MAX_DISCOVERED_SESSIONS);
        selected
    }

    fn refresh_conversation(
        &mut self,
        home: &Path,
        candidate: ConversationCandidate,
        dependencies: StampedPaths,
        forced: bool,
    ) -> Option<DiscoveredConversation> {
        let id = candidate.id.clone();
        let result = self
            .conversations
            .refresh(id, dependencies, forced, |dependencies| {
                candidate
                    .selected_path(dependencies)
                    .as_deref()
                    .and_then(|path| discover_conversation(home, path, &candidate.id))
            });
        #[cfg(test)]
        if result.kind() != ValueRefreshKind::Cached {
            self.work.tail_folds += 1;
        }
        result.into_current().flatten()
    }

    fn refresh_index(&mut self, home: &Path, forced: bool) -> BTreeMap<PathBuf, String> {
        let path = home.join("cache/last_conversations.json");
        let result = self.index.refresh(
            (),
            StampedPaths::exact([path.clone()]),
            forced,
            |dependencies| read_last_conversations(&path, dependencies),
        );
        #[cfg(test)]
        if result.kind() != ValueRefreshKind::Cached {
            self.work.index_parses += 1;
        }
        result.into_current().unwrap_or_default()
    }
}

fn discover_conversation(
    home: &Path,
    path: &Path,
    session_id: &str,
) -> Option<DiscoveredConversation> {
    valid_transcript_under(home, path, session_id).then_some(())?;
    let lines = read_transcript_tail(path)?;
    let folded = fold(&lines);
    let created_at = folded.first_event_at?;
    let last_activity = folded.last_activity?;
    Some(DiscoveredConversation {
        session_id: session_id.to_owned(),
        transcript_path: path.to_path_buf(),
        created_at,
        first_event_at: Some(created_at),
        last_activity,
        projection: LocalSessionProjection::Lifecycle(Box::new(LocalSessionState {
            status: folded.status,
            phase: folded.phase,
            latest_prompt: folded.latest_prompt,
            native_prompt_detail: folded.native_prompt_detail,
            waiting_since: folded.waiting_since,
            usage: None,
        })),
    })
}

fn materialize(
    conversation: &DiscoveredConversation,
    workspace: &Path,
    current_session_id: Option<&str>,
) -> LocalSessionObservation {
    LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("antigravity"),
        session_id: AgentSessionId::from(conversation.session_id.clone()),
        workspace: workspace.to_path_buf(),
        transcript_path: conversation.transcript_path.clone(),
        created_at: conversation.created_at,
        fresh_binding_at: (current_session_id == Some(conversation.session_id.as_str()))
            .then_some(conversation.created_at),
        first_event_at: conversation.first_event_at,
        last_activity: conversation.last_activity,
        projection: conversation.projection.clone(),
    }
}

#[cfg(test)]
pub(super) fn discover_under(home: &Path, workspace: &Path) -> Vec<LocalSessionObservation> {
    AntigravityDiscoverySnapshot::default().refresh(
        DiscoveryKey {
            home: home.to_path_buf(),
            workspaces: normalized_workspace_inputs(&[workspace]),
        },
        Instant::now(),
    )
}

pub(super) fn messages(lines: &str) -> Vec<TranscriptMessage> {
    parse_records(lines)
        .filter_map(|record| {
            (record.status == "DONE").then_some(())?;
            let role = visible_role(&record)?;
            let content = record.content.as_deref()?;
            let text = match role {
                TranscriptRole::User => match user_row_prompt(Some(content))? {
                    UserRowPrompt::CompactOnly => return None,
                    UserRowPrompt::Prompt(text) => text,
                },
                TranscriptRole::Steering => normalize_user_content(Some(content))?,
                TranscriptRole::Assistant => non_empty_trimmed(content)?,
            };
            Some(TranscriptMessage {
                role,
                at: record.created_at.parse::<Timestamp>().ok(),
                text,
            })
        })
        .collect()
}

pub(super) fn last_assistant_message_under(
    home: &Path,
    path: &Path,
    session_id: &str,
) -> Option<String> {
    valid_transcript_under(home, path, session_id).then_some(())?;
    last_assistant_message(path)
}

pub(super) fn last_assistant_message(path: &Path) -> Option<String> {
    let tail = read_transcript_tail(path)?;
    let (answer, has_turn_start) = newest_assistant(&tail);
    if has_turn_start || answer.is_some() {
        return answer;
    }
    newest_assistant(&fs::read_to_string(path).ok()?).0
}

fn newest_assistant(lines: &str) -> (Option<String>, bool) {
    let mut answer = None;
    let mut has_turn_start = false;
    for record in parse_records(lines) {
        if is_turn_start(&record) {
            // A bare `/compact` compacts the conversation without starting a new turn.
            if !matches!(
                user_row_prompt(record.content.as_deref()),
                Some(UserRowPrompt::CompactOnly)
            ) {
                answer = None;
                has_turn_start = true;
            }
        } else if record.status == "DONE"
            && visible_role(&record) == Some(TranscriptRole::Assistant)
            && let Some(text) = record.content.as_deref().and_then(non_empty_trimmed)
        {
            answer = Some(text);
        }
    }
    (answer, has_turn_start)
}

pub(super) fn transcript_for_session(
    session_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    valid_conversation_id(session_id).then_some(())?;
    let home = login_home(login_env)?;
    transcript_for_session_under(&home, session_id)
}

pub(super) fn permission_ask_key(conversation_id: &str, step_index: u64) -> String {
    format!("{conversation_id}{STEP_KEY_MARKER}{step_index}")
}

fn parse_permission_ask_key(native_key: &str) -> Option<(&str, u64)> {
    let (conversation_id, step) = native_key.rsplit_once(STEP_KEY_MARKER)?;
    Some((conversation_id, step.parse().ok()?))
}

pub(super) fn pending_permission_ask_key(
    session_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<String> {
    let step = read_step_rows_tail_or_full(session_id, login_env, classify_pending_step)??;
    Some(permission_ask_key(session_id, step))
}

pub(super) fn tool_call_resolved(native_key: &str, login_env: &BTreeMap<String, String>) -> bool {
    let Some((conversation_id, keyed_step)) = parse_permission_ask_key(native_key) else {
        return false;
    };
    read_step_rows_tail_or_full(conversation_id, login_env, |rows, whole_file| {
        classify_step_resolved(rows, whole_file, keyed_step)
    })
    .unwrap_or(false)
}

fn read_step_rows_tail_or_full<T>(
    session_id: &str,
    login_env: &BTreeMap<String, String>,
    classify: impl Fn(&[StepRow], bool) -> Option<T>,
) -> Option<T> {
    let path = transcript_for_session(session_id, login_env)?;
    let tail = read_transcript_tail_with_status(&path)?;
    if tail.torn_suffix {
        return None;
    }
    let tail_rows = parse_step_rows(&tail.text);
    if let Some(result) = classify(&tail_rows, tail.whole_file) {
        return Some(result);
    }
    if tail.whole_file {
        return None;
    }
    let full = fs::read_to_string(&path).ok()?;
    classify(&parse_step_rows(&full), true)
}

fn parse_step_rows(lines: &str) -> Vec<StepRow> {
    lines
        .lines()
        .filter_map(|line| serde_json::from_str::<StepRow>(line).ok())
        .collect()
}

fn is_done_planner_row(row: &StepRow) -> bool {
    row.source == SOURCE_MODEL && row.record_type == TYPE_PLANNER_RESPONSE && row.status == "DONE"
}

fn invalidates_pending_ask(row: &StepRow) -> bool {
    matches!(row.record_type.as_str(), "USER_INPUT" | TYPE_CHECKPOINT)
}

fn issues_step(row: &StepRow, keyed_step: u64) -> bool {
    is_done_planner_row(row)
        && row.tool_calls > 0
        && row.step_index.checked_add(1).is_some_and(|first| {
            keyed_step >= first && (keyed_step - first) < row.tool_calls as u64
        })
}

fn classify_pending_step(rows: &[StepRow], whole_file: bool) -> Option<Option<u64>> {
    let Some(pos) = rows.iter().rposition(is_done_planner_row) else {
        return whole_file.then_some(None);
    };
    let planner = &rows[pos];
    let after = &rows[pos + 1..];
    if planner.tool_calls == 0 || after.iter().any(invalidates_pending_ask) {
        return Some(None);
    }
    let Some(first_step) = planner.step_index.checked_add(1) else {
        return Some(None);
    };
    let pending = (0..planner.tool_calls as u64).find_map(|offset| {
        let step = first_step.checked_add(offset)?;
        (!after.iter().any(|row| row.step_index == step)).then_some(step)
    });
    Some(pending)
}

fn classify_step_resolved(rows: &[StepRow], whole_file: bool, keyed_step: u64) -> Option<bool> {
    if let Some(pos) = rows.iter().rposition(|row| issues_step(row, keyed_step)) {
        let after = &rows[pos + 1..];
        return Some(
            after
                .iter()
                .any(|row| row.step_index == keyed_step || is_done_planner_row(row)),
        );
    }
    if whole_file {
        return Some(false);
    }
    rows.iter().any(is_done_planner_row).then_some(true)
}

/// Which user rows of a transcript a lifecycle frame reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromptRead {
    /// The newest: an `invocationNum: 0` opener whose payload carries no `initialNumSteps`.
    Newest,
    /// Those that opened the invocation which began with this many steps.
    OpenedBelow(u64),
    /// Those the invocation which began with this many steps took in while it ran (a steer, an
    /// in-turn compaction close, or a prompt queued behind a bare `/compact`).
    TakenInFrom(u64),
}

/// What a transcript read found for a frame's prompt.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PromptEvidence {
    Prompt(String),
    /// User rows starting at `initialNumSteps` right after a `SYSTEM` / `CHECKPOINT` row that
    /// closed a bare `/compact`: queued behind that standalone compaction, so they open a turn
    /// rather than steering one.
    QueuedBehindCompact(String),
    /// Step `initialNumSteps - 1` is a bare `/compact` user row: the opener starts a compaction.
    Compact,
    /// The invocation range held a `SYSTEM` / `CHECKPOINT` row, closing an in-turn or
    /// automatic compaction and optionally carrying prompts taken in with it (compact prefix
    /// stripped).
    CompactionEnded {
        prompt: Option<String>,
    },
    /// The rows the read needs were read and hold no user row.
    NoPrompt,
    /// The transcript, or the rows the read needs, could not be read.
    Unread,
}

impl From<Option<String>> for PromptEvidence {
    fn from(prompt: Option<String>) -> Self {
        prompt.map_or(Self::Unread, Self::Prompt)
    }
}

pub(super) fn read_prompt_under(
    home: &Path,
    path: &Path,
    session_id: &str,
    read: PromptRead,
) -> PromptEvidence {
    match read {
        PromptRead::Newest => latest_prompt_under(home, path, session_id).into(),
        PromptRead::OpenedBelow(bound) => prompt_opened_under(home, path, session_id, bound),
        PromptRead::TakenInFrom(step) => taken_in_under(home, path, session_id, step),
    }
}

pub(super) fn latest_prompt_under(home: &Path, path: &Path, session_id: &str) -> Option<String> {
    valid_transcript_under(home, path, session_id).then_some(())?;
    let lines = read_transcript_tail(path)?;
    fold(&lines).latest_prompt
}

fn read_prompt_tail_or_full(
    home: &Path,
    path: &Path,
    session_id: &str,
    whole_file_miss: PromptEvidence,
    classify: impl Fn(&str, bool) -> Option<PromptEvidence>,
) -> PromptEvidence {
    if !valid_transcript_under(home, path, session_id) {
        return PromptEvidence::Unread;
    }
    let Some(tail) = read_transcript_tail_with_status(path) else {
        return PromptEvidence::Unread;
    };
    if let Some(evidence) = classify(&tail.text, tail.whole_file) {
        return evidence;
    }
    if tail.whole_file {
        return whole_file_miss;
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|lines| classify(&lines, true))
        .unwrap_or(PromptEvidence::Unread)
}

/// The newest user row after the newest answer below `bound`, the `initialNumSteps` of an
/// `invocationNum: 0` opener. A fresh prompt and a message drained at a turn's end sit just below
/// the bound when the opener fires, while a continuation (a background command's or a subagent's
/// result) has the answer that parked the turn there and its result at the bound (agy 1.5.15).
/// Only rows below the bound count, and the whole file is read when the tail does not reach back
/// over the interval, so a frame applied late reads what one applied on time does.
fn prompt_opened_under(home: &Path, path: &Path, session_id: &str, bound: u64) -> PromptEvidence {
    if bound == 0 {
        return PromptEvidence::Unread;
    }
    read_prompt_tail_or_full(
        home,
        path,
        session_id,
        PromptEvidence::Unread,
        |lines, whole| prompt_opened_in(lines, bound, whole),
    )
}

/// The opener's evidence when `lines` cover its interval, from the answer, checkpoint, or
/// `/compact` row that ends the previous execution (or the file's first row, when `lines` start
/// there) through step `bound - 1`; `None` when they do not. A bare `/compact` at `bound - 1`
/// classifies the opener as a compaction.
fn prompt_opened_in(lines: &str, bound: u64, from_file_start: bool) -> Option<PromptEvidence> {
    let mut interval_started = from_file_start;
    let mut read_last = false;
    let mut opener = None;
    let mut compact_at_bound = false;
    for record in parse_records(lines).filter(|record| record.step_index < bound) {
        let at_bound = record.step_index + 1 == bound;
        read_last |= at_bound;
        let prompt = is_turn_start(&record).then(|| user_row_prompt(record.content.as_deref()));
        let is_compact = matches!(prompt, Some(Some(UserRowPrompt::CompactOnly)));
        if at_bound {
            compact_at_bound = is_compact;
        }
        if is_compact
            || matches!(
                record.record_type.as_str(),
                TYPE_PLANNER_RESPONSE | TYPE_CHECKPOINT
            )
        {
            interval_started = true;
            opener = None;
        } else if let Some(user) = prompt {
            opener = Some(match user {
                Some(UserRowPrompt::Prompt(text)) => Some(text),
                Some(UserRowPrompt::CompactOnly) | None => None,
            });
        }
    }
    if compact_at_bound {
        return Some(PromptEvidence::Compact);
    }
    match opener {
        Some(prompt) if read_last => Some(prompt.into()),
        None if read_last && interval_started => Some(PromptEvidence::NoPrompt),
        _ => None,
    }
}

/// Inspect the invocation range starting at `from_step`, falling back to the whole transcript
/// when the tail does not reach the rows the classification needs. The range ends at the first of
/// the invocation's own `PLANNER_RESPONSE`, a `SYSTEM` / `CHECKPOINT` row, or a bare `/compact`
/// row (bracketed by its own opener and `Stop`), and rows past that end are not reported. A
/// `CHECKPOINT` end reports an automatic compaction close carrying any stripped user prompts read
/// before it. When the first joined user row sits at `from_step` right after a `SYSTEM` /
/// `CHECKPOINT` closing a bare `/compact`, the read reports `QueuedBehindCompact` so the hook
/// emits a `TurnStarted` edge instead of a state snapshot.
fn taken_in_under(home: &Path, path: &Path, session_id: &str, from_step: u64) -> PromptEvidence {
    read_prompt_tail_or_full(
        home,
        path,
        session_id,
        PromptEvidence::NoPrompt,
        |lines, whole| taken_in_in(lines, from_step, whole),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BeforeCheckpoint {
    Unknown,
    BareCompact,
    Other,
}

fn taken_in_in(lines: &str, from_step: u64, from_file_start: bool) -> Option<PromptEvidence> {
    let mut records = parse_records(lines).peekable();
    let first_step = records.peek().map(|record| record.step_index);
    if !from_file_start && first_step.is_none_or(|step| step > from_step) {
        return None;
    }
    let mut before_checkpoint = BeforeCheckpoint::Unknown;
    let mut checkpoint_before_bound = false;
    let mut saw_checkpoint = false;
    let mut first_prompt_step = None;
    let mut prompts = Vec::new();
    for record in records {
        if record.step_index < from_step {
            if record.step_index + 1 == from_step {
                checkpoint_before_bound =
                    record.source == SOURCE_SYSTEM && record.record_type == TYPE_CHECKPOINT;
            } else if is_turn_start(&record) {
                before_checkpoint = if matches!(
                    user_row_prompt(record.content.as_deref()),
                    Some(UserRowPrompt::CompactOnly)
                ) {
                    BeforeCheckpoint::BareCompact
                } else {
                    BeforeCheckpoint::Other
                };
            } else if !(matches!(record.source.as_str(), SOURCE_SYSTEM | "SYSTEM_SDK")
                && record.record_type == "SYSTEM_MESSAGE")
            {
                before_checkpoint = BeforeCheckpoint::Other;
            }
            continue;
        }
        if record.record_type == TYPE_PLANNER_RESPONSE {
            break;
        }
        if record.source == SOURCE_SYSTEM && record.record_type == TYPE_CHECKPOINT {
            saw_checkpoint = true;
            break;
        }
        if is_turn_start(&record) {
            match user_row_prompt(record.content.as_deref()) {
                Some(UserRowPrompt::CompactOnly) => break,
                Some(UserRowPrompt::Prompt(text)) => {
                    first_prompt_step.get_or_insert(record.step_index);
                    prompts.push(text);
                }
                None => {}
            }
        }
    }
    let prompt = (!prompts.is_empty()).then(|| prompts.join("\n\n"));
    if saw_checkpoint {
        return Some(PromptEvidence::CompactionEnded { prompt });
    }
    let Some(prompt) = prompt else {
        return Some(PromptEvidence::NoPrompt);
    };
    if first_prompt_step == Some(from_step) && from_step > 0 {
        if !from_file_start
            && (first_step.is_none_or(|step| step >= from_step)
                || (checkpoint_before_bound && before_checkpoint == BeforeCheckpoint::Unknown))
        {
            return None;
        }
        if checkpoint_before_bound && before_checkpoint == BeforeCheckpoint::BareCompact {
            return Some(PromptEvidence::QueuedBehindCompact(prompt));
        }
    }
    Some(PromptEvidence::Prompt(prompt))
}

pub(super) fn correlate_subagent(
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
    child_id: &str,
    child_workspace: &Path,
    login_env: &BTreeMap<String, String>,
) -> Option<CorrelatedSubagent> {
    let home = login_home(login_env)?;
    let view = view_home(login_env).unwrap_or_else(|| home.clone());
    correlate_subagent_in(
        &home,
        &view,
        parent_transcript,
        parent_id,
        parent_workspace,
        child_id,
        child_workspace,
    )
}

pub(super) fn spawned_subagents(
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
    login_env: &BTreeMap<String, String>,
) -> Vec<SpawnedSubagent> {
    let Some(home) = login_home(login_env) else {
        return Vec::new();
    };
    let view = view_home(login_env).unwrap_or_else(|| home.clone());
    spawned_subagents_in(&home, &view, parent_transcript, parent_id, parent_workspace)
}

#[cfg(test)]
pub(super) fn correlate_subagent_under(
    home: &Path,
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
    child_id: &str,
    child_workspace: &Path,
) -> Option<CorrelatedSubagent> {
    correlate_subagent_in(
        home,
        home,
        parent_transcript,
        parent_id,
        parent_workspace,
        child_id,
        child_workspace,
    )
}

/// `view` is where the agent saw `home`: its transcript names child logs under that path.
fn correlate_subagent_in(
    home: &Path,
    view: &Path,
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
    child_id: &str,
    child_workspace: &Path,
) -> Option<CorrelatedSubagent> {
    valid_conversation_id(child_id).then_some(())?;
    let child_workspace = fs::canonicalize(child_workspace).ok()?;
    let mut matched =
        validated_subagents_in(home, view, parent_transcript, parent_id, parent_workspace)?
            .into_iter()
            .filter(|pair| {
                pair.result.conversation_id.trim() == child_id
                    && pair.expected_workspace == child_workspace
            })
            .map(|pair| CorrelatedSubagent {
                type_name: pair.spec.type_name.trim().to_owned(),
                role: pair.spec.role.trim().to_owned(),
                prompt: pair.spec.prompt.trim().to_owned(),
            });
    let first = matched.next()?;
    matched.next().is_none().then_some(first)
}

#[cfg(test)]
pub(super) fn spawned_subagents_under(
    home: &Path,
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
) -> Vec<SpawnedSubagent> {
    spawned_subagents_in(home, home, parent_transcript, parent_id, parent_workspace)
}

fn spawned_subagents_in(
    home: &Path,
    view: &Path,
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
) -> Vec<SpawnedSubagent> {
    validated_subagents_in(home, view, parent_transcript, parent_id, parent_workspace)
        .unwrap_or_default()
        .into_iter()
        .map(|pair| SpawnedSubagent {
            child_agent_id: AgentSessionId::from(pair.result.conversation_id.trim()),
            agent_name: non_empty_trimmed(&pair.spec.type_name),
            role: non_empty_trimmed(&pair.spec.role),
            prompt: sanitize_user_prompt(Some(&pair.spec.prompt)),
            model: None,
            usage: Default::default(),
            finished: pair.finished,
            interrupted: false,
        })
        .collect()
}

fn validated_subagents_in(
    home: &Path,
    view: &Path,
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
) -> Option<Vec<ValidatedSubagent>> {
    valid_transcript_under(home, parent_transcript, parent_id).then_some(())?;
    let parent_workspace = fs::canonicalize(parent_workspace).ok()?;
    let tail = read_transcript_tail_with_status(parent_transcript)?;
    (!tail.torn_suffix).then_some(())?;

    let mut pending = std::collections::VecDeque::<PendingSubagentCall>::new();
    let mut seen_ids = std::collections::BTreeSet::<String>::new();
    let mut validated = Vec::new();
    for line in tail.text.lines().filter(|line| !line.trim().is_empty()) {
        let record = serde_json::from_str::<CorrelationRecord>(line).ok()?;
        if record.source == SOURCE_MODEL
            && record.record_type == TYPE_PLANNER_RESPONSE
            && record.status == "DONE"
        {
            for (offset, call) in record.tool_calls.into_iter().enumerate() {
                if call.get("name").and_then(Value::as_str) != Some("invoke_subagent") {
                    continue;
                }
                let call = serde_json::from_value::<InvokeSubagentCall>(call).ok()?;
                let specs = call.args.into_specs();
                validate_subagent_specs(&specs)?;
                let step_index = record
                    .step_index
                    .checked_add(1)?
                    .checked_add(offset as u64)?;
                pending.push_back(PendingSubagentCall { step_index, specs });
            }
            continue;
        }
        if record.source != SOURCE_MODEL {
            continue;
        }
        let (body, finished) = match record.record_type.as_str() {
            "INVOKE_SUBAGENT" => {
                (record.status == "DONE").then_some(())?;
                (record.content.as_deref()?, true)
            }
            TYPE_GENERIC => {
                if let Some(body) = record
                    .content
                    .as_deref()
                    .and_then(generic_subagent_ack_body)
                {
                    (record.status == "DONE").then_some(())?;
                    (body, false)
                } else {
                    if is_generic_step_error(&record)
                        && let Some(pos) = pending
                            .iter()
                            .position(|call| call.step_index == record.step_index)
                    {
                        pending.remove(pos);
                    }
                    continue;
                }
            }
            _ => continue,
        };
        let specs = pending.pop_front()?.specs;
        let results = parse_invoke_subagent_results(body, specs.len())?;
        for (spec, result) in specs.into_iter().zip(results) {
            let result_id = result.conversation_id.trim();
            if !valid_conversation_id(result_id) {
                continue;
            }
            seen_ids.insert(result_id.to_owned()).then_some(())?;
            let Some(log_path) = file_uri_path(&result.log_absolute_uri) else {
                continue;
            };
            let log_path = log_path
                .strip_prefix(view)
                .map_or_else(|_| log_path.clone(), |rest| home.join(rest));
            if !valid_transcript_under(home, &log_path, result_id) {
                continue;
            }
            let expected_workspace = match spec.workspace.as_deref().map(str::trim) {
                None | Some("inherit") => parent_workspace.clone(),
                Some(path) => {
                    let path = Path::new(path);
                    if !path.is_absolute() {
                        continue;
                    }
                    let Ok(path) = fs::canonicalize(path) else {
                        continue;
                    };
                    path
                }
            };
            if validate_result_workspaces(result.workspace_uris.as_deref(), &expected_workspace)
                .is_none()
            {
                continue;
            }
            validated.push(ValidatedSubagent {
                spec,
                result,
                expected_workspace,
                finished,
            });
        }
    }
    pending.is_empty().then_some(())?;
    Some(validated)
}

pub(super) fn resumed_session_id(cmdline: &str) -> Option<AgentSessionId> {
    let tokens = shlex::split(cmdline)?;
    let program = Path::new(tokens.first()?).file_name()?.to_str()?;
    if program != "agy" {
        return None;
    }
    let mut index = 1;
    while index < tokens.len() {
        let token = &tokens[index];
        if token == "--" || is_prompt_flag(token) {
            break;
        }
        let candidate = if let Some(id) = token
            .strip_prefix("--conversation=")
            .or_else(|| token.strip_prefix("--resume="))
            .or_else(|| token.strip_prefix("-r="))
        {
            Some(id)
        } else if matches!(token.as_str(), "--conversation" | "--resume" | "-r") {
            index += 1;
            tokens.get(index).map(String::as_str)
        } else {
            None
        };
        if let Some(id) = candidate {
            return valid_conversation_id(id).then(|| AgentSessionId::from(id));
        }
        index += 1;
    }
    None
}

fn is_prompt_flag(token: &str) -> bool {
    let flag = token.split_once('=').map_or(token, |(name, _)| name);
    matches!(
        flag,
        "-p" | "--print" | "--prompt" | "-i" | "--prompt-interactive"
    )
}

pub(super) fn valid_conversation_id(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty()
        && id.len() <= 256
        && id != "."
        && id != ".."
        && !id.starts_with('-')
        && !id
            .chars()
            .any(|ch| ch.is_control() || ch == '/' || ch == '\\')
}

#[cfg(test)]
pub(super) fn fixture_observation() -> LocalSessionObservation {
    let lines = include_str!("tests/fixtures/transcript_full.jsonl");
    let folded = fold(lines);
    let created_at = folded.first_event_at.unwrap();
    LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("antigravity"),
        session_id: AgentSessionId::from("11111111-1111-4111-8111-111111111111"),
        workspace: PathBuf::from("/workspace/project"),
        transcript_path: PathBuf::from("/provider/brain/11111111/transcript_full.jsonl"),
        created_at,
        fresh_binding_at: Some(created_at),
        first_event_at: Some(created_at),
        last_activity: folded.last_activity.unwrap(),
        projection: LocalSessionProjection::Lifecycle(Box::new(LocalSessionState {
            status: folded.status,
            phase: folded.phase,
            latest_prompt: folded.latest_prompt,
            native_prompt_detail: folded.native_prompt_detail,
            waiting_since: folded.waiting_since,
            usage: None,
        })),
    }
}

/// The CLI home of the login whose environment is `login_env`: the standalone account's directory
/// when set, else under that login's `HOME`.
pub(super) fn login_home(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    resolve_home(
        login_env.get(HOME_ENV).map(OsStr::new),
        login_env.get("HOME").map(OsStr::new),
    )
}

/// The directory holding this login's credential file: the account's own
/// directory as `account_mount` resolves it, else agy's own (or `LOGIN_HOME_ENV`
/// if `HOME` is absent).
pub(super) fn credential_home(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    account_mount(login_env)
        .map(|mount| mount.account().to_path_buf())
        .or_else(|| login_home(login_env))
        .or_else(|| {
            login_env
                .get(LOGIN_HOME_ENV)
                .filter(|home| !home.is_empty())
                .map(PathBuf::from)
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AccountMount {
    /// A standalone account whose whole directory is mounted over agy's.
    Directory { source: PathBuf, target: PathBuf },
    /// A shared account whose login files are mounted over agy's default directory.
    LoginFiles { account: PathBuf, target: PathBuf },
}

impl AccountMount {
    pub(super) fn account(&self) -> &Path {
        match self {
            Self::Directory { source, .. } => source,
            Self::LoginFiles { account, .. } => account,
        }
    }
}

/// How a named account mounts into agy's view, if `login_env` names one.
pub(super) fn account_mount(login_env: &BTreeMap<String, String>) -> Option<AccountMount> {
    if let Some((source, target)) = mounted_view(login_env) {
        return Some(AccountMount::Directory { source, target });
    }
    let account = login_env
        .get(LOGIN_HOME_ENV)
        .filter(|home| !home.is_empty())?;
    Some(AccountMount::LoginFiles {
        account: PathBuf::from(account),
        target: view_home(login_env)?,
    })
}

/// The path agy itself reads, whatever directory is mounted there.
pub(super) fn view_home(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    resolve_home(None, login_env.get("HOME").map(OsStr::new))
}

/// The account directory and the path it is mounted over, for a login with its own directory.
pub(super) fn mounted_view(login_env: &BTreeMap<String, String>) -> Option<(PathBuf, PathBuf)> {
    let source = login_env.get(HOME_ENV).filter(|home| !home.is_empty())?;
    Some((PathBuf::from(source), view_home(login_env)?))
}

/// `payload` with a `transcriptPath` agy reported from inside a mounted account rewritten to
/// the account directory: on the host, agy's own path names the `default` account.
pub(super) fn payload_on_host<'a>(
    payload: &'a Value,
    login_env: &BTreeMap<String, String>,
) -> Cow<'a, Value> {
    let host_path = mounted_view(login_env).and_then(|(source, target)| {
        let rest = Path::new(payload.get("transcriptPath")?.as_str()?)
            .strip_prefix(target)
            .ok()?
            .to_path_buf();
        Some(source.join(rest).display().to_string())
    });
    let Some(host_path) = host_path else {
        return Cow::Borrowed(payload);
    };
    let mut rewritten = payload.clone();
    rewritten["transcriptPath"] = Value::String(host_path);
    Cow::Owned(rewritten)
}

pub(super) fn resolve_home(override_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    override_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .map(|home| home.join(".gemini/antigravity-cli"))
        })
}

pub(super) fn transcript_for_session_under(home: &Path, session_id: &str) -> Option<PathBuf> {
    valid_conversation_id(session_id).then_some(())?;
    TRANSCRIPT_BASENAMES.iter().find_map(|basename| {
        let path = transcript_path(home, session_id, basename);
        valid_transcript_under(home, &path, session_id).then_some(path)
    })
}

fn transcript_path(home: &Path, session_id: &str, basename: &str) -> PathBuf {
    home.join(BRAIN_DIR)
        .join(session_id)
        .join(LOGS_REL_PATH)
        .join(basename)
}

pub(super) fn valid_transcript_under(home: &Path, path: &Path, session_id: &str) -> bool {
    if !valid_conversation_id(session_id) || !regular_file(path) {
        return false;
    }
    let brain = home.join(BRAIN_DIR);
    let session = brain.join(session_id);
    if !regular_dir(&brain) || !regular_dir(&session) {
        return false;
    }
    let Ok(canonical_brain) = fs::canonicalize(&brain) else {
        return false;
    };
    let Ok(canonical_session) = fs::canonicalize(&session) else {
        return false;
    };
    let Ok(canonical_path) = fs::canonicalize(path) else {
        return false;
    };
    canonical_session.parent() == Some(canonical_brain.as_path())
        && TRANSCRIPT_BASENAMES
            .iter()
            .any(|basename| canonical_path == canonical_session.join(LOGS_REL_PATH).join(basename))
}

/// Background commands the validated transcript shows still running at the time of a parked
/// `Stop`. Reads the whole file once lossily, since a long-running command's start row can
/// sit ahead of the 64 KiB tail after tool output grows the file.
pub(super) fn running_background_shells_under(
    home: &Path,
    path: &Path,
    session_id: &str,
    fallback_started_at: Timestamp,
) -> Option<Vec<BackgroundShell>> {
    valid_transcript_under(home, path, session_id).then_some(())?;
    let bytes = fs::read(path).ok()?;
    let lines = String::from_utf8_lossy(&bytes);
    let mut tasks = RunningTasks::default();
    for record in parse_records(&lines) {
        tasks.observe(&record);
    }
    Some(tasks.into_shells(fallback_started_at))
}

struct RunningTask {
    id: String,
    command: Option<String>,
    started_at: Option<Timestamp>,
}

#[derive(Default)]
struct RunningTasks {
    tasks: Vec<RunningTask>,
}

impl RunningTasks {
    fn observe(&mut self, record: &TranscriptRecord) -> bool {
        if let Some(task) = background_task_started(record) {
            self.tasks.retain(|running| running.id != task.id);
            self.tasks.push(task);
            return true;
        }
        if let Some(task_id) = background_task_finished(record) {
            self.tasks.retain(|running| running.id != task_id);
            return true;
        }
        if background_tasks_stopped_by_restart(record) {
            self.tasks.clear();
            return true;
        }
        false
    }

    fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    fn into_shells(self, fallback_started_at: Timestamp) -> Vec<BackgroundShell> {
        self.tasks
            .into_iter()
            .map(|task| BackgroundShell {
                id: task.id,
                command: task.command,
                description: None,
                started_at: task.started_at.unwrap_or(fallback_started_at),
            })
            .collect()
    }
}

fn fold(lines: &str) -> FoldedSession {
    let mut folded = FoldedSession {
        first_event_at: None,
        last_activity: None,
        status: AgentStatus::Idle,
        phase: TurnPhase::Idle,
        latest_prompt: None,
        native_prompt_detail: None,
        waiting_since: None,
    };
    let mut background_tasks = RunningTasks::default();
    for record in parse_records(lines) {
        if background_tasks.observe(&record) {
            continue;
        }
        let Some(role) = visible_role(&record) else {
            continue;
        };
        if !is_turn_start(&record)
            && !(role == TranscriptRole::Assistant
                && matches!(record.status.as_str(), "DONE" | "ERROR"))
        {
            continue;
        }
        let user_prompt = if role == TranscriptRole::User {
            match user_row_prompt(record.content.as_deref()) {
                // A bare `/compact` is a command to agy, not a turn start.
                Some(UserRowPrompt::CompactOnly) => continue,
                Some(UserRowPrompt::Prompt(prompt)) => Some(prompt),
                None => None,
            }
        } else {
            None
        };
        let Ok(at) = record.created_at.parse::<Timestamp>() else {
            continue;
        };
        folded.first_event_at.get_or_insert(at);
        folded.last_activity = Some(at);
        folded.native_prompt_detail = None;
        folded.waiting_since = None;
        if record.status == "ERROR" {
            (folded.status, folded.phase) = (AgentStatus::Failed, TurnPhase::Idle);
            continue;
        }
        match role {
            TranscriptRole::Steering => continue,
            TranscriptRole::User => {
                (folded.status, folded.phase) = (AgentStatus::Running, TurnPhase::Reasoning);
                folded.latest_prompt = user_prompt;
            }
            TranscriptRole::Assistant => {
                if let Some(question) = native_question(&record) {
                    (folded.status, folded.phase) = (AgentStatus::Waiting, TurnPhase::Idle);
                    folded.native_prompt_detail = Some(question);
                    folded.waiting_since = Some(at);
                } else if !record.tool_calls.is_empty() {
                    (folded.status, folded.phase) = (AgentStatus::Running, TurnPhase::Reasoning);
                } else if !background_tasks.is_empty() {
                    (folded.status, folded.phase) = (AgentStatus::Running, TurnPhase::Parked);
                } else {
                    (folded.status, folded.phase) = (AgentStatus::Success, TurnPhase::Idle);
                }
            }
        }
    }
    folded
}

/// A `MODEL` / `GENERIC` row that moved a tool to the background (agy 1.5.14).
/// The row keeps its `RUNNING` status after the task ends.
fn background_task_started(record: &TranscriptRecord) -> Option<RunningTask> {
    if (record.source.as_str(), record.record_type.as_str()) != (SOURCE_MODEL, TYPE_GENERIC)
        || record.status != "RUNNING"
    {
        return None;
    }
    let (_, rest) = record
        .content
        .as_deref()?
        .split_once("running as a background task with task id: ")?;
    let id = rest.split_whitespace().next()?.to_owned();
    let command = rest
        .split_once("\nTask Description:")
        .map(|(_, after_desc)| {
            after_desc
                .split_once("\nTask logs are available at:")
                .map_or(after_desc, |(desc, _)| desc)
        })
        .and_then(non_empty_trimmed);
    let started_at = record.created_at.parse::<Timestamp>().ok();
    Some(RunningTask {
        id,
        command,
        started_at,
    })
}

/// The body after `content=` on the `[Message]` header line of a `SYSTEM` / `SYSTEM_MESSAGE`
/// row (agy 1.5.14). Anchoring to the header prevents a periodic still-running notice whose
/// command text quotes a finish or restart phrase from matching.
fn system_message_body(record: &TranscriptRecord) -> Option<&str> {
    if (record.source.as_str(), record.record_type.as_str()) != (SOURCE_SYSTEM, "SYSTEM_MESSAGE") {
        return None;
    }
    let (_, after_open) = record
        .content
        .as_deref()?
        .split_once("<SYSTEM_MESSAGE>\n")?;
    let message = after_open.strip_prefix("[Message] ")?;
    let first_line_end = message.find('\n').unwrap_or(message.len());
    let content_pos = message[..first_line_end].find(" content=")?;
    Some(&message[content_pos + " content=".len()..])
}

/// The task id a `SYSTEM` / `SYSTEM_MESSAGE` row reports ended, whatever word follows it
/// (agy 1.5.14).
fn background_task_finished(record: &TranscriptRecord) -> Option<&str> {
    let rest = system_message_body(record)?.strip_prefix("Task id \"")?;
    rest.split_once('"').map(|(task, _)| task)
}

const SERVER_RESTART_STOPPED_TASKS: &str =
    "[Notice] All your subagents and background tasks have been stopped due to server restart";

/// Whether a `SYSTEM` / `SYSTEM_MESSAGE` row reports that a server restart stopped every running
/// background task (agy 1.5.15).
fn background_tasks_stopped_by_restart(record: &TranscriptRecord) -> bool {
    system_message_body(record).is_some_and(|body| body.starts_with(SERVER_RESTART_STOPPED_TASKS))
}

fn is_turn_start(record: &TranscriptRecord) -> bool {
    record.status == "DONE" && visible_role(record) == Some(TranscriptRole::User)
}

fn visible_role(record: &TranscriptRecord) -> Option<TranscriptRole> {
    match (record.source.as_str(), record.record_type.as_str()) {
        ("USER_EXPLICIT", "USER_INPUT") => Some(TranscriptRole::User),
        (SOURCE_MODEL, TYPE_PLANNER_RESPONSE) => Some(TranscriptRole::Assistant),
        _ => None,
    }
}

fn parse_records(lines: &str) -> impl Iterator<Item = TranscriptRecord> + '_ {
    lines
        .lines()
        .filter_map(|line| serde_json::from_str::<TranscriptRecord>(line).ok())
}

fn validate_subagent_specs(specs: &[InvokeSubagentSpec]) -> Option<()> {
    (!specs.is_empty()).then_some(())?;
    specs
        .iter()
        .all(|spec| {
            !(spec.prompt.trim().is_empty() && spec.role.trim().is_empty())
                && spec
                    .workspace
                    .as_deref()
                    .is_none_or(|workspace| !workspace.trim().is_empty())
        })
        .then_some(())
}

fn strip_generic_timestamp_lines(mut content: &str) -> &str {
    while let Some((line, after)) = content.split_once('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with("Created At: ") || line.starts_with("Completed At: ") {
            content = after;
            continue;
        }
        break;
    }
    content
}

/// The body after `Created the following subagent:` (or `subagents:`) on an agy 1.5.x
/// `MODEL` / `GENERIC` subagent spawn acknowledgement. Anchoring directly after leading
/// `Created At:` / `Completed At:` lines keeps ordinary command output that echoes the phrase
/// from matching.
fn generic_subagent_ack_body(content: &str) -> Option<&str> {
    let rest = strip_generic_timestamp_lines(content);
    let (line, after) = rest.split_once('\n')?;
    matches!(
        line.trim_end_matches('\r'),
        "Created the following subagent:" | "Created the following subagents:"
    )
    .then_some(after)
}

/// Whether a `MODEL` / `GENERIC` record is an agy 1.5.x failed-step row:
/// `status == "ERROR"`, a nonblank top-level `error` string, and `content`
/// anchored directly after leading `Created At:` / `Completed At:` lines with
/// `Encountered error in step execution: `.
fn is_generic_step_error(record: &CorrelationRecord) -> bool {
    record.status == "ERROR"
        && record
            .error
            .as_deref()
            .is_some_and(|error| !error.trim().is_empty())
        && record.content.as_deref().is_some_and(|content| {
            let rest = strip_generic_timestamp_lines(content);
            let first_line = rest
                .split('\n')
                .next()
                .unwrap_or(rest)
                .trim_end_matches('\r');
            first_line.starts_with("Encountered error in step execution: ")
        })
}

fn parse_invoke_subagent_results(
    content: &str,
    expected: usize,
) -> Option<Vec<InvokeSubagentResult>> {
    (expected > 0).then_some(())?;
    let start = content.find('{')?;
    let objects = &content[start..];
    let mut stream =
        serde_json::Deserializer::from_str(objects).into_iter::<InvokeSubagentResult>();
    let mut results = Vec::with_capacity(expected);
    for _ in 0..expected {
        results.push(stream.next()?.ok()?);
    }
    let trailing = objects.get(stream.byte_offset()..)?.trim_start();
    (!trailing.contains('{')).then_some(())?;
    Some(results)
}

fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let uri = Url::parse(uri.trim()).ok()?;
    (uri.scheme() == "file").then_some(())?;
    uri.to_file_path().ok()
}

fn validate_result_workspaces(uris: Option<&[String]>, expected: &Path) -> Option<()> {
    let Some(uris) = uris else {
        return Some(());
    };
    (!uris.is_empty()).then_some(())?;
    uris.iter()
        .map(|uri| file_uri_path(uri).and_then(|path| fs::canonicalize(path).ok()))
        .collect::<Option<Vec<_>>>()?
        .iter()
        .any(|workspace| workspace == expected)
        .then_some(())
}

/// What a user row in an Antigravity transcript carries once any leading `/compact` command is
/// stripped: a bare `/compact` carries no user prompt, while `/compact <text>` carries `<text>`.
enum UserRowPrompt {
    CompactOnly,
    Prompt(String),
}

fn user_row_prompt(value: Option<&str>) -> Option<UserRowPrompt> {
    let text = normalize_user_content(value)?;
    if text == super::COMPACT_COMMAND {
        return Some(UserRowPrompt::CompactOnly);
    }
    if let Some(rest) = text.strip_prefix(super::COMPACT_COMMAND)
        && rest.starts_with(char::is_whitespace)
    {
        let rest = rest.trim();
        return Some(if rest.is_empty() {
            UserRowPrompt::CompactOnly
        } else {
            UserRowPrompt::Prompt(rest.to_owned())
        });
    }
    Some(UserRowPrompt::Prompt(text))
}

fn normalize_user_content(value: Option<&str>) -> Option<String> {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";

    let value = value?.trim();
    let request = match value.strip_prefix(OPEN) {
        Some(wrapped) => wrapped.split_once(CLOSE)?.0,
        None => value,
    };
    sanitize_user_prompt(Some(request))
}

fn native_question(record: &TranscriptRecord) -> Option<String> {
    record
        .tool_calls
        .iter()
        .filter(|call| call.name == "ask_question")
        .flat_map(|call| &call.args.questions)
        .map(|question| question.question.trim())
        .find(|question| !question.is_empty())
        .map(ToOwned::to_owned)
}

fn deserialize_tool_call_count<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value.as_array().map_or(0, Vec::len))
}

fn deserialize_tool_calls<'de, D>(deserializer: D) -> Result<Vec<ToolCall>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|call| Deserialize::deserialize(call).ok())
        .collect())
}

fn deserialize_questions<'de, D>(deserializer: D) -> Result<Vec<ToolQuestion>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let value = match value {
        Value::String(encoded) => serde_json::from_str(&encoded).unwrap_or(Value::Null),
        value => value,
    };
    Ok(value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|question| ToolQuestion::deserialize(question).ok())
        .filter(|question| !question.question.trim().is_empty())
        .collect())
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}

fn regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}
