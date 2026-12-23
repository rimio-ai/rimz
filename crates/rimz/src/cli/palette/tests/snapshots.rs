use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use rimz::config::ThemeConfig;
use rimz::store::snapshot::{WorktreeCi, WorktreeMarker};
use rimz::theme::{Identity, Palette, resolve_provider_brand};

use super::fixtures::{
    FIXTURES, FixtureSize, PaletteFixture, buffer_text, export_fixture_ansi_frames,
    fixture_ansi_filename, render_fixture_buffer, render_state_buffer,
};
use crate::cli::render::tui_color;

fn fixture(name: &str) -> &'static PaletteFixture {
    FIXTURES
        .iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("missing fixture {name}"))
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

fn find_substring_x(buffer: &Buffer, y: u16, needle: &str) -> u16 {
    let line = row_text(buffer, y);
    let byte_idx = line
        .find(needle)
        .unwrap_or_else(|| panic!("row {y} did not contain {needle:?}: {line:?}"));
    line[..byte_idx].chars().count() as u16
}

fn assert_all_reset(buffer: &Buffer) {
    assert!(
        buffer
            .content
            .iter()
            .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset),
        "no-colour buffer must leave every cell Color::Reset"
    );
}

#[test]
fn fixture_table_matches_inventory() {
    assert_eq!(FIXTURES.len(), 253);
    let unique: HashSet<&str> = FIXTURES.iter().map(|f| f.name).collect();
    assert_eq!(unique.len(), 253);

    let mut expected_pairs: HashSet<(&str, &str)> = HashSet::new();
    let mut expected_snaps: HashSet<String> = HashSet::new();
    for item in FIXTURES {
        for &size in item.sizes {
            assert!(
                expected_pairs.insert((item.name, size.label())),
                "duplicate fixture size pair: {}@{}",
                item.name,
                size.label()
            );
            expected_snaps.insert(format!(
                "rimz__cli__palette__tests__snapshots__{}@{}.snap",
                item.name,
                size.label()
            ));
        }
    }
    assert_eq!(expected_pairs.len(), 344);

    let snap_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli/palette/tests/snapshots");
    let on_disk: HashSet<String> = std::fs::read_dir(&snap_dir)
        .expect("read palette snapshots directory")
        .filter_map(|entry| {
            let name = entry.expect("snapshot dir entry").file_name();
            let name = name.to_string_lossy().into_owned();
            name.ends_with(".snap").then_some(name)
        })
        .collect();
    assert_eq!(
        on_disk, expected_snaps,
        "on-disk palette .snap files must match FIXTURES table"
    );
}

#[test]
fn fixture_buffer_snapshots() {
    for item in FIXTURES {
        for &size in item.sizes {
            let buffer = render_fixture_buffer(item, size, true);
            assert_all_reset(&buffer);
            let snap_name = format!("{}@{}", item.name, size.label());
            insta::assert_snapshot!(snap_name, buffer_text(&buffer));
        }
    }
}

#[test]
fn prefix_hint_bolds_keys_and_mutes_tab_names() {
    let config = ThemeConfig::default();
    let palette = Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let muted = tui_color(palette.muted);
    let buf = render_fixture_buffer(fixture("agents.prefix-pending"), FixtureSize::L, false);
    let y = 28;
    for (key, tab) in [("/", "Agents"), ("p", "Commands"), ("?", "Keys")] {
        let key_x = find_substring_x(&buf, y, &format!("{key} {tab}"));
        let tab_cell = &buf[(key_x + 2, y)];
        assert!(buf[(key_x, y)].modifier.contains(Modifier::BOLD), "{key}");
        assert!(!tab_cell.modifier.contains(Modifier::BOLD), "{tab}");
        assert_eq!(tab_cell.fg, muted, "{tab}");
    }
}

#[test]
fn worktree_picker_mutes_reading_state_on_the_heading() {
    let config = ThemeConfig::default();
    let palette = Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let buf = render_fixture_buffer(
        fixture("commands.worktree-picker-loading"),
        FixtureSize::L,
        false,
    );
    let x = find_substring_x(&buf, 3, "reading state…");
    assert_eq!(buf[(x, 3)].fg, tui_color(palette.muted));
}

#[test]
fn targeted_style_assertions_in_colour_and_no_colour() {
    let config = ThemeConfig::default();
    let palette = Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let selection = tui_color(palette.selection);
    let selection_bg = tui_color(palette.selection_bg);
    let accent = tui_color(palette.accent);
    let muted = tui_color(palette.muted);
    let faint = tui_color(palette.faint);
    let alarm = tui_color(palette.alarm);
    let warn = tui_color(palette.warn);

    // 1. Active tab & selected row background & enabled footer.
    for no_color in [false, true] {
        let buf = render_fixture_buffer(fixture("agents.populated"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&buf);
        }
        let tab_x = find_substring_x(&buf, 0, "[Agents]");
        let inactive_x = find_substring_x(&buf, 0, "+ New");
        let active_cell = &buf[(tab_x, 0)];
        let inactive_cell = &buf[(inactive_x, 0)];
        assert!(active_cell.modifier.contains(Modifier::BOLD));
        assert!(!inactive_cell.modifier.contains(Modifier::BOLD));
        if !no_color {
            assert_eq!(active_cell.fg, selection);
            assert_eq!(active_cell.bg, selection_bg);
            assert_eq!(inactive_cell.fg, muted);
            assert_eq!(inactive_cell.bg, Color::Reset);
        }

        let sel_y = 6;
        assert_eq!(buf[(0, sel_y)].symbol(), "▶");
        let handle_x = find_substring_x(&buf, sel_y, "@level-kernel");
        let desc_x = find_substring_x(&buf, sel_y, "palette overhaul");
        if !no_color {
            for x in 0..58 {
                assert_eq!(buf[(x, sel_y)].bg, selection_bg, "x={x}");
            }
            assert_eq!(buf[(0, sel_y)].fg, selection);
            assert_eq!(buf[(handle_x, sel_y)].fg, selection);
            assert_eq!(buf[(desc_x, sel_y)].fg, muted);
            assert_eq!(buf[(0, 5)].bg, Color::Reset);
            let footer_x = find_substring_x(&buf, 29, "$ rimz");
            assert_eq!(buf[(footer_x, 29)].fg, accent);
        }
    }

    // 2. Match spans on selected and unselected rows (colour vs no-colour).
    for no_color in [false, true] {
        let buf = render_fixture_buffer(fixture("agents.filtered"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&buf);
        }
        for (y, selected) in [(3, true), (4, false)] {
            let match_x = find_substring_x(&buf, y, "palette");
            let matched = &buf[(match_x, y)];
            let unmatched = &buf[(match_x + 8, y)];
            assert!(matched.modifier.contains(Modifier::BOLD));
            assert!(!unmatched.modifier.contains(Modifier::UNDERLINED));
            if no_color {
                assert!(matched.modifier.contains(Modifier::UNDERLINED));
            } else {
                assert_eq!(matched.fg, accent);
                assert_eq!(
                    matched.bg,
                    if selected { selection_bg } else { Color::Reset }
                );
            }
        }
    }

    // 3. Hidden-field match span (#engine-dedup) and description excerpt match span (cron).
    for (name, needle) in [
        ("agents.hidden-field", "engine"),
        ("new.desc-match", "cron"),
    ] {
        for no_color in [false, true] {
            let buf = render_fixture_buffer(fixture(name), FixtureSize::L, no_color);
            if no_color {
                assert_all_reset(&buf);
            }
            let y = (0..buf.area.height)
                .find(|&row| buf[(0, row)].symbol() == "▶")
                .unwrap_or_else(|| panic!("no selected row in {name}"));
            let x = find_substring_x(&buf, y, needle);
            assert!(buf[(x, y)].modifier.contains(Modifier::BOLD), "{name}");
            if no_color {
                assert!(
                    buf[(x, y)].modifier.contains(Modifier::UNDERLINED),
                    "{name}"
                );
            } else {
                assert_eq!(buf[(x, y)].fg, accent, "{name}");
                assert_eq!(buf[(x, y)].bg, selection_bg, "{name}");
            }
        }
    }

    for no_color in [false, true] {
        let failed =
            render_fixture_buffer(fixture("commands.act-failed"), FixtureSize::L, no_color);
        let read_err =
            render_fixture_buffer(fixture("commands.read-error"), FixtureSize::L, no_color);
        let loading = render_fixture_buffer(fixture("new.loading"), FixtureSize::L, no_color);
        let no_match = render_fixture_buffer(fixture("new.no-match"), FixtureSize::L, no_color);
        let pin_skipped =
            render_fixture_buffer(fixture("new.pin-skipped"), FixtureSize::L, no_color);
        let unreadable =
            render_fixture_buffer(fixture("new.history-unreadable"), FixtureSize::S, no_color);
        let pinned = render_fixture_buffer(fixture("new.pinned"), FixtureSize::S, no_color);
        let forgot = render_fixture_buffer(fixture("new.forgot"), FixtureSize::S, no_color);
        let draft_kept_l =
            render_fixture_buffer(fixture("new.draft-kept"), FixtureSize::L, no_color);
        let draft_kept_s =
            render_fixture_buffer(fixture("new.draft-kept"), FixtureSize::S, no_color);
        if no_color {
            assert_all_reset(&failed);
            assert_all_reset(&read_err);
            assert_all_reset(&loading);
            assert_all_reset(&no_match);
            assert_all_reset(&pin_skipped);
            assert_all_reset(&unreadable);
            assert_all_reset(&pinned);
            assert_all_reset(&forgot);
            assert_all_reset(&draft_kept_l);
            assert_all_reset(&draft_kept_s);
        } else {
            let load_footer_x = find_substring_x(&loading, 29, "nothing to run");
            assert_eq!(loading[(load_footer_x, 29)].fg, muted);
            let nomatch_footer_x = find_substring_x(&no_match, 29, "nothing to run");
            assert_eq!(no_match[(nomatch_footer_x, 29)].fg, muted);

            let alarm_x = find_substring_x(&failed, 28, "✗");
            assert_eq!(failed[(alarm_x, 28)].fg, alarm);
            let exit_x = find_substring_x(&failed, 28, "· exit 1");
            assert_eq!(failed[(exit_x, 28)].fg, muted);
            let read_err_x = find_substring_x(&read_err, 28, "✗");
            assert_eq!(read_err[(read_err_x, 28)].fg, alarm);
            let skip_warn_x = find_substring_x(&pin_skipped, 28, "⚠");
            assert_eq!(pin_skipped[(skip_warn_x, 28)].fg, warn);
            let unread_warn_x = find_substring_x(&unreadable, 14, "⚠");
            assert_eq!(unreadable[(unread_warn_x, 14)].fg, warn);
            let pinned_x = find_substring_x(&pinned, 14, "pinned ");
            assert_eq!(pinned[(pinned_x, 14)].fg, muted);
            let forgot_x = find_substring_x(&forgot, 14, "forgot ");
            assert_eq!(forgot[(forgot_x, 14)].fg, muted);
            let draft_l_x = find_substring_x(
                &draft_kept_l,
                28,
                "unsent brainstormer draft kept 2m ago · ^r brings it back",
            );
            assert_eq!(draft_kept_l[(draft_l_x, 28)].fg, muted);
            let draft_s_x = find_substring_x(
                &draft_kept_s,
                14,
                "unsent brainstormer draft kept 2m ago · ^r brings it back",
            );
            assert_eq!(draft_kept_s[(draft_s_x, 14)].fg, muted);
        }
    }

    for no_color in [false, true] {
        let cmd_hist_err =
            render_fixture_buffer(fixture("commands.history-error"), FixtureSize::S, no_color);
        let cmd_forgot =
            render_fixture_buffer(fixture("commands.forgot"), FixtureSize::S, no_color);
        let cmd_argv_err =
            render_fixture_buffer(fixture("commands.argv-error"), FixtureSize::S, no_color);
        if no_color {
            assert_all_reset(&cmd_hist_err);
            assert_all_reset(&cmd_forgot);
            assert_all_reset(&cmd_argv_err);
        } else {
            let hist_warn_x = find_substring_x(&cmd_hist_err, 14, "⚠");
            assert_eq!(cmd_hist_err[(hist_warn_x, 14)].fg, warn);
            let cmd_forgot_x = find_substring_x(&cmd_forgot, 14, "forgot ");
            assert_eq!(cmd_forgot[(cmd_forgot_x, 14)].fg, muted);
            let argv_warn_x = find_substring_x(&cmd_argv_err, 14, "⚠");
            assert_eq!(cmd_argv_err[(argv_warn_x, 14)].fg, warn);
        }
    }

    let agy_brand =
        tui_color(resolve_provider_brand("antigravity", &config.providers).tone(&palette));
    for no_color in [false, true] {
        let recents = render_fixture_buffer(fixture("new.recents"), FixtureSize::L, no_color);
        let moved = render_fixture_buffer(
            fixture("new.recent-selected-moved"),
            FixtureSize::L,
            no_color,
        );
        if no_color {
            assert_all_reset(&recents);
            assert_all_reset(&moved);
        } else {
            let star_x = find_substring_x(&recents, 4, "★");
            assert_eq!(recents[(star_x, 4)].fg, accent);
            assert_eq!(recents[(star_x, 4)].bg, selection_bg);
            let count_x = find_substring_x(&recents, 4, "×31");
            assert_eq!(recents[(count_x, 4)].fg, muted);
            let age_x = find_substring_x(&recents, 4, "1h");
            assert_eq!(recents[(age_x, 4)].fg, muted);
            let prov_x = find_substring_x(&recents, 5, "antigravity");
            assert_eq!(recents[(prov_x, 5)].fg, agy_brand);

            let title_x = find_substring_x(&moved, 3, "antigravity");
            assert_eq!(moved[(title_x, 3)].fg, agy_brand);

            let mark_y = (0..moved.area.height)
                .find(|&row| row_text(&moved, row).contains("← opus"))
                .expect("details pane must show ← opus");
            let mark_x = find_substring_x(&moved, mark_y, "← opus");
            assert_eq!(moved[(mark_x, mark_y)].fg, muted);
            let arrow_x = find_substring_x(&moved, mark_y, "→ antigravity");
            assert_eq!(moved[(arrow_x, mark_y)].fg, agy_brand);
        }
    }

    for (name, size, y, expected_fg) in [
        ("agents.unpublished", FixtureSize::L, 3u16, warn),
        ("agents.read-error", FixtureSize::S, 2u16, alarm),
        ("new.no-room", FixtureSize::L, 3u16, warn),
        ("new.config-error", FixtureSize::S, 2u16, alarm),
        ("new.loading-slow", FixtureSize::L, 3u16, muted),
    ] {
        let colour = render_fixture_buffer(fixture(name), size, false);
        assert_eq!(colour[(2, y)].fg, expected_fg, "{name}");
        let plain = render_fixture_buffer(fixture(name), size, true);
        assert_all_reset(&plain);
    }

    for no_color in [false, true] {
        let pending = render_fixture_buffer(fixture("new.draft-pending"), FixtureSize::L, no_color);
        let invalid = render_fixture_buffer(fixture("new.draft-invalid"), FixtureSize::L, no_color);
        let unknown = render_fixture_buffer(fixture("new.model-unknown"), FixtureSize::L, no_color);
        let eff_miss = render_fixture_buffer(
            fixture("new.effort-unchecked-miss"),
            FixtureSize::S,
            no_color,
        );
        let eff_none = render_fixture_buffer(fixture("new.effort-none"), FixtureSize::L, no_color);
        let typed = render_fixture_buffer(fixture("new.typed"), FixtureSize::L, no_color);
        let moved = render_fixture_buffer(
            fixture("new.recent-selected-moved"),
            FixtureSize::L,
            no_color,
        );
        if no_color {
            assert_all_reset(&pending);
            assert_all_reset(&invalid);
            assert_all_reset(&unknown);
            assert_all_reset(&eff_miss);
            assert_all_reset(&eff_none);
            assert_all_reset(&typed);
            assert_all_reset(&moved);
        } else {
            let pend_x = find_substring_x(&pending, 29, "$ rimz");
            assert_eq!(pending[(pend_x, 29)].fg, muted);
            let inv_notice_x = find_substring_x(&invalid, 28, "✗");
            assert_eq!(invalid[(inv_notice_x, 28)].fg, alarm);
            let inv_footer_x = find_substring_x(&invalid, 29, "$ rimz");
            assert_eq!(invalid[(inv_footer_x, 29)].fg, muted);

            let unk_notice_x = find_substring_x(&unknown, 28, "⚠");
            assert_eq!(unknown[(unk_notice_x, 28)].fg, warn);
            let unk_footer_x = find_substring_x(&unknown, 29, "$ rimz");
            assert_eq!(unknown[(unk_footer_x, 29)].fg, accent);

            let miss_notice_x = find_substring_x(&eff_miss, 14, "⚠");
            assert_eq!(eff_miss[(miss_notice_x, 14)].fg, warn);
            let miss_footer_x = find_substring_x(&eff_miss, 15, "$ rimz");
            assert_eq!(eff_miss[(miss_footer_x, 15)].fg, accent);

            let none_y = (0..eff_none.area.height)
                .find(|&row| row_text(&eff_none, row).contains("takes no effort"))
                .expect("effort-none details must show takes no effort");
            let none_x = find_substring_x(&eff_none, none_y, "takes no effort");
            assert_eq!(eff_none[(none_x, none_y)].fg, muted);

            let fast_y = (0..typed.area.height)
                .find(|&row| row_text(&typed, row).contains("not on antigravity"))
                .expect("typed details must show not on antigravity");
            let fast_x = find_substring_x(&typed, fast_y, "not on antigravity");
            assert_eq!(typed[(fast_x, fast_y)].fg, muted);

            let eff_y = (0..moved.area.height)
                .find(|&row| {
                    let line = row_text(&moved, row);
                    line.contains("effort") && line.contains("high")
                })
                .expect("moved recent details must show muted catalog default effort");
            let eff_x = find_substring_x(&moved, eff_y, "high");
            assert_eq!(moved[(eff_x, eff_y)].fg, muted);
        }
    }

    let spinner_glyph = crate::cli::spinner::SPINNER_FRAMES[0].to_string();
    for no_color in [false, true] {
        let launching = render_fixture_buffer(fixture("new.launching"), FixtureSize::L, no_color);
        let launching_esc_l =
            render_fixture_buffer(fixture("new.launching-esc"), FixtureSize::L, no_color);
        let launching_esc_s =
            render_fixture_buffer(fixture("new.launching-esc"), FixtureSize::S, no_color);
        let failed = render_fixture_buffer(fixture("new.launch-failed"), FixtureSize::L, no_color);
        let ask_unmanaged_l =
            render_fixture_buffer(fixture("ask_unmanaged"), FixtureSize::L, no_color);
        let ask_unmanaged_s =
            render_fixture_buffer(fixture("ask_unmanaged"), FixtureSize::S, no_color);
        let ask_cross_repo =
            render_fixture_buffer(fixture("ask_cross_repo"), FixtureSize::L, no_color);
        let refused_l = render_fixture_buffer(
            fixture("refused_work_in_progress"),
            FixtureSize::L,
            no_color,
        );
        let refused_retry_l = render_fixture_buffer(
            fixture("refused_work_in_progress_retry_selected"),
            FixtureSize::L,
            no_color,
        );
        let refused_s = render_fixture_buffer(
            fixture("refused_work_in_progress_resume"),
            FixtureSize::S,
            no_color,
        );
        let refused_retry_s = render_fixture_buffer(
            fixture("refused_work_in_progress_resume_retry_selected"),
            FixtureSize::S,
            no_color,
        );
        let answered_no = render_fixture_buffer(fixture("answered_no"), FixtureSize::L, no_color);
        let repeat_none =
            render_fixture_buffer(fixture("new.repeat-none"), FixtureSize::S, no_color);
        assert!(!row_text(&launching, 1).contains('█'));
        assert!(!row_text(&ask_unmanaged_l, 1).contains('█'));
        assert!(!row_text(&refused_l, 1).contains('█'));
        let failed_hdr_y = (0..failed.area.height)
            .find(|&row| row_text(&failed, row).contains("LAUNCH FAILED · exit 1"))
            .expect("launch-failed details must show LAUNCH FAILED · exit 1");
        let failed_hdr_x = find_substring_x(&failed, failed_hdr_y, "LAUNCH FAILED · exit 1");
        assert!(
            failed[(failed_hdr_x, failed_hdr_y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        let ask_hdr_x = find_substring_x(&ask_unmanaged_l, 3, "THE LAUNCH ASKS");
        assert!(
            ask_unmanaged_l[(ask_hdr_x, 3)]
                .modifier
                .contains(Modifier::BOLD)
        );
        let ask_span_x = find_substring_x(&ask_unmanaged_l, 4, "old-spike");
        assert!(
            ask_unmanaged_l[(ask_span_x, 4)]
                .modifier
                .contains(Modifier::BOLD)
        );
        let cross_hdr_x = find_substring_x(&ask_cross_repo, 3, "THE LAUNCH ASKS");
        assert!(
            ask_cross_repo[(cross_hdr_x, 3)]
                .modifier
                .contains(Modifier::BOLD)
        );
        let refused_hdr_x = find_substring_x(&refused_l, 3, "THE LAUNCH REFUSED");
        assert!(
            refused_l[(refused_hdr_x, 3)]
                .modifier
                .contains(Modifier::BOLD)
        );
        let refused_span_x = find_substring_x(&refused_l, 4, "stage-file");
        assert!(
            refused_l[(refused_span_x, 4)]
                .modifier
                .contains(Modifier::BOLD)
        );
        if no_color {
            assert_all_reset(&launching);
            assert_all_reset(&launching_esc_l);
            assert_all_reset(&launching_esc_s);
            assert_all_reset(&failed);
            assert_all_reset(&ask_unmanaged_l);
            assert_all_reset(&ask_unmanaged_s);
            assert_all_reset(&ask_cross_repo);
            assert_all_reset(&refused_l);
            assert_all_reset(&refused_retry_l);
            assert_all_reset(&refused_s);
            assert_all_reset(&refused_retry_s);
            assert_all_reset(&answered_no);
            assert_all_reset(&repeat_none);
        } else {
            let spin_x = find_substring_x(&launching, 29, &spinner_glyph);
            assert_eq!(launching[(spin_x, 29)].fg, accent);
            let elapsed_x = find_substring_x(&launching, 29, "4s");
            assert_eq!(launching[(elapsed_x, 29)].fg, muted);
            let esc_notice_l = find_substring_x(
                &launching_esc_l,
                28,
                "still launching; ^c closes and lets it finish",
            );
            assert_eq!(launching_esc_l[(esc_notice_l, 28)].fg, muted);
            let esc_notice_s = find_substring_x(
                &launching_esc_s,
                14,
                "still launching; ^c closes and lets it finish",
            );
            assert_eq!(launching_esc_s[(esc_notice_s, 14)].fg, muted);

            assert_eq!(failed[(failed_hdr_x, failed_hdr_y)].fg, alarm);
            let fail_notice_x = find_substring_x(&failed, 28, "✗");
            assert_eq!(failed[(fail_notice_x, 28)].fg, alarm);
            let fail_footer_x = find_substring_x(&failed, 29, "$ rimz");
            assert_eq!(failed[(fail_footer_x, 29)].fg, accent);

            assert_eq!(ask_unmanaged_l[(ask_hdr_x, 3)].fg, warn);
            let ask_notice_l = find_substring_x(&ask_unmanaged_l, 28, "⚠");
            assert_eq!(ask_unmanaged_l[(ask_notice_l, 28)].fg, warn);
            let ask_footer_l = find_substring_x(&ask_unmanaged_l, 29, "$ rimz");
            assert_eq!(ask_unmanaged_l[(ask_footer_l, 29)].fg, accent);
            let ask_notice_s = find_substring_x(&ask_unmanaged_s, 14, "⚠ waiting on your answer");
            assert_eq!(ask_unmanaged_s[(ask_notice_s, 14)].fg, warn);

            assert_eq!(ask_cross_repo[(cross_hdr_x, 3)].fg, warn);
            let cross_notice = find_substring_x(&ask_cross_repo, 28, "⚠");
            assert_eq!(ask_cross_repo[(cross_notice, 28)].fg, warn);

            assert_eq!(refused_l[(refused_hdr_x, 3)].fg, alarm);
            let ref_notice_l = find_substring_x(&refused_l, 28, "✗");
            assert_eq!(refused_l[(ref_notice_l, 28)].fg, alarm);
            let ref_arrival_footer = find_substring_x(&refused_l, 29, "nothing to run");
            assert_eq!(refused_l[(ref_arrival_footer, 29)].fg, muted);
            let ref_footer_l = find_substring_x(&refused_retry_l, 29, "--existing");
            assert_eq!(refused_retry_l[(ref_footer_l, 29)].fg, accent);
            let existing_row_y = (3..refused_retry_l.area.height)
                .find(|&row| {
                    row_text(&refused_retry_l, row).contains("launch fresh in stage-file anyway")
                })
                .expect("refused_work_in_progress_retry_selected@100x30 must render retry row");
            let existing_tag_x = find_substring_x(&refused_retry_l, existing_row_y, "--existing");
            assert_eq!(refused_retry_l[(existing_tag_x, existing_row_y)].fg, muted);

            let ref_notice_s = find_substring_x(&refused_s, 14, "✗");
            assert_eq!(refused_s[(ref_notice_s, 14)].fg, alarm);
            let ref_arrival_s = find_substring_x(&refused_s, 15, "nothing to run");
            assert_eq!(refused_s[(ref_arrival_s, 15)].fg, muted);
            let resume_row_y = (2..refused_retry_s.area.height)
                .find(|&row| row_text(&refused_retry_s, row).contains("resume forge#stage-file"))
                .expect(
                    "refused_work_in_progress_resume_retry_selected@60x16 must render team resume row",
                );
            let resume_tag_x = find_substring_x(&refused_retry_s, resume_row_y, "teams resume");
            assert_eq!(refused_retry_s[(resume_tag_x, resume_row_y)].fg, muted);

            let ans_notice = find_substring_x(&answered_no, 28, "launch aborted; nothing changed");
            assert_eq!(answered_no[(ans_notice, 28)].fg, muted);
            let ans_footer = find_substring_x(&answered_no, 29, "$ rimz");
            assert_eq!(answered_no[(ans_footer, 29)].fg, accent);

            let rep_notice_x = find_substring_x(&repeat_none, 14, "⚠");
            assert_eq!(repeat_none[(rep_notice_x, 14)].fg, warn);
            let rep_footer_x = find_substring_x(&repeat_none, 15, "$ rimz");
            assert_eq!(repeat_none[(rep_footer_x, 15)].fg, accent);
        }
    }

    let claude_brand =
        tui_color(resolve_provider_brand("claude", &config.providers).tone(&palette));
    for no_color in [false, true] {
        let model_buf =
            render_fixture_buffer(fixture("new.picker-model"), FixtureSize::L, no_color);
        let variant_buf = render_fixture_buffer(
            fixture("new.picker-model-variant"),
            FixtureSize::L,
            no_color,
        );
        let unknown_buf = render_fixture_buffer(
            fixture("new.picker-model-unknown"),
            FixtureSize::L,
            no_color,
        );
        let mode_buf = render_fixture_buffer(fixture("new.picker-mode"), FixtureSize::L, no_color);
        let name_inv =
            render_fixture_buffer(fixture("new.agent-name-invalid"), FixtureSize::L, no_color);
        let where_inv =
            render_fixture_buffer(fixture("new.where-name-invalid"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&model_buf);
            assert_all_reset(&variant_buf);
            assert_all_reset(&unknown_buf);
            assert_all_reset(&mode_buf);
            assert_all_reset(&name_inv);
            assert_all_reset(&where_inv);
        } else {
            let neon_y = (0..model_buf.area.height)
                .find(|&row| row_text(&model_buf, row).starts_with("▶✓ neon"))
                .expect("model picker must show selected checked neon");
            let check_x = find_substring_x(&model_buf, neon_y, "✓");
            assert_eq!(model_buf[(check_x, neon_y)].fg, accent);
            assert_eq!(model_buf[(check_x, neon_y)].bg, selection_bg);
            let arrow_x = find_substring_x(&model_buf, neon_y, "→ antigravity");
            assert_eq!(model_buf[(arrow_x, neon_y)].fg, agy_brand);

            let opus_y = (0..model_buf.area.height)
                .find(|&row| {
                    let line = row_text(&model_buf, row);
                    line.contains("opus") && line.contains("profile")
                })
                .expect("model picker must show profile tag on opus");
            let profile_x = find_substring_x(&model_buf, opus_y, "profile");
            assert_eq!(model_buf[(profile_x, opus_y)].fg, muted);

            let form_model_y = (3..model_buf.area.height)
                .find(|&row| row_text(&model_buf, row).contains("› model"))
                .expect("model picker details must mark active form row with ›");
            let marker_x = find_substring_x(&model_buf, form_model_y, "› model");
            assert_eq!(model_buf[(marker_x, form_model_y)].fg, accent);

            let var_y = (0..variant_buf.area.height)
                .find(|&row| row_text(&variant_buf, row).contains("opus[1m]"))
                .expect("variant picker must show opus[1m]");
            let var_arrow_x = find_substring_x(&variant_buf, var_y, "→ claude");
            assert_eq!(variant_buf[(var_arrow_x, var_y)].fg, claude_brand);

            let unk_y = (0..unknown_buf.area.height)
                .find(|&row| row_text(&unknown_buf, row).contains("not in the catalog"))
                .expect("unknown model picker must show not in the catalog");
            let unk_x = find_substring_x(&unknown_buf, unk_y, "not in the catalog");
            assert_eq!(unknown_buf[(unk_x, unk_y)].fg, warn);

            let def_y = (0..mode_buf.area.height)
                .find(|&row| row_text(&mode_buf, row).contains("✓ profile default"))
                .expect("mode picker must show checked profile default");
            let def_check_x = find_substring_x(&mode_buf, def_y, "✓");
            assert_eq!(mode_buf[(def_check_x, def_y)].fg, accent);
            assert_eq!(mode_buf[(def_check_x, def_y)].bg, Color::Reset);

            let yolo_y = (0..mode_buf.area.height)
                .find(|&row| row_text(&mode_buf, row).starts_with("▶  yolo"))
                .expect("mode picker must select yolo");
            let yolo_x = find_substring_x(&mode_buf, yolo_y, "yolo");
            assert_eq!(mode_buf[(yolo_x, yolo_y)].fg, warn);
            let form_yolo_y = (3..mode_buf.area.height)
                .find(|&row| row_text(&mode_buf, row).contains("› mode    yolo"))
                .expect("mode picker details must show yolo on active mode row");
            let form_yolo_x = find_substring_x(&mode_buf, form_yolo_y, "› mode    yolo") + 10;
            assert_eq!(mode_buf[(form_yolo_x, form_yolo_y)].fg, warn);

            let name_notice_x = find_substring_x(&name_inv, 28, "✗");
            assert_eq!(name_inv[(name_notice_x, 28)].fg, alarm);
            let name_footer_x = find_substring_x(&name_inv, 29, "$ rimz");
            assert_eq!(name_inv[(name_footer_x, 29)].fg, muted);

            let where_notice_x = find_substring_x(&where_inv, 28, "✗");
            assert_eq!(where_inv[(where_notice_x, 28)].fg, alarm);
            let where_footer_x = find_substring_x(&where_inv, 29, "$ rimz");
            assert_eq!(where_inv[(where_footer_x, 29)].fg, muted);
        }
    }

    let codex_brand = tui_color(resolve_provider_brand("codex", &config.providers).tone(&palette));
    for no_color in [false, true] {
        let fresh_l = render_fixture_buffer(
            fixture("preview_fresh_mode_warning"),
            FixtureSize::L,
            no_color,
        );
        let fresh_s = render_fixture_buffer(
            fixture("preview_fresh_mode_warning"),
            FixtureSize::S,
            no_color,
        );
        let resolving =
            render_fixture_buffer(fixture("preview_resolving"), FixtureSize::L, no_color);
        let tier_l = render_fixture_buffer(
            fixture("preview_tier_moves_provider"),
            FixtureSize::L,
            no_color,
        );
        let acct_l = render_fixture_buffer(
            fixture("preview_account_logged_out"),
            FixtureSize::L,
            no_color,
        );
        let acct_s = render_fixture_buffer(
            fixture("preview_account_logged_out"),
            FixtureSize::S,
            no_color,
        );
        let refused_l = render_fixture_buffer(fixture("preview_refused"), FixtureSize::L, no_color);
        let refused_s = render_fixture_buffer(fixture("preview_refused"), FixtureSize::S, no_color);
        let error_l = render_fixture_buffer(fixture("preview_error"), FixtureSize::L, no_color);
        let error_s = render_fixture_buffer(fixture("preview_error"), FixtureSize::S, no_color);
        let not_ready =
            render_fixture_buffer(fixture("preview_draft_not_ready"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&fresh_l);
            assert_all_reset(&fresh_s);
            assert_all_reset(&resolving);
            assert_all_reset(&tier_l);
            assert_all_reset(&acct_l);
            assert_all_reset(&acct_s);
            assert_all_reset(&refused_l);
            assert_all_reset(&refused_s);
            assert_all_reset(&error_l);
            assert_all_reset(&error_s);
            assert_all_reset(&not_ready);
        } else {
            let fresh_title_x = find_substring_x(&fresh_l, 3, "codex");
            assert_eq!(fresh_l[(fresh_title_x, 3)].fg, codex_brand);
            let fresh_mode_y = (3..fresh_l.area.height)
                .find(|&row| row_text(&fresh_l, row).contains("auto ⚠"))
                .expect("fresh mode row must show auto ⚠");
            let fresh_mode_warn_x = find_substring_x(&fresh_l, fresh_mode_y, "⚠");
            assert_eq!(fresh_l[(fresh_mode_warn_x, fresh_mode_y)].fg, warn);
            let fresh_mode_mark_x = find_substring_x(&fresh_l, fresh_mode_y, "← auto-approve");
            assert_eq!(fresh_l[(fresh_mode_mark_x, fresh_mode_y)].fg, muted);
            let fresh_warn_y = (3..fresh_l.area.height)
                .find(|&row| row_text(&fresh_l, row).contains("⚠ auto-approve"))
                .expect("fresh warnings block must show ⚠ auto-approve");
            let fresh_warn_x = find_substring_x(&fresh_l, fresh_warn_y, "⚠ auto-approve");
            assert_eq!(fresh_l[(fresh_warn_x, fresh_warn_y)].fg, warn);
            let fresh_strip_x = find_substring_x(&fresh_s, 14, "⚠ auto-approve");
            assert_eq!(fresh_s[(fresh_strip_x, 14)].fg, warn);

            let res_acct_y = (3..resolving.area.height)
                .find(|&row| row_text(&resolving, row).contains("resolving…"))
                .expect("resolving fixture must show resolving…");
            let res_acct_x = find_substring_x(&resolving, res_acct_y, "resolving…");
            assert_eq!(resolving[(res_acct_x, res_acct_y)].fg, faint);
            let res_mode_y = (3..resolving.area.height)
                .find(|&row| row_text(&resolving, row).contains("← auto-approve"))
                .expect("resolving fixture must keep faint mode row");
            let res_mode_x = find_substring_x(&resolving, res_mode_y, "auto ⚠");
            let res_mode_mark_x = find_substring_x(&resolving, res_mode_y, "← auto-approve");
            assert_eq!(resolving[(res_mode_x, res_mode_y)].fg, faint);
            assert_eq!(resolving[(res_mode_mark_x, res_mode_y)].fg, faint);
            let res_warn_y = (3..resolving.area.height)
                .find(|&row| row_text(&resolving, row).contains("⚠ auto-approve"))
                .expect("resolving fixture must keep faint warning");
            let res_warn_x = find_substring_x(&resolving, res_warn_y, "⚠ auto-approve");
            assert_eq!(resolving[(res_warn_x, res_warn_y)].fg, faint);

            let tier_title_x = find_substring_x(&tier_l, 3, "codex");
            assert_eq!(tier_l[(tier_title_x, 3)].fg, codex_brand);
            let tier_model_y = (3..tier_l.area.height)
                .find(|&row| row_text(&tier_l, row).contains("→ codex"))
                .expect("tier fixture must show → codex");
            let tier_arrow_x = find_substring_x(&tier_l, tier_model_y, "→ codex");
            assert_eq!(tier_l[(tier_arrow_x, tier_model_y)].fg, codex_brand);
            let tier_mark_x = find_substring_x(&tier_l, tier_model_y, "tier junior");
            assert_eq!(tier_l[(tier_mark_x, tier_model_y)].fg, muted);
            let tier_mode_y = (3..tier_l.area.height)
                .find(|&row| {
                    let line = row_text(&tier_l, row);
                    line.contains("mode") && line.contains("auto")
                })
                .expect("tier fixture must show mode row");
            let tier_mode_mark_x = find_substring_x(&tier_l, tier_mode_y, "profile");
            assert_eq!(tier_l[(tier_mode_mark_x, tier_mode_y)].fg, muted);
            let tier_fast_y = (3..tier_l.area.height)
                .find(|&row| {
                    let line = row_text(&tier_l, row);
                    line.contains("fast") && line.contains("off")
                })
                .expect("tier fixture must show fast row");
            let tier_fast_mark_x = find_substring_x(&tier_l, tier_fast_y, "default");
            assert_eq!(tier_l[(tier_fast_mark_x, tier_fast_y)].fg, faint);

            let acct_row_y = (3..acct_l.area.height)
                .find(|&row| row_text(&acct_l, row).contains("codex@default ⚠"))
                .expect("logged-out fixture must mark account row");
            let acct_warn_x = find_substring_x(&acct_l, acct_row_y, "⚠");
            assert_eq!(acct_l[(acct_warn_x, acct_row_y)].fg, warn);
            let acct_strip_warn_x = find_substring_x(&acct_s, 14, "⚠ codex@default");
            assert_eq!(acct_s[(acct_strip_warn_x, 14)].fg, warn);
            let acct_strip_extra_x = find_substring_x(&acct_s, 14, "+1");
            assert_eq!(acct_s[(acct_strip_extra_x, 14)].fg, muted);

            let ref_hdr_y = (3..refused_l.area.height)
                .find(|&row| row_text(&refused_l, row).contains("REFUSED"))
                .expect("preview_refused@100x30 must render REFUSED header");
            let ref_hdr_x = find_substring_x(&refused_l, ref_hdr_y, "REFUSED");
            assert_eq!(refused_l[(ref_hdr_x, ref_hdr_y)].fg, alarm);
            assert!(
                refused_l[(ref_hdr_x, ref_hdr_y)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            let ref_eff_y = (3..refused_l.area.height)
                .find(|&row| {
                    let line = row_text(&refused_l, row);
                    line.contains("effort") && line.contains("high")
                })
                .expect("preview_refused@100x30 must show faint row effort");
            let ref_eff_x = find_substring_x(&refused_l, ref_eff_y, "high");
            assert_eq!(refused_l[(ref_eff_x, ref_eff_y)].fg, faint);

            let ref_notice_x = find_substring_x(&refused_s, 14, "✗");
            assert_eq!(refused_s[(ref_notice_x, 14)].fg, alarm);
            let ref_footer_x = find_substring_x(&refused_s, 15, "$ rimz");
            assert_eq!(refused_s[(ref_footer_x, 15)].fg, muted);

            let err_eff_y = (3..error_l.area.height)
                .find(|&row| {
                    let line = row_text(&error_l, row);
                    line.contains("effort") && line.contains("high")
                })
                .expect("preview_error@100x30 must show faint row effort");
            let err_eff_x = find_substring_x(&error_l, err_eff_y, "high");
            assert_eq!(error_l[(err_eff_x, err_eff_y)].fg, faint);

            let err_notice_x = find_substring_x(&error_l, 28, "⚠");
            assert_eq!(error_l[(err_notice_x, 28)].fg, warn);
            let err_tail_l = find_substring_x(&error_l, 28, "· ⏎ still launches");
            assert_eq!(error_l[(err_tail_l, 28)].fg, warn);
            let err_hdr_y = (3..error_l.area.height)
                .find(|&row| row_text(&error_l, row).contains("PREVIEW FAILED"))
                .expect("preview_error@100x30 must render PREVIEW FAILED header");
            let err_hdr_x = find_substring_x(&error_l, err_hdr_y, "PREVIEW FAILED");
            assert_eq!(error_l[(err_hdr_x, err_hdr_y)].fg, warn);
            assert!(
                error_l[(err_hdr_x, err_hdr_y)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            let err_footer_x = find_substring_x(&error_l, 29, "$ rimz");
            assert_eq!(error_l[(err_footer_x, 29)].fg, accent);
            let err_tail_s = find_substring_x(&error_s, 14, "· ⏎ still launches");
            assert_eq!(error_s[(err_tail_s, 14)].fg, warn);

            let nr_acct_y = (3..not_ready.area.height)
                .find(|&row| row_text(&not_ready, row).contains("account —"))
                .expect("draft-not-ready fixture must show faint account —");
            let nr_dash_x = find_substring_x(&not_ready, nr_acct_y, "—");
            assert_eq!(not_ready[(nr_dash_x, nr_acct_y)].fg, faint);
            let nr_model_y = (3..not_ready.area.height)
                .find(|&row| {
                    let line = row_text(&not_ready, row);
                    line.contains("model") && line.contains("neon")
                })
                .expect("draft-not-ready fixture must show faint model row");
            let nr_model_x = find_substring_x(&not_ready, nr_model_y, "neon");
            assert_eq!(not_ready[(nr_model_x, nr_model_y)].fg, faint);
        }
    }

    let claude_brand =
        tui_color(resolve_provider_brand("claude", &config.providers).tone(&palette));
    for no_color in [false, true] {
        let checking_s = render_fixture_buffer(fixture("enter_checking"), FixtureSize::S, no_color);
        let new_warn_l =
            render_fixture_buffer(fixture("enter_new_warning"), FixtureSize::L, no_color);
        let new_warn_s =
            render_fixture_buffer(fixture("enter_new_warning"), FixtureSize::S, no_color);
        let plan_l = render_fixture_buffer(fixture("plan_view"), FixtureSize::L, no_color);
        let plan_s = render_fixture_buffer(fixture("plan_view"), FixtureSize::S, no_color);
        let plan_loading =
            render_fixture_buffer(fixture("plan_view_loading"), FixtureSize::L, no_color);
        let plan_error =
            render_fixture_buffer(fixture("plan_view_error"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&checking_s);
            assert_all_reset(&new_warn_l);
            assert_all_reset(&new_warn_s);
            assert_all_reset(&plan_l);
            assert_all_reset(&plan_s);
            assert_all_reset(&plan_loading);
            assert_all_reset(&plan_error);
        } else {
            assert!(!row_text(&checking_s, 1).contains('█'));
            assert_eq!(checking_s[(1, 15)].fg, accent);
            let chk_warn_x = find_substring_x(&checking_s, 14, "⚠");
            assert_eq!(checking_s[(chk_warn_x, 14)].fg, warn);

            let nw_notice_l = find_substring_x(&new_warn_l, 28, "⚠ new since you looked:");
            assert_eq!(new_warn_l[(nw_notice_l, 28)].fg, warn);
            let nw_footer_l = find_substring_x(&new_warn_l, 29, "$ rimz");
            assert_eq!(new_warn_l[(nw_footer_l, 29)].fg, accent);
            let nw_brand_x = find_substring_x(&new_warn_l, 3, "claude");
            assert_eq!(new_warn_l[(nw_brand_x, 3)].fg, claude_brand);
            let nw_notice_s = find_substring_x(&new_warn_s, 14, "⚠ new since you looked:");
            assert_eq!(new_warn_s[(nw_notice_s, 14)].fg, warn);
            let nw_footer_s = find_substring_x(&new_warn_s, 15, "$ rimz");
            assert_eq!(new_warn_s[(nw_footer_s, 15)].fg, accent);

            let plan_hdr_x = find_substring_x(&plan_l, 3, "PLAN");
            assert!(plan_l[(plan_hdr_x, 3)].modifier.contains(Modifier::BOLD));
            assert_eq!(plan_l[(plan_hdr_x, 3)].fg, muted);
            let harness_y = (3..plan_l.area.height)
                .find(|&row| row_text(&plan_l, row).contains("harness"))
                .expect("plan_view must render harness row");
            let harness_x = find_substring_x(&plan_l, harness_y, "codex");
            assert_eq!(plan_l[(harness_x, harness_y)].fg, codex_brand);
            let plan_warn_y = (3..plan_l.area.height)
                .find(|&row| row_text(&plan_l, row).contains("⚠ "))
                .expect("plan_view must render warning line");
            let plan_warn_x = find_substring_x(&plan_l, plan_warn_y, "⚠");
            assert_eq!(plan_l[(plan_warn_x, plan_warn_y)].fg, warn);
            let plan_footer_x = find_substring_x(&plan_l, 29, "$ rimz agents launch");
            assert_eq!(plan_l[(plan_footer_x, 29)].fg, accent);
            let plan_scroll_y = (2..plan_s.area.height)
                .find(|&row| row_text(&plan_s, row).contains('↓'))
                .expect("plan_view@60x16 must render ↓ scroll gutter");
            let plan_scroll_x = find_substring_x(&plan_s, plan_scroll_y, "↓");
            assert_eq!(plan_s[(plan_scroll_x, plan_scroll_y)].fg, muted);

            assert_eq!(plan_loading[(1, 3)].fg, accent);
            let plan_loading_footer_x = find_substring_x(&plan_loading, 29, "$ rimz agents launch");
            assert_eq!(plan_loading[(plan_loading_footer_x, 29)].fg, muted);

            let plan_err_x = find_substring_x(&plan_error, 3, "✗ explain failed:");
            assert_eq!(plan_error[(plan_err_x, 3)].fg, alarm);
            let plan_err_footer_x = find_substring_x(&plan_error, 29, "$ rimz agents launch");
            assert_eq!(plan_error[(plan_err_footer_x, 29)].fg, accent);
        }
    }

    for no_color in [false, true] {
        let ed_empty = render_fixture_buffer(fixture("editor_empty"), FixtureSize::L, no_color);
        let ed_hist =
            render_fixture_buffer(fixture("editor_history_list"), FixtureSize::L, no_color);
        let ed_paste =
            render_fixture_buffer(fixture("editor_paste_into_query"), FixtureSize::S, no_color);
        let ed_back = render_fixture_buffer(
            fixture("editor_back_from_external"),
            FixtureSize::S,
            no_color,
        );
        let ed_fail =
            render_fixture_buffer(fixture("editor_external_failed"), FixtureSize::S, no_color);
        let ed_cap = render_fixture_buffer(fixture("editor_over_cap"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&ed_empty);
            assert_all_reset(&ed_hist);
            assert_all_reset(&ed_paste);
            assert_all_reset(&ed_back);
            assert_all_reset(&ed_fail);
            assert_all_reset(&ed_cap);
        } else {
            let prompt_hdr_x = find_substring_x(&ed_empty, 3, "PROMPT");
            assert!(
                ed_empty[(prompt_hdr_x, 3)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(ed_empty[(prompt_hdr_x, 3)].fg, muted);
            let hint_y = (3..ed_empty.area.height)
                .find(|&row| row_text(&ed_empty, row).contains("Type the task for"))
                .expect("editor_empty must render muted empty hint");
            let hint_x = find_substring_x(&ed_empty, hint_y, "Type the task for");
            assert_eq!(ed_empty[(hint_x, hint_y)].fg, muted);
            let ed_footer_x = find_substring_x(&ed_empty, 29, "$ rimz");
            assert_eq!(ed_empty[(ed_footer_x, 29)].fg, accent);

            let hist_hdr_x = find_substring_x(&ed_hist, 3, "PROMPT HISTORY");
            assert!(ed_hist[(hist_hdr_x, 3)].modifier.contains(Modifier::BOLD));
            assert_eq!(ed_hist[(hist_hdr_x, 3)].fg, muted);
            assert_eq!(ed_hist[(0, 4)].symbol(), "▶");
            assert_eq!(ed_hist[(0, 4)].fg, selection);
            assert_eq!(ed_hist[(0, 4)].bg, selection_bg);
            assert_eq!(ed_hist[(0, 5)].bg, Color::Reset);

            let paste_x = find_substring_x(&ed_paste, 14, "pasted 9 lines into the prompt");
            assert_eq!(ed_paste[(paste_x, 14)].fg, muted);

            let back_x = find_substring_x(&ed_back, 14, "prompt from nvim: 5 lines");
            assert_eq!(ed_back[(back_x, 14)].fg, muted);

            let fail_x = find_substring_x(&ed_fail, 14, "⚠");
            assert_eq!(ed_fail[(fail_x, 14)].fg, warn);

            let cap_notice_x = find_substring_x(&ed_cap, 28, "✗");
            assert_eq!(ed_cap[(cap_notice_x, 28)].fg, alarm);
            let cap_footer_x = find_substring_x(&ed_cap, 29, "$ rimz");
            assert_eq!(ed_cap[(cap_footer_x, 29)].fg, muted);
            let cap_row_y = (3..ed_cap.area.height)
                .find(|&row| row_text(&ed_cap, row).contains("125 KB ✗"))
                .expect("editor_over_cap must mark prompt row over limit");
            let cap_mark_x = find_substring_x(&ed_cap, cap_row_y, "✗");
            assert_eq!(ed_cap[(cap_mark_x, cap_row_y)].fg, alarm);
        }
    }

    for no_color in [false, true] {
        let new_here = render_fixture_buffer(fixture("actions_new_here"), FixtureSize::L, no_color);
        let cont = render_fixture_buffer(fixture("actions_continue"), FixtureSize::L, no_color);
        let cont_fresh_l =
            render_fixture_buffer(fixture("actions_continue_fresh"), FixtureSize::L, no_color);
        let cont_fresh_s =
            render_fixture_buffer(fixture("actions_continue_fresh"), FixtureSize::S, no_color);
        let all_live =
            render_fixture_buffer(fixture("actions_all_live_muted"), FixtureSize::L, no_color);
        let not_wt = render_fixture_buffer(
            fixture("actions_lane_not_worktree"),
            FixtureSize::L,
            no_color,
        );
        let restart_l = render_fixture_buffer(fixture("actions.restart"), FixtureSize::L, no_color);
        let restart_s = render_fixture_buffer(fixture("actions.restart"), FixtureSize::S, no_color);
        let stop_l = render_fixture_buffer(fixture("actions.stop"), FixtureSize::L, no_color);
        let stop_nr = render_fixture_buffer(
            fixture("actions.stop-not-resumable"),
            FixtureSize::S,
            no_color,
        );
        let proc_s = render_fixture_buffer(fixture("actions.process"), FixtureSize::S, no_color);
        let rowless_s = render_fixture_buffer(fixture("actions.rowless"), FixtureSize::S, no_color);
        if no_color {
            assert_all_reset(&new_here);
            assert_all_reset(&cont);
            assert_all_reset(&cont_fresh_l);
            assert_all_reset(&cont_fresh_s);
            assert_all_reset(&all_live);
            assert_all_reset(&not_wt);
            assert_all_reset(&restart_l);
            assert_all_reset(&restart_s);
            assert_all_reset(&stop_l);
            assert_all_reset(&stop_nr);
            assert_all_reset(&proc_s);
            assert_all_reset(&rowless_s);
        } else {
            let hdr_x = find_substring_x(&new_here, 3, "ACTIONS for @coder");
            assert!(new_here[(hdr_x, 3)].modifier.contains(Modifier::BOLD));
            assert_eq!(new_here[(hdr_x, 3)].fg, muted);
            let new_row_x = find_substring_x(&new_here, 5, "New agent here");
            assert_eq!(new_here[(0, 5)].symbol(), "▶");
            assert_eq!(new_here[(new_row_x, 5)].fg, selection);
            assert_eq!(new_here[(new_row_x, 5)].bg, selection_bg);
            let new_footer_x = find_substring_x(&new_here, 29, "opens New in palette-seams");
            assert_eq!(new_here[(new_footer_x, 29)].fg, muted);

            let cont_footer_x = find_substring_x(
                &cont,
                29,
                "$ rimz agents forge.scout --continue -w palette-seams",
            );
            assert_eq!(cont[(cont_footer_x, 29)].fg, accent);
            let cont_more_x = find_substring_x(&cont, 29, "+1 more");
            assert_eq!(cont[(cont_more_x, 29)].fg, muted);

            for (cont_fresh, notice_y, footer_y) in
                [(&cont_fresh_l, 28, 29), (&cont_fresh_s, 14, 15)]
            {
                let fresh_notice_x = find_substring_x(cont_fresh, notice_y, "⚠");
                assert_eq!(cont_fresh[(fresh_notice_x, notice_y)].fg, warn);
                let fresh_hdr_y = (2..cont_fresh.area.height)
                    .find(|&row| row_text(cont_fresh, row).contains("STARTED FRESH"))
                    .expect("actions_continue_fresh must render STARTED FRESH header");
                let fresh_hdr_x = find_substring_x(cont_fresh, fresh_hdr_y, "STARTED FRESH");
                assert!(
                    cont_fresh[(fresh_hdr_x, fresh_hdr_y)]
                        .modifier
                        .contains(Modifier::BOLD)
                );
                assert_eq!(cont_fresh[(fresh_hdr_x, fresh_hdr_y)].fg, warn);
                let fresh_team_x = find_substring_x(cont_fresh, fresh_hdr_y, "forge#palette-seams");
                assert_eq!(cont_fresh[(fresh_team_x, fresh_hdr_y)].fg, muted);
                assert_eq!(cont_fresh[(0, fresh_hdr_y + 1)].symbol(), "▶");
                let fresh_warn_x = find_substring_x(cont_fresh, fresh_hdr_y + 1, "⚠");
                assert_eq!(cont_fresh[(fresh_warn_x, fresh_hdr_y + 1)].fg, warn);
                assert_eq!(cont_fresh[(fresh_warn_x, fresh_hdr_y + 1)].bg, selection_bg);
                let fresh_footer_x =
                    find_substring_x(cont_fresh, footer_y, "$ rimz pane focus tmux:%2");
                assert_eq!(cont_fresh[(fresh_footer_x, footer_y)].fg, accent);
            }

            let all_live_x = find_substring_x(&all_live, 6, "Continue forge#palette-seams");
            assert_eq!(all_live[(all_live_x, 6)].fg, muted);
            assert_eq!(all_live[(all_live_x, 6)].bg, selection_bg);
            let all_live_notice = find_substring_x(&all_live, 28, "✗");
            assert_eq!(all_live[(all_live_notice, 28)].fg, alarm);
            let all_live_footer = find_substring_x(&all_live, 29, "nothing to run");
            assert_eq!(all_live[(all_live_footer, 29)].fg, muted);

            let not_wt_x = find_substring_x(&not_wt, 6, "Continue forge#forge");
            assert_eq!(not_wt[(not_wt_x, 6)].fg, muted);
            assert_eq!(not_wt[(not_wt_x, 6)].bg, selection_bg);
            let not_wt_notice = find_substring_x(&not_wt, 28, "✗");
            assert_eq!(not_wt[(not_wt_notice, 28)].fg, alarm);
            let not_wt_footer = find_substring_x(&not_wt, 29, "nothing to run");
            assert_eq!(not_wt[(not_wt_footer, 29)].fg, muted);

            let restart_x = find_substring_x(&restart_l, 9, "Restart");
            assert_eq!(restart_l[(0, 9)].symbol(), "▶");
            assert_eq!(restart_l[(restart_x, 9)].fg, selection);
            assert_eq!(restart_l[(restart_x, 9)].bg, selection_bg);
            let restart_footer_x = find_substring_x(&restart_l, 29, "$ rimz agents restart");
            assert_eq!(restart_l[(restart_footer_x, 29)].fg, accent);
            let restart_strip_x = find_substring_x(&restart_s, 14, "! failed 9m");
            assert_eq!(restart_s[(restart_strip_x, 14)].fg, muted);

            let stop_x = find_substring_x(&stop_l, 10, "Stop");
            assert_eq!(stop_l[(0, 10)].symbol(), "▶");
            assert_eq!(stop_l[(stop_x, 10)].fg, selection);
            assert_eq!(stop_l[(stop_x, 10)].bg, selection_bg);
            let stop_footer_x = find_substring_x(&stop_l, 29, "$ rimz agents stop");
            assert_eq!(stop_l[(stop_footer_x, 29)].fg, accent);

            let nr_warn_x = find_substring_x(&stop_nr, 14, "⚠ no saved conversation");
            assert_eq!(stop_nr[(nr_warn_x, 14)].fg, warn);

            let proc_hdr_x = find_substring_x(&proc_s, 2, "ACTIONS for sh · process");
            assert_eq!(proc_s[(proc_hdr_x, 2)].fg, muted);
            let proc_strip_x = find_substring_x(&proc_s, 14, "process · #main · idle");
            assert_eq!(proc_s[(proc_strip_x, 14)].fg, muted);

            let rowless_hdr_x = find_substring_x(&rowless_s, 2, "ACTIONS for #compact-strand");
            assert_eq!(rowless_s[(rowless_hdr_x, 2)].fg, muted);
        }
    }

    for no_color in [false, true] {
        let team_row_l = render_fixture_buffer(fixture("team_row"), FixtureSize::L, no_color);
        let team_row_s = render_fixture_buffer(fixture("team_row"), FixtureSize::S, no_color);
        let team_form_l = render_fixture_buffer(fixture("team_form"), FixtureSize::L, no_color);
        let team_form_s = render_fixture_buffer(fixture("team_form"), FixtureSize::S, no_color);
        let team_where =
            render_fixture_buffer(fixture("team_where_picker"), FixtureSize::L, no_color);
        let team_where_s =
            render_fixture_buffer(fixture("team_where_picker"), FixtureSize::S, no_color);
        let team_partly_l =
            render_fixture_buffer(fixture("team_form_partly_live"), FixtureSize::L, no_color);
        let team_partly_p = render_fixture_buffer(
            fixture("team_form_partly_live"),
            FixtureSize::Popup,
            no_color,
        );
        let team_partly_s =
            render_fixture_buffer(fixture("team_form_partly_live"), FixtureSize::S, no_color);
        let team_partly_prompt = render_fixture_buffer(
            fixture("team_form_partly_live_prompt"),
            FixtureSize::L,
            no_color,
        );
        let team_partly_prompt_p = render_fixture_buffer(
            fixture("team_form_partly_live_prompt"),
            FixtureSize::Popup,
            no_color,
        );
        let team_mixed_l = render_fixture_buffer(
            fixture("team_form_mixed_partly_live"),
            FixtureSize::L,
            no_color,
        );
        let team_mixed_s = render_fixture_buffer(
            fixture("team_form_mixed_partly_live"),
            FixtureSize::S,
            no_color,
        );
        let team_flag =
            render_fixture_buffer(fixture("team_per_agent_flag"), FixtureSize::S, no_color);
        let team_plan = render_fixture_buffer(fixture("plan_view_team"), FixtureSize::L, no_color);
        let team_plan_partly = render_fixture_buffer(
            fixture("plan_view_team_partly_live"),
            FixtureSize::L,
            no_color,
        );
        if no_color {
            assert_all_reset(&team_row_l);
            assert_all_reset(&team_row_s);
            assert_all_reset(&team_form_l);
            assert_all_reset(&team_form_s);
            assert_all_reset(&team_where);
            assert_all_reset(&team_where_s);
            assert_all_reset(&team_partly_l);
            assert_all_reset(&team_partly_p);
            assert_all_reset(&team_partly_s);
            assert_all_reset(&team_partly_prompt);
            assert_all_reset(&team_partly_prompt_p);
            assert_all_reset(&team_mixed_l);
            assert_all_reset(&team_mixed_s);
            assert_all_reset(&team_flag);
            assert_all_reset(&team_plan);
            assert_all_reset(&team_plan_partly);
        } else {
            let teams_hdr_x = find_substring_x(&team_row_l, 3, "TEAMS");
            assert!(
                team_row_l[(teams_hdr_x, 3)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(team_row_l[(teams_hdr_x, 3)].fg, muted);
            let scout_match_x = find_substring_x(&team_row_l, 4, "scout");
            assert!(
                team_row_l[(scout_match_x, 4)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(team_row_l[(scout_match_x, 4)].fg, accent);
            let live_x = find_substring_x(&team_row_l, 4, "5 live");
            assert_eq!(team_row_l[(live_x, 4)].fg, muted);
            let row_s_footer_x = find_substring_x(&team_row_s, 15, "$ rimz teams launch forge");
            assert_eq!(team_row_s[(row_s_footer_x, 15)].fg, accent);

            let star_y = (3..team_form_l.area.height)
                .find(|&row| row_text(&team_form_l, row).contains("coder ★"))
                .expect("team_form@100x30 must render leader star");
            let star_x = find_substring_x(&team_form_l, star_y, "★");
            assert_eq!(team_form_l[(star_x, star_y)].fg, accent);
            let pin_y = (3..team_form_l.area.height)
                .find(|&row| row_text(&team_form_l, row).contains("claude@hooloovoo"))
                .expect("team_form@100x30 must render resolved account");
            let pin_x = find_substring_x(&team_form_l, pin_y, "room pin");
            assert_eq!(team_form_l[(pin_x, pin_y)].fg, muted);
            let form_footer_x = find_substring_x(&team_form_l, 29, "$ rimz teams launch forge");
            assert_eq!(team_form_l[(form_footer_x, 29)].fg, accent);
            let form_s_strip_x = find_substring_x(&team_form_s, 14, "⇥ 3 seats");
            assert_eq!(team_form_s[(form_s_strip_x, 14)].fg, muted);

            let runs_hdr_y = (3..team_where.area.height)
                .find(|&row| row_text(&team_where, row).contains("FORGE RUNS HERE"))
                .expect("team_where_picker must show FORGE RUNS HERE");
            let runs_hdr_x = find_substring_x(&team_where, runs_hdr_y, "FORGE RUNS HERE");
            assert!(
                team_where[(runs_hdr_x, runs_hdr_y)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(team_where[(runs_hdr_x, runs_hdr_y)].fg, muted);
            let cont_y = runs_hdr_y + 1;
            let cont_x = find_substring_x(&team_where, cont_y, "live · focuses it");
            assert_eq!(team_where[(cont_x, cont_y)].fg, muted);
            let partial_y = runs_hdr_y + 2;
            let partial_x =
                find_substring_x(&team_where, partial_y, "2 of 3 live · starts reviewer");
            assert_eq!(team_where[(partial_x, partial_y)].fg, muted);
            let two_missing_y = runs_hdr_y + 3;
            let two_missing_x =
                find_substring_x(&team_where, two_missing_y, "1 of 3 live · starts 2 seats");
            assert_eq!(team_where[(two_missing_x, two_missing_y)].fg, muted);
            let where_s_strip_x = find_substring_x(
                &team_where_s,
                14,
                "⇥ starts reviewer · [palette-launch, 2 of 3 live]",
            );
            assert_eq!(team_where_s[(where_s_strip_x, 14)].fg, muted);

            let partly_live_y = (3..team_partly_l.area.height)
                .find(|&row| row_text(&team_partly_l, row).contains("coder ★   live"))
                .expect("team_form_partly_live must show live leader seat");
            let partly_live_x = find_substring_x(&team_partly_l, partly_live_y, "live");
            assert_eq!(team_partly_l[(partly_live_x, partly_live_y)].fg, muted);
            let partly_starts_y = (3..team_partly_l.area.height)
                .find(|&row| {
                    row_text(&team_partly_l, row).contains("reviewer  opus · high  starts")
                })
                .expect("team_form_partly_live must tag missing seat starts");
            let partly_starts_x = find_substring_x(&team_partly_l, partly_starts_y, "starts");
            assert_eq!(team_partly_l[(partly_starts_x, partly_starts_y)].fg, muted);
            let partly_note_y = (3..team_partly_l.area.height)
                .find(|&row| {
                    row_text(&team_partly_l, row).contains("reviewer starts with a fresh session")
                })
                .expect("team_form_partly_live must render fresh-session details note");
            let partly_note_x = find_substring_x(&team_partly_l, partly_note_y, "reviewer starts");
            assert_eq!(team_partly_l[(partly_note_x, partly_note_y)].fg, muted);
            let partly_s_strip_x = find_substring_x(
                &team_partly_s,
                14,
                "⇥ starts reviewer · palette-launch, 2 of 3 live",
            );
            assert_eq!(team_partly_s[(partly_s_strip_x, 14)].fg, muted);
            let prompt_starts_y = (3..team_partly_prompt.area.height)
                .find(|&row| {
                    row_text(&team_partly_prompt, row).contains("reviewer  opus · high  starts")
                })
                .expect("team_form_partly_live_prompt must tag missing seat starts");
            let prompt_starts_x = find_substring_x(&team_partly_prompt, prompt_starts_y, "starts");
            assert_eq!(
                team_partly_prompt[(prompt_starts_x, prompt_starts_y)].fg,
                muted
            );
            for (label, popup_buf) in [
                ("team_form_partly_live@98x22", &team_partly_p),
                ("team_form_partly_live_prompt@98x22", &team_partly_prompt_p),
            ] {
                let starts_y = (3..popup_buf.area.height)
                    .find(|&row| {
                        let line = row_text(popup_buf, row);
                        line.contains("reviewer") && line.trim_end().ends_with("  starts")
                    })
                    .unwrap_or_else(|| panic!("{label} must keep starts tag visible"));
                let starts_x = find_substring_x(popup_buf, starts_y, "starts");
                assert_eq!(popup_buf[(starts_x, starts_y)].fg, muted);
            }
            let mixed_live_y = (3..team_mixed_l.area.height)
                .find(|&row| row_text(&team_mixed_l, row).contains("coder ★  live"))
                .expect("team_form_mixed_partly_live must show live leader coder");
            let mixed_live_x = find_substring_x(&team_mixed_l, mixed_live_y, "live");
            assert_eq!(team_mixed_l[(mixed_live_x, mixed_live_y)].fg, muted);
            let mixed_starts_rows: Vec<u16> = (3..team_mixed_l.area.height)
                .filter(|&row| {
                    let line = row_text(&team_mixed_l, row);
                    line.contains("worker") && line.trim_end().ends_with("  starts")
                })
                .collect();
            assert_eq!(
                mixed_starts_rows.len(),
                2,
                "team_form_mixed_partly_live must tag both missing worker seats starts:\n{}",
                buffer_text(&team_mixed_l)
            );
            for y in mixed_starts_rows {
                let x = find_substring_x(&team_mixed_l, y, "starts");
                assert_eq!(team_mixed_l[(x, y)].fg, muted);
            }
            let mixed_s_strip_x = find_substring_x(
                &team_mixed_s,
                14,
                "⇥ starts 2 seats · palette-launch, 1 of 3 live",
            );
            assert_eq!(team_mixed_s[(mixed_s_strip_x, 14)].fg, muted);

            let flag_notice_x = find_substring_x(&team_flag, 14, "✗");
            assert_eq!(team_flag[(flag_notice_x, 14)].fg, alarm);
            let flag_footer_x = find_substring_x(&team_flag, 15, "$ rimz teams launch forge");
            assert_eq!(team_flag[(flag_footer_x, 15)].fg, muted);

            let tplan_hdr_x = find_substring_x(&team_plan, 3, "PLAN");
            assert!(
                team_plan[(tplan_hdr_x, 3)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(team_plan[(tplan_hdr_x, 3)].fg, muted);
            let tplan_star_y = (3..team_plan.area.height)
                .find(|&row| row_text(&team_plan, row).contains("@coder ★"))
                .expect("plan_view_team must render @coder ★");
            let tplan_star_x = find_substring_x(&team_plan, tplan_star_y, "★");
            assert_eq!(team_plan[(tplan_star_x, tplan_star_y)].fg, accent);
            let tplan_footer_x = find_substring_x(&team_plan, 29, "$ rimz teams launch forge");
            assert_eq!(team_plan[(tplan_footer_x, 29)].fg, accent);

            let pplan_hdr_x = find_substring_x(&team_plan_partly, 3, "PLAN");
            assert!(
                team_plan_partly[(pplan_hdr_x, 3)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(team_plan_partly[(pplan_hdr_x, 3)].fg, muted);
            assert!(
                row_text(&team_plan_partly, 3).contains("forge · starts reviewer, 2 seats live"),
                "plan_view_team_partly_live heading mismatch: {}",
                row_text(&team_plan_partly, 3)
            );
            let pplan_text = buffer_text(&team_plan_partly);
            assert!(
                pplan_text.contains("@reviewer  forge.reviewer")
                    && !pplan_text.contains("@coder")
                    && !pplan_text.contains("@scout"),
                "plan_view_team_partly_live must list only starting seats:\n{pplan_text}"
            );
            let pplan_footer_x = find_substring_x(
                &team_plan_partly,
                29,
                "$ rimz teams launch forge -w palette-launch",
            );
            assert_eq!(team_plan_partly[(pplan_footer_x, 29)].fg, accent);
        }
    }

    let body = tui_color(palette.body);
    let good = tui_color(palette.good);
    let cool = tui_color(palette.cool);
    let clay = tui_color(palette.identity(Identity::Claude));
    let ci_pass_fg = tui_color(WorktreeCi::Passing.tone(&palette));
    let pr_conflict_fg = tui_color(WorktreeMarker::PrConflict.tone(&palette));

    for no_color in [false, true] {
        let inbox = render_fixture_buffer(fixture("agents.inbox"), FixtureSize::L, no_color);
        let stuck =
            render_fixture_buffer(fixture("agents.process-stuck"), FixtureSize::S, no_color);
        let rowless = render_fixture_buffer(fixture("agents.rowless"), FixtureSize::L, no_color);
        let scope = render_fixture_buffer(fixture("agents.scope-all"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&inbox);
            assert_all_reset(&stuck);
            assert_all_reset(&rowless);
            assert_all_reset(&scope);
        }

        let left_row = |buf: &Buffer, needle: &str| {
            (3..buf.area.height)
                .find(|&y| {
                    let line = row_text(buf, y);
                    line.split('│')
                        .next()
                        .is_some_and(|left| left.contains(needle))
                })
                .unwrap_or_else(|| panic!("missing {needle:?} in list"))
        };

        let needs_y = left_row(&inbox, "NEEDS YOU");
        let tidy_y = left_row(&inbox, "@tidy-valley");
        let level_y = left_row(&inbox, "@level-kernel");
        let witty_y = left_row(&inbox, "@witty-lens");
        let sure_y = left_row(&inbox, "@sure-vista");
        let kind_y = left_row(&inbox, "@kind-cloud");
        let ux_y = left_row(&inbox, "@ux-palette-r4");
        let open_y = left_row(&inbox, "@open-river");
        let sleep_y = left_row(&inbox, "@stable-module");
        let engine_y = left_row(&inbox, "engine-dedup");
        let main_y = left_row(&inbox, "⑂ main");
        let compact_y = left_row(&inbox, "compact-strand");

        let level_hx = find_substring_x(&inbox, level_y, "@level-kernel");
        assert!(inbox[(level_hx, level_y)].modifier.contains(Modifier::BOLD));
        let ux_hx = find_substring_x(&inbox, ux_y, "@ux-palette-r4");
        assert!(!inbox[(ux_hx, ux_y)].modifier.contains(Modifier::BOLD));

        let stuck_y = (2..stuck.area.height)
            .find(|&y| row_text(&stuck, y).contains("! sh"))
            .expect("stuck process row");
        assert!(stuck[(1, stuck_y)].modifier.contains(Modifier::BOLD));

        if !no_color {
            let needs_x = find_substring_x(&inbox, needs_y, "NEEDS YOU");
            assert!(inbox[(needs_x, needs_y)].modifier.contains(Modifier::BOLD));
            assert_eq!(inbox[(needs_x, needs_y)].fg, muted);
            let count_x = find_substring_x(&inbox, needs_y, " 3 ");
            assert_eq!(inbox[(count_x + 1, needs_y)].fg, faint);

            assert_eq!(inbox[(1, tidy_y)].fg, warn);
            assert_eq!(inbox[(1, tidy_y)].bg, selection_bg);
            assert_eq!(inbox[(1, level_y)].fg, warn);
            assert_eq!(inbox[(1, witty_y)].fg, alarm);
            assert_eq!(inbox[(1, sure_y)].fg, good);
            assert_eq!(inbox[(1, kind_y)].fg, cool);
            assert_eq!(inbox[(1, ux_y)].fg, clay);
            assert_eq!(inbox[(1, open_y)].fg, body);
            assert_eq!(inbox[(1, sleep_y)].fg, cool);

            let fallback_x = find_substring_x(&inbox, tidy_y, "~11m");
            assert_eq!(inbox[(fallback_x, tidy_y)].fg, muted);
            let observed_x = find_substring_x(&inbox, level_y, "4m");
            assert_eq!(inbox[(observed_x, level_y)].fg, body);

            let above_x = find_substring_x(&inbox, engine_y, "1 above");
            assert_eq!(inbox[(above_x, engine_y)].fg, faint);
            let ci_x = find_substring_x(&inbox, main_y, "✓");
            assert_eq!(inbox[(ci_x, main_y)].fg, ci_pass_fg);
            let conflict_x = find_substring_x(&inbox, compact_y, "↯ conflict");
            assert_eq!(inbox[(conflict_x, compact_y)].fg, pr_conflict_fg);

            assert_eq!(stuck[(1, stuck_y)].fg, alarm);
            let clock_note_y = (3..inbox.area.height)
                .find(|&y| row_text(&inbox, y).contains("~ counts from its last"))
                .expect("fallback clock note row");
            let clock_note_x = find_substring_x(&inbox, clock_note_y, "~ counts from its last");
            assert_eq!(inbox[(clock_note_x, clock_note_y)].fg, muted);
            let rowless_footer_x = find_substring_x(&rowless, 29, "opens New in compact-strand");
            assert_eq!(rowless[(rowless_footer_x, 29)].fg, muted);
            let sigil_x = find_substring_x(&scope, 1, "#");
            assert_eq!(scope[(sigil_x, 1)].fg, accent);
        }
    }

    for no_color in [false, true] {
        let out_done = render_fixture_buffer(fixture("output.done"), FixtureSize::L, no_color);
        let out_nowrap = render_fixture_buffer(fixture("output.nowrap"), FixtureSize::L, no_color);
        let out_find = render_fixture_buffer(fixture("output.find"), FixtureSize::L, no_color);
        let out_running =
            render_fixture_buffer(fixture("output.running"), FixtureSize::S, no_color);
        let out_failed = render_fixture_buffer(fixture("output.failed"), FixtureSize::S, no_color);
        let out_canceled = render_fixture_buffer(
            fixture("commands.output-canceled"),
            FixtureSize::S,
            no_color,
        );
        let out_start_failed =
            render_fixture_buffer(fixture("output.start-failed"), FixtureSize::S, no_color);
        let out_empty = render_fixture_buffer(fixture("output.empty"), FixtureSize::S, no_color);
        let act_running =
            render_fixture_buffer(fixture("commands.act-running"), FixtureSize::S, no_color);

        if no_color {
            assert_all_reset(&out_done);
            assert_all_reset(&out_nowrap);
            assert_all_reset(&out_find);
            assert_all_reset(&out_running);
            assert_all_reset(&out_failed);
            assert_all_reset(&out_canceled);
            assert_all_reset(&out_start_failed);
            assert_all_reset(&out_empty);
            assert_all_reset(&act_running);
        } else {
            let check_x = find_substring_x(&out_done, 1, "✓");
            assert_eq!(out_done[(check_x, 1)].fg, accent);
            let exit0_x = find_substring_x(&out_done, 1, "exit 0");
            assert_eq!(out_done[(exit0_x, 1)].fg, muted);
            let wrap_y = (3..out_done.area.height)
                .find(|&y| out_done[(0, y)].symbol() == "↪")
                .expect("output.done must show wrapped continuation glyph");
            assert_eq!(out_done[(0, wrap_y)].fg, faint);

            let cut_y = (3..out_nowrap.area.height)
                .find(|&y| row_text(&out_nowrap, y).contains('→'))
                .expect("output.nowrap must show horizontal cut arrow");
            let cut_x = find_substring_x(&out_nowrap, cut_y, "→");
            assert_eq!(out_nowrap[(cut_x, cut_y)].fg, faint);

            let match_y = (3..out_find.area.height)
                .find(|&y| row_text(&out_find, y).contains("engine"))
                .expect("output.find must show highlighted match");
            let match_x = find_substring_x(&out_find, match_y, "engine");
            assert!(
                out_find[(match_x, match_y)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(out_find[(match_x, match_y)].fg, accent);
            assert_eq!(out_find[(match_x, match_y)].bg, selection_bg);

            let run_spin_x = find_substring_x(&out_running, 1, "⠋");
            assert_eq!(out_running[(run_spin_x, 1)].fg, accent);
            let follow_x = find_substring_x(&out_running, 1, "following");
            assert_eq!(out_running[(follow_x, 1)].fg, muted);

            let fail_x = find_substring_x(&out_failed, 1, "✗ exit 1");
            assert_eq!(out_failed[(fail_x, 1)].fg, alarm);

            let cancel_x = find_substring_x(&out_canceled, 14, "canceled agents logs");
            assert_eq!(out_canceled[(cancel_x, 14)].fg, muted);

            let start_fail_x = find_substring_x(&out_start_failed, 1, "✗ could not start");
            assert_eq!(out_start_failed[(start_fail_x, 1)].fg, alarm);
            let start_notice_x = find_substring_x(&out_start_failed, 14, "✗ could not start:");
            assert_eq!(out_start_failed[(start_notice_x, 14)].fg, alarm);

            let empty_x = find_substring_x(&out_empty, 2, "no output");
            assert_eq!(out_empty[(empty_x, 2)].fg, muted);

            let act_spin_x = find_substring_x(&act_running, 15, "⠋");
            assert_eq!(act_running[(act_spin_x, 15)].fg, accent);
            let act_cmd_x = find_substring_x(&act_running, 15, "agents restart");
            assert_eq!(act_running[(act_cmd_x, 15)].fg, body);
        }
    }

    let mocha_config = ThemeConfig {
        scheme: Some("Catppuccin Mocha".to_owned()),
        ..ThemeConfig::default()
    };
    let mocha_palette = Palette::resolve(
        &mocha_config,
        mocha_config.effective_theme_mode().depth(true),
    );
    let mocha_accent = tui_color(mocha_palette.accent);
    let mocha_selection_bg = tui_color(mocha_palette.selection_bg);
    assert_ne!(
        mocha_accent, accent,
        "Catppuccin Mocha preview must differ visibly from default scheme"
    );
    for no_color in [false, true] {
        let picker =
            render_fixture_buffer(fixture("settings.theme-picker"), FixtureSize::L, no_color);
        let reload =
            render_fixture_buffer(fixture("settings.saved-reload"), FixtureSize::S, no_color);
        let keys_l = render_fixture_buffer(fixture("keys.list"), FixtureSize::L, no_color);
        let native_tool =
            render_fixture_buffer(fixture("keys.native-tool"), FixtureSize::L, no_color);
        let custom_excluded =
            render_fixture_buffer(fixture("keys.custom-excluded"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&picker);
            assert_all_reset(&reload);
            assert_all_reset(&keys_l);
            assert_all_reset(&native_tool);
            assert_all_reset(&custom_excluded);
        } else {
            let picker_footer_x = find_substring_x(&picker, 29, "$ rimz config set");
            assert_eq!(picker[(picker_footer_x, 29)].fg, mocha_accent);
            let mocha_y = (3..picker.area.height)
                .find(|&y| row_text(&picker, y).contains("Catppuccin Mocha"))
                .expect("theme picker must render Catppuccin Mocha row");
            assert_eq!(picker[(0, mocha_y)].bg, mocha_selection_bg);
            let swatch_x = find_substring_x(&picker, mocha_y, "██████");
            assert_ne!(picker[(swatch_x, mocha_y)].fg, Color::Reset);
            assert_ne!(
                picker[(swatch_x, mocha_y)].fg,
                picker[(swatch_x + 3, mocha_y)].fg
            );

            let check_x = find_substring_x(&reload, 14, "✓");
            assert_eq!(reload[(check_x, 14)].fg, accent);
            let key_x = find_substring_x(&reload, 14, "Keymap");
            assert_eq!(reload[(key_x, 14)].fg, body);
            let reload_y = (2..reload.area.height)
                .find(|&y| row_text(&reload, y).contains("↻ reload"))
                .expect("saved-reload must show ↻ reload row");
            let reload_glyph_x = find_substring_x(&reload, reload_y, "↻");
            assert_eq!(reload[(reload_glyph_x, reload_y)].fg, accent);
            assert_eq!(reload[(reload_glyph_x, reload_y)].bg, selection_bg);

            let keys_tab_x = find_substring_x(&keys_l, 0, "[? Keys]");
            assert!(keys_l[(keys_tab_x, 0)].modifier.contains(Modifier::BOLD));
            assert_eq!(keys_l[(keys_tab_x, 0)].fg, selection);
            assert_eq!(keys_l[(keys_tab_x, 0)].bg, selection_bg);
            let walk_y = (3..keys_l.area.height)
                .find(|&y| row_text(&keys_l, y).contains("sidebar walk next"))
                .expect("keys.list must render sidebar walk next");
            let walk_x = find_substring_x(&keys_l, walk_y, "sidebar walk next");
            assert_eq!(keys_l[(walk_x, walk_y)].fg, muted);

            let split_y = (3..native_tool.area.height)
                .find(|&y| {
                    let line = row_text(&native_tool, y);
                    line.contains("Alt+s") && line.contains("Split pane down")
                })
                .expect("keys.native-tool must render Split pane down");
            let chord_x = find_substring_x(&native_tool, split_y, "Alt+s");
            assert!(
                native_tool[(chord_x, split_y)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
            let mux_x = find_substring_x(&native_tool, split_y, "tmux");
            assert_eq!(native_tool[(mux_x, split_y)].fg, faint);

            let note_y = (3..custom_excluded.area.height)
                .find(|&y| {
                    row_text(&custom_excluded, y).contains("The palette does not run commands that")
                })
                .expect("keys.custom-excluded must render muted details explanation");
            let note_x = find_substring_x(
                &custom_excluded,
                note_y,
                "The palette does not run commands",
            );
            assert_eq!(custom_excluded[(note_x, note_y)].fg, muted);
            let footer_x = find_substring_x(&custom_excluded, 29, "press Alt+y in your pane");
            assert_eq!(custom_excluded[(footer_x, 29)].fg, muted);
            assert!(!row_text(&custom_excluded, 29).contains("⏎"));
        }

        let keys_reopened_l =
            render_fixture_buffer(fixture("keys.pending-reopened"), FixtureSize::L, no_color);
        let keys_reopened_s =
            render_fixture_buffer(fixture("keys.pending-reopened"), FixtureSize::S, no_color);
        let cmds_keys_l = render_fixture_buffer(
            fixture("commands.keys-row-pending"),
            FixtureSize::L,
            no_color,
        );
        let cmds_keys_s = render_fixture_buffer(
            fixture("commands.keys-row-pending"),
            FixtureSize::S,
            no_color,
        );
        if no_color {
            assert_all_reset(&keys_reopened_l);
            assert_all_reset(&keys_reopened_s);
            assert_all_reset(&cmds_keys_l);
            assert_all_reset(&cmds_keys_s);
        } else {
            let warn_l_x = find_substring_x(&keys_reopened_l, 28, "⚠");
            assert_eq!(keys_reopened_l[(warn_l_x, 28)].fg, warn);
            let warn_s_x = find_substring_x(&keys_reopened_s, 14, "⚠");
            assert_eq!(keys_reopened_s[(warn_s_x, 14)].fg, warn);

            let cmds_warn_x = find_substring_x(&cmds_keys_l, 28, "⚠");
            assert_eq!(cmds_keys_l[(cmds_warn_x, 28)].fg, warn);
            let list_chord_x = find_substring_x(&cmds_keys_l, 3, "Ctrl+b ?");
            assert_eq!(cmds_keys_l[(list_chord_x, 3)].fg, faint);
            assert_eq!(cmds_keys_l[(list_chord_x, 3)].bg, selection_bg);
            let details_key_y = (3..28u16)
                .find(|&y| row_text(&cmds_keys_l, y).contains("Ctrl+b ? after ↻ reload"))
                .expect("commands.keys-row-pending@L must render details key line");
            let details_chord_x = find_substring_x(&cmds_keys_l, details_key_y, "Ctrl+b ?");
            assert_eq!(cmds_keys_l[(details_chord_x, details_key_y)].fg, faint);
            let after_x = find_substring_x(&cmds_keys_l, details_key_y, "after ↻ reload");
            assert_eq!(cmds_keys_l[(after_x, details_key_y)].fg, muted);

            let narrow_chord_x = find_substring_x(&cmds_keys_s, 2, "Ctrl+b ?");
            assert_eq!(cmds_keys_s[(narrow_chord_x, 2)].fg, faint);
            assert_eq!(cmds_keys_s[(narrow_chord_x, 2)].bg, selection_bg);
            assert!(
                !row_text(&cmds_keys_s, 14).contains('⚠'),
                "commands.keys-row-pending@S must keep selection strip without pending warning"
            );
            let strip_after_x = find_substring_x(&cmds_keys_s, 14, "Ctrl+b ? after ↻ reload");
            assert_eq!(cmds_keys_s[(strip_after_x, 14)].fg, muted);
        }
    }

    let day_config = ThemeConfig {
        scheme: Some("3024 Day".to_owned()),
        ..ThemeConfig::default()
    };
    let day_palette = Palette::resolve(&day_config, day_config.effective_theme_mode().depth(true));
    let day_accent = tui_color(day_palette.accent);
    let day_selection_bg = tui_color(day_palette.selection_bg);
    assert_ne!(
        day_accent, accent,
        "3024 Day wheel preview must differ visibly from default scheme"
    );
    for no_color in [false, true] {
        let prompt_cursor =
            render_fixture_buffer(fixture("mouse.prompt-cursor"), FixtureSize::L, no_color);
        let wheel_preview = render_fixture_buffer(
            fixture("mouse.settings-wheel-preview"),
            FixtureSize::L,
            no_color,
        );
        let line2_y = (3..prompt_cursor.area.height)
            .find(|&y| row_text(&prompt_cursor, y).contains("place cursor here"))
            .expect("mouse.prompt-cursor must render line 2");
        let line2_x = find_substring_x(&prompt_cursor, line2_y, "place cursor here");
        let cursor_cell = &prompt_cursor[(line2_x + 4, line2_y)];
        assert_eq!(cursor_cell.symbol(), "e");
        assert!(
            cursor_cell.modifier.contains(Modifier::REVERSED),
            "mouse.prompt-cursor must paint reversed cursor cell at line 2 col 5"
        );
        if no_color {
            assert_all_reset(&prompt_cursor);
            assert_all_reset(&wheel_preview);
        } else {
            let footer_x = find_substring_x(&wheel_preview, 29, "$ rimz config set");
            assert_eq!(wheel_preview[(footer_x, 29)].fg, day_accent);
            let day_y = (3..wheel_preview.area.height)
                .find(|&y| row_text(&wheel_preview, y).contains("3024 Day"))
                .expect("mouse.settings-wheel-preview must render 3024 Day row");
            assert_eq!(wheel_preview[(0, day_y)].bg, day_selection_bg);
        }
    }

    for no_color in [false, true] {
        let shared = render_fixture_buffer(
            fixture("agents.inbox-shared-role"),
            FixtureSize::L,
            no_color,
        );
        let addr =
            render_fixture_buffer(fixture("agents.search-address"), FixtureSize::L, no_color);
        let tokens =
            render_fixture_buffer(fixture("agents.search-tokens"), FixtureSize::L, no_color);
        if no_color {
            assert_all_reset(&shared);
            assert_all_reset(&addr);
            assert_all_reset(&tokens);
        }

        let sel_y = (3..shared.area.height)
            .find(|&y| row_text(&shared, y).contains("#probe · Bash:"))
            .expect("agents.inbox-shared-role must show selected #probe · Bash:");
        let probe_x = find_substring_x(&shared, sel_y, "#probe");
        let sep_x = find_substring_x(&shared, sel_y, " · Bash:") + 1;
        let cont_y = (3..shared.area.height)
            .find(|&y| row_text(&shared, y).contains("#lane-cont · coder"))
            .expect("agents.inbox-shared-role must show unselected #lane-cont · coder");
        let cont_x = find_substring_x(&shared, cont_y, "#lane-cont");
        let cont_sep_x = find_substring_x(&shared, cont_y, " · coder") + 1;
        let closed_y = (3..shared.area.height)
            .find(|&y| row_text(&shared, y).contains("#old-spike · "))
            .expect("agents.inbox-shared-role must show closed #old-spike · ");
        let closed_slot_x = find_substring_x(&shared, closed_y, "#old-spike");
        let closed_sep_x = find_substring_x(&shared, closed_y, " · review") + 1;
        if !no_color {
            assert_eq!(shared[(probe_x, sel_y)].fg, muted);
            assert_eq!(shared[(probe_x, sel_y)].bg, selection_bg);
            assert_eq!(shared[(sep_x, sel_y)].fg, faint);
            assert_eq!(shared[(sep_x, sel_y)].bg, selection_bg);
            assert_eq!(shared[(cont_x, cont_y)].fg, muted);
            assert_eq!(shared[(cont_x, cont_y)].bg, Color::Reset);
            assert_eq!(shared[(cont_sep_x, cont_y)].fg, faint);
            assert_eq!(shared[(cont_sep_x, cont_y)].bg, Color::Reset);
            assert_eq!(shared[(closed_slot_x, closed_y)].fg, muted);
            assert_eq!(shared[(closed_sep_x, closed_y)].fg, faint);
        }

        let addr_y = (3..addr.area.height)
            .find(|&y| {
                row_text(&addr, y).contains("@coder") && row_text(&addr, y).contains("#lane-cont")
            })
            .expect("agents.search-address must show @coder #lane-cont");
        let addr_handle_x = find_substring_x(&addr, addr_y, "@coder");
        let addr_lane_x = find_substring_x(&addr, addr_y, "#lane-cont");
        assert!(
            !addr[(addr_handle_x, addr_y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        for x in (addr_handle_x + 1..addr_handle_x + 6).chain(addr_lane_x..addr_lane_x + 5) {
            assert!(
                addr[(x, addr_y)].modifier.contains(Modifier::BOLD),
                "addr x={x}"
            );
            if no_color {
                assert!(
                    addr[(x, addr_y)].modifier.contains(Modifier::UNDERLINED),
                    "addr x={x}"
                );
            } else {
                assert_eq!(addr[(x, addr_y)].fg, accent, "addr x={x}");
                assert_eq!(addr[(x, addr_y)].bg, selection_bg, "addr x={x}");
            }
        }
        assert!(
            !addr[(addr_lane_x + 5, addr_y)]
                .modifier
                .contains(Modifier::BOLD),
            "-cont suffix must stay unlit"
        );

        let tok_y = (3..tokens.area.height)
            .find(|&y| row_text(&tokens, y).contains("#lane-cont"))
            .expect("agents.search-tokens must show #lane-cont");
        let tok_lane_x = find_substring_x(&tokens, tok_y, "#lane-cont");
        assert!(
            !tokens[(tok_lane_x, tok_y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            !tokens[(tok_lane_x + 5, tok_y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        for x in (tok_lane_x + 1..tok_lane_x + 5).chain(tok_lane_x + 6..tok_lane_x + 10) {
            assert!(
                tokens[(x, tok_y)].modifier.contains(Modifier::BOLD),
                "tok x={x}"
            );
            if no_color {
                assert!(
                    tokens[(x, tok_y)].modifier.contains(Modifier::UNDERLINED),
                    "tok x={x}"
                );
            } else {
                assert_eq!(tokens[(x, tok_y)].fg, accent, "tok x={x}");
                assert_eq!(tokens[(x, tok_y)].bg, selection_bg, "tok x={x}");
            }
        }
    }
}

#[test]
fn height_threshold_drops_top_rule_below_20_and_keeps_split_at_80() {
    let mut state_20 = (fixture("agents.populated").build)();
    let buf_20 = render_state_buffer(&mut state_20, 80, 20, true);
    assert_eq!(buf_20[(46, 2)].symbol(), "┬", "80x20 keeps top rule");
    assert_eq!(buf_20[(46, 3)].symbol(), "│", "80x20 splits at col 46");
    assert_eq!(buf_20[(46, 18)].symbol(), "┴", "80x20 keeps bottom rule");

    let mut state_19 = (fixture("agents.populated").build)();
    let buf_19 = render_state_buffer(&mut state_19, 80, 19, true);
    assert_eq!(buf_19[(46, 2)].symbol(), "│", "80x19 drops top rule");
    assert_eq!(buf_19[(46, 17)].symbol(), "┴", "80x19 keeps bottom rule");

    let mut state_79 = (fixture("agents.populated").build)();
    let buf_79 = render_state_buffer(&mut state_79, 79, 20, true);
    assert!(!buffer_text(&buf_79).contains('│'), "79x20 folds details");
    assert!(
        row_text(&buf_79, 18).contains("⢿ working · #root · branch main"),
        "79x20 shows strip on row h-2"
    );
}

const PALETTE_FRAMES_DIR_ENV: &str = "PALETTE_FRAMES_DIR";

fn resolve_export_dir(raw: PathBuf) -> PathBuf {
    if raw.is_absolute() {
        return raw;
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("workspace root two levels above crates/rimz")
        .join(raw)
}

#[test]
fn export_palette_fixture_ansi_frames() {
    let explicit_dir = std::env::var_os(PALETTE_FRAMES_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(resolve_export_dir);
    let temp = explicit_dir
        .is_none()
        .then(|| tempfile::tempdir().expect("tempdir for palette .ansi export"));
    let target_dir = explicit_dir
        .as_deref()
        .unwrap_or_else(|| temp.as_ref().expect("tempdir").path());

    let written = export_fixture_ansi_frames(target_dir).expect("export palette fixture .ansi");

    let mut expected_names: Vec<String> = FIXTURES
        .iter()
        .flat_map(|item| {
            item.sizes
                .iter()
                .map(|&size| fixture_ansi_filename(item, size))
        })
        .collect();
    expected_names.sort();

    let mut written_names: Vec<String> = written
        .iter()
        .map(|path| {
            path.file_name()
                .expect("exported file name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    written_names.sort();
    assert_eq!(written_names, expected_names);

    if temp.is_some() {
        let mut on_disk: Vec<String> = std::fs::read_dir(target_dir)
            .expect("read export tempdir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        on_disk.sort();
        assert_eq!(on_disk, expected_names);
    }

    for item in FIXTURES {
        for &size in item.sizes {
            let name = fixture_ansi_filename(item, size);
            let path = target_dir.join(&name);
            let content = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("reading {}: {err}", path.display()));
            assert!(
                content.ends_with("\x1b[0m\n"),
                "{name} must end with a row SGR reset"
            );
            assert_eq!(
                content.lines().count(),
                usize::from(size.dimensions().1),
                "{name} line count must match fixture height"
            );
            assert!(
                content.contains("\x1b[0;") && content.contains("38;2;"),
                "{name} must carry truecolor SGR foreground sequences"
            );
        }
    }

    let populated =
        std::fs::read_to_string(target_dir.join("palette-agents.populated@100x30.ansi"))
            .expect("read populated large frame");
    assert!(
        populated.contains("48;2;") && populated.contains("@level-kernel"),
        "populated large frame must carry truecolor background and selected card"
    );
    let failed =
        std::fs::read_to_string(target_dir.join("palette-commands.act-failed@100x30.ansi"))
            .expect("read failed notice frame");
    assert!(
        failed.contains('✗'),
        "failed command frame must carry failure notice glyph"
    );
}
