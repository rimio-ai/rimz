//! Cell-exact SVG writer targeting Ghostty's 2x Retina Cascadia Code NF geometry.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Result, bail};

use super::ansi::{Cell, Grid, KittyImage, KittyPlacement};
use super::glyphs::{CellPaint, is_geometric, write_geometric_glyph};
use super::palette::{DEFAULT_BG, Rgb};
use super::pixel_wire::{PLACEHOLDER, ROW_COLUMN_DIACRITICS};

// Ghostty on macOS: 13pt * content scale 2 = 26 device pixels.
pub(super) const FONT_PX: u32 = 26;
// Cascadia's advance is 26 * 1200 / 2048 = 15.234375px; Ghostty rounds to 15px.
// Paired with `CELL_HEIGHT_PX` as `crates/rimz/src/sidebar_pane/app/play.rs::CAPTURE_CELL_ASPECT`
// (32/15).
pub(super) const CELL_WIDTH_PX: u32 = 15;
// Cascadia typo metrics: round(26 * (1900 + 480) / 2048) + 2px adjust-cell-height.
// Paired with `CELL_WIDTH_PX` as `crates/rimz/src/sidebar_pane/app/play.rs::CAPTURE_CELL_ASPECT`
// (32/15).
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
            if cell.text == " "
                || geometric_char(&cell.text).is_some()
                || is_placeholder_cell(&cell.text)
            {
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

    // Layer 4: kitty pixel images embedded as base64 PNGs, clipped to present placeholder cells
    // via nested <svg overflow="hidden"> viewports (no document-global ids so sheets nest cleanly).
    let mut pixel_layer = String::new();
    write_pixel_images(&mut pixel_layer, grid);
    if !pixel_layer.is_empty() {
        let _ = write!(svg, "<g>{pixel_layer}</g>");
    }

    svg.push_str("</svg>");
    Ok(RenderedSvg { svg, width, height })
}

fn is_placeholder_cell(text: &str) -> bool {
    text.starts_with(PLACEHOLDER)
}

fn parse_placeholder_cluster(text: &str) -> Option<(usize, usize)> {
    let mut chars = text.chars();
    if chars.next()? != PLACEHOLDER {
        return None;
    }
    let row = ROW_COLUMN_DIACRITICS.binary_search(&chars.next()?).ok()?;
    let col = ROW_COLUMN_DIACRITICS.binary_search(&chars.next()?).ok()?;
    chars.next().is_none().then_some((row, col))
}

fn placeholder_image_id(fg: Option<Rgb>) -> Option<u32> {
    let Rgb(r, g, b) = fg?;
    let id = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
    (id > 0).then_some(id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CellRect {
    start_row: usize,
    end_row: usize,
    start_col: usize,
    end_col: usize,
}

fn coalesce_cell_rects(cells: &[(usize, usize)]) -> Vec<CellRect> {
    let mut row_runs: Vec<(usize, usize, usize)> = Vec::new();
    for &(row, col) in cells {
        match row_runs.last_mut() {
            Some((last_row, _, end_col)) if *last_row == row && *end_col == col => {
                *end_col = col + 1;
            }
            _ => row_runs.push((row, col, col + 1)),
        }
    }
    let mut rects: Vec<CellRect> = Vec::new();
    for (row, start_col, end_col) in row_runs {
        if let Some(rect) = rects.iter_mut().rev().find(|rect| {
            rect.end_row == row && rect.start_col == start_col && rect.end_col == end_col
        }) {
            rect.end_row = row + 1;
        } else {
            rects.push(CellRect {
                start_row: row,
                end_row: row + 1,
                start_col,
                end_col,
            });
        }
    }
    rects
}

fn is_enlarged(rows: usize, img_w: u32, img_h: u32, box_w: u32, box_h: u32) -> bool {
    if rows > 1 {
        // Uniform `meet` scaling: scale = min(box_w / img_w, box_h / img_h) > 1.
        box_w > img_w && box_h > img_h
    } else {
        // Stretched 1-row placement: enlarged when not shrunk on either axis and grown on at least
        // one.
        box_w >= img_w && box_h >= img_h && (box_w > img_w || box_h > img_h)
    }
}

struct PlacementGroup<'a> {
    image: &'a KittyImage,
    placement: KittyPlacement,
    origin_row: isize,
    origin_col: isize,
    cells: Vec<(usize, usize)>,
}

fn write_pixel_images(out: &mut String, grid: &Grid) {
    if grid.images.is_empty() || grid.placements.is_empty() {
        return;
    }

    let mut groups: BTreeMap<(isize, isize, u32), PlacementGroup<'_>> = BTreeMap::new();
    for (row_idx, row) in grid.rows.iter().enumerate() {
        for cell in row {
            let Some((source_row, source_col)) = parse_placeholder_cluster(&cell.text) else {
                continue;
            };
            let Some(image_id) = placeholder_image_id(cell.style.fg) else {
                continue;
            };
            let (Some(image), Some(&placement)) =
                (grid.images.get(&image_id), grid.placements.get(&image_id))
            else {
                continue;
            };
            if source_row >= placement.rows || source_col >= placement.cols {
                continue;
            }
            let origin_row = row_idx as isize - source_row as isize;
            let origin_col = cell.col as isize - source_col as isize;
            let group = groups
                .entry((origin_row, origin_col, image_id))
                .or_insert_with(|| PlacementGroup {
                    image,
                    placement,
                    origin_row,
                    origin_col,
                    cells: Vec::new(),
                });
            group.cells.push((row_idx, cell.col));
        }
    }

    for group in groups.values() {
        let box_w = group.placement.cols as u32 * CELL_WIDTH_PX;
        let box_h = group.placement.rows as u32 * CELL_HEIGHT_PX;
        let origin_x = i64::from(PADDING_PX) + group.origin_col as i64 * i64::from(CELL_WIDTH_PX);
        let origin_y = i64::from(PADDING_PX) + group.origin_row as i64 * i64::from(CELL_HEIGHT_PX);
        let preserve_aspect_ratio = if group.placement.rows > 1 {
            "xMidYMax meet"
        } else {
            "none"
        };
        let rendering = if is_enlarged(
            group.placement.rows,
            group.image.width,
            group.image.height,
            box_w,
            box_h,
        ) {
            r#" image-rendering="pixelated""#
        } else {
            ""
        };

        let rects = coalesce_cell_rects(&group.cells);
        let covers_full_placement = rects.len() == 1
            && rects[0].start_row as isize == group.origin_row
            && rects[0].end_row as isize == group.origin_row + group.placement.rows as isize
            && rects[0].start_col as isize == group.origin_col
            && rects[0].end_col as isize == group.origin_col + group.placement.cols as isize;

        if covers_full_placement {
            let _ = write!(
                out,
                r#"<image x="{origin_x}" y="{origin_y}" width="{box_w}" height="{box_h}" preserveAspectRatio="{preserve_aspect_ratio}"{rendering} href="data:image/png;base64,{}"/>"#,
                group.image.base64
            );
            continue;
        }

        for rect in rects {
            let clip_x = PADDING_PX + rect.start_col as u32 * CELL_WIDTH_PX;
            let clip_y = PADDING_PX + rect.start_row as u32 * CELL_HEIGHT_PX;
            let clip_w = (rect.end_col - rect.start_col) as u32 * CELL_WIDTH_PX;
            let clip_h = (rect.end_row - rect.start_row) as u32 * CELL_HEIGHT_PX;
            let rel_x = origin_x - i64::from(clip_x);
            let rel_y = origin_y - i64::from(clip_y);
            let _ = write!(
                out,
                r#"<svg x="{clip_x}" y="{clip_y}" width="{clip_w}" height="{clip_h}" overflow="hidden"><image x="{rel_x}" y="{rel_y}" width="{box_w}" height="{box_h}" preserveAspectRatio="{preserve_aspect_ratio}"{rendering} href="data:image/png;base64,{}"/></svg>"#,
                group.image.base64
            );
        }
    }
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
        if !cell.style.underline || is_placeholder_cell(&cell.text) {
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

    fn placeholder_cell(row: usize, col: usize) -> String {
        use super::super::pixel_wire::{PLACEHOLDER, ROW_COLUMN_DIACRITICS};
        format!(
            "{PLACEHOLDER}{}{}",
            ROW_COLUMN_DIACRITICS[row], ROW_COLUMN_DIACRITICS[col]
        )
    }

    fn fg_for_id(id: u32) -> String {
        format!(
            "\x1b[38;2;{};{};{}m",
            (id >> 16) & 0xff,
            (id >> 8) & 0xff,
            id & 0xff
        )
    }

    fn kitty_block(id: u32, cols: usize, rows: usize, b64: &str) -> String {
        format!(
            "\x1b_Ga=t,f=100,i={id},q=2;{b64}\x1b\\\x1b_Ga=p,U=1,i={id},p=1,c={cols},r={rows},q=2;\x1b\\"
        )
    }

    #[test]
    fn svg_renders_one_row_and_multi_row_kitty_placements_with_scaling_filter_rule() {
        use super::super::pixel_wire::PLACEHOLDER;
        use super::super::png::test_helpers::{base64_encode, minimal_png_with_size};

        // 1) Enlarged 1-row (context meter: 32x16 in 4x1 = 60x32) -> none + pixelated.
        let meter_b64 = base64_encode(&minimal_png_with_size(32, 16));
        // 2) Shrunk 1-row (budget bar: 96x48 in 4x1 = 60x32) -> none + default smooth.
        let budget_b64 = base64_encode(&minimal_png_with_size(96, 48));
        // 3) Shrunk multi-row (logo: 288x272 in 9x4 = 135x128) -> xMidYMax meet + default smooth.
        let logo_b64 = base64_encode(&minimal_png_with_size(288, 272));
        // 4) Enlarged multi-row (pet: 32x32 in 4x3 = 60x96) -> xMidYMax meet + pixelated.
        let pet_b64 = base64_encode(&minimal_png_with_size(32, 32));

        let id_meter = 0x52_0100u32;
        let id_budget = 0x52_0101u32;
        let id_logo = 0x52_0080u32;
        let id_pet = 0x52_0001u32;

        let mut ansi = String::new();
        ansi.push_str(&kitty_block(id_meter, 4, 1, &meter_b64));
        ansi.push_str(&kitty_block(id_budget, 4, 1, &budget_b64));
        ansi.push_str(&kitty_block(id_logo, 9, 4, &logo_b64));
        ansi.push_str(&kitty_block(id_pet, 4, 3, &pet_b64));

        // Row 0: enlarged 1-row meter at cols 0..4, space, shrunk 1-row budget at cols 5..9.
        ansi.push_str(&fg_for_id(id_meter));
        for col in 0..4 {
            ansi.push_str(&placeholder_cell(0, col));
        }
        ansi.push_str("\x1b[0m ");
        ansi.push_str(&fg_for_id(id_budget));
        for col in 0..4 {
            ansi.push_str(&placeholder_cell(0, col));
        }
        ansi.push_str("\x1b[0m\n");

        // Row 1: second independent placement of id_meter at cols 0..4.
        ansi.push_str(&fg_for_id(id_meter));
        for col in 0..4 {
            ansi.push_str(&placeholder_cell(0, col));
        }
        ansi.push_str("\x1b[0m\n");

        // Rows 2..6: shrunk 9x4 logo at cols 0..9, plus enlarged 4x3 pet on rows 2..5 at cols
        // 10..14.
        for r in 0..4 {
            ansi.push_str(&fg_for_id(id_logo));
            for c in 0..9 {
                ansi.push_str(&placeholder_cell(r, c));
            }
            ansi.push_str("\x1b[0m ");
            if r < 3 {
                ansi.push_str(&fg_for_id(id_pet));
                for c in 0..4 {
                    ansi.push_str(&placeholder_cell(r, c));
                }
                ansi.push_str("\x1b[0m");
            }
            ansi.push('\n');
        }

        let rendered = render_ansi_to_svg(ansi.as_bytes()).expect("render pixel frame");
        let svg = &rendered.svg;

        assert!(
            !svg.contains(PLACEHOLDER),
            "placeholder codepoint must never leak into rendered SVG text: {svg}"
        );
        assert!(
            !svg.contains(" id=\""),
            "frame SVG must carry no document-global ids: {svg}"
        );
        assert!(
            !svg.contains("overflow=\"hidden\""),
            "intact full placements need no clip wrapper: {svg}"
        );

        let meter_row0 = format!(
            r#"<image x="4" y="4" width="60" height="32" preserveAspectRatio="none" image-rendering="pixelated" href="data:image/png;base64,{meter_b64}"/>"#
        );
        let meter_row1 = format!(
            r#"<image x="4" y="36" width="60" height="32" preserveAspectRatio="none" image-rendering="pixelated" href="data:image/png;base64,{meter_b64}"/>"#
        );
        let budget_row0 = format!(
            r#"<image x="79" y="4" width="60" height="32" preserveAspectRatio="none" href="data:image/png;base64,{budget_b64}"/>"#
        );
        let logo_rows2_6 = format!(
            r#"<image x="4" y="68" width="135" height="128" preserveAspectRatio="xMidYMax meet" href="data:image/png;base64,{logo_b64}"/>"#
        );
        let pet_rows2_5 = format!(
            r#"<image x="154" y="68" width="60" height="96" preserveAspectRatio="xMidYMax meet" image-rendering="pixelated" href="data:image/png;base64,{pet_b64}"/>"#
        );

        for (label, expected) in [
            ("enlarged 1-row meter row 0", meter_row0),
            ("second placement of same meter id on row 1", meter_row1),
            ("shrunk 1-row budget bar", budget_row0),
            ("shrunk multi-row logo", logo_rows2_6),
            ("enlarged multi-row pet", pet_rows2_5),
        ] {
            assert!(
                svg.contains(&expected),
                "missing expected {label}:\nexpected: {expected}\nsvg: {svg}"
            );
        }
    }

    #[test]
    fn svg_clips_partial_kitty_placements_and_blanks_orphan_or_out_of_range_placeholders() {
        use super::super::pixel_wire::PLACEHOLDER;
        use super::super::png::test_helpers::{base64_encode, minimal_png_with_size};

        // 1) Scrolled-off top: 2x3 image where source row 0 scrolled off (screen rows 0..2 hold
        //    source rows 1..3).
        let tall_b64 = base64_encode(&minimal_png_with_size(64, 192));
        let id_tall = 0x52_0081u32;
        let mut scrolled = kitty_block(id_tall, 2, 3, &tall_b64);
        for src_r in 1..3 {
            scrolled.push_str(&fg_for_id(id_tall));
            for c in 0..2 {
                scrolled.push_str(&placeholder_cell(src_r, c));
            }
            scrolled.push_str("\x1b[0m\n");
        }
        let scrolled_svg = render_ansi_to_svg(scrolled.as_bytes())
            .expect("render scrolled placement")
            .svg;
        let expected_scrolled = format!(
            r#"<svg x="4" y="4" width="30" height="64" overflow="hidden"><image x="0" y="-32" width="30" height="96" preserveAspectRatio="xMidYMax meet" href="data:image/png;base64,{tall_b64}"/></svg>"#
        );
        assert!(
            scrolled_svg.contains(&expected_scrolled),
            "scrolled-off placement must clip to visible rows with negative image y:\nexpected: {expected_scrolled}\nsvg: {scrolled_svg}"
        );
        assert!(!scrolled_svg.contains(" id=\""));

        // 2) Split 1-row placement (col 2 overwritten by 'X') plus an out-of-range diacritic cell
        //    (col 4).
        let bar_b64 = base64_encode(&minimal_png_with_size(32, 16));
        let id_bar = 0x52_0105u32;
        let split = format!(
            "{}{}{}{}\x1b[0mX{}{}{}\x1b[0m\n",
            kitty_block(id_bar, 4, 1, &bar_b64),
            fg_for_id(id_bar),
            placeholder_cell(0, 0),
            placeholder_cell(0, 1),
            fg_for_id(id_bar),
            placeholder_cell(0, 3),
            placeholder_cell(0, 4), // out of range (c=4 -> valid cols 0..4)
        );
        let split_svg = render_ansi_to_svg(split.as_bytes())
            .expect("render split placement")
            .svg;
        let left_clip = format!(
            r#"<svg x="4" y="4" width="30" height="32" overflow="hidden"><image x="0" y="0" width="60" height="32" preserveAspectRatio="none" image-rendering="pixelated" href="data:image/png;base64,{bar_b64}"/></svg>"#
        );
        let right_clip = format!(
            r#"<svg x="49" y="4" width="15" height="32" overflow="hidden"><image x="-45" y="0" width="60" height="32" preserveAspectRatio="none" image-rendering="pixelated" href="data:image/png;base64,{bar_b64}"/></svg>"#
        );
        assert!(
            split_svg.contains(&left_clip) && split_svg.contains(&right_clip),
            "split placement must clip to both present runs:\nleft: {left_clip}\nright: {right_clip}\nsvg: {split_svg}"
        );
        assert!(
            split_svg.contains(r##"<tspan x="34" fill="#c0caf5">X</tspan>"##),
            "overwriting text cell must render normally: {split_svg}"
        );
        assert!(
            !split_svg.contains(PLACEHOLDER),
            "out-of-range placeholder cell must draw blank, never as text: {split_svg}"
        );

        // 3) L-shaped occlusion on a 2x2 placement (top-right cell overwritten by 'O').
        let box_b64 = base64_encode(&minimal_png_with_size(64, 128));
        let id_box = 0x52_0082u32;
        let l_shape = format!(
            "{}{}{}\x1b[0mO\n{}{}{}\x1b[0m\n",
            kitty_block(id_box, 2, 2, &box_b64),
            fg_for_id(id_box),
            placeholder_cell(0, 0),
            fg_for_id(id_box),
            placeholder_cell(1, 0),
            placeholder_cell(1, 1),
        );
        let l_svg = render_ansi_to_svg(l_shape.as_bytes())
            .expect("render L-shaped placement")
            .svg;
        let top_left_clip = format!(
            r#"<svg x="4" y="4" width="15" height="32" overflow="hidden"><image x="0" y="0" width="30" height="64" preserveAspectRatio="xMidYMax meet" href="data:image/png;base64,{box_b64}"/></svg>"#
        );
        let bottom_row_clip = format!(
            r#"<svg x="4" y="36" width="30" height="32" overflow="hidden"><image x="0" y="-32" width="30" height="64" preserveAspectRatio="xMidYMax meet" href="data:image/png;base64,{box_b64}"/></svg>"#
        );
        assert!(
            l_svg.contains(&top_left_clip) && l_svg.contains(&bottom_row_clip),
            "L-shaped placement must decompose into disjoint row-coalesced clip viewports:\nsvg: {l_svg}"
        );

        // 4) Orphan placeholder (live/pane capture with no transmit) draws blank with its bg
        //    intact.
        let orphan = format!(
            "\x1b[38;2;82;0;128;48;2;40;52;87m{}\x1b[0mZ\n",
            placeholder_cell(0, 0)
        );
        let orphan_svg = render_ansi_to_svg(orphan.as_bytes())
            .expect("render orphan placeholder")
            .svg;
        assert!(
            !orphan_svg.contains("<image")
                && !orphan_svg.contains(PLACEHOLDER)
                && orphan_svg
                    .contains(r##"<rect x="4" y="4" width="15" height="32" fill="#283457"/>"##)
                && orphan_svg.contains(r##"<tspan x="19" fill="#c0caf5">Z</tspan>"##),
            "orphan placeholder must draw blank (keeping its cell bg) without shifting later text: {orphan_svg}"
        );
    }
}
