//! Contact-sheet SVG composition at half scale with tile headers and size-cap refusal.

use std::fmt::Write as _;

use anyhow::{Result, bail};
use unicode_width::UnicodeWidthChar;

use super::index::RenderedFrame;
use super::svg::{FONT_FAMILY, RenderedSvg, push_xml_escaped};

pub(super) const DEFAULT_SHEET_COLUMNS: usize = 6;
pub(super) const RSVG_MAX_DIMENSION_PX: u32 = 32_767;

const SHEET_MARGIN_PX: u64 = 16;
const TILE_GAP_PX: u64 = 16;
const TILE_HEADER_HEIGHT_PX: u64 = 44;
const HEADER_FONT_PX: u32 = 14;
const LABEL_FONT_PX: u32 = 12;

const SHEET_BG: &str = "#15161e";
const TILE_HEADER_BG: &str = "#24283b";
const TILE_BORDER: &str = "#414868";
const STEM_FG: &str = "#c0caf5";
const TIME_FG: &str = "#7aa2f7";
const LABEL_FG: &str = "#a9b1d6";
const KEY_BG: &str = "#3b2f1e";
const KEY_FG: &str = "#e0af68";

/// Format a scenario timestamp in milliseconds concisely as seconds (`0.0s`, `6.1s`, `17.06s`).
pub(super) fn format_timestamp_ms(t_ms: u64) -> String {
    let secs = t_ms / 1_000;
    let ms = t_ms % 1_000;
    if ms.is_multiple_of(100) {
        format!("{secs}.{}s", ms / 100)
    } else if ms.is_multiple_of(10) {
        format!("{secs}.{:02}s", ms / 10)
    } else {
        format!("{secs}.{ms:03}s")
    }
}

/// Compose one standalone SVG contact sheet nesting every frame at half scale.
/// Refuses before building when either side would exceed `rsvg-convert`'s 32767 px limit.
pub(super) fn build_sheet_svg(
    scenario_name: &str,
    frames: &[RenderedFrame],
    columns: usize,
) -> Result<RenderedSvg> {
    if frames.is_empty() {
        bail!("contact sheet for {scenario_name} has no frames");
    }
    let max_frame_w = frames
        .iter()
        .map(|item| u64::from(item.rendered.width))
        .max()
        .unwrap_or(0);
    let max_frame_h = frames
        .iter()
        .map(|item| u64::from(item.rendered.height))
        .max()
        .unwrap_or(0);
    let scaled_w = max_frame_w.div_ceil(2);
    let scaled_h = max_frame_h.div_ceil(2);
    let cols = (columns.min(frames.len()).max(1)) as u64;
    let rows = (frames.len() as u64).div_ceil(cols);
    let tile_w = scaled_w;
    let tile_h = TILE_HEADER_HEIGHT_PX + scaled_h;
    let sheet_w = 2 * SHEET_MARGIN_PX
        + cols.saturating_mul(tile_w)
        + cols.saturating_sub(1).saturating_mul(TILE_GAP_PX);
    let sheet_h = 2 * SHEET_MARGIN_PX
        + rows.saturating_mul(tile_h)
        + rows.saturating_sub(1).saturating_mul(TILE_GAP_PX);

    if sheet_w > u64::from(RSVG_MAX_DIMENSION_PX) || sheet_h > u64::from(RSVG_MAX_DIMENSION_PX) {
        bail!(
            "contact sheet for {scenario_name} ({} frames, {cols}x{rows} grid) would be {sheet_w}x{sheet_h}px, exceeding rsvg-convert's {RSVG_MAX_DIMENSION_PX}px side limit; narrow the selection with --window A..B or --every N, or adjust --columns N",
            frames.len()
        );
    }

    let capacity: usize = frames
        .iter()
        .map(|item| item.rendered.svg.len() + 512)
        .sum();
    let mut svg = String::with_capacity(capacity + 256);
    let _ = write!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{sheet_w}" height="{sheet_h}" viewBox="0 0 {sheet_w} {sheet_h}">"#
    );
    let _ = write!(
        svg,
        r#"<rect width="{sheet_w}" height="{sheet_h}" fill="{SHEET_BG}"/>"#
    );

    let max_label_cols = (tile_w.saturating_sub(16) / 8).max(8) as usize;

    for (idx, item) in frames.iter().enumerate() {
        let col = (idx as u64) % cols;
        let row = (idx as u64) / cols;
        let tile_x = SHEET_MARGIN_PX + col * (tile_w + TILE_GAP_PX);
        let tile_y = SHEET_MARGIN_PX + row * (tile_h + TILE_GAP_PX);
        let frame_y = tile_y + TILE_HEADER_HEIGHT_PX;

        let _ = write!(
            svg,
            r#"<rect x="{tile_x}" y="{tile_y}" width="{tile_w}" height="{TILE_HEADER_HEIGHT_PX}" fill="{TILE_HEADER_BG}"/>"#
        );

        let stem = item.stem();
        let time = format_timestamp_ms(item.t_ms);
        let stem_x = tile_x + 8;
        let time_x = stem_x + (stem.chars().count() as u64) * 9 + 10;
        let line1_y = tile_y + 18;
        let line2_y = tile_y + 36;

        let _ = write!(svg, r#"<g font-family="{FONT_FAMILY}">"#);
        let _ = write!(
            svg,
            r#"<text x="{stem_x}" y="{line1_y}" font-size="{HEADER_FONT_PX}" font-weight="bold" fill="{STEM_FG}">"#
        );
        push_xml_escaped(&mut svg, stem);
        svg.push_str("</text>");

        let _ = write!(
            svg,
            r#"<text x="{time_x}" y="{line1_y}" font-size="{HEADER_FONT_PX}" fill="{TIME_FG}">{time}</text>"#
        );

        if item.key {
            let badge_w = 36u64;
            let badge_x = tile_x + tile_w.saturating_sub(badge_w + 8);
            let badge_y = tile_y + 5;
            let _ = write!(
                svg,
                r#"<rect x="{badge_x}" y="{badge_y}" width="{badge_w}" height="17" rx="3" fill="{KEY_BG}"/><text x="{}" y="{line1_y}" font-size="12" font-weight="bold" fill="{KEY_FG}">KEY</text>"#,
                badge_x + 6
            );
        }

        if !item.label.is_empty() {
            let label = truncate_label(&item.label, max_label_cols);
            let _ = write!(
                svg,
                r#"<text x="{stem_x}" y="{line2_y}" font-size="{LABEL_FONT_PX}" fill="{LABEL_FG}">"#
            );
            push_xml_escaped(&mut svg, &label);
            svg.push_str("</text>");
        }
        svg.push_str("</g>");

        let _ = write!(
            svg,
            r#"<g transform="translate({tile_x},{frame_y}) scale(0.5)">{}</g>"#,
            item.rendered.svg
        );
        let _ = write!(
            svg,
            r#"<rect x="{tile_x}" y="{tile_y}" width="{tile_w}" height="{tile_h}" fill="none" stroke="{TILE_BORDER}" stroke-width="1"/>"#
        );
    }

    svg.push_str("</svg>");
    Ok(RenderedSvg {
        svg,
        width: sheet_w as u32,
        height: sheet_h as u32,
    })
}

fn truncate_label(label: &str, max_cols: usize) -> String {
    let mut width = 0usize;
    let mut out = String::new();
    for ch in label.chars() {
        let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_w > max_cols {
            while width + 1 > max_cols {
                let Some(popped) = out.pop() else {
                    break;
                };
                width = width.saturating_sub(UnicodeWidthChar::width(popped).unwrap_or(0));
            }
            out.push('…');
            return out;
        }
        out.push(ch);
        width += ch_w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::svg::render_ansi_to_svg;
    use super::*;

    fn rendered_frame(
        frame: usize,
        t_ms: u64,
        key: bool,
        label: &str,
        cols: usize,
        rows: usize,
    ) -> RenderedFrame {
        let mut ansi = String::new();
        let line = "x".repeat(cols);
        for _ in 0..rows {
            ansi.push_str(&line);
            ansi.push('\n');
        }
        let rendered = render_ansi_to_svg(ansi.as_bytes()).expect("render stub frame");
        RenderedFrame {
            t_ms,
            label: label.to_owned(),
            key,
            ansi_file: format!("{frame:04}.ansi"),
            rendered,
        }
    }

    #[test]
    fn format_timestamp_ms_formats_seconds_cleanly() {
        let cases = [
            (0, "0.0s"),
            (100, "0.1s"),
            (6_000, "6.0s"),
            (6_100, "6.1s"),
            (17_060, "17.06s"),
            (17_065, "17.065s"),
        ];
        let actual: Vec<_> = cases
            .iter()
            .map(|&(ms, _)| (ms, format_timestamp_ms(ms)))
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|&(ms, text)| (ms, text.to_owned()))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn build_sheet_svg_nests_half_scale_frames_with_headers_and_key_marks() {
        let frames = vec![
            rendered_frame(5, 6_000, true, "ask <review> & ship", 54, 34),
            rendered_frame(6, 6_100, false, "", 54, 34),
            rendered_frame(7, 17_060, true, "expanded", 54, 34),
        ];
        let sheet = build_sheet_svg("pilot", &frames, 2).expect("build 2-col sheet");

        // 54x34 frame is 818x1096 -> half scale 409x548.
        assert!(
            sheet.width > 818 && sheet.height > 1096,
            "2x2 half-scale grid should fit two 409px tiles across and two 548px+header rows down: {}x{}",
            sheet.width,
            sheet.height
        );
        assert!(
            sheet.svg.starts_with(&format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}">"#,
                sheet.width, sheet.height, sheet.width, sheet.height
            )),
            "unexpected sheet SVG root header"
        );
        // Each frame SVG is nested at half scale via scale(0.5).
        assert_eq!(
            sheet.svg.matches("scale(0.5)").count(),
            3,
            "expected 3 half-scale nested frame transforms: {}",
            sheet.svg
        );
        // Frame stems, timestamps, XML-escaped beat label, and KEY mark on key frames only.
        assert!(sheet.svg.contains(">0005<"), "missing frame stem 0005");
        assert!(sheet.svg.contains(">0006<"), "missing frame stem 0006");
        assert!(sheet.svg.contains(">0007<"), "missing frame stem 0007");
        assert!(sheet.svg.contains(">6.0s<"), "missing time 6.0s");
        assert!(sheet.svg.contains(">6.1s<"), "missing time 6.1s");
        assert!(sheet.svg.contains(">17.06s<"), "missing time 17.06s");
        assert!(
            sheet.svg.contains("ask &lt;review&gt; &amp; ship"),
            "beat label must be XML-escaped"
        );
        assert_eq!(
            sheet.svg.matches(">KEY<").count(),
            2,
            "exactly the 2 key frames must carry a KEY mark"
        );
    }

    #[test]
    fn build_sheet_svg_refuses_sheets_exceeding_rsvg_32767_pixel_limit() {
        let one = rendered_frame(0, 0, true, "frame", 54, 34);
        // 60 frames in 1 column: height > 60 * (548 + 44) = 35520 > 32767.
        let tall: Vec<RenderedFrame> = (0..60).map(|_| one.clone()).collect();
        let err = build_sheet_svg("pilot", &tall, 1)
            .expect_err("sheet taller than 32767px must fail before rasterizing")
            .to_string();
        assert!(
            err.contains("60")
                && err.contains("32767")
                && err.contains("--window")
                && err.contains("--every")
                && err.contains("--columns"),
            "oversize height error must report frame count, 32767 limit, and narrowing flags: {err}"
        );

        // 85 frames in 85 columns: width > 85 * 409 = 34765 > 32767.
        let wide: Vec<RenderedFrame> = (0..85).map(|_| one.clone()).collect();
        let err = build_sheet_svg("pilot", &wide, 85)
            .expect_err("sheet wider than 32767px must fail before rasterizing")
            .to_string();
        assert!(
            err.contains("85") && err.contains("32767") && err.contains("--columns"),
            "oversize width error must report frame count, 32767 limit, and --columns: {err}"
        );
    }

    #[test]
    fn build_sheet_svg_keeps_independent_clips_for_nested_pixel_frames_with_no_ids() {
        use super::super::pixel_wire::{PLACEHOLDER, ROW_COLUMN_DIACRITICS};
        use super::super::png::test_helpers::{base64_encode, minimal_png_with_size};

        let png_b64 = base64_encode(&minimal_png_with_size(16, 16));
        let id = 0x52_0100u32;
        let transmit_and_place = format!(
            "\x1b_Ga=t,f=100,i={id},q=2;{png_b64}\x1b\\\x1b_Ga=p,U=1,i={id},p=1,c=2,r=1,q=2;\x1b\\"
        );
        let fg = "\x1b[38;2;82;1;0m";
        let c0 = format!(
            "{PLACEHOLDER}{}{}",
            ROW_COLUMN_DIACRITICS[0], ROW_COLUMN_DIACRITICS[0]
        );
        let c1 = format!(
            "{PLACEHOLDER}{}{}",
            ROW_COLUMN_DIACRITICS[0], ROW_COLUMN_DIACRITICS[1]
        );

        // Frame 0 keeps only the left cell (col 0); frame 1 reuses the same id and keeps only col
        // 1.
        let ansi0 = format!("{transmit_and_place}{fg}{c0}\x1b[0mA\n");
        let ansi1 = format!("{transmit_and_place}B{fg}{c1}\x1b[0m\n");
        let frames = vec![
            RenderedFrame {
                t_ms: 0,
                label: "left".to_owned(),
                key: true,
                ansi_file: "0000.ansi".to_owned(),
                rendered: render_ansi_to_svg(ansi0.as_bytes()).expect("render frame 0"),
            },
            RenderedFrame {
                t_ms: 100,
                label: "right".to_owned(),
                key: false,
                ansi_file: "0001.ansi".to_owned(),
                rendered: render_ansi_to_svg(ansi1.as_bytes()).expect("render frame 1"),
            },
        ];

        let sheet = build_sheet_svg("pixel", &frames, 2).expect("build pixel sheet");
        assert!(
            !sheet.svg.contains(" id=\"") && !sheet.svg.contains("clipPath"),
            "sheet SVG must carry no document-global ids or clipPaths: {}",
            sheet.svg
        );
        let left_clip = format!(
            r#"<svg x="4" y="4" width="15" height="32" overflow="hidden"><image x="0" y="0" width="30" height="32" preserveAspectRatio="none" image-rendering="pixelated" href="data:image/png;base64,{png_b64}"/></svg>"#
        );
        let right_clip = format!(
            r#"<svg x="19" y="4" width="15" height="32" overflow="hidden"><image x="-15" y="0" width="30" height="32" preserveAspectRatio="none" image-rendering="pixelated" href="data:image/png;base64,{png_b64}"/></svg>"#
        );
        assert!(
            sheet.svg.contains(&left_clip) && sheet.svg.contains(&right_clip),
            "nested frames in one sheet must keep distinct clip viewports:\nleft: {left_clip}\nright: {right_clip}\nsheet: {}",
            sheet.svg
        );
    }
}
