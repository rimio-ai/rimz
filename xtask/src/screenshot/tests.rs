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
        format: clip::ClipFormat::Mp4,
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
        format: clip::ClipFormat::Mp4,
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
        format: clip::ClipFormat::Mp4,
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

fn write_executable_stub(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(path, script).unwrap_or_else(|err| panic!("write stub {}: {err}", path.display()));
    let mut perms = fs::metadata(path).expect("stub metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod stub");
}

#[test]
fn full_size_pngs_carry_retina_phys_while_sheets_and_clip_frames_stay_untagged() {
    let temp = tempfile::tempdir().expect("tempdir");
    let stub_dir = temp.path().join("stubs");
    fs::create_dir_all(&stub_dir).expect("mkdir stubs");
    fs::write(
        stub_dir.join("fixture.png"),
        png::test_helpers::minimal_untagged_png(),
    )
    .expect("write fixture PNG");

    let stub_rsvg = stub_dir.join("rsvg-convert");
    write_executable_stub(
        &stub_rsvg,
        "#!/bin/sh\nset -eu\ncp \"$(dirname \"$0\")/fixture.png\" \"$2\"\n",
    );
    let stub_rsvg_str = stub_rsvg.to_str().expect("utf8 stub path");

    // 1. Full-size capture path (`write_screenshot_png_with`) tags the staged PNG with 144 DPI
    //    `pHYs` directly after `IHDR` before renaming it into place.
    let full_out = temp.path().join("out/full.png");
    let mut glyphs = GlyphPrerequisiteCache::default();
    write_screenshot_png_with(
        temp.path(),
        b"hello\n",
        &full_out,
        &mut glyphs,
        |root, svg, output, density| {
            rasterize_svg_to_png_with(root, stub_rsvg_str, svg, output, density)
        },
    )
    .expect("write full-size PNG");
    let full_bytes = fs::read(&full_out).expect("read full PNG");
    let full_chunks = png::test_helpers::parse_chunks(&full_bytes);
    let full_types: Vec<[u8; 4]> = full_chunks.iter().map(|c| c.chunk_type).collect();
    assert_eq!(
        full_types,
        vec![*b"IHDR", *b"pHYs", *b"IDAT", *b"IEND"],
        "full-size PNG must carry pHYs directly after IHDR"
    );
    assert!(
        full_chunks.iter().all(|c| c.crc_valid),
        "all full-size PNG chunk CRCs must be valid: {full_chunks:?}"
    );
    assert_eq!(
        (
            u32::from_be_bytes(full_chunks[1].data[0..4].try_into().unwrap()),
            u32::from_be_bytes(full_chunks[1].data[4..8].try_into().unwrap()),
            full_chunks[1].data[8],
        ),
        (
            png::RETINA_2X_PIXELS_PER_METER,
            png::RETINA_2X_PIXELS_PER_METER,
            1
        ),
        "full-size pHYs must encode 5669x5669 px/m unit 1"
    );

    // 2. Tagging runs on the staged file before rename: a bad PNG fails before replacing an
    //    existing output and leaves no `.tmp.` file behind.
    let bad_rsvg = stub_dir.join("bad-rsvg");
    write_executable_stub(
        &bad_rsvg,
        "#!/bin/sh\nset -eu\nprintf 'not-a-png' > \"$2\"\n",
    );
    let existing_out = temp.path().join("out/existing.png");
    fs::write(&existing_out, b"previous-png").expect("seed existing output");
    let err = rasterize_svg_to_png_with(
        temp.path(),
        bad_rsvg.to_str().expect("utf8 bad stub path"),
        "<svg/>",
        &existing_out,
        PngDensity::Retina2x,
    )
    .expect_err("tagging malformed staged PNG must fail before rename");
    assert!(
        err.to_string().contains("tagging staged PNG"),
        "expected staging tag context in error: {err:#}"
    );
    assert_eq!(
        fs::read(&existing_out).expect("read preserved existing output"),
        b"previous-png",
        "failed staging tag must not overwrite existing output"
    );
    let leftovers: Vec<String> = fs::read_dir(existing_out.parent().unwrap())
        .expect("read out dir")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "failed staging tag must remove staged temp file: {leftovers:?}"
    );

    // 3. Contact sheets (`render_sheets_with`) stay untagged.
    let scenario_dir = temp.path().join("frames/pilot");
    fs::create_dir_all(&scenario_dir).expect("mkdir scenario");
    fs::write(
        scenario_dir.join("index.jsonl"),
        "{\"frame\":0,\"t_ms\":0,\"beat\":0,\"label\":\"open\",\"changed\":[],\"key\":true,\"text\":\"0000.txt\",\"ansi\":\"0000.ansi\"}\n",
    )
    .expect("write index");
    fs::write(scenario_dir.join("0000.ansi"), "hello\n").expect("write ansi");
    let sheet_out = temp.path().join("out/sheet.png");
    let sheet_opts = SheetScreenshotOptions {
        dir: scenario_dir.clone(),
        window: None,
        every: 1,
        columns: sheet::DEFAULT_SHEET_COLUMNS,
        output: Some(sheet_out.clone()),
    };
    render_sheets_with(temp.path(), &sheet_opts, |root, svg, output, density| {
        rasterize_svg_to_png_with(root, stub_rsvg_str, svg, output, density)
    })
    .expect("render contact sheet");
    let sheet_chunks = png::test_helpers::parse_chunks(&fs::read(&sheet_out).expect("read sheet"));
    assert!(
        !sheet_chunks.iter().any(|c| &c.chunk_type == b"pHYs"),
        "contact sheet PNG must stay untagged: {sheet_chunks:?}"
    );

    // 4. Clip temp frames (`clip::encode_clip_with`) stay untagged.
    let stub_ffmpeg = stub_dir.join("ffmpeg");
    let captured_clip_frame = stub_dir.join("captured-clip-frame.png");
    write_executable_stub(
        &stub_ffmpeg,
        "#!/bin/sh\nset -eu\nmanifest=\"\"\nprev=\"\"\nlast=\"\"\nfor arg in \"$@\"; do\n  if [ \"$prev\" = \"-i\" ]; then manifest=\"$arg\"; fi\n  prev=\"$arg\"\n  last=\"$arg\"\ndone\ncp \"$(dirname \"$manifest\")/frame_000000.png\" \"$(dirname \"$0\")/captured-clip-frame.png\"\nprintf 'stub-mp4' > \"$last\"\n",
    );
    let rows = index::read_index(&scenario_dir).expect("read index");
    let selected = index::select_frames(&scenario_dir, rows, None, 1).expect("select frames");
    let frames = index::load_rendered_frames(&scenario_dir, selected, |_| Ok(()))
        .expect("load rendered frames");
    let clip_out = temp.path().join("out/clip.mp4");
    clip::encode_clip_with(
        temp.path(),
        &scenario_dir,
        &frames,
        &clip_out,
        clip::ClipFormat::Mp4,
        |root, svg, output, density| {
            rasterize_svg_to_png_with(root, stub_rsvg_str, svg, output, density)
        },
        stub_ffmpeg.to_str().expect("utf8 ffmpeg stub path"),
    )
    .expect("encode clip");
    let clip_frame_chunks = png::test_helpers::parse_chunks(
        &fs::read(&captured_clip_frame).expect("read captured clip temp frame"),
    );
    assert!(
        !clip_frame_chunks.iter().any(|c| &c.chunk_type == b"pHYs"),
        "clip temp frame PNG must stay untagged: {clip_frame_chunks:?}"
    );
}

#[test]
fn scenario_options_default_pixel_auto_forward_to_play_and_reject_invalid_values() {
    let default_opts =
        parse_scenario_screenshot_options(&["pilot.scn".into()]).expect("default scenario opts");
    assert_eq!(default_opts.pixel, PixelOption::Auto);
    let default_args: Vec<String> = scenario_play_args(&default_opts)
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        default_args.windows(2).any(|w| w == ["--pixel", "auto"]),
        "default scenario screenshot must forward --pixel auto to play: {default_args:?}"
    );

    let off_opts =
        parse_scenario_screenshot_options(&["pilot.scn".into(), "--pixel".into(), "off".into()])
            .expect("parse --pixel off");
    assert_eq!(off_opts.pixel, PixelOption::Off);
    let off_args: Vec<String> = scenario_play_args(&off_opts)
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        off_args.windows(2).any(|w| w == ["--pixel", "off"]),
        "--pixel off must forward --pixel off to play: {off_args:?}"
    );

    let invalid_err =
        parse_scenario_screenshot_options(&["pilot.scn".into(), "--pixel".into(), "on".into()])
            .expect_err("invalid --pixel value must fail")
            .to_string();
    assert!(
        invalid_err.contains("--pixel")
            && invalid_err.contains("on")
            && invalid_err.contains("auto")
            && invalid_err.contains("off"),
        "invalid --pixel error must name flag, value, and choices: {invalid_err}"
    );

    let live_err = parse_capture_screenshot_options(&["--pixel".into(), "auto".into()])
        .expect_err("live/pane capture must not accept --pixel")
        .to_string();
    assert!(
        live_err.contains("--pixel"),
        "live/pane capture rejection must name --pixel: {live_err}"
    );
}

#[test]
fn clip_format_option_defaults_to_mp4_accepts_gif_and_rejects_invalid_values() {
    let default_opts = parse_clip_screenshot_options(&["frames".into()]).expect("default clip");
    assert_eq!(default_opts.format, clip::ClipFormat::Mp4);

    let mp4_opts =
        parse_clip_screenshot_options(&["frames".into(), "--format".into(), "mp4".into()])
            .expect("parse --format mp4");
    assert_eq!(mp4_opts.format, clip::ClipFormat::Mp4);

    let gif_opts = parse_clip_screenshot_options(&[
        "frames".into(),
        "--format".into(),
        "gif".into(),
        "-o".into(),
        "pilot.gif".into(),
    ])
    .expect("parse --format gif");
    assert_eq!(gif_opts.format, clip::ClipFormat::Gif);
    assert_eq!(gif_opts.output, Some(PathBuf::from("pilot.gif")));

    let invalid_err =
        parse_clip_screenshot_options(&["frames".into(), "--format".into(), "webp".into()])
            .expect_err("invalid --format value must fail")
            .to_string();
    assert!(
        invalid_err.contains("--format")
            && invalid_err.contains("webp")
            && invalid_err.contains("mp4")
            && invalid_err.contains("gif"),
        "invalid --format error must name flag, value, and choices: {invalid_err}"
    );

    let default_gif_out = output_path_with_ext(
        Path::new("/repo"),
        None,
        "clip-pilot",
        clip::ClipFormat::Gif.ext(),
        "clip",
    )
    .expect("default gif output");
    assert!(
        default_gif_out
            .to_string_lossy()
            .starts_with("/repo/target/screenshots/rimz-sidebar-clip-pilot-")
            && default_gif_out.extension().and_then(OsStr::to_str) == Some("gif"),
        "unexpected default gif path: {}",
        default_gif_out.display()
    );

    let wrong_ext_err = output_path_with_ext(
        Path::new("/repo"),
        Some(PathBuf::from("pilot.mp4")),
        "clip-pilot",
        clip::ClipFormat::Gif.ext(),
        "clip",
    )
    .expect_err("gif format must reject .mp4 output path")
    .to_string();
    assert!(
        wrong_ext_err.contains(".gif"),
        "mismatched gif output extension must name .gif: {wrong_ext_err}"
    );
}

#[test]
fn clip_gif_encode_keeps_temp_frames_untagged_and_refuses_over_3mb() {
    let temp = tempfile::tempdir().expect("tempdir");
    let stub_dir = temp.path().join("stubs");
    fs::create_dir_all(&stub_dir).expect("mkdir stubs");
    fs::write(
        stub_dir.join("fixture.png"),
        png::test_helpers::minimal_untagged_png(),
    )
    .expect("write fixture PNG");

    let stub_rsvg = stub_dir.join("rsvg-convert");
    write_executable_stub(
        &stub_rsvg,
        "#!/bin/sh\nset -eu\ncp \"$(dirname \"$0\")/fixture.png\" \"$2\"\n",
    );
    let stub_rsvg_str = stub_rsvg.to_str().expect("utf8 stub rsvg path");

    let scenario_dir = temp.path().join("frames/pilot");
    fs::create_dir_all(&scenario_dir).expect("mkdir scenario");
    fs::write(
        scenario_dir.join("index.jsonl"),
        "{\"frame\":0,\"t_ms\":0,\"beat\":0,\"label\":\"open\",\"changed\":[],\"key\":true,\"text\":\"0000.txt\",\"ansi\":\"0000.ansi\"}\n",
    )
    .expect("write index");
    fs::write(scenario_dir.join("0000.ansi"), "hello\n").expect("write ansi");
    let rows = index::read_index(&scenario_dir).expect("read index");
    let selected = index::select_frames(&scenario_dir, rows, None, 1).expect("select frames");
    let frames = index::load_rendered_frames(&scenario_dir, selected, |_| Ok(()))
        .expect("load rendered frames");

    // 1. GIF under limit installs cleanly and keeps its temp frame untagged.
    let small_ffmpeg = stub_dir.join("ffmpeg-small");
    write_executable_stub(
        &small_ffmpeg,
        "#!/bin/sh\nset -eu\nmanifest=\"\"\nprev=\"\"\nlast=\"\"\nfor arg in \"$@\"; do\n  if [ \"$prev\" = \"-i\" ]; then manifest=\"$arg\"; fi\n  prev=\"$arg\"\n  last=\"$arg\"\ndone\ncp \"$(dirname \"$manifest\")/frame_000000.png\" \"$(dirname \"$0\")/gif-frame.png\"\nprintf 'stub-gif' > \"$last\"\n",
    );
    let small_out = temp.path().join("out/small.gif");
    clip::encode_clip_with(
        temp.path(),
        &scenario_dir,
        &frames,
        &small_out,
        clip::ClipFormat::Gif,
        |root, svg, output, density| {
            rasterize_svg_to_png_with(root, stub_rsvg_str, svg, output, density)
        },
        small_ffmpeg.to_str().expect("utf8 stub path"),
    )
    .expect("small GIF must succeed");
    assert_eq!(fs::read(&small_out).expect("read small gif"), b"stub-gif");
    let temp_frame_chunks = png::test_helpers::parse_chunks(
        &fs::read(stub_dir.join("gif-frame.png")).expect("read temp frame"),
    );
    assert!(
        !temp_frame_chunks.iter().any(|c| &c.chunk_type == b"pHYs"),
        "GIF clip temp frame must stay untagged: {temp_frame_chunks:?}"
    );

    // 2. GIF over 3 MB is refused and leaves no file at the output path.
    let big_ffmpeg = stub_dir.join("ffmpeg-big");
    write_executable_stub(
        &big_ffmpeg,
        "#!/bin/sh\nset -eu\nlast=\"\"\nfor arg in \"$@\"; do last=\"$arg\"; done\ndd if=/dev/zero of=\"$last\" bs=1000 count=3001 2>/dev/null\n",
    );
    let big_out = temp.path().join("out/big.gif");
    let err = clip::encode_clip_with(
        temp.path(),
        &scenario_dir,
        &frames,
        &big_out,
        clip::ClipFormat::Gif,
        |root, svg, output, density| {
            rasterize_svg_to_png_with(root, stub_rsvg_str, svg, output, density)
        },
        big_ffmpeg.to_str().expect("utf8 stub path"),
    )
    .expect_err("oversized GIF must be refused")
    .to_string();
    assert!(
        err.contains("big.gif") && err.contains("3 MB"),
        "oversized GIF error must name output path and 3 MB limit: {err}"
    );
    assert!(
        !big_out.exists(),
        "refused GIF must leave no file at output path"
    );
}
