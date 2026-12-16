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
        ("ctrl-enter", KeyCode::Enter, KeyModifiers::CONTROL),
        (
            "ctrl-alt-enter",
            KeyCode::Enter,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ),
        (
            "ctrl-alt-j",
            KeyCode::Char('j'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ),
        (
            "ctrl-alt-a",
            KeyCode::Char('a'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ),
        (
            "ctrl-alt-b",
            KeyCode::Char('b'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ),
        ("ctrl-up", KeyCode::Up, KeyModifiers::CONTROL),
        ("alt-down", KeyCode::Down, KeyModifiers::ALT),
        ("ctrl-backspace", KeyCode::Backspace, KeyModifiers::CONTROL),
        ("alt-delete", KeyCode::Delete, KeyModifiers::ALT),
        ("ctrl-home", KeyCode::Home, KeyModifiers::CONTROL),
        ("alt-end", KeyCode::End, KeyModifiers::ALT),
        ("char-nul", KeyCode::Char('\0'), KeyModifiers::NONE),
        ("char-bel", KeyCode::Char('\x07'), KeyModifiers::NONE),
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

    assert_eq!(
        area.handle_key(KeyCode::Char('\n'), KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(
        area.handle_key(KeyCode::Char('\t'), KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(
        area.handle_key(KeyCode::Char('J'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.text(), "replaced\n\t\n");
    assert_eq!(area.line_count(), 3);

    area.set_text("a\n");
    assert_eq!(area.line_count(), 2);

    let mut sticky = TextArea::with_text("abcdef\n\nabcdef");
    assert_eq!(
        sticky.handle_key(KeyCode::Up, KeyModifiers::NONE, 20),
        TextAreaOutcome::Moved
    );
    assert_eq!(sticky.cursor(), 7);
    sticky.insert_str("\x1b[31m\x07");
    assert_eq!(sticky.text(), "abcdef\n\nabcdef");
    assert_eq!(sticky.cursor(), 7);
    assert_eq!(
        sticky.handle_key(KeyCode::Up, KeyModifiers::NONE, 20),
        TextAreaOutcome::Moved
    );
    assert_eq!(sticky.cursor(), 6);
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

    let mut punct = TextArea::with_text("foo_bar::baz");
    assert_eq!(
        punct.handle_key(KeyCode::Left, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(punct.cursor(), "foo_bar::".len());
    assert_eq!(
        punct.handle_key(KeyCode::Left, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(punct.cursor(), "foo_bar".len());
    assert_eq!(
        punct.handle_key(KeyCode::Left, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(punct.cursor(), 0);
    assert_eq!(
        punct.handle_key(KeyCode::Right, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(punct.cursor(), "foo_bar".len());
    assert_eq!(
        punct.handle_key(KeyCode::Right, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(punct.cursor(), "foo_bar::".len());
    assert_eq!(
        punct.handle_key(KeyCode::Right, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(punct.cursor(), "foo_bar::baz".len());

    let mut line_stop = TextArea::with_text("alpha\nbeta");
    assert_eq!(
        line_stop.handle_key(KeyCode::Left, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(line_stop.cursor(), "alpha\n".len());
    assert_eq!(
        line_stop.handle_key(KeyCode::Left, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(line_stop.cursor(), 0);

    let mut across_blanks = TextArea::with_text("alpha\n\n  beta");
    assert_eq!(
        across_blanks.handle_key(KeyCode::Left, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(across_blanks.cursor(), "alpha\n\n  ".len());
    assert_eq!(
        across_blanks.handle_key(KeyCode::Left, KeyModifiers::ALT, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(across_blanks.cursor(), 0);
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

    let mut at_start = TextArea::with_text("abc");
    assert_eq!(
        at_start.handle_key(KeyCode::Home, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(
        at_start.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(at_start.text(), "abc");
    assert_eq!(at_start.cursor(), 0);

    let mut indented = TextArea::with_text("alpha\n   ");
    assert_eq!(
        indented.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(indented.text(), "alpha\n");
    assert_eq!(indented.cursor(), "alpha\n".len());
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

    let mut clear_pref = TextArea::with_text("abcdef\nxy\nabcdef");
    assert_eq!(
        clear_pref.handle_key(KeyCode::Up, KeyModifiers::NONE, 20),
        TextAreaOutcome::Moved
    );
    assert_eq!(
        clear_pref.handle_key(KeyCode::Left, KeyModifiers::NONE, 20),
        TextAreaOutcome::Moved
    );
    assert_eq!(clear_pref.cursor(), "abcdef\nx".len());
    assert_eq!(
        clear_pref.handle_key(KeyCode::Up, KeyModifiers::NONE, 20),
        TextAreaOutcome::Moved
    );
    assert_eq!(clear_pref.cursor(), "a".len());

    let mut reset = TextArea::with_text("r0\nr1\nr2\nr3\nr4\nabcdef");
    let view = Rect::new(0, 0, 10, 3);
    let mut reset_buf = Buffer::empty(view);
    assert_eq!(
        reset.render(view, &mut reset_buf, TextAreaStyle::default()),
        Some((6, 2))
    );
    assert_eq!(
        reset.handle_key(KeyCode::Up, KeyModifiers::NONE, 10),
        TextAreaOutcome::Moved
    );
    reset.set_text("abcdef\nxy\nabcdef\nab");
    assert_eq!(
        reset.handle_key(KeyCode::Up, KeyModifiers::NONE, 10),
        TextAreaOutcome::Moved
    );
    assert_eq!(reset.cursor(), "abcdef\nxy\nab".len());
    assert_eq!(reset.cursor_position(view), Some((2, 2)));

    let mut zero_width = TextArea::with_text("abc");
    assert_eq!(
        zero_width.handle_key(KeyCode::Up, KeyModifiers::NONE, 0),
        TextAreaOutcome::Moved
    );
    assert_eq!(zero_width.cursor(), 1);
    assert_eq!(
        zero_width.handle_key(KeyCode::Up, KeyModifiers::NONE, 0),
        TextAreaOutcome::Moved
    );
    assert_eq!(zero_width.cursor(), 0);
    assert_eq!(
        zero_width.handle_key(KeyCode::Up, KeyModifiers::NONE, 0),
        TextAreaOutcome::TopBoundary
    );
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

    assert_eq!(
        tall.handle_key(KeyCode::Up, KeyModifiers::NONE, 10),
        TextAreaOutcome::Moved
    );
    assert_eq!(tall.render(view, &mut tall_buf, style), Some((2, 0)));
    assert_eq!(row_text(&tall_buf, view, 0), "r3");
    assert_eq!(row_text(&tall_buf, view, 1), "r4");

    for _ in 0..3 {
        assert_eq!(
            tall.handle_key(KeyCode::Up, KeyModifiers::NONE, 10),
            TextAreaOutcome::Moved
        );
    }
    assert_eq!(tall.render(view, &mut tall_buf, style), Some((2, 0)));
    assert_eq!(tall.cursor_position(view), Some((2, 0)));
    assert_eq!(row_text(&tall_buf, view, 0), "r0");
    assert_eq!(row_text(&tall_buf, view, 1), "r1");

    let mut shrink = TextArea::with_text("r0\nr1\nr2\nr3\nr4");
    let mut shrink_buf = Buffer::empty(view);
    assert_eq!(shrink.render(view, &mut shrink_buf, style), Some((2, 1)));
    assert_eq!(
        shrink.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10),
        TextAreaOutcome::Edited
    );
    assert_eq!(
        shrink.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10),
        TextAreaOutcome::Edited
    );
    assert_eq!(shrink.render(view, &mut shrink_buf, style), Some((2, 1)));
    assert_eq!(row_text(&shrink_buf, view, 0), "r2");
    assert_eq!(row_text(&shrink_buf, view, 1), "r3");

    let mut hard = TextArea::with_text("abcdefgh");
    let hard_rect = Rect::new(0, 0, 4, 3);
    let mut hard_buf = Buffer::empty(hard_rect);
    assert_eq!(hard.render(hard_rect, &mut hard_buf, style), Some((0, 2)));
    assert_eq!(row_text(&hard_buf, hard_rect, 0), "abcd");
    assert_eq!(row_text(&hard_buf, hard_rect, 1), "efgh");

    let mut one_wide = TextArea::with_text("界");
    let one_rect = Rect::new(0, 0, 1, 2);
    let mut one_buf = Buffer::empty(one_rect);
    assert_eq!(one_wide.render(one_rect, &mut one_buf, style), Some((0, 1)));
    assert_eq!(one_buf[(0, 0)].symbol(), " ");

    let mut dirty_area = TextArea::with_text("ok");
    let dirty_rect = Rect::new(0, 0, 6, 2);
    let mut dirty_buf = Buffer::empty(dirty_rect);
    for y in dirty_rect.y..dirty_rect.bottom() {
        for x in dirty_rect.x..dirty_rect.right() {
            dirty_buf[(x, y)]
                .set_symbol("Z")
                .set_style(Style::default().fg(Color::Red));
        }
    }
    assert_eq!(
        dirty_area.render(dirty_rect, &mut dirty_buf, style),
        Some((2, 0))
    );
    assert_eq!(row_text(&dirty_buf, dirty_rect, 0), "ok");
    assert_eq!(row_text(&dirty_buf, dirty_rect, 1), "");
    assert_eq!(dirty_buf[(5, 1)].symbol(), " ");
    assert_eq!(dirty_buf[(5, 1)].fg, Color::Cyan);

    let mut edge_tab = TextArea::with_text("abcde\tx");
    let edge_rect = Rect::new(0, 0, 6, 2);
    let mut edge_buf = Buffer::empty(edge_rect);
    assert_eq!(
        edge_tab.render(edge_rect, &mut edge_buf, style),
        Some((1, 1))
    );
    assert_eq!(row_text(&edge_buf, edge_rect, 0), "abcde");
    assert_eq!(row_text(&edge_buf, edge_rect, 1), "x");
}

#[test]
fn word_left_and_delete_word_back_handle_zwj_clusters_and_long_line() {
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
    assert_eq!(
        zwj.handle_key(KeyCode::Right, KeyModifiers::NONE, 40),
        TextAreaOutcome::Moved
    );
    assert_eq!(zwj.cursor(), "x 👨‍👩‍👧‍👦".len());
    assert_eq!(
        zwj.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(zwj.text(), "x  y");
    assert_eq!(zwj.cursor(), "x ".len());

    let mut zwj_del = TextArea::with_text("x 👨‍👩‍👧‍👦 y");
    zwj_del.handle_key(KeyCode::Home, KeyModifiers::NONE, 40);
    zwj_del.handle_key(KeyCode::Right, KeyModifiers::NONE, 40);
    zwj_del.handle_key(KeyCode::Right, KeyModifiers::NONE, 40);
    assert_eq!(zwj_del.cursor(), "x ".len());
    assert_eq!(
        zwj_del.handle_key(KeyCode::Delete, KeyModifiers::NONE, 40),
        TextAreaOutcome::Edited
    );
    assert_eq!(zwj_del.text(), "x  y");
    assert_eq!(zwj_del.cursor(), "x ".len());

    let token = "a".repeat(64 * 1024);
    let mut area = TextArea::with_text(token.clone());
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

    let mut right_wide = TextArea::with_text("a界");
    let mut clipped = Buffer::empty(Rect::new(0, 0, 2, 1));
    assert_eq!(
        right_wide.render(Rect::new(0, 0, 4, 1), &mut clipped, style),
        Some((3, 0))
    );
    assert_eq!(clipped[(0, 0)].symbol(), "a");
    assert_eq!(clipped[(1, 0)].symbol(), " ");
}

#[test]
fn place_cursor_at_moves_caret_across_lines_wraps_wide_chars_and_clamps() {
    let style = TextAreaStyle {
        text: Style::default(),
        cursor: Some(Style::default().add_modifier(Modifier::REVERSED)),
    };

    let mut area = TextArea::with_text("alpha\nbeta gamma\nthird");
    let rect = Rect::new(0, 0, 20, 4);
    let mut buf = Buffer::empty(rect);
    area.render(rect, &mut buf, style);

    assert!(area.place_cursor_at(4, 1, 20));
    assert_eq!(area.cursor(), "alpha\nbeta".len());
    assert!(area.place_cursor_at(50, 1, 20));
    assert_eq!(area.cursor(), "alpha\nbeta gamma".len());
    assert!(area.place_cursor_at(3, 10, 20));
    assert_eq!(area.cursor(), area.text().len());
    assert!(area.place_cursor_at(0, 0, 20));
    assert_eq!(area.cursor(), 0);
    assert!(!area.place_cursor_at(0, 0, 20));

    let mut wide = TextArea::with_text("a界b");
    assert!(wide.place_cursor_at(0, 0, 10));
    assert_eq!(wide.cursor(), 0);
    assert!(wide.place_cursor_at(1, 0, 10));
    assert_eq!(wide.cursor(), 1);
    assert!(!wide.place_cursor_at(2, 0, 10));
    assert_eq!(wide.cursor(), 1);
    assert!(wide.place_cursor_at(3, 0, 10));
    assert_eq!(wide.cursor(), "a界".len());
    assert!(wide.place_cursor_at(4, 0, 10));
    assert_eq!(wide.cursor(), "a界b".len());

    let mut wrapped = TextArea::with_text("alpha beta");
    assert!(wrapped.place_cursor_at(5, 0, 6));
    assert_eq!(wrapped.cursor(), 5);
    assert!(!wrapped.place_cursor_at(99, 0, 6));
    assert_eq!(wrapped.cursor(), 5);
    assert!(wrapped.place_cursor_at(2, 1, 6));
    assert_eq!(wrapped.cursor(), "alpha be".len());

    let mut scrolled = TextArea::with_text("r0\nr1\nr2\nr3\nr4\nr5\nr6\nr7");
    let small = Rect::new(0, 0, 10, 3);
    let mut small_buf = Buffer::empty(small);
    scrolled.render(small, &mut small_buf, style);
    assert_eq!(row_text(&small_buf, small, 0), "r5");
    assert!(scrolled.place_cursor_at(1, 0, 10));
    assert_eq!(scrolled.cursor(), "r0\nr1\nr2\nr3\nr4\nr".len());
}

#[test]
fn scroll_by_detaches_viewport_hides_offscreen_caret_and_snaps_back_on_input() {
    let style = TextAreaStyle {
        text: Style::default(),
        cursor: Some(Style::default().add_modifier(Modifier::REVERSED)),
    };

    let mut short = TextArea::with_text("r0\nr1");
    let tall_rect = Rect::new(0, 0, 10, 4);
    let mut tall_buf = Buffer::empty(tall_rect);
    short.render(tall_rect, &mut tall_buf, style);
    assert!(!short.scroll_by(3, 10, 4));
    assert!(!short.scroll_by(-3, 10, 4));

    let text = "r0\nr1\nr2\nr3\nr4\nr5\nr6\nr7\nr8\nr9";
    let mut area = TextArea::with_text(text);
    let rect = Rect::new(0, 0, 10, 3);
    let mut buf = Buffer::empty(rect);
    assert_eq!(area.render(rect, &mut buf, style), Some((2, 2)));
    assert_eq!(row_text(&buf, rect, 0), "r7");
    assert_eq!(row_text(&buf, rect, 2), "r9");

    assert!(area.scroll_by(-3, 10, 3));
    assert_eq!(area.cursor(), text.len());
    assert_eq!(area.render(rect, &mut buf, style), None);
    assert_eq!(area.cursor_position(rect), None);
    assert_eq!(row_text(&buf, rect, 0), "r4");
    assert_eq!(row_text(&buf, rect, 1), "r5");
    assert_eq!(row_text(&buf, rect, 2), "r6");
    let any_reversed = (0..rect.height)
        .any(|y| (0..rect.width).any(|x| buf[(x, y)].modifier.contains(Modifier::REVERSED)));
    assert!(!any_reversed);

    assert!(area.scroll_by(-10, 10, 3));
    assert_eq!(area.render(rect, &mut buf, style), None);
    assert_eq!(row_text(&buf, rect, 0), "r0");
    assert!(!area.scroll_by(-3, 10, 3));

    assert_eq!(
        area.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        TextAreaOutcome::Ignored
    );
    assert_eq!(area.render(rect, &mut buf, style), None);
    assert_eq!(row_text(&buf, rect, 0), "r0");

    assert_eq!(
        area.handle_key(KeyCode::Char('!'), KeyModifiers::NONE, 10),
        TextAreaOutcome::Edited
    );
    assert_eq!(area.render(rect, &mut buf, style), Some((3, 2)));
    assert_eq!(row_text(&buf, rect, 0), "r7");
    assert_eq!(row_text(&buf, rect, 2), "r9!");

    assert!(area.place_cursor_at(0, 0, 10));
    while area.cursor() > 0 {
        area.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    }
    assert_eq!(area.cursor(), 0);
    assert_eq!(area.render(rect, &mut buf, style), Some((0, 0)));
    assert_eq!(row_text(&buf, rect, 0), "r0");

    assert!(area.scroll_by(3, 10, 3));
    assert_eq!(area.render(rect, &mut buf, style), None);
    assert_eq!(area.cursor_position(rect), None);
    assert_eq!(row_text(&buf, rect, 0), "r3");
    assert!(!buf[(0, 0)].modifier.contains(Modifier::REVERSED));

    assert_eq!(
        area.handle_key(KeyCode::Right, KeyModifiers::NONE, 10),
        TextAreaOutcome::Moved
    );
    assert_eq!(area.render(rect, &mut buf, style), Some((1, 0)));
    assert_eq!(row_text(&buf, rect, 0), "r0");

    assert!(area.scroll_by(4, 10, 3));
    assert_eq!(area.render(rect, &mut buf, style), None);
    assert_eq!(row_text(&buf, rect, 0), "r4");
    assert!(area.place_cursor_at(1, 1, 10));
    assert_eq!(area.cursor(), "r0\nr1\nr2\nr3\nr4\nr".len());
    assert_eq!(area.render(rect, &mut buf, style), Some((1, 1)));
    assert_eq!(row_text(&buf, rect, 0), "r4");
    assert!(buf[(1, 1)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn byte_offset_for_column_maps_ascii_wide_and_past_end() {
    use super::byte_offset_for_column;

    assert_eq!(byte_offset_for_column("alpha", 0), 0);
    assert_eq!(byte_offset_for_column("alpha", 2), 2);
    assert_eq!(byte_offset_for_column("alpha", 5), 5);
    assert_eq!(byte_offset_for_column("alpha", 20), 5);

    assert_eq!(byte_offset_for_column("漢a字", 0), 0);
    assert_eq!(byte_offset_for_column("漢a字", 1), 0);
    assert_eq!(byte_offset_for_column("漢a字", 2), "漢".len());
    assert_eq!(byte_offset_for_column("漢a字", 3), "漢a".len());
    assert_eq!(byte_offset_for_column("漢a字", 4), "漢a".len());
    assert_eq!(byte_offset_for_column("漢a字", 5), "漢a字".len());
}
