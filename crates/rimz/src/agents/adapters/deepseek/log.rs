//! Private reader for DeepSeek `dsh` v4 session logs (`session.v4.jsonl[.zstd]`).
//!
//! Single home for decoding dsh's on-disk log bytes, frame boundaries, XXH64 frame
//! checksums, v4 header validation, append-surface filtering, and event envelopes.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use serde_json::Value;

pub(super) const ZSTD_LOG_FILENAME: &str = "session.v4.jsonl.zstd";
pub(super) const PLAIN_LOG_FILENAME: &str = "session.v4.jsonl";

const MAX_ZSTD_WINDOW_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: u64 = 256 * 1024;
const DECODE_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionHeader {
    pub(super) id: String,
    pub(super) created_at: Timestamp,
    pub(super) cwd: Option<PathBuf>,
    pub(super) parent_session: Option<String>,
    pub(super) origin: Option<String>,
}

impl SessionHeader {
    pub(super) fn is_child(&self) -> bool {
        self.parent_session.is_some() || self.origin.as_deref() == Some("subagent")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TurnEndReason {
    Completed,
    Aborted,
    Blocked,
    Error {
        code: Option<String>,
        message: Option<String>,
    },
    MaxTokens,
    Interrupted,
    Forked,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordKind {
    TurnStart,
    TurnEnd {
        reason: TurnEndReason,
    },
    ApprovalAsked {
        id: String,
        tool_name: Option<String>,
        reason: Option<String>,
    },
    ApprovalDecided {
        id: String,
    },
    ToolCall {
        call_id: Option<String>,
        name: Option<String>,
        question_detail: Option<String>,
    },
    ToolResult {
        call_id: Option<String>,
    },
    UserMessage {
        source_kind: Option<String>,
        text: Option<String>,
    },
    SessionEndSeed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionRecord {
    pub(super) seq: u64,
    pub(super) time: Timestamp,
    /// True strictly for append-origin surface events (`surfaceOp == "append"`),
    /// matching dsh's own `isAppendSurfaceEvent` predicate for human-visible records.
    pub(super) is_append_surface: bool,
    pub(super) kind: RecordKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionLog {
    pub(super) header: SessionHeader,
    pub(super) records: Vec<SessionRecord>,
    next_seq: u64,
}

impl SessionLog {
    /// Stable monotonic cursor (`max(seq) + 1` across all valid envelopes,
    /// including skipped unknown types) so callers resume cleanly after appends
    /// or after a torn tail frame completes.
    pub(super) fn next_position(&self) -> u64 {
        self.next_seq
    }

    /// Records at or after `position`, ordered by `seq`.
    pub(super) fn records_from(&self, position: u64) -> &[SessionRecord] {
        let start = self.records.partition_point(|record| record.seq < position);
        &self.records[start..]
    }
}

/// Prefer `session.v4.jsonl.zstd`, then `session.v4.jsonl`, requiring regular files.
pub(super) fn resolve_log_path(session_dir: &Path) -> Option<PathBuf> {
    for name in [ZSTD_LOG_FILENAME, PLAIN_LOG_FILENAME] {
        let candidate = session_dir.join(name);
        if is_regular_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Read and decode a dsh v4 session log from either a session directory or a log file path.
pub(super) fn read_session_log(path: &Path) -> Option<SessionLog> {
    let log_path = resolve_target_log_path(path)?;

    #[cfg(any(test, feature = "testkit"))]
    crate::agents::local_session_cache::testkit::transcript_read();

    let raw = fs::read(&log_path).ok()?;
    if is_zstd_log(&log_path) {
        let decoded = decode_zstd_frames(&raw);
        parse_jsonl_bytes(&decoded)
    } else {
        parse_jsonl_bytes(&raw)
    }
}

/// Fast v4 header reader for discovery filtering: decodes only the first zstd frame
/// or first plain line without decompressing the whole log.
pub(super) fn read_session_header(path: &Path) -> Option<SessionHeader> {
    let log_path = resolve_target_log_path(path)?;
    let file = File::open(&log_path).ok()?;
    let mut reader = BufReader::new(file);
    if is_zstd_log(&log_path) {
        let first_frame = decode_first_zstd_frame(&mut reader)?;
        let line_end = first_frame.iter().position(|&byte| byte == b'\n')?;
        let text = std::str::from_utf8(strip_cr(&first_frame[..line_end])).ok()?;
        parse_header(text)
    } else {
        let mut line = Vec::new();
        reader
            .take(MAX_HEADER_LINE_BYTES)
            .read_until(b'\n', &mut line)
            .ok()?;
        if !line.ends_with(b"\n") {
            return None;
        }
        line.pop();
        let text = std::str::from_utf8(strip_cr(&line)).ok()?;
        parse_header(text)
    }
}

#[cfg(test)]
pub(super) fn read_zstd_bytes(bytes: &[u8]) -> Option<SessionLog> {
    let decoded = decode_zstd_frames(bytes);
    parse_jsonl_bytes(&decoded)
}

fn resolve_target_log_path(path: &Path) -> Option<PathBuf> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_dir() {
        resolve_log_path(path)
    } else if metadata.file_type().is_file() {
        Some(path.to_path_buf())
    } else {
        None
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}

fn is_zstd_log(path: &Path) -> bool {
    path.extension() == Some(OsStr::new("zstd"))
}

enum FrameDecode {
    Frame,
    Eof,
    Torn,
}

/// Decode the next non-skippable zstd frame into `frame_buf` (cleared first),
/// verifying its XXH64 checksum when present and capping decoded size at `max_bytes`.
fn decode_next_zstd_frame(
    decoder: &mut FrameDecoder,
    reader: &mut impl BufRead,
    frame_buf: &mut Vec<u8>,
    max_bytes: usize,
) -> FrameDecode {
    loop {
        match reader.fill_buf() {
            Ok(&[]) => return FrameDecode::Eof,
            Ok(_) => {}
            Err(_) => return FrameDecode::Torn,
        }
        match decoder.reset(&mut *reader) {
            Ok(()) => break,
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                length,
                ..
            })) => {
                let expected = u64::from(length);
                let Ok(skipped) = io::copy(&mut reader.by_ref().take(expected), &mut io::sink())
                else {
                    return FrameDecode::Torn;
                };
                if skipped < expected {
                    return FrameDecode::Torn;
                }
            }
            Err(_) => return FrameDecode::Torn,
        }
    }

    frame_buf.clear();
    while !decoder.is_finished() {
        if decoder
            .decode_blocks(
                &mut *reader,
                BlockDecodingStrategy::UptoBytes(DECODE_CHUNK_BYTES),
            )
            .is_err()
        {
            return FrameDecode::Torn;
        }
        if decoder.collect_to_writer(&mut *frame_buf).is_err() || frame_buf.len() > max_bytes {
            return FrameDecode::Torn;
        }
    }
    while decoder.can_collect() > 0 {
        if decoder.collect_to_writer(&mut *frame_buf).is_err() || frame_buf.len() > max_bytes {
            return FrameDecode::Torn;
        }
    }
    if let Some(expected) = decoder.get_checksum_from_data()
        && decoder.get_calculated_checksum() != Some(expected)
    {
        return FrameDecode::Torn;
    }
    FrameDecode::Frame
}

/// Decode only the first non-skippable zstd frame so header checks avoid
/// decompressing multi-frame logs.
fn decode_first_zstd_frame(reader: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAX_ZSTD_WINDOW_BYTES);
    let mut frame_buf = Vec::new();
    match decode_next_zstd_frame(&mut decoder, reader, &mut frame_buf, MAX_DECOMPRESSED_BYTES) {
        FrameDecode::Frame => Some(frame_buf),
        FrameDecode::Eof | FrameDecode::Torn => None,
    }
}

/// Decode concatenated independent zstd frames, validating each frame's XXH64
/// checksum when present and discarding any torn or corrupted trailing frame
/// while retaining all earlier valid frames.
fn decode_zstd_frames(mut input: &[u8]) -> Vec<u8> {
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAX_ZSTD_WINDOW_BYTES);
    let mut decoded = Vec::new();
    let mut frame_buf = Vec::new();

    loop {
        let remaining_budget = MAX_DECOMPRESSED_BYTES.saturating_sub(decoded.len());
        match decode_next_zstd_frame(&mut decoder, &mut input, &mut frame_buf, remaining_budget) {
            FrameDecode::Frame => decoded.extend_from_slice(&frame_buf),
            FrameDecode::Eof | FrameDecode::Torn => return decoded,
        }
    }
}

fn parse_jsonl_bytes(bytes: &[u8]) -> Option<SessionLog> {
    // Only newline-terminated lines are complete; drop any torn trailing line.
    let complete_end = bytes.iter().rposition(|&byte| byte == b'\n')?;
    let mut lines = bytes[..complete_end].split(|&byte| byte == b'\n');

    let header_line = strip_cr(lines.next()?);
    let header_text = std::str::from_utf8(header_line).ok()?;
    let header = parse_header(header_text)?;

    let mut records = Vec::new();
    let mut next_seq = 0_u64;

    for raw_line in lines {
        let line = strip_cr(raw_line);
        if line.is_empty() || line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let Some(obj) = value.as_object() else {
            continue;
        };
        let Some(event_type) = obj.get("type").and_then(Value::as_str) else {
            continue;
        };
        let Some(seq) = obj.get("seq").and_then(Value::as_u64) else {
            continue;
        };
        let Some(time) = obj.get("time").and_then(parse_timestamp_ms) else {
            continue;
        };

        next_seq = next_seq.max(seq.saturating_add(1));

        let is_append_surface = obj.get("surfaceOp").and_then(Value::as_str) == Some("append");
        let data = obj.get("data");
        if let Some(kind) = parse_record_kind(event_type, data) {
            records.push(SessionRecord {
                seq,
                time,
                is_append_surface,
                kind,
            });
        }
    }

    if records
        .windows(2)
        .any(|window| window[0].seq > window[1].seq)
    {
        records.sort_by_key(|record| record.seq);
    }

    Some(SessionLog {
        header,
        records,
        next_seq,
    })
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn parse_header(text: &str) -> Option<SessionHeader> {
    let value: Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object()?;
    if obj.get("type").and_then(Value::as_str) != Some("session") {
        return None;
    }
    if obj.get("version").and_then(Value::as_u64) != Some(4) {
        return None;
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())?
        .to_owned();
    let created_at = obj.get("createdAt").and_then(parse_timestamp_ms)?;

    let cwd = obj
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from);
    let parent_session = non_empty_str(obj.get("parentSession"));
    let origin = non_empty_str(obj.get("origin"));

    Some(SessionHeader {
        id,
        created_at,
        cwd,
        parent_session,
        origin,
    })
}

fn parse_record_kind(event_type: &str, data: Option<&Value>) -> Option<RecordKind> {
    match event_type {
        "turn/start" => Some(RecordKind::TurnStart),
        "turn/end" => Some(RecordKind::TurnEnd {
            reason: parse_turn_end_reason(data),
        }),
        "approval/asked" => {
            let obj = data.and_then(Value::as_object);
            let id = obj
                .and_then(|obj| non_empty_str(obj.get("id")))
                .unwrap_or_default();
            let tool_name = obj.and_then(|obj| non_empty_str(obj.get("toolName")));
            let reason = obj.and_then(|obj| non_empty_str(obj.get("reason")));
            Some(RecordKind::ApprovalAsked {
                id,
                tool_name,
                reason,
            })
        }
        "approval/decided" => {
            let id = data
                .and_then(Value::as_object)
                .and_then(|obj| non_empty_str(obj.get("id")))
                .unwrap_or_default();
            Some(RecordKind::ApprovalDecided { id })
        }
        "tool/call" => {
            let obj = data.and_then(Value::as_object);
            let call_id = obj.and_then(|obj| non_empty_str(obj.get("callId")));
            let name = obj.and_then(|obj| non_empty_str(obj.get("name")));
            let question_detail = if name.as_deref() == Some("ask_user_question") {
                obj.and_then(|obj| parse_ask_user_question_detail(obj.get("arguments")))
            } else {
                None
            };
            Some(RecordKind::ToolCall {
                call_id,
                name,
                question_detail,
            })
        }
        "tool/result" => {
            let call_id = data
                .and_then(Value::as_object)
                .and_then(|obj| obj.get("message"))
                .and_then(Value::as_object)
                .and_then(|msg| non_empty_str(msg.get("toolCallId")));
            Some(RecordKind::ToolResult { call_id })
        }
        "user/message" => {
            let obj = data.and_then(Value::as_object);
            let source_kind = obj
                .and_then(|obj| obj.get("source"))
                .and_then(Value::as_object)
                .and_then(|source| non_empty_str(source.get("kind")));
            let text = obj.and_then(|obj| extract_content_text(obj.get("content")));
            Some(RecordKind::UserMessage { source_kind, text })
        }
        "session/end-seed" => Some(RecordKind::SessionEndSeed),
        _ => None,
    }
}

fn parse_turn_end_reason(data: Option<&Value>) -> TurnEndReason {
    let Some(reason) = data
        .and_then(Value::as_object)
        .and_then(|obj| obj.get("reason"))
        .and_then(Value::as_object)
    else {
        return TurnEndReason::Unknown;
    };
    match reason.get("kind").and_then(Value::as_str) {
        Some("completed") => TurnEndReason::Completed,
        Some("aborted") => TurnEndReason::Aborted,
        Some("blocked") => TurnEndReason::Blocked,
        Some("error") => {
            let err = reason.get("error").and_then(Value::as_object);
            TurnEndReason::Error {
                code: err.and_then(|err| non_empty_str(err.get("code"))),
                message: err.and_then(|err| non_empty_str(err.get("message"))),
            }
        }
        Some("max-tokens") => TurnEndReason::MaxTokens,
        Some("interrupted") => TurnEndReason::Interrupted,
        Some("forked") => TurnEndReason::Forked,
        _ => TurnEndReason::Unknown,
    }
}

fn extract_content_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
        Value::Array(parts) => {
            let mut joined = String::new();
            for part in parts {
                let Some(obj) = part.as_object() else {
                    continue;
                };
                if obj.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                let Some(text) = obj.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if !joined.is_empty() && !text.is_empty() {
                    joined.push('\n');
                }
                joined.push_str(text);
            }
            (!joined.trim().is_empty()).then_some(joined)
        }
        _ => None,
    }
}

fn parse_timestamp_ms(value: &Value) -> Option<Timestamp> {
    let ms = value.as_i64()?;
    (ms >= 0).then(|| Timestamp::from_millisecond(ms).ok())?
}

fn parse_ask_user_question_detail(arguments: Option<&Value>) -> Option<String> {
    let parsed_owned;
    let args = match arguments? {
        Value::String(raw) => {
            parsed_owned = serde_json::from_str::<Value>(raw).ok()?;
            &parsed_owned
        }
        other @ Value::Object(_) => other,
        _ => return None,
    };
    let questions = crate::agents::question::questions_with_header_fallback(
        args,
        crate::agents::question::PreviewPolicy::None,
    )?;
    let (detail, _) = crate::agents::question::summary(&questions, questions.len(), None, None);
    detail
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    let trimmed = value?.as_str()?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
