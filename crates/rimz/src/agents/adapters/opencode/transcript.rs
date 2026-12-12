//! OpenCode SQLite conversation normalization.
//!
//! Reads stay scoped to one session because every OpenCode agent on a
//! machine shares the same database. Incremental output advances only across
//! completed assistant messages, so an in-place update that completes a live
//! message remains visible to the next poll.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use jiff::Timestamp;
use rusqlite::{Connection, Rows, params};
use serde::Deserialize;

use super::database::{MessageTime, open_readonly, read_snapshot};
use crate::agents::sanitize_user_prompt;
use crate::agents::transcript::{
    TranscriptMessage, TranscriptPage, TranscriptPosition, TranscriptRole,
};
use crate::agents::transcript_fs::{
    deserialize_optional_object_lossy, deserialize_optional_string_lossy,
};
use crate::ids::AgentSessionId;

const COMPLETE_ASSISTANT: &str = "m.type = 'assistant' AND json_valid(m.data) AND (json_extract(m.data, '$.time.completed') IS NOT NULL OR json_extract(m.data, '$.finish') IS NOT NULL OR json_extract(m.data, '$.error') IS NOT NULL)";

#[derive(Deserialize)]
struct MessageData {
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    text: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    time: Option<MessageTime>,
    #[serde(default)]
    content: Vec<PartData>,
}

#[derive(Deserialize)]
struct PartData {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_optional_string_lossy"
    )]
    part_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string_lossy")]
    text: Option<String>,
}

struct MessageBuilder {
    role: TranscriptRole,
    at: Option<Timestamp>,
    text_parts: Vec<String>,
}

pub(super) fn read_messages(
    path: &Path,
    session_id: Option<&AgentSessionId>,
) -> io::Result<Vec<TranscriptMessage>> {
    let session_id = require_session_id(session_id)?;
    let mut conn = connection(path)?;
    read_snapshot(&mut conn, |tx| {
        let mut part_text = load_session_text_parts(tx, session_id, 0)?;
        let sql = concat!(
            "SELECT m.rowid, m.id, m.time_created, m.type, m.data ",
            "FROM session_message m WHERE m.session_id = ?1 AND m.type IN ('user', 'assistant') ",
            "ORDER BY m.time_created, m.rowid"
        );
        let mut stmt = tx.prepare(sql).map_err(sqlite_io)?;
        let rows = stmt.query([session_id.as_str()]).map_err(sqlite_io)?;
        collect_messages(rows, &mut part_text).map(|(messages, _)| messages)
    })
    .map_err(sqlite_io)?
}

pub(super) fn position(
    path: &Path,
    session_id: Option<&AgentSessionId>,
) -> Option<TranscriptPosition> {
    let session_id = session_id?;
    let conn = open_readonly(path)?;
    let sql = format!(
        "SELECT COALESCE(MAX(m.rowid), 0) FROM session_message m WHERE m.session_id = ?1 AND {COMPLETE_ASSISTANT}"
    );
    let rowid = conn
        .query_row(&sql, [session_id.as_str()], |row| row.get::<_, i64>(0))
        .ok()?;
    Some(TranscriptPosition::new(rowid.max(0) as u64))
}

pub(super) fn read_assistant_page(
    path: &Path,
    session_id: Option<&AgentSessionId>,
    position: TranscriptPosition,
) -> Option<TranscriptPage> {
    let session_id = session_id?;
    let mut conn = open_readonly(path)?;
    let after_rowid = position.get() as i64;
    read_snapshot(&mut conn, |tx| {
        let mut part_text = load_session_text_parts(tx, session_id, after_rowid).ok()?;
        let sql = format!(
            concat!(
                "SELECT m.rowid, m.id, m.time_created, m.type, m.data ",
                "FROM session_message m ",
                "WHERE m.session_id = ?1 AND m.rowid > ?2 AND {} ",
                "ORDER BY m.rowid"
            ),
            COMPLETE_ASSISTANT
        );
        let mut stmt = tx.prepare(&sql).ok()?;
        let rows = stmt.query(params![session_id.as_str(), after_rowid]).ok()?;
        let (messages, max_rowid) = collect_messages(rows, &mut part_text).ok()?;
        Some(TranscriptPage {
            next: TranscriptPosition::new(max_rowid.max(position.get())),
            messages: messages.into_iter().map(|message| message.text).collect(),
        })
    })
    .ok()?
}

pub(super) fn last_assistant_message(path: &Path, session_id: &AgentSessionId) -> Option<String> {
    let end = position(path, Some(session_id))?;
    if end == TranscriptPosition::START {
        return None;
    }
    read_assistant_page(
        path,
        Some(session_id),
        TranscriptPosition::new(end.get().saturating_sub(1)),
    )?
    .messages
    .pop()
}

fn load_session_text_parts(
    conn: &Connection,
    session_id: &AgentSessionId,
    after_rowid: i64,
) -> io::Result<BTreeMap<String, Vec<String>>> {
    let mut by_message: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if !conn.table_exists(None, "session_part").map_err(sqlite_io)? {
        return Ok(by_message);
    }
    let mut stmt = conn
        .prepare(concat!(
            "SELECT p.message_id, p.data ",
            "FROM session_part p ",
            "JOIN session_message m ON m.id = p.message_id AND m.session_id = p.session_id ",
            "WHERE p.session_id = ?1 AND p.type = 'text' AND m.rowid > ?2 ",
            "ORDER BY p.message_id, p.ordinal"
        ))
        .map_err(sqlite_io)?;
    let mut rows = stmt
        .query(params![session_id.as_str(), after_rowid])
        .map_err(sqlite_io)?;
    while let Some(row) = rows.next().map_err(sqlite_io)? {
        let message_id = row.get::<_, String>(0).map_err(sqlite_io)?;
        let data = row.get::<_, String>(1).map_err(sqlite_io)?;
        let Ok(part) = serde_json::from_str::<PartData>(&data) else {
            continue;
        };
        if let Some(text) = part
            .text
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
        {
            by_message.entry(message_id).or_default().push(text);
        }
    }
    Ok(by_message)
}

fn collect_messages(
    mut rows: Rows<'_>,
    part_text: &mut BTreeMap<String, Vec<String>>,
) -> io::Result<(Vec<TranscriptMessage>, u64)> {
    let mut messages = Vec::new();
    let mut max_rowid = 0;

    while let Some(row) = rows.next().map_err(sqlite_io)? {
        let rowid = row.get::<_, i64>(0).map_err(sqlite_io)?.max(0) as u64;
        max_rowid = max_rowid.max(rowid);
        let message_id = row.get::<_, String>(1).map_err(sqlite_io)?;
        let table_created = row.get::<_, Option<i64>>(2).map_err(sqlite_io)?;
        let kind = row.get::<_, String>(3).map_err(sqlite_io)?;
        let data = row.get::<_, String>(4).map_err(sqlite_io)?;
        let part_rows = part_text.remove(&message_id).unwrap_or_default();
        push_message(
            &mut messages,
            parse_message(&data, table_created, &kind, part_rows),
        );
    }
    Ok((messages, max_rowid))
}

fn parse_message(
    data: &str,
    table_created: Option<i64>,
    kind: &str,
    part_rows: Vec<String>,
) -> Option<MessageBuilder> {
    let data = serde_json::from_str::<MessageData>(data).ok()?;
    let role = match kind {
        "user" => TranscriptRole::User,
        "assistant" => TranscriptRole::Assistant,
        _ => return None,
    };
    let created = data
        .time
        .and_then(|time| time.created)
        .and_then(|millis| i64::try_from(millis).ok())
        .or(table_created);
    Some(MessageBuilder {
        role,
        at: created.and_then(|millis| Timestamp::from_millisecond(millis).ok()),
        text_parts: match role {
            TranscriptRole::User | TranscriptRole::Steering => data.text.into_iter().collect(),
            TranscriptRole::Assistant => part_rows
                .into_iter()
                .chain(
                    data.content
                        .into_iter()
                        .filter(|part| part.part_type.as_deref() == Some("text"))
                        .filter_map(|part| part.text)
                        .map(|text| text.trim().to_owned())
                        .filter(|text| !text.is_empty()),
                )
                .collect(),
        },
    })
}

fn push_message(messages: &mut Vec<TranscriptMessage>, builder: Option<MessageBuilder>) {
    let Some(builder) = builder else {
        return;
    };
    let visible = builder.text_parts.join("\n");
    let text = match builder.role {
        TranscriptRole::User | TranscriptRole::Steering => sanitize_user_prompt(Some(&visible)),
        TranscriptRole::Assistant => (!visible.is_empty()).then_some(visible),
    };
    if let Some(text) = text {
        messages.push(TranscriptMessage {
            role: builder.role,
            at: builder.at,
            text,
        });
    }
}

fn require_session_id(session_id: Option<&AgentSessionId>) -> io::Result<&AgentSessionId> {
    session_id.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "OpenCode transcript reads require an agent session id",
        )
    })
}

fn connection(path: &Path) -> io::Result<Connection> {
    open_readonly(path).ok_or_else(|| {
        io::Error::other(format!(
            "opening OpenCode transcript database `{}` read-only",
            path.display()
        ))
    })
}

fn sqlite_io(error: rusqlite::Error) -> io::Error {
    io::Error::other(error)
}

#[cfg(test)]
#[path = "transcript/tests.rs"]
mod tests;
