//! Readable value form for workflow show: turns any JSON value into aligned text with no raw JSON.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::cli::render::prose::Prose;
use crate::cli::render::{self, paint, palette};

const INPUT_FOLD_TRIGGER: usize = 20;
const INPUT_FOLD_KEEP: usize = 12;
const ONE_LINE_CAP: usize = 100;

/// Display width of a string that may contain ANSI SGR escapes.
pub(super) fn display_width(text: &str) -> usize {
    anstream::adapter::strip_str(text).to_string().width()
}

/// Clip a possibly ANSI-styled string to `max_width` display columns, appending `…` when clipped.
pub(super) fn clip_styled(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let body_width = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    let mut saw_escape = false;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'[') {
            saw_escape = true;
            let start = i;
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push_str(&text[start..i]);
            continue;
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        let cw = ch.width().unwrap_or(0);
        if used + cw > body_width {
            break;
        }
        out.push(ch);
        used += cw;
        i += ch.len_utf8();
    }
    if saw_escape {
        out.push_str(&anstyle::Reset.render().to_string());
    }
    out.push('…');
    out
}

pub(super) fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

fn is_scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
    )
}

fn is_single_line_scalar(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::String(s) => !s.contains('\n'),
        Value::Array(_) | Value::Object(_) => false,
    }
}

fn format_scalar(value: &Value) -> String {
    match value {
        Value::Null => paint(palette::faint(), "—"),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => paint(palette::faint(), "—"),
    }
}

fn format_inline_scalar_array(items: &[Value], max_width: usize) -> Option<String> {
    if items.is_empty() || !items.iter().all(is_single_line_scalar) {
        return None;
    }
    let joined = items
        .iter()
        .map(format_scalar)
        .collect::<Vec<_>>()
        .join(", ");
    (display_width(&joined) <= max_width).then_some(joined)
}

/// Greedily wrap single-line text at whitespace boundaries only. A token wider than `width`
/// (such as a path, URL, or symbol anchor) prints whole on its own line rather than splitting
/// mid-word.
pub(super) fn wrap_at_spaces(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;
    for word in text.split_whitespace() {
        let word_w = word.width();
        if current.is_empty() {
            current.push_str(word);
            current_w = word_w;
        } else if current_w + 1 + word_w <= width {
            current.push(' ');
            current.push_str(word);
            current_w += 1 + word_w;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
            current_w = word_w;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Greedily wrap single-line text that may contain ANSI SGR escapes at ASCII space boundaries
/// only. Preserves exact input when it already fits within `width`, and closes/reopens active
/// SGR sequences across line breaks.
pub(super) fn wrap_styled_at_spaces(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    if display_width(text) <= width {
        return vec![text.to_owned()];
    }
    let reset = anstyle::Reset.render().to_string();
    let mut words: Vec<(String, usize, String)> = Vec::new();
    let mut active_sgr = String::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'[') {
            let start = i;
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            let seq = &text[start..i];
            if seq == "\x1b[0m" || seq == "\x1b[m" {
                active_sgr.clear();
            } else if seq.ends_with('m') {
                active_sgr.push_str(seq);
            }
            cur.push_str(seq);
            continue;
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        i += ch.len_utf8();
        if ch.is_whitespace() {
            if !cur.is_empty() && cur_w > 0 {
                words.push((std::mem::take(&mut cur), cur_w, active_sgr.clone()));
                cur_w = 0;
            }
            continue;
        }
        if cur.is_empty() && !active_sgr.is_empty() {
            cur.push_str(&active_sgr);
        }
        cur.push(ch);
        cur_w += ch.width().unwrap_or(0);
    }
    if !cur.is_empty() && cur_w > 0 {
        words.push((cur, cur_w, active_sgr));
    }

    let mut lines = Vec::new();
    let mut line = String::new();
    let mut line_w = 0usize;
    let mut line_open_sgr = false;
    for (word, word_w, end_sgr) in words {
        if line_w == 0 {
            line.push_str(&word);
            line_w = word_w;
            line_open_sgr = !end_sgr.is_empty();
        } else if line_w + 1 + word_w <= width {
            line.push(' ');
            line.push_str(&word);
            line_w += 1 + word_w;
            line_open_sgr = !end_sgr.is_empty();
        } else {
            if line_open_sgr {
                line.push_str(&reset);
            }
            lines.push(std::mem::take(&mut line));
            line.push_str(&word);
            line_w = word_w;
            line_open_sgr = !end_sgr.is_empty();
        }
    }
    if line_w > 0 {
        if line_open_sgr {
            line.push_str(&reset);
        }
        lines.push(line);
    }
    lines
}

/// Wrap text preserving paragraph blank lines and source leading indentation.
pub(super) fn wrap_preserving_lines(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        if line.width() <= width {
            out.push(line.to_owned());
            continue;
        }
        let lead_len = line
            .find(|ch: char| !ch.is_whitespace())
            .unwrap_or(line.len());
        let lead = &line[..lead_len];
        let body = &line[lead_len..];
        let lead_w = lead.width();
        let budget = width.saturating_sub(lead_w).max(1);
        for wrapped in wrap_at_spaces(body, budget) {
            out.push(format!("{lead}{wrapped}"));
        }
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

/// Render a JSON value in full (step view Output and run view returned value).
pub(super) fn render_value(value: &Value, indent: usize, width: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    let avail = width.saturating_sub(indent).max(1);
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            vec![format!("{pad}{}", format_scalar(value))]
        }
        Value::String(s) => {
            if s.is_empty() {
                return vec![format!("{pad}{}", paint(palette::faint(), "—"))];
            }
            wrap_preserving_lines(s, avail)
                .into_iter()
                .map(|line| {
                    if line.is_empty() {
                        String::new()
                    } else {
                        format!("{pad}{line}")
                    }
                })
                .collect()
        }
        Value::Array(items) => render_array(items, indent, width),
        Value::Object(map) => render_object(map, indent, width),
    }
}

fn render_array(items: &[Value], indent: usize, width: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    let avail = width.saturating_sub(indent).max(1);
    if items.is_empty() {
        return vec![format!("{pad}{}", paint(palette::faint(), "—"))];
    }
    if let Some(inline) = format_inline_scalar_array(items, avail) {
        return vec![format!("{pad}{inline}")];
    }
    let item_indent = indent + 2;
    let item_avail = width.saturating_sub(item_indent).max(1);
    let mut out = Vec::new();
    for item in items {
        let mut lines = match item {
            Value::Object(map) if !map.is_empty() => render_object(map, item_indent, width),
            Value::Array(inner) if !inner.is_empty() => render_array(inner, item_indent, width),
            other if is_scalar(other) => {
                let text = format_scalar(other);
                if matches!(other, Value::Null) {
                    vec![format!("{pad}  {text}")]
                } else {
                    wrap_preserving_lines(&text, item_avail)
                        .into_iter()
                        .map(|line| {
                            if line.is_empty() {
                                String::new()
                            } else {
                                format!("{pad}  {line}")
                            }
                        })
                        .collect()
                }
            }
            _ => vec![format!("{pad}  {}", paint(palette::faint(), "—"))],
        };
        if let Some(first) = lines.first_mut() {
            if let Some(rest) = first.strip_prefix(&" ".repeat(item_indent)) {
                *first = format!("{pad}- {rest}");
            } else {
                *first = format!("{pad}- {}", first.trim_start());
            }
        } else {
            lines.push(format!("{pad}- {}", paint(palette::faint(), "—")));
        }
        out.extend(lines);
    }
    out
}

fn object_field_is_block(value: &Value, inline_budget: usize) -> bool {
    match value {
        Value::Object(map) => !map.is_empty(),
        Value::Array(items) => {
            !items.is_empty() && format_inline_scalar_array(items, inline_budget).is_none()
        }
        Value::String(s) => s.contains('\n'),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

fn render_object(map: &Map<String, Value>, indent: usize, width: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    if map.is_empty() {
        return vec![format!("{pad}{}", paint(palette::faint(), "—"))];
    }
    let key_w = inline_key_width(map, indent, width, |_, v, budget| {
        object_field_is_block(v, budget)
    });
    let val_indent = indent + key_w + 2;
    let val_avail = width.saturating_sub(val_indent).max(1);
    let mut out = Vec::new();
    for (key, value) in map {
        if object_field_is_block(value, val_avail) {
            out.push(format!("{pad}{}", paint(palette::muted(), key)));
            out.extend(render_value(value, indent + 2, width));
            continue;
        }
        push_inline_kv(
            &mut out, &pad, key, key_w, value, val_indent, val_avail, true,
        );
    }
    out
}

fn inline_key_width(
    map: &Map<String, Value>,
    indent: usize,
    width: usize,
    is_block: impl Fn(&str, &Value, usize) -> bool,
) -> usize {
    // First pass: estimate key_w ignoring width-sensitive fields.
    let mut key_w = map
        .iter()
        .filter(|(k, v)| !is_block(k, v, width.saturating_sub(indent + k.width() + 2).max(1)))
        .map(|(k, _)| k.width())
        .max()
        .unwrap_or(0);
    // Second pass: refine with the computed key_w.
    let refined = map
        .iter()
        .filter(|(k, v)| !is_block(k, v, width.saturating_sub(indent + key_w + 2).max(1)))
        .map(|(k, _)| k.width())
        .max()
        .unwrap_or(0);
    if refined > 0 {
        key_w = refined;
    }
    key_w
}

#[allow(clippy::too_many_arguments)]
fn push_inline_kv(
    out: &mut Vec<String>,
    pad: &str,
    key: &str,
    key_w: usize,
    value: &Value,
    val_indent: usize,
    val_avail: usize,
    wrap_text: bool,
) {
    let gap = key_w.saturating_sub(key.width()) + 2;
    let key_styled = paint(palette::muted(), key);
    let cont_pad = " ".repeat(val_indent);
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            out.push(format!(
                "{pad}{key_styled}{:gap$}{}",
                "",
                format_scalar(value)
            ));
        }
        Value::Object(_) => {
            out.push(format!(
                "{pad}{key_styled}{:gap$}{}",
                "",
                paint(palette::faint(), "—")
            ));
        }
        Value::Array(items) if items.is_empty() => {
            out.push(format!(
                "{pad}{key_styled}{:gap$}{}",
                "",
                paint(palette::faint(), "—")
            ));
        }
        Value::Array(items) => {
            let joined = format_inline_scalar_array(items, usize::MAX)
                .unwrap_or_else(|| paint(palette::faint(), "—"));
            out.push(format!("{pad}{key_styled}{:gap$}{joined}", ""));
        }
        Value::String(s) => {
            if s.is_empty() {
                out.push(format!(
                    "{pad}{key_styled}{:gap$}{}",
                    "",
                    paint(palette::faint(), "—")
                ));
                return;
            }
            if !wrap_text || s.width() <= val_avail {
                out.push(format!("{pad}{key_styled}{:gap$}{s}", ""));
                return;
            }
            let lines = wrap_at_spaces(s, val_avail);
            for (idx, line) in lines.into_iter().enumerate() {
                if idx == 0 {
                    out.push(format!("{pad}{key_styled}{:gap$}{line}", ""));
                } else {
                    out.push(format!("{cont_pad}{line}"));
                }
            }
        }
    }
}

/// Render an `Input` object keeping fields in stored order, folding long fields over 20 lines to
/// 12 unless `full`. Paths (`cwd`) and single-line `command` are never wrapped so they remain
/// copyable.
pub(super) fn render_input_object(
    value: &Value,
    indent: usize,
    width: usize,
    full: bool,
) -> Vec<String> {
    let Value::Object(map) = value else {
        return render_value(value, indent, width);
    };
    let pad = " ".repeat(indent);
    if map.is_empty() {
        return Vec::new();
    }
    let is_block = |key: &str, val: &Value, budget: usize| -> bool {
        match val {
            Value::String(s) => {
                key == "prompt" || s.contains('\n') || (key == "when" && s.width() > budget)
            }
            other => object_field_is_block(other, budget),
        }
    };
    let key_w = inline_key_width(map, indent, width, is_block);
    let val_indent = indent + key_w + 2;
    let val_avail = width.saturating_sub(val_indent).max(1);
    let block_indent = indent + 2;
    let block_pad = " ".repeat(block_indent);
    let block_avail = width.saturating_sub(block_indent).max(1);
    let mut out = Vec::new();
    for (key, val) in map {
        if is_block(key, val, val_avail) {
            out.push(format!("{pad}{}", paint(palette::muted(), key)));
            let block_lines: Vec<String> = match val {
                Value::String(s) if key == "command" => s
                    .lines()
                    .map(|line| {
                        if line.is_empty() {
                            String::new()
                        } else {
                            format!("{block_pad}{line}")
                        }
                    })
                    .collect(),
                Value::String(s) => wrap_preserving_lines(s, block_avail)
                    .into_iter()
                    .map(|line| {
                        if line.is_empty() {
                            String::new()
                        } else {
                            format!("{block_pad}{line}")
                        }
                    })
                    .collect(),
                other => render_value(other, block_indent, width),
            };
            push_possibly_folded(&mut out, block_lines, &block_pad, full);
            continue;
        }
        let wrap_text = !matches!(key.as_str(), "command" | "cwd");
        let mut field_lines = Vec::new();
        push_inline_kv(
            &mut field_lines,
            &pad,
            key,
            key_w,
            val,
            val_indent,
            val_avail,
            wrap_text,
        );
        push_possibly_folded(&mut out, field_lines, &" ".repeat(val_indent), full);
    }
    out
}

fn push_possibly_folded(out: &mut Vec<String>, lines: Vec<String>, fold_pad: &str, full: bool) {
    if !full && lines.len() > INPUT_FOLD_TRIGGER {
        let remaining = lines.len() - INPUT_FOLD_KEEP;
        out.extend(lines.into_iter().take(INPUT_FOLD_KEEP));
        out.push(format!(
            "{fold_pad}{}",
            paint(
                palette::faint(),
                &format!(
                    "… +{remaining} {} · --full shows them",
                    plural(remaining, "line", "lines")
                )
            )
        ));
    } else {
        out.extend(lines);
    }
}

/// Render a JSON value in compact run-view form (at most 2 wrapped lines; nested objects and
/// arrays stay collapsed to field/item counts).
pub(super) fn render_compact_value(value: &Value, width: usize) -> Vec<String> {
    let width = width.max(1);
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => vec![format_scalar(value)],
        Value::String(s) => render_text_preview(s, width),
        Value::Array(items) => {
            if items.is_empty() {
                return vec![paint(palette::faint(), "—")];
            }
            if items.iter().all(is_single_line_scalar) {
                let joined = items
                    .iter()
                    .map(format_scalar)
                    .collect::<Vec<_>>()
                    .join(", ");
                if display_width(&joined) <= width {
                    return vec![joined];
                }
            }
            cap_two_lines(render_array(items, 0, width), width)
        }
        Value::Object(map) => render_compact_object(map, width),
    }
}

fn render_compact_object(map: &Map<String, Value>, width: usize) -> Vec<String> {
    if map.is_empty() {
        return vec![paint(palette::faint(), "—")];
    }
    let total_fields = map.len();
    let preview_keys: Vec<(&String, &Value)> = map.iter().take(2).collect();
    let key_w = preview_keys
        .iter()
        .map(|(k, _)| k.width())
        .max()
        .unwrap_or(0);
    let val_indent = key_w + 2;
    let val_avail = width.saturating_sub(val_indent).max(1);

    let mut lines = Vec::new();
    let mut fields_rendered = 0usize;
    let mut extra_value_lines = 0usize;

    for (key, value) in &preview_keys {
        if lines.len() >= 2 {
            break;
        }
        fields_rendered += 1;
        let gap = key_w.saturating_sub(key.width()) + 2;
        let key_styled = paint(palette::muted(), key);
        let cont_pad = " ".repeat(val_indent);
        let value_lines = compact_field_lines(value, val_avail);
        let room = 2 - lines.len();
        if value_lines.len() > room {
            extra_value_lines += value_lines.len() - room;
        }
        for (idx, line) in value_lines.into_iter().take(room).enumerate() {
            if idx == 0 {
                lines.push(format!("{key_styled}{:gap$}{line}", ""));
            } else {
                lines.push(format!("{cont_pad}{line}"));
            }
        }
    }

    let unshown_fields = total_fields.saturating_sub(fields_rendered);
    if unshown_fields > 0 {
        let suffix_text = format!(
            "  +{unshown_fields} more {}",
            plural(unshown_fields, "field", "fields")
        );
        attach_suffix(&mut lines, &suffix_text, width, extra_value_lines > 0);
    } else if extra_value_lines > 0 {
        let suffix_text = format!(
            "  +{extra_value_lines} more {}",
            plural(extra_value_lines, "line", "lines")
        );
        attach_suffix(&mut lines, &suffix_text, width, true);
    }
    lines
}

fn compact_field_lines(value: &Value, width: usize) -> Vec<String> {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => vec![format_scalar(value)],
        Value::Object(child) => vec![format!(
            "{} {}",
            child.len(),
            plural(child.len(), "field", "fields")
        )],
        Value::Array(items) => {
            if let Some(inline) = format_inline_scalar_array(items, width) {
                vec![inline]
            } else {
                vec![format!(
                    "{} {}",
                    items.len(),
                    plural(items.len(), "item", "items")
                )]
            }
        }
        Value::String(s) => {
            if s.trim().is_empty() {
                return vec![paint(palette::faint(), "—")];
            }
            wrap_preserving_lines(s, width)
                .into_iter()
                .filter(|line| !line.is_empty())
                .collect()
        }
    }
}

/// Render Markdown in light mode capped to 2 wrapped non-empty lines with a faint `+N more lines`
/// suffix when lines remain.
pub(super) fn render_markdown_preview(text: &str, width: usize) -> Vec<String> {
    let lines: Vec<String> = Prose::Light
        .lines(text, width.max(1))
        .into_iter()
        .filter(|line| {
            !anstream::adapter::strip_str(line)
                .to_string()
                .trim()
                .is_empty()
        })
        .collect();
    cap_two_lines(lines, width.max(1))
}

/// Render plain text lines capped to 2 wrapped non-empty lines with a faint `+N more lines`
/// suffix when lines remain.
pub(super) fn render_text_preview(text: &str, width: usize) -> Vec<String> {
    let lines: Vec<String> = wrap_preserving_lines(text, width.max(1))
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect();
    cap_two_lines(lines, width.max(1))
}

pub(super) fn cap_two_lines(mut lines: Vec<String>, width: usize) -> Vec<String> {
    if lines.len() <= 2 {
        return lines;
    }
    let extra = lines.len() - 2;
    lines.truncate(2);
    let suffix_text = format!("  +{extra} more {}", plural(extra, "line", "lines"));
    attach_suffix(&mut lines, &suffix_text, width, false);
    lines
}

fn attach_suffix(lines: &mut [String], suffix_text: &str, width: usize, force_ellipsis: bool) {
    let Some(last) = lines.last_mut() else {
        return;
    };
    let suffix_w = suffix_text.width();
    let suffix_styled = paint(palette::faint(), suffix_text);
    let last_w = display_width(last);
    if !force_ellipsis && last_w + suffix_w <= width {
        last.push_str(&suffix_styled);
        return;
    }
    if last_w > width {
        // An unbreakable token (path, URL) already exceeded `width`; keep it whole.
        if force_ellipsis {
            last.push('…');
        }
        last.push_str(&suffix_styled);
        return;
    }
    let budget = width.saturating_sub(suffix_w);
    if budget == 0 {
        *last = clip_styled(last, width);
        return;
    }
    let clipped = if last_w <= budget && force_ellipsis {
        let room = budget.saturating_sub(1);
        if last_w <= room {
            format!("{last}…")
        } else {
            clip_styled(last, budget)
        }
    } else {
        clip_styled(last, budget)
    };
    *last = format!("{clipped}{suffix_styled}");
}

/// Render watch readings in `key=value` grammar, wrapped at pair boundaries and never cut.
pub(super) fn render_watch_readings(
    prefix: Option<&str>,
    readings: &BTreeMap<String, Option<String>>,
    width: usize,
) -> Vec<String> {
    let width = width.max(1);
    let mut tokens = Vec::new();
    if let Some(prefix) = prefix {
        tokens.push(prefix.to_owned());
    }
    for (key, val) in readings {
        let value_part = match val {
            Some(v) => v.clone(),
            None => paint(palette::faint(), "—"),
        };
        tokens.push(format!("{key}={value_part}"));
    }
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;
    for token in tokens {
        let tok_w = display_width(&token);
        if current_w == 0 {
            current = token;
            current_w = tok_w;
        } else if current_w + 2 + tok_w <= width {
            current.push_str("  ");
            current.push_str(&token);
            current_w += 2 + tok_w;
        } else {
            lines.push(current);
            current = token;
            current_w = tok_w;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Render any JSON value in the readable compact form on a single plain line (no raw JSON),
/// for `rimz workflow wait`'s `done →` line.
pub(in crate::cli) fn render_one_line_value(value: &Value) -> String {
    match value {
        Value::Null => "—".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let lines: Vec<String> = s
                .lines()
                .map(|line| line.strip_suffix('\r').unwrap_or(line).trim().to_owned())
                .filter(|line| !line.is_empty())
                .collect();
            let Some(first) = lines.first() else {
                return "—".to_owned();
            };
            let first = render::one_line(first);
            let extra = lines.len().saturating_sub(1);
            if extra > 0 {
                let suffix = format!("  +{extra} more {}", plural(extra, "line", "lines"));
                append_plain_suffix(&first, &suffix, ONE_LINE_CAP)
            } else {
                render::clip_to_width(&first, ONE_LINE_CAP)
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                return "—".to_owned();
            }
            if items.iter().all(is_single_line_scalar) {
                let joined = items
                    .iter()
                    .map(format_plain_scalar)
                    .collect::<Vec<_>>()
                    .join(", ");
                if joined.width() <= ONE_LINE_CAP {
                    return joined;
                }
            }
            format!("{} {}", items.len(), plural(items.len(), "item", "items"))
        }
        Value::Object(map) => {
            if map.is_empty() {
                return "—".to_owned();
            }
            let total = map.len();
            let shown = total.min(2);
            let parts: Vec<String> = map
                .iter()
                .take(shown)
                .map(|(k, v)| format!("{k} {}", format_compact_one_line_field(v)))
                .collect();
            let body = parts.join(" · ");
            let extra = total.saturating_sub(shown);
            if extra > 0 {
                let suffix = format!("  +{extra} more {}", plural(extra, "field", "fields"));
                append_plain_suffix(&body, &suffix, ONE_LINE_CAP)
            } else {
                render::clip_to_width(&body, ONE_LINE_CAP)
            }
        }
    }
}

fn format_plain_scalar(value: &Value) -> String {
    match value {
        Value::Null => "—".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => render::one_line(s),
        Value::Array(_) | Value::Object(_) => "—".to_owned(),
    }
}

fn format_compact_one_line_field(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => format_plain_scalar(value),
        Value::Object(child) => {
            format!("{} {}", child.len(), plural(child.len(), "field", "fields"))
        }
        Value::Array(items) => {
            if items.is_empty() {
                return "—".to_owned();
            }
            if items.iter().all(is_single_line_scalar) {
                let joined = items
                    .iter()
                    .map(format_plain_scalar)
                    .collect::<Vec<_>>()
                    .join(", ");
                if joined.width() <= 40 {
                    return joined;
                }
            }
            format!("{} {}", items.len(), plural(items.len(), "item", "items"))
        }
        Value::String(s) => s
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line).trim())
            .find(|line| !line.is_empty())
            .map(render::one_line)
            .unwrap_or_else(|| "—".to_owned()),
    }
}

fn append_plain_suffix(body: &str, suffix: &str, cap: usize) -> String {
    if body.width() + suffix.width() <= cap {
        return format!("{body}{suffix}");
    }
    let budget = cap.saturating_sub(suffix.width());
    if budget == 0 {
        return render::clip_to_width(body, cap);
    }
    format!("{}{suffix}", render::clip_to_width(body, budget))
}
