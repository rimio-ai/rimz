//! Cell-exact SVG writer targeting Ghostty's 2x Retina Cascadia Code NF geometry.

use std::fmt::Write as _;

use anyhow::{Result, bail};

use super::ansi::{Cell, Grid};
use super::glyphs::{CellPaint, is_geometric, write_geometric_glyph};
use super::palette::{DEFAULT_BG, Rgb};

// Ghostty on macOS: 13pt * content scale 2 = 26 device pixels.
pub(super) const FONT_PX: u32 = 26;
// Cascadia's advance is 26 * 1200 / 2048 = 15.234375px; Ghostty rounds to 15px.
pub(super) const CELL_WIDTH_PX: u32 = 15;
// Cascadia typo metrics: round(26 * (1900 + 480) / 2048) + 2px adjust-cell-height.
pub(super) const CELL_HEIGHT_PX: u32 = 32;
// Ghostty's default 2pt window padding at 2x scale = 4 device pixels.
pub(super) const PADDING_PX: u32 = 4;
// Baseline inside the 32px cell: round(26 * 1900 / 2048) = 24px ascent + 1px top pad.
const BASELINE_OFFSET_PX: u32 = 25;
// Underline below baseline (Cascadia post table: -100/2048 pos, 100/2048 thick -> 2px).
const UNDERLINE_OFFSET_PX: u32 = 27;
const UNDERLINE_HEIGHT_PX: u32 = 2;

pub(super) const FONT_FAMILY: &str = "'Cascadia Code NF', 'JetBrainsMono Nerd Font Mono', 'Noto Sans Symbols 2', 'Noto Sans Math', 'DejaVu Sans Mono', monospace";

/// A standalone SVG document and its pixel dimensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RenderedSvg {
    pub(super) svg: String,
    pub(super) width: u32,
    pub(super) height: u32,
}

fn frame_size(cols: usize, rows: usize) -> (u32, u32) {
    let width = cols as u32 * CELL_WIDTH_PX + 2 * PADDING_PX;
    let height = rows as u32 * CELL_HEIGHT_PX + 2 * PADDING_PX;
    (width, height)
}

/// Leading-space SVG `fill-opacity="0.5"` attribute when dim, or empty when opaque.
#[derive(Clone, Copy)]
struct DimFillOpacity(bool);

impl std::fmt::Display for DimFillOpacity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 {
            f.write_str(r#" fill-opacity="0.5""#)?;
        }
        Ok(())
    }
}

/// Render ANSI terminal bytes into a standalone SVG document and its pixel size.
/// The returned SVG carries no XML prologue so a contact sheet can nest it verbatim.
#[cfg(test)]
pub(super) fn render_ansi_to_svg(ansi: &[u8]) -> Result<RenderedSvg> {
    let grid = super::ansi::parse_ansi(ansi);
    render_grid_to_svg(&grid)
}

/// Render an already-parsed ANSI [`Grid`] into a standalone SVG document and its pixel size.
/// The returned SVG carries no XML prologue so a contact sheet can nest it verbatim.
pub(super) fn render_grid_to_svg(grid: &Grid) -> Result<RenderedSvg> {
    if grid.cols == 0 || grid.rows.is_empty() {
        bail!("screenshot capture is empty");
    }
    let (width, height) = frame_size(grid.cols, grid.rows.len());
    let mut svg = String::with_capacity(grid.cols * grid.rows.len() * 40);
    let _ = write!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">"#
    );
    let _ = write!(
        svg,
        r#"<rect width="{width}" height="{height}" fill="{}"/>"#,
        DEFAULT_BG.hex()
    );

    // Layer 1: coalesced non-default cell background runs on integer pixel edges.
    let mut backgrounds = String::new();
    for (row_idx, row) in grid.rows.iter().enumerate() {
        let y = PADDING_PX + row_idx as u32 * CELL_HEIGHT_PX;
        write_background_runs(&mut backgrounds, row, y);
    }
    if !backgrounds.is_empty() {
        let _ = write!(svg, r#"<g shape-rendering="crispEdges">{backgrounds}</g>"#);
    }

    // Layer 2: underlines and geometric block/box/braille/eighth-block primitives.
    let mut underlines = String::new();
    let mut geometry = String::new();
    for (row_idx, row) in grid.rows.iter().enumerate() {
        let y = PADDING_PX + row_idx as u32 * CELL_HEIGHT_PX;
        write_underlines(&mut underlines, row, y);
        for cell in row {
            let Some(ch) = geometric_char(&cell.text) else {
                continue;
            };
            let (fg, _) = cell.style.resolve_colors();
            let paint = CellPaint {
                x: PADDING_PX + cell.col as u32 * CELL_WIDTH_PX,
                y,
                w: cell.width as u32 * CELL_WIDTH_PX,
                h: CELL_HEIGHT_PX,
                fg,
                dim: cell.style.dim,
            };
            write_geometric_glyph(&mut geometry, ch, paint);
        }
    }
    if !underlines.is_empty() {
        let _ = write!(svg, r#"<g shape-rendering="crispEdges">{underlines}</g>"#);
    }
    if !geometry.is_empty() {
        let _ = write!(svg, "<g>{geometry}</g>");
    }

    // Layer 3: font glyphs, one scalar-positioned <tspan> per cell so librsvg places
    // every terminal column exactly and Cascadia ligatures never bridge cells.
    let mut text_layer = String::new();
    for (row_idx, row) in grid.rows.iter().enumerate() {
        let baseline = PADDING_PX + row_idx as u32 * CELL_HEIGHT_PX + BASELINE_OFFSET_PX;
        let mut spans = String::new();
        for cell in row {
            if cell.text == " " || geometric_char(&cell.text).is_some() {
                continue;
            }
            let (fg, _) = cell.style.resolve_colors();
            let x = PADDING_PX + cell.col as u32 * CELL_WIDTH_PX;
            let opacity = DimFillOpacity(cell.style.dim);
            let _ = write!(spans, r#"<tspan x="{x}" fill="{}"{opacity}"#, fg.hex());
            if cell.style.bold {
                spans.push_str(r#" font-weight="bold""#);
            }
            if cell.style.italic {
                spans.push_str(r#" font-style="italic""#);
            }
            spans.push('>');
            push_xml_escaped(&mut spans, &cell.text);
            spans.push_str("</tspan>");
        }
        if !spans.is_empty() {
            let _ = write!(text_layer, r#"<text y="{baseline}">{spans}</text>"#);
        }
    }
    if !text_layer.is_empty() {
        let _ = write!(
            svg,
            r#"<g font-family="{FONT_FAMILY}" font-size="{FONT_PX}" xml:space="preserve">{text_layer}</g>"#
        );
    }

    svg.push_str("</svg>");
    Ok(RenderedSvg { svg, width, height })
}

fn geometric_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let first = chars.next()?;
    if is_geometric(first) && chars.all(|ch| matches!(ch, '\u{fe0e}' | '\u{fe0f}')) {
        Some(first)
    } else {
        None
    }
}

fn write_background_runs(out: &mut String, row: &[Cell], y: u32) {
    let mut run: Option<(usize, usize, Rgb)> = None;
    for cell in row {
        let (_, bg) = cell.style.resolve_colors();
        if bg == DEFAULT_BG {
            flush_bg_run(out, &mut run, y);
            continue;
        }
        match &mut run {
            Some((_, end_col, color)) if *end_col == cell.col && *color == bg => {
                *end_col = cell.col + cell.width;
            }
            _ => {
                flush_bg_run(out, &mut run, y);
                run = Some((cell.col, cell.col + cell.width, bg));
            }
        }
    }
    flush_bg_run(out, &mut run, y);
}

fn flush_bg_run(out: &mut String, run: &mut Option<(usize, usize, Rgb)>, y: u32) {
    let Some((start_col, end_col, bg)) = run.take() else {
        return;
    };
    let x = PADDING_PX + start_col as u32 * CELL_WIDTH_PX;
    let w = (end_col - start_col) as u32 * CELL_WIDTH_PX;
    let _ = write!(
        out,
        r#"<rect x="{x}" y="{y}" width="{w}" height="{CELL_HEIGHT_PX}" fill="{}"/>"#,
        bg.hex()
    );
}

fn write_underlines(out: &mut String, row: &[Cell], y: u32) {
    let mut run: Option<(usize, usize, Rgb, bool)> = None;
    let uy = y + UNDERLINE_OFFSET_PX;
    for cell in row {
        if !cell.style.underline {
            flush_underline_run(out, &mut run, uy);
            continue;
        }
        let (fg, _) = cell.style.resolve_colors();
        let dim = cell.style.dim;
        match &mut run {
            Some((_, end_col, color, run_dim))
                if *end_col == cell.col && *color == fg && *run_dim == dim =>
            {
                *end_col = cell.col + cell.width;
            }
            _ => {
                flush_underline_run(out, &mut run, uy);
                run = Some((cell.col, cell.col + cell.width, fg, dim));
            }
        }
    }
    flush_underline_run(out, &mut run, uy);
}

fn flush_underline_run(out: &mut String, run: &mut Option<(usize, usize, Rgb, bool)>, uy: u32) {
    let Some((start_col, end_col, fg, dim)) = run.take() else {
        return;
    };
    let x = PADDING_PX + start_col as u32 * CELL_WIDTH_PX;
    let w = (end_col - start_col) as u32 * CELL_WIDTH_PX;
    let opacity = DimFillOpacity(dim);
    let _ = write!(
        out,
        r#"<rect x="{x}" y="{uy}" width="{w}" height="{UNDERLINE_HEIGHT_PX}" fill="{}"{opacity}/>"#,
        fg.hex()
    );
}

fn is_xml_1_0_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000D}'
            | '\u{0020}'..='\u{D7FF}'
            | '\u{E000}'..='\u{FFFD}'
            | '\u{10000}'..='\u{10FFFF}'
    )
}

pub(super) fn push_xml_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other if is_xml_1_0_char(other) => out.push(other),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_size_matches_the_retina_integer_cell_grid() {
        assert_eq!(frame_size(60, 60), (908, 1928));
        assert_eq!(frame_size(54, 34), (818, 1096));
        assert_eq!(frame_size(40, 10), (608, 328));
    }

    #[test]
    fn svg_canvas_and_last_column_background_are_cell_exact() {
        assert!(render_ansi_to_svg(b"").is_err(), "empty capture must fail");
        assert!(
            render_ansi_to_svg(b"\x1b[0m\n").is_err(),
            "zero-column capture must fail"
        );

        // 54 columns x 34 rows, with a background highlight on the last column (col 53) of row 0.
        let mut ansi = String::new();
        ansi.push_str(&" ".repeat(53));
        ansi.push_str("\x1b[48;2;40;52;87mX\x1b[0m\n");
        for _ in 1..34 {
            ansi.push_str(".\n");
        }
        let rendered = render_ansi_to_svg(ansi.as_bytes()).expect("render 54x34");
        assert_eq!((rendered.width, rendered.height), (818, 1096));
        assert!(
            rendered
                .svg
                .starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" width="818" height="1096" viewBox="0 0 818 1096">"#),
            "unexpected svg header: {}",
            &rendered.svg[..rendered.svg.len().min(200)]
        );
        assert!(
            rendered
                .svg
                .contains(r##"<rect width="818" height="1096" fill="#1a1b26"/>"##),
            "missing default canvas background: {}",
            rendered.svg
        );
        // Column 53 starts at 4 + 53 * 15 = 799, width 15 -> ends at 814 = 818 - 4.
        assert!(
            rendered
                .svg
                .contains(r##"<rect x="799" y="4" width="15" height="32" fill="#283457"/>"##),
            "last-column background rect not cell-exact: {}",
            rendered.svg
        );
        assert!(
            rendered.svg.contains(
                "font-family=\"'Cascadia Code NF', 'JetBrainsMono Nerd Font Mono', 'Noto Sans Symbols 2', 'Noto Sans Math', 'DejaVu Sans Mono', monospace\""
            ),
            "SVG font-family must list Noto symbol fallbacks after JetBrainsMono: {}",
            rendered.svg
        );
    }

    #[test]
    fn svg_applies_ghostty_style_rules_cell_placement_and_xml_escaping() {
        // Bold (no brightening of ANSI 0), dim (fg opacity only, bg untouched), italic,
        // underline, reverse (swaps defaults), dim+reverse, adjacent ligature pair `->`, and XML
        // chars.
        let ansi = concat!(
            "\x1b[0;1;30mB",
            "\x1b[0;2;38;2;122;162;247;48;2;40;52;87mD",
            "\x1b[0;3mI",
            "\x1b[0;4mU",
            "\x1b[0;7mR",
            "\x1b[0;2;7mS",
            "\x1b[0m-><&\n",
        );
        let rendered = render_ansi_to_svg(ansi.as_bytes()).expect("render styles");
        let svg = &rendered.svg;

        // Bold uses font-weight="bold" and keeps normal black #15161e (never bright #414868).
        assert!(
            svg.contains(r##"<tspan x="4" fill="#15161e" font-weight="bold">B</tspan>"##),
            "bold cell mismatch: {svg}"
        );
        // Dim applies fill-opacity="0.5" to foreground text, never bare opacity=, and background
        // rect stays opaque.
        assert!(
            svg.contains(r##"<rect x="19" y="4" width="15" height="32" fill="#283457"/>"##),
            "dim must not touch background rect: {svg}"
        );
        assert!(
            svg.contains(r##"<tspan x="19" fill="#7aa2f7" fill-opacity="0.5">D</tspan>"##),
            "dim cell must use fill-opacity: {svg}"
        );
        assert!(
            !svg.contains(" opacity="),
            "librsvg ignores opacity on tspan: {svg}"
        );
        // Italic uses font-style="italic".
        assert!(
            svg.contains(r##"<tspan x="34" fill="#c0caf5" font-style="italic">I</tspan>"##),
            "italic cell mismatch: {svg}"
        );
        // Underline draws a foreground rect at col 3 (x=49).
        assert!(
            svg.contains(r##"<rect x="49" y="31" width="15" height="2" fill="#c0caf5"/>"##),
            "underline rect mismatch: {svg}"
        );
        // Reverse swaps default fg (#c0caf5) into bg rect and default bg (#1a1b26) into fg text.
        // Col 4 (R) and Col 5 (S) both resolve bg=#c0caf5, coalesced into x=64 width=30.
        assert!(
            svg.contains(r##"<rect x="64" y="4" width="30" height="32" fill="#c0caf5"/>"##),
            "reverse default bg rect mismatch: {svg}"
        );
        assert!(
            svg.contains(r##"<tspan x="64" fill="#1a1b26">R</tspan>"##),
            "reverse default fg mismatch: {svg}"
        );
        // Dim after reverse applies fill-opacity="0.5" to swapped fg (#1a1b26), leaving #c0caf5 bg
        // untouched.
        assert!(
            svg.contains(r##"<tspan x="79" fill="#1a1b26" fill-opacity="0.5">S</tspan>"##),
            "dim+reverse cell mismatch: {svg}"
        );
        // Adjacent `->` sits in separate positioned tspans (cols 6 and 7) so Cascadia never
        // ligates.
        assert!(
            svg.contains(r##"<tspan x="94" fill="#c0caf5">-</tspan>"##)
                && svg.contains(r##"<tspan x="109" fill="#c0caf5">&gt;</tspan>"##),
            "per-cell positioning or > escaping mismatch: {svg}"
        );
        // XML-special characters `<` and `&` are escaped.
        assert!(
            svg.contains(r##"<tspan x="124" fill="#c0caf5">&lt;</tspan>"##)
                && svg.contains(r##"<tspan x="139" fill="#c0caf5">&amp;</tspan>"##),
            "XML escaping mismatch: {svg}"
        );

        // XML 1.0 forbidden characters (C0 controls other than tab/LF/CR, plus U+FFFE and
        // U+FFFF) are dropped while valid XML characters and escapes stay intact.
        let mut escaped = String::new();
        push_xml_escaped(
            &mut escaped,
            "a\0\x07\x08\t\n\x0b\x0c\r\x1b\x1f<>&\u{fffd}\u{fffe}\u{ffff}🚀z",
        );
        assert_eq!(
            escaped, "a\t\n\r&lt;&gt;&amp;\u{fffd}🚀z",
            "XML 1.0 forbidden chars must be dropped"
        );
    }
}
