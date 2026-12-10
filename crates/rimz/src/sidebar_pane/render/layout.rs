//! Cell-width text layout for sidebar lines.

use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(super) fn text_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub(super) fn spans_width(spans: &[Span<'static>]) -> usize {
    spans.iter().map(Span::width).sum()
}

pub(super) fn trim_spans_to_width(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut remaining = width;
    let mut trimmed = Vec::new();
    for span in spans {
        if remaining == 0 {
            break;
        }
        let span_width = span.width();
        if span_width <= remaining {
            remaining -= span_width;
            trimmed.push(span);
            continue;
        }
        let content = clip(span.content.as_ref(), remaining);
        if !content.is_empty() {
            trimmed.push(Span::styled(content, span.style));
        }
        break;
    }
    trimmed
}

pub(super) fn pad_line_to(mut line: Line<'static>, width: usize) -> Line<'static> {
    line.spans = trim_spans_to_width(line.spans, width);
    let pad = width.saturating_sub(line.width());
    if pad > 0 {
        line.spans.push(Span::raw(" ".repeat(pad)));
    }
    line
}

pub(super) fn pin_right(
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    if right.is_empty() {
        return Line::from(trim_spans_to_width(left, width));
    }
    let right_width = spans_width(&right);
    let mut spans = trim_spans_to_width(left, width.saturating_sub(right_width + 1));
    // The one-cell gap separates the two sides, so it goes once the left side is
    // gone; a right side wider than the width is then cut at the pane edge.
    let gap = usize::from(!spans.is_empty());
    let padding = width
        .saturating_sub(spans_width(&spans) + right_width)
        .max(gap);
    if padding > 0 {
        spans.push(Span::raw(" ".repeat(padding)));
    }
    spans.extend(right);
    Line::from(trim_spans_to_width(spans, width))
}

pub(super) fn truncate_left(text: &str, budget: usize) -> String {
    if text_width(text) <= budget {
        return text.to_owned();
    }
    if budget == 0 {
        return String::new();
    }
    if budget == 1 {
        return "…".to_owned();
    }

    let tail_budget = budget - 1;
    let mut used = 0;
    let mut tail = Vec::new();
    for ch in text.chars().rev() {
        let width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + width > tail_budget {
            break;
        }
        used += width;
        tail.push(ch);
    }
    tail.reverse();
    format!("…{}", tail.into_iter().collect::<String>())
}

pub(super) fn ellipsize(text: &str, max_cells: usize) -> String {
    if text_width(text) <= max_cells {
        return text.to_owned();
    }
    if max_cells == 0 {
        return String::new();
    }
    format!("{}…", clip(text, max_cells - 1))
}

/// `spans` clipped from the tail to `room` cells, ending in `…` in the last
/// kept style (or the first span's style when only the ellipsis fits).
pub(super) fn ellipsize_spans(spans: Vec<Span<'static>>, room: usize) -> Vec<Span<'static>> {
    if spans_width(&spans) <= room {
        return spans;
    }
    if room == 0 {
        return Vec::new();
    }
    let fallback = spans.first().map(|span| span.style).unwrap_or_default();
    let mut kept = trim_spans_to_width(spans, room - 1);
    if let Some(last) = kept.last_mut() {
        last.content.to_mut().push('…');
    } else {
        kept.push(Span::styled("…", fallback));
    }
    kept
}

pub(super) fn ellipsize_words(text: &str, max_cells: usize) -> String {
    if text_width(text) <= max_cells {
        return text.to_owned();
    }
    if max_cells == 0 {
        return String::new();
    }
    let lines = wrap_words(text, max_cells - 1);
    format!("{}…", lines[0].trim_end_matches([',', ' ']))
}

/// Greedy word wrap to `width` columns. Words longer than the budget are hard-cut.
pub(super) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current = clip(word, width);
        } else if text_width(&current) + 1 + text_width(word) <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            current = clip(word, width);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub(super) fn clip(content: &str, width: usize) -> String {
    let mut taken = String::new();
    let mut used = 0;
    for ch in content.chars() {
        let char_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + char_width > width {
            break;
        }
        used += char_width;
        taken.push(ch);
    }
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ellipsize_returns_fitting_text_unchanged() {
        assert_eq!(ellipsize("coder", 5), "coder");
        assert_eq!(ellipsize("", 0), "");
    }

    #[test]
    fn ellipsize_clips_with_single_cell_glyph() {
        let clipped = ellipsize("claude-docsmith", 12);

        assert_eq!(clipped, "claude-docs…");
        assert_eq!(text_width(&clipped), 12);
    }

    #[test]
    fn ellipsize_handles_tiny_budgets() {
        assert_eq!(ellipsize("coder", 0), "");
        assert_eq!(ellipsize("coder", 1), "…");
    }

    #[test]
    fn ellipsize_clips_wide_chars_on_cell_boundaries() {
        let clipped = ellipsize("a漢bc", 4);

        assert_eq!(clipped, "a漢…");
        assert_eq!(text_width(&clipped), 4);
    }

    #[test]
    fn ellipsize_spans_keeps_per_span_styles_and_tiny_budgets() {
        use ratatui::style::{Modifier, Style};

        let bold = Style::new().add_modifier(Modifier::BOLD);
        let plain = Style::new();
        let make = || {
            vec![
                Span::styled("⑂ ", bold),
                Span::styled("root · ", plain),
                Span::styled("master", bold),
            ]
        };

        assert_eq!(ellipsize_spans(make(), 20), make());
        assert!(ellipsize_spans(make(), 0).is_empty());
        assert_eq!(ellipsize_spans(make(), 1), vec![Span::styled("…", bold)]);
        assert_eq!(
            ellipsize_spans(make(), 12),
            vec![
                Span::styled("⑂ ", bold),
                Span::styled("root · ", plain),
                Span::styled("ma…", bold),
            ]
        );
        assert_eq!(
            ellipsize_spans(make(), 10),
            vec![Span::styled("⑂ ", bold), Span::styled("root · …", plain),]
        );
    }

    #[test]
    fn pin_right_stays_within_the_width_when_the_right_side_fills_it() {
        let left = || vec![Span::raw("spend")];
        let text = |line: &Line<'_>| -> String {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        };

        let full = pin_right(left(), vec![Span::raw("$12.00")], 6);
        assert_eq!(text(&full), "$12.00");
        assert_eq!(full.width(), 6);

        let wider = pin_right(left(), vec![Span::raw("$123.00")], 6);
        assert_eq!(text(&wider), "$123.0");
        assert_eq!(wider.width(), 6);

        let roomy = pin_right(left(), vec![Span::raw("$1")], 10);
        assert_eq!(text(&roomy), "spend   $1");
        assert_eq!(roomy.width(), 10);
    }
}
