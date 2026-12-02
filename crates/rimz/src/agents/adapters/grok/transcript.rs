//! Grok Build 2.0.x unified transcript JSONL parsing (`agent-transcripts`).

use std::path::Path;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use serde::Deserialize;
use serde_json::Value;

use crate::agents::transcript_fs::read_transcript_tail;
use crate::agents::{TranscriptMessage, TranscriptRole, sanitize_user_prompt};

#[derive(Deserialize)]
struct TranscriptRow {
    role: Option<String>,
    message: Option<RowMessage>,
}

#[derive(Deserialize)]
struct RowMessage {
    content: Option<Value>,
}

pub(super) fn parse_messages(lines: &str) -> Vec<TranscriptMessage> {
    lines
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(parse_row)
        .collect()
}

pub(super) fn parse_assistant_suffix(new_lines: &str) -> Vec<String> {
    parse_messages(new_lines)
        .into_iter()
        .filter(|message| message.role == TranscriptRole::Assistant)
        .map(|message| message.text)
        .collect()
}

/// Latest visible assistant reply from a unified transcript. Reads the bounded
/// tail first and falls back to the full file only when the tail contains no
/// assistant text (for example after large tool-use blocks); `/rewind` rewrites
/// the transcript shorter in place, so reading current file bytes stays safe.
pub(super) fn last_assistant_message(path: &Path) -> Option<String> {
    if let Some(tail) = read_transcript_tail(path)
        && let Some(message) = last_assistant_in(&tail)
    {
        return Some(message);
    }
    let full = std::fs::read_to_string(path).ok()?;
    last_assistant_in(&full)
}

fn last_assistant_in(lines: &str) -> Option<String> {
    lines.lines().rev().find_map(|line| {
        let message = parse_row(line)?;
        (message.role == TranscriptRole::Assistant).then_some(message.text)
    })
}

fn parse_row(line: &str) -> Option<TranscriptMessage> {
    let row: TranscriptRow = serde_json::from_str(line).ok()?;
    let role = row.role.as_deref()?;
    let content = row.message?.content?;
    let raw_text = visible_text(&content)?;
    match role {
        "user" => {
            let (at, stripped) = strip_leading_timestamp(&raw_text);
            let text = sanitize_user_prompt(Some(stripped))?;
            Some(TranscriptMessage {
                role: TranscriptRole::User,
                at,
                text,
            })
        }
        "assistant" => Some(TranscriptMessage {
            role: TranscriptRole::Assistant,
            at: None,
            text: raw_text,
        }),
        _ => None,
    }
}

fn visible_text(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn strip_leading_timestamp(raw: &str) -> (Option<Timestamp>, &str) {
    let trimmed = raw.trim_start();
    let Some(rest) = trimmed.strip_prefix("<timestamp>") else {
        return (None, raw);
    };
    let Some((stamp, after)) = rest.split_once("</timestamp>") else {
        return (None, raw);
    };
    (parse_user_timestamp(stamp.trim()), after.trim_start())
}

/// Parse a user-message `<timestamp>` tag: RFC 3339 / ISO-8601 first, then
/// Grok 2.0.6's `Intl.DateTimeFormat` local form such as
/// `Tuesday, Dec 1, 2026, 9:10 AM (UTC-6)` or `Wednesday, Dec 2, 2026, 12:00 AM (UTC)`.
pub(super) fn parse_user_timestamp(raw: &str) -> Option<Timestamp> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ts) = trimmed.parse::<Timestamp>() {
        return Some(ts);
    }
    let normalized = trimmed
        .replace(['\u{202f}', '\u{00a0}'], " ")
        .replace('\u{2212}', "-");
    let (local_part, tz_part) = normalized.strip_suffix(')')?.rsplit_once('(')?;
    let offset = parse_utc_offset(tz_part.trim())?;
    let dt = parse_intl_local_datetime(local_part.trim())?;
    offset.to_timestamp(dt).ok()
}

fn parse_utc_offset(raw: &str) -> Option<Offset> {
    let rest = raw
        .strip_prefix("UTC")
        .or_else(|| raw.strip_prefix("GMT"))?;
    if rest.is_empty() {
        return Some(Offset::UTC);
    }
    let (sign, digits) = if let Some(rest) = rest.strip_prefix('+') {
        (1_i32, rest)
    } else {
        (-1_i32, rest.strip_prefix('-')?)
    };
    let (hours, minutes) = match digits.split_once(':') {
        Some((h, m)) => (parse_ascii_u8(h)?, parse_ascii_u8(m)?),
        None => (parse_ascii_u8(digits)?, 0),
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    Offset::from_seconds(sign * (i32::from(hours) * 3600 + i32::from(minutes) * 60)).ok()
}

fn parse_ascii_u8(raw: &str) -> Option<u8> {
    (!raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| raw.parse::<u8>().ok())
        .flatten()
}

fn parse_intl_local_datetime(raw: &str) -> Option<DateTime> {
    // Expected comma-separated parts:
    // `[Weekday,] <Month> <Day>, <Year>, <Time>` or `[Weekday,] <Month> <Day>, <Year> at <Time>`.
    let parts = raw
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let (month_day, year_str, time_str) = match parts.as_slice() {
        [_weekday, month_day, year, time] => (*month_day, *year, *time),
        [_weekday, month_day, year_at_time] if year_at_time.contains(" at ") => {
            let (year, time) = year_at_time.split_once(" at ")?;
            (*month_day, year.trim(), time.trim())
        }
        [month_day, year, time] => (*month_day, *year, *time),
        [month_day, year_at_time] => {
            let (year, time) = year_at_time.split_once(" at ")?;
            (*month_day, year.trim(), time.trim())
        }
        _ => return None,
    };
    let mut md = month_day.split_whitespace();
    let month = parse_month(md.next()?)?;
    let day = md.next()?.parse::<i8>().ok()?;
    if md.next().is_some() {
        return None;
    }
    let year = year_str.parse::<i16>().ok()?;
    let (hour, minute, second) = parse_clock(time_str)?;
    let date = jiff::civil::Date::new(year, month, day).ok()?;
    let time = jiff::civil::Time::new(hour, minute, second, 0).ok()?;
    Some(DateTime::from_parts(date, time))
}

fn parse_month(word: &str) -> Option<i8> {
    let word = word.trim_end_matches('.');
    match word.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_clock(raw: &str) -> Option<(i8, i8, i8)> {
    let mut tokens = raw.split_whitespace();
    let clock = tokens.next()?;
    let meridiem = tokens.next();
    if tokens.next().is_some() {
        return None;
    }
    let mut segments = clock.split(':');
    let mut hour = segments.next()?.parse::<i8>().ok()?;
    let minute = segments.next()?.parse::<i8>().ok()?;
    let second = match segments.next() {
        Some(sec) => sec.parse::<i8>().ok()?,
        None => 0,
    };
    if segments.next().is_some() {
        return None;
    }
    if let Some(meridiem) = meridiem {
        if !(1..=12).contains(&hour) {
            return None;
        }
        match meridiem.to_ascii_uppercase().as_str() {
            "AM" => {
                if hour == 12 {
                    hour = 0;
                }
            }
            "PM" => {
                if hour != 12 {
                    hour += 12;
                }
            }
            _ => return None,
        }
    }
    Some((hour, minute, second))
}

#[cfg(test)]
#[path = "tests/transcript.rs"]
mod tests;
