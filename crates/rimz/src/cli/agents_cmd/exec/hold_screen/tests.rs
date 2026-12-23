use super::*;
use std::io::Read as _;
use unicode_width::UnicodeWidthStr;

fn sample_theme(no_color: bool) -> HoldTheme {
    HoldTheme::from_config(&ThemeConfig::default(), "codex", true, no_color)
}

fn sample_state() -> HoldState {
    HoldState {
        handle: "perf".to_owned(),
        kind: "codex".to_owned(),
        hibernated_age: Some("2h".to_owned()),
        reclaimed: Some("18 MB".to_owned()),
        wake_error: None,
        next_try: None,
        show_address: "tmux:%9".to_owned(),
    }
}

fn line_rows(layout: &ScreenLayout) -> Vec<(u16, u16, String)> {
    layout
        .lines
        .iter()
        .map(|line| (line.col, line.row, line.plain_text()))
        .collect()
}

fn read_pty_to_eof(mut master: std::fs::File) -> String {
    let mut received = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        match master.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => received.extend_from_slice(&buf[..n]),
            Err(err) if err.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => break,
            Err(err) => panic!("reading pty master failed: {err}"),
        }
    }
    String::from_utf8(received).expect("valid utf-8 screen output")
}

#[test]
fn rest_72x13_matches_design_mock_and_styles() {
    let theme = sample_theme(false);
    let state = sample_state();
    let layout = layout_rest_screen(72, 13, &state, &theme);
    let glyph = &theme.hibernating_glyph;

    assert_eq!(layout.block_col, 6);
    assert_eq!(layout.block_row, 4);
    assert_eq!(
        line_rows(&layout),
        vec![
            (6, 4, format!("{glyph}  perf is hibernating")),
            (
                9,
                5,
                "codex session saved · hibernated 2h ago · 18 MB reclaimed".to_owned()
            ),
            (
                9,
                7,
                "Focus this pane or press any key to wake it.".to_owned()
            ),
            (
                9,
                8,
                "The key that wakes it is not sent to codex.".to_owned()
            ),
        ]
    );

    // Check slot and weight assignments against the UX spec table.
    assert_eq!(
        layout.lines[0].spans,
        vec![
            Span {
                text: glyph.clone(),
                style: Style::CoolBold,
            },
            Span {
                text: "  ".to_owned(),
                style: Style::Body,
            },
            Span {
                text: "perf".to_owned(),
                style: Style::BrandBold,
            },
            Span {
                text: " is hibernating".to_owned(),
                style: Style::Body,
            },
        ]
    );
    assert_eq!(
        layout.lines[1].spans,
        vec![
            Span {
                text: "codex session saved".to_owned(),
                style: Style::Muted,
            },
            Span {
                text: " ".to_owned(),
                style: Style::Muted,
            },
            Span {
                text: "·".to_owned(),
                style: Style::Faint,
            },
            Span {
                text: " ".to_owned(),
                style: Style::Muted,
            },
            Span {
                text: "hibernated 2h ago".to_owned(),
                style: Style::Muted,
            },
            Span {
                text: " ".to_owned(),
                style: Style::Muted,
            },
            Span {
                text: "·".to_owned(),
                style: Style::Faint,
            },
            Span {
                text: " ".to_owned(),
                style: Style::Muted,
            },
            Span {
                text: "18 MB reclaimed".to_owned(),
                style: Style::Muted,
            },
        ]
    );
    assert_eq!(
        layout.lines[2].spans,
        vec![
            Span {
                text: "Focus this pane".to_owned(),
                style: Style::Body,
            },
            Span {
                text: " or ".to_owned(),
                style: Style::Muted,
            },
            Span {
                text: "press any key".to_owned(),
                style: Style::Body,
            },
            Span {
                text: " to wake it.".to_owned(),
                style: Style::Muted,
            },
        ]
    );
    assert_eq!(
        layout.lines[3].spans,
        vec![Span {
            text: "The key that wakes it is not sent to codex.".to_owned(),
            style: Style::Muted,
        }]
    );
}

#[test]
fn rest_36x12_narrow_drops_details_progressively_and_wraps_hints() {
    let theme = sample_theme(false);
    let state = sample_state();
    let glyph = &theme.hibernating_glyph;

    let mid = layout_rest_screen(46, 12, &state, &theme);
    assert_eq!(
        mid.lines[1].plain_text(),
        "codex session saved · hibernated 2h ago"
    );

    let layout = layout_rest_screen(36, 12, &state, &theme);
    assert_eq!(layout.block_col, 2);
    let texts: Vec<String> = layout
        .lines
        .iter()
        .map(PositionedLine::plain_text)
        .collect();
    assert_eq!(
        texts,
        vec![
            format!("{glyph}  perf is hibernating"),
            "codex session saved".to_owned(),
            "Focus this pane or press any".to_owned(),
            "key to wake it.".to_owned(),
            "The key that wakes it is not".to_owned(),
            "sent to codex.".to_owned(),
        ]
    );
    // Blank line sits between details and the first wrapped hint.
    assert_eq!(layout.lines[2].row, layout.lines[1].row + 2);
    // "key" on the second wrapped line of hint 1 keeps the Body action style.
    assert_eq!(
        layout.lines[3].spans,
        vec![
            Span {
                text: "key".to_owned(),
                style: Style::Body,
            },
            Span {
                text: " to wake it.".to_owned(),
                style: Style::Muted,
            },
        ]
    );
}

#[test]
fn rest_64x5_short_and_under_4_rows_drop_lines_by_height() {
    let theme = sample_theme(false);
    let state = sample_state();
    let glyph = &theme.hibernating_glyph;

    let short = layout_rest_screen(64, 5, &state, &theme);
    assert_eq!(short.block_col, 2);
    assert_eq!(short.block_row, 1);
    assert_eq!(
        line_rows(&short),
        vec![
            (2, 1, format!("{glyph}  perf is hibernating")),
            (
                5,
                2,
                "codex session saved · hibernated 2h ago · 18 MB reclaimed".to_owned()
            ),
            (
                5,
                3,
                "Focus this pane or press any key to wake it.".to_owned()
            ),
        ]
    );

    let very_short = layout_rest_screen(64, 3, &state, &theme);
    let texts: Vec<String> = very_short
        .lines
        .iter()
        .map(PositionedLine::plain_text)
        .collect();
    assert_eq!(
        texts,
        vec![
            format!("{glyph}  perf is hibernating"),
            "Focus this pane or press any key to wake it.".to_owned(),
        ]
    );
}

#[test]
fn rest_tiny_layouts_clip_at_right_edge_and_zero_size_draws_nothing() {
    let theme = sample_theme(false);
    let state = sample_state();
    let glyph = &theme.hibernating_glyph;

    for (cols, rows) in [(0, 0), (0, 10), (72, 0)] {
        let empty = layout_rest_screen(cols, rows, &state, &theme);
        assert!(empty.lines.is_empty(), "{cols}x{rows} must draw nothing");
        assert!(render_layout_ansi(&empty, &theme).is_empty());
    }

    let one_row = layout_rest_screen(40, 1, &state, &theme);
    assert_eq!(
        line_rows(&one_row),
        vec![(
            0,
            0,
            format!("{glyph} perf hibernating · key or focus wakes")
        )]
    );

    let clipped = layout_rest_screen(20, 5, &state, &theme);
    assert_eq!(clipped.lines.len(), 1);
    assert_eq!(clipped.lines[0].col, 0);
    assert_eq!(clipped.lines[0].row, 0);
    assert!(
        UnicodeWidthStr::width(clipped.lines[0].plain_text().as_str()) <= 20,
        "tiny line must clip to pane width: {:?}",
        clipped.lines[0].plain_text()
    );
    assert!(
        clipped.lines[0]
            .plain_text()
            .starts_with(&format!("{glyph} perf hibernating"))
    );

    // Tiny with error shows error even on 1 row, and headline + error on 2 rows.
    let mut err_state = state.clone();
    err_state.wake_error = Some("directory missing".to_owned());
    let tiny_err_1 = layout_rest_screen(40, 1, &err_state, &theme);
    assert_eq!(
        line_rows(&tiny_err_1),
        vec![(0, 0, "! Waking failed: directory missing".to_owned())]
    );
    let tiny_err_2 = layout_rest_screen(40, 2, &err_state, &theme);
    assert_eq!(
        line_rows(&tiny_err_2),
        vec![
            (0, 0, format!("{glyph} perf hibernating")),
            (0, 1, "! Waking failed: directory missing".to_owned()),
        ]
    );
}

#[test]
fn waking_72x13_aligns_with_resting_block_and_has_no_typed_key_line() {
    let theme = sample_theme(false);
    let state = sample_state();
    let glyph = &theme.hibernating_glyph;

    let rest = layout_rest_screen(72, 13, &state, &theme);
    let waking = layout_waking_screen(72, 13, &state, &theme);
    assert_eq!(waking.block_col, rest.block_col);
    assert_eq!(waking.block_row, rest.block_row);
    assert_eq!(
        line_rows(&waking),
        vec![
            (
                rest.block_col,
                rest.block_row,
                format!("{glyph}  perf is waking")
            ),
            (
                rest.block_col + 3,
                rest.block_row + 1,
                "resuming its codex session…".to_owned()
            ),
        ]
    );
    assert_eq!(
        waking.lines[1].spans,
        vec![Span {
            text: "resuming its codex session…".to_owned(),
            style: Style::Muted,
        }]
    );
}

#[test]
fn wake_failed_wraps_over_at_most_3_lines_and_shows_pointer_only_when_cut() {
    let theme = sample_theme(false);
    let glyph = &theme.hibernating_glyph;

    let mut wrapped = sample_state();
    wrapped.wake_error = Some(
        "saved working directory /home/eddie/workspace/rimio-ai/rimz-perf does not exist"
            .to_owned(),
    );
    let layout = layout_rest_screen(72, 13, &wrapped, &theme);
    assert_eq!(layout.block_col, 6);
    let texts: Vec<String> = layout
        .lines
        .iter()
        .map(PositionedLine::plain_text)
        .collect();
    assert_eq!(
        texts,
        vec![
            format!("{glyph}  perf is hibernating"),
            "codex session saved · hibernated 2h ago · 18 MB reclaimed".to_owned(),
            "!  Waking failed: saved working directory".to_owned(),
            "/home/eddie/workspace/rimio-ai/rimz-perf does not exist".to_owned(),
            "Press any key to try again.".to_owned(),
        ]
    );
    assert_eq!(layout.lines[2].col, layout.block_col);
    assert_eq!(layout.lines[3].col, layout.block_col + 3);
    assert_eq!(layout.lines[2].row, layout.lines[1].row + 2);
    assert_eq!(
        layout.lines[2].spans[0],
        Span {
            text: "!".to_owned(),
            style: Style::AlarmBold,
        }
    );
    assert!(layout.lines[2].spans.contains(&Span {
        text: "Waking failed:".to_owned(),
        style: Style::AlarmBold,
    }));

    // Overflowing 3 lines -> truncated with `…` plus muted pointer line.
    let mut cut = sample_state();
    cut.show_address = "tmux:%9".to_owned();
    cut.wake_error = Some(
        "provider launch refused because the configured login expired and token refresh returned HTTP 401 unauthorized while validating the workspace sandbox mount permissions across three nested repositories".to_owned(),
    );
    let cut_layout = layout_rest_screen(72, 13, &cut, &theme);
    let cut_texts: Vec<String> = cut_layout
        .lines
        .iter()
        .map(PositionedLine::plain_text)
        .collect();
    assert_eq!(
        cut_texts.len(),
        7,
        "headline + details + 3 error + retry + pointer: {cut_texts:?}"
    );
    assert!(
        cut_texts[4].ends_with('…'),
        "third error line must end with ellipsis: {:?}",
        cut_texts[4]
    );
    assert_eq!(cut_texts[5], "Press any key to try again.");
    assert_eq!(
        cut_texts[6],
        "rimz agents show tmux:%9 shows the whole error"
    );
    assert_eq!(cut_layout.lines[6].spans[0].style, Style::Muted);
}

#[test]
fn wake_failed_short_sizes_prioritize_error_over_details() {
    let theme = sample_theme(false);
    let mut cut = sample_state();
    cut.wake_error = Some(
        "provider launch refused because the configured login expired and token refresh returned HTTP 401 unauthorized while validating the workspace sandbox mount permissions across three nested repositories".to_owned(),
    );

    // 64x5: drops blank, details, and pointer so headline + 3 error lines + retry fit.
    let at_5 = layout_rest_screen(64, 5, &cut, &theme);
    let texts_5: Vec<String> = at_5.lines.iter().map(PositionedLine::plain_text).collect();
    assert_eq!(texts_5.len(), 5, "{texts_5:?}");
    assert!(texts_5.iter().all(|line| !line.contains("session saved")));
    assert!(texts_5[1].starts_with("!  Waking failed:"));
    assert!(texts_5[3].ends_with('…'));
    assert_eq!(texts_5[4], "Press any key to try again.");

    // 64x4: reduces error to 2 lines so headline + 2 error + retry fit.
    let at_4 = layout_rest_screen(64, 4, &cut, &theme);
    let texts_4: Vec<String> = at_4.lines.iter().map(PositionedLine::plain_text).collect();
    assert_eq!(texts_4.len(), 4, "{texts_4:?}");
    assert!(texts_4[1].starts_with("!  Waking failed:"));
    assert!(texts_4[2].ends_with('…'));
    assert_eq!(texts_4[3], "Press any key to try again.");

    // 64x3: reduces error to 1 line so headline + 1 error + retry fit.
    let at_3 = layout_rest_screen(64, 3, &cut, &theme);
    let texts_3: Vec<String> = at_3.lines.iter().map(PositionedLine::plain_text).collect();
    assert_eq!(texts_3.len(), 3, "{texts_3:?}");
    assert!(texts_3[1].starts_with("!  Waking failed:"));
    assert!(texts_3[1].ends_with('…'));
    assert_eq!(texts_3[2], "Press any key to try again.");
}

#[test]
fn a_refused_hold_says_when_it_tries_again_while_the_next_try_is_ahead() {
    let theme = sample_theme(false);
    let at = |secs| Timestamp::from_second(secs).unwrap();
    let pane: PaneId = "tmux:%9".parse().unwrap();
    let mut request: HibernateHoldRequest = serde_json::from_value(serde_json::json!({
        "workspace_id": "ws_0123456789abcdef01234567",
        "session_name": "room",
        "project_root": "/tmp/proj",
        "kind": "claude",
        "agent_id": "sess-1",
    }))
    .unwrap();
    for refusals in 1..=2 {
        rimz::harness::hibernate::refuse_wake(&mut request, "no login".to_owned(), at(1_000));
        assert_eq!(request.wake_retry.unwrap().refusals, refusals);
    }
    let hint = |now| {
        let state = HoldState::from_request(&request, &pane, at(now));
        layout_rest_screen(64, 12, &state, &theme)
            .lines
            .last()
            .unwrap()
            .plain_text()
    };
    let cases = [
        (1_000, "Stay here to try again in 2m, or press any key."),
        (1_059, "Stay here to try again in 2m, or press any key."),
        (1_060, "Stay here to try again in 1m, or press any key."),
        (1_119, "Stay here to try again in 1m, or press any key."),
        (1_120, "Press any key to try again."),
    ];
    assert_eq!(cases.map(|(now, _)| hint(now)), cases.map(|(_, text)| text));
}

#[test]
fn no_color_keeps_bold_and_drops_foreground_color_escapes() {
    let theme = sample_theme(true);
    let mut state = sample_state();
    state.wake_error = Some("disk full".to_owned());
    let layout = layout_rest_screen(72, 13, &state, &theme);
    let ansi = render_layout_ansi(&layout, &theme);

    assert!(ansi.contains("\x1b[1m"), "NO_COLOR must keep bold weight");
    assert!(
        !ansi.contains("\x1b[38;") && !ansi.contains(";38;"),
        "NO_COLOR must emit no foreground color sequences: {ansi:?}"
    );
}

#[test]
fn text_column_is_fixed_at_3_cells_for_one_cell_and_two_cell_glyphs() {
    let mut theme = sample_theme(false);
    let state = sample_state();

    // 1-cell Unicode snowflake: 2 spaces after glyph -> text starts at +3.
    let one_cell = layout_rest_screen(72, 13, &state, &theme);
    let headline_1 = one_cell.lines[0].plain_text();
    let prefix_1 = headline_1.split("perf").next().unwrap();
    assert_eq!(UnicodeWidthStr::width(prefix_1), 3);

    // 2-cell custom glyph override: 1 space after glyph -> text still starts at +3.
    theme.hibernating_glyph = "雪".to_owned();
    assert_eq!(UnicodeWidthStr::width(theme.hibernating_glyph.as_str()), 2);
    let two_cell = layout_rest_screen(72, 13, &state, &theme);
    let headline_2 = two_cell.lines[0].plain_text();
    let prefix_2 = headline_2.split("perf").next().unwrap();
    assert_eq!(UnicodeWidthStr::width(prefix_2), 3);
    assert_eq!(two_cell.lines[1].col, two_cell.block_col + 3);
}

#[test]
fn optional_details_and_error_sanitization_are_handled_cleanly() {
    let theme = sample_theme(false);
    let dir = tempfile::tempdir().unwrap();
    let id = rimz::ids::WorkspaceId::from_project_root(dir.path());
    let req = HibernateHoldRequest {
        workspace_id: id,
        session_name: "room".into(),
        project_root: dir.path().to_path_buf(),
        kind: rimz::ids::AgentKind::new_unchecked("claude"),
        agent_id: "sess-1".into(),
        launch_id: None,
        name: None,
        handle: None,
        epoch: None,
        cwd: None,
        entered_worktree: None,
        close_pane_on_exit: false,
        attach_on_start: false,
        wake_error: Some("\x1b[31mline one\x1b[0m\nline two\x07".to_owned()),
        wake_retry: None,
        restart: None,
        since: None,
        reclaimed_bytes: 0,
    };
    let pane: PaneId = "tmux:%9".parse().unwrap();
    let state = HoldState::from_request(&req, &pane, Timestamp::UNIX_EPOCH);
    assert_eq!(state.handle, "claude", "absent handle falls back to kind");
    assert_eq!(
        state.show_address, "tmux:%9",
        "absent name falls back to pane"
    );
    assert_eq!(state.hibernated_age, None);
    assert_eq!(state.reclaimed, None);
    let err = state.wake_error.as_deref().unwrap();
    assert_eq!(err, r"\u{1b}[31mline one\u{1b}[0m; line two\u{7}");
    assert!(!err.contains('\x1b') && !err.contains('\n') && !err.contains('\x07'));

    let layout = layout_rest_screen(72, 13, &state, &theme);
    assert_eq!(layout.lines[1].plain_text(), "claude session saved");

    // Even when a launch name is set, `show_address` still uses the pane id so
    // a team seat sharing that name as a role can never shadow `rimz agents show`.
    let mut named = req;
    named.name = Some("reviewer".into());
    let named_state = HoldState::from_request(&named, &pane, Timestamp::UNIX_EPOCH);
    assert_eq!(named_state.show_address, "tmux:%9");
}

#[test]
fn clip_keeps_a_variation_selector_with_its_base_character() {
    let emoji_snow = "❄\u{fe0f}";
    let text_bolt = "⚡\u{fe0e}";
    let text_snow = "❄\u{fe0e}";
    assert_eq!(UnicodeWidthStr::width(emoji_snow), 2);
    assert_eq!(UnicodeWidthStr::width(text_bolt), 1);
    assert_eq!(UnicodeWidthStr::width(text_snow), 1);

    // 2-cell `❄` + FE0F must not be emitted into a 1-cell remainder or split from FE0F.
    assert_eq!(take_prefix_cells("❄\u{fe0f}abc", 1), ("", "❄\u{fe0f}abc"));
    assert_eq!(take_prefix_cells("❄\u{fe0f}abc", 2), ("❄\u{fe0f}", "abc"));
    assert_eq!(take_prefix_cells("a❄\u{fe0f}b", 2), ("a", "❄\u{fe0f}b"));

    // 1-cell `⚡` + FE0E and `❄` + FE0E must fit whole into a 1-cell remainder.
    assert_eq!(take_prefix_cells("⚡\u{fe0e}abc", 1), ("⚡\u{fe0e}", "abc"));
    assert_eq!(take_prefix_cells("a⚡\u{fe0e}b", 2), ("a⚡\u{fe0e}", "b"));
    assert_eq!(take_prefix_cells("❄\u{fe0e}abc", 1), ("❄\u{fe0e}", "abc"));

    let state = sample_state();
    let mut emoji_theme = sample_theme(false);
    emoji_theme.hibernating_glyph = emoji_snow.to_owned();
    let clipped_emoji = layout_rest_screen(1, 1, &state, &emoji_theme);
    assert!(
        UnicodeWidthStr::width(clipped_emoji.lines[0].plain_text().as_str()) <= 1,
        "2-cell glyph must not overflow a 1-column pane: {:?}",
        clipped_emoji.lines[0].plain_text()
    );

    let mut text_theme = sample_theme(false);
    text_theme.hibernating_glyph = text_bolt.to_owned();
    let clipped_bolt = layout_rest_screen(1, 1, &state, &text_theme);
    assert_eq!(clipped_bolt.lines[0].plain_text(), text_bolt);
}

#[test]
fn wrap_styled_words_places_overlong_word_prefix_on_last_line() {
    let theme = sample_theme(false);
    let mut state = sample_state();
    state.wake_error = Some(
        "/srv/workspaces/example-org/very-long-worktree-name/missing does not exist".to_owned(),
    );
    let layout = layout_rest_screen(50, 3, &state, &theme);
    let texts: Vec<String> = layout
        .lines
        .iter()
        .map(PositionedLine::plain_text)
        .collect();
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert!(
        texts[1].starts_with("!  Waking failed: /srv/workspaces/"),
        "last error line must show the fitting prefix of the long path: {:?}",
        texts[1]
    );
    assert!(texts[1].ends_with('…'), "{:?}", texts[1]);
    assert!(
        UnicodeWidthStr::width(texts[1].as_str()) <= 46,
        "error line must stay within the 50-col block budget: {:?}",
        texts[1]
    );
}

#[test]
fn long_handle_shortens_before_state_word_in_rest_and_waking_headlines() {
    let theme = sample_theme(false);
    let mut state = sample_state();
    state.handle = "frontend-accessibility-reviewer".to_owned();
    assert_eq!(state.handle.len(), 31);

    let rest = layout_rest_screen(36, 12, &state, &theme);
    let rest_headline = rest.lines[0].plain_text();
    assert!(
        rest_headline.ends_with(" is hibernating"),
        "rest headline must keep state word: {rest_headline:?}"
    );
    assert!(
        rest_headline.contains("… is hibernating"),
        "rest headline must shorten handle with ellipsis: {rest_headline:?}"
    );
    assert!(
        UnicodeWidthStr::width(rest_headline.as_str()) <= 32,
        "rest headline must fit within 36-col block budget: {rest_headline:?}"
    );

    let waking = layout_waking_screen(36, 12, &state, &theme);
    let waking_headline = waking.lines[0].plain_text();
    assert_eq!(waking.block_col, rest.block_col);
    assert!(
        waking_headline.ends_with(" is waking"),
        "waking headline must keep state word: {waking_headline:?}"
    );
    assert!(
        waking_headline.contains("… is waking"),
        "waking headline must shorten handle with ellipsis: {waking_headline:?}"
    );
    assert!(
        UnicodeWidthStr::width(waking_headline.as_str()) <= 32,
        "waking headline must fit within 36-col block budget: {waking_headline:?}"
    );

    // When even glyph + minimal handle + state word cannot fit, drop the state word.
    let tight = build_headline(
        &theme.hibernating_glyph,
        &state.handle,
        " is hibernating",
        18,
    );
    let tight_text: String = tight.spans.iter().map(|s| s.text.as_str()).collect();
    assert!(
        !tight_text.contains("hibernating") && tight_text.ends_with('…'),
        "ultra-narrow headline drops state word cleanly: {tight_text:?}"
    );
    assert!(UnicodeWidthStr::width(tight_text.as_str()) <= 18);
}

#[test]
fn pty_hold_start_and_wake_sequences_follow_exact_byte_order() {
    let theme = sample_theme(true);
    let state = sample_state();
    let reset = rimz::remote::tty::EMULATOR_RESET;

    // Hold start sequence on a PTY: reset, leave alt, reset, enter alt, hide cursor, clear + draw.
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut slave = std::fs::File::from(pty.slave);
    let master = std::fs::File::from(pty.master);
    write_hold_start(&mut slave, (72, 13), &state, &theme).unwrap();
    drop(slave);
    let start_bytes = read_pty_to_eof(master);
    let expected_prefix =
        format!("{reset}\x1b[?1007l\x1b[?1049l{reset}\x1b[?1007l\x1b[?1049h\x1b[?25l\x1b[2J");
    assert!(
        start_bytes.starts_with(&expected_prefix),
        "hold start bytes must begin with reset, leave, reset, enter, hide, clear:\nactual:   {start_bytes:?}\nexpected: {expected_prefix:?}"
    );
    assert!(start_bytes.contains("is hibernating"));

    // Wake sequence on a PTY: leave alt, last row, rows newlines, waking block at resting rows,
    // last row, show cursor — and never a full-screen erase (`ESC[2J` / `ESC[3J`).
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut termios = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
    termios
        .output_flags
        .remove(nix::sys::termios::OutputFlags::OPOST);
    nix::sys::termios::tcsetattr(&pty.slave, nix::sys::termios::SetArg::TCSANOW, &termios).unwrap();
    let mut slave = std::fs::File::from(pty.slave);
    let master = std::fs::File::from(pty.master);
    write_waking_frame(&mut slave, (72, 13), &state, &theme).unwrap();
    drop(slave);
    let wake_bytes = read_pty_to_eof(master);
    let rest = layout_rest_screen(72, 13, &state, &theme);
    let expected_wake_prefix = format!("\x1b[?1049l\x1b[13;1H{}", "\n".repeat(13));
    assert!(
        wake_bytes.starts_with(&expected_wake_prefix),
        "wake must leave alt screen, move to last row, and emit `rows` newlines:\nactual: {wake_bytes:?}"
    );
    assert!(
        !wake_bytes.contains("\x1b[2J") && !wake_bytes.contains("\x1b[3J"),
        "wake must not clear the main screen or scrollback: {wake_bytes:?}"
    );
    let waking_pos = format!("\x1b[{};{}H", rest.block_row + 1, rest.block_col + 1);
    assert!(
        wake_bytes.contains(&waking_pos),
        "waking block must draw at the resting block's origin {waking_pos:?}: {wake_bytes:?}"
    );
    assert!(wake_bytes.contains("is waking"));
    assert!(wake_bytes.contains("resuming its codex session…"));
    assert!(
        wake_bytes.ends_with("\x1b[13;1H\x1b[?25h"),
        "wake must end with cursor at col 1 of last row then show cursor: {wake_bytes:?}"
    );
}

#[test]
fn provider_refusal_renders_mockup_format_with_actor_alarm_and_quoted_words_body() {
    let theme = HoldTheme::from_config(&ThemeConfig::default(), "claude", true, false);
    let glyph = &theme.hibernating_glyph;
    let state = HoldState {
        handle: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        hibernated_age: Some("2d".to_owned()),
        reclaimed: Some("200 MB".to_owned()),
        wake_error: Some(
            "Claude (secondary) refused: \"This session is in Code Mode, which isn't available right now: couldn't read your organization's settings or policy\"".to_owned(),
        ),
        next_try: None,
        show_address: "tmux:%9".to_owned(),
    };
    let layout = layout_rest_screen(80, 14, &state, &theme);
    let texts: Vec<String> = layout
        .lines
        .iter()
        .map(PositionedLine::plain_text)
        .collect();
    assert_eq!(texts[0], format!("{glyph}  brainstormer is hibernating"));
    assert_eq!(
        texts[1],
        "claude session saved · hibernated 2d ago · 200 MB reclaimed"
    );
    assert!(
        texts[2].starts_with("!  Claude (secondary) refused: \"This session is in Code Mode"),
        "expected mockup refusal line without Waking failed prefix: {texts:?}"
    );
    assert!(
        texts.iter().all(|line| !line.contains("Waking failed:")),
        "provider refusal must not duplicate Waking failed prefix: {texts:?}"
    );
    assert_eq!(
        texts.last().map(String::as_str),
        Some("Press any key to try again.")
    );
    assert!(layout.lines[2].spans.contains(&Span {
        text: "Claude (secondary) refused:".to_owned(),
        style: Style::AlarmBold,
    }));
    assert!(
        layout.lines[2]
            .spans
            .iter()
            .any(|s| s.style == Style::Body && s.text.contains("Code Mode"))
    );

    let tiny_1 = layout_rest_screen(50, 1, &state, &theme);
    assert!(
        tiny_1.lines[0]
            .plain_text()
            .starts_with("! Claude (secondary) refused: \""),
        "tiny 1-row refusal must keep actor prefix: {:?}",
        tiny_1.lines[0].plain_text()
    );
    assert!(!tiny_1.lines[0].plain_text().contains("Waking failed:"));
}
