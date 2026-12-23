use std::fmt::Write as _;
use std::io::{self, Write};

use jiff::Timestamp;
use rimz::config::{GlyphRole, ThemeConfig, ThemeMode};
use rimz::harness::launch::HibernateHoldRequest;
use rimz::ids::PaneId;
use rimz::theme::{Palette, Tone, resolve_provider_brand, theme_glyphs};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Text column offset from the block's left edge, kept fixed whether the leading
/// glyph occupies one cell or two.
const TEXT_COL: usize = 3;
const TINY_MAX_ROWS: u16 = 2;
const TINY_MIN_COLS: u16 = 24;
const SHORT_FULL_MIN_ROWS: u16 = 7;
const SHORT_DETAILS_MIN_ROWS: u16 = 4;
const MAX_ERROR_LINES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HoldTheme {
    pub(super) no_color: bool,
    pub(super) cool: Tone,
    pub(super) brand: Tone,
    pub(super) body: Tone,
    pub(super) muted: Tone,
    pub(super) faint: Tone,
    pub(super) alarm: Tone,
    pub(super) hibernating_glyph: String,
    pub(super) seam_glyph: String,
}

impl HoldTheme {
    /// Resolve the hold's colors and glyphs directly from `$RIMZ_HOME/theme.toml`
    /// through the shared theme core without loading the full machine config or
    /// populating the bundled scheme catalog.
    pub(super) fn load(kind: &str) -> Self {
        let no_color = rimz::tui::no_color();
        let theme = ThemeConfig::load_lenient();
        let mode = theme.effective_theme_mode();
        let truecolor = !no_color && matches!(mode, ThemeMode::Auto) && rimz::tui::truecolor();
        Self::from_config(&theme, kind, truecolor, no_color)
    }

    pub(super) fn from_config(
        theme: &ThemeConfig,
        kind: &str,
        truecolor: bool,
        no_color: bool,
    ) -> Self {
        let depth = theme.effective_theme_mode().depth(truecolor);
        let palette = Palette::resolve(theme, depth);
        let glyphs = theme_glyphs(theme);
        let brand = resolve_provider_brand(kind, &theme.providers).tone(&palette);
        Self {
            no_color,
            cool: palette.cool,
            brand,
            body: palette.body,
            muted: palette.muted,
            faint: palette.faint,
            alarm: palette.alarm,
            hibernating_glyph: glyphs(GlyphRole::CardHibernating),
            seam_glyph: glyphs(GlyphRole::Seam),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HoldState {
    pub(super) handle: String,
    pub(super) kind: String,
    pub(super) hibernated_age: Option<String>,
    pub(super) reclaimed: Option<String>,
    pub(super) wake_error: Option<String>,
    pub(super) next_try: Option<String>,
    pub(super) show_address: String,
}

impl HoldState {
    pub(super) fn from_request(
        request: &HibernateHoldRequest,
        own_pane: &PaneId,
        now: Timestamp,
    ) -> Self {
        let handle = sanitize_single_line(
            request
                .handle
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or(request.kind.as_str()),
        );
        let kind = sanitize_single_line(request.kind.as_str());
        let hibernated_age = request.since.map(|ts| rimz::theme::fmt::age_short(ts, now));
        let reclaimed = (request.reclaimed_bytes > 0)
            .then(|| rimz::theme::fmt::fmt_bytes(request.reclaimed_bytes));
        let wake_error = request
            .wake_error
            .as_deref()
            .map(sanitize_single_line)
            .filter(|value| !value.is_empty());
        let next_try =
            crate::cli::render::minutes_until(request.wake_retry.map(|retry| retry.next_at), now);
        // Always point `rimz agents show` at this pane's id: it is unique,
        // channel-agnostic, and never shadowed by a team seat sharing the
        // agent's launch name as a role.
        let show_address = own_pane.to_string();
        Self {
            handle,
            kind,
            hibernated_age,
            reclaimed,
            wake_error,
            next_try,
            show_address,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Style {
    CoolBold,
    BrandBold,
    Body,
    Muted,
    Faint,
    AlarmBold,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) text: String,
    pub(super) style: Style,
}

fn span(text: impl Into<String>, style: Style) -> Span {
    Span {
        text: text.into(),
        style,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PositionedLine {
    /// 0-based terminal column.
    pub(super) col: u16,
    /// 0-based terminal row.
    pub(super) row: u16,
    pub(super) spans: Vec<Span>,
}

impl PositionedLine {
    #[cfg(test)]
    pub(super) fn plain_text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScreenLayout {
    pub(super) block_col: u16,
    pub(super) block_row: u16,
    pub(super) lines: Vec<PositionedLine>,
}

/// Logical line within the centered block before origin coordinates are applied.
#[derive(Clone, Debug)]
struct BlockLine {
    /// Column offset from `block_col` (`0` for glyph lines, `TEXT_COL` for indented lines).
    offset: usize,
    /// Empty `spans` represents a blank vertical spacer row (emits no cursor write).
    spans: Vec<Span>,
}

impl BlockLine {
    fn blank() -> Self {
        Self {
            offset: 0,
            spans: Vec::new(),
        }
    }

    fn width(&self) -> usize {
        if self.spans.is_empty() {
            0
        } else {
            self.offset + spans_width(&self.spans)
        }
    }
}

pub(super) fn layout_rest_screen(
    cols: u16,
    rows: u16,
    state: &HoldState,
    theme: &HoldTheme,
) -> ScreenLayout {
    if cols == 0 || rows == 0 {
        return ScreenLayout {
            block_col: 0,
            block_row: 0,
            lines: Vec::new(),
        };
    }
    if rows <= TINY_MAX_ROWS || cols < TINY_MIN_COLS {
        return layout_tiny_rest(cols, rows, state, theme);
    }

    let max_block_width = max_block_width(cols);
    let max_text_width = max_block_width.saturating_sub(TEXT_COL).max(1);

    let headline = build_headline(
        &theme.hibernating_glyph,
        &state.handle,
        " is hibernating",
        max_block_width,
    );
    let details = build_details(state, &theme.seam_glyph, max_text_width);

    let block_lines = match state.wake_error.as_deref() {
        None => build_resting_block(rows, headline, details, &state.kind, max_text_width),
        Some(reason) => build_error_block(
            rows,
            headline,
            details,
            reason,
            state.next_try.as_deref(),
            &state.show_address,
            max_text_width,
        ),
    };
    center_block(cols, rows, block_lines)
}

pub(super) fn layout_waking_screen(
    cols: u16,
    rows: u16,
    state: &HoldState,
    theme: &HoldTheme,
) -> ScreenLayout {
    if cols == 0 || rows == 0 {
        return ScreenLayout {
            block_col: 0,
            block_row: 0,
            lines: Vec::new(),
        };
    }
    if rows <= TINY_MAX_ROWS || cols < TINY_MIN_COLS {
        return layout_tiny_waking(cols, rows, state, theme);
    }

    // Place the waking block at the resting block's origin so the headline stays
    // in place across the alternate-to-main screen transition.
    let rest = layout_rest_screen(cols, rows, state, theme);
    let waking_row = rest.block_row.min(rows.saturating_sub(2));
    let sub_text = format!("resuming its {} session…", state.kind);
    let headline = build_headline(
        &theme.hibernating_glyph,
        &state.handle,
        " is waking",
        max_block_width(cols),
    );
    let needed = spans_width(&headline.spans).max(TEXT_COL + text_width(&sub_text));
    let waking_col = rest
        .block_col
        .min(cols.saturating_sub(needed.min(usize::from(cols)) as u16));

    let sub_col = waking_col.saturating_add(TEXT_COL as u16);
    let max_sub = usize::from(cols.saturating_sub(sub_col));
    let sub_spans = truncate_spans_ellipsis(&[span(sub_text, Style::Muted)], max_sub);

    ScreenLayout {
        block_col: waking_col,
        block_row: waking_row,
        lines: vec![
            PositionedLine {
                col: waking_col,
                row: waking_row,
                spans: headline.spans,
            },
            PositionedLine {
                col: sub_col,
                row: waking_row + 1,
                spans: sub_spans,
            },
        ],
    }
}

pub(super) fn render_layout_ansi(layout: &ScreenLayout, theme: &HoldTheme) -> String {
    if layout.lines.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for line in &layout.lines {
        let _ = write!(out, "\x1b[{};{}H", line.row + 1, line.col + 1);
        for span in &line.spans {
            if span.text.is_empty() {
                continue;
            }
            let styled = write_sgr(&mut out, span.style, theme);
            out.push_str(&span.text);
            if styled {
                out.push_str("\x1b[0m");
            }
        }
    }
    out
}

/// Reset terminal modes on both screens, enter the alternate screen, hide the
/// cursor, and draw the initial rest screen when the pane has a non-zero size.
pub(super) fn write_hold_start(
    w: &mut impl Write,
    size: (u16, u16),
    state: &HoldState,
    theme: &HoldTheme,
) -> io::Result<()> {
    let mut buf = Vec::with_capacity(512);
    super::push_hold_terminal_mode_reset(&mut buf);
    buf.extend_from_slice(b"\x1b[?1049h\x1b[?25l");
    append_rest_frame(&mut buf, size, state, theme);
    w.write_all(&buf)?;
    w.flush()
}

/// Redraw the rest screen on the active alternate screen. Does nothing at 0x0.
pub(super) fn write_rest_frame(
    w: &mut impl Write,
    size: (u16, u16),
    state: &HoldState,
    theme: &HoldTheme,
) -> io::Result<()> {
    if size.0 == 0 || size.1 == 0 {
        return Ok(());
    }
    let mut buf = Vec::with_capacity(512);
    append_rest_frame(&mut buf, size, state, theme);
    w.write_all(&buf)?;
    w.flush()
}

/// Re-enter the alternate screen after an in-hold resume failure and draw the
/// error state.
pub(super) fn write_reenter_rest_frame(
    w: &mut impl Write,
    size: (u16, u16),
    state: &HoldState,
    theme: &HoldTheme,
) -> io::Result<()> {
    let mut buf = Vec::with_capacity(512);
    buf.extend_from_slice(b"\x1b[?1049h\x1b[?25l");
    append_rest_frame(&mut buf, size, state, theme);
    w.write_all(&buf)?;
    w.flush()
}

/// Leave the alternate screen, scroll the prior main-screen frame into history
/// with one newline per row (never a full-screen erase), draw the waking block
/// at the resting block's rows, park the cursor at column 1 of the last row,
/// and show the cursor before handing off to the resumed provider.
pub(super) fn write_waking_frame(
    w: &mut impl Write,
    size: (u16, u16),
    state: &HoldState,
    theme: &HoldTheme,
) -> io::Result<()> {
    let (cols, rows) = size;
    let mut buf = String::with_capacity(256);
    buf.push_str("\x1b[?1049l");
    if cols > 0 && rows > 0 {
        let _ = write!(buf, "\x1b[{rows};1H");
        for _ in 0..rows {
            buf.push('\n');
        }
        let waking = layout_waking_screen(cols, rows, state, theme);
        buf.push_str(&render_layout_ansi(&waking, theme));
        let _ = write!(buf, "\x1b[{rows};1H");
    }
    buf.push_str("\x1b[?25h");
    w.write_all(buf.as_bytes())?;
    w.flush()
}

/// Best-effort cleanup when the hold closes without resuming a provider.
pub(super) fn write_hold_close(w: &mut impl Write) -> io::Result<()> {
    w.write_all(b"\x1b[?1049l\x1b[?25h")?;
    w.flush()
}

fn append_rest_frame(buf: &mut Vec<u8>, size: (u16, u16), state: &HoldState, theme: &HoldTheme) {
    let (cols, rows) = size;
    if cols == 0 || rows == 0 {
        return;
    }
    let layout = layout_rest_screen(cols, rows, state, theme);
    if layout.lines.is_empty() {
        return;
    }
    buf.extend_from_slice(b"\x1b[2J");
    buf.extend_from_slice(render_layout_ansi(&layout, theme).as_bytes());
}

fn headline_head(glyph: &str, gap: impl Into<String>, handle: &str, suffix: &str) -> Vec<Span> {
    vec![
        span(glyph, Style::CoolBold),
        span(gap, Style::Body),
        span(handle, Style::BrandBold),
        span(suffix, Style::Body),
    ]
}

fn layout_tiny_rest(cols: u16, rows: u16, state: &HoldState, theme: &HoldTheme) -> ScreenLayout {
    let max_width = usize::from(cols);
    let mut lines = Vec::new();
    match state.wake_error.as_deref() {
        None => {
            let mut spans = headline_head(
                &theme.hibernating_glyph,
                " ",
                &state.handle,
                " hibernating ",
            );
            spans.push(span(theme.seam_glyph.as_str(), Style::Faint));
            spans.push(span(" key or focus wakes", Style::Muted));
            lines.push(PositionedLine {
                col: 0,
                row: 0,
                spans: clip_spans(&spans, max_width),
            });
        }
        Some(reason) => {
            let (prefix, body) = error_prefix_and_body(reason);
            let err_spans = clip_spans(
                &[
                    span(format!("! {prefix}"), Style::AlarmBold),
                    span(format!(" {body}"), Style::Body),
                ],
                max_width,
            );
            if rows == 1 {
                lines.push(PositionedLine {
                    col: 0,
                    row: 0,
                    spans: err_spans,
                });
            } else {
                let head =
                    headline_head(&theme.hibernating_glyph, " ", &state.handle, " hibernating");
                lines.push(PositionedLine {
                    col: 0,
                    row: 0,
                    spans: clip_spans(&head, max_width),
                });
                lines.push(PositionedLine {
                    col: 0,
                    row: 1,
                    spans: err_spans,
                });
            }
        }
    }
    ScreenLayout {
        block_col: 0,
        block_row: 0,
        lines,
    }
}

fn layout_tiny_waking(cols: u16, rows: u16, state: &HoldState, theme: &HoldTheme) -> ScreenLayout {
    let max_width = usize::from(cols);
    let head = headline_head(&theme.hibernating_glyph, " ", &state.handle, " is waking");
    let mut lines = vec![PositionedLine {
        col: 0,
        row: 0,
        spans: clip_spans(&head, max_width),
    }];
    if rows >= 2 {
        let indent = " ".repeat(text_width(&theme.hibernating_glyph) + 1);
        let sub = clip_spans(
            &[span(
                format!("{indent}resuming its {} session…", state.kind),
                Style::Muted,
            )],
            max_width,
        );
        lines.push(PositionedLine {
            col: 0,
            row: 1,
            spans: sub,
        });
    }
    ScreenLayout {
        block_col: 0,
        block_row: 0,
        lines,
    }
}

/// The widest block a pane of `cols` columns holds inside its side margins.
fn max_block_width(cols: u16) -> usize {
    let margin = if cols >= 28 { 2 } else { 1 };
    usize::from(cols).saturating_sub(2 * margin)
}

fn build_headline(glyph: &str, handle: &str, suffix: &str, max_width: usize) -> BlockLine {
    let gap = glyph_prefix_spaces(glyph);
    let full = headline_head(glyph, gap.as_str(), handle, suffix);
    if spans_width(&full) <= max_width {
        return BlockLine {
            offset: 0,
            spans: full,
        };
    }
    // Shorten the handle with an ellipsis before touching the state word;
    // drop the state word only when no prefix of the handle fits beside it.
    let reserved = text_width(glyph) + text_width(&gap) + text_width(suffix);
    if let Some(handle_budget) = max_width.checked_sub(reserved)
        && handle_budget >= 2
    {
        let (prefix, _) = take_prefix_cells(handle, handle_budget - 1);
        let prefix = prefix.trim_end();
        if !prefix.is_empty() {
            let shortened = format!("{prefix}…");
            return BlockLine {
                offset: 0,
                spans: headline_head(glyph, gap, &shortened, suffix),
            };
        }
    }
    let without_suffix = vec![
        span(glyph, Style::CoolBold),
        span(gap, Style::Body),
        span(handle, Style::BrandBold),
    ];
    BlockLine {
        offset: 0,
        spans: truncate_spans_ellipsis(&without_suffix, max_width),
    }
}

fn build_details(state: &HoldState, seam: &str, max_text_width: usize) -> BlockLine {
    let base = format!("{} session saved", state.kind);
    let hibernated = state
        .hibernated_age
        .as_deref()
        .map(|age| format!("hibernated {age} ago"));
    let reclaimed = state
        .reclaimed
        .as_deref()
        .map(|bytes| format!("{bytes} reclaimed"));

    let mut segments: Vec<String> = vec![base];
    if let Some(seg) = hibernated {
        segments.push(seg);
    }
    if let Some(seg) = reclaimed {
        segments.push(seg);
    }

    loop {
        let spans = join_detail_segments(&segments, seam);
        if spans_width(&spans) <= max_text_width || segments.len() == 1 {
            return BlockLine {
                offset: TEXT_COL,
                spans: truncate_spans_ellipsis(&spans, max_text_width),
            };
        }
        segments.pop();
    }
}

fn join_detail_segments(segments: &[String], seam: &str) -> Vec<Span> {
    let mut spans = Vec::with_capacity(segments.len() * 4);
    for (idx, seg) in segments.iter().enumerate() {
        if idx > 0 {
            spans.push(span(" ", Style::Muted));
            spans.push(span(seam, Style::Faint));
            spans.push(span(" ", Style::Muted));
        }
        spans.push(span(seg.as_str(), Style::Muted));
    }
    spans
}

fn build_resting_block(
    rows: u16,
    headline: BlockLine,
    details: BlockLine,
    kind: &str,
    max_text_width: usize,
) -> Vec<BlockLine> {
    let hint1_spans = [
        span("Focus this pane", Style::Body),
        span(" or ", Style::Muted),
        span("press any key", Style::Body),
        span(" to wake it.", Style::Muted),
    ];
    let hint2_spans = [span(
        format!("The key that wakes it is not sent to {kind}."),
        Style::Muted,
    )];
    let (hint1, _) = wrap_styled_words(&hint1_spans, max_text_width, None);
    let (hint2, _) = wrap_styled_words(&hint2_spans, max_text_width, None);

    let max_rows = usize::from(rows);
    if rows >= SHORT_FULL_MIN_ROWS {
        let mut full = Vec::with_capacity(3 + hint1.len() + hint2.len());
        full.push(headline.clone());
        full.push(details.clone());
        full.push(BlockLine::blank());
        full.extend(hint1.iter().cloned().map(indented_line));
        full.extend(hint2.into_iter().map(indented_line));
        if full.len() <= max_rows {
            return full;
        }
    }

    if rows >= SHORT_DETAILS_MIN_ROWS {
        let mut medium = Vec::with_capacity(2 + hint1.len());
        medium.push(headline.clone());
        medium.push(details);
        medium.extend(hint1.iter().cloned().map(indented_line));
        if medium.len() <= max_rows {
            return medium;
        }
    }

    let mut compact = Vec::with_capacity(1 + hint1.len());
    compact.push(headline);
    let room = max_rows.saturating_sub(1);
    if hint1.len() <= room {
        compact.extend(hint1.into_iter().map(indented_line));
    } else if room > 0 {
        let (capped, _) = wrap_styled_words(&hint1_spans, max_text_width, Some(room));
        compact.extend(capped.into_iter().map(indented_line));
    }
    compact
}

/// Short-size drop order when a wake error is active (error outranks details):
/// 1. blank separator line (when rows < 7 or block exceeds rows)
/// 2. details line
/// 3. cut-error `rimz agents show <addr>` pointer line
/// 4. error wrap budget reduced from 3 lines to 2, then 1 (keeping `…`)
/// 5. retry hint capped/dropped if still taller than `rows`
fn build_error_block(
    rows: u16,
    headline: BlockLine,
    details: BlockLine,
    reason: &str,
    next_try: Option<&str>,
    show_address: &str,
    max_text_width: usize,
) -> Vec<BlockLine> {
    let max_rows = usize::from(rows);
    let retry_spans = match next_try {
        Some(wait) => vec![
            span(
                format!("Stay here to try again in {wait}, or "),
                Style::Muted,
            ),
            span("press any key.", Style::Body),
        ],
        None => vec![
            span("Press any key", Style::Body),
            span(" to try again.", Style::Muted),
        ],
    };
    let (retry, _) = wrap_styled_words(&retry_spans, max_text_width, None);
    let pointer_spans = [span(
        format!("rimz agents show {show_address} shows the whole error"),
        Style::Muted,
    )];
    let (pointer, _) = wrap_styled_words(&pointer_spans, max_text_width, None);

    let (err_full, cut_full) = wrap_error_lines(reason, max_text_width, MAX_ERROR_LINES);

    let assemble = |with_details: bool,
                    with_blank: bool,
                    err_lines: &[BlockLine],
                    with_retry: bool,
                    with_pointer: bool| {
        let mut lines = Vec::new();
        lines.push(headline.clone());
        if with_details {
            lines.push(details.clone());
        }
        if with_blank {
            lines.push(BlockLine::blank());
        }
        lines.extend(err_lines.iter().cloned());
        if with_retry {
            lines.extend(retry.iter().cloned().map(indented_line));
        }
        if with_pointer {
            lines.extend(pointer.iter().cloned().map(indented_line));
        }
        lines
    };

    if rows >= SHORT_FULL_MIN_ROWS {
        let candidate = assemble(true, true, &err_full, true, cut_full);
        if candidate.len() <= max_rows {
            return candidate;
        }
    }
    // 1. Drop blank line.
    let no_blank = assemble(true, false, &err_full, true, cut_full);
    if no_blank.len() <= max_rows {
        return no_blank;
    }
    // 2. Drop details line (error outranks details).
    let no_details = assemble(false, false, &err_full, true, cut_full);
    if no_details.len() <= max_rows {
        return no_details;
    }
    // 3. Drop cut-error pointer line.
    let no_pointer = assemble(false, false, &err_full, true, false);
    if no_pointer.len() <= max_rows {
        return no_pointer;
    }
    // 4. Reduce error wrap budget from 3 -> 2 -> 1.
    for cap in (1..MAX_ERROR_LINES).rev() {
        let (capped_err, _) = wrap_error_lines(reason, max_text_width, cap);
        let candidate = assemble(false, false, &capped_err, true, false);
        if candidate.len() <= max_rows {
            return candidate;
        }
    }
    // 5. Cap retry hint to fit remaining rows.
    let (one_err, _) = wrap_error_lines(reason, max_text_width, 1);
    let mut lines = assemble(false, false, &one_err, false, false);
    let room = max_rows.saturating_sub(lines.len());
    if room > 0 {
        let (capped_retry, _) = wrap_styled_words(&retry_spans, max_text_width, Some(room));
        lines.extend(capped_retry.into_iter().map(indented_line));
    }
    lines
}

fn error_prefix_and_body(reason: &str) -> (&str, &str) {
    match reason.split_once(" refused: \"") {
        Some((actor, _)) => {
            let (prefix, body) = reason.split_at(actor.len() + " refused:".len());
            (prefix, body.trim_start())
        }
        None => ("Waking failed:", reason),
    }
}

fn wrap_error_lines(
    reason: &str,
    max_text_width: usize,
    max_lines: usize,
) -> (Vec<BlockLine>, bool) {
    let (prefix, body) = error_prefix_and_body(reason);
    let err_spans = [span(prefix, Style::AlarmBold), span(body, Style::Body)];
    let (raw_lines, cut) = wrap_styled_words(&err_spans, max_text_width, Some(max_lines));
    let block_lines = raw_lines
        .into_iter()
        .enumerate()
        .map(|(idx, spans)| {
            if idx == 0 {
                let mut line_spans = Vec::with_capacity(spans.len() + 2);
                line_spans.push(span("!", Style::AlarmBold));
                line_spans.push(span(glyph_prefix_spaces("!"), Style::Body));
                line_spans.extend(spans);
                BlockLine {
                    offset: 0,
                    spans: line_spans,
                }
            } else {
                indented_line(spans)
            }
        })
        .collect();
    (block_lines, cut)
}

fn wrap_styled_words(
    spans: &[Span],
    max_width: usize,
    max_lines: Option<usize>,
) -> (Vec<Vec<Span>>, bool) {
    let mut words: Vec<(&str, Style)> = Vec::new();
    for span in spans {
        for word in span.text.split_whitespace() {
            words.push((word, span.style));
        }
    }

    let mut lines: Vec<Vec<Span>> = Vec::new();
    let mut current: Vec<Span> = Vec::new();
    let mut current_width = 0usize;
    let mut prev_style: Option<Style> = None;
    let mut cut = false;

    for (word, style) in words {
        let word_w = text_width(word);
        let need_space = current_width > 0;
        let sep_w = usize::from(need_space);
        if current_width + sep_w + word_w <= max_width {
            if need_space {
                let space_style = match prev_style {
                    Some(prev) if prev == style => style,
                    _ => Style::Muted,
                };
                push_span(&mut current, " ", space_style);
            }
            push_span(&mut current, word, style);
            current_width += sep_w + word_w;
            prev_style = Some(style);
            continue;
        }
        let can_new_line = max_lines.is_none_or(|cap| lines.len() + 1 < cap);
        if current_width > 0 && can_new_line {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
            prev_style = None;
            if word_w <= max_width {
                push_span(&mut current, word, style);
                current_width = word_w;
                prev_style = Some(style);
                continue;
            }
        }
        if word_w > max_width && max_lines.is_none_or(|cap| lines.len() < cap) {
            let mut rest = word;
            while !rest.is_empty() {
                if current_width > 0 {
                    if max_lines.is_some_and(|cap| lines.len() + 1 >= cap) {
                        // On the final allowed line, place whatever prefix fits before `…`.
                        let avail = max_width.saturating_sub(current_width + 2);
                        let (chunk, _) = take_prefix_cells(rest, avail);
                        if !chunk.is_empty() {
                            let space_style = match prev_style {
                                Some(prev) if prev == style => style,
                                _ => Style::Muted,
                            };
                            push_span(&mut current, " ", space_style);
                            push_span(&mut current, chunk, style);
                        }
                        cut = true;
                        break;
                    }
                    lines.push(std::mem::take(&mut current));
                    current_width = 0;
                    prev_style = None;
                }
                let (chunk, next) = take_prefix_cells(rest, max_width);
                if chunk.is_empty() {
                    cut = true;
                    break;
                }
                push_span(&mut current, chunk, style);
                current_width = text_width(chunk);
                prev_style = Some(style);
                rest = next;
            }
            if cut {
                break;
            }
        } else {
            cut = true;
            break;
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }
    if cut && let Some(last) = lines.last_mut() {
        let fallback = last.last().map_or(Style::Muted, |s| s.style);
        *last = append_ellipsis_within(last, max_width, fallback);
    }
    (lines, cut)
}

fn center_block(cols: u16, rows: u16, block_lines: Vec<BlockLine>) -> ScreenLayout {
    let block_height = block_lines.len().min(usize::from(rows));
    let block_width = block_lines
        .iter()
        .take(block_height)
        .map(BlockLine::width)
        .max()
        .unwrap_or(0)
        .min(usize::from(cols));
    let block_col = ((usize::from(cols) - block_width) / 2) as u16;
    let block_row = ((usize::from(rows) - block_height) / 2) as u16;

    let mut lines = Vec::with_capacity(block_height);
    for (idx, line) in block_lines.into_iter().take(block_height).enumerate() {
        if line.spans.is_empty() {
            continue;
        }
        lines.push(PositionedLine {
            col: block_col + line.offset as u16,
            row: block_row + idx as u16,
            spans: line.spans,
        });
    }
    ScreenLayout {
        block_col,
        block_row,
        lines,
    }
}

fn indented_line(spans: Vec<Span>) -> BlockLine {
    BlockLine {
        offset: TEXT_COL,
        spans,
    }
}

fn glyph_prefix_spaces(glyph: &str) -> String {
    let spaces = TEXT_COL.saturating_sub(text_width(glyph)).max(1);
    " ".repeat(spaces)
}

fn text_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| text_width(&span.text)).sum()
}

fn push_span(spans: &mut Vec<Span>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.text.push_str(text);
        return;
    }
    spans.push(span(text, style));
}

fn take_prefix_cells(text: &str, max_width: usize) -> (&str, &str) {
    let mut split_at = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        let mut end = idx + ch.len_utf8();
        // A variation selector or combining mark changes the width of the
        // character it follows, so the two are measured and cut as one.
        while let Some(&(next_idx, next)) = chars.peek()
            && UnicodeWidthChar::width(next) == Some(0)
        {
            end = next_idx + next.len_utf8();
            chars.next();
        }
        if text_width(&text[..end]) > max_width {
            break;
        }
        split_at = end;
    }
    (&text[..split_at], &text[split_at..])
}

fn clip_spans(spans: &[Span], max_width: usize) -> Vec<Span> {
    let mut remaining = max_width;
    let mut out = Vec::new();
    for span in spans {
        if remaining == 0 {
            break;
        }
        let w = text_width(&span.text);
        if w <= remaining {
            push_span(&mut out, &span.text, span.style);
            remaining -= w;
        } else {
            let (prefix, _) = take_prefix_cells(&span.text, remaining);
            push_span(&mut out, prefix, span.style);
            break;
        }
    }
    out
}

fn truncate_spans_ellipsis(spans: &[Span], max_width: usize) -> Vec<Span> {
    if spans_width(spans) <= max_width {
        return spans.to_vec();
    }
    let fallback = spans.last().map_or(Style::Body, |s| s.style);
    append_ellipsis_within(spans, max_width, fallback)
}

fn append_ellipsis_within(spans: &[Span], max_width: usize, fallback_style: Style) -> Vec<Span> {
    if max_width == 0 {
        return Vec::new();
    }
    let mut out = if spans_width(spans) < max_width {
        spans.to_vec()
    } else {
        clip_spans(spans, max_width - 1)
    };
    while let Some(last) = out.last_mut() {
        let trimmed = last.text.trim_end();
        if trimmed.len() == last.text.len() {
            break;
        }
        last.text.truncate(trimmed.len());
        if last.text.is_empty() {
            out.pop();
        } else {
            break;
        }
    }
    let style = out.last().map_or(fallback_style, |s| s.style);
    push_span(&mut out, "…", style);
    out
}

fn write_sgr(out: &mut String, style: Style, theme: &HoldTheme) -> bool {
    if theme.no_color {
        if matches!(style, Style::CoolBold | Style::BrandBold | Style::AlarmBold) {
            out.push_str("\x1b[1m");
            return true;
        }
        return false;
    }
    let (bold, tone) = match style {
        Style::CoolBold => (true, theme.cool),
        Style::BrandBold => (true, theme.brand),
        Style::Body => (false, theme.body),
        Style::Muted => (false, theme.muted),
        Style::Faint => (false, theme.faint),
        Style::AlarmBold => (true, theme.alarm),
    };
    match (bold, tone) {
        (true, Tone::Indexed(index)) => {
            let _ = write!(out, "\x1b[1;38;5;{index}m");
        }
        (false, Tone::Indexed(index)) => {
            let _ = write!(out, "\x1b[38;5;{index}m");
        }
        (true, Tone::Rgb(r, g, b)) => {
            let _ = write!(out, "\x1b[1;38;2;{r};{g};{b}m");
        }
        (false, Tone::Rgb(r, g, b)) => {
            let _ = write!(out, "\x1b[38;2;{r};{g};{b}m");
        }
    }
    true
}

pub(super) fn sanitize_single_line(text: &str) -> String {
    let collapsed = rimz::theme::fmt::one_line(text);
    rimz::packs::one_line(&collapsed)
}

#[cfg(test)]
mod tests;
