//! Conversation history and incremental assistant-page reader over `log.rs`.
//!
//! DeepSeek logs are multi-frame zstd streams on disk, so every transcript
//! surface decodes through `super::log` instead of raw line reads in
//! `transcript_fs.rs`.

use std::io;
use std::path::Path;

use super::log::{RecordKind, SessionLog, SessionRecord, read_session_log_result};
use crate::agents::transcript::{
    TranscriptMessage, TranscriptPage, TranscriptPosition, TranscriptRole,
};
use crate::agents::{non_empty_trimmed, sanitize_user_prompt};
use crate::ids::AgentSessionId;

pub(super) fn read_messages(
    path: &Path,
    session_id: Option<&AgentSessionId>,
) -> io::Result<Vec<TranscriptMessage>> {
    let Some(log) = read_matching_log(path, session_id)? else {
        return Ok(Vec::new());
    };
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
    let log = read_matching_log(path, session_id).ok()??;
    Some(TranscriptPosition::new(log.next_position()))
}

pub(super) fn read_assistant_page(
    path: &Path,
    session_id: Option<&AgentSessionId>,
    position: TranscriptPosition,
) -> Option<TranscriptPage> {
    let log = read_matching_log(path, session_id).ok()??;
    let messages = log
        .records_from(position.get())
        .iter()
        .filter_map(record_to_transcript_message)
        .filter_map(|msg| (msg.role == TranscriptRole::Assistant).then_some(msg.text))
        .collect();
    Some(TranscriptPage {
        next: TranscriptPosition::new(log.next_position().max(position.get())),
        messages,
    })
}

fn read_matching_log(
    path: &Path,
    session_id: Option<&AgentSessionId>,
) -> io::Result<Option<SessionLog>> {
    let log = read_session_log_result(path)?;
    Ok(session_id
        .is_none_or(|expected| expected.as_str() == log.header.id)
        .then_some(log))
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
            let reply = text.as_deref().and_then(non_empty_trimmed)?;
            Some(TranscriptMessage {
                role: TranscriptRole::Assistant,
                at: Some(record.time),
                text: reply,
            })
        }
        _ => None,
    }
}
