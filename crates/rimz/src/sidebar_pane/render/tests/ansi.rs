use super::*;

#[test]
fn fixed_line_ansi_renderer_emits_one_reset_terminated_line_per_frame_row() {
    let snapshot = snapshot_with(Vec::new());

    let mut ansi = Vec::new();
    render_fixed_line_ansi(&mut ansi, &snapshot, 16, 5).unwrap();

    let lines = ansi.iter().filter(|byte| **byte == b'\n').count();
    assert_eq!(lines, 5, "one serialized line per fixed terminal row");
    assert!(
        ansi.ends_with(b"\x1b[0m\n"),
        "the last row reset prevents style bleed into downstream renderers"
    );
}
#[test]
fn no_color_theme_suppresses_color_not_shape_modifiers() {
    let style = Theme::fixed(true).alarm(Modifier::BOLD);

    assert_eq!(style.fg, None);
    assert!(style.add_modifier.contains(Modifier::BOLD));
}
