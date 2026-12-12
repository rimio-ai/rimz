use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::buckets::{bucket_file_name, bucket_files};
use crate::disk::paths::{StatePaths, rimz_home, workspaces_dir_under};
use crate::disk::retention::TRANSCRIPT_FILE_DAYS as FILE_DAYS;
use crate::disk::{atomic, lock};
use crate::ids::{AgentKind, AgentSessionId, EventId, MessageId};
use crate::ids::{AskId, LaneName};
use crate::workspace::{KnownWorkspace, known_workspaces_under};

pub const HARNESS_FROM: &str = "rimz";

pub const HUMAN_FROM: &str = "user";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryOrigin {
    Human,
    Agent,
    Harness,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectionOrigin {
    Human,
    Agent(String),
    Subagent(String),
    Notice(String),
    Harness,
}

impl SectionOrigin {
    pub(crate) fn entry_kind_and_from(&self) -> (TranscriptKind, Option<String>) {
        match self {
            Self::Human => (TranscriptKind::Prompt, None),
            Self::Agent(handle) => (TranscriptKind::Message, Some(handle.clone())),
            Self::Subagent(handle) => (TranscriptKind::SubagentReport, Some(handle.clone())),
            Self::Notice(handle) => (TranscriptKind::Wait, Some(handle.clone())),
            Self::Harness => (TranscriptKind::Prompt, Some(HARNESS_FROM.to_owned())),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TranscriptLogErr {
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error(transparent)]
    Lock(#[from] lock::LockErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

pub(crate) type Result<T> = std::result::Result<T, TranscriptLogErr>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptKind {
    Prompt,
    Message,
    SubagentReport,
    Wait,
    Assistant,
    Ask,
    Answer,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub at: Timestamp,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<AskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress: Option<EventId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reply_to: Vec<MessageId>,
    #[serde(
        default,
        deserialize_with = "crate::ids::lenient_lane_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel: Option<LaneName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_kind: Option<AgentKind>,
    pub entry: TranscriptKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<AskQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<AskAnswer>,
}

impl TranscriptEntry {
    pub fn origin(&self) -> EntryOrigin {
        use TranscriptKind::*;
        match (self.entry, self.from.as_deref()) {
            (SubagentReport | Wait, _) => EntryOrigin::Harness,
            (Assistant | Ask | Error, _) => EntryOrigin::Agent,
            (_, Some(HARNESS_FROM)) => EntryOrigin::Harness,
            (Message, None) => EntryOrigin::Harness,
            (Prompt | Answer, None) => EntryOrigin::Human,
            (_, Some(HUMAN_FROM)) => EntryOrigin::Human,
            (_, Some(_)) => EntryOrigin::Agent,
        }
    }

    pub fn new(
        at: Timestamp,
        kind: AgentKind,
        agent_id: AgentSessionId,
        entry: TranscriptKind,
        text: String,
    ) -> Self {
        Self {
            at,
            kind,
            agent_id,
            id: None,
            ingress: None,
            message_id: None,
            enqueued_at: None,
            reply_to: Vec::new(),
            channel: None,
            name: None,
            profile: None,
            role: None,
            parent_agent_id: None,
            parent_agent_kind: None,
            entry,
            from: None,
            text,
            questions: Vec::new(),
            answers: Vec::new(),
        }
    }

    pub(crate) fn make_human_answer(&mut self, ask_id: AskId) {
        self.entry = TranscriptKind::Answer;
        self.id = Some(ask_id);
        self.from = Some(HUMAN_FROM.to_owned());
        self.answers = vec![AskAnswer {
            question: None,
            chosen: vec![self.text.clone()],
            note: None,
        }];
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskOption>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_option_previews: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "AskOptionWire", into = "AskOptionWire")]
pub struct AskOption {
    pub label: String,
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caution: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum AskOptionWire {
    Label(String),
    Detailed {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caution: Option<String>,
    },
}

impl From<AskOptionWire> for AskOption {
    fn from(value: AskOptionWire) -> Self {
        match value {
            AskOptionWire::Label(label) => Self {
                label,
                description: None,
                caution: None,
            },
            AskOptionWire::Detailed {
                label,
                description,
                caution,
            } => Self {
                label,
                description,
                caution,
            },
        }
    }
}

impl From<AskOption> for AskOptionWire {
    fn from(value: AskOption) -> Self {
        match (value.description, value.caution) {
            (Some(description), caution) => AskOptionWire::Detailed {
                label: value.label,
                description: Some(description),
                caution,
            },
            (None, Some(caution)) => AskOptionWire::Detailed {
                label: value.label,
                description: None,
                caution: Some(caution),
            },
            (None, None) => AskOptionWire::Label(value.label),
        }
    }
}

impl From<String> for AskOption {
    fn from(label: String) -> Self {
        Self {
            label,
            description: None,
            caution: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chosen: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub fn answers_text(answers: &[AskAnswer]) -> String {
    answers
        .iter()
        .filter_map(|answer| {
            let mut line = answer
                .chosen
                .iter()
                .filter_map(|choice| non_empty(choice))
                .collect::<Vec<_>>()
                .join(", ");
            let note = answer.note.as_deref().and_then(non_empty);
            if line.is_empty() {
                return note.map(str::to_owned);
            }
            if let Some(note) = note {
                line.push_str(" (note: ");
                line.push_str(note);
                line.push(')');
            }
            Some(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn non_empty(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

#[must_use = "durability barrier; check the result"]
pub fn append(paths: &StatePaths, entry: &TranscriptEntry) -> Result<()> {
    let _guard = lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
    append_locked(paths, entry)
}

pub(crate) fn append_answer_if_missing(
    paths: &StatePaths,
    entry: &TranscriptEntry,
) -> Result<bool> {
    append_answer_if_missing_at(paths, entry, Timestamp::now())
}

pub(crate) fn append_answer_if_missing_at(
    paths: &StatePaths,
    entry: &TranscriptEntry,
    now: Timestamp,
) -> Result<bool> {
    debug_assert_eq!(entry.entry, TranscriptKind::Answer);
    let Some(id) = entry.id.as_ref() else {
        append(paths, entry)?;
        return Ok(true);
    };
    let _guard = lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
    if has_answer_since(paths, id, recent_floor_at(now))? {
        return Ok(false);
    }
    append_locked(paths, entry)?;
    Ok(true)
}

pub fn has_recent_answer(paths: &StatePaths, ask_id: &AskId) -> Result<bool> {
    has_answer_since(paths, ask_id, recent_floor())
}

fn has_answer_since(paths: &StatePaths, ask_id: &AskId, since: Timestamp) -> Result<bool> {
    Ok(read_since(paths, since)?
        .entries
        .into_iter()
        .any(|entry| entry.entry == TranscriptKind::Answer && entry.id.as_ref() == Some(ask_id)))
}

fn append_locked(paths: &StatePaths, entry: &TranscriptEntry) -> Result<()> {
    fs::create_dir_all(&paths.transcript_dir).map_err(|source| TranscriptLogErr::Io {
        path: paths.transcript_dir.clone(),
        source,
    })?;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    atomic::append_record_bytes(&bucket_path(paths, entry.at), &line)?;
    Ok(())
}

pub fn read_all(paths: &StatePaths) -> Result<Vec<TranscriptEntry>> {
    let mut files = transcript_files(&paths.transcript_dir)?;
    files.sort();

    let mut entries = Vec::new();
    for path in files {
        entries.extend(read_bucket(&path)?);
    }
    entries.sort_by_key(|entry| entry.at);
    Ok(entries)
}

pub struct TranscriptRead {
    pub entries: Vec<TranscriptEntry>,
    pub older_omitted: bool,
}

pub fn recent_floor() -> Timestamp {
    recent_floor_at(Timestamp::now())
}

pub(crate) fn recent_floor_at(now: Timestamp) -> Timestamp {
    now - jiff::SignedDuration::from_hours(30 * 24)
}

pub fn read_since(paths: &StatePaths, since: Timestamp) -> Result<TranscriptRead> {
    let (files, older_omitted) = files_since(paths, since)?;
    let mut entries = Vec::new();
    for path in files {
        entries.extend(read_bucket(&path)?);
    }
    entries.sort_by_key(|entry| entry.at);
    Ok(TranscriptRead {
        entries,
        older_omitted,
    })
}

pub(crate) fn read_between(
    paths: &StatePaths,
    since: Timestamp,
    until: Timestamp,
) -> Result<Vec<TranscriptEntry>> {
    let ceiling = bucket_path(paths, until);
    let mut entries = Vec::new();
    for path in files_since(paths, since)?.0 {
        if path <= ceiling {
            entries.extend(read_bucket(&path)?);
        }
    }
    entries.sort_by_key(|entry| entry.at);
    Ok(entries)
}

pub fn channels(paths: &StatePaths) -> Result<BTreeSet<LaneName>> {
    Ok(read_since(paths, recent_floor())?
        .entries
        .into_iter()
        .filter_map(|entry| entry.channel)
        .collect())
}

pub fn workspaces_with_channel(channel: &LaneName) -> Vec<KnownWorkspace> {
    workspaces_with_channel_under(&rimz_home(), channel)
}

fn workspaces_with_channel_under(state_root: &Path, channel: &LaneName) -> Vec<KnownWorkspace> {
    let known = match known_workspaces_under(&workspaces_dir_under(state_root)) {
        Ok(known) => known,
        Err(err) => {
            tracing::debug!(error = %err, "cannot enumerate workspaces for channel lookup");
            return Vec::new();
        }
    };
    known
        .into_iter()
        .filter(|workspace| {
            if !workspace.project_root.is_dir() {
                tracing::debug!(workspace = %workspace.workspace_id, root = %workspace.project_root.display(), "skipping workspace whose project root is gone");
                return false;
            }
            let paths = StatePaths::under_named(workspace.workspace_id.clone(), workspace.dir_name.clone(), state_root);
            match channels(&paths) {
                Ok(channels) => channels.contains(channel),
                Err(err) => {
                    tracing::debug!(workspace = %workspace.workspace_id, error = %err, "skipping workspace in channel lookup");
                    false
                }
            }
        })
        .collect()
}

pub fn latest_open_ask(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Result<Option<TranscriptEntry>> {
    latest_open_ask_at(paths, kind, agent_id, Timestamp::now())
}

pub(crate) fn latest_open_ask_at(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    now: Timestamp,
) -> Result<Option<TranscriptEntry>> {
    let (files, _) = files_since(paths, recent_floor_at(now))?;
    let mut closed = std::collections::BTreeSet::new();

    for path in files {
        let mut entries = read_bucket(&path)?;
        entries.sort_by_key(|entry| entry.at);
        for entry in entries.into_iter().rev() {
            if &entry.kind != kind || &entry.agent_id != agent_id {
                continue;
            }
            match entry.entry {
                TranscriptKind::Ask => match entry.id.as_ref() {
                    Some(id) if closed.contains(id.as_str()) => {}
                    _ => return Ok(Some(entry)),
                },
                TranscriptKind::Answer => match entry.id.as_ref() {
                    Some(id) => {
                        closed.insert(id.as_str().to_owned());
                    }
                    None => return Ok(None),
                },
                _ => {}
            }
        }
    }
    Ok(None)
}

pub(crate) fn latest_ask_id_at(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    now: Timestamp,
) -> Result<Option<AskId>> {
    Ok(read_since(paths, recent_floor_at(now))?
        .entries
        .into_iter()
        .rev()
        .find(|entry| {
            entry.entry == TranscriptKind::Ask && &entry.kind == kind && &entry.agent_id == agent_id
        })
        .and_then(|entry| entry.id))
}

pub(crate) fn latest_assistant(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    since: Timestamp,
) -> Result<Option<TranscriptEntry>> {
    let (files, _) = files_since(paths, since)?;
    for path in files {
        let mut entries = read_bucket(&path)?;
        entries.sort_by_key(|entry| entry.at);
        if let Some(entry) = entries.into_iter().rev().find(|entry| {
            entry.at >= since
                && entry.entry == TranscriptKind::Assistant
                && &entry.kind == kind
                && &entry.agent_id == agent_id
        }) {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

fn read_bucket(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let text = fs::read_to_string(path).map_err(|source| TranscriptLogErr::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<TranscriptEntry>(line).ok())
        .map(|mut entry| {
            if entry.from.as_deref() == Some("you") {
                entry.from = Some(HUMAN_FROM.to_owned());
            }
            entry
        })
        .filter(|entry| !is_legacy_paste_fragment(entry))
        .collect())
}

fn is_legacy_paste_fragment(entry: &TranscriptEntry) -> bool {
    entry.entry == TranscriptKind::Prompt
        && entry.from.is_none()
        && entry.message_id.is_none()
        && is_paste_tag(entry.text.trim())
}

fn is_paste_tag(text: &str) -> bool {
    let Some(id) = text
        .strip_prefix("<pasted_content id=\"")
        .or_else(|| text.strip_prefix("</pasted_content id=\""))
        .and_then(|rest| rest.strip_suffix("\">"))
    else {
        return false;
    };
    !id.is_empty() && !id.contains(['"', '\n'])
}

fn transcript_files(dir: &Path) -> Result<Vec<PathBuf>> {
    bucket_files(dir).map_err(|source| TranscriptLogErr::Io {
        path: dir.to_path_buf(),
        source,
    })
}

fn files_since(paths: &StatePaths, since: Timestamp) -> Result<(Vec<PathBuf>, bool)> {
    let mut files = transcript_files(&paths.transcript_dir)?;
    files.sort_by(|left, right| right.cmp(left));
    let floor = bucket_path(paths, since);
    let count = files.len();
    files.retain(|path| path >= &floor);
    let older_omitted = files.len() < count;
    Ok((files, older_omitted))
}

fn bucket_path(paths: &StatePaths, at: Timestamp) -> PathBuf {
    paths.transcript_dir.join(bucket_file_name(at, FILE_DAYS))
}

#[cfg(test)]
mod tests;
