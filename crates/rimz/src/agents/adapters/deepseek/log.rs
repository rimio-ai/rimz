//! Private reader for DeepSeek `dsh` v4 session logs (`session.v4.jsonl[.zstd]`).
//!
//! Single home for decoding dsh's on-disk log bytes, frame boundaries, XXH64 frame
//! checksums, v4 header validation, append-surface filtering, and event envelopes.

use std::borrow::Cow;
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
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 256 * 1024;
const DECODE_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionHeader {
    pub(super) id: String,
    pub(super) created_at: Timestamp,
    pub(super) cwd: Option<PathBuf>,
    pub(super) origin: Option<String>,
}

impl SessionHeader {
    /// Only delegated subagent sessions (`origin: "subagent"`) are child sessions.
    /// Ordinary `/fork` and rewind sessions carry `parentSession` without that origin
    /// and remain standalone root sessions (`dsh-subagent/lib/index.js:headerAncestors`).
    pub(super) fn is_child(&self) -> bool {
        self.origin.as_deref() == Some("subagent")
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TokenUsage {
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cache_read_tokens: Option<u64>,
    pub(super) cache_write_tokens: Option<u64>,
}

impl TokenUsage {
    /// Total tokens occupying the prompt context window (`input + cacheRead + cacheWrite`).
    pub(super) fn context_tokens(self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens.unwrap_or(0))
            .saturating_add(self.cache_write_tokens.unwrap_or(0))
    }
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
        wait_detail: Option<String>,
    },
    ToolResult {
        call_id: Option<String>,
    },
    UserMessage {
        source_kind: Option<String>,
        text: Option<String>,
    },
    AssistantMessage {
        model: Option<String>,
        text: Option<String>,
        usage: Option<TokenUsage>,
    },
    RequestHeader {
        model: Option<String>,
        reasoning_effort: Option<String>,
    },
    RequestContext {
        model: Option<String>,
        context_window: Option<u64>,
    },
    ModelSelection {
        model: Option<String>,
        reasoning_effort: Option<String>,
    },
    CompactionSummary,
    SessionEndSeed {
        inherited: bool,
    },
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
    has_torn_tail: bool,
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

    /// Whether decoding stopped on an incomplete/corrupt trailing zstd frame or
    /// partial trailing JSONL line.
    pub(super) fn has_torn_tail(&self) -> bool {
        self.has_torn_tail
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
    read_session_log_result(path).ok()
}

#[cfg(test)]
std::thread_local! {
    static LOG_FILE_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn test_file_opens() -> usize {
    LOG_FILE_OPENS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_file_open() {
    LOG_FILE_OPENS.with(|count| count.set(count.get() + 1));
}

/// Read and decode a dsh v4 session log, preserving I/O errors and flagging invalid v4 data.
pub(super) fn read_session_log_result(path: &Path) -> io::Result<SessionLog> {
    let log_path = resolve_target_log_path(path)?;

    #[cfg(any(test, feature = "testkit"))]
    crate::agents::local_session_cache::testkit::transcript_read();
    #[cfg(test)]
    record_file_open();

    let file = File::open(&log_path)?;
    let mut reader = BufReader::new(file);
    let parsed = if is_zstd_log(&log_path) {
        read_zstd_log(&mut reader, MAX_LINE_BYTES)
    } else {
        read_plain_log(&mut reader, MAX_LINE_BYTES)?
    };
    parsed.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "not a valid DeepSeek v4 session log",
        )
    })
}

/// Fast v4 header reader for discovery filtering, presence, and prior-path validation:
/// decodes only the first zstd frame or first plain line without decompressing the whole log.
pub(super) fn read_session_header(path: &Path) -> Option<SessionHeader> {
    read_session_header_result(path).ok().flatten()
}

/// Fast v4 header reader that preserves path, open, and plain-read I/O errors (`Err`)
/// and returns `Ok(None)` when the first frame or header line does not decode as v4.
pub(super) fn read_session_header_result(path: &Path) -> io::Result<Option<SessionHeader>> {
    let log_path = resolve_target_log_path(path)?;
    #[cfg(test)]
    record_file_open();
    let file = File::open(&log_path)?;
    let mut reader = BufReader::new(file);
    let line = if is_zstd_log(&log_path) {
        let Some(first_line) = decode_first_zstd_frame(&mut reader) else {
            return Ok(None);
        };
        first_line
    } else {
        let mut line = Vec::new();
        reader
            .take(MAX_HEADER_LINE_BYTES as u64)
            .read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            return Ok(None);
        }
        line.pop();
        line
    };
    let Ok(text) = std::str::from_utf8(strip_cr(&line)) else {
        return Ok(None);
    };
    Ok(parse_header(text))
}

/// Whether `path` is a regular v4 session log whose header id matches `session_id`.
pub(super) fn valid_log_for_session(path: &Path, session_id: &str) -> bool {
    is_regular_file(path) && read_session_header(path).is_some_and(|header| header.id == session_id)
}

#[cfg(test)]
pub(super) fn read_zstd_bytes(mut bytes: &[u8]) -> Option<SessionLog> {
    read_zstd_log(&mut bytes, MAX_LINE_BYTES)
}

#[cfg(test)]
pub(super) fn read_session_log_with_line_bound(
    path: &Path,
    max_line_bytes: usize,
) -> Option<SessionLog> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    if is_zstd_log(path) {
        read_zstd_log(&mut reader, max_line_bytes)
    } else {
        read_plain_log(&mut reader, max_line_bytes).ok()?
    }
}

fn resolve_target_log_path(path: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() {
        resolve_log_path(path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no DeepSeek v4 session log in directory",
            )
        })
    } else if metadata.file_type().is_file() {
        Ok(path.to_path_buf())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "DeepSeek session log path must be a regular file or directory",
        ))
    }
}

pub(super) fn is_regular_file(path: &Path) -> bool {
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

/// Decode the next non-skippable zstd frame, streaming each decoded chunk into
/// `sink` as blocks finish and verifying the frame's XXH64 checksum when present.
fn decode_next_zstd_frame(
    decoder: &mut FrameDecoder,
    reader: &mut impl BufRead,
    sink: &mut impl io::Write,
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
        if decoder.collect_to_writer(&mut *sink).is_err() {
            return FrameDecode::Torn;
        }
    }
    while decoder.can_collect() > 0 {
        if decoder.collect_to_writer(&mut *sink).is_err() {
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

/// Sink for the header-only reader: keeps line 1 up to `MAX_HEADER_LINE_BYTES` and
/// drops the rest of the first frame while its checksum is verified.
struct FirstLineSink {
    line: Vec<u8>,
    done: bool,
    oversized: bool,
}

impl FirstLineSink {
    fn new() -> Self {
        Self {
            line: Vec::new(),
            done: false,
            oversized: false,
        }
    }

    fn into_line(self) -> Option<Vec<u8>> {
        (self.done && !self.oversized).then_some(self.line)
    }
}

impl io::Write for FirstLineSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.done || self.oversized {
            return Ok(buf.len());
        }
        let (segment, line_complete) = match buf.iter().position(|&byte| byte == b'\n') {
            Some(nl) => (&buf[..nl], true),
            None => (buf, false),
        };
        if self.line.len().saturating_add(segment.len()) > MAX_HEADER_LINE_BYTES {
            self.line.clear();
            self.oversized = true;
        } else {
            self.line.extend_from_slice(segment);
            self.done = line_complete;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decode only the first non-skippable zstd frame and return its first line so
/// header checks avoid decompressing multi-frame logs or buffering large frames.
fn decode_first_zstd_frame(reader: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAX_ZSTD_WINDOW_BYTES);
    let mut sink = FirstLineSink::new();
    match decode_next_zstd_frame(&mut decoder, reader, &mut sink) {
        FrameDecode::Frame => sink.into_line(),
        FrameDecode::Eof | FrameDecode::Torn => None,
    }
}

/// Stream concatenated independent zstd frames directly into `RecordAccumulator`,
/// keeping each frame's records, header, and `next_seq` only once its XXH64
/// checksum verifies and rolling back any torn or corrupt trailing frame.
fn read_zstd_log(reader: &mut impl BufRead, max_line_bytes: usize) -> Option<SessionLog> {
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAX_ZSTD_WINDOW_BYTES);
    let mut acc = RecordAccumulator::new(max_line_bytes);

    let frame_torn = loop {
        let checkpoint = acc.checkpoint();
        match decode_next_zstd_frame(&mut decoder, reader, &mut acc) {
            FrameDecode::Frame => {
                if acc.header_failed {
                    return None;
                }
            }
            FrameDecode::Eof => break false,
            FrameDecode::Torn => {
                acc.rollback(checkpoint);
                break true;
            }
        }
    };
    acc.finish(frame_torn)
}

/// Stream a plain JSONL v4 session log line by line from `reader`, skipping
/// oversized interior lines without buffering the whole file in memory.
fn read_plain_log(
    reader: &mut impl BufRead,
    max_line_bytes: usize,
) -> io::Result<Option<SessionLog>> {
    let mut acc = RecordAccumulator::new(max_line_bytes);
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        acc.push_chunk(buf);
        let consumed = buf.len();
        reader.consume(consumed);
        if acc.header_failed {
            return Ok(None);
        }
    }
    Ok(acc.finish(false))
}

struct AccumulatorCheckpoint {
    had_header: bool,
    records_len: usize,
    next_seq: u64,
}

struct RecordAccumulator {
    header: Option<SessionHeader>,
    header_failed: bool,
    records: Vec<SessionRecord>,
    next_seq: u64,
    max_line_bytes: usize,
    pending_line: Vec<u8>,
    discarding_oversized_line: bool,
}

impl RecordAccumulator {
    fn new(max_line_bytes: usize) -> Self {
        Self {
            header: None,
            header_failed: false,
            records: Vec::new(),
            next_seq: 0,
            max_line_bytes,
            pending_line: Vec::new(),
            discarding_oversized_line: false,
        }
    }

    fn checkpoint(&self) -> AccumulatorCheckpoint {
        AccumulatorCheckpoint {
            had_header: self.header.is_some(),
            records_len: self.records.len(),
            next_seq: self.next_seq,
        }
    }

    fn rollback(&mut self, checkpoint: AccumulatorCheckpoint) {
        if !checkpoint.had_header {
            self.header = None;
        }
        self.header_failed = false;
        self.records.truncate(checkpoint.records_len);
        self.next_seq = checkpoint.next_seq;
        self.pending_line.clear();
        self.discarding_oversized_line = false;
    }

    fn push_chunk(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() && !self.header_failed {
            let (segment, line_complete) = match bytes.iter().position(|&byte| byte == b'\n') {
                Some(nl) => {
                    let segment = &bytes[..nl];
                    bytes = &bytes[nl + 1..];
                    (segment, true)
                }
                None => (std::mem::take(&mut bytes), false),
            };

            if self.discarding_oversized_line {
                if line_complete {
                    self.discarding_oversized_line = false;
                }
                continue;
            }

            if self.pending_line.len().saturating_add(segment.len()) > self.max_line_bytes {
                self.pending_line.clear();
                self.discarding_oversized_line = !line_complete;
                if self.header.is_none() {
                    self.header_failed = true;
                }
                continue;
            }

            if !line_complete {
                self.pending_line.extend_from_slice(segment);
            } else if self.pending_line.is_empty() {
                self.consume_complete_line(segment);
            } else {
                self.pending_line.extend_from_slice(segment);
                let mut line = std::mem::take(&mut self.pending_line);
                self.consume_complete_line(&line);
                line.clear();
                self.pending_line = line;
            }
        }
    }

    fn consume_complete_line(&mut self, raw_line: &[u8]) {
        let line = strip_cr(raw_line);
        if self.header.is_none() {
            match std::str::from_utf8(line).ok().and_then(parse_header) {
                Some(header) => self.header = Some(header),
                None => self.header_failed = true,
            }
            return;
        }
        if line.is_empty() || line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let Some(obj) = value.as_object() else {
            return;
        };
        let Some(event_type) = obj.get("type").and_then(Value::as_str) else {
            return;
        };
        let Some(seq) = obj.get("seq").and_then(Value::as_u64) else {
            return;
        };
        let Some(time) = obj.get("time").and_then(parse_timestamp_ms) else {
            return;
        };

        self.next_seq = self.next_seq.max(seq.saturating_add(1));

        let is_append_surface = obj.get("surfaceOp").and_then(Value::as_str) == Some("append");
        let data = obj.get("data");
        if let Some(kind) = parse_record_kind(event_type, data) {
            self.records.push(SessionRecord {
                seq,
                time,
                is_append_surface,
                kind,
            });
        }
    }

    fn finish(mut self, frame_torn: bool) -> Option<SessionLog> {
        if self.header_failed {
            return None;
        }
        let header = self.header?;
        // Only newline-terminated lines are complete; flag any torn trailing line.
        let line_torn = self.discarding_oversized_line
            || self
                .pending_line
                .iter()
                .any(|byte| !byte.is_ascii_whitespace());

        if self
            .records
            .windows(2)
            .any(|window| window[0].seq > window[1].seq)
        {
            self.records.sort_by_key(|record| record.seq);
        }

        Some(SessionLog {
            header,
            records: self.records,
            next_seq: self.next_seq,
            has_torn_tail: frame_torn || line_torn,
        })
    }
}

impl io::Write for RecordAccumulator {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.push_chunk(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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
    let origin = non_empty_str(obj.get("origin"));

    Some(SessionHeader {
        id,
        created_at,
        cwd,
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
            let wait_detail = match name.as_deref() {
                Some("ask_user_question") => {
                    obj.and_then(|obj| parse_ask_user_question_detail(obj.get("arguments")))
                }
                Some("exit_plan_mode") => {
                    obj.and_then(|obj| parse_exit_plan_mode_detail(obj.get("arguments")))
                }
                _ => None,
            };
            Some(RecordKind::ToolCall {
                call_id,
                name,
                wait_detail,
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
        "assistant/message" => {
            let obj = data.and_then(Value::as_object);
            let message = obj
                .and_then(|obj| obj.get("message"))
                .and_then(Value::as_object);
            let model = message
                .and_then(|msg| msg.get("source"))
                .and_then(Value::as_object)
                .and_then(|source| non_empty_str(source.get("model")));
            let text = message.and_then(|msg| extract_content_text(msg.get("content")));
            let usage = obj.and_then(|obj| parse_token_usage(obj.get("usage")));
            Some(RecordKind::AssistantMessage { model, text, usage })
        }
        "request/header" => {
            let config = data
                .and_then(Value::as_object)
                .and_then(|obj| obj.get("header"))
                .and_then(Value::as_object)
                .and_then(|header| header.get("config"))
                .and_then(Value::as_object);
            let model = config.and_then(|cfg| non_empty_str(cfg.get("model")));
            let reasoning_effort = config.and_then(|cfg| non_empty_str(cfg.get("reasoningEffort")));
            Some(RecordKind::RequestHeader {
                model,
                reasoning_effort,
            })
        }
        "request/context" => {
            let obj = data.and_then(Value::as_object);
            let model = obj.and_then(|obj| non_empty_str(obj.get("model")));
            let context_window = obj
                .and_then(|obj| obj.get("contextWindow"))
                .and_then(Value::as_u64)
                .filter(|&window| window > 0);
            Some(RecordKind::RequestContext {
                model,
                context_window,
            })
        }
        "model/selection" => {
            let obj = data.and_then(Value::as_object);
            let model = obj.and_then(|obj| non_empty_str(obj.get("model")));
            let reasoning_effort = obj.and_then(|obj| non_empty_str(obj.get("reasoningEffort")));
            Some(RecordKind::ModelSelection {
                model,
                reasoning_effort,
            })
        }
        "compaction/summary" => Some(RecordKind::CompactionSummary),
        "session/end-seed" => {
            let inherited = data
                .and_then(Value::as_object)
                .and_then(|obj| obj.get("inherited"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(RecordKind::SessionEndSeed { inherited })
        }
        _ => None,
    }
}

fn parse_token_usage(value: Option<&Value>) -> Option<TokenUsage> {
    let obj = value?.as_object()?;
    let input_tokens = obj.get("inputTokens").and_then(Value::as_u64)?;
    let output_tokens = match obj.get("outputTokens") {
        None | Some(Value::Null) => 0,
        Some(value) => value.as_u64()?,
    };
    let cache_read_tokens = match obj.get("cacheReadTokens") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64()?),
    };
    let cache_write_tokens = match obj.get("cacheWriteTokens") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64()?),
    };
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    })
}

pub(super) fn parse_turn_end_reason(data: Option<&Value>) -> TurnEndReason {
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

fn parse_tool_arguments(arguments: Option<&Value>) -> Option<Cow<'_, Value>> {
    match arguments? {
        Value::String(raw) => serde_json::from_str::<Value>(raw).ok().map(Cow::Owned),
        other @ Value::Object(_) => Some(Cow::Borrowed(other)),
        _ => None,
    }
}

fn parse_ask_user_question_detail(arguments: Option<&Value>) -> Option<String> {
    let args = parse_tool_arguments(arguments)?;
    let questions = crate::agents::question::questions_with_header_fallback(
        args.as_ref(),
        crate::agents::question::PreviewPolicy::None,
    )?;
    let (detail, _) = crate::agents::question::summary(&questions, questions.len(), None, None);
    detail
}

fn parse_exit_plan_mode_detail(arguments: Option<&Value>) -> Option<String> {
    let args = parse_tool_arguments(arguments)?;
    let plan = args.get("plan").and_then(Value::as_str)?;
    for raw_line in plan.lines() {
        let trimmed = raw_line.trim();
        let hashes = trimmed.bytes().take_while(|&byte| byte == b'#').count();
        if (1..=6).contains(&hashes)
            && let Some(rest) = trimmed.get(hashes..)
            && rest.starts_with([' ', '\t'])
        {
            let heading = rest.trim().trim_end_matches('#').trim();
            let collapsed = heading.split_whitespace().collect::<Vec<_>>().join(" ");
            if !collapsed.is_empty() {
                return Some(format!("Plan review: {collapsed}"));
            }
        }
    }
    None
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    let trimmed = value?.as_str()?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
