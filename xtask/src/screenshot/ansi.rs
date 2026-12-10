//! Terminal ANSI/SGR parser covering RimZ, tmux, and Zellij capture output.

use std::collections::BTreeMap;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::palette::{DEFAULT_BG, DEFAULT_FG, Rgb, indexed_rgb};
use super::pixel_wire::ROW_COLUMN_DIACRITICS;
use super::png::png_dimensions_from_base64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Style {
    pub(super) fg: Option<Rgb>,
    pub(super) bg: Option<Rgb>,
    pub(super) bold: bool,
    pub(super) dim: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) reverse: bool,
}

impl Style {
    /// Resolve foreground and background colours after Ghostty's reverse-video swap
    /// (defaults included). Dim opacity applies to the returned foreground only.
    pub(super) fn resolve_colors(self) -> (Rgb, Rgb) {
        let fg = self.fg.unwrap_or(DEFAULT_FG);
        let bg = self.bg.unwrap_or(DEFAULT_BG);
        if self.reverse { (bg, fg) } else { (fg, bg) }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) col: usize,
    pub(super) width: usize,
    pub(super) text: String,
    pub(super) style: Style,
}

/// A transmitted kitty PNG image kept as base64 with its `IHDR` pixel dimensions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KittyImage {
    pub(super) base64: String,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// A kitty `U=1` virtual placement's grid dimensions in terminal cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KittyPlacement {
    pub(super) cols: usize,
    pub(super) rows: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Grid {
    pub(super) cols: usize,
    pub(super) rows: Vec<Vec<Cell>>,
    pub(super) images: BTreeMap<u32, KittyImage>,
    pub(super) placements: BTreeMap<u32, KittyPlacement>,
}

impl Grid {
    /// Whether any visible parsed cell contains `target` (escape sequences already stripped).
    pub(super) fn contains_char(&self, target: char) -> bool {
        self.rows
            .iter()
            .flat_map(|row| row.iter())
            .any(|cell| cell.text.chars().any(|ch| ch == target))
    }
}

/// Byte length of the escape sequence `rest` starts with (`rest[0]` is ESC), so no
/// escape byte counts as a column: CSI up to its final byte; OSC, DCS, SOS, PM, and
/// APC strings (an OSC 8 hyperlink among them) up to BEL or ST; any other escape up to
/// its final byte. An unterminated sequence runs to the end of the line.
pub(super) fn escape_sequence_len(rest: &[u8]) -> usize {
    match rest.get(1) {
        None => 1,
        Some(b'[') => rest[2..]
            .iter()
            .position(|b| (0x40..=0x7e).contains(b))
            .map_or(rest.len(), |end| end + 3),
        Some(b']' | b'P' | b'X' | b'^' | b'_') => (2..rest.len())
            .find_map(|i| match (rest[i], rest.get(i + 1)) {
                (0x07, _) => Some(i + 1),
                (0x1b, Some(b'\\')) => Some(i + 2),
                _ => None,
            })
            .unwrap_or(rest.len()),
        Some(_) => rest[1..]
            .iter()
            .position(|b| !(0x20..=0x2f).contains(b))
            .map_or(rest.len(), |end| end + 2),
    }
}

/// Parse ANSI-escaped lines into a cell grid. SGR state carries across newlines;
/// unknown SGR codes, non-SGR escapes, unterminated escapes, and invalid UTF-8 never
/// panic and never shift later cells.
pub(super) fn parse_ansi(ansi: &[u8]) -> Grid {
    if ansi.is_empty() {
        return Grid {
            cols: 0,
            rows: Vec::new(),
            images: BTreeMap::new(),
            placements: BTreeMap::new(),
        };
    }

    let mut style = Style::default();
    let mut kitty = KittyParser::default();
    let mut rows = Vec::new();
    let mut max_cols = 0;

    for line in ansi
        .strip_suffix(b"\n")
        .unwrap_or(ansi)
        .split(|&b| b == b'\n')
    {
        let mut cells: Vec<Cell> = Vec::new();
        let mut col = 0;
        let mut index = 0;
        while index < line.len() {
            if line[index] == 0x1b {
                let len = escape_sequence_len(&line[index..]);
                apply_escape(&line[index..index + len], &mut style, &mut kitty);
                index += len;
                continue;
            }
            let start = index;
            while index < line.len() && line[index] != 0x1b {
                index += 1;
            }
            push_text_bytes(&line[start..index], style, &mut cells, &mut col);
        }
        max_cols = max_cols.max(col);
        rows.push(cells);
    }

    Grid {
        cols: max_cols,
        rows,
        images: kitty.images,
        placements: kitty.placements,
    }
}

fn push_text_bytes(bytes: &[u8], style: Style, cells: &mut Vec<Cell>, col: &mut usize) {
    for chunk in bytes.utf8_chunks() {
        for grapheme in chunk.valid().graphemes(true) {
            if grapheme.chars().all(char::is_control) {
                continue;
            }
            match grapheme.width() {
                0 => {
                    if let Some(prev) = cells.last_mut() {
                        prev.text.push_str(grapheme);
                        let width = prev.text.as_str().width().max(1);
                        prev.width = width;
                        *col = prev.col + width;
                    }
                }
                width => {
                    cells.push(Cell {
                        col: *col,
                        width,
                        text: grapheme.to_owned(),
                        style,
                    });
                    *col += width;
                }
            }
        }
        if !chunk.invalid().is_empty() {
            cells.push(Cell {
                col: *col,
                width: 1,
                text: "\u{fffd}".to_owned(),
                style,
            });
            *col += 1;
        }
    }
}

#[derive(Default)]
struct KittyParser {
    images: BTreeMap<u32, KittyImage>,
    placements: BTreeMap<u32, KittyPlacement>,
    transfer: Option<PendingTransfer>,
}

struct PendingTransfer {
    id: u32,
    payload: String,
}

impl KittyParser {
    fn apply_apc(&mut self, seq: &[u8]) {
        let Some(body) = seq.strip_prefix(b"\x1b_G") else {
            return;
        };
        let Some(body) = body
            .strip_suffix(b"\x1b\\")
            .or_else(|| body.strip_suffix(b"\x07"))
        else {
            self.transfer = None;
            return;
        };
        let (control_bytes, payload_bytes) = match body.iter().position(|&b| b == b';') {
            Some(sep) => (&body[..sep], &body[sep + 1..]),
            None => (body, &[][..]),
        };
        let (Ok(control), Ok(payload)) = (
            std::str::from_utf8(control_bytes),
            std::str::from_utf8(payload_bytes),
        ) else {
            self.transfer = None;
            return;
        };

        let mut action: Option<&str> = None;
        let mut format: Option<&str> = None;
        let mut id: Option<u32> = None;
        let mut more: Option<&str> = None;
        let mut virtual_u: Option<&str> = None;
        let mut cols: Option<usize> = None;
        let mut rows: Option<usize> = None;
        for part in control.split(',') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            match key {
                "a" => action = Some(value),
                "f" => format = Some(value),
                "i" => id = value.parse::<u32>().ok(),
                "m" => more = Some(value),
                "U" => virtual_u = Some(value),
                "c" => cols = value.parse::<usize>().ok(),
                "r" => rows = value.parse::<usize>().ok(),
                // Accept and ignore keys such as p=1 and q=2.
                _ => {}
            }
        }

        match action {
            Some("t") => {
                self.transfer = None;
                let Some(image_id) = id.filter(|&id| (1..=0x00ff_ffff).contains(&id)) else {
                    return;
                };
                if format != Some("100") {
                    return;
                }
                if more == Some("1") {
                    self.transfer = Some(PendingTransfer {
                        id: image_id,
                        payload: payload.to_owned(),
                    });
                } else {
                    self.store_image(image_id, payload.to_owned());
                }
            }
            None => {
                let Some(mut transfer) = self.transfer.take() else {
                    return;
                };
                transfer.payload.push_str(payload);
                if more == Some("1") {
                    self.transfer = Some(transfer);
                } else {
                    self.store_image(transfer.id, transfer.payload);
                }
            }
            Some("p") => {
                self.transfer = None;
                if virtual_u != Some("1") {
                    return;
                }
                let max_dim = ROW_COLUMN_DIACRITICS.len();
                let (Some(image_id), Some(cols), Some(rows)) = (
                    id.filter(|&id| (1..=0x00ff_ffff).contains(&id)),
                    cols.filter(|&c| (1..=max_dim).contains(&c)),
                    rows.filter(|&r| (1..=max_dim).contains(&r)),
                ) else {
                    return;
                };
                self.placements
                    .insert(image_id, KittyPlacement { cols, rows });
            }
            _ => {
                self.transfer = None;
            }
        }
    }

    fn store_image(&mut self, id: u32, base64: String) {
        if !base64
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return;
        }
        let Some((width, height)) = png_dimensions_from_base64(&base64) else {
            return;
        };
        self.images.insert(
            id,
            KittyImage {
                base64,
                width,
                height,
            },
        );
    }
}

fn apply_escape(seq: &[u8], style: &mut Style, kitty: &mut KittyParser) {
    if seq.starts_with(b"\x1b_G") {
        kitty.apply_apc(seq);
        return;
    }
    if seq.len() < 3 || seq[0] != 0x1b || seq[1] != b'[' || *seq.last().unwrap_or(&0) != b'm' {
        return;
    }
    let params = &seq[2..seq.len() - 1];
    if !params
        .iter()
        .all(|b| b.is_ascii_digit() || *b == b';' || *b == b':')
    {
        return;
    }
    if params.is_empty() {
        *style = Style::default();
        return;
    }
    let Ok(text) = std::str::from_utf8(params) else {
        return;
    };
    let tokens: Vec<&str> = text.split(';').collect();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        let code = if token.is_empty() {
            0
        } else {
            token.parse::<u16>().unwrap_or(u16::MAX)
        };
        match code {
            0 => *style = Style::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            7 => style.reverse = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            27 => style.reverse = false,
            30..=37 => style.fg = Some(indexed_rgb((code - 30) as u8)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(indexed_rgb((code - 40) as u8)),
            49 => style.bg = None,
            90..=97 => style.fg = Some(indexed_rgb((code - 90 + 8) as u8)),
            100..=107 => style.bg = Some(indexed_rgb((code - 100 + 8) as u8)),
            38 | 48 | 58 => {
                index += apply_extended_sgr(code, &tokens[index + 1..], style);
                continue;
            }
            _ => {}
        }
        index += 1;
    }
}

fn apply_extended_sgr(code: u16, rest: &[&str], style: &mut Style) -> usize {
    match rest.first().copied() {
        Some("5") => {
            if let Some(value) = rest.get(1).and_then(|s| s.parse::<u8>().ok()) {
                assign_extended_color(code, indexed_rgb(value), style);
            }
            (1 + 2).min(1 + rest.len())
        }
        Some("2") => {
            if let (Some(r), Some(g), Some(b)) = (
                rest.get(1).and_then(|s| s.parse::<u8>().ok()),
                rest.get(2).and_then(|s| s.parse::<u8>().ok()),
                rest.get(3).and_then(|s| s.parse::<u8>().ok()),
            ) {
                assign_extended_color(code, Rgb(r, g, b), style);
            }
            (1 + 4).min(1 + rest.len())
        }
        _ => 1,
    }
}

fn assign_extended_color(code: u16, color: Rgb, style: &mut Style) {
    match code {
        38 => style.fg = Some(color),
        48 => style.bg = Some(color),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ansi_measures_rows_and_zero_width_variation_selectors() {
        let ansi = "\x1b[38;2;1;2;3m☀\u{fe0e} fleet\x1b[0m\n\x1b[48;2;4;5;6mready\x1b[0m\n";
        let grid = parse_ansi(ansi.as_bytes());
        assert_eq!((grid.cols, grid.rows.len()), (7, 2));

        let grid = parse_ansi(b"\x1b[2Kok\x1b[1 q\n\n");
        assert_eq!((grid.cols, grid.rows.len()), (2, 2));

        let grid = parse_ansi(b"\x1b[31m\xff\xfe\x1b[0m\n");
        assert_eq!((grid.cols, grid.rows.len()), (2, 1));

        let grid = parse_ansi(b"");
        assert_eq!((grid.cols, grid.rows.len()), (0, 0));
    }

    #[test]
    fn parse_ansi_skips_osc_hyperlinks_and_other_escapes() {
        let link = "\x1b]8;;https://github.com/o/r/pull/91\x1b\\#91\x1b]8;;\x1b\\ ok\n";
        let grid = parse_ansi(link.as_bytes());
        assert_eq!((grid.cols, grid.rows.len()), (6, 1));

        let grid = parse_ansi(b"\x1b]8;;https://x.y\x07#9\x1b]8;;\x07\x1b(Bz\n");
        assert_eq!((grid.cols, grid.rows.len()), (3, 1));
    }

    #[test]
    fn parse_ansi_counts_wide_glyphs_as_two_columns() {
        let grid = parse_ansi("a你b\n".as_bytes());
        assert_eq!((grid.cols, grid.rows.len()), (4, 1));
    }

    #[test]
    fn parser_reads_rimz_tmux_and_zellij_sgr_forms() {
        // RimZ combined ESC[0;...m with truecolor, 256-color, and 16-color codes.
        let rimz = concat!(
            "\x1b[0;1;2;38;2;122;162;247;48;2;40;52;87mA",
            "\x1b[0;38;5;196;48;5;234mB",
            "\x1b[0;31;100mC\x1b[0m\n",
        );
        let grid = parse_ansi(rimz.as_bytes());
        assert_eq!((grid.cols, grid.rows.len()), (3, 1));
        assert_eq!(
            grid.rows[0][0].style,
            Style {
                fg: Some(Rgb(122, 162, 247)),
                bg: Some(Rgb(40, 52, 87)),
                bold: true,
                dim: true,
                ..Style::default()
            }
        );
        assert_eq!(
            grid.rows[0][1].style,
            Style {
                fg: Some(indexed_rgb(196)),
                bg: Some(indexed_rgb(234)),
                ..Style::default()
            }
        );
        assert_eq!(
            grid.rows[0][2].style,
            Style {
                fg: Some(indexed_rgb(1)),
                bg: Some(indexed_rgb(8)),
                ..Style::default()
            }
        );

        // tmux incremental SGR with 39/49, 0;1 / 0;2, and state carrying across newlines.
        let tmux = "\x1b[1;3;38;5;16;48;2;1;2;3mX\n\x1b[39;49;4mY\x1b[0;2;7mZ\n";
        let grid = parse_ansi(tmux.as_bytes());
        assert_eq!((grid.cols, grid.rows.len()), (2, 2));
        assert_eq!(
            grid.rows[0][0].style,
            Style {
                fg: Some(Rgb(0, 0, 0)),
                bg: Some(Rgb(1, 2, 3)),
                bold: true,
                italic: true,
                ..Style::default()
            }
        );
        assert_eq!(
            grid.rows[1][0].style,
            Style {
                fg: None,
                bg: None,
                bold: true,
                italic: true,
                underline: true,
                ..Style::default()
            }
        );
        assert_eq!(
            grid.rows[1][1].style,
            Style {
                dim: true,
                reverse: true,
                ..Style::default()
            }
        );

        // Zellij one-field-per-sequence form with ESC[m and 22 then 1.
        let zellij = "\x1b[2m\x1b[3m\x1b[91mP\x1b[22m\x1b[1m\x1b[23mQ\x1b[mR\x1b[m\n";
        let grid = parse_ansi(zellij.as_bytes());
        assert_eq!((grid.cols, grid.rows.len()), (3, 1));
        assert_eq!(
            grid.rows[0][0].style,
            Style {
                fg: Some(indexed_rgb(9)),
                dim: true,
                italic: true,
                ..Style::default()
            }
        );
        assert_eq!(
            grid.rows[0][1].style,
            Style {
                fg: Some(indexed_rgb(9)),
                bold: true,
                dim: false,
                italic: false,
                ..Style::default()
            }
        );
        assert_eq!(grid.rows[0][2].style, Style::default());
    }

    #[test]
    fn parser_dimensions_and_columns_handle_escapes_wide_glyphs_and_malformed_inputs() {
        let cases: &[(&str, &[u8], (usize, usize))] = &[
            (
                "osc8-hyperlink",
                "\x1b]8;;https://github.com/o/r/pull/91\x1b\\#91\x1b]8;;\x1b\\ ok\n".as_bytes(),
                (6, 1),
            ),
            ("wide-glyph", "a你b\n".as_bytes(), (4, 1)),
            (
                "variation-selector",
                "\x1b[38;2;1;2;3m⏸\u{fe0e} ☀\u{fe0e}\x1b[0m\n".as_bytes(),
                (3, 1),
            ),
            (
                "unknown-and-non-sgr",
                b"\x1b[2K\x1b[58;2;1;2;3m\x1b[99m\x1b[>4;2m\x1b[38;5;999m\x1b[38;2;1;2mhi\x1b[1 q\n",
                (2, 1),
            ),
            ("unterminated-csi", b"ab\x1b[38;2;1\ncd\n", (2, 2)),
            ("unterminated-osc", b"ab\x1b]8;;https://x\ncd\n", (2, 2)),
            ("trailing-esc", b"ab\x1b", (2, 1)),
            ("invalid-utf8", b"\x1b[31m\xff\xfe\x1b[0mok\n", (4, 1)),
            (
                "kitty-placeholder",
                "\u{10eeee}\u{0305}\u{0305}ok\n".as_bytes(),
                (3, 1),
            ),
            ("unequal-rows", b"short\na wider live row\n", (16, 2)),
        ];

        let actual: Vec<(&str, (usize, usize))> = cases
            .iter()
            .map(|&(name, input, _)| {
                let parsed = parse_ansi(input);
                (name, (parsed.cols, parsed.rows.len()))
            })
            .collect();
        let expected: Vec<(&str, (usize, usize))> = cases
            .iter()
            .map(|&(name, _, expected)| (name, expected))
            .collect();
        assert_eq!(actual, expected, "parser grid dimensions mismatch");

        // Wide glyph advances the next cell by 2 columns, and variation selectors advance by 0.
        let wide = parse_ansi("a你b\n".as_bytes());
        let cols: Vec<(usize, usize, &str)> = wide.rows[0]
            .iter()
            .map(|cell| (cell.col, cell.width, cell.text.as_str()))
            .collect();
        assert_eq!(cols, vec![(0, 1, "a"), (1, 2, "你"), (3, 1, "b")]);

        let vs = parse_ansi("⏸\u{fe0e}x\n".as_bytes());
        let cols: Vec<(usize, usize, &str)> = vs.rows[0]
            .iter()
            .map(|cell| (cell.col, cell.width, cell.text.as_str()))
            .collect();
        assert_eq!(cols, vec![(0, 1, "⏸\u{fe0e}"), (1, 1, "x")]);

        // Invalid UTF-8 and unknown SGR never shift a later cell.
        let bad = parse_ansi(b"\x1b[31m\xff\xfe\x1b[0mok\n");
        assert_eq!(bad.rows[0][2].col, 2);
        assert_eq!(bad.rows[0][2].text, "o");
        assert_eq!(bad.rows[0][3].col, 3);
        assert_eq!(bad.rows[0][3].text, "k");

        // Kitty placeholder occupies one cell without shifting `ok`.
        let kitty = parse_ansi("\u{10eeee}\u{0305}\u{0305}ok\n".as_bytes());
        assert_eq!(kitty.rows[0][1].col, 1);
        assert_eq!(kitty.rows[0][1].text, "o");
    }

    #[test]
    fn parse_ansi_collects_kitty_transmits_chunked_payloads_and_virtual_placements() {
        use super::super::pixel_wire::{PLACEHOLDER, ROW_COLUMN_DIACRITICS};
        use super::super::png::test_helpers::{base64_encode, minimal_png_with_size};

        let meter_b64 = base64_encode(&minimal_png_with_size(32, 16));
        let logo_b64 = base64_encode(&minimal_png_with_size(288, 272));
        let split_a = logo_b64.len() / 3;
        let split_b = (logo_b64.len() * 2) / 3;
        let (c0, rest) = logo_b64.split_at(split_a);
        let (c1, c2) = rest.split_at(split_b - split_a);

        // Single-chunk transmit + chunked transmit + placements carrying p=1 and q=2,
        // plus an OSC 8 link and placeholder cells using high diacritic indices.
        let mut ansi = String::new();
        ansi.push_str(&format!(
            "\x1b_Ga=t,f=100,i=5374208,q=2;{meter_b64}\x1b\\\x1b_Ga=p,U=1,i=5374208,p=1,c=4,r=1,q=2;\x1b\\"
        ));
        ansi.push_str(&format!(
            "\x1b_Ga=t,f=100,i=5374080,q=2,m=1;{c0}\x1b\\\x1b_Gm=1;{c1}\x1b\\\x1b_Gm=0;{c2}\x1b\\\x1b_Ga=p,U=1,i=5374080,p=1,c=9,r=4,q=2;\x1b\\"
        ));
        // Ignored/malformed APCs: non-PNG format, truncated chunked transfer, id=0,
        // out-of-range placement dimension, invalid base64 payload.
        ansi.push_str(&format!(
            "\x1b_Ga=t,f=32,i=10,q=2;{meter_b64}\x1b\\\x1b_Ga=t,f=100,i=11,q=2,m=1;{c0}\x1b\\\x1b_Ga=p,U=1,i=11,c=2,r=1;\x1b\\\x1b_Ga=t,f=100,i=0,q=2;{meter_b64}\x1b\\\x1b_Ga=p,U=1,i=12,c={},r=1;\x1b\\\x1b_Ga=t,f=100,i=13,q=2;not\"valid!base64\x1b\\",
            ROW_COLUMN_DIACRITICS.len() + 1
        ));
        ansi.push_str(&format!(
            "\x1b]8;;https://example.test\x1b\\\x1b[38;2;82;1;0m{PLACEHOLDER}{}{}{PLACEHOLDER}{}{}\x1b]8;;\x1b\\\x1b[0mok\n",
            ROW_COLUMN_DIACRITICS[0],
            ROW_COLUMN_DIACRITICS[0],
            ROW_COLUMN_DIACRITICS[0],
            ROW_COLUMN_DIACRITICS[ROW_COLUMN_DIACRITICS.len() - 1],
        ));
        ansi.push_str("tail\x1b_Ga=t,f=100,i=99,q=2;unterminated\n");

        let grid = parse_ansi(ansi.as_bytes());
        assert_eq!(
            (grid.cols, grid.rows.len()),
            (4, 2),
            "kitty APCs must add zero columns and zero rows"
        );
        assert_eq!(
            grid.images.get(&5_374_208),
            Some(&KittyImage {
                base64: meter_b64,
                width: 32,
                height: 16,
            }),
            "single-chunk PNG transmit must be retained with IHDR dimensions"
        );
        assert_eq!(
            grid.images.get(&5_374_080),
            Some(&KittyImage {
                base64: logo_b64,
                width: 288,
                height: 272,
            }),
            "multi-chunk PNG transmit must be reassembled with IHDR dimensions"
        );
        assert_eq!(
            grid.placements.get(&5_374_208),
            Some(&KittyPlacement { cols: 4, rows: 1 })
        );
        assert_eq!(
            grid.placements.get(&5_374_080),
            Some(&KittyPlacement { cols: 9, rows: 4 })
        );
        // Malformed or incomplete transmits must be rejected; valid placement for id 11 stays
        // inert without a complete image.
        for rejected in [0, 10, 11, 13, 99] {
            assert!(
                !grid.images.contains_key(&rejected),
                "malformed transmit id {rejected} must not be stored: {:?}",
                grid.images.keys().collect::<Vec<_>>()
            );
        }
        assert!(
            !grid.placements.contains_key(&12),
            "out-of-range placement dimension must be ignored"
        );
        assert_eq!(
            (
                grid.rows[0][0].col,
                grid.rows[0][1].col,
                grid.rows[0][2].col,
                grid.rows[0][2].text.as_str(),
            ),
            (0, 1, 2, "o"),
            "placeholder clusters at min and max diacritics must occupy 1 cell each"
        );
    }

    #[test]
    fn parse_ansi_accepts_kitty_apc_without_semicolon_payload() {
        use super::super::png::test_helpers::{base64_encode, minimal_png_with_size};

        let meter_b64 = base64_encode(&minimal_png_with_size(32, 16));
        let ansi = format!(
            "\x1b_Ga=t,f=100,i=42,q=2,m=1;{meter_b64}\x1b\\\x1b_Gm=0\x1b\\\x1b_Ga=p,U=1,i=42,c=4,r=1\x1b\\\x1b_Ga=t,f=100,i=43,q=2\x1b\\ok\n"
        );

        let grid = parse_ansi(ansi.as_bytes());
        assert_eq!(
            (grid.cols, grid.rows.len()),
            (2, 1),
            "semicolon-less kitty APCs must add zero columns and zero rows"
        );
        assert_eq!(
            grid.images.get(&42),
            Some(&KittyImage {
                base64: meter_b64,
                width: 32,
                height: 16,
            }),
            "final empty chunk without ';' must finish the chunked PNG transmit"
        );
        assert_eq!(
            grid.placements.get(&42),
            Some(&KittyPlacement { cols: 4, rows: 1 }),
            "virtual placement without ';' must be retained"
        );
        assert!(
            !grid.images.contains_key(&43),
            "empty transmit without ';' must still be rejected as invalid PNG"
        );
    }

    #[test]
    fn parser_segments_emoji_grapheme_clusters_and_controls() {
        let cases = [
            ("zwj", "👩‍💻X\n", "👩‍💻"),
            ("skin-tone", "👍🏽X\n", "👍🏽"),
            ("flag", "🇯🇵X\n", "🇯🇵"),
        ];
        let actual: Vec<_> = cases
            .iter()
            .map(|&(name, input, _)| {
                let grid = parse_ansi(input.as_bytes());
                let cells: Vec<(usize, usize, String)> = grid.rows[0]
                    .iter()
                    .map(|cell| (cell.col, cell.width, cell.text.clone()))
                    .collect();
                (name, grid.cols, cells)
            })
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|&(name, _, emoji)| {
                (
                    name,
                    3,
                    vec![(0, 2, emoji.to_owned()), (2, 1, "X".to_owned())],
                )
            })
            .collect();
        assert_eq!(actual, expected, "emoji grapheme cluster column mismatch");

        // Zero-width cluster arriving after an escape still joins the cell before it.
        let split_mark = parse_ansi("a\x1b[0m\u{0301}b\n".as_bytes());
        let cols: Vec<(usize, usize, &str)> = split_mark.rows[0]
            .iter()
            .map(|cell| (cell.col, cell.width, cell.text.as_str()))
            .collect();
        assert_eq!(split_mark.cols, 2);
        assert_eq!(cols, vec![(0, 1, "a\u{0301}"), (1, 1, "b")]);

        // C0 control bytes take no cell and do not attach to the previous cell.
        let controls = parse_ansi(b"a\x00\x07\t\rb\n");
        let cols: Vec<(usize, usize, &str)> = controls.rows[0]
            .iter()
            .map(|cell| (cell.col, cell.width, cell.text.as_str()))
            .collect();
        assert_eq!(controls.cols, 2);
        assert_eq!(cols, vec![(0, 1, "a"), (1, 1, "b")]);

        // Invalid UTF-8 produces one U+FFFD cell per invalid sequence.
        let invalid = parse_ansi(b"a\xffb\n");
        let cols: Vec<(usize, usize, &str)> = invalid.rows[0]
            .iter()
            .map(|cell| (cell.col, cell.width, cell.text.as_str()))
            .collect();
        assert_eq!(invalid.cols, 3);
        assert_eq!(cols, vec![(0, 1, "a"), (1, 1, "\u{fffd}"), (2, 1, "b")]);
    }
}
