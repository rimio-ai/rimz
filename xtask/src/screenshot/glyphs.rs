//! Geometric SVG primitives for Box Drawing (U+2500..=U+257F), Block Elements
//! (U+2580..=U+259F), Braille (U+2800..=U+28FF), and Legacy Computing eighth blocks
//! (U+1FB70..=U+1FB8B), sized to meet cell edges cleanly without font-outline seams.

use std::fmt::Write as _;

use super::palette::Rgb;

// Light stroke matches Ghostty's `max(1, ceil(underline thickness))` for Cascadia
// Code NF at 26px (26 * 100 / 2048 = 1.27 -> 2px); heavy is twice light.
const LIGHT: u32 = 2;
const HEAVY: u32 = 4;

/// Cell bounding box and foreground paint for a geometric glyph.
#[derive(Clone, Copy)]
pub(super) struct CellPaint {
    pub(super) x: u32,
    pub(super) y: u32,
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) fg: Rgb,
    pub(super) dim: bool,
}

impl CellPaint {
    fn fill_rect(self, out: &mut String, dx: u32, dy: u32, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let x = self.x + dx;
        let y = self.y + dy;
        let hex = self.fg.hex();
        let _ = write!(
            out,
            r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{hex}" shape-rendering="crispEdges"/>"#
        );
    }

    fn fill_cell_shaded(self, out: &mut String, opacity: &'static str) {
        if self.w == 0 || self.h == 0 {
            return;
        }
        let (x, y, w, h) = (self.x, self.y, self.w, self.h);
        let hex = self.fg.hex();
        let _ = write!(
            out,
            r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{hex}" fill-opacity="{opacity}" shape-rendering="crispEdges"/>"#
        );
    }
}

pub(super) fn is_geometric(ch: char) -> bool {
    matches!(
        ch,
        '\u{21BA}'
            | '\u{21BB}'
            | '\u{23F8}'
            | '\u{2442}'
            | '\u{2443}'
            | '\u{2500}'..='\u{257F}'
            | '\u{2580}'..='\u{259F}'
            | '\u{2800}'..='\u{28FF}'
            | '\u{1FB70}'..='\u{1FB8B}'
    )
}

pub(super) fn write_geometric_glyph(out: &mut String, ch: char, cell: CellPaint) {
    let group_start = out.len();
    if cell.dim {
        out.push_str(r#"<g opacity="0.5">"#);
    }
    let body_start = out.len();
    match ch {
        '\u{21BA}' => draw_open_circle_arrow(out, cell, false),
        '\u{21BB}' => draw_open_circle_arrow(out, cell, true),
        '\u{23F8}' => draw_pause(out, cell),
        '\u{2442}' => draw_ocr_fork(out, cell, false),
        '\u{2443}' => draw_ocr_fork(out, cell, true),
        '\u{2500}'..='\u{257F}' => draw_box_drawing(out, ch, cell),
        '\u{2580}'..='\u{259F}' => draw_block_element(out, ch, cell),
        '\u{2800}'..='\u{28FF}' => draw_braille(out, ch, cell),
        '\u{1FB70}'..='\u{1FB8B}' => draw_legacy_eighth(out, ch, cell),
        _ => {}
    }
    if cell.dim {
        if out.len() == body_start {
            out.truncate(group_start);
        } else {
            out.push_str("</g>");
        }
    }
}

fn eighth_x(w: u32, n: u32) -> u32 {
    (n * w + 4) / 8
}

fn eighth_y(h: u32, n: u32) -> u32 {
    (n * h + 4) / 8
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Weight {
    None,
    Light,
    Heavy,
    Double,
}

fn draw_box_drawing(out: &mut String, ch: char, cell: CellPaint) {
    match ch {
        // Dashed horizontal and vertical rules.
        '\u{2504}' => draw_h_dashes(out, cell, 3, LIGHT),
        '\u{2505}' => draw_h_dashes(out, cell, 3, HEAVY),
        '\u{2506}' => draw_v_dashes(out, cell, 3, LIGHT),
        '\u{2507}' => draw_v_dashes(out, cell, 3, HEAVY),
        '\u{2508}' => draw_h_dashes(out, cell, 4, LIGHT),
        '\u{2509}' => draw_h_dashes(out, cell, 4, HEAVY),
        '\u{250A}' => draw_v_dashes(out, cell, 4, LIGHT),
        '\u{250B}' => draw_v_dashes(out, cell, 4, HEAVY),
        '\u{254C}' => draw_h_dashes(out, cell, 2, LIGHT),
        '\u{254D}' => draw_h_dashes(out, cell, 2, HEAVY),
        '\u{254E}' => draw_v_dashes(out, cell, 2, LIGHT),
        '\u{254F}' => draw_v_dashes(out, cell, 2, HEAVY),
        // Rounded corners.
        '\u{256D}'..='\u{2570}' => draw_arc_corner(out, ch, cell),
        // Diagonals.
        '\u{2571}' => draw_diagonal(out, cell, true),
        '\u{2572}' => draw_diagonal(out, cell, false),
        '\u{2573}' => {
            draw_diagonal(out, cell, true);
            draw_diagonal(out, cell, false);
        }
        // Orthogonal box-drawing lines, corners, tees, crosses, and half rules.
        other => {
            if let Some(arms) = box_arms(other) {
                draw_arms(out, cell, arms);
            }
        }
    }
}

fn draw_h_dashes(out: &mut String, cell: CellPaint, count: u32, thick: u32) {
    let top = (cell.h - thick) / 2;
    match count {
        2 => {
            let dash = (cell.w / 3).max(1);
            let pad = (cell.w.saturating_sub(2 * dash)) / 4;
            let right_start = cell.w.saturating_sub(pad + dash);
            cell.fill_rect(out, pad, top, dash, thick);
            cell.fill_rect(out, right_start, top, dash, thick);
        }
        3 => {
            let period = (cell.w / 3).max(2);
            let dash = (period * 3 / 5).max(1);
            for i in 0..3 {
                cell.fill_rect(out, i * period, top, dash, thick);
            }
        }
        _ => {
            let period = (cell.w / 4).max(2);
            let dash = (period / 2).max(1);
            for i in 0..4 {
                cell.fill_rect(out, i * period, top, dash, thick);
            }
        }
    }
}

fn draw_v_dashes(out: &mut String, cell: CellPaint, count: u32, thick: u32) {
    let left = (cell.w - thick) / 2;
    let period = (cell.h / count).max(2);
    let gap = (period / 4).max(1);
    let dash = period.saturating_sub(gap).max(1);
    let offset = gap / 2;
    for i in 0..count {
        cell.fill_rect(out, left, i * period + offset, thick, dash);
    }
}

fn draw_arc_corner(out: &mut String, ch: char, cell: CellPaint) {
    let (x, y, w, h) = (cell.x, cell.y, cell.w, cell.h);
    let cx = x + w / 2;
    let cy = y + h / 2;
    let r = (w / 2).min(h / 2);
    let d = match ch {
        '\u{256D}' => format!(
            "M {cx} {} L {cx} {} A {r} {r} 0 0 1 {} {cy} L {} {cy}",
            y + h,
            cy + r,
            cx + r,
            x + w
        ),
        '\u{256E}' => format!(
            "M {x} {cy} L {} {cy} A {r} {r} 0 0 1 {cx} {} L {cx} {}",
            cx - r,
            cy + r,
            y + h
        ),
        '\u{256F}' => format!(
            "M {cx} {y} L {cx} {} A {r} {r} 0 0 1 {} {cy} L {x} {cy}",
            cy - r,
            cx - r
        ),
        '\u{2570}' => format!(
            "M {cx} {y} L {cx} {} A {r} {r} 0 0 0 {} {cy} L {} {cy}",
            cy - r,
            cx + r,
            x + w
        ),
        _ => return,
    };
    let hex = cell.fg.hex();
    let _ = write!(
        out,
        r#"<path d="{d}" fill="none" stroke="{hex}" stroke-width="{LIGHT}"/>"#
    );
}

fn draw_diagonal(out: &mut String, cell: CellPaint, rising: bool) {
    // Filled ribbon of perpendicular width LIGHT, clipped to the cell rectangle.
    let wf = f64::from(cell.w);
    let hf = f64::from(cell.h);
    let hypot = wf.hypot(hf);
    let half = f64::from(LIGHT) / 2.0;
    let dx = (half * hypot / hf).min(wf);
    let dy = (half * hypot / wf).min(hf);
    let x0 = f64::from(cell.x);
    let y0 = f64::from(cell.y);
    let x1 = x0 + wf;
    let y1 = y0 + hf;
    let d = if rising {
        format!(
            "M {x0:.2} {:.2} L {:.2} {y0:.2} L {x1:.2} {y0:.2} L {x1:.2} {:.2} L {:.2} {y1:.2} L {x0:.2} {y1:.2} Z",
            y1 - dy,
            x1 - dx,
            y0 + dy,
            x0 + dx
        )
    } else {
        format!(
            "M {x0:.2} {y0:.2} L {:.2} {y0:.2} L {x1:.2} {:.2} L {x1:.2} {y1:.2} L {:.2} {y1:.2} L {x0:.2} {:.2} Z",
            x0 + dx,
            y1 - dy,
            x1 - dx,
            y0 + dy
        )
    };
    let hex = cell.fg.hex();
    let _ = write!(out, r#"<path d="{d}" fill="{hex}"/>"#);
}

fn draw_arms(out: &mut String, cell: CellPaint, arms: (Weight, Weight, Weight, Weight)) {
    let (left, right, up, down) = arms;
    let (w, h) = (cell.w, cell.h);
    let cx = w / 2;
    let cy = h / 2;
    let lx = cx - LIGHT / 2;
    let ly = cy - LIGHT / 2;
    let hx = cx - HEAVY / 2;
    let hy = cy - HEAVY / 2;

    if matches!(left, Weight::Double)
        || matches!(right, Weight::Double)
        || matches!(up, Weight::Double)
        || matches!(down, Weight::Double)
    {
        draw_double_arms(out, cell, arms);
        return;
    }

    // Fast path for unbroken straight horizontal or vertical rules so each cell is one rect.
    if up == Weight::None && down == Weight::None && left == right && left != Weight::None {
        let (top, thick) = if left == Weight::Heavy {
            (hy, HEAVY)
        } else {
            (ly, LIGHT)
        };
        cell.fill_rect(out, 0, top, w, thick);
        return;
    }
    if left == Weight::None && right == Weight::None && up == down && up != Weight::None {
        let (col_x, thick) = if up == Weight::Heavy {
            (hx, HEAVY)
        } else {
            (lx, LIGHT)
        };
        cell.fill_rect(out, col_x, 0, thick, h);
        return;
    }

    let has_v = up != Weight::None || down != Weight::None;
    let has_h = left != Weight::None || right != Weight::None;
    let (vx_min, vx_max) = if up == Weight::Heavy || down == Weight::Heavy {
        (hx, hx + HEAVY)
    } else if has_v {
        (lx, lx + LIGHT)
    } else {
        (cx, cx)
    };
    let (hy_min, hy_max) = if left == Weight::Heavy || right == Weight::Heavy {
        (hy, hy + HEAVY)
    } else if has_h {
        (ly, ly + LIGHT)
    } else {
        (cy, cy)
    };

    if left != Weight::None {
        let (top, thick) = if left == Weight::Heavy {
            (hy, HEAVY)
        } else {
            (ly, LIGHT)
        };
        let end = if has_v { vx_max } else { cx };
        cell.fill_rect(out, 0, top, end, thick);
    }
    if right != Weight::None {
        let (top, thick) = if right == Weight::Heavy {
            (hy, HEAVY)
        } else {
            (ly, LIGHT)
        };
        let start = if has_v { vx_min } else { cx };
        cell.fill_rect(out, start, top, w - start, thick);
    }
    if up != Weight::None {
        let (col_x, thick) = if up == Weight::Heavy {
            (hx, HEAVY)
        } else {
            (lx, LIGHT)
        };
        let end = if has_h { hy_max } else { cy };
        cell.fill_rect(out, col_x, 0, thick, end);
    }
    if down != Weight::None {
        let (col_x, thick) = if down == Weight::Heavy {
            (hx, HEAVY)
        } else {
            (lx, LIGHT)
        };
        let start = if has_h { hy_min } else { cy };
        cell.fill_rect(out, col_x, start, thick, h - start);
    }
}

fn draw_double_arms(
    out: &mut String,
    cell: CellPaint,
    (left, right, up, down): (Weight, Weight, Weight, Weight),
) {
    let (w, h) = (cell.w, cell.h);
    let cx = w / 2;
    let cy = h / 2;
    let lx = cx - LIGHT / 2;
    let ly = cy - LIGHT / 2;
    // Two LIGHT rails separated by a LIGHT gap, centred on (cx, cy).
    let dx1 = lx - LIGHT;
    let dx2 = lx + LIGHT;
    let dy1 = ly - LIGHT;
    let dy2 = ly + LIGHT;

    match left {
        Weight::Double => {
            let top_end = match (up, down) {
                (Weight::Double, _) => dx1 + LIGHT,
                (_, Weight::Double) => dx2 + LIGHT,
                (Weight::Light, _) | (_, Weight::Light) => lx + LIGHT,
                _ => cx,
            };
            let bot_end = match (down, up) {
                (Weight::Double, _) => dx1 + LIGHT,
                (_, Weight::Double) => dx2 + LIGHT,
                (Weight::Light, _) | (_, Weight::Light) => lx + LIGHT,
                _ => cx,
            };
            cell.fill_rect(out, 0, dy1, top_end, LIGHT);
            cell.fill_rect(out, 0, dy2, bot_end, LIGHT);
        }
        Weight::Light => {
            let end = if up == Weight::Double && down == Weight::Double && right == Weight::None {
                dx1 + LIGHT
            } else if up == Weight::Double || down == Weight::Double {
                dx2 + LIGHT
            } else {
                cx
            };
            cell.fill_rect(out, 0, ly, end, LIGHT);
        }
        _ => {}
    }

    match right {
        Weight::Double => {
            let top_start = match (up, down) {
                (Weight::Double, _) => dx2,
                (_, Weight::Double) => dx1,
                (Weight::Light, _) | (_, Weight::Light) => lx,
                _ => cx,
            };
            let bot_start = match (down, up) {
                (Weight::Double, _) => dx2,
                (_, Weight::Double) => dx1,
                (Weight::Light, _) | (_, Weight::Light) => lx,
                _ => cx,
            };
            cell.fill_rect(out, top_start, dy1, w - top_start, LIGHT);
            cell.fill_rect(out, bot_start, dy2, w - bot_start, LIGHT);
        }
        Weight::Light => {
            let start = if up == Weight::Double && down == Weight::Double && left == Weight::None {
                dx2
            } else if up == Weight::Double || down == Weight::Double {
                dx1
            } else {
                cx
            };
            cell.fill_rect(out, start, ly, w - start, LIGHT);
        }
        _ => {}
    }

    match up {
        Weight::Double => {
            let left_end = match (left, right) {
                (Weight::Double, _) => dy1 + LIGHT,
                (_, Weight::Double) => dy2 + LIGHT,
                (Weight::Light, _) | (_, Weight::Light) => ly + LIGHT,
                _ => cy,
            };
            let right_end = match (right, left) {
                (Weight::Double, _) => dy1 + LIGHT,
                (_, Weight::Double) => dy2 + LIGHT,
                (Weight::Light, _) | (_, Weight::Light) => ly + LIGHT,
                _ => cy,
            };
            cell.fill_rect(out, dx1, 0, LIGHT, left_end);
            cell.fill_rect(out, dx2, 0, LIGHT, right_end);
        }
        Weight::Light => {
            let end = if left == Weight::Double && right == Weight::Double && down == Weight::None {
                dy1 + LIGHT
            } else if left == Weight::Double || right == Weight::Double {
                dy2 + LIGHT
            } else {
                cy
            };
            cell.fill_rect(out, lx, 0, LIGHT, end);
        }
        _ => {}
    }

    match down {
        Weight::Double => {
            let left_start = match (left, right) {
                (Weight::Double, _) => dy2,
                (_, Weight::Double) => dy1,
                (Weight::Light, _) | (_, Weight::Light) => ly,
                _ => cy,
            };
            let right_start = match (right, left) {
                (Weight::Double, _) => dy2,
                (_, Weight::Double) => dy1,
                (Weight::Light, _) | (_, Weight::Light) => ly,
                _ => cy,
            };
            cell.fill_rect(out, dx1, left_start, LIGHT, h - left_start);
            cell.fill_rect(out, dx2, right_start, LIGHT, h - right_start);
        }
        Weight::Light => {
            let start = if left == Weight::Double && right == Weight::Double && up == Weight::None {
                dy2
            } else if left == Weight::Double || right == Weight::Double {
                dy1
            } else {
                cy
            };
            cell.fill_rect(out, lx, start, LIGHT, h - start);
        }
        _ => {}
    }
}

fn box_arms(ch: char) -> Option<(Weight, Weight, Weight, Weight)> {
    use Weight::{Double as D, Heavy as H, Light as L, None as N};
    let arms = match ch {
        '\u{2500}' => (L, L, N, N),
        '\u{2501}' => (H, H, N, N),
        '\u{2502}' => (N, N, L, L),
        '\u{2503}' => (N, N, H, H),
        '\u{250C}' => (N, L, N, L),
        '\u{250D}' => (N, H, N, L),
        '\u{250E}' => (N, L, N, H),
        '\u{250F}' => (N, H, N, H),
        '\u{2510}' => (L, N, N, L),
        '\u{2511}' => (H, N, N, L),
        '\u{2512}' => (L, N, N, H),
        '\u{2513}' => (H, N, N, H),
        '\u{2514}' => (N, L, L, N),
        '\u{2515}' => (N, H, L, N),
        '\u{2516}' => (N, L, H, N),
        '\u{2517}' => (N, H, H, N),
        '\u{2518}' => (L, N, L, N),
        '\u{2519}' => (H, N, L, N),
        '\u{251A}' => (L, N, H, N),
        '\u{251B}' => (H, N, H, N),
        '\u{251C}' => (N, L, L, L),
        '\u{251D}' => (N, H, L, L),
        '\u{251E}' => (N, L, H, L),
        '\u{251F}' => (N, L, L, H),
        '\u{2520}' => (N, L, H, H),
        '\u{2521}' => (N, H, H, L),
        '\u{2522}' => (N, H, L, H),
        '\u{2523}' => (N, H, H, H),
        '\u{2524}' => (L, N, L, L),
        '\u{2525}' => (H, N, L, L),
        '\u{2526}' => (L, N, H, L),
        '\u{2527}' => (L, N, L, H),
        '\u{2528}' => (L, N, H, H),
        '\u{2529}' => (H, N, H, L),
        '\u{252A}' => (H, N, L, H),
        '\u{252B}' => (H, N, H, H),
        '\u{252C}' => (L, L, N, L),
        '\u{252D}' => (H, L, N, L),
        '\u{252E}' => (L, H, N, L),
        '\u{252F}' => (H, H, N, L),
        '\u{2530}' => (L, L, N, H),
        '\u{2531}' => (H, L, N, H),
        '\u{2532}' => (L, H, N, H),
        '\u{2533}' => (H, H, N, H),
        '\u{2534}' => (L, L, L, N),
        '\u{2535}' => (H, L, L, N),
        '\u{2536}' => (L, H, L, N),
        '\u{2537}' => (H, H, L, N),
        '\u{2538}' => (L, L, H, N),
        '\u{2539}' => (H, L, H, N),
        '\u{253A}' => (L, H, H, N),
        '\u{253B}' => (H, H, H, N),
        '\u{253C}' => (L, L, L, L),
        '\u{253D}' => (H, L, L, L),
        '\u{253E}' => (L, H, L, L),
        '\u{253F}' => (H, H, L, L),
        '\u{2540}' => (L, L, H, L),
        '\u{2541}' => (L, L, L, H),
        '\u{2542}' => (L, L, H, H),
        '\u{2543}' => (H, L, H, L),
        '\u{2544}' => (L, H, H, L),
        '\u{2545}' => (H, L, L, H),
        '\u{2546}' => (L, H, L, H),
        '\u{2547}' => (H, H, H, L),
        '\u{2548}' => (H, H, L, H),
        '\u{2549}' => (H, L, H, H),
        '\u{254A}' => (L, H, H, H),
        '\u{254B}' => (H, H, H, H),
        '\u{2550}' => (D, D, N, N),
        '\u{2551}' => (N, N, D, D),
        '\u{2552}' => (N, D, N, L),
        '\u{2553}' => (N, L, N, D),
        '\u{2554}' => (N, D, N, D),
        '\u{2555}' => (D, N, N, L),
        '\u{2556}' => (L, N, N, D),
        '\u{2557}' => (D, N, N, D),
        '\u{2558}' => (N, D, L, N),
        '\u{2559}' => (N, L, D, N),
        '\u{255A}' => (N, D, D, N),
        '\u{255B}' => (D, N, L, N),
        '\u{255C}' => (L, N, D, N),
        '\u{255D}' => (D, N, D, N),
        '\u{255E}' => (N, D, L, L),
        '\u{255F}' => (N, L, D, D),
        '\u{2560}' => (N, D, D, D),
        '\u{2561}' => (D, N, L, L),
        '\u{2562}' => (L, N, D, D),
        '\u{2563}' => (D, N, D, D),
        '\u{2564}' => (D, D, N, L),
        '\u{2565}' => (L, L, N, D),
        '\u{2566}' => (D, D, N, D),
        '\u{2567}' => (D, D, L, N),
        '\u{2568}' => (L, L, D, N),
        '\u{2569}' => (D, D, D, N),
        '\u{256A}' => (D, D, L, L),
        '\u{256B}' => (L, L, D, D),
        '\u{256C}' => (D, D, D, D),
        '\u{2574}' => (L, N, N, N),
        '\u{2575}' => (N, N, L, N),
        '\u{2576}' => (N, L, N, N),
        '\u{2577}' => (N, N, N, L),
        '\u{2578}' => (H, N, N, N),
        '\u{2579}' => (N, N, H, N),
        '\u{257A}' => (N, H, N, N),
        '\u{257B}' => (N, N, N, H),
        '\u{257C}' => (L, H, N, N),
        '\u{257D}' => (N, N, L, H),
        '\u{257E}' => (H, L, N, N),
        '\u{257F}' => (N, N, H, L),
        _ => return None,
    };
    Some(arms)
}

fn draw_block_element(out: &mut String, ch: char, cell: CellPaint) {
    let (w, h) = (cell.w, cell.h);
    let mid_x = eighth_x(w, 4);
    let mid_y = eighth_y(h, 4);
    match ch {
        '\u{2580}' => cell.fill_rect(out, 0, 0, w, mid_y),
        '\u{2581}'..='\u{2588}' => {
            let n = (ch as u32) - 0x2580;
            let top = eighth_y(h, 8 - n);
            cell.fill_rect(out, 0, top, w, h - top);
        }
        '\u{2589}'..='\u{258F}' => {
            let n = 0x2590 - (ch as u32);
            cell.fill_rect(out, 0, 0, eighth_x(w, n), h);
        }
        '\u{2590}' => cell.fill_rect(out, mid_x, 0, w - mid_x, h),
        '\u{2591}' => cell.fill_cell_shaded(out, "0.25"),
        '\u{2592}' => cell.fill_cell_shaded(out, "0.5"),
        '\u{2593}' => cell.fill_cell_shaded(out, "0.75"),
        '\u{2594}' => cell.fill_rect(out, 0, 0, w, eighth_y(h, 1)),
        '\u{2595}' => {
            let left = eighth_x(w, 7);
            cell.fill_rect(out, left, 0, w - left, h);
        }
        '\u{2596}'..='\u{259F}' => {
            const TL: u8 = 1;
            const TR: u8 = 2;
            const BL: u8 = 4;
            const BR: u8 = 8;
            let mask = match ch {
                '\u{2596}' => BL,
                '\u{2597}' => BR,
                '\u{2598}' => TL,
                '\u{2599}' => TL | BL | BR,
                '\u{259A}' => TL | BR,
                '\u{259B}' => TL | TR | BL,
                '\u{259C}' => TL | TR | BR,
                '\u{259D}' => TR,
                '\u{259E}' => TR | BL,
                '\u{259F}' => TR | BL | BR,
                _ => 0,
            };
            if mask & TL != 0 {
                cell.fill_rect(out, 0, 0, mid_x, mid_y);
            }
            if mask & TR != 0 {
                cell.fill_rect(out, mid_x, 0, w - mid_x, mid_y);
            }
            if mask & BL != 0 {
                cell.fill_rect(out, 0, mid_y, mid_x, h - mid_y);
            }
            if mask & BR != 0 {
                cell.fill_rect(out, mid_x, mid_y, w - mid_x, h - mid_y);
            }
        }
        _ => {}
    }
}

fn draw_braille(out: &mut String, ch: char, cell: CellPaint) {
    let bits = (ch as u32) - 0x2800;
    if bits == 0 {
        return;
    }
    let (w, h) = (cell.w, cell.h);
    // 2x4 symmetric dot grid (for 15x32: 3x4px dots, 3px horizontal margins/gap, 4px vertical
    // gaps).
    let dot_w = (w / 4).max(2);
    let dot_h = (h / 8).max(2);
    let margin_x = (w.saturating_sub(2 * dot_w)) / 3;
    let col_x = [margin_x, w.saturating_sub(margin_x + dot_w)];
    let band_h = h / 4;
    let pad_y = (band_h.saturating_sub(dot_h)) / 2;
    const DOTS: [(u32, usize, u32); 8] = [
        (0x01, 0, 0),
        (0x02, 0, 1),
        (0x04, 0, 2),
        (0x08, 1, 0),
        (0x10, 1, 1),
        (0x20, 1, 2),
        (0x40, 0, 3),
        (0x80, 1, 3),
    ];
    for (mask, col, row) in DOTS {
        if bits & mask != 0 {
            cell.fill_rect(out, col_x[col], row * band_h + pad_y, dot_w, dot_h);
        }
    }
}

fn draw_legacy_eighth(out: &mut String, ch: char, cell: CellPaint) {
    let (w, h) = (cell.w, cell.h);
    let left_1 = eighth_x(w, 1);
    let right_7 = eighth_x(w, 7);
    let top_1 = eighth_y(h, 1);
    let bot_7 = eighth_y(h, 7);
    match ch {
        '\u{1FB70}'..='\u{1FB75}' => {
            let idx = (ch as u32) - 0x1FB70 + 1;
            let start = eighth_x(w, idx);
            let end = eighth_x(w, idx + 1);
            cell.fill_rect(out, start, 0, end - start, h);
        }
        '\u{1FB76}'..='\u{1FB7B}' => {
            let idx = (ch as u32) - 0x1FB76 + 1;
            let start = eighth_y(h, idx);
            let end = eighth_y(h, idx + 1);
            cell.fill_rect(out, 0, start, w, end - start);
        }
        '\u{1FB7C}' => {
            cell.fill_rect(out, 0, 0, left_1, h);
            cell.fill_rect(out, 0, bot_7, w, h - bot_7);
        }
        '\u{1FB7D}' => {
            cell.fill_rect(out, 0, 0, left_1, h);
            cell.fill_rect(out, 0, 0, w, top_1);
        }
        '\u{1FB7E}' => {
            cell.fill_rect(out, right_7, 0, w - right_7, h);
            cell.fill_rect(out, 0, 0, w, top_1);
        }
        '\u{1FB7F}' => {
            cell.fill_rect(out, right_7, 0, w - right_7, h);
            cell.fill_rect(out, 0, bot_7, w, h - bot_7);
        }
        '\u{1FB80}' => {
            cell.fill_rect(out, 0, 0, w, top_1);
            cell.fill_rect(out, 0, bot_7, w, h - bot_7);
        }
        '\u{1FB81}' => {
            for band in [0_u32, 2, 4, 7] {
                let start = eighth_y(h, band);
                let end = eighth_y(h, band + 1);
                cell.fill_rect(out, 0, start, w, end - start);
            }
        }
        '\u{1FB82}' => cell.fill_rect(out, 0, 0, w, eighth_y(h, 2)),
        '\u{1FB83}' => cell.fill_rect(out, 0, 0, w, eighth_y(h, 3)),
        '\u{1FB84}' => cell.fill_rect(out, 0, 0, w, eighth_y(h, 5)),
        '\u{1FB85}' => cell.fill_rect(out, 0, 0, w, eighth_y(h, 6)),
        '\u{1FB86}' => cell.fill_rect(out, 0, 0, w, eighth_y(h, 7)),
        '\u{1FB87}' => {
            let start = eighth_x(w, 6);
            cell.fill_rect(out, start, 0, w - start, h);
        }
        '\u{1FB88}' => {
            let start = eighth_x(w, 5);
            cell.fill_rect(out, start, 0, w - start, h);
        }
        '\u{1FB89}' => {
            let start = eighth_x(w, 3);
            cell.fill_rect(out, start, 0, w - start, h);
        }
        '\u{1FB8A}' => {
            let start = eighth_x(w, 2);
            cell.fill_rect(out, start, 0, w - start, h);
        }
        '\u{1FB8B}' => {
            let start = eighth_x(w, 1);
            cell.fill_rect(out, start, 0, w - start, h);
        }
        _ => {}
    }
}

fn draw_pause(out: &mut String, cell: CellPaint) {
    let bar_w = (cell.w / 5).max(2);
    let gap = bar_w;
    let left = cell.w.saturating_sub(2 * bar_w + gap) / 2;
    let top = eighth_y(cell.h, 2);
    let bot = eighth_y(cell.h, 6);
    let height = bot.saturating_sub(top);
    cell.fill_rect(out, left, top, bar_w, height);
    cell.fill_rect(out, left + bar_w + gap, top, bar_w, height);
}

fn draw_ocr_fork(out: &mut String, cell: CellPaint, inverted: bool) {
    let stem_x = (cell.w / 2).saturating_sub(LIGHT / 2);
    let offset = ((cell.w.saturating_sub(3 * LIGHT)) / 2)
        .min(cell.w / 3)
        .max(LIGHT + 1);
    let left_x = stem_x.saturating_sub(offset);
    let right_x = (stem_x + offset).min(cell.w.saturating_sub(LIGHT));
    let top = eighth_y(cell.h, 2);
    let bot = eighth_y(cell.h, 6);
    let mid_y = (top + bot).saturating_sub(LIGHT) / 2;
    let upper_h = mid_y.saturating_sub(top);
    let lower_y = mid_y + LIGHT;
    let lower_h = bot.saturating_sub(lower_y);
    let bar_w = right_x + LIGHT - left_x;

    if inverted {
        cell.fill_rect(out, stem_x, top, LIGHT, upper_h);
        cell.fill_rect(out, left_x, mid_y, bar_w, LIGHT);
        cell.fill_rect(out, left_x, lower_y, LIGHT, lower_h);
        cell.fill_rect(out, right_x, lower_y, LIGHT, lower_h);
    } else {
        cell.fill_rect(out, left_x, top, LIGHT, upper_h);
        cell.fill_rect(out, right_x, top, LIGHT, upper_h);
        cell.fill_rect(out, left_x, mid_y, bar_w, LIGHT);
        cell.fill_rect(out, stem_x, lower_y, LIGHT, lower_h);
    }
}

fn draw_open_circle_arrow(out: &mut String, cell: CellPaint, clockwise: bool) {
    let w = f64::from(cell.w);
    let h = f64::from(cell.h);
    let cx = f64::from(cell.x) + w / 2.0;
    let cy = f64::from(cell.y) + h * 0.54;
    let r = (w * 0.36).min(h * 0.24);
    let sign = if clockwise { 1.0 } else { -1.0 };

    let start_angle = 35.0_f64.to_radians();
    let end_angle = -55.0_f64.to_radians();

    let sx = cx + sign * r * start_angle.cos();
    let sy = cy + r * start_angle.sin();
    let ex = cx + sign * r * end_angle.cos();
    let ey = cy + r * end_angle.sin();
    let sweep = if clockwise { 1 } else { 0 };

    let tx = sign * -end_angle.sin();
    let ty = end_angle.cos();
    let nx = sign * end_angle.cos();
    let ny = end_angle.sin();

    let ahead = r * 0.56;
    let back = r * 0.34;
    let wing = r * 0.68;

    let tip_x = ex + ahead * tx;
    let tip_y = ey + ahead * ty;
    let outer_x = ex - back * tx + wing * nx;
    let outer_y = ey - back * ty + wing * ny;
    let inner_x = ex - back * tx - wing * nx;
    let inner_y = ey - back * ty - wing * ny;

    let hex = cell.fg.hex();
    let _ = write!(
        out,
        r#"<path d="M {sx:.2} {sy:.2} A {r:.2} {r:.2} 0 1 {sweep} {ex:.2} {ey:.2}" fill="none" stroke="{hex}" stroke-width="{LIGHT}" stroke-linecap="round"/>"#
    );
    let _ = write!(
        out,
        r#"<path d="M {tip_x:.2} {tip_y:.2} L {outer_x:.2} {outer_y:.2} L {inner_x:.2} {inner_y:.2} Z" fill="{hex}"/>"#
    );
}

#[cfg(test)]
mod tests {
    use super::super::svg::{PADDING_PX, render_ansi_to_svg};
    use super::*;

    #[test]
    fn svg_draws_all_four_geometric_blocks_without_text_elements() {
        let ranges = [
            0x2500_u32..=0x257F,
            0x2580_u32..=0x259F,
            0x2800_u32..=0x28FF,
            0x1FB70_u32..=0x1FB8B,
        ];
        let mut bad_text = Vec::new();
        let mut missing_geom = Vec::new();
        for range in ranges {
            for cp in range {
                let ch = char::from_u32(cp).unwrap();
                let input = format!("{ch}\n");
                let rendered = render_ansi_to_svg(input.as_bytes())
                    .unwrap_or_else(|err| panic!("render U+{cp:04X}: {err:#}"));
                if rendered.svg.contains("<text") || rendered.svg.contains("<tspan") {
                    bad_text.push(format!("U+{cp:04X}"));
                }
                // Canvas background is one `<rect`; any non-blank geometric glyph emits at least
                // one more primitive.
                let primitive_count =
                    rendered.svg.matches("<rect ").count() + rendered.svg.matches("<path ").count();
                if cp != 0x2800 && primitive_count <= 1 {
                    missing_geom.push(format!("U+{cp:04X}"));
                }
            }
        }
        assert!(
            bad_text.is_empty(),
            "geometric code points emitted as text: {bad_text:?}"
        );
        assert!(
            missing_geom.is_empty(),
            "non-blank geometric code points emitted no geometry: {missing_geom:?}"
        );

        // Specific seam checks on glyphs RimZ uses.
        let vbar = render_ansi_to_svg("│\n".as_bytes()).unwrap().svg;
        assert!(
            vbar.contains(r#"y="4" width="2" height="32""#),
            "vertical box rule must span full 32px cell height: {vbar}"
        );
        let heavy_bar = render_ansi_to_svg("━\n".as_bytes()).unwrap().svg;
        assert!(
            heavy_bar.contains(r#"x="4" y="18" width="15" height="4""#),
            "heavy horizontal bar must span full 15px cell width: {heavy_bar}"
        );
        let spine_right = render_ansi_to_svg("🮇\n".as_bytes()).unwrap().svg;
        assert!(
            spine_right.contains(r#"x="15" y="4" width="4" height="32""#),
            "U+1FB87 right quarter block must sit flush on right edge: {spine_right}"
        );
        let corner = render_ansi_to_svg("╭\n".as_bytes()).unwrap().svg;
        assert!(
            corner.contains("<path "),
            "rounded corner must emit arc path: {corner}"
        );
        // Geometric Shapes (e.g. `▰` U+25B0) stay font glyphs, matching Ghostty.
        let mana = render_ansi_to_svg("▰\n".as_bytes()).unwrap().svg;
        assert!(
            mana.contains(">▰</tspan>"),
            "Geometric Shapes glyph should come from the font: {mana}"
        );
    }

    #[test]
    fn dim_geometric_glyphs_composite_once_per_cell() {
        for (name, input, primitive_tag) in [
            ("cross", "\x1b[2m┼\x1b[0m\n", "<rect "),
            ("diagonal-cross", "\x1b[2m╳\x1b[0m\n", "<path "),
        ] {
            let svg = render_ansi_to_svg(input.as_bytes())
                .unwrap_or_else(|err| panic!("render dim {name}: {err:#}"))
                .svg;
            assert_eq!(
                svg.matches(r#"<g opacity="0.5">"#).count(),
                1,
                "dim {name} must wrap the cell in one group opacity: {svg}"
            );
            let inner = svg
                .split(r#"<g opacity="0.5">"#)
                .nth(1)
                .and_then(|rest| rest.split("</g>").next())
                .unwrap_or_else(|| panic!("missing dim group closing tag for {name}: {svg}"));
            assert!(
                inner.contains(primitive_tag),
                "dim {name} group must contain its geometric primitives: {inner}"
            );
            assert!(
                !inner.contains("opacity="),
                "dim {name} primitives inside group must not repeat opacity: {inner}"
            );
            assert_eq!(
                svg.matches("opacity=").count(),
                1,
                "dim {name} must carry 0.5 opacity exactly once for the cell: {svg}"
            );
        }

        // A dim shade composites half of its normal shade through the single group opacity.
        let dim_shade = render_ansi_to_svg("\x1b[2m▒\x1b[0m\n".as_bytes())
            .expect("render dim shade")
            .svg;
        assert_eq!(
            dim_shade.matches(r#"<g opacity="0.5">"#).count(),
            1,
            "dim shade must use group opacity: {dim_shade}"
        );
        assert!(
            dim_shade.contains(r#"fill-opacity="0.5""#)
                && !dim_shade.contains(r#"fill-opacity="0.25""#),
            "dim medium shade must keep its 0.5 fill-opacity inside the 0.5 group: {dim_shade}"
        );

        // Non-dim geometric cells emit no per-cell group.
        let bright_cross = render_ansi_to_svg("┼\n".as_bytes())
            .expect("render bright cross")
            .svg;
        assert!(
            !bright_cross.contains("opacity="),
            "non-dim cross must carry no opacity: {bright_cross}"
        );
        assert_eq!(
            bright_cross.matches("<g").count(),
            1,
            "non-dim geometric cell must emit no nested group (only the outer geometry layer): {bright_cross}"
        );

        // Dim blank braille emits no empty group.
        let dim_blank_braille = render_ansi_to_svg("\x1b[2m\u{2800}\x1b[0m\n".as_bytes())
            .expect("render dim blank braille")
            .svg;
        assert!(
            !dim_blank_braille.contains(r#"<g opacity="0.5">"#),
            "dim blank braille must not emit an empty group: {dim_blank_braille}"
        );
    }

    #[test]
    fn mixed_single_and_double_box_glyphs_span_both_rails() {
        fn attr_u32(tag: &str, name: &str) -> Option<u32> {
            let key = format!(r#"{name}=""#);
            let rest = tag.split(&key).nth(1)?;
            let value = rest.split('"').next()?;
            value.parse().ok()
        }

        fn cell_rects(ch: char) -> Vec<(u32, u32, u32, u32)> {
            let input = format!("{ch}\n");
            let svg = render_ansi_to_svg(input.as_bytes())
                .unwrap_or_else(|err| panic!("render U+{:04X}: {err:#}", u32::from(ch)))
                .svg;
            svg.split("<rect ")
                .skip(1)
                .filter_map(|part| {
                    let tag = part.split("/>").next()?;
                    let x = attr_u32(tag, "x")?.checked_sub(PADDING_PX)?;
                    let y = attr_u32(tag, "y")?.checked_sub(PADDING_PX)?;
                    let w = attr_u32(tag, "width")?;
                    let h = attr_u32(tag, "height")?;
                    Some((x, y, w, h))
                })
                .collect()
        }

        fn pixel_covered(rects: &[(u32, u32, u32, u32)], px: u32, py: u32) -> bool {
            rects
                .iter()
                .any(|&(x, y, w, h)| px >= x && px < x + w && py >= y && py < y + h)
        }

        let mut uncovered = Vec::new();
        // Vertical light stroke (x=6..8) meeting horizontal double rails (y=13..15, y=17..19).
        for ch in ['╞', '╡', '╪', '╒', '╕', '╘', '╛'] {
            let rects = cell_rects(ch);
            let light_rects: Vec<_> = rects
                .iter()
                .copied()
                .filter(|&(x, _, w, _)| x == 6 && w == LIGHT)
                .collect();
            for py in 13..19 {
                for px in 6..8 {
                    if !pixel_covered(&rects, px, py) || !pixel_covered(&light_rects, px, py) {
                        uncovered.push((ch, px, py));
                    }
                }
            }
        }
        // Horizontal light stroke (y=15..17) meeting vertical double rails (x=4..6, x=8..10).
        for ch in ['╥', '╨', '╫', '╓', '╖', '╙', '╜'] {
            let rects = cell_rects(ch);
            let light_rects: Vec<_> = rects
                .iter()
                .copied()
                .filter(|&(_, y, _, h)| y == 15 && h == LIGHT)
                .collect();
            for px in 4..10 {
                for py in 15..17 {
                    if !pixel_covered(&rects, px, py) || !pixel_covered(&light_rects, px, py) {
                        uncovered.push((ch, px, py));
                    }
                }
            }
        }
        assert_eq!(
            uncovered,
            Vec::<(char, u32, u32)>::new(),
            "light strokes in mixed single/double glyphs must cover every pixel between the two rails"
        );

        // Double-through T-junctions keep the channel between their two rails open.
        let mut blocked_channel = Vec::new();
        for ch in ['╟', '╢', '╤', '╧'] {
            let rects = cell_rects(ch);
            for py in 15..17 {
                for px in 6..8 {
                    if pixel_covered(&rects, px, py) {
                        blocked_channel.push((ch, px, py));
                    }
                }
            }
        }
        assert_eq!(
            blocked_channel,
            Vec::<(char, u32, u32)>::new(),
            "double-through T-junctions must not fill the channel between their double rails"
        );
    }

    #[test]
    fn svg_draws_palette_symbol_fallbacks_without_text_elements() {
        for (name, input, base) in [
            ("paused", "⏸\n", '\u{23F8}'),
            ("paused-vs15", "⏸\u{FE0E}\n", '\u{23F8}'),
            ("branch-fork", "⑂\n", '\u{2442}'),
            ("pr-inverted-fork", "⑃\n", '\u{2443}'),
            ("anticlockwise-reload", "↺\n", '\u{21BA}'),
            ("clockwise-reload", "↻\n", '\u{21BB}'),
        ] {
            assert!(is_geometric(base), "{name} must be marked geometric");
            let svg = render_ansi_to_svg(input.as_bytes())
                .unwrap_or_else(|err| panic!("render {name}: {err:#}"))
                .svg;
            assert!(
                !svg.contains("<text") && !svg.contains("<tspan"),
                "{name} must not emit font text elements: {svg}"
            );
            let primitive_count = svg.matches("<rect ").count() + svg.matches("<path ").count();
            assert!(
                primitive_count > 1,
                "{name} must emit geometric primitives beyond canvas background: {svg}"
            );
        }

        for (name, input) in [
            ("dim-paused-vs15", "\x1b[2m⏸\u{FE0E}\x1b[0m\n"),
            ("dim-branch-fork", "\x1b[2m⑂\x1b[0m\n"),
            ("dim-pr-inverted-fork", "\x1b[2m⑃\x1b[0m\n"),
            ("dim-anticlockwise-reload", "\x1b[2m↺\x1b[0m\n"),
            ("dim-clockwise-reload", "\x1b[2m↻\x1b[0m\n"),
        ] {
            let svg = render_ansi_to_svg(input.as_bytes())
                .unwrap_or_else(|err| panic!("render {name}: {err:#}"))
                .svg;
            assert_eq!(
                svg.matches(r#"<g opacity="0.5">"#).count(),
                1,
                "{name} must wrap the cell in one group opacity: {svg}"
            );
            assert_eq!(
                svg.matches("opacity=").count(),
                1,
                "{name} must carry 0.5 opacity exactly once for the cell: {svg}"
            );
        }
    }
}
