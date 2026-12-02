//! Conversation history and incremental assistant-page reader over `log.rs`.
//!
//! DeepSeek logs are multi-frame zstd streams on disk, so every transcript
//! surface decodes through `super::log` instead of raw line reads in
//! `transcript_fs.rs`.

use std::io;
use std::path::Path;

use super::log::{RecordKind, SessionRecord, read_session_log, read_session_log_result};
use crate::agents::sanitize_user_prompt;
use crate::agents::transcript::{
    TranscriptMessage, TranscriptPage, TranscriptPosition, TranscriptRole,
};
use crate::ids::AgentSessionId;

pub(super) fn read_messages(
    path: &Path,
    session_id: Option<&AgentSessionId>,
) -> io::Result<Vec<TranscriptMessage>> {
    let log = read_session_log_result(path)?;
    if session_id.is_some_and(|expected| expected.as_str() != log.header.id) {
        return Ok(Vec::new());
    }
    Ok(log
        .records_from(0)
        .iter()
        .filter_map(record_to_transcript_message)
        .collect())
}

pub(super) fn position(
    path: &Path,
    session_id: Option<&AgentSessionId>,
) -> Option<TranscriptPosition> {
    let log = read_session_log(path)?;
    if session_id.is_some_and(|expected| expected.as_str() != log.header.id) {
        return None;
    }
    Some(TranscriptPosition::new(log.next_position()))
}

pub(super) fn read_assistant_page(
    path: &Path,
    session_id: Option<&AgentSessionId>,
    position: TranscriptPosition,
) -> Option<TranscriptPage> {
    let log = read_session_log(path)?;
    if session_id.is_some_and(|expected| expected.as_str() != log.header.id) {
        return None;
    }
    let messages = log
        .records_from(position.get())
        .iter()
        .filter_map(assistant_text)
        .collect();
    Some(TranscriptPage {
        next: TranscriptPosition::new(log.next_position().max(position.get())),
        messages,
    })
}

fn record_to_transcript_message(record: &SessionRecord) -> Option<TranscriptMessage> {
    // Only append-origin surface events belong in human conversation history;
    // model-only replacements (`surfaceOp: { op: "replace", ... }`) stay hidden.
    if !record.is_append_surface {
        return None;
    }
    match &record.kind {
        RecordKind::UserMessage { source_kind, text } if source_kind.as_deref() == Some("user") => {
            let prompt = sanitize_user_prompt(text.as_deref())?;
            Some(TranscriptMessage {
                role: TranscriptRole::User,
                at: Some(record.time),
                text: prompt,
            })
        }
        RecordKind::AssistantMessage { text, .. } => {
            let reply = clean_assistant_text(text.as_deref())?;
            Some(TranscriptMessage {
                role: TranscriptRole::Assistant,
                at: Some(record.time),
                text: reply,
            })
        }
        _ => None,
    }
}

fn assistant_text(record: &SessionRecord) -> Option<String> {
    if !record.is_append_surface {
        return None;
    }
    match &record.kind {
        RecordKind::AssistantMessage { text, .. } => clean_assistant_text(text.as_deref()),
        _ => None,
    }
}

fn clean_assistant_text(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
