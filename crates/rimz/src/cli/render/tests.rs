use super::*;
use rimz::theme::fmt::home_relative_to;
use serde::ser::Error as _;

#[test]
fn folded_span_names_only_positive_whole_seconds() {
    let earliest = Timestamp::from_second(0).unwrap();
    let cases = [
        (0, None),
        (999, None),
        (1000, Some("over 1s")),
        (1900, Some("over 1s")),
        (-1000, None),
        (120_000, Some("over 2m")),
    ];
    assert_eq!(
        cases.map(|(millis, _)| {
            folded_span(
                earliest,
                earliest + jiff::SignedDuration::from_millis(millis),
            )
        }),
        cases.map(|(_, span)| span.map(str::to_owned))
    );
}

#[test]
fn ambiguity_rows_are_ranked_runnable_and_offer_all() {
    let now = Timestamp::now();
    let mut agents = Vec::new();
    for (id, state) in [
        ("idle", rimz::agents::AgentStatus::Idle),
        ("running", rimz::agents::AgentStatus::Running),
        ("waiting", rimz::agents::AgentStatus::Waiting),
    ] {
        let mut agent = rimz::testkit::agent_state("claude", id, now);
        agent.role = Some("coder".into());
        rimz::testkit::set_lane(&mut agent, id);
        agent.status = state;
        agents.push(agent);
    }
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        agents,
        now,
    );
    let context = crate::cli::CurrentChannel::Unscoped.address_context();
    let mut error =
        crate::cli::resolve_agent_one_unhinted(None, &snapshot, "@coder", None, &context)
            .unwrap_err();
    error
        .downcast_mut::<AmbiguousAgents>()
        .unwrap()
        .offer_all("stop");
    let argv = ["rimz", "agents", "stop", "@coder"].map(str::to_owned);
    let output = strip(|out| write_report_with_args(out, &error, &argv));
    assert!(
        output.contains("matches 3 live agents; pick one:"),
        "{output}"
    );
    assert!(
        output.find("'@coder#waiting'").unwrap() < output.find("'@coder#running'").unwrap(),
        "{output}"
    );
    assert!(
        output.find("'@coder#running'").unwrap() < output.find("'@coder#idle'").unwrap(),
        "{output}"
    );
    assert!(
        output.contains("or stop every match: rimz agents stop @coder --all"),
        "{output}"
    );
    error
        .downcast_mut::<AmbiguousAgents>()
        .unwrap()
        .offer_all("restart");
    // The retry is the invocation again, flags kept, under the name `rimz`.
    let restart = [
        "/home/x/target/debug/rimz",
        "agents",
        "restart",
        "@coder",
        "--account",
        "x",
        "--no-continue",
    ]
    .map(str::to_owned);
    let output = strip(|out| write_report_with_args(out, &error, &restart));
    assert!(
        output.contains(
            "or restart every match: rimz agents restart @coder --account x --no-continue --all"
        ),
        "{output}"
    );
    // `show` offers no `--all`: its rows stand alone.
    let error = crate::cli::resolve_agent_one_unhinted(None, &snapshot, "@coder", None, &context)
        .unwrap_err();
    let output = strip(|out| {
        write_report_with_args(
            out,
            &error,
            &["rimz".into(), "agents".into(), "show".into(), "@me".into()],
        )
    });
    assert!(
        output
            .lines()
            .any(|line| line.trim_start().starts_with("@coder#waiting")),
        "{output}"
    );
    // A branch-style worktree flag takes the row's lane, so the pasted row
    // does not contradict its own address.
    for (flag, rewritten) in [
        (vec!["-w", "feature/foo"], "-w waiting"),
        (vec!["--worktree=feature/foo"], "'--worktree=waiting'"),
    ] {
        let argv = ["rimz", "agents", "show"]
            .into_iter()
            .chain(flag)
            .chain(["@coder"])
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let output = strip(|out| write_report_with_args(out, &error, &argv));
        assert!(
            output.contains(&format!("rimz agents show {rewritten} '@coder#waiting'")),
            "{output}"
        );
        assert!(!output.contains("feature/foo"), "{output}");
    }
}

#[test]
fn message_management_ambiguities_offer_no_send_all_retry() {
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        Vec::new(),
        Timestamp::now(),
    );
    let reader = crate::cli::CurrentChannel::Unscoped.address_context();
    let error = AmbiguousAgents::new("@coder", &[], &snapshot, &reader, false).into();
    for verb in ["clear", "list"] {
        let argv = ["rimz", "message", verb, "@coder"].map(str::to_owned);
        let output = strip(|out| write_report_with_args(out, &error, &argv));
        assert!(!output.contains("or message every match:"), "{output}");
    }
}

#[test]
fn message_send_all_retry_precedes_the_option_terminator() {
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        Vec::new(),
        Timestamp::now(),
    );
    let error = AmbiguousAgents::from_matches("@coder", &[], false, &snapshot).into();
    for (argv, retry) in [
        (
            vec!["rimz", "message", "@coder", "hi"],
            "rimz message --all @coder hi",
        ),
        (
            vec!["rimz", "message", "--", "@coder", "hi"],
            "rimz message --all -- @coder hi",
        ),
    ] {
        let argv = argv.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let output = strip(|out| write_report_with_args(out, &error, &argv));
        assert!(
            output.contains(&format!("or message every match: {retry}")),
            "{output}"
        );
    }
}

#[test]
fn message_fanout_rows_keep_recorded_status_and_distinct_addresses() {
    let now = Timestamp::now();
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        Vec::new(),
        now,
    );
    let matches = ["session-a", "session-b"].map(|id| {
        let mut agent = rimz::testkit::agent_state("claude", id, now);
        rimz::testkit::set_lane(&mut agent, "B");
        agent.status = rimz::agents::AgentStatus::Idle;
        agent.last_activity = now - std::time::Duration::from_secs(3600);
        rimz::message::dispatch::FanoutMatch {
            address: format!("@{id}"),
            agent: Some(agent),
        }
    });
    let error = AmbiguousAgents::from_matches("@claude#B", &matches, true, &snapshot).into();
    let argv = ["rimz", "message", "@claude#B", "hi"].map(str::to_owned);
    let output = strip(|out| write_report_with_args(out, &error, &argv));
    assert!(output.contains("matches 2 recorded agents"), "{output}");
    assert!(!output.contains("live"), "{output}");
    let rows = output
        .lines()
        .filter(|line| line.trim_start().starts_with("rimz message "))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "{output}");
    assert_ne!(rows[0], rows[1], "{output}");
    for row in &rows {
        assert!(row.contains("idle"), "{output}");
        assert!(row.contains("1h"), "{output}");
    }
    for id in ["session-a", "session-b"] {
        assert!(
            output.contains(&format!("rimz message @{id} hi")),
            "{output}"
        );
    }
}

#[test]
fn ambiguity_rows_use_lifted_request_clock_for_age_and_order() {
    let now = Timestamp::now();
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        Vec::new(),
        now,
    );
    let mut lifted = rimz::testkit::agent_state("claude", "lifted", now);
    lifted.status = rimz::agents::AgentStatus::Success;
    lifted.last_activity = now - std::time::Duration::from_secs(3600);
    lifted.context = Some(rimz::agents::AgentContext {
        recorded_request_at: Some(now - std::time::Duration::from_secs(10)),
        ..Default::default()
    });
    let mut running = rimz::testkit::agent_state("claude", "running", now);
    running.status = rimz::agents::AgentStatus::Running;
    running.last_activity = now - std::time::Duration::from_secs(600);
    let matches = [
        rimz::message::dispatch::FanoutMatch {
            address: "@running".to_owned(),
            agent: Some(running),
        },
        rimz::message::dispatch::FanoutMatch {
            address: "@lifted".to_owned(),
            agent: Some(lifted),
        },
    ];
    let error = AmbiguousAgents::from_matches("@claude", &matches, false, &snapshot).into();
    let argv = ["rimz", "message", "@claude", "hi"].map(str::to_owned);
    let output = strip(|out| write_report_with_args(out, &error, &argv));
    let rows = output
        .lines()
        .filter(|line| line.trim_start().starts_with("rimz message "))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "{output}");
    assert!(rows[0].contains("@lifted"), "{output}");
    assert!(!rows[0].contains("1h"), "{output}");
}

#[test]
fn headerless_tables_align_rows_without_padding_absent_options() {
    let mut table = Table::new(["LONG NAME", "LONG TARGET", "OPTIONS"])
        .without_headers()
        .indent(2);
    table.row([cell("a"), cell("short")]);
    table.row([cell("long"), cell("longer"), cell("no-resume")]);
    table.row([cell("b"), cell("x"), cell("tmux")]);
    assert_eq!(
        strip(|out| table.render(out)),
        "  a     short\n  long  longer  no-resume\n  b     x       tmux\n"
    );
}

#[test]
fn lsp_labels_share_registry_vocabulary() {
    use rimz::lsp::registry::{State, StopReason};
    for (state, expected) in [
        (State::Starting, "starting"),
        (State::Indexing, "indexing"),
        (State::Ready, "ready"),
        (
            State::Dormant {
                since_ms: 0,
                reason: None,
            },
            "not started",
        ),
        (
            State::Dormant {
                since_ms: 0,
                reason: Some(StopReason::Idle),
            },
            "dormant: idle",
        ),
        (
            State::Dormant {
                since_ms: 0,
                reason: Some(StopReason::Crashed),
            },
            "dormant: crashed",
        ),
        (
            State::Stopped {
                at_ms: 0,
                reason: StopReason::Released,
            },
            "stopped: released",
        ),
    ] {
        assert_eq!(lsp_state_label(&state), expected);
    }
}

fn strip(
    render_one: impl FnOnce(&mut anstream::StripStream<Vec<u8>>) -> std::io::Result<()>,
) -> String {
    let mut stream = anstream::StripStream::new(Vec::new());
    render_one(&mut stream).expect("render to in-memory buffer");
    String::from_utf8(stream.into_inner()).expect("utf-8")
}

#[test]
fn finish_propagates_a_non_broken_pipe_error() {
    let err = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert!(finish(Err(err)).is_err());
}

#[test]
fn compact_json_has_one_trailing_newline() {
    let mut out = Vec::new();
    write_json(&mut out, &serde_json::json!({ "answer": 42 }), false).unwrap();
    assert_eq!(out, b"{\"answer\":42}\n");
}

#[test]
fn pretty_json_has_one_trailing_newline() {
    let mut out = Vec::new();

    write_json(&mut out, &serde_json::json!({ "answer": 42 }), true).unwrap();

    assert_eq!(out, b"{\n  \"answer\": 42\n}\n");
}

#[test]
fn json_propagates_serialization_failure() {
    struct Fails;

    impl serde::Serialize for Fails {
        fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            Err(S::Error::custom("serialization failed"))
        }
    }

    let error = write_json(&mut Vec::new(), &Fails, false).unwrap_err();

    assert!(error.to_string().contains("serialization failed"));
}

#[test]
fn json_propagates_ordinary_writer_failure() {
    let mut writer = FailingWriter(std::io::ErrorKind::PermissionDenied);

    let error = write_json(&mut writer, &true, false).unwrap_err();

    assert!(error.to_string().contains("permission denied"));
}

#[test]
fn json_treats_broken_pipe_as_clean() {
    let mut writer = FailingWriter(std::io::ErrorKind::BrokenPipe);

    assert!(write_json(&mut writer, &true, false).is_ok());
}

struct FailingWriter(std::io::ErrorKind);

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(self.0))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn gutter_writer_prefixes_lines_across_partial_writes() {
    let mut out = Vec::new();
    {
        let mut gutter = GutterWriter::new(&mut out);
        gutter.write_all(b"first\nsec").unwrap();
        gutter.write_all(b"ond\nthird").unwrap();
    }

    let raw = String::from_utf8(out).unwrap();
    assert!(raw.contains(&paint(palette::faint(), "│ ")));
    assert_eq!(
        anstream::adapter::strip_str(&raw).to_string(),
        "  │ first\n  │ second\n  │ third"
    );
}

#[test]
fn report_prints_an_embedded_source_once() {
    #[derive(Debug, thiserror::Error)]
    #[error("opening config: {source}")]
    struct EmbeddedSource {
        #[source]
        source: std::io::Error,
    }

    let error = anyhow::Error::new(EmbeddedSource {
        source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied"),
    });

    assert_eq!(
        strip(|w| write_report(w, &error)),
        "error: opening config: permission denied\n"
    );
}

#[test]
fn report_indents_distinct_causes() {
    let error = anyhow::anyhow!("leaf").context("middle").context("top");

    assert_eq!(
        strip(|w| write_report(w, &error)),
        "error: top\n  middle\n  leaf\n"
    );
}

#[test]
fn report_indents_every_multiline_cause_line() {
    let error = anyhow::anyhow!("first detail\nsecond detail").context("top");

    assert_eq!(
        strip(|w| write_report(w, &error)),
        "error: top\n  first detail\n  second detail\n"
    );
}

#[test]
fn report_prints_a_bare_error_on_one_line() {
    let error = anyhow::anyhow!("plain failure");

    assert_eq!(strip(|w| write_report(w, &error)), "error: plain failure\n");
}

#[test]
fn channel_miss_prints_a_shell_runnable_corrected_command() {
    let root = "/repo/checkout";
    let mut agent =
        rimz::agents::AgentState::stub("codex", "root-session", rimz::agents::AgentStatus::Idle);
    agent.name = Some("reader".into());
    agent.worktree_path = Some(root.into());
    rimz::testkit::set_trunk(&mut agent);
    let scope = rimz::address::AddressContext {
        channel: Some("scratch".parse().unwrap()),
        origin: rimz::address::ChannelOrigin::Directory,
    };
    for (args, target, flag) in [
        (vec!["rimz", "asks", "show", "@reader"], "@reader", None),
        (
            vec![
                "rimz",
                "message",
                "@reader",
                "--channel",
                "scratch",
                "a quoted '$value'",
            ],
            "@reader",
            Some("scratch"),
        ),
        (
            vec![
                "rimz",
                "message",
                "@reader#scratch",
                "--worktree=scratch",
                "hello",
            ],
            "@reader#scratch",
            Some("scratch"),
        ),
        (
            vec!["rimz", "message", "@reader", "-wscratch", "hello"],
            "@reader",
            Some("scratch"),
        ),
    ] {
        let error = anyhow::Error::new(
            rimz::address::resolve_agent(target, flag, &scope, &[&agent]).unwrap_err(),
        )
        .context("finding recipient");
        let argv = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        let output = strip(|w| write_report_with_args(w, &error, &argv));
        assert!(output.contains("try: rimz"), "{output}");
        let command = output
            .lines()
            .find_map(|line| line.trim().strip_prefix("try: "))
            .unwrap();
        let corrected = shlex::split(command).unwrap();
        if flag.is_none() {
            assert_eq!(corrected, ["rimz", "asks", "show", "@reader#root"]);
        } else {
            assert!(
                !corrected.iter().any(|arg| arg.contains("scratch")),
                "{corrected:?}"
            );
            assert_eq!(corrected.last().unwrap(), args.last().unwrap());
            assert_eq!(
                rimz::address::resolve_agent("@reader", Some("root"), &scope, &[&agent])
                    .unwrap()
                    .agent_id,
                agent.agent_id
            );
        }
        let unrelated =
            strip(|w| write_report_with_args(w, &error, &["rimz".into(), "message".into()]));
        assert!(
            !unrelated.contains("try: "),
            "do not rewrite a non-verbatim target: {unrelated}"
        );
    }
}

#[test]
fn error_line_joins_distinct_causes_and_keeps_a_bare_error_verbatim() {
    #[derive(Debug, thiserror::Error)]
    #[error("opening config: {source}")]
    struct EmbeddedSource {
        #[source]
        source: std::io::Error,
    }
    let embedded = anyhow::Error::new(EmbeddedSource {
        source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied"),
    })
    .context("starting");

    assert_eq!(
        error_line(&embedded),
        "starting: opening config: permission denied"
    );
    assert_eq!(
        error_line(&anyhow::anyhow!("first detail\nsecond detail")),
        "first detail\nsecond detail"
    );
}

#[test]
fn pane_frame_aligns_plain_text() {
    let rendered = strip(|w| pane_frame(w, "tmux:%3", "short\na longer line"));
    let widths: Vec<usize> = rendered.lines().map(UnicodeWidthStr::width).collect();

    assert_eq!(widths, vec![17, 17, 17, 17], "{rendered}");
    assert_eq!(
        rendered,
        "╭─ tmux:%3 ─────╮\n│ short         │\n│ a longer line │\n╰───────────────╯\n"
    );
}

#[test]
fn pane_frame_measures_ansi_styled_content_without_sgr_bytes() {
    let styled = format!(
        "{}ready{}\nlonger",
        palette::good().render(),
        palette::good().render_reset()
    );

    assert_eq!(
        strip(|w| pane_frame(w, "pane", &styled)),
        "╭─ pane ─╮\n│ ready  │\n│ longer │\n╰────────╯\n"
    );
}

#[test]
fn pane_frame_aligns_wide_unicode_content() {
    let rendered = strip(|w| pane_frame(w, "p", "文字\nx"));
    let widths: Vec<usize> = rendered.lines().map(UnicodeWidthStr::width).collect();

    assert_eq!(widths, vec![8, 8, 8, 8], "{rendered}");
    assert!(rendered.contains("│ 文字 │"), "{rendered}");
}

#[test]
fn pane_frame_fits_a_title_wider_than_its_content() {
    assert_eq!(
        strip(|w| pane_frame(w, "zellij:terminal_3", "ok")),
        "╭─ zellij:terminal_3 ╮\n│ ok                 │\n╰────────────────────╯\n"
    );
}

#[test]
fn pane_frame_ignores_a_trailing_content_newline() {
    assert_eq!(
        strip(|w| pane_frame(w, "p", "one\ntwo\n")),
        strip(|w| pane_frame(w, "p", "one\ntwo"))
    );
}

#[test]
fn pane_frame_renders_an_empty_capture_without_a_content_row() {
    assert_eq!(strip(|w| pane_frame(w, "p", "")), "╭─ p ╮\n╰────╯\n");
}

#[test]
fn pane_frame_resets_capture_style_before_padding() {
    let mut raw = Vec::new();

    pane_frame(&mut raw, "p", "\u{1b}[31mred\nlonger").expect("render pane frame");
    let raw = String::from_utf8(raw).expect("utf-8");

    assert!(raw.contains("\u{1b}[31mred\u{1b}[0m   "), "{raw:?}");
}

#[test]
fn table_auto_fits_columns_and_right_aligns() {
    let mut table = Table::new(["NAME", "CTX"]).right(&[1]);
    table.row([cell("right-yard"), cell("100%")]);
    table.row([cell("a"), cell("5%")]);
    // Columns fit the widest cell; CTX is right-aligned; the last column is
    // padded only because it is right-aligned, never trailing whitespace.
    assert_eq!(
        strip(|w| table.render(w)),
        "NAME         CTX\nright-yard  100%\na             5%\n"
    );
}

#[test]
fn table_max_width_limits_trailing_column() {
    let mut table = Table::new(["NAME", "DESC"]).max_width(20);
    table.row([cell("agent"), cell("unicode wide 文字 tail")]);

    let rendered = strip(|w| table.render(w));

    assert_eq!(rendered, "NAME   DESC\nagent  unicode wide…\n");
    assert!(rendered.lines().all(|line| line.width() <= 20));
}

#[test]
fn table_max_width_shrinks_multiple_columns_to_fit_narrow_width() {
    let build = |max_width: Option<usize>| {
        let mut table = Table::new(["WORKTREE", "BRANCH", "AGENTS", "PATH"]).indent(2);
        if let Some(w) = max_width {
            table = table.max_width(w);
        }
        table.row([
            cell("feature-palette-mouse"),
            cell("feat/palette-mouse-narrow-tables"),
            cell("2"),
            cell("/workspace/rimio-ai/rimz-worktrees/palette-mouse"),
        ]);
        table.row([
            cell("alpha-long-name")
                .suffix("·", palette::body())
                .suffix("working", palette::body()),
            cell("main"),
            cell("1"),
            cell("/workspace/rimio-ai/rimz"),
        ]);
        strip(|w| table.render(w))
    };

    let narrow = build(Some(58));
    assert!(
        narrow.lines().all(|line| line.width() <= 58),
        "every row must fit within 58 columns:\n{narrow}"
    );
    assert_eq!(
        build(Some(140)),
        build(None),
        "wide terminal max_width must remain byte-identical to unconstrained table"
    );
}

#[test]
fn table_card_detail_wraps_with_an_aligned_indent() {
    let mut table = Table::new(["NAME"]).indent(2).max_width(20);
    table.card([cell("agent")], Some(cell("one two three four five")));

    assert_eq!(
        strip(|w| table.render(w)),
        "  NAME\n  agent\n    one two three\n    four five\n"
    );
}

#[test]
fn table_card_detail_caps_lines_and_marks_truncation() {
    let mut table = Table::new(["NAME"]).max_width(10);
    table.card(
        [cell("agent")],
        Some(cell("one two three four five six seven eight")),
    );

    let rendered = strip(|w| table.render(w));

    assert_eq!(rendered, "NAME\nagent\n  one two\n  three\n  four…\n");
    assert!(rendered.lines().all(|line| line.width() <= 10));
}

#[test]
fn table_card_detail_without_max_width_stays_on_one_line() {
    let mut table = Table::new(["NAME"]);
    table.card([cell("agent")], Some(cell("one two three")));

    assert_eq!(strip(|w| table.render(w)), "NAME\nagent\n  one two three\n");
}

#[test]
fn table_cards_separate_without_section_gaps() {
    let mut table = Table::new(["NAME"]).max_width(20);
    table.section("first");
    table.card([cell("one")], Some(cell("detail")));
    table.card([cell("two")], None);
    table.section("second");
    table.card([cell("three")], None);

    assert_eq!(
        strip(|w| table.render(w)),
        "NAME\n\nfirst\none\n  detail\n\ntwo\n\nsecond\nthree\n"
    );
}

#[test]
fn table_cards_without_detail_still_separate() {
    let mut table = Table::new(["NAME"]);
    table.card([cell("one")], None);
    table.card([cell("two")], None);

    assert_eq!(strip(|w| table.render(w)), "NAME\none\n\ntwo\n");
}

#[test]
fn table_rows_remain_dense_by_default() {
    let mut table = Table::new(["NAME"]);
    table.row([cell("one")]);
    table.row([cell("two")]);

    assert_eq!(strip(|w| table.render(w)), "NAME\none\ntwo\n");
}

#[test]
fn wrap_words_respects_wide_unicode_and_splits_long_tokens() {
    let wrapped = wrap_words("ab 文字列 abcdefgh", 4);

    assert_eq!(wrapped, ["ab", "文字", "列", "abcd", "efgh"]);
    assert!(wrapped.iter().all(|line| line.width() <= 4));
    assert_eq!(wrap_words("文", 1), ["…"]);
}

#[test]
fn table_indent_applies_to_header_and_rows() {
    let mut table = Table::new(["NAME", "CTX"]).indent(2);
    table.row([cell("right-yard"), cell("ok")]);

    assert_eq!(
        strip(|w| table.render(w)),
        "  NAME        CTX\n  right-yard  ok\n"
    );
}

#[test]
fn table_section_cells_join_styled_spans() {
    let mut table = Table::new(["NAME"]);
    table.section_cells(vec![
        cell("⑂ auth-refresh").fg(palette::accent().bold()),
        cell("· forge team").fg(palette::meta()),
    ]);
    table.row([cell("@coder")]);

    assert_eq!(
        strip(|w| table.render(w)),
        "NAME\n\n⑂ auth-refresh · forge team\n@coder\n"
    );
}

#[test]
fn clip_to_width_respects_unicode_width() {
    assert_eq!(clip_to_width("abcd", 4), "abcd");
    assert_eq!(clip_to_width("abcdef", 4), "abc…");
    assert_eq!(clip_to_width("文字abc", 5), "文字…");
    assert_eq!(clip_to_width("\u{301}ab", 1), "\u{301}…");
    assert_eq!(clip_to_width("ab", 1), "…");
}

#[test]
fn keyvals_scopes_span_styles_and_aligns_continuations() {
    let mut kv = KeyVals::new().indent(2);
    kv.push_spans(
        "m",
        [
            cell("used "),
            cell("$12.00").fg(palette::money()),
            cell(" today"),
        ],
    );
    kv.push_lines(
        "reset",
        [
            vec![cell("2 credits")],
            vec![cell("- first")],
            vec![cell("- second")],
        ],
    );
    assert_eq!(
        strip(|w| kv.render(w)),
        "  m:     used $12.00 today\n  reset: 2 credits\n         - first\n         - second\n"
    );
    let mut raw = Vec::new();
    kv.render(&mut raw).unwrap();
    let raw = String::from_utf8(raw).unwrap();
    assert!(
        raw.contains(&format!(
            "used {}$12.00{} today",
            palette::money().render(),
            palette::money().render_reset()
        )),
        "{raw:?}"
    );
}

#[test]
fn home_relative_collapses_only_the_home_prefix() {
    let home = Some("/home/dev");
    assert_eq!(home_relative_to(home, "/home/dev"), "~");
    assert_eq!(
        home_relative_to(home, "/home/dev/code/query-engine"),
        "~/code/query-engine"
    );
    // A sibling that merely shares the prefix string is left untouched.
    assert_eq!(
        home_relative_to(home, "/home/developer/x"),
        "/home/developer/x"
    );
    assert_eq!(home_relative_to(home, "/srv/work"), "/srv/work");
    // No home → identity.
    assert_eq!(home_relative_to(None, "/home/dev/x"), "/home/dev/x");
}

#[test]
fn rel_age_uses_seconds_minutes_hours_days_and_clamps_future() {
    let now = Timestamp::from_second(200_000).expect("timestamp");
    assert_eq!(
        rel_age(Timestamp::from_second(199_959).expect("timestamp"), now),
        "41s ago"
    );
    assert_eq!(
        rel_age(Timestamp::from_second(199_880).expect("timestamp"), now),
        "2m ago"
    );
    assert_eq!(
        rel_age(Timestamp::from_second(192_800).expect("timestamp"), now),
        "2h ago"
    );
    assert_eq!(
        rel_age(Timestamp::from_second(27_200).expect("timestamp"), now),
        "2d ago"
    );
    assert_eq!(
        rel_age(Timestamp::from_second(200_001).expect("timestamp"), now),
        "now"
    );
}

#[test]
fn rel_until_uses_seconds_minutes_hours_days_and_marks_past_due() {
    let now = Timestamp::from_second(200_000).expect("timestamp");
    assert_eq!(
        rel_until(Timestamp::from_second(200_041).expect("timestamp"), now),
        "in 41s"
    );
    assert_eq!(
        rel_until(Timestamp::from_second(200_120).expect("timestamp"), now),
        "in 2m"
    );
    assert_eq!(
        rel_until(Timestamp::from_second(207_200).expect("timestamp"), now),
        "in 2h"
    );
    assert_eq!(
        rel_until(Timestamp::from_second(207_140).expect("timestamp"), now),
        "in 1h 59m"
    );
    assert_eq!(
        rel_until(Timestamp::from_second(372_800).expect("timestamp"), now),
        "in 2d"
    );
    assert_eq!(
        rel_until(Timestamp::from_second(199_999).expect("timestamp"), now),
        "due"
    );
}

#[test]
fn until_label_uses_bare_durations_and_marks_past_due() {
    let now = Timestamp::from_second(200_000).expect("timestamp");
    assert_eq!(
        until_label(Timestamp::from_second(200_041).expect("timestamp"), now),
        "41s"
    );
    assert_eq!(
        until_label(Timestamp::from_second(200_120).expect("timestamp"), now),
        "2m"
    );
    assert_eq!(
        until_label(Timestamp::from_second(207_200).expect("timestamp"), now),
        "2h"
    );
    assert_eq!(
        until_label(Timestamp::from_second(372_800).expect("timestamp"), now),
        "2d"
    );
    assert_eq!(
        until_label(Timestamp::from_second(199_999).expect("timestamp"), now),
        "due"
    );
    assert_eq!(until_label(now, now), "due");
}

#[test]
fn suffixed_cells_measure_and_render_both_styles() {
    let main = palette::meta();
    let suffix = palette::faint();
    let mut table = Table::new(["PANE", "VALUE"]);
    table.row([
        cell("x")
            .fg(main)
            .suffix("(self)", suffix)
            .suffix("pace", main),
        cell("one"),
    ]);
    table.row([cell("plain"), cell("two")]);
    let mut raw = Vec::new();
    table.render(&mut raw).expect("render suffixed cell");
    let raw = String::from_utf8(raw).expect("utf-8");
    assert!(raw.contains(&paint(main, "x")));
    assert!(raw.contains(&paint(suffix, "(self)")));
    assert!(raw.contains(&paint(main, "pace")));
    let clipped = cell("longname")
        .suffix("(self)", suffix)
        .suffix("pace", main)
        .clipped(15);
    assert_eq!(strip(|w| clipped.write_styled(w)), "lo… (self) pace");
    assert_eq!(
        strip(|w| table.render(w)),
        "PANE           VALUE\nx (self) pace  one\nplain          two\n"
    );
}

#[test]
fn window_cell_reads_what_is_left_and_when_it_resets() {
    use jiff::SignedDuration;
    use rimz::agents::RateLimitWindow;
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let window = |used, resets_in_secs: Option<i64>| RateLimitWindow {
        used_percentage: used,
        resets_at: resets_in_secs.map(|secs| now + SignedDuration::from_secs(secs)),
        duration_mins: Some(300),
        ..Default::default()
    };
    let lifted = RateLimitWindow {
        lifted: true,
        used_percentage: Some(40),
        ..Default::default()
    };
    for (window, left) in [
        (window(Some(69), Some(3_720)), Some("31% · 1h02m · 0.9x")),
        (
            RateLimitWindow {
                duration_mins: None,
                ..window(Some(69), None)
            },
            Some("31%"),
        ),
        (window(Some(0), Some(5 * 3_600)), Some("100% · ready")),
        (
            RateLimitWindow {
                duration_mins: Some(43_200),
                fixed_period: true,
                ..window(Some(0), Some(31 * 86_400))
            },
            Some("100% · 31d00h · –"),
        ),
        (lifted, Some("no limit")),
        (window(None, Some(3_720)), None),
    ] {
        let text = window_cell(&window, now).map(|cell| strip(|w| cell.write_styled(w)));
        assert_eq!(text.as_deref(), left);
    }
}

#[test]
fn pace_text_rounds_tenths_and_caps_at_ten() {
    for (ratio, expected) in [
        (0.0, "0.0x"),
        (0.75, "0.8x"),
        (9.94, "9.9x"),
        (9.96, ">10x"),
        (10.0, ">10x"),
        (20.0, ">10x"),
    ] {
        assert_eq!(pace_text(ratio), expected);
    }
}

#[test]
fn marker_legend_explains_launch_position_and_only_visible_markers() {
    use rimz::ids::AgentKind;
    use rimz::room::Deciding;
    let sources = std::collections::BTreeMap::from([
        (AgentKind::new_unchecked("claude"), Deciding::Room),
        (AgentKind::new_unchecked("codex"), Deciding::Machine),
        (AgentKind::new_unchecked("pi"), Deciding::Project),
    ]);
    let render = |displayed, circle| {
        account_marker_legend(&displayed, &sources, circle)
            .map(|text| strip(|w| write!(w, "{text}")))
    };
    assert_eq!(
        render(["claude"].into(), false).as_deref(),
        Some("● next launch from here (this room)")
    );
    assert_eq!(
        render(["claude", "codex", "pi"].into(), true).as_deref(),
        Some(
            "● next launch from here: claude pinned by this room, pi pinned by this project, codex by machine default   ○ new rooms"
        )
    );
    assert_eq!(render([].into(), false), None);
    assert_eq!(render([].into(), true).as_deref(), Some("○ new rooms"));
}

#[test]
fn window_column_aligns_percent_countdown_and_pace_independently() {
    use jiff::SignedDuration;
    use rimz::agents::RateLimitWindow;
    let now = Timestamp::UNIX_EPOCH;
    let windows: Vec<_> = [
        (2, Some(3_780)),
        (0, Some(18_000)),
        (96, Some(17_101)),
        (20, None),
    ]
    .into_iter()
    .map(|(used, reset)| RateLimitWindow {
        used_percentage: Some(used),
        duration_mins: reset.map(|_| 300),
        resets_at: reset.map(|secs| now + SignedDuration::from_secs(secs)),
        ..Default::default()
    })
    .chain([RateLimitWindow {
        lifted: true,
        ..Default::default()
    }])
    .collect();
    let cells = window_cells(windows.iter().map(Some), now);
    let text: Vec<_> = cells
        .into_iter()
        .map(|cell| strip(|w| cell.unwrap().write_styled(w)))
        .collect();
    assert_eq!(
        text,
        [
            " 98% · 1h03m · 0.0x",
            "100% · ready",
            "  4% · 4h45m · –",
            " 80%",
            "no limit"
        ]
    );

    let observed = now - SignedDuration::from_mins(10);
    let aged_ready = RateLimitWindow {
        used_percentage: Some(1),
        duration_mins: Some(300),
        resets_at: Some(observed + SignedDuration::from_secs(18_000)),
        observed_at: Some(observed),
        ..Default::default()
    };
    let aged_text = strip(|w| {
        window_cells(std::iter::once(Some(&aged_ready)), now)[0]
            .as_ref()
            .unwrap()
            .write_styled(w)
    });
    assert_eq!(aged_text, "100% · ready");
}

#[test]
fn window_cell_gates_pace_at_the_floor_and_omits_blank_states() {
    use jiff::SignedDuration;
    use rimz::agents::RateLimitWindow;
    let now = Timestamp::UNIX_EPOCH;
    let window = RateLimitWindow {
        used_percentage: Some(20),
        duration_mins: Some(300),
        resets_at: Some(now + SignedDuration::from_secs(17_101)),
        ..Default::default()
    };
    let render = |window: &RateLimitWindow| {
        window_cell(window, now).map(|cell| strip(|w| cell.write_styled(w)))
    };
    assert_eq!(render(&window).as_deref(), Some("80% · 4h45m · –"));
    let mut early = Vec::new();
    window_cell(&window, now)
        .unwrap()
        .write_styled(&mut early)
        .unwrap();
    assert!(
        String::from_utf8(early)
            .unwrap()
            .contains(&paint(palette::faint(), "–"))
    );
    // Exactly at the floor (900 s of 18 000) and one second past it.
    for (secs, expected) in [
        (17_100, "80% · 4h45m · 4.0x"),
        (17_099, "80% · 4h44m · 4.0x"),
    ] {
        assert_eq!(
            render(&RateLimitWindow {
                resets_at: Some(now + SignedDuration::from_secs(secs)),
                ..window.clone()
            })
            .as_deref(),
            Some(expected)
        );
    }
    for (blank, expected) in [
        (
            RateLimitWindow {
                lifted: true,
                ..window.clone()
            },
            "no limit",
        ),
        (
            RateLimitWindow {
                used_percentage: Some(100),
                ..window.clone()
            },
            "0% · 4h45m",
        ),
        (
            RateLimitWindow {
                used_percentage: Some(0),
                resets_at: Some(now + SignedDuration::from_secs(18_000)),
                ..window.clone()
            },
            "100% · ready",
        ),
        (
            RateLimitWindow {
                resets_at: None,
                duration_mins: None,
                ..window.clone()
            },
            "80%",
        ),
        (
            RateLimitWindow {
                duration_mins: None,
                ..window.clone()
            },
            "80% · 4h45m",
        ),
        (
            RateLimitWindow {
                resets_at: Some(now + SignedDuration::from_secs(18_001)),
                ..window.clone()
            },
            "80% · 5h00m",
        ),
    ] {
        assert_eq!(render(&blank).as_deref(), Some(expected));
    }
    assert_eq!(
        render(&RateLimitWindow {
            used_percentage: None,
            ..window
        }),
        None
    );
}

#[test]
fn report_leaves_blank_continuation_lines_without_trailing_spaces() {
    let error = anyhow::anyhow!("head\n\nbody\n").context("outer\n\ntail");
    let output = strip(|w| write_report_with_args(w, &error, &["rimz".into()]));
    assert_eq!(output, "error: outer\n\n  tail\n  head\n\n  body\n");
}

fn traffic_blocker() -> rimz::blocker::Blocker {
    use rimz::blocker::{Blocker, Surface};
    let settings = "/home/dev/.claude/settings.json";
    Blocker::new(format!(
        "Claude remote-control is enabled (`[remote_control] claude = true`) but `DISABLE_GROWTHBOOK` in the settings env in {settings} blocks it."
    ))
    .with_fix(
        format!("Remove `DISABLE_GROWTHBOOK` from `env` in {settings}"),
        None,
        Surface::Privacy,
    )
    .with_fix(
        "Turn claude remote control off for good",
        Some("rimz config set remote_control.claude false".into()),
        Surface::Plain,
    )
}

#[test]
fn sandbox_launch_refusal_prints_fixes_without_offering_a_run_only_choice() {
    let error: anyhow::Error =
        rimz::blocker::Blocker::from(rimz::sandbox::SandboxErr::MissingBwrap).into();
    let output = strip(|out| write_report_with_args(out, &error, &[]));
    insta::assert_snapshot!(output, @"
    error: scoped isolation needs bwrap on PATH
      - Install bubblewrap
      - Use host isolation [security; RimZ won't change this]
          rimz config set agents.isolation host
    ");
}

#[test]
fn blocker_and_already_reported_errors_need_no_start_hint() {
    let live: anyhow::Error = traffic_blocker().into();
    let output = strip(|out| write_report_with_args(out, &live, &[]));
    assert!(
        output.contains("rimz config set remote_control.claude false"),
        "{output}"
    );
    assert!(
        !output.contains("run `rimz start` in a terminal"),
        "{output}"
    );

    let declined: anyhow::Error = AlreadyReported.into();
    assert_eq!(strip(|out| write_report_with_args(out, &declined, &[])), "");
}

#[test]
fn run_mark_uses_ring_for_waiting_and_matches_workflow_glyphs() {
    use status::StateRole;
    assert_eq!(
        [
            run_mark(StateRole::Success),
            run_mark(StateRole::Working),
            run_mark(StateRole::Waiting),
            run_mark(StateRole::Failed),
        ],
        [
            ("✓", status::role(StateRole::Success)),
            ("▸", status::role(StateRole::Working)),
            ("○", status::role(StateRole::Waiting)),
            ("✗", status::role(StateRole::Failed)),
        ]
    );
}

fn window_cell(window: &rimz::agents::RateLimitWindow, now: Timestamp) -> Option<Cell> {
    window_cells(std::iter::once(Some(window)), now)
        .pop()
        .flatten()
}

#[test]
fn held_refusal_transparent_wrappers_format_once_and_surface_refusal() {
    use std::path::PathBuf;

    use rimz::agents::login::RoomLoginErr;
    use rimz::config::effective::EffectiveConfigErr;
    use rimz::harness::launch::{AgentProcessCompileErr, AgentProcessStageErr};
    use rimz::harness::launch_plan::LaunchPlanErr;
    use rimz::harness::plan::ResolveLaunchError;
    use rimz::harness::team_stage::CohortFlipErr;
    use rimz::harness::workflow_precedence::WorkflowPrecedenceErr;
    use rimz::launcher::molt::MoltErr;
    use rimz::launcher::swap::SwapErr;
    use rimz::lsp::LspErr;
    use rimz::lsp::invoke::ServerSelectErr;
    use rimz::lsp::query::QueryErr;
    use rimz::message::dispatch::DispatchErr;
    use rimz::store::StoreErr;
    use rimz::trust::{HeldItemRefusal, ItemId, ItemKind, ItemState};

    let root = PathBuf::from("/tmp/rimz-a8-test-root");
    let make = || {
        HeldItemRefusal::direct(
            ItemId::new(ItemKind::Agent, "helper"),
            ItemState::New,
            None,
            Some(root.clone()),
        )
    };
    let expected = make().to_string();

    let cases: Vec<(&str, anyhow::Error)> = vec![
        ("direct", anyhow::Error::from(make())),
        (
            "EffectiveConfigErr",
            anyhow::Error::from(EffectiveConfigErr::Held(make())),
        ),
        (
            "WorkflowPrecedenceErr",
            anyhow::Error::from(WorkflowPrecedenceErr::Held(make())),
        ),
        ("LspErr", anyhow::Error::from(LspErr::Held(make()))),
        (
            "ServerSelectErr",
            anyhow::Error::from(ServerSelectErr::Held(make())),
        ),
        (
            "RoomLoginErr",
            anyhow::Error::from(RoomLoginErr::Blocked(make())),
        ),
        (
            "AgentProcessCompileErr",
            anyhow::Error::from(AgentProcessCompileErr::BlockedEnv(make())),
        ),
        (
            "ResolveLaunchError",
            anyhow::Error::from(ResolveLaunchError::Effective(EffectiveConfigErr::Held(
                make(),
            ))),
        ),
        (
            "QueryErr",
            anyhow::Error::from(QueryErr::Failed(LspErr::Held(make()))),
        ),
        (
            "LaunchPlanErr::Process",
            anyhow::Error::from(LaunchPlanErr::Process(AgentProcessStageErr::Compile(
                AgentProcessCompileErr::BlockedEnv(make()),
            ))),
        ),
        (
            "LaunchPlanErr::Login",
            anyhow::Error::from(LaunchPlanErr::Login(RoomLoginErr::Blocked(make()))),
        ),
        (
            "StoreErr::RoomLogin",
            anyhow::Error::from(StoreErr::RoomLogin(Box::new(RoomLoginErr::Blocked(make())))),
        ),
        (
            "DispatchErr::Store",
            anyhow::Error::from(DispatchErr::Store(StoreErr::RoomLogin(Box::new(
                RoomLoginErr::Blocked(make()),
            )))),
        ),
        (
            "SwapErr::Config",
            anyhow::Error::from(SwapErr::Config(EffectiveConfigErr::Held(make()))),
        ),
        (
            "MoltErr::Swap",
            anyhow::Error::from(MoltErr::from(SwapErr::Config(EffectiveConfigErr::Held(
                make(),
            )))),
        ),
        (
            "CohortFlipErr::Config",
            anyhow::Error::from(CohortFlipErr::Config(EffectiveConfigErr::Held(make()))),
        ),
    ];

    for (label, err) in cases {
        let formatted = format!("{err:#}");
        assert_eq!(
            formatted.matches(&expected).count(),
            1,
            "{label}: expected refusal once in `{{:#}}`, got: {formatted}"
        );
        let found = find_held_refusal(&err)
            .unwrap_or_else(|| panic!("{label}: find_held_refusal returned None"));
        assert_eq!(found.held(), make().held(), "{label}");
        assert_eq!(found.project_root(), Some(root.as_path()), "{label}");
    }
}

#[test]
fn terminal_columns_prefers_tty_then_positive_columns_then_fallback() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    assert_eq!(
        terminal_columns_from(Some(132), Some(OsStr::new("80")), 120),
        132
    );
    assert_eq!(
        terminal_columns_from(Some(0), Some(OsStr::new("80")), 120),
        80
    );
    assert_eq!(terminal_columns_from(None, Some(OsStr::new("80")), 120), 80);
    assert_eq!(
        terminal_columns_from(None, Some(OsStr::new(" 96 ")), 120),
        96
    );
    assert_eq!(terminal_columns_from(None, Some(OsStr::new("0")), 120), 120);
    assert_eq!(
        terminal_columns_from(None, Some(OsStr::new("-10")), 120),
        120
    );
    assert_eq!(terminal_columns_from(None, Some(OsStr::new("")), 120), 120);
    assert_eq!(
        terminal_columns_from(None, Some(OsStr::new("abc")), 120),
        120
    );
    assert_eq!(
        terminal_columns_from(None, Some(OsStr::from_bytes(&[0xFF, b'8', b'0'])), 120),
        120
    );
    assert_eq!(terminal_columns_from(None, None, 120), 120);
}

#[test]
fn terminal_columns_reads_columns_env_without_tty() {
    const REEXEC_ENV: &str = "RIMZ_TEST_TERMINAL_COLUMNS_ENV";
    const TEST_NAME: &str = "cli::render::tests::terminal_columns_reads_columns_env_without_tty";

    if let Some(expected) = std::env::var_os(REEXEC_ENV) {
        let expected: usize = expected.to_str().unwrap().parse().unwrap();
        assert_eq!(terminal_columns(120), expected);
        return;
    }

    for (columns, expected) in [
        (Some("77"), "77"),
        (Some(" 92 "), "92"),
        (Some("0"), "120"),
        (Some("-5"), "120"),
        (Some(""), "120"),
        (Some("wide"), "120"),
        (None, "120"),
    ] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(REEXEC_ENV, expected)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        match columns {
            Some(value) => {
                command.env("COLUMNS", value);
            }
            None => {
                command.env_remove("COLUMNS");
            }
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "COLUMNS={columns:?} expected {expected} ({:?}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
