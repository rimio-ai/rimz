use super::*;
use crate::sidebar_pane::pixel::{
    ImagePermit, PlacementMode, PlacementTarget, SourceCrop, image_id_color, placeholder_cluster,
};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;

const BASE: u32 = 0x52_0000;

fn meter_spans(image_id: u32, cols: u16) -> Vec<Span<'static>> {
    let style = Style::default().fg(image_id_color(image_id));
    (0..cols)
        .map(|col| Span::styled(placeholder_cluster(0, col), style))
        .collect()
}

fn line_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn context_raster(width_cells: u16, fill: f64) -> MeterRaster {
    MeterRaster::new(
        width_cells,
        fill,
        [10, 200, 30],
        Vec::new(),
        [40, 40, 40],
        None,
    )
}

fn budget_raster(width_cells: u16, pct: u8) -> BudgetRaster {
    BudgetRaster::new(
        width_cells,
        Some(pct),
        [40, 200, 60],
        [70, 70, 80],
        Vec::new(),
    )
}

#[test]
fn cursor_addressed_meter_and_budget_bar_blank_cells_and_place_without_u1() {
    let permit = ImagePermit::for_test();
    let mut pixels = MeterPixels::with_mode(BASE, PlacementMode::CursorAddressed);
    pixels.begin_frame();
    let ctx_id = pixels.intern(context_raster(6, 0.5)).expect("ctx id");
    let budget_id = pixels.intern(budget_raster(8, 75)).expect("budget id");

    let mut ctx_spans = vec![Span::raw("  ctx ")];
    ctx_spans.extend(meter_spans(ctx_id, 6));
    let mut budget_spans = vec![Span::raw(" 5h ")];
    budget_spans.extend(meter_spans(budget_id, 8));
    let mut lines = vec![
        Line::from("header"),
        Line::from(ctx_spans),
        Line::from(budget_spans),
    ];

    pixels.observe_frame(&mut lines, 40, 10);

    for line in &lines {
        assert!(
            !line_text(line).contains('\u{10eeee}'),
            "no U+10EEEE reaches a Zellij pane: {:?}",
            line_text(line)
        );
    }
    assert_eq!(line_text(&lines[1]), "  ctx       ");
    assert_eq!(line_text(&lines[2]), " 5h         ");

    let mut painter = MeterPainter::with_mode(PlacementMode::CursorAddressed);
    let mut first = Vec::new();
    painter
        .sync_cursor(&mut first, &pixels, false, false, &permit)
        .unwrap();
    let first_text = String::from_utf8(first).unwrap();
    assert!(!first_text.contains("U=1"), "{first_text}");
    assert!(
        first_text.contains(&format!(
            "\x1b[2;7H\x1b_Ga=p,i={ctx_id},p=1,c=6,r=1,C=1,q=2;\x1b\\"
        )),
        "{first_text}"
    );
    assert!(
        first_text.contains(&format!(
            "\x1b[3;5H\x1b_Ga=p,i={budget_id},p=1,c=8,r=1,C=1,q=2;\x1b\\"
        )),
        "{first_text}"
    );
    assert_eq!(first_text.matches("a=t,").count(), 2, "{first_text}");

    let mut steady = Vec::new();
    painter
        .sync_cursor(&mut steady, &pixels, false, false, &permit)
        .unwrap();
    assert!(steady.is_empty(), "unchanged frame emits zero bytes");
}

#[test]
fn cursor_addressed_duplicate_meters_get_distinct_placement_ids_and_delete_before_move() {
    let permit = ImagePermit::for_test();
    let mut pixels = MeterPixels::with_mode(BASE, PlacementMode::CursorAddressed);
    pixels.begin_frame();
    let id = pixels.intern(context_raster(4, 0.5)).expect("id");

    // Same meter on row 1 col 2 and row 3 col 2, plus adjacent duplicate on row 3 col 6.
    let mut row1 = vec![Span::raw("  ")];
    row1.extend(meter_spans(id, 4));
    let mut row3 = vec![Span::raw("  ")];
    row3.extend(meter_spans(id, 4));
    row3.extend(meter_spans(id, 4));
    let mut lines = vec![
        Line::from(""),
        Line::from(row1),
        Line::from(""),
        Line::from(row3),
    ];

    pixels.observe_frame(&mut lines, 40, 10);
    let mut painter = MeterPainter::with_mode(PlacementMode::CursorAddressed);
    let mut out = Vec::new();
    painter
        .sync_cursor(&mut out, &pixels, false, false, &permit)
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.matches("a=t,").count(), 1, "one transmit: {text}");
    assert!(text.contains(&format!(
        "\x1b[2;3H\x1b_Ga=p,i={id},p=1,c=4,r=1,C=1,q=2;\x1b\\"
    )));
    assert!(text.contains(&format!(
        "\x1b[4;3H\x1b_Ga=p,i={id},p=2,c=4,r=1,C=1,q=2;\x1b\\"
    )));
    assert!(text.contains(&format!(
        "\x1b[4;7H\x1b_Ga=p,i={id},p=3,c=4,r=1,C=1,q=2;\x1b\\"
    )));

    // Move only the row-1 instance down to row 2; p=1 is deleted before re-placing.
    pixels.begin_frame();
    assert_eq!(pixels.intern(context_raster(4, 0.5)), Some(id));
    let mut row2 = vec![Span::raw("  ")];
    row2.extend(meter_spans(id, 4));
    let mut row3_again = vec![Span::raw("  ")];
    row3_again.extend(meter_spans(id, 4));
    row3_again.extend(meter_spans(id, 4));
    let mut moved = vec![
        Line::from(""),
        Line::from(""),
        Line::from(row2),
        Line::from(row3_again),
    ];
    pixels.observe_frame(&mut moved, 40, 10);

    let mut out = Vec::new();
    painter
        .sync_cursor(&mut out, &pixels, false, false, &permit)
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(!text.contains("a=t,"), "no retransmit: {text}");
    let del = text
        .find(&format!("a=d,d=i,i={id},p=1,q=2;"))
        .expect("delete p=1");
    let place = text
        .find(&format!(
            "\x1b[3;3H\x1b_Ga=p,i={id},p=1,c=4,r=1,C=1,q=2;\x1b\\"
        ))
        .expect("re-place at row 2");
    assert!(del < place, "delete precedes re-place: {text}");
    assert!(
        !text.contains("p=2") && !text.contains("p=3"),
        "untouched instances stay: {text}"
    );
}

#[test]
fn cursor_addressed_meter_disappearance_and_table_full_delete_active_placements() {
    let permit = ImagePermit::for_test();
    let mut pixels = MeterPixels::with_mode(BASE, PlacementMode::CursorAddressed);
    pixels.begin_frame();
    let id = pixels.intern(context_raster(4, 0.5)).expect("id");
    let mut lines = vec![Line::from(meter_spans(id, 4))];
    pixels.observe_frame(&mut lines, 40, 10);

    let mut painter = MeterPainter::with_mode(PlacementMode::CursorAddressed);
    painter
        .sync_cursor(&mut Vec::new(), &pixels, false, false, &permit)
        .unwrap();

    // Card closes or falls back to cell text (table full): no placeholder spans remain.
    pixels.begin_frame();
    let mut fallback = vec![Line::from("━━━━")];
    pixels.observe_frame(&mut fallback, 40, 10);
    let mut out = Vec::new();
    painter
        .sync_cursor(&mut out, &pixels, false, false, &permit)
        .unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("\x1b_Ga=d,d=I,i={id},q=2;\x1b\\")
    );

    // Absent image was already freed with d=I, so teardown emits nothing more.
    let mut clear = Vec::new();
    painter.clear_pane_local(&mut clear).unwrap();
    assert!(clear.is_empty());
}

#[test]
fn cursor_addressed_meter_frees_on_exit_and_retransmits_on_return() {
    let permit = ImagePermit::for_test();
    let mut pixels = MeterPixels::with_mode(BASE, PlacementMode::CursorAddressed);
    pixels.begin_frame();
    let id = pixels.intern(context_raster(6, 0.5)).expect("id");
    let mut lines = vec![Line::from(meter_spans(id, 6))];
    pixels.observe_frame(&mut lines, 40, 10);

    let mut painter = MeterPainter::with_mode(PlacementMode::CursorAddressed);
    let mut first = Vec::new();
    painter
        .sync_cursor(&mut first, &pixels, false, false, &permit)
        .unwrap();
    let first_text = String::from_utf8(first).unwrap();
    assert_eq!(first_text.matches("a=t,").count(), 1, "{first_text}");
    assert_eq!(first_text.matches("a=p,").count(), 1, "{first_text}");

    // Meter scrolls off screen: absent image must be freed with d=I so Zellij
    // does not leave a refcount-0 entry that can be evicted silently.
    pixels.begin_frame();
    let mut gone = vec![Line::from("other card")];
    pixels.observe_frame(&mut gone, 40, 10);
    let mut exit_bytes = Vec::new();
    painter
        .sync_cursor(&mut exit_bytes, &pixels, false, false, &permit)
        .unwrap();
    assert_eq!(
        String::from_utf8(exit_bytes).unwrap(),
        format!("\x1b_Ga=d,d=I,i={id},q=2;\x1b\\")
    );

    // Meter returns with the exact same content: must retransmit before placing.
    pixels.begin_frame();
    assert_eq!(pixels.intern(context_raster(6, 0.5)), Some(id));
    let mut returned = vec![Line::from(meter_spans(id, 6))];
    pixels.observe_frame(&mut returned, 40, 10);
    let mut return_bytes = Vec::new();
    painter
        .sync_cursor(&mut return_bytes, &pixels, false, false, &permit)
        .unwrap();
    let return_text = String::from_utf8(return_bytes).unwrap();
    let transmit_pos = return_text
        .find("a=t,")
        .expect("returning meter must retransmit");
    let place_pos = return_text
        .find("a=p,")
        .expect("returning meter must place");
    assert!(
        transmit_pos < place_pos,
        "transmit must precede place on return: {return_text}"
    );
}

#[test]
fn cursor_addressed_help_overlay_occlusion_trims_and_drops_meters() {
    let mut pixels = MeterPixels::with_mode(BASE, PlacementMode::CursorAddressed);
    pixels.begin_frame();
    let partial_id = pixels.intern(context_raster(10, 0.5)).expect("partial");
    let covered_id = pixels.intern(context_raster(6, 0.75)).expect("covered");
    let mut row2 = vec![Span::raw("  ")]; // col 2..12
    row2.extend(meter_spans(partial_id, 10));
    let mut row3 = vec![Span::raw("      ")]; // col 6..12
    row3.extend(meter_spans(covered_id, 6));
    let mut lines = vec![
        Line::from(""),
        Line::from(""),
        Line::from(row2),
        Line::from(row3),
    ];

    pixels.observe_frame(&mut lines, 20, 10);
    // Help overlay covers cols 6..20 on rows 2..5.
    pixels.occlude_rect(Rect::new(6, 2, 14, 3), Rect::new(0, 0, 20, 10));

    let placements: BTreeMap<u32, Vec<PlacementTarget>> = pixels
        .visible_placements()
        .map(|(id, _, targets)| (id, targets.to_vec()))
        .collect();
    assert!(
        !placements.contains_key(&covered_id),
        "fully covered meter dropped"
    );
    assert_eq!(
        placements.get(&partial_id),
        Some(&vec![PlacementTarget {
            col: 2,
            row: 2,
            cols: 4,
            rows: 1,
            crop: Some(SourceCrop {
                x: 0,
                y: 0,
                w: 4 * CELL_W,
                h: CELL_H,
            }),
        }])
    );
}
