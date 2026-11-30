use super::*;

#[test]
fn scenario_and_frames_are_screenshot_commands() {
    for command in ["scenario", "frames"] {
        let result = screenshot(Path::new("."), &[command.into(), "--help".into()]);
        assert!(result.is_ok(), "{command} unavailable: {result:?}");
    }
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
    let mut probed_glyphs = Vec::new();
    check_prerequisites_with(
        |tool, flag| {
            probed_tools.push((tool.to_owned(), flag.to_owned()));
            Ok(true)
        },
        || Ok(true),
        |glyph| {
            probed_glyphs.push(glyph);
            Ok(true)
        },
    )
    .expect("prerequisites succeed when rsvg-convert, Cascadia, and symbol fonts exist");
    assert_eq!(
        probed_tools,
        vec![("rsvg-convert".to_owned(), "--version".to_owned())],
        "non-clip subcommands must probe rsvg-convert alone"
    );
    assert_eq!(
        probed_glyphs,
        vec!['\u{2442}', '\u{29c9}'],
        "symbol probe must check U+2442 and U+29C9 individually"
    );

    let missing_rsvg = check_prerequisites_with(|_, _| Ok(false), || Ok(true), |_| Ok(true))
        .unwrap_err()
        .to_string();
    assert!(
        missing_rsvg.contains("rsvg-convert is not installed"),
        "unexpected missing rsvg-convert message: {missing_rsvg}"
    );

    let missing_font = check_prerequisites_with(|_, _| Ok(true), || Ok(false), |_| Ok(true))
        .unwrap_err()
        .to_string();
    assert!(
        missing_font.contains("Cascadia Code NF is not installed"),
        "unexpected missing font message: {missing_font}"
    );

    for (case, missing_glyph) in [
        ("missing-branch-glyph", Some('\u{2442}')),
        ("missing-subagents-glyph", Some('\u{29c9}')),
        ("missing-both-glyphs", None),
    ] {
        let err = check_prerequisites_with(
            |_, _| Ok(true),
            || Ok(true),
            |glyph| Ok(missing_glyph.is_some_and(|missing| glyph != missing)),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains('⑂')
                && err.contains("U+2442")
                && err.contains('⧉')
                && err.contains("U+29C9")
                && err.contains("Install screenshot prerequisites:")
                && err.contains("fonts-noto-core")
                && !err.contains("rsvg-convert is not installed")
                && !err.contains("Cascadia Code NF is not installed"),
            "{case}: missing symbol font error must name both glyphs and print bootstrap: {err}"
        );
    }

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
