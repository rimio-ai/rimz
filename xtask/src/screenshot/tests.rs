use super::*;

#[test]
fn all_screenshot_subcommands_answer_help() {
    for command in [
        "list", "live", "pane", "scenario", "frames", "sheet", "clip",
    ] {
        let result = screenshot(Path::new("."), &[command.into(), "--help".into()]);
        assert!(result.is_ok(), "{command} unavailable: {result:?}");
    }
    let summary = crate::task_info("screenshot").expect("screenshot task");
    assert!(
        summary.runs.contains("sheet") && summary.runs.contains("clip"),
        "TASKS screenshot runs must list sheet and clip: {}",
        summary.runs
    );
}

#[test]
fn cascadia_font_family_requires_the_requested_face() {
    assert!(is_cascadia_font_family("Cascadia Code NF\n"));
    assert!(is_cascadia_font_family(
        "CASCADIA CODE NF,Cascadia Code NF Light\n"
    ));
    assert!(!is_cascadia_font_family("DejaVu Sans\n"));
}

#[test]
fn screenshot_prerequisites_and_bootstrap_match_doc() {
    let mut probed_tools = Vec::new();
    check_prerequisites_with(
        |tool, flag| {
            probed_tools.push((tool.to_owned(), flag.to_owned()));
            Ok(true)
        },
        || Ok(true),
    )
    .expect("entry prerequisites succeed when rsvg-convert and Cascadia exist");
    assert_eq!(
        probed_tools,
        vec![("rsvg-convert".to_owned(), "--version".to_owned())],
        "non-clip subcommands must probe rsvg-convert alone"
    );

    let missing_rsvg = check_prerequisites_with(|_, _| Ok(false), || Ok(true))
        .unwrap_err()
        .to_string();
    assert!(
        missing_rsvg.contains("rsvg-convert is not installed"),
        "unexpected missing rsvg-convert message: {missing_rsvg}"
    );

    let missing_font = check_prerequisites_with(|_, _| Ok(true), || Ok(false))
        .unwrap_err()
        .to_string();
    assert!(
        missing_font.contains("Cascadia Code NF is not installed"),
        "unexpected missing font message: {missing_font}"
    );

    // Verify the printed bootstrap commands match the doc's Bootstrap sh block verbatim.
    let doc_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/contributing/sidebar-screenshots.md");
    let doc = fs::read_to_string(&doc_path)
        .unwrap_or_else(|err| panic!("reading {}: {err}", doc_path.display()));
    let after_bootstrap = doc
        .split("## Bootstrap")
        .nth(1)
        .expect("Bootstrap section in sidebar-screenshots.md");
    let doc_block = after_bootstrap
        .split("```sh\n")
        .nth(1)
        .and_then(|rest| rest.split("\n```").next())
        .expect("sh block under ## Bootstrap");
    let printed = screenshot_bootstrap_message("probe");
    assert!(
        printed.contains("sudo apt-get install -y librsvg2-bin unzip fonts-noto-core"),
        "printed bootstrap must install fonts-noto-core for symbol fallback: {printed}"
    );
    assert!(
        printed.contains("fc-list ':charset=2442' family")
            && printed.contains("fc-list ':charset=29c9' family"),
        "printed bootstrap must check symbol glyph coverage with fc-list: {printed}"
    );
    assert!(
        printed.contains("sudo apt-get install -y ffmpeg"),
        "printed bootstrap must include optional ffmpeg line for clip: {printed}"
    );
    let printed_commands: Vec<&str> = printed
        .lines()
        .skip_while(|line| *line != "Install screenshot prerequisites:")
        .skip(1)
        .map(|line| line.strip_prefix("  ").unwrap_or(line))
        .collect();
    let doc_commands: Vec<&str> = doc_block.lines().collect();
    assert_eq!(
        printed_commands, doc_commands,
        "printed bootstrap must match docs/contributing/sidebar-screenshots.md ## Bootstrap"
    );
}

#[test]
fn symbol_glyph_prerequisite_is_scoped_to_parsed_cells() {
    // Palette frame glyphs (plus U+2442/U+29C9 hidden inside an OSC 8 URL) never probe
    // Noto symbol coverage and pass even when those fonts are absent.
    let palette_ansi = concat!(
        "\x1b]8;;https://example.test/\u{2442}/\u{29c9}\x1b\\",
        "▶ ↑ ↓ ⏎ ⌫ ✗ ⚠ › … │ ─ ┬ ┴ ↳ █ ·",
        "\x1b]8;;\x1b\\\n",
    );
    let palette_grid = ansi::parse_ansi(palette_ansi.as_bytes());
    let mut probed = Vec::new();
    check_grid_symbol_glyphs_with(&palette_grid, |glyph| {
        probed.push(glyph);
        Ok(false)
    })
    .expect("palette frame without sidebar symbol glyphs must pass without Noto fonts");
    assert!(
        probed.is_empty(),
        "palette frame must not probe sidebar symbol fonts: {probed:?}"
    );

    // Sidebar frame with U+2442 alone probes only U+2442 and fails when absent.
    let branch_grid = ansi::parse_ansi("⑂ main\n".as_bytes());
    let mut branch_probed = Vec::new();
    let err = check_grid_symbol_glyphs_with(&branch_grid, |glyph| {
        branch_probed.push(glyph);
        Ok(false)
    })
    .expect_err("sidebar frame with U+2442 must fail when its font is missing")
    .to_string();
    assert_eq!(branch_probed, vec!['\u{2442}']);
    assert!(
        err.contains('⑂')
            && err.contains("U+2442")
            && !err.contains("U+29C9")
            && err.contains("Install screenshot prerequisites:")
            && err.contains("fonts-noto-core")
            && !err.contains("rsvg-convert is not installed")
            && !err.contains("Cascadia Code NF is not installed"),
        "missing branch glyph error mismatch: {err}"
    );
    check_grid_symbol_glyphs_with(&branch_grid, |_| Ok(true))
        .expect("branch frame passes when glyph font exists");

    // Sidebar frame with U+29C9 alone probes only U+29C9 and fails when absent.
    let subagent_grid = ansi::parse_ansi("⧉ 2 subagents\n".as_bytes());
    let mut subagent_probed = Vec::new();
    let err = check_grid_symbol_glyphs_with(&subagent_grid, |glyph| {
        subagent_probed.push(glyph);
        Ok(false)
    })
    .expect_err("sidebar frame with U+29C9 must fail when its font is missing")
    .to_string();
    assert_eq!(subagent_probed, vec!['\u{29c9}']);
    assert!(
        err.contains('⧉')
            && err.contains("U+29C9")
            && !err.contains("U+2442")
            && err.contains("Install screenshot prerequisites:")
            && err.contains("fonts-noto-core"),
        "missing subagents glyph error mismatch: {err}"
    );

    // Sidebar frame with both glyphs probes both and reports whichever are missing.
    let both_grid = ansi::parse_ansi("⑂ main  ⧉ 2\n".as_bytes());
    let mut both_probed = Vec::new();
    check_grid_symbol_glyphs_with(&both_grid, |glyph| {
        both_probed.push(glyph);
        Ok(true)
    })
    .expect("sidebar frame passes when both glyph fonts exist");
    assert_eq!(both_probed, vec!['\u{2442}', '\u{29c9}']);

    let err = check_grid_symbol_glyphs_with(&both_grid, |_| Ok(false))
        .expect_err("sidebar frame with both glyphs must fail when both fonts are missing")
        .to_string();
    assert!(
        err.contains('⑂')
            && err.contains("U+2442")
            && err.contains('⧉')
            && err.contains("U+29C9")
            && err.contains("fonts-noto-core"),
        "missing both glyphs error mismatch: {err}"
    );

    // Cache probes each distinct required glyph at most once across multiple frames.
    let mut cache = GlyphPrerequisiteCache::default();
    let mut cached_probes = Vec::new();
    for grid in [&palette_grid, &branch_grid, &both_grid, &branch_grid] {
        cache
            .ensure_for_grid_with(grid, |glyph| {
                cached_probes.push(glyph);
                Ok(true)
            })
            .expect("cached glyph checks pass when fonts exist");
    }
    assert_eq!(cached_probes, vec!['\u{2442}', '\u{29c9}']);
}

#[test]
fn ffmpeg_prerequisite_is_required_by_clip_alone() {
    let mut clip_probed = Vec::new();
    check_clip_prerequisites_with(
        |tool, flag| {
            clip_probed.push((tool.to_owned(), flag.to_owned()));
            Ok(true)
        },
        || Ok(true),
    )
    .expect("clip prerequisites succeed when rsvg-convert, Cascadia, and ffmpeg exist");
    assert_eq!(
        clip_probed,
        vec![
            ("rsvg-convert".to_owned(), "--version".to_owned()),
            ("ffmpeg".to_owned(), "-version".to_owned()),
        ],
        "clip must probe rsvg-convert and ffmpeg only"
    );

    let missing_ffmpeg = check_clip_prerequisites_with(|tool, _| Ok(tool != "ffmpeg"), || Ok(true))
        .expect_err("clip must fail when ffmpeg is missing")
        .to_string();
    assert!(
        missing_ffmpeg.contains("ffmpeg is not installed")
            && missing_ffmpeg.contains("sudo apt-get install -y ffmpeg"),
        "missing ffmpeg message must name ffmpeg and its install command: {missing_ffmpeg}"
    );
}

#[test]
fn sheet_and_clip_options_parse_and_refuse_invalid_flags_and_multi_scenario_output() {
    let sheet_opts = parse_sheet_screenshot_options(&[
        "frames".into(),
        "--window".into(),
        "6s..9s".into(),
        "--every".into(),
        "2".into(),
        "--columns".into(),
        "4".into(),
        "-o".into(),
        "out.png".into(),
    ])
    .expect("parse valid sheet options");
    assert_eq!(sheet_opts.dir, PathBuf::from("frames"));
    assert_eq!(sheet_opts.every, 2);
    assert_eq!(sheet_opts.columns, 4);
    assert_eq!(sheet_opts.output, Some(PathBuf::from("out.png")));
    assert_eq!(
        sheet_opts.window,
        Some(index::TimeWindow {
            start_ms: 6_000,
            end_ms: 9_000,
        })
    );

    let default_sheet = parse_sheet_screenshot_options(&["frames".into()]).expect("default sheet");
    assert_eq!(default_sheet.every, 1);
    assert_eq!(default_sheet.columns, sheet::DEFAULT_SHEET_COLUMNS);

    let clip_opts = parse_clip_screenshot_options(&[
        "frames".into(),
        "--window".into(),
        "500ms..1.5s".into(),
        "--output".into(),
        "out.mp4".into(),
    ])
    .expect("parse valid clip options");
    assert_eq!(clip_opts.dir, PathBuf::from("frames"));
    assert_eq!(clip_opts.output, Some(PathBuf::from("out.mp4")));

    // Invalid --every, --columns, and --window fail naming the flag and fix.
    for bad in ["0", "abc"] {
        let err = parse_sheet_screenshot_options(&["frames".into(), "--every".into(), bad.into()])
            .expect_err("bad --every must fail")
            .to_string();
        assert!(
            err.contains("--every") && err.contains(bad),
            "bad --every error must name flag and value: {err}"
        );

        let err =
            parse_sheet_screenshot_options(&["frames".into(), "--columns".into(), bad.into()])
                .expect_err("bad --columns must fail")
                .to_string();
        assert!(
            err.contains("--columns") && err.contains(bad),
            "bad --columns error must name flag and value: {err}"
        );
    }

    let bad_win =
        parse_clip_screenshot_options(&["frames".into(), "--window".into(), "9s..6s".into()])
            .expect_err("decreasing --window must fail")
            .to_string();
    assert!(
        bad_win.contains("--window") && bad_win.contains("9s..6s"),
        "bad --window error must name flag and value: {bad_win}"
    );

    // Output extension checks and default output naming under target/screenshots/.
    let default_sheet_out =
        output_path_with_ext(Path::new("/repo"), None, "sheet-pilot", "png", "sheet")
            .expect("default sheet output");
    assert!(
        default_sheet_out
            .to_string_lossy()
            .starts_with("/repo/target/screenshots/rimz-sidebar-sheet-pilot-")
            && default_sheet_out.extension().and_then(OsStr::to_str) == Some("png"),
        "unexpected default sheet path: {}",
        default_sheet_out.display()
    );

    let default_clip_out =
        output_path_with_ext(Path::new("/repo"), None, "clip-pilot", "mp4", "clip")
            .expect("default clip output");
    assert!(
        default_clip_out
            .to_string_lossy()
            .starts_with("/repo/target/screenshots/rimz-sidebar-clip-pilot-")
            && default_clip_out.extension().and_then(OsStr::to_str) == Some("mp4"),
        "unexpected default clip path: {}",
        default_clip_out.display()
    );

    let bad_clip_ext = output_path_with_ext(
        Path::new("/repo"),
        Some(PathBuf::from("out.png")),
        "clip-pilot",
        "mp4",
        "clip",
    )
    .expect_err("clip output must require .mp4")
    .to_string();
    assert!(
        bad_clip_ext.contains(".mp4"),
        "bad clip output extension must name .mp4: {bad_clip_ext}"
    );

    // Multi-scenario --output refusal.
    let multi_err = validate_multi_scenario_output(
        Path::new("frames"),
        &[PathBuf::from("frames/a"), PathBuf::from("frames/b")],
        Some(Path::new("out.png")),
    )
    .expect_err("--output with >1 scenarios must fail")
    .to_string();
    assert!(
        multi_err.contains("--output") && multi_err.contains("2"),
        "multi-scenario --output error must name flag and scenario count: {multi_err}"
    );
}

#[test]
fn plan_scenario_outputs_refuses_colliding_default_paths_before_rendering() {
    let base = Path::new("/repo/frames");

    let dot_vs_dash = plan_scenario_outputs(
        Path::new("/repo"),
        base,
        &[base.join("pilot.dev"), base.join("pilot-dev")],
        None,
        "sheet",
        "png",
    )
    .expect_err("sanitized default path collision must fail")
    .to_string();
    assert!(
        dot_vs_dash.contains("/repo/frames/pilot.dev")
            && dot_vs_dash.contains("/repo/frames/pilot-dev")
            && dot_vs_dash.contains("each scenario directory"),
        "collision error must name both scenario dirs and the fix: {dot_vs_dash}"
    );

    let nested_collision = plan_scenario_outputs(
        Path::new("/repo"),
        base,
        &[base.join("a/b-c"), base.join("a-b/c")],
        None,
        "clip",
        "mp4",
    )
    .expect_err("nested path-separator collision must fail")
    .to_string();
    assert!(
        nested_collision.contains("/repo/frames/a/b-c")
            && nested_collision.contains("/repo/frames/a-b/c")
            && nested_collision.contains("each scenario directory"),
        "nested collision error must name both scenario dirs and the fix: {nested_collision}"
    );

    let distinct = plan_scenario_outputs(
        Path::new("/repo"),
        base,
        &[base.join("alpha"), base.join("beta")],
        None,
        "sheet",
        "png",
    )
    .expect("distinct scenarios must plan distinct default outputs");
    assert_eq!(distinct.len(), 2);
    assert_ne!(distinct[0].output, distinct[1].output);
}

#[test]
fn sheet_and_clip_failures_leave_no_partial_output_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let out_dir = temp.path().join("out");

    // 1. Directory with no index.jsonl.
    let empty_dir = temp.path().join("empty");
    fs::create_dir_all(&empty_dir).expect("mkdir empty");
    let sheet_out = out_dir.join("empty.png");
    let opts = SheetScreenshotOptions {
        dir: empty_dir.clone(),
        window: None,
        every: 1,
        columns: sheet::DEFAULT_SHEET_COLUMNS,
        output: Some(sheet_out.clone()),
    };
    assert!(render_sheets(temp.path(), &opts).is_err());
    assert!(!sheet_out.exists(), "failed sheet must not write output");

    // 2. Malformed index.jsonl row.
    let malformed_dir = temp.path().join("malformed");
    fs::create_dir_all(&malformed_dir).expect("mkdir malformed");
    fs::write(malformed_dir.join("index.jsonl"), "{bad\n").expect("write malformed");
    let bad_out = out_dir.join("malformed.png");
    let opts = SheetScreenshotOptions {
        dir: malformed_dir,
        window: None,
        every: 1,
        columns: sheet::DEFAULT_SHEET_COLUMNS,
        output: Some(bad_out.clone()),
    };
    assert!(render_sheets(temp.path(), &opts).is_err());
    assert!(!bad_out.exists(), "malformed index must not write output");

    // 3. Missing .ansi file named in index.jsonl.
    let missing_ansi_dir = temp.path().join("missing-ansi");
    fs::create_dir_all(&missing_ansi_dir).expect("mkdir missing-ansi");
    fs::write(
        missing_ansi_dir.join("index.jsonl"),
        "{\"frame\":0,\"t_ms\":0,\"beat\":0,\"label\":\"open\",\"changed\":[],\"key\":true,\"text\":\"0000.txt\",\"ansi\":\"0000.ansi\"}\n",
    )
    .expect("write missing-ansi index");
    let clip_out = out_dir.join("missing.mp4");
    let clip_opts = ClipScreenshotOptions {
        dir: missing_ansi_dir,
        window: None,
        output: Some(clip_out.clone()),
    };
    assert!(render_clips(temp.path(), &clip_opts).is_err());
    assert!(!clip_out.exists(), "missing .ansi must not write output");

    // 4. Unequal frame sizes in a clip.
    let unequal_dir = temp.path().join("unequal");
    fs::create_dir_all(&unequal_dir).expect("mkdir unequal");
    fs::write(
        unequal_dir.join("index.jsonl"),
        concat!(
            "{\"frame\":0,\"t_ms\":0,\"beat\":0,\"label\":\"\",\"changed\":[],\"key\":true,\"text\":\"0000.txt\",\"ansi\":\"0000.ansi\"}\n",
            "{\"frame\":1,\"t_ms\":100,\"beat\":0,\"label\":\"\",\"changed\":[],\"key\":false,\"text\":\"0001.txt\",\"ansi\":\"0001.ansi\"}\n",
        ),
    )
    .expect("write unequal index");
    fs::write(unequal_dir.join("0000.ansi"), "aaaa\n").expect("write 0000");
    fs::write(unequal_dir.join("0001.ansi"), "aaaaaaaa\n").expect("write 0001");
    let unequal_out = out_dir.join("unequal.mp4");
    let clip_opts = ClipScreenshotOptions {
        dir: unequal_dir,
        window: None,
        output: Some(unequal_out.clone()),
    };
    let err = render_clips(temp.path(), &clip_opts)
        .expect_err("unequal frames in clip must fail")
        .to_string();
    assert!(
        err.contains("0001.ansi") && err.contains("unequal"),
        "unexpected unequal clip error: {err}"
    );
    assert!(
        !unequal_out.exists(),
        "unequal clip failure must not write output"
    );

    // 5. Multi-scenario --output refusal leaves no output file.
    let multi_dir = temp.path().join("multi");
    for name in ["a", "b"] {
        let dir = multi_dir.join(name);
        fs::create_dir_all(&dir).expect("mkdir multi scenario");
        fs::write(dir.join("index.jsonl"), "").expect("write index");
    }
    let multi_out = out_dir.join("multi.png");
    let opts = SheetScreenshotOptions {
        dir: multi_dir,
        window: None,
        every: 1,
        columns: sheet::DEFAULT_SHEET_COLUMNS,
        output: Some(multi_out.clone()),
    };
    assert!(render_sheets(temp.path(), &opts).is_err());
    assert!(
        !multi_out.exists(),
        "multi-scenario --output failure must not write output"
    );

    // 6. Colliding default scenario output paths fail before rendering either scenario.
    let collide_dir = temp.path().join("collide");
    for name in ["pilot.dev", "pilot-dev"] {
        let dir = collide_dir.join(name);
        fs::create_dir_all(&dir).expect("mkdir colliding scenario");
        fs::write(
            dir.join("index.jsonl"),
            "{\"frame\":0,\"t_ms\":0,\"beat\":0,\"label\":\"open\",\"changed\":[],\"key\":true,\"text\":\"0000.txt\",\"ansi\":\"0000.ansi\"}\n",
        )
        .expect("write index");
        fs::write(dir.join("0000.ansi"), "ok\n").expect("write ansi");
    }
    let collide_sheet_opts = SheetScreenshotOptions {
        dir: collide_dir.clone(),
        window: None,
        every: 1,
        columns: sheet::DEFAULT_SHEET_COLUMNS,
        output: None,
    };
    let sheet_err = render_sheets(temp.path(), &collide_sheet_opts)
        .expect_err("colliding sheet defaults must fail before rendering")
        .to_string();
    assert!(
        sheet_err.contains("pilot.dev") && sheet_err.contains("pilot-dev"),
        "colliding sheet error must name both scenario dirs: {sheet_err}"
    );
    let collide_clip_opts = ClipScreenshotOptions {
        dir: collide_dir,
        window: None,
        output: None,
    };
    let clip_err = render_clips(temp.path(), &collide_clip_opts)
        .expect_err("colliding clip defaults must fail before rendering")
        .to_string();
    assert!(
        clip_err.contains("pilot.dev") && clip_err.contains("pilot-dev"),
        "colliding clip error must name both scenario dirs: {clip_err}"
    );
    assert!(
        !temp.path().join(SCREENSHOT_DIR).exists(),
        "colliding defaults must refuse before writing under {SCREENSHOT_DIR}"
    );
}
