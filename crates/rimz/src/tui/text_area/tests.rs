use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::{TextArea, TextAreaOutcome, TextAreaStyle, sanitize_paste};

fn row_text(buf: &Buffer, area: Rect, row: u16) -> String {
    let mut out = String::new();
    let y = area.y + row;
    for x in area.x..area.right() {
        out.push_str(buf[(x, y)].symbol());
    }
    out.trim_end().to_owned()
}

#[test]
fn caller_owned_keys_return_ignored_and_leave_text_unchanged() {
    let cases = [
        ("enter", KeyCode::Enter, KeyModifiers::NONE),
        ("tab", KeyCode::Tab, KeyModifiers::NONE),
        ("backtab", KeyCode::BackTab, KeyModifiers::SHIFT),
        ("esc", KeyCode::Esc, KeyModifiers::NONE),
        ("ctrl-g", KeyCode::Char('g'), KeyModifiers::CONTROL),
        ("ctrl-r", KeyCode::Char('r'), KeyModifiers::CONTROL),
        ("ctrl-x", KeyCode::Char('x'), KeyModifiers::CONTROL),
        ("ctrl-c", KeyCode::Char('c'), KeyModifiers::CONTROL),
        ("ctrl-o", KeyCode::Char('o'), KeyModifiers::CONTROL),
    ];
    let mut observed = Vec::new();
    for (label, code, modifiers) in cases {
        let mut area = TextArea::with_text("keep");
        let outcome = area.handle_key(code, modifiers, 40);
        observed.push((label, outcome, area.text().to_owned(), area.cursor()));
    }
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, _)| (*label, TextAreaOutcome::Ignored, "keep".to_owned(), 4))
        .collect();
    assert_eq!(observed, expected);
}

#[test]
fn newline_keys_and_insert_methods_insert_at_cursor() {
    let mut area = TextArea::new();
    assert!(area.is_empty());
    assert_eq!(area.line_count(), 0);
    assert_eq!(area.char_count(), 0);

    assert_eq!(
        area.handle_key(KeyCode::Char('h'), KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(
        area.handle_key(KeyCode::Char('I'), KeyModifiers::SHIFT, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(
        area.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Edited
    );
    area.insert_str("line2");
    assert_eq!(
        area.handle_key(KeyCode::Enter, KeyModifiers::ALT, 40),
        TextAreaOutcome::Edited
    );
    area.insert_str("line3");
    assert_eq!(
        area.handle_key(KeyCode::Enter, KeyModifiers::SHIFT, 40),
        TextAreaOutcome::Edited
    );
    area.insert_newline();
    area.insert_str("end");

    assert_eq!(area.text(), "hI\nline2\nline3\n\nend");
    assert_eq!(area.line_count(), 5);
    assert_eq!(area.char_count(), 19);
    assert_eq!(area.cursor(), area.text().len());

    assert_eq!(
        area.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(
        area.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    area.insert_str("X");
    assert_eq!(area.text(), "hI\nline2\nline3\n\neXnd");

    area.set_text("replaced");
    assert_eq!(area.text(), "replaced");
    assert_eq!(area.cursor(), 8);
    assert_eq!(area.line_count(), 1);
}

#[test]
fn character_and_word_motion_handles_ascii_wide_and_combining_characters() {
    let mut area = TextArea::with_text("alpha beta\nsecond line");
    assert_eq!(
        area.handle_key(KeyCode::Right, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), area.text().len());

    assert_eq!(
        area.handle_key(KeyCode::Home, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 11);

    assert_eq!(
        area.handle_key(KeyCode::End, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 22);

    assert_eq!(
        area.handle_key(KeyCode::Char('a'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 11);

    assert_eq!(
        area.handle_key(KeyCode::Char('e'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 22);

    assert_eq!(
        area.handle_key(KeyCode::Left, KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 18);

    assert_eq!(
        area.handle_key(KeyCode::Char('b'), KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 11);

    assert_eq!(
        area.handle_key(KeyCode::Char('b'), KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 6);

    assert_eq!(
        area.handle_key(KeyCode::Right, KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 10);

    assert_eq!(
        area.handle_key(KeyCode::Char('f'), KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 17);

    let mut wide = TextArea::with_text("a界b");
    assert_eq!(
        wide.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide.cursor(), "a界".len());
    assert_eq!(
        wide.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide.cursor(), "a".len());
    assert_eq!(
        wide.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide.cursor(), 0);
    assert_eq!(
        wide.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide.cursor(), 0);
    assert_eq!(
        wide.handle_key(KeyCode::Right, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide.cursor(), 1);
    assert_eq!(
        wide.handle_key(KeyCode::Right, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide.cursor(), "a界".len());

    let mut combining = TextArea::with_text("cafe\u{0301} ok");
    assert_eq!(
        combining.handle_key(KeyCode::Left, KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(combining.cursor(), "cafe\u{0301} ".len());
    assert_eq!(
        combining.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(combining.cursor(), "cafe\u{0301}".len());
    assert_eq!(
        combining.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(combining.cursor(), "caf".len());
    assert_eq!(
        combining.handle_key(KeyCode::Right, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(combining.cursor(), "cafe\u{0301}".len());
    assert_eq!(
        combining.handle_key(KeyCode::Char('b'), KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(combining.cursor(), 0);
}

#[test]
fn deletion_keys_cover_backspace_delete_word_back_and_line_start() {
    let mut area = TextArea::with_text("cafe\u{0301}界!");
    assert_eq!(
        area.handle_key(KeyCode::Delete, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.text(), "cafe\u{0301}界!");

    assert_eq!(
        area.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "cafe\u{0301}界");

    assert_eq!(
        area.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "cafe\u{0301}");

    assert_eq!(
        area.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "caf");

    area.set_text("cafe\u{0301}x");
    assert_eq!(
        area.handle_key(KeyCode::Home, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(
        area.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    for _ in 0..3 {
        area.handle_key(KeyCode::Right, KeyModifiers::NONE, 40);
    }
    assert_eq!(
        area.handle_key(KeyCode::Delete, KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "cafx");

    area.set_text("first line\nfoo bar  ");
    assert_eq!(
        area.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "first line\nfoo ");

    assert_eq!(
        area.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "first line\n");
    assert_eq!(area.cursor(), "first line\n".len());

    assert_eq!(
        area.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.text(), "first line\n");

    assert_eq!(
        area.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "first line");
}

#[test]
fn up_and_down_follow_wrap_width_and_report_top_and_bottom_boundaries() {
    let mut area = TextArea::with_text("alpha beta gamma");

    assert_eq!(
        area.handle_key(KeyCode::Up, KeyModifiers::NONE, 40),
        TextAreaOutcome::TopBoundary
    );
    assert_eq!(area.cursor(), 16);
    assert_eq!(
        area.handle_key(KeyCode::Down, KeyModifiers::NONE, 40),
        TextAreaOutcome::BottomBoundary
    );
    assert_eq!(area.cursor(), 16);

    assert_eq!(
        area.handle_key(KeyCode::Down, KeyModifiers::NONE, 6),
        TextAreaOutcome::BottomBoundary
    );
    assert_eq!(
        area.handle_key(KeyCode::Up, KeyModifiers::NONE, 6),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), "alpha beta".len());
    assert_eq!(
        area.handle_key(KeyCode::Up, KeyModifiers::NONE, 6),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), "alpha".len());
    assert_eq!(
        area.handle_key(KeyCode::Up, KeyModifiers::NONE, 6),
        TextAreaOutcome::TopBoundary
    );
    assert_eq!(area.cursor(), "alpha".len());

    assert_eq!(
        area.handle_key(KeyCode::Down, KeyModifiers::NONE, 6),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), "alpha beta".len());
    assert_eq!(
        area.handle_key(KeyCode::Down, KeyModifiers::NONE, 6),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), "alpha beta gamma".len());

    let mut sticky = TextArea::with_text("abcdef\n\nabcdef");
    assert_eq!(
        sticky.handle_key(KeyCode::Up, KeyModifiers::NONE, 20),
        TextAreaOutcome::Moved
    );
    assert_eq!(sticky.cursor(), 7);
    assert_eq!(
        sticky.handle_key(KeyCode::Up, KeyModifiers::NONE, 20),
        TextAreaOutcome::Moved
    );
    assert_eq!(sticky.cursor(), 6);

    let mut wide_wrap = TextArea::with_text("ab界cde");
    assert_eq!(
        wide_wrap.handle_key(KeyCode::Up, KeyModifiers::NONE, 3),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide_wrap.cursor(), "ab界".len());
    assert_eq!(
        wide_wrap.handle_key(KeyCode::Up, KeyModifiers::NONE, 3),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide_wrap.cursor(), "a".len());
    assert_eq!(
        wide_wrap.handle_key(KeyCode::Up, KeyModifiers::NONE, 3),
        TextAreaOutcome::TopBoundary
    );

    let mut wide_mid = TextArea::with_text("ab界cd");
    assert_eq!(
        wide_mid.handle_key(KeyCode::Up, KeyModifiers::NONE, 3),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide_mid.cursor(), "ab".len());
    assert_eq!(
        wide_mid.handle_key(KeyCode::Up, KeyModifiers::NONE, 3),
        TextAreaOutcome::Moved
    );
    assert_eq!(wide_mid.cursor(), "a".len());
}

#[test]
fn sanitize_paste_normalizes_line_endings_strips_escapes_and_drops_controls() {
    let cases = [
        ("crlf_and_cr", "a\r\nb\rc\nd\r\n\r\n", "a\nb\nc\nd\n\n"),
        (
            "csi_sgr_and_paste_markers",
            "\x1b[31mred\x1b[0m\x1b[2J\x1b[200~hi\x1b[201~",
            "redhi",
        ),
        ("osc_bel", "\x1b]0;evil title\x07ok", "ok"),
        (
            "osc_st_hyperlink",
            "\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
            "link",
        ),
        (
            "dcs_and_apc",
            "\x1bPtmux;payload\x1b\\a\x1b_Gimg\x1b\\b",
            "ab",
        ),
        (
            "two_byte_esc_and_trailing_esc",
            "\x1b(B\x1b7\x1bcplain\x1b",
            "plain",
        ),
        (
            "c0_and_del_dropped",
            "\x00a\x01\x07\x08\x0b\x0cb\x1f\x7fc",
            "abc",
        ),
        (
            "tabs_and_newlines_kept",
            "col1\tcol2\nline2",
            "col1\tcol2\nline2",
        ),
        ("unicode_kept", "你好 cafe\u{0301}", "你好 cafe\u{0301}"),
    ];
    let observed: Vec<_> = cases
        .iter()
        .map(|(label, raw, _)| (*label, sanitize_paste(raw)))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, clean)| (*label, (*clean).to_owned()))
        .collect();
    assert_eq!(observed, expected);

    let mut area = TextArea::with_text("ac");
    area.handle_key(KeyCode::Left, KeyModifiers::NONE, 40);
    area.insert_paste("\x1b[32mB\r\n\x07\tD\x1b[0m");
    assert_eq!(area.text(), "aB\n\tDc");
    assert_eq!(area.cursor(), "aB\n\tD".len());
}

#[test]
fn render_and_cursor_position_handle_narrow_wide_unicode_and_scroll() {
    let text_style = Style::default().fg(Color::Cyan);
    let cursor_style = Style::default().add_modifier(Modifier::REVERSED);
    let style = TextAreaStyle {
        text: text_style,
        cursor: Some(cursor_style),
    };

    let mut area = TextArea::with_text("alpha beta gamma");
    let zero = Rect::new(0, 0, 0, 3);
    let mut empty_buf = Buffer::empty(Rect::new(0, 0, 10, 5));
    assert_eq!(area.render(zero, &mut empty_buf, style), None);
    assert_eq!(area.cursor_position(zero), None);

    let narrow = Rect::new(2, 1, 6, 3);
    let mut narrow_buf = Buffer::empty(Rect::new(0, 0, 12, 6));
    let pos = area.render(narrow, &mut narrow_buf, style);
    assert_eq!(pos, Some((7, 3)));
    assert_eq!(area.cursor_position(narrow), pos);
    assert_eq!(row_text(&narrow_buf, narrow, 0), "alpha");
    assert_eq!(row_text(&narrow_buf, narrow, 1), "beta");
    assert_eq!(row_text(&narrow_buf, narrow, 2), "gamma");
    assert_eq!(narrow_buf[(2, 1)].fg, Color::Cyan);
    assert_eq!(narrow_buf[(2, 1)].modifier, Modifier::empty());
    assert_eq!(narrow_buf[(7, 3)].fg, Color::Cyan);
    assert!(narrow_buf[(7, 3)].modifier.contains(Modifier::REVERSED));

    let no_cursor_style = TextAreaStyle {
        text: text_style,
        cursor: None,
    };
    let mut no_cursor_buf = Buffer::empty(Rect::new(0, 0, 12, 6));
    assert_eq!(
        area.render(narrow, &mut no_cursor_buf, no_cursor_style),
        pos
    );
    assert_eq!(no_cursor_buf[(7, 3)].modifier, Modifier::empty());

    let wide = Rect::new(1, 2, 40, 3);
    let mut wide_buf = Buffer::empty(Rect::new(0, 0, 45, 6));
    let wide_pos = area.render(wide, &mut wide_buf, style);
    assert_eq!(wide_pos, Some((17, 2)));
    assert_eq!(area.cursor_position(wide), wide_pos);
    assert_eq!(row_text(&wide_buf, wide, 0), "alpha beta gamma");

    let mut unicode = TextArea::with_text("a界b");
    let rect = Rect::new(0, 0, 3, 2);
    let mut buf = Buffer::empty(rect);
    let end_pos = unicode.render(rect, &mut buf, style);
    assert_eq!(end_pos, Some((1, 1)));
    assert_eq!(buf[(0, 0)].symbol(), "a");
    assert_eq!(buf[(1, 0)].symbol(), "界");
    assert_eq!(buf[(2, 0)].symbol(), "");
    assert_eq!(buf[(0, 1)].symbol(), "b");

    unicode.handle_key(KeyCode::Left, KeyModifiers::NONE, 3);
    unicode.handle_key(KeyCode::Left, KeyModifiers::NONE, 3);
    let on_wide = unicode.render(rect, &mut buf, style);
    assert_eq!(on_wide, Some((1, 0)));
    assert!(buf[(1, 0)].modifier.contains(Modifier::REVERSED));
    assert!(buf[(2, 0)].modifier.contains(Modifier::REVERSED));

    let mut combining = TextArea::with_text("cafe\u{0301} ok");
    let comb_rect = Rect::new(0, 0, 5, 2);
    let mut comb_buf = Buffer::empty(comb_rect);
    let comb_pos = combining.render(comb_rect, &mut comb_buf, style);
    assert_eq!(comb_pos, Some((2, 1)));
    assert_eq!(comb_buf[(3, 0)].symbol(), "e\u{0301}");
    assert_eq!(row_text(&comb_buf, comb_rect, 1), "ok");

    let mut tabbed = TextArea::with_text("a\tb");
    let tab_rect = Rect::new(0, 0, 10, 1);
    let mut tab_buf = Buffer::empty(tab_rect);
    let tab_pos = tabbed.render(tab_rect, &mut tab_buf, style);
    assert_eq!(tab_pos, Some((5, 0)));
    assert_eq!(tab_buf[(0, 0)].symbol(), "a");
    assert_eq!(tab_buf[(4, 0)].symbol(), "b");

    let mut tall = TextArea::with_text("r0\nr1\nr2\nr3\nr4");
    let view = Rect::new(0, 0, 10, 2);
    let mut tall_buf = Buffer::empty(view);
    assert_eq!(tall.render(view, &mut tall_buf, style), Some((2, 1)));
    assert_eq!(row_text(&tall_buf, view, 0), "r3");
    assert_eq!(row_text(&tall_buf, view, 1), "r4");

    for _ in 0..4 {
        assert_eq!(
            tall.handle_key(KeyCode::Up, KeyModifiers::NONE, 10),
            TextAreaOutcome::Moved
        );
    }
    assert_eq!(tall.render(view, &mut tall_buf, style), Some((2, 0)));
    assert_eq!(tall.cursor_position(view), Some((2, 0)));
    assert_eq!(row_text(&tall_buf, view, 0), "r0");
    assert_eq!(row_text(&tall_buf, view, 1), "r1");
}

#[test]
fn constructors_and_insert_str_sanitize_control_characters_and_line_endings() {
    let raw = "\x1b[31mhi\r\n\x07\x00there\rnext";
    let mut from_with = TextArea::with_text(raw);
    assert_eq!(from_with.text(), "hi\nthere\nnext");
    assert_eq!(from_with.cursor(), "hi\nthere\nnext".len());

    let mut from_set = TextArea::new();
    from_set.set_text(raw);
    assert_eq!(from_set.text(), "hi\nthere\nnext");
    assert_eq!(from_set.cursor(), "hi\nthere\nnext".len());

    let mut from_insert = TextArea::with_text("a");
    from_insert.insert_str("\x1b]0;title\x07\x1b7\x08b\r\nc\rd");
    assert_eq!(from_insert.text(), "ab\nc\nd");
    assert_eq!(from_insert.cursor(), "ab\nc\nd".len());

    let rect = Rect::new(0, 0, 12, 4);
    let mut buf = Buffer::empty(rect);
    from_with.render(rect, &mut buf, TextAreaStyle::default());
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            assert!(
                !buf[(x, y)].symbol().chars().any(char::is_control),
                "cell ({x}, {y}) held control char: {:?}",
                buf[(x, y)].symbol()
            );
        }
    }
}

#[test]
fn word_left_and_delete_word_back_are_linear_and_keep_zwj_emoji_clusters() {
    let mut zwj = TextArea::with_text("x 👨‍👩‍👧‍👦 y");
    assert_eq!(
        zwj.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(
        zwj.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(zwj.cursor(), "x 👨‍👩‍👧‍👦".len());
    assert_eq!(
        zwj.handle_key(KeyCode::Left, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(zwj.cursor(), "x ".len());

    let token = "a".repeat(64 * 1024);
    let mut area = TextArea::with_text(token.clone());
    let started = std::time::Instant::now();
    assert_eq!(
        area.handle_key(KeyCode::Char('b'), KeyModifiers::ALT, 80),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.cursor(), 0);
    area.set_text(token);
    assert_eq!(
        area.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, 80),
        TextAreaOutcome::Edited
    );
    assert!(area.is_empty());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "word motion took {:?}",
        started.elapsed()
    );
}

#[test]
fn cursor_at_end_of_exact_width_row_draws_on_next_row_start() {
    let style = TextAreaStyle {
        text: Style::default(),
        cursor: Some(Style::default().add_modifier(Modifier::REVERSED)),
    };

    let mut exact = TextArea::with_text("abcd");
    let rect = Rect::new(0, 0, 4, 2);
    let mut buf = Buffer::empty(rect);
    let at_end = exact.render(rect, &mut buf, style);
    assert_eq!(at_end, Some((0, 1)));
    assert_eq!(exact.cursor_position(rect), Some((0, 1)));
    assert!(!buf[(3, 0)].modifier.contains(Modifier::REVERSED));
    assert!(buf[(0, 1)].modifier.contains(Modifier::REVERSED));

    exact.handle_key(KeyCode::Left, KeyModifiers::NONE, 4);
    let before_last = exact.render(rect, &mut buf, style);
    assert_eq!(before_last, Some((3, 0)));
    assert_eq!(exact.cursor_position(rect), Some((3, 0)));
    assert!(buf[(3, 0)].modifier.contains(Modifier::REVERSED));

    let mut single_row = TextArea::with_text("abcd");
    let one_line = Rect::new(0, 0, 4, 1);
    let mut one_buf = Buffer::empty(one_line);
    assert_eq!(
        single_row.render(one_line, &mut one_buf, style),
        Some((0, 0))
    );
    assert_eq!(single_row.cursor_position(one_line), Some((0, 0)));
    assert_eq!(row_text(&one_buf, one_line, 0), "");

    single_row.handle_key(KeyCode::Left, KeyModifiers::NONE, 4);
    assert_eq!(
        single_row.render(one_line, &mut one_buf, style),
        Some((3, 0))
    );
    assert_eq!(row_text(&one_buf, one_line, 0), "abcd");

    let mut exact_wide = TextArea::with_text("a界");
    let wide_rect = Rect::new(0, 0, 3, 2);
    let mut wide_buf = Buffer::empty(wide_rect);
    assert_eq!(
        exact_wide.render(wide_rect, &mut wide_buf, style),
        Some((0, 1))
    );
    assert_eq!(exact_wide.cursor_position(wide_rect), Some((0, 1)));

    let mut two_lines = TextArea::with_text("abcd\nefgh");
    let tall_rect = Rect::new(0, 0, 4, 3);
    let mut tall_buf = Buffer::empty(tall_rect);
    two_lines.render(tall_rect, &mut tall_buf, style);
    assert_eq!(row_text(&tall_buf, tall_rect, 0), "abcd");
    assert_eq!(row_text(&tall_buf, tall_rect, 1), "efgh");
    two_lines.handle_key(KeyCode::Up, KeyModifiers::NONE, 4);
    assert_eq!(two_lines.cursor(), 4);
    assert_eq!(
        two_lines.handle_key(KeyCode::Up, KeyModifiers::NONE, 4),
        TextAreaOutcome::TopBoundary
    );
    assert_eq!(
        two_lines.handle_key(KeyCode::Down, KeyModifiers::NONE, 4),
        TextAreaOutcome::Moved
    );
    assert_eq!(two_lines.cursor(), 9);
}

#[test]
fn render_clips_area_to_buffer_on_all_edges() {
    let style = TextAreaStyle {
        text: Style::default().fg(Color::Cyan),
        cursor: Some(Style::default().add_modifier(Modifier::REVERSED)),
    };

    let mut left_clip = TextArea::with_text("a界bc");
    left_clip.handle_key(KeyCode::Left, KeyModifiers::NONE, 6);
    left_clip.handle_key(KeyCode::Left, KeyModifiers::NONE, 6);
    let mut buf = Buffer::empty(Rect::new(2, 1, 3, 2));
    let pos = left_clip.render(Rect::new(0, 0, 6, 4), &mut buf, style);
    assert_eq!(pos, Some((3, 0)));

    let mut left_edge = TextArea::with_text("ab");
    let mut shifted = Buffer::empty(Rect::new(2, 0, 4, 2));
    assert_eq!(
        left_edge.render(Rect::new(0, 0, 6, 2), &mut shifted, style),
        Some((2, 0))
    );
    assert!(shifted[(2, 0)].modifier.contains(Modifier::REVERSED));

    let mut disjoint = TextArea::with_text("hi");
    let mut small = Buffer::empty(Rect::new(0, 0, 3, 2));
    assert_eq!(
        disjoint.render(Rect::new(10, 10, 6, 2), &mut small, style),
        Some((12, 10))
    );
}
