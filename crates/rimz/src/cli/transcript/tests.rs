use super::*;

#[test]
fn default_view_never_opens_expired_buckets() {
    let project = tempfile::TempDir::new().unwrap();
    let (workspace, paths) = temp_workspace(&project);
    let mut prompt = log_entry("claude", "receiver", TranscriptKind::Prompt, None, "recent");
    prompt.at = jiff::Timestamp::now();
    rimz::transcript::append(&paths, &prompt).unwrap();
    std::fs::create_dir(paths.transcript_dir.join("1970-01-01.jsonl")).unwrap();
    let view = chat_view_with_mode(
        &workspace,
        &paths,
        Some("@all"),
        None,
        None,
        false,
        ViewMode {
            hidden: Hidden::Show,
            flat: true,
            since: rimz::transcript::recent_floor(),
        },
    );
    assert!(view.is_ok_and(|view| selected_lines(&view).len() == 1));
}

#[test]
fn empty_live_focus_explains_launch_age_and_turn_state() {
    let now = ts("2026-06-01T12:00:00Z");
    let mut scope = Scope::for_channel(None);
    scope.focus = Some("@fresh".to_owned());
    for (registered_at, turn_started_at, expected) in [
        (
            Some(now - jiff::SignedDuration::from_secs(37)),
            None,
            "@fresh has no messages yet (launched 37s ago, no turn opened)",
        ),
        (
            Some(now - jiff::SignedDuration::from_hours(2)),
            Some(now),
            "@fresh has no messages yet (launched 2h ago)",
        ),
        (None, None, "@fresh has no messages yet"),
    ] {
        scope.live_focus = Some(FocusTiming {
            registered_at,
            turn_started_at,
        });
        assert_eq!(empty_scope_message(&scope, None, 0, now), expected);
    }
    assert_eq!(
        empty_scope_message(&Scope::for_channel(Some("chat".to_owned())), None, 11, now),
        "#chat shows only RimZ traffic: 11 entries hidden (--json shows them)"
    );
    assert_eq!(
        empty_scope_message(&Scope::for_channel(None), None, 1, now),
        "this room shows only RimZ traffic: 1 entry hidden (--json shows them)"
    );
}

#[test]
fn transcript_default_bounds_human_entries_and_reports_display_counts() {
    let mut view = follow_view(
        (0..25)
            .map(|n| entry("2026-06-28T04:00:00Z", &format!("entry {n}")))
            .collect(),
    );
    view.last = transcript_tail(None, false);
    let lines = selected_lines(&view);
    assert_eq!(lines.len(), 20);
    assert_eq!(lines[0].text, "entry 5");
    assert_eq!(
        default_bound_hint(&view, None).as_deref(),
        Some("⋯ last 20 of 25 entries · -n 0 for all")
    );
    view.last = transcript_tail(Some(20), false);
    assert!(default_bound_hint(&view, Some(20)).is_none());
    view.entries[5] = linked(view.entries[5].clone(), Some(6), &[]);
    view.entries.push(linked(
        assistant_entry("2026-06-28T04:01:00Z", "reply"),
        None,
        &[6],
    ));
    view.last = transcript_tail(None, false);
    assert_eq!(
        selected_lines(&view).len(),
        21,
        "the cut preserves the thread opener"
    );
    assert_eq!(
        default_bound_hint(&view, None).as_deref(),
        Some("⋯ last 21 of 26 entries · -n 0 for all")
    );
    view.entries.truncate(10);
    view.last = transcript_tail(None, false);
    assert!(default_bound_hint(&view, None).is_none());
}

#[test]
fn transcript_zero_reads_all_without_a_footer() {
    let mut view = follow_view(
        (0..25)
            .map(|n| entry("2026-06-28T04:00:00Z", &format!("entry {n}")))
            .collect(),
    );
    for json in [false, true] {
        view.last = transcript_tail(Some(0), json);
        assert_eq!(selected_lines(&view).len(), 25);
        assert!(default_bound_hint(&view, Some(0)).is_none());
    }
}

#[test]
fn transcript_json_has_no_default_bound() {
    let mut view = follow_view(
        (0..25)
            .map(|n| entry("2026-06-28T04:00:00Z", &format!("entry {n}")))
            .collect(),
    );
    view.last = transcript_tail(None, true);
    assert_eq!(selected_lines(&view).len(), 25);
    view.last = transcript_tail(Some(3), true);
    assert_eq!(selected_lines(&view).len(), 3);
}

#[test]
fn tail_alias_and_follow_parse() {
    use clap::Parser;
    for flag in ["--tail", "--last"] {
        let parsed = crate::cli::Cli::try_parse_from(["rimz", "transcript", flag, "2", "-f"]);
        assert!(parsed.is_ok(), "{parsed:?}");
        let Some(crate::cli::Subcmd::Transcript(args)) = parsed.unwrap().subcommand else {
            panic!("transcript command");
        };
        assert_eq!(args.last, Some(2));
    }
    assert!(crate::cli::Cli::try_parse_from(["rimz", "transcript", "-f", "--all"]).is_err());
}

#[test]
fn entry_origin_and_rendered_author_cover_kind_and_sender_vocabulary() {
    use EntryOrigin::{Agent, Harness, Human};
    use TranscriptKind::*;
    use rimz::transcript::{HARNESS_FROM, HUMAN_FROM};

    let senders = [
        None,
        Some(HUMAN_FROM),
        Some(HARNESS_FROM),
        Some("@rimz"),
        Some("@coder"),
    ];
    let cases = [
        (Prompt, [Human, Human, Harness, Agent, Agent]),
        (Message, [Harness, Human, Harness, Agent, Agent]),
        (SubagentReport, [Harness; 5]),
        (Wait, [Harness; 5]),
        (Assistant, [Agent; 5]),
        (Ask, [Agent; 5]),
        (Answer, [Human, Human, Harness, Agent, Agent]),
        (Error, [Agent; 5]),
    ];
    let mut log = Vec::new();
    for (kind, origins) in cases {
        for (from, expected) in senders.into_iter().zip(origins) {
            let entry = log_entry("claude", "receiver", kind, from, "text");
            assert_eq!(entry.origin(), expected, "{kind:?} {from:?}");
            log.push(entry);
        }
    }
    let identities = build_identities(&log);
    for entry in &log {
        let chat = chat_entry_for_log_entry(entry, &identities, false);
        assert_eq!(chat.origin, entry.origin());
        if chat.origin == Human {
            assert_eq!(chat.from, "user", "{entry:?}");
        }
    }
}

#[test]
fn human_answers_project_one_label_in_human_and_json_views() {
    let dir = tempfile::tempdir().unwrap();
    let paths = rimz::StatePaths::under(
        rimz::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    for from in [None, Some("you"), Some("user")] {
        let answer = log_entry("claude", "receiver", TranscriptKind::Answer, from, "safe");
        rimz::transcript::append(&paths, &answer).unwrap();
    }
    let log = rimz::transcript::read_all(&paths).unwrap();
    let identities = build_identities(&log);
    let view = follow_view(
        log.iter()
            .map(|entry| render_entry_for_log_entry(entry, &identities, false))
            .collect(),
    );
    for line in selected_chat_lines(&view) {
        assert_eq!(line.from, "user");
        assert_eq!(line.origin, EntryOrigin::Human);
    }
    let mut out = anstream::StripStream::new(Vec::new());
    render_lines_to(&mut out, &view, &TimeZone::UTC, Prose::Raw).unwrap();
    let out = String::from_utf8(out.into_inner()).unwrap();
    assert!(out.contains(" user  →"), "{out}");
    assert!(
        !out.contains(" you  →") && !out.contains(" answered  →"),
        "{out}"
    );
}

#[test]
fn writer_produced_shapes_preserve_harness_classification() {
    use TranscriptKind::*;
    for (kind, from, harness) in [
        (Prompt, None, false),
        (Prompt, Some("rimz"), true),
        (Message, Some("@coder"), false),
        (SubagentReport, Some("@rimz"), true),
        (Wait, Some("@rimz"), true),
        (Assistant, None, false),
        (Ask, None, false),
        (Answer, Some(rimz::transcript::HUMAN_FROM), false),
        (Answer, Some("@coder"), false),
        (Error, None, false),
    ] {
        let entry = log_entry("claude", "receiver", kind, from, "text");
        assert_eq!(
            entry.origin() == EntryOrigin::Harness,
            harness,
            "{kind:?} {from:?}"
        );
    }
}

#[test]
fn transcript_target_channel_precedence_and_errors() {
    assert_eq!(
        scope::reconcile_transcript_channel("@codex#a", Some("a"), Some("b"), None)
            .unwrap_err()
            .to_string(),
        "target `@codex#a` names channel `#a` but --worktree names `b`"
    );
    for (inline, flag, fallback, expected) in [
        (Some("a"), Some("a"), Some("fallback"), Some("a")),
        (Some("a"), None, Some("fallback"), Some("a")),
        (None, Some("b"), Some("fallback"), Some("b")),
        (None, None, Some("fallback"), Some("fallback")),
        (None, None, None, None),
    ] {
        assert_eq!(
            scope::reconcile_transcript_channel("@codex", inline, flag, fallback).unwrap(),
            expected.map(str::to_owned)
        );
    }
    assert_eq!(
        scope::parse_transcript_target("@codex#")
            .unwrap_err()
            .to_string(),
        "channel suffix in target `@codex#` must name a channel"
    );
    for raw in ["tmux:%1", "bare-name"] {
        assert_eq!(
            scope::parse_transcript_target(raw).unwrap(),
            (raw.to_owned(), None)
        );
    }
}

fn ts(raw: &str) -> jiff::Timestamp {
    raw.parse().expect("timestamp")
}

fn agent_key() -> AgentKey {
    agent_key_for("claude", "sess-1")
}

fn agent_key_for(kind: &str, session_id: &str) -> AgentKey {
    (
        AgentKind::new_unchecked(kind),
        AgentSessionId::from(session_id),
    )
}

fn render_entry(
    kind: TranscriptKind,
    from: &str,
    to: Option<&str>,
    at: &str,
    text: &str,
) -> RenderEntry {
    RenderEntry {
        source: LineSource::Log {
            kind,
            agent: agent_key(),
            sender: None,
            id: None,
            opener_hidden: false,
        },
        chat: ChatLine {
            from: from.to_owned(),
            origin: if from == "user" {
                EntryOrigin::Human
            } else {
                EntryOrigin::Agent
            },
            to: to.map(ToOwned::to_owned),
            at: Some(ts(at)),
            delivered_at: None,
            text: text.to_owned(),
            message_id: None,
            reply_to: Vec::new(),
            error: kind == TranscriptKind::Error,
            questions: Vec::new(),
            answers: Vec::new(),
            stage: None,
        },
    }
}

fn with_agent(mut entry: RenderEntry, agent: AgentKey) -> RenderEntry {
    if let LineSource::Log { agent: key, .. } = &mut entry.source {
        *key = agent;
    }
    entry
}

fn entry(at: &str, text: &str) -> RenderEntry {
    render_entry(TranscriptKind::Prompt, "user", Some("@claude"), at, text)
}

fn assistant_entry(at: &str, text: &str) -> RenderEntry {
    render_entry(TranscriptKind::Assistant, "@claude", None, at, text)
}

fn ask_entry(at: &str, text: &str) -> RenderEntry {
    render_entry(TranscriptKind::Ask, "@claude", None, at, text)
}

fn answer_entry(at: &str, text: &str) -> RenderEntry {
    render_entry(TranscriptKind::Answer, "user", Some("@claude"), at, text)
}

fn message_id(index: u64) -> String {
    format!("msg_{index:016x}")
}

fn linked(mut entry: RenderEntry, id: Option<u64>, parents: &[u64]) -> RenderEntry {
    entry.chat.message_id = id.map(message_id);
    entry.chat.reply_to = parents.iter().copied().map(message_id).collect();
    entry
}

fn ask_option(label: &str) -> AskOption {
    AskOption::from(label.to_owned())
}

fn described_ask_option(label: &str, description: &str) -> AskOption {
    AskOption {
        label: label.to_owned(),
        description: Some(description.to_owned()),
        caution: None,
    }
}

fn render(entries: &[RenderEntry], today: Date) -> String {
    render_with_archive(entries, 0, today)
}

fn render_with_archive(entries: &[RenderEntry], archive_prefix: usize, today: Date) -> String {
    let tz = TimeZone::get("America/New_York").expect("timezone");
    let mut out = anstream::StripStream::new(Vec::new());
    render_chat_to(&mut out, None, entries, archive_prefix, &tz, today).expect("render");
    String::from_utf8(out.into_inner()).expect("utf8")
}

fn render_raw(entries: &[RenderEntry], today: Date) -> String {
    let tz = TimeZone::get("America/New_York").expect("timezone");
    let mut out = Vec::new();
    render_chat_to(&mut out, None, entries, 0, &tz, today).expect("render");
    String::from_utf8(out).expect("utf8")
}

fn render_threaded(entries: &[RenderEntry], today: Date) -> String {
    render_threaded_with_prose(entries, today, Prose::Raw)
}

fn render_threaded_with_prose(entries: &[RenderEntry], today: Date, prose: Prose) -> String {
    let tz = TimeZone::get("America/New_York").expect("timezone");
    let display = assemble_threads(entries, 0, false);
    let mut out = anstream::StripStream::new(Vec::new());
    render_display_chat_to(&mut out, None, &display, &tz, today, prose).expect("render");
    String::from_utf8(out.into_inner()).expect("utf8")
}

#[test]
fn thread_assembly_expands_interleaved_components_in_place() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "root a"), Some(1), &[]),
        linked(entry("2026-06-28T04:01:00Z", "root b"), Some(2), &[]),
        linked(
            assistant_entry("2026-06-28T04:02:00Z", "reply a"),
            None,
            &[1],
        ),
        linked(
            assistant_entry("2026-06-28T04:03:00Z", "reply b"),
            None,
            &[2],
        ),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert_eq!(
        display
            .iter()
            .map(|entry| entry.entry.chat.text.as_str())
            .collect::<Vec<_>>(),
        vec!["root a", "reply a", "root b", "reply b"]
    );
    assert!(display[0].lane.is_margin());
    assert!(!display[1].lane.is_margin());
    assert!(display[2].lane.is_margin());
    assert!(!display[3].lane.is_margin());
}

#[test]
fn hand_off_roots_a_new_thread_and_reply_back_continues_it() {
    let entries = vec![
        linked(
            render_entry(
                TranscriptKind::Message,
                "@planner",
                Some("@coder"),
                "2026-06-28T04:00:00Z",
                "plan",
            ),
            Some(1),
            &[],
        ),
        linked(
            render_entry(
                TranscriptKind::Message,
                "@coder",
                Some("@reviewer"),
                "2026-06-28T04:01:00Z",
                "review",
            ),
            Some(2),
            &[1],
        ),
        linked(
            render_entry(
                TranscriptKind::Assistant,
                "@coder",
                None,
                "2026-06-28T04:02:00Z",
                "implemented and committed",
            ),
            None,
            &[1],
        ),
        linked(
            render_entry(
                TranscriptKind::Message,
                "@reviewer",
                Some("@coder"),
                "2026-06-28T04:03:00Z",
                "clear to PR",
            ),
            Some(3),
            &[2],
        ),
        linked(
            render_entry(
                TranscriptKind::Assistant,
                "@coder",
                None,
                "2026-06-28T04:04:00Z",
                "PR opened",
            ),
            None,
            &[3],
        ),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert_eq!(
        display
            .iter()
            .map(|entry| entry.entry.chat.text.as_str())
            .collect::<Vec<_>>(),
        vec![
            "plan",
            "implemented and committed",
            "review",
            "clear to PR",
            "PR opened"
        ]
    );
    assert!(display[0].lane.is_margin());
    assert!(!display[1].lane.is_margin());
    assert!(display[2].lane.is_margin());
    assert!(!display[3].lane.is_margin());
    assert!(!display[4].lane.is_margin());
    assert_eq!(display[0].block, 0);
    assert_eq!(display[1].block, 0);
    assert_eq!(display[2].block, 1);
    assert_eq!(display[3].block, 1);
    assert_eq!(display[4].block, 1);
}

#[test]
fn message_to_third_party_after_user_prompt_stays_at_margin() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "fix this"), Some(1), &[]),
        linked(
            render_entry(
                TranscriptKind::Message,
                "@coder",
                Some("@reviewer"),
                "2026-06-28T04:01:00Z",
                "review",
            ),
            Some(2),
            &[1],
        ),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert!(display[0].lane.is_margin());
    assert!(display[1].lane.is_margin());
}

#[test]
fn reply_back_matches_base_handles_across_channels() {
    let entries = vec![
        linked(
            render_entry(
                TranscriptKind::Message,
                "@coder#feat-a",
                Some("@reviewer#feat-a"),
                "2026-06-28T04:00:00Z",
                "review",
            ),
            Some(1),
            &[],
        ),
        linked(
            render_entry(
                TranscriptKind::Message,
                "@reviewer",
                Some("@coder"),
                "2026-06-28T04:01:00Z",
                "clear to PR",
            ),
            Some(2),
            &[1],
        ),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert!(display[0].lane.is_margin());
    assert!(!display[1].lane.is_margin());
    assert_eq!(display[1].block, display[0].block);
}

#[test]
fn multi_parent_turn_joins_later_opener_and_orphans_stay_flat() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "first"), Some(1), &[]),
        linked(entry("2026-06-28T04:01:00Z", "second"), Some(2), &[]),
        linked(
            assistant_entry("2026-06-28T04:02:00Z", "combined"),
            None,
            &[1, 2],
        ),
        linked(
            assistant_entry("2026-06-28T04:03:00Z", "missing parent"),
            None,
            &[99],
        ),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert_eq!(display[0].entry.chat.text, "first");
    assert!(display[0].lane.is_margin());
    assert_eq!(display[1].entry.chat.text, "second");
    assert!(display[1].lane.is_margin());
    assert!(!display[2].lane.is_margin());
    assert_eq!(display[2].block, display[1].block);
    assert_ne!(display[0].block, display[1].block);
    assert_eq!(display[3].entry.chat.text, "missing parent");
    assert!(display[3].lane.is_margin());
}

#[test]
fn parked_exchange_keeps_messages_and_flips_in_time_order() {
    use TranscriptKind::{Assistant, Message};

    // The closing exchanges in transcript-stamps-evidence/chan.json, with
    // h52h's queue creation time restored instead of its delivery stamp.
    let mut entries = [
        (
            Message,
            "@coder",
            Some("@reviewer"),
            "2026-09-21T04:39:46.742325043Z",
            "gqg6",
            Some(1),
            vec![],
        ),
        (
            Message,
            "@reviewer",
            Some("@coder"),
            "2026-09-21T04:41:13Z",
            "h52h",
            Some(2),
            vec![1],
        ),
        (
            Assistant,
            "@reviewer",
            None,
            "2026-09-21T04:41:14.591220272Z",
            "reviewer 12:41",
            None,
            vec![1],
        ),
        (
            Message,
            "@coder",
            Some("@reviewer"),
            "2026-09-21T04:45:11.171345901Z",
            "i23",
            Some(3),
            vec![],
        ),
        (
            Assistant,
            "@coder",
            None,
            "2026-09-21T04:45:49.002601555Z",
            "coder 12:45",
            None,
            vec![2],
        ),
        (
            Assistant,
            "@reviewer",
            None,
            "2026-09-21T04:45:49.772529339Z",
            "reviewer 12:45",
            None,
            vec![3],
        ),
        (
            Message,
            "@coder",
            Some("@reviewer"),
            "2026-09-21T04:45:50.295043556Z",
            "i647",
            Some(4),
            vec![2],
        ),
        (
            Message,
            "@reviewer",
            Some("@coder"),
            "2026-09-21T04:46:25.357667315Z",
            "ib5r",
            Some(5),
            vec![4],
        ),
        (
            Assistant,
            "@reviewer",
            None,
            "2026-09-21T04:46:27.644051096Z",
            "reviewer 12:46",
            None,
            vec![4],
        ),
        (
            Assistant,
            "@coder",
            None,
            "2026-09-21T04:46:39.809624633Z",
            "coder 12:46",
            None,
            vec![5],
        ),
    ]
    .into_iter()
    .map(|(kind, from, to, at, text, id, parents)| {
        linked(render_entry(kind, from, to, at, text), id, &parents)
    })
    .collect::<Vec<_>>();
    entries[1].chat.delivered_at = Some(ts("2026-09-21T04:45:26.396469321Z"));
    entries.push(flip_entry(
        "2026-09-21T04:39:52.64626633Z",
        "coder",
        Some("Implement"),
        "Reflect",
        Some("reflect"),
    ));
    entries.push(flip_entry(
        "2026-09-21T04:45:14.791312157Z",
        "coder",
        Some("Reflect"),
        "Done",
        Some("done"),
    ));
    entries.sort_by_key(|entry| entry.chat.arrived_at());

    let display = assemble_threads(&entries, 0, false);
    assert_eq!(
        display
            .iter()
            .map(|line| (
                line.entry.chat.text.as_str(),
                line.block,
                line.lane.is_margin()
            ))
            .collect::<Vec<_>>(),
        [
            ("gqg6", 0, true),
            ("reflect", 0, true),
            ("reviewer 12:41", 0, false),
            ("i23", 3, true),
            ("done", 3, true),
            ("reviewer 12:45", 3, false),
            ("h52h", 5, true),
            ("coder 12:45", 5, false),
            ("i647", 5, false),
            ("ib5r", 5, false),
            ("reviewer 12:46", 5, false),
            ("coder 12:46", 5, false),
        ]
    );
    let ordered_times = display
        .iter()
        .filter(|line| {
            line.entry.is_stage()
                || matches!(
                    line.entry.kind(),
                    Some(
                        TranscriptKind::Prompt
                            | Message
                            | TranscriptKind::SubagentReport
                            | TranscriptKind::Wait
                    )
                )
        })
        .map(|line| line.entry.chat.arrived_at().expect("timestamp"))
        .collect::<Vec<_>>();
    assert!(ordered_times.windows(2).all(|pair| pair[0] <= pair[1]));

    // A cut landing on an attached flip widens back to the message that opened
    // the thread, not to the flip, which is itself at the margin.
    let mut tail = display.clone();
    keep_last_blocks(&mut tail, Some(8));
    assert_eq!(
        tail.iter()
            .map(|line| line.entry.chat.text.as_str())
            .collect::<Vec<_>>(),
        [
            "i23",
            "done",
            "reviewer 12:45",
            "h52h",
            "coder 12:45",
            "i647",
            "ib5r",
            "reviewer 12:46",
            "coder 12:46",
        ]
    );

    let mut out = anstream::StripStream::new(Vec::new());
    render_display_chat_to(
        &mut out,
        None,
        &display,
        &TimeZone::get("Asia/Singapore").expect("timezone"),
        Date::new(2026, 9, 21).expect("date"),
        Prose::Raw,
    )
    .expect("render");
    let rendered = String::from_utf8(out.into_inner()).expect("utf8");
    assert!(rendered.contains("12:41 · delivered 12:45"), "{rendered}");
    let mut preceding = 0;
    for text in [
        "gqg6",
        "reviewer 12:41",
        "i23",
        "reviewer 12:45",
        "h52h",
        "coder 12:45",
        "i647",
        "ib5r",
        "reviewer 12:46",
        "coder 12:46",
    ] {
        let position = rendered.find(text).expect("rendered entry");
        assert!(position >= preceding, "{rendered}");
        preceding = position;
    }
}

#[test]
fn answers_do_not_split_threads_and_forward_parents_stay_unattached() {
    let entries = vec![
        linked(ask_entry("2026-06-28T04:00:00Z", "first"), Some(1), &[]),
        linked(
            render_entry(
                TranscriptKind::Message,
                "@coder",
                Some("@reviewer"),
                "2026-06-28T04:01:00Z",
                "second",
            ),
            Some(2),
            &[],
        ),
        linked(
            answer_entry("2026-06-28T04:02:00Z", "answer first"),
            None,
            &[1],
        ),
        linked(
            render_entry(
                TranscriptKind::Message,
                "@reviewer",
                Some("@coder"),
                "2026-06-28T04:03:00Z",
                "reply second",
            ),
            Some(3),
            &[2],
        ),
        linked(
            assistant_entry("2026-06-28T04:04:00Z", "future output"),
            None,
            &[4],
        ),
        linked(
            answer_entry("2026-06-28T04:05:00Z", "future answer"),
            None,
            &[4],
        ),
        linked(entry("2026-06-28T04:06:00Z", "future prompt"), Some(4), &[]),
    ];
    let display = assemble_threads(&entries, 0, false);
    assert_eq!(
        display
            .iter()
            .map(|line| (line.entry.chat.text.as_str(), line.block))
            .collect::<Vec<_>>(),
        [
            ("first", 0),
            ("answer first", 0),
            ("second", 1),
            ("reply second", 1),
            ("future output", 4),
            ("future answer", 5),
            ("future prompt", 6),
        ]
    );
}

#[test]
fn unlinked_turn_outputs_join_the_latest_opener_for_their_agent() {
    let other_agent_output = with_agent(
        assistant_entry("2026-06-28T04:05:00Z", "other agent"),
        agent_key_for("codex", "sess-2"),
    );
    let entries = vec![
        entry("2026-06-28T04:00:00Z", "first prompt"),
        assistant_entry("2026-06-28T04:01:00Z", "first reply"),
        entry("2026-06-28T04:02:00Z", "second prompt"),
        ask_entry("2026-06-28T04:03:00Z", "second output"),
        render_entry(
            TranscriptKind::Error,
            "@claude",
            None,
            "2026-06-28T04:04:00Z",
            "second error",
        ),
        other_agent_output,
    ];

    let display = assemble_threads(&entries, 0, false);

    assert_eq!(
        display
            .iter()
            .map(|entry| entry.entry.chat.text.as_str())
            .collect::<Vec<_>>(),
        vec![
            "first prompt",
            "first reply",
            "second prompt",
            "second output",
            "second error",
            "other agent"
        ]
    );
    assert!(display[0].lane.is_margin());
    assert!(!display[1].lane.is_margin());
    assert!(display[2].lane.is_margin());
    assert!(!display[3].lane.is_margin());
    assert!(!display[4].lane.is_margin());
    assert!(display[5].lane.is_margin());
    assert_eq!(display[0].block, display[1].block);
    assert_eq!(display[2].block, display[3].block);
    assert_eq!(display[2].block, display[4].block);
    assert_ne!(display[0].block, display[2].block);
}

#[test]
fn flat_and_last_apply_to_display_order() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "root a"), Some(1), &[]),
        linked(entry("2026-06-28T04:01:00Z", "root b"), Some(2), &[]),
        linked(
            assistant_entry("2026-06-28T04:02:00Z", "reply a"),
            None,
            &[1],
        ),
        linked(
            assistant_entry("2026-06-28T04:03:00Z", "reply b"),
            None,
            &[2],
        ),
    ];

    let flat = assemble_threads(&entries, 0, true);
    assert_eq!(
        flat.iter()
            .map(|entry| entry.entry.chat.text.as_str())
            .collect::<Vec<_>>(),
        vec!["root a", "root b", "reply a", "reply b"]
    );

    let mut threaded = assemble_threads(&entries, 0, false);
    keep_last_blocks(&mut threaded, Some(3));
    assert_eq!(
        threaded
            .iter()
            .map(|entry| entry.entry.chat.text.as_str())
            .collect::<Vec<_>>(),
        vec!["root a", "reply a", "root b", "reply b"]
    );

    let mut boundary_tail = assemble_threads(&entries, 0, false);
    keep_last_blocks(&mut boundary_tail, Some(2));
    assert_eq!(
        boundary_tail
            .iter()
            .map(|entry| entry.entry.chat.text.as_str())
            .collect::<Vec<_>>(),
        vec!["root b", "reply b"]
    );

    let view = RenderedChat {
        lane_label: Some("chat".to_owned()),
        channel: Some("chat".to_owned()),
        focus: None,
        entries,
        archive_prefix: 0,
        archived_hidden: 0,
        newest_archived_at: None,
        empty_message: None,
        last: Some(3),
        flat: false,
        older_omitted: false,
    };
    assert_eq!(
        selected_chat_lines(&view)
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        vec!["root a", "root b", "reply a", "reply b"],
        "JSON selection returns the display tail in chronological order"
    );
}

fn follow_view(entries: Vec<RenderEntry>) -> RenderedChat {
    RenderedChat {
        lane_label: None,
        channel: None,
        focus: None,
        entries,
        archive_prefix: 0,
        archived_hidden: 0,
        newest_archived_at: None,
        empty_message: None,
        last: None,
        flat: false,
        older_omitted: false,
    }
}

#[test]
fn follow_survives_archive_split() {
    let mut archived = follow_view(vec![
        entry("2026-06-28T04:00:00Z", "old a"),
        entry("2026-06-28T04:01:00Z", "old b"),
        entry("2026-06-28T04:02:00Z", "old c"),
    ]);
    archived.archive_prefix = 3;
    let mut cursor = FollowCursor::seed(&archived);
    let mut live = follow_view(vec![entry("2026-06-29T04:00:00Z", "live a")]);
    assert_eq!(cursor.advance(&live), vec![0]);
    live.entries.push(entry("2026-06-29T04:01:00Z", "live b"));
    assert_eq!(cursor.advance(&live), vec![1]);
    assert!(cursor.advance(&archived).is_empty());
}

#[test]
fn follow_survives_hidden_turn_removal() {
    let mut view = follow_view(vec![
        entry("2026-06-28T04:00:00Z", "a"),
        assistant_entry("2026-06-28T04:01:00Z", "b"),
        entry("2026-06-28T04:02:00Z", "c"),
    ]);
    let mut cursor = FollowCursor::seed(&view);
    let hidden = view.entries.remove(1);
    view.entries.push(entry("2026-06-28T04:03:00Z", "d"));
    assert_eq!(cursor.advance(&view), vec![2]);
    view.entries.insert(1, hidden);
    assert!(cursor.advance(&view).is_empty());
}

#[test]
fn follow_survives_out_of_order_arrival() {
    let mut view = follow_view(vec![
        entry("2026-06-28T04:00:00Z", "a"),
        entry("2026-06-28T04:02:00Z", "c"),
    ]);
    let mut cursor = FollowCursor::seed(&view);
    view.entries.insert(1, entry("2026-06-28T04:01:00Z", "b"));
    assert_eq!(cursor.advance(&view), vec![1]);
    view.entries.push(entry("2026-06-28T04:03:00Z", "d"));
    assert_eq!(cursor.advance(&view), vec![3]);
    assert!(cursor.advance(&view).is_empty());
}

#[test]
fn follow_distinguishes_stage_flips() {
    let mut view = follow_view(vec![flip_entry(
        "2026-06-28T04:00:00Z",
        "coder",
        Some("build"),
        "review",
        None,
    )]);
    let mut cursor = FollowCursor::seed(&view);
    view.entries.push(flip_entry(
        "2026-06-28T04:01:00Z",
        "coder",
        Some("build"),
        "review",
        None,
    ));
    assert_eq!(cursor.advance(&view), vec![1]);
    assert!(cursor.advance(&view).is_empty());
}

#[test]
fn follow_ignores_rendered_identity_changes() {
    let mut view = follow_view(vec![assistant_entry("2026-06-28T04:00:00Z", "a")]);
    let mut cursor = FollowCursor::seed(&view);
    view.entries[0].chat.from = "@claude#lane".to_owned();
    view.entries[0].chat.to = Some("@coder#lane".to_owned());
    if let LineSource::Log { opener_hidden, .. } = &mut view.entries[0].source {
        *opener_hidden = true;
    }
    assert!(cursor.advance(&view).is_empty());
    view.entries
        .push(assistant_entry("2026-06-28T04:01:00Z", "b"));
    assert_eq!(cursor.advance(&view), vec![1]);
}

#[test]
fn follow_distinguishes_log_entries_with_shared_timestamps() {
    let base = entry("2026-06-28T04:00:00Z", "same");
    let mut view = follow_view(vec![base.clone()]);
    let mut cursor = FollowCursor::seed(&view);
    view.entries.extend([
        with_agent(base.clone(), agent_key_for("codex", "sess-1")),
        with_agent(base.clone(), agent_key_for("claude", "sess-2")),
        assistant_entry("2026-06-28T04:00:00Z", "same"),
        entry("2026-06-28T04:01:00Z", "same"),
        entry("2026-06-28T04:00:00Z", "different"),
        linked(base.clone(), Some(1), &[]),
    ]);
    let mut delivered = base;
    delivered.chat.delivered_at = Some(ts("2026-06-28T04:02:00Z"));
    view.entries.push(delivered);
    assert_eq!(cursor.advance(&view), vec![1, 2, 3, 4, 5, 6, 7]);
    assert!(cursor.advance(&view).is_empty());
}

#[test]
fn follow_seeds_the_full_view_before_the_initial_tail() {
    let mut view = follow_view(vec![
        entry("2026-06-28T04:00:00Z", "a"),
        entry("2026-06-28T04:01:00Z", "b"),
        entry("2026-06-28T04:02:00Z", "c"),
    ]);
    let mut cursor = FollowCursor::seed(&view);
    view.last = Some(1);
    assert_eq!(selected_lines(&view).len(), 1);
    view.last = None;
    assert!(cursor.advance(&view).is_empty());
    view.entries.push(entry("2026-06-28T04:03:00Z", "d"));
    assert_eq!(cursor.advance(&view), vec![3]);
}

#[test]
fn follow_render_selects_indexes_in_display_order_with_thread_context() {
    let view = follow_view(vec![
        linked(entry("2026-06-28T04:00:00Z", "root a"), Some(1), &[]),
        linked(entry("2026-06-28T04:01:00Z", "root b"), Some(2), &[]),
        linked(
            assistant_entry("2026-06-28T04:02:00Z", "reply a"),
            None,
            &[1],
        ),
        linked(
            assistant_entry("2026-06-28T04:03:00Z", "reply b"),
            None,
            &[2],
        ),
    ]);
    let mut out = anstream::StripStream::new(Vec::new());
    render_selected_lines_to(&mut out, &view, &[1, 2, 3], &TimeZone::UTC, Prose::Raw)
        .expect("render");
    let out = String::from_utf8(out.into_inner()).expect("utf8");
    assert_eq!(
        out.lines()
            .filter(|line| line.contains("root ") || line.contains("reply "))
            .map(|line| line.trim_start_matches("│ "))
            .collect::<Vec<_>>(),
        vec!["reply a", "root b", "reply b"],
        "{out}"
    );
    assert!(out.contains("│ reply a"), "{out}");
    assert!(out.contains("│ reply b"), "{out}");
}

#[test]
fn subagent_reports_and_waits_are_json_only_and_do_not_consume_the_human_last_slot() {
    let project = tempfile::TempDir::new().expect("project tempdir");
    let (workspace, paths) = temp_workspace(&project);
    let prompt = log_entry(
        "claude",
        "receiver",
        TranscriptKind::Prompt,
        None,
        "visible prompt",
    );
    let mut report = log_entry(
        "claude",
        "receiver",
        TranscriptKind::SubagentReport,
        Some("@rimz"),
        "hidden report",
    );
    report.at = ts("2026-06-01T00:00:01Z");
    let mut wait = log_entry(
        "claude",
        "receiver",
        TranscriptKind::Wait,
        Some("@rimz"),
        "hidden wait",
    );
    wait.at = ts("2026-06-01T00:00:02Z");
    let mut system_prompt = log_entry(
        "claude",
        "receiver",
        TranscriptKind::Prompt,
        Some("rimz"),
        "hidden system prompt",
    );
    system_prompt.at = ts("2026-06-01T00:00:03Z");
    rimz::transcript::append(&paths, &prompt).expect("append prompt");
    rimz::transcript::append(&paths, &report).expect("append report");
    rimz::transcript::append(&paths, &wait).expect("append wait");
    rimz::transcript::append(&paths, &system_prompt).expect("append system prompt");

    for (flat, last) in [
        (true, None),
        (true, Some(1)),
        (false, None),
        (false, Some(1)),
    ] {
        let human = chat_view_with_mode(
            &workspace,
            &paths,
            Some("@all"),
            None,
            last,
            false,
            ViewMode {
                hidden: Hidden::for_json(false),
                flat,
                since: ts("2026-05-01T00:00:00Z"),
            },
        )
        .expect("human view");
        let human_lines = selected_lines(&human);
        assert_eq!(human_lines.len(), 1);
        assert_eq!(human_lines[0].text, "visible prompt");
        let mut out = Vec::new();
        render_lines_to(&mut out, &human, &TimeZone::UTC, Prose::Raw).expect("render human view");
        let rendered = String::from_utf8(out).expect("utf8");
        assert!(rendered.contains("visible prompt"));
        assert!(!rendered.contains("hidden report"));
        assert!(!rendered.contains("hidden wait"));
        assert!(!rendered.contains("hidden system prompt"));
    }

    let json = chat_view_with_mode(
        &workspace,
        &paths,
        Some("@all"),
        None,
        None,
        false,
        ViewMode {
            hidden: Hidden::for_json(true),
            flat: true,
            since: ts("2026-05-01T00:00:00Z"),
        },
    )
    .expect("json view");
    let lines = selected_lines(&json);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1].from, "@rimz");
    assert_eq!(lines[1].text, "hidden report");
    assert_eq!(lines[2].from, "@rimz");
    assert_eq!(lines[2].text, "hidden wait");
    assert_eq!(lines[3].text, "hidden system prompt");
    assert_eq!(lines[3].from, "rimz");
    let serialized = serde_json::to_value(&lines).unwrap();
    assert_eq!(serialized[0]["origin"], "human");
    for index in 1..4 {
        assert_eq!(serialized[index]["origin"], "harness");
    }
    assert_eq!(serialized[1]["text"], "hidden report");
    assert_eq!(serialized[2]["text"], "hidden wait");
    assert_eq!(serialized[3]["text"], "hidden system prompt");
}

#[test]
fn subagent_report_opens_the_receiving_agent_turn() {
    let entries = vec![
        render_entry(
            TranscriptKind::SubagentReport,
            "@rimz",
            Some("@claude"),
            "2026-06-28T04:00:00Z",
            "digest",
        ),
        assistant_entry("2026-06-28T04:01:00Z", "acknowledged"),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert_eq!(display[0].block, display[1].block);
    assert!(display[0].lane.is_margin());
    assert!(!display[1].lane.is_margin());
}

#[test]
fn threaded_render_puts_replies_behind_a_spine() {
    let mut root_a = render_entry(
        TranscriptKind::Message,
        "@planner",
        Some("@coder"),
        "2026-06-28T04:00:00Z",
        "handoff",
    );
    root_a = linked(root_a, Some(1), &[]);
    let root_b = linked(
        render_entry(
            TranscriptKind::Message,
            "@reviewer",
            Some("@planner"),
            "2026-06-28T04:01:00Z",
            "review",
        ),
        Some(2),
        &[],
    );
    let reply_a = linked(
        render_entry(
            TranscriptKind::Assistant,
            "@coder",
            None,
            "2026-06-29T04:02:00Z",
            "question",
        ),
        None,
        &[1],
    );
    let reply_b = linked(
        render_entry(
            TranscriptKind::Assistant,
            "@planner",
            None,
            "2026-06-28T04:03:00Z",
            "answer",
        ),
        None,
        &[2],
    );

    let out = render_threaded(
        &[root_a, root_b, reply_a, reply_b],
        jiff::civil::date(2026, 6, 28),
    );

    let first_root = out.find("handoff").unwrap();
    let first_reply = out.find("│ @coder").unwrap();
    let second_root = out.find("review").unwrap();
    assert!(
        first_root < first_reply && first_reply < second_root,
        "{out}"
    );
    assert!(out.contains("│ question"), "{out}");
    assert!(out.contains("Jun 29 2026 · 00:02"), "{out}");
}

#[test]
fn threaded_render_formats_markdown_behind_the_spine() {
    let root = linked(
        render_entry(
            TranscriptKind::Message,
            "@planner",
            Some("@coder"),
            "2026-06-28T04:00:00Z",
            "handoff",
        ),
        Some(1),
        &[],
    );
    let reply = linked(
        render_entry(
            TranscriptKind::Assistant,
            "@coder",
            None,
            "2026-06-28T04:01:00Z",
            "**Done**\n\n- first item\n- second item",
        ),
        None,
        &[1],
    );

    let out = render_threaded_with_prose(
        &[root, reply],
        jiff::civil::date(2026, 6, 28),
        Prose::Markdown,
    );

    assert!(out.contains("│ Done"), "{out}");
    assert!(out.contains("│ • first item"), "{out}");
    assert!(out.contains("│ • second item"), "{out}");
    assert!(!out.contains("**"), "{out}");
}

fn temp_workspace(project: &tempfile::TempDir) -> (rimz::ResolvedWorkspace, rimz::StatePaths) {
    let workspace_id = rimz::WorkspaceId::from_project_root(project.path());
    let workspace = rimz::ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: project.path().to_path_buf(),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Directory,
        worktree_root: project.path().to_path_buf(),
        worktree_branch: None,
        session_name: "transcript-hidden-test".to_owned(),
        mux_hint: None,
    };
    let paths = rimz::StatePaths::under(workspace_id, project.path()).expect("state paths");
    (workspace, paths)
}

#[test]
fn harness_turn_output_hides_with_its_opener() {
    use TranscriptKind::{Ask, Assistant, Message, Prompt, SubagentReport, Wait};
    let project = tempfile::TempDir::new().expect("project tempdir");
    let (workspace, paths) = temp_workspace(&project);
    let msg = |index: u64| rimz::ids::MessageId::parse(&message_id(index)).expect("message id");
    let mut logged = Vec::new();
    let mut push = |kind, from: Option<&str>, text, id: Option<u64>, parents: &[u64]| {
        let mut entry = log_entry("claude", "receiver", kind, from, text);
        entry.at = ts(&format!("2026-06-01T00:00:{:02}Z", logged.len()));
        entry.message_id = id.map(msg);
        entry.reply_to = parents.iter().copied().map(msg).collect();
        logged.push(entry);
    };
    push(Prompt, None, "user prompt", Some(1), &[]);
    push(Assistant, None, "user reply", None, &[1]);
    push(SubagentReport, Some("@rimz"), "report", Some(2), &[]);
    push(Assistant, None, "Slice B is running", None, &[2]);
    push(Wait, Some("@rimz"), "wait", Some(3), &[]);
    push(Assistant, None, "unlinked wait reply", None, &[]);
    push(Wait, Some("@rimz"), "digest", Some(5), &[]);
    push(Ask, None, "superseded ask", None, &[5]);
    push(Assistant, None, "superseded reply", None, &[5]);
    push(Wait, Some("@rimz"), "stage", Some(4), &[]);
    push(Ask, None, "blocking ask", None, &[4]);
    push(Assistant, None, "asked reply", None, &[4]);
    push(Assistant, None, "mixed reply", None, &[2, 1]);
    push(Wait, Some("@rimz"), "unrecorded", Some(6), &[]);
    push(Ask, None, "unlinked ask", None, &[]);
    push(Assistant, None, "unlinked asked reply", None, &[]);
    push(Message, None, "senderless message", Some(7), &[]);
    push(Assistant, None, "senderless reply", None, &[7]);
    push(Prompt, Some("rimz"), "/compact", Some(8), &[]);
    push(Assistant, None, "compact reply", None, &[8]);
    for entry in &logged {
        rimz::transcript::append(&paths, entry).expect("append");
    }
    let view = |json: bool, flat: bool, last: Option<usize>| {
        chat_view_with_mode(
            &workspace,
            &paths,
            Some("@all"),
            None,
            last,
            false,
            ViewMode {
                hidden: Hidden::for_json(json),
                flat,
                since: ts("2026-05-01T00:00:00Z"),
            },
        )
        .expect("view")
    };
    let texts = |view: &RenderedChat| {
        selected_lines(view)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
    };

    for flat in [true, false] {
        let human = view(false, flat, None);
        assert_eq!(
            texts(&human),
            [
                "user prompt",
                "user reply",
                "superseded reply",
                "asked reply",
                "mixed reply",
                "unlinked ask",
                "unlinked asked reply"
            ]
        );
        let mut out = Vec::new();
        render_lines_to(&mut out, &human, &TimeZone::UTC, Prose::Raw).expect("render");
        let rendered = String::from_utf8(out).expect("utf8");
        for hidden in [
            "Slice B is running",
            "unlinked wait reply",
            "report",
            "superseded ask",
            "blocking ask",
            "senderless message",
            "senderless reply",
            "/compact",
            "compact reply",
        ] {
            assert!(!rendered.contains(hidden), "{rendered}");
        }
        assert_eq!(texts(&view(false, flat, Some(1))), ["unlinked asked reply"]);
    }
    let threaded = entries_for_view(&view(false, false, None));
    assert_eq!(threaded[0].entry.chat.text, "user prompt");
    assert_eq!(threaded[1].entry.chat.text, "user reply");
    assert_eq!(threaded[0].block, threaded[1].block);
    // Unlinked output of a hidden opener's turn never falls back to the user prompt.
    for unlinked in ["unlinked ask", "unlinked asked reply"] {
        let line = threaded
            .iter()
            .find(|line| line.entry.chat.text == unlinked)
            .expect("unlinked line");
        assert_ne!(line.block, threaded[0].block, "{unlinked}");
    }
    // JSON keeps harness turns; only the superseded asks dedup.
    assert_eq!(texts(&view(true, true, None)).len(), logged.len() - 2);
}

#[test]
fn turn_openers_resolve_reply_to_then_fall_back() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "first"), Some(1), &[]),
        entry("2026-06-28T04:01:00Z", "second"),
        linked(assistant_entry("2026-06-28T04:02:00Z", "link"), None, &[1]),
        assistant_entry("2026-06-28T04:03:00Z", "fallback"),
        linked(assistant_entry("2026-06-28T04:04:00Z", "lost"), None, &[9]),
    ];

    assert_eq!(
        turn_openers(&entries),
        [vec![], vec![], vec![0], vec![1], vec![]]
    );
}

#[test]
fn recorded_harness_prompt_does_not_steal_unlinked_reply_from_typed_opener() {
    use TranscriptKind::{Assistant, Prompt};
    let project = tempfile::TempDir::new().expect("project tempdir");
    let (workspace, paths) = temp_workspace(&project);
    let msg = |index: u64| rimz::ids::MessageId::parse(&message_id(index)).expect("message id");
    let mut logged = Vec::new();
    let mut push = |kind, from: Option<&str>, text, id: Option<u64>, parents: &[u64]| {
        let mut entry = log_entry("antigravity", "receiver", kind, from, text);
        entry.at = ts(&format!("2026-06-01T00:00:{:02}Z", logged.len()));
        entry.message_id = id.map(msg);
        entry.reply_to = parents.iter().copied().map(msg).collect();
        logged.push(entry);
    };
    // Typed human opener (no message_id) -> mid-turn harness continue (with message_id) -> reply.
    push(Prompt, None, "typed task", None, &[]);
    push(Prompt, Some("rimz"), "continue", Some(2), &[]);
    push(Assistant, None, "ALL_STEPS_DONE", None, &[]);
    // Unrecorded harness prompt (no message_id, e.g. loop launch) still owns its unlinked reply.
    push(Prompt, Some("rimz"), "loop launch", None, &[]);
    push(Assistant, None, "loop reply", None, &[]);
    for entry in &logged {
        rimz::transcript::append(&paths, entry).expect("append");
    }

    let view = |json: bool, flat: bool, last: Option<usize>| {
        chat_view_with_mode(
            &workspace,
            &paths,
            Some("@all"),
            None,
            last,
            false,
            ViewMode {
                hidden: Hidden::for_json(json),
                flat,
                since: ts("2026-05-01T00:00:00Z"),
            },
        )
        .expect("view")
    };
    let texts = |view: &RenderedChat| {
        selected_lines(view)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
    };

    for (label, flat, last) in [
        ("transcript", false, None),
        ("transcript --flat", true, None),
        ("transcript -n 6", false, Some(6)),
    ] {
        let human = view(false, flat, last);
        assert_eq!(
            texts(&human),
            ["typed task", "ALL_STEPS_DONE"],
            "{label}: final reply must show and harness entries stay hidden"
        );
    }
    let threaded = entries_for_view(&view(false, false, None));
    assert_eq!(threaded[0].block, threaded[1].block);
    // JSON keeps the mid-turn continue and loop entries verbatim.
    assert_eq!(
        texts(&view(true, true, None)),
        [
            "typed task",
            "continue",
            "ALL_STEPS_DONE",
            "loop launch",
            "loop reply"
        ]
    );
}

fn flip_entry(at: &str, by: &str, from: Option<&str>, to: &str, note: Option<&str>) -> RenderEntry {
    let flip = rimz::harness::team_stage::StageSignal {
        team: "forge".to_owned(),
        instance: "forge#chat"
            .parse::<rimz::ids::TeamInstanceId>()
            .unwrap()
            .to_owned(),
        to: to.to_owned(),
        by: by.to_owned(),
        board: "/tmp/blackboard.md".into(),
        at: ts(at),
        from: from.map(ToOwned::to_owned),
        owner: Some("coder".to_owned()),
        note: note.map(ToOwned::to_owned),
    };
    render_entry_for_flip(&flip, false)
}

#[test]
fn flip_attaches_to_flippers_latest_line_within_window() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "brief"), Some(1), &[]),
        linked(assistant_entry("2026-06-28T04:01:00Z", "done"), None, &[1]),
        flip_entry(
            "2026-06-28T04:02:00Z",
            "claude",
            Some("Explore"),
            "Plan",
            None,
        ),
        flip_entry(
            "2026-06-28T04:10:00Z",
            "claude",
            Some("Plan"),
            "Implement",
            None,
        ),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert_eq!(
        display[2].entry.chat.stage.as_ref().map(|s| s.to.as_str()),
        Some("Plan")
    );
    assert_eq!(display[2].block, display[1].block);
    assert_eq!(display[2].lane, display[1].lane);
    assert!(!display[2].lane.is_margin());
    assert_ne!(display[3].block, display[1].block);
    assert!(display[3].lane.is_margin());
}

#[test]
fn flip_opens_at_the_margin_when_its_thread_is_not_current() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "brief"), Some(1), &[]),
        linked(assistant_entry("2026-06-28T04:01:00Z", "done"), None, &[1]),
        // Another agent's exchange takes over the conversation in between.
        linked(
            render_entry(
                TranscriptKind::Message,
                "@reviewer",
                Some("@planner"),
                "2026-06-28T04:02:00Z",
                "other lane",
            ),
            Some(2),
            &[],
        ),
        flip_entry(
            "2026-06-28T04:03:00Z",
            "claude",
            Some("Explore"),
            "Plan",
            Some("plan ready"),
        ),
    ];

    let display = assemble_threads(&entries, 0, false);

    assert_eq!(
        display
            .iter()
            .map(|line| (line.entry.chat.text.as_str(), line.lane.is_margin()))
            .collect::<Vec<_>>(),
        [
            ("brief", true),
            ("done", false),
            ("other lane", true),
            ("plan ready", true),
        ]
    );
    assert_ne!(display[3].block, display[1].block);
    assert_ne!(display[3].block, display[2].block);
}

#[test]
fn flip_renders_as_glyph_line_inside_block() {
    let entries = vec![
        linked(entry("2026-06-28T04:00:00Z", "brief"), Some(1), &[]),
        linked(assistant_entry("2026-06-28T04:01:00Z", "done"), None, &[1]),
        flip_entry(
            "2026-06-28T04:02:00Z",
            "claude",
            Some("Explore"),
            "Plan",
            Some("notes written\nsecond line"),
        ),
        flip_entry(
            "2026-06-28T04:10:00Z",
            "claude",
            Some("Plan"),
            "Implement",
            None,
        ),
        flip_entry("2026-06-28T04:20:00Z", "user", None, "Explore", Some("go")),
        flip_entry(
            "2026-06-28T04:21:00Z",
            "user",
            Some("Explore"),
            "Explore",
            None,
        ),
    ];

    let out = render_threaded(&entries, jiff::civil::date(2026, 6, 28));

    assert_eq!(
        out,
        concat!(
            " user  → @claude  00:00\n",
            "brief\n",
            "│\n",
            "│ @claude  00:01\n",
            "│ done\n",
            "│ ⇢ Explore → Plan  00:02  notes written\n",
            "│   second line\n",
            "\n",
            "@claude  00:10\n",
            "⇢ Plan → Implement\n",
            "\n",
            " user   00:20\n",
            "⇢ Explore · opened  go\n",
            "⇢ Explore · re-opened  00:21\n",
        )
    );
}

#[test]
fn flip_json_carries_stage() {
    let line = flip_entry(
        "2026-06-28T04:02:00Z",
        "claude",
        Some("Explore"),
        "Plan",
        Some("note"),
    )
    .chat;

    let json = serde_json::to_value(&line).expect("json");

    assert_eq!(json["from"], "@claude");
    assert_eq!(json["text"], "note");
    assert_eq!(json["stage"]["from"], "Explore");
    assert_eq!(json["stage"]["to"], "Plan");
    assert_eq!(json["stage"]["by"], "claude");
    assert!(json.get("to").is_none());
}

fn known_workspace(root: &str) -> rimz::workspace::KnownWorkspace {
    rimz::workspace::KnownWorkspace {
        workspace_id: rimz::WorkspaceId::from_project_root(std::path::Path::new(root)),
        project_root: root.into(),
        session_name: root.to_owned(),
        dir_name: rimz::ids::WorkspaceDirName::parse("repo-f89e").unwrap(),
        rimz_bin: None,
        updated_at: jiff::Timestamp::UNIX_EPOCH,
    }
}

#[test]
fn channel_home_prefers_current_then_one_known_workspace() {
    assert!(matches!(
        channel_home("x", true, vec![known_workspace("/a")]).unwrap(),
        ChannelHome::Current
    ));
    assert!(matches!(
        channel_home("x", false, Vec::new()).unwrap(),
        ChannelHome::Current
    ));
    assert!(matches!(
        channel_home("x", false, vec![known_workspace("/a")]).unwrap(),
        ChannelHome::Elsewhere(known) if known.project_root == std::path::Path::new("/a")
    ));
    assert_eq!(
        channel_home(
            "x",
            false,
            vec![known_workspace("/a"), known_workspace("/b")]
        )
        .unwrap_err()
        .to_string(),
        "#x has conversations in several workspaces: /a, /b; run from one of them or pass --root <path>"
    );
}

#[test]
fn requested_channel_reads_target_then_worktree_flag() {
    for (target, worktree, expected) in [
        (Some("#chat"), None, Some("chat")),
        (Some("@codex#chat"), Some("other"), Some("chat")),
        (Some("@all#chat"), None, Some("chat")),
        (Some("@codex"), Some("flag"), Some("flag")),
        (None, Some("flag"), Some("flag")),
        (Some("@codex"), None, None),
        (Some("#"), None, None),
    ] {
        assert_eq!(
            requested_channel(target, worktree).as_deref(),
            expected,
            "{target:?} {worktree:?}"
        );
    }
}

fn log_entry(
    kind: &str,
    session_id: &str,
    entry: TranscriptKind,
    from: Option<&str>,
    text: &str,
) -> TranscriptEntry {
    let mut entry = TranscriptEntry::new(
        ts("2026-06-01T00:00:00Z"),
        AgentKind::new_unchecked(kind),
        AgentSessionId::from(session_id),
        entry,
        text.to_owned(),
    );
    entry.channel = Some(rimz::ids::LaneName::dashed("chat"));
    entry.from = from.map(ToOwned::to_owned);
    entry
}

fn transcript_paths() -> (tempfile::TempDir, rimz::StatePaths) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(dir.path());
    let paths = rimz::StatePaths::under(workspace_id, dir.path()).expect("state paths");
    (dir, paths)
}

fn run_record(paths: &rimz::StatePaths, agent_id: Option<&str>) -> rimz::RunId {
    let mut record = rimz::store::run::RunRecord::new(
        paths.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "prompt".to_owned(),
        std::path::Path::new("/tmp/rimz-run").to_path_buf(),
    );
    record.agent_id = agent_id.map(AgentSessionId::from);
    rimz::harness::run::create(paths, &record).expect("create run");
    record.run_id
}

#[test]
fn run_target_resolves_to_bound_agent_session() {
    let (_dir, paths) = transcript_paths();
    let run_id = run_record(&paths, Some("sess-1"));

    let target = resolve_run_target(&paths, Some(run_id.as_str())).expect("resolve run target");

    assert_eq!(target.as_deref(), Some("sess-1"));
}

#[test]
fn run_target_rejects_unbound_run() {
    let (_dir, paths) = transcript_paths();
    let run_id = run_record(&paths, None);

    let err = resolve_run_target(&paths, Some(run_id.as_str())).expect_err("unbound run errors");

    assert!(
        err.to_string()
            .contains("has not bound an agent session yet"),
        "{err}"
    );
}

#[test]
fn run_target_leaves_non_run_target_unchanged() {
    let (_dir, paths) = transcript_paths();

    let target = resolve_run_target(&paths, Some("@codex#chat")).expect("resolve target");

    assert_eq!(target.as_deref(), Some("@codex#chat"));
}

fn transcript_entry(
    entry: TranscriptKind,
    text: &str,
    at: &str,
) -> rimz::transcript::TranscriptEntry {
    let mut entry = rimz::transcript::TranscriptEntry::new(
        jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60)
            + (ts(at) - ts("2026-06-01T00:00:00Z")),
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("sess-1"),
        entry,
        text.to_owned(),
    );
    entry.questions = vec![rimz::transcript::AskQuestion {
        question: "Choose path?".to_owned(),
        options: vec![ask_option("safe"), ask_option("fast")],
        multi_select: false,
        has_option_previews: false,
    }];
    entry
}

fn waiting_agent() -> rimz::agents::AgentState {
    let waiting_since = ts("2026-06-01T00:00:00Z");
    let mut agent =
        rimz::agents::AgentState::stub("claude", "sess-1", rimz::agents::AgentStatus::Waiting);
    agent.waiting_since = Some(waiting_since);
    agent.last_activity = waiting_since;
    agent
}

#[test]
fn latest_ask_view_returns_open_ask() {
    let (_dir, paths) = transcript_paths();
    let ask = transcript_entry(TranscriptKind::Ask, "details", "2026-06-01T00:00:00Z");
    rimz::transcript::append(&paths, &ask).expect("append ask");

    let view = latest_ask_view_from_paths(&paths, &waiting_agent())
        .expect("latest ask")
        .expect("open ask");

    assert_eq!(view.title, "Choose path?");
    assert_eq!(view.body.as_deref(), Some("details"));
    assert_eq!(view.options, vec!["safe".to_owned(), "fast".to_owned()]);
}

#[test]
fn latest_ask_view_returns_none_after_later_answer() {
    let (_dir, paths) = transcript_paths();
    let ask = transcript_entry(TranscriptKind::Ask, "details", "2026-06-01T00:00:00Z");
    let answer = transcript_entry(TranscriptKind::Answer, "safe", "2026-06-01T00:00:01Z");
    rimz::transcript::append(&paths, &ask).expect("append ask");
    rimz::transcript::append(&paths, &answer).expect("append answer");

    let view = latest_ask_view_from_paths(&paths, &waiting_agent()).expect("latest ask");

    assert!(view.is_none());
}

#[test]
fn latest_ask_view_ignores_older_answer() {
    let (_dir, paths) = transcript_paths();
    let answer = transcript_entry(TranscriptKind::Answer, "safe", "2026-06-01T00:00:00Z");
    let ask = transcript_entry(TranscriptKind::Ask, "details", "2026-06-01T00:00:01Z");
    rimz::transcript::append(&paths, &answer).expect("append answer");
    rimz::transcript::append(&paths, &ask).expect("append ask");

    let view = latest_ask_view_from_paths(&paths, &waiting_agent())
        .expect("latest ask")
        .expect("open ask");

    assert_eq!(view.title, "Choose path?");
}

#[test]
fn latest_ask_view_keeps_turn_ended_reserved_pane_out_of_display() {
    let (_dir, paths) = transcript_paths();
    let mut ask = transcript_entry(TranscriptKind::Ask, "details", "2026-06-01T00:00:00Z");
    ask.kind = AgentKind::new_unchecked("codex");
    rimz::transcript::append(&paths, &ask).expect("append ask");
    let mut agent = waiting_agent();
    agent.kind = ask.kind;
    agent.context = Some(rimz::agents::AgentContext {
        turn_error: Some(rimz::agents::AgentTurnError {
            model: None,
            ended_turn: true,
            class: rimz::agents::TurnErrorClass::PausedOverloaded,
            at: agent.last_activity + jiff::SignedDuration::from_secs(1),
            label: Some("at capacity".to_owned()),
            refill_at: None,
        }),
        ..Default::default()
    });

    assert!(
        agent.is_awaiting_input(),
        "unknown mode keeps pane input reserved"
    );
    assert!(
        latest_ask_view_from_paths(&paths, &agent)
            .unwrap()
            .is_none()
    );
}

#[test]
fn latest_ask_view_skips_log_when_agent_not_waiting() {
    let (_dir, paths) = transcript_paths();
    let mut agent = waiting_agent();
    agent.status = rimz::agents::AgentStatus::Idle;

    let view = latest_ask_view_from_paths(&paths, &agent).expect("latest ask");

    assert!(view.is_none());
    assert!(!paths.transcript_dir.exists());
}

#[test]
fn dedup_keeps_answered_history_and_latest_open_ask() {
    let mut answered = transcript_entry(
        TranscriptKind::Ask,
        "answered context",
        "2026-06-01T00:00:00Z",
    );
    answered.id = Some(rimz::ids::AskId::parse("ask_0000000000000001").unwrap());
    let mut answer = transcript_entry(TranscriptKind::Answer, "safe", "2026-06-01T00:00:01Z");
    answer.id = answered.id.clone();
    let mut superseded = transcript_entry(
        TranscriptKind::Ask,
        "superseded context",
        "2026-06-01T00:00:02Z",
    );
    superseded.id = Some(rimz::ids::AskId::parse("ask_0000000000000002").unwrap());
    let mut latest = transcript_entry(
        TranscriptKind::Ask,
        "latest context",
        "2026-06-01T00:00:03Z",
    );
    latest.id = Some(rimz::ids::AskId::parse("ask_0000000000000003").unwrap());

    let entries = dedup_asks(vec![answered, answer, superseded, latest]);

    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        vec!["answered context", "safe", "latest context"]
    );
}

#[test]
fn message_entry_projects_structured_sender_and_receiver() {
    let mut entry = log_entry(
        "claude",
        "receiver",
        TranscriptKind::Message,
        Some("@planner"),
        "ship it",
    );
    entry.message_id = Some(rimz::ids::MessageId::parse("msg_0123456789abcdef").unwrap());
    entry.reply_to = vec![rimz::ids::MessageId::parse("msg_123456789abcdef0").unwrap()];
    let identities = build_identities(std::slice::from_ref(&entry));

    let chat = chat_entry_for_log_entry(&entry, &identities, false);

    assert_eq!(chat.from, "@planner");
    assert_eq!(chat.to.as_deref(), Some("@claude"));
    assert_eq!(chat.text, "ship it");
    assert_eq!(chat.message_id.as_deref(), Some("msg_0123456789abcdef"));
    assert_eq!(chat.reply_to, vec!["msg_123456789abcdef0"]);
    let json = serde_json::to_value(&chat).unwrap();
    assert_eq!(json["message_id"], "msg_0123456789abcdef");
    assert_eq!(json["reply_to"][0], "msg_123456789abcdef0");
}

#[test]
fn root_sender_keeps_its_cross_lane_suffix_in_a_scoped_transcript() {
    let mut focal = log_entry("claude", "local", TranscriptKind::Assistant, None, "local");
    focal.name = Some("planner".to_owned());
    focal.channel = Some(rimz::ids::LaneName::dashed("feature"));
    // Trunk's old spellings (`main`, the project directory's name) are other lanes.
    for sender in ["@planner#root", "@planner#main", "@planner#project"] {
        let mut sent = log_entry(
            "codex",
            "receiver",
            TranscriptKind::Message,
            Some(sender),
            "cross-lane message",
        );
        sent.channel = Some(rimz::ids::LaneName::dashed("feature"));
        let identities = build_identities(&[focal.clone(), sent.clone()]);
        let chat = chat_entry_for_log_entry(&sent, &identities, false);
        assert_eq!(chat.from, sender);
        assert!(!sender_matches_focus(
            &chat.from,
            &BTreeSet::from([entry_key(&focal)]),
            &identities,
            Some("feature")
        ));
    }
}

#[test]
fn focus_keeps_messages_sent_by_the_focal_agent() {
    let focal = log_entry("claude", "sender", TranscriptKind::Prompt, None, "start");
    let swapped = log_entry(
        "claude",
        "sender-2",
        TranscriptKind::Prompt,
        None,
        "after swap",
    );
    let namesake = log_entry("claude", "rival", TranscriptKind::Prompt, None, "rival");
    let sent = log_entry(
        "codex",
        "receiver",
        TranscriptKind::Message,
        Some("@claude"),
        "ack",
    );
    let local = log_entry("codex", "receiver", TranscriptKind::Prompt, None, "local");
    let identities = build_identities(&[focal.clone(), sent.clone()]);
    let scope = Scope {
        channel: Some("chat".to_owned()),
        focus: Some("@claude".to_owned()),
        focus_keys: Some(BTreeSet::from([entry_key(&focal)])),
        live_focus: None,
        include_channel: false,
    };

    let sent_chat = chat_entry_for_log_entry(&sent, &identities, false);
    let local_chat = chat_entry_for_log_entry(&local, &identities, false);

    assert!(entry_matches_focus(&sent, &sent_chat, &scope, &identities));
    assert!(!entry_matches_focus(
        &local,
        &local_chat,
        &scope,
        &identities
    ));

    // After a swap/molt adds a second session of the same followed agent to focus,
    // its messages to peers keep matching; a namesake outside focus blocks the match.
    let swapped_identities = build_identities(&[focal.clone(), swapped.clone(), sent.clone()]);
    let swapped_scope = Scope {
        focus_keys: Some(BTreeSet::from([entry_key(&focal), entry_key(&swapped)])),
        ..scope.clone()
    };
    let swapped_sent_chat = chat_entry_for_log_entry(&sent, &swapped_identities, false);
    assert!(
        entry_matches_focus(
            &sent,
            &swapped_sent_chat,
            &swapped_scope,
            &swapped_identities
        ),
        "messages sent by a swapped focused agent must still match focus"
    );

    let rival_identities = build_identities(&[focal.clone(), swapped, namesake, sent.clone()]);
    let rival_sent_chat = chat_entry_for_log_entry(&sent, &rival_identities, false);
    assert!(
        !entry_matches_focus(&sent, &rival_sent_chat, &swapped_scope, &rival_identities),
        "a namesake outside focus must not match by handle"
    );
}

#[test]
fn focus_and_speaker_use_petname_sender_address() {
    let mut focal = log_entry("claude", "sender", TranscriptKind::Assistant, None, "start");
    focal.name = Some("calm-fox".to_owned());
    focal.profile = Some("planner".to_owned());
    let sent = log_entry(
        "codex",
        "receiver",
        TranscriptKind::Message,
        Some("@calm-fox"),
        "ack",
    );
    let identities = build_identities(&[focal.clone(), sent.clone()]);
    let scope = Scope {
        channel: Some("chat".to_owned()),
        focus: Some("@calm-fox".to_owned()),
        focus_keys: Some(BTreeSet::from([entry_key(&focal)])),
        live_focus: None,
        include_channel: false,
    };
    let sent_chat = chat_entry_for_log_entry(&sent, &identities, false);
    assert!(entry_matches_focus(&sent, &sent_chat, &scope, &identities));
    assert_eq!(
        chat_entry_for_log_entry(&focal, &identities, false).from,
        "@calm-fox"
    );
}

#[test]
fn focus_keeps_messages_sent_with_session_id_from() {
    let mut coder = log_entry(
        "claude",
        "sess-coder",
        TranscriptKind::Assistant,
        None,
        "ready",
    );
    coder.role = Some("coder".to_owned());
    coder.channel = Some(rimz::ids::LaneName::dashed("root"));
    let mut rival = log_entry(
        "claude",
        "sess-rival",
        TranscriptKind::Assistant,
        None,
        "rival",
    );
    rival.role = Some("coder".to_owned());
    rival.channel = Some(rimz::ids::LaneName::dashed("root"));
    let mut same_lane = log_entry(
        "codex",
        "sess-reviewer",
        TranscriptKind::Message,
        Some("@sess-coder"),
        "please review",
    );
    same_lane.role = Some("reviewer".to_owned());
    same_lane.channel = Some(rimz::ids::LaneName::dashed("root"));
    let mut cross_lane = log_entry(
        "codex",
        "sess-other-reviewer",
        TranscriptKind::Message,
        Some("@sess-coder"),
        "cross-lane note",
    );
    cross_lane.role = Some("reviewer".to_owned());
    cross_lane.channel = Some(rimz::ids::LaneName::dashed("other"));

    let identities = build_identities(&[
        coder.clone(),
        rival.clone(),
        same_lane.clone(),
        cross_lane.clone(),
    ]);
    let scope = Scope {
        channel: Some("root".to_owned()),
        focus: Some("@coder".to_owned()),
        focus_keys: Some(BTreeSet::from([entry_key(&coder)])),
        live_focus: None,
        include_channel: false,
    };
    let same_lane_chat = chat_entry_for_log_entry(&same_lane, &identities, false);
    let cross_lane_chat = chat_entry_for_log_entry(&cross_lane, &identities, true);

    assert!(entry_matches_focus(
        &same_lane,
        &same_lane_chat,
        &scope,
        &identities
    ));
    assert!(sender_matches_focus(
        &cross_lane_chat.from,
        scope.focus_keys.as_ref().unwrap(),
        &identities,
        Some("other"),
    ));
    assert!(!sender_matches_focus(
        &same_lane_chat.from,
        &BTreeSet::from([entry_key(&rival)]),
        &identities,
        Some("root"),
    ));

    let without_sender_entries = build_identities(std::slice::from_ref(&same_lane));
    assert!(sender_matches_focus(
        &same_lane_chat.from,
        scope.focus_keys.as_ref().unwrap(),
        &without_sender_entries,
        Some("root"),
    ));
}

#[test]
fn session_id_from_joins_reply_thread_and_keeps_sender_brand_color() {
    let mut msg_1 = log_entry(
        "codex",
        "sess-reviewer",
        TranscriptKind::Message,
        Some("@sess-coder"),
        "ready for review",
    );
    msg_1.at = ts("2026-06-28T04:00:00Z");
    msg_1.role = Some("reviewer".to_owned());
    msg_1.channel = Some(rimz::ids::LaneName::dashed("root"));
    msg_1.message_id = Some(rimz::ids::MessageId::parse("msg_0000000000000001").unwrap());

    let mut msg_2 = log_entry(
        "claude",
        "sess-coder",
        TranscriptKind::Message,
        Some("@sess-reviewer"),
        "looks good",
    );
    msg_2.at = ts("2026-06-28T04:01:00Z");
    msg_2.role = Some("coder".to_owned());
    msg_2.channel = Some(rimz::ids::LaneName::dashed("root"));
    msg_2.message_id = Some(rimz::ids::MessageId::parse("msg_0000000000000002").unwrap());
    msg_2.reply_to = vec![rimz::ids::MessageId::parse("msg_0000000000000001").unwrap()];

    let mut msg_3 = log_entry(
        "gemini",
        "sess-tester",
        TranscriptKind::Message,
        Some("@sess-reviewer"),
        "please verify",
    );
    msg_3.at = ts("2026-06-28T04:02:00Z");
    msg_3.role = Some("tester".to_owned());
    msg_3.channel = Some(rimz::ids::LaneName::dashed("root"));
    msg_3.message_id = Some(rimz::ids::MessageId::parse("msg_0000000000000003").unwrap());
    msg_3.reply_to = vec![rimz::ids::MessageId::parse("msg_0000000000000001").unwrap()];

    let mut swapped_reply = log_entry(
        "claude",
        "sess-coder-2",
        TranscriptKind::Message,
        Some("@sess-reviewer"),
        "after swap",
    );
    swapped_reply.at = ts("2026-06-28T04:01:30Z");
    swapped_reply.role = Some("coder".to_owned());
    swapped_reply.channel = Some(rimz::ids::LaneName::dashed("root"));
    swapped_reply.message_id = Some(rimz::ids::MessageId::parse("msg_0000000000000004").unwrap());
    swapped_reply.reply_to = vec![rimz::ids::MessageId::parse("msg_0000000000000001").unwrap()];

    let log = [
        msg_1.clone(),
        msg_2.clone(),
        swapped_reply.clone(),
        msg_3.clone(),
    ];
    let identities = build_identities(&log);
    let r1 = render_entry_for_log_entry(&msg_1, &identities, false);
    let r2 = render_entry_for_log_entry(&msg_2, &identities, false);
    let r_swapped = render_entry_for_log_entry(&swapped_reply, &identities, false);
    let r3 = render_entry_for_log_entry(&msg_3, &identities, false);

    let display = assemble_threads(&[r1.clone(), r2, r_swapped, r3], 0, false);
    assert!(display[0].lane.is_margin());
    assert!(!display[1].lane.is_margin());
    assert_eq!(display[1].block, display[0].block);
    assert!(!display[2].lane.is_margin());
    assert_eq!(display[2].block, display[0].block);
    assert!(display[3].lane.is_margin());
    assert_ne!(display[3].block, display[0].block);

    let flip = flip_entry(
        "2026-06-28T04:01:00Z",
        "coder",
        Some("Implement"),
        "Review",
        Some("ready"),
    );
    let flip_display = assemble_threads(&[r1.clone(), flip], 0, false);
    assert_eq!(flip_display[1].block, flip_display[0].block);

    let tz = TimeZone::get("America/New_York").expect("timezone");
    let today = jiff::civil::date(2026, 6, 28);
    let single = flat_entries(&[r1], 0);
    let mut raw = Vec::new();
    render_display_chat_to(&mut raw, None, &single, &tz, today, Prose::Raw).expect("render");
    let raw = String::from_utf8(raw).expect("utf8");
    assert!(
        raw.contains(&render::paint(
            render::palette::identity("claude").bold(),
            "@sess-coder"
        )),
        "{raw:?}"
    );
}

#[test]
fn chat_renders_configured_zone_and_day_boundaries() {
    let today = jiff::civil::date(2026, 6, 28);
    let out = render(
        &[
            entry("2026-06-27T03:30:00Z", "late friday"),
            entry("2026-06-27T14:00:00Z", "saturday"),
            entry("2026-06-28T16:00:00Z", "today"),
        ],
        today,
    );

    let friday = out.find("  Fri, Jun 26 2026  ").expect("friday");
    let saturday = out.find("  Sat, Jun 27 2026  ").expect("saturday");
    let today = out.find("  Today  ").expect("today");
    assert!(friday < saturday);
    assert!(saturday < today);
    assert!(out.contains("23:30"));
    assert!(out.contains("10:00"));
    assert!(out.contains("12:00"));
    assert!(!out.contains("03:30:00"));
}

#[test]
fn today_only_chat_omits_day_delimiter() {
    let out = render(
        &[entry("2026-06-28T04:30:00Z", "same day")],
        jiff::civil::date(2026, 6, 28),
    );

    assert!(!out.contains("────"));
    assert!(out.contains("00:30"));
}

#[test]
fn chat_renders_speaker_headers_and_flush_left_bodies() {
    let out = render(
        &[
            entry("2026-06-28T04:00:00Z", "hello\n\nagain"),
            assistant_entry("2026-06-28T04:00:01Z", "answer"),
        ],
        jiff::civil::date(2026, 6, 28),
    );

    assert!(
        out.contains(" user  → @claude  00:00\nhello\n\nagain\n\n@claude  00:00\nanswer"),
        "{out}"
    );
    assert!(!out.contains("user:"), "{out}");
}

#[test]
fn parked_message_does_not_steal_an_earlier_turns_output() {
    let mut parked = render_entry(
        TranscriptKind::Message,
        "@reviewer",
        Some("@claude"),
        "2026-06-28T04:01:00Z",
        "parked",
    );
    parked.chat.delivered_at = Some(ts("2026-06-28T04:05:00Z"));
    // Arrival order: the parked message reaches the agent after the turn ran.
    let entries = vec![
        entry("2026-06-28T04:00:00Z", "prompt"),
        assistant_entry("2026-06-28T04:02:00Z", "output"),
        parked,
    ];
    let display = assemble_threads(&entries, 0, false);
    assert_eq!(display[0].entry.chat.text, "prompt");
    assert_eq!(display[1].entry.chat.text, "output");
    assert_eq!(display[0].block, display[1].block);
    assert_eq!(display[2].entry.chat.text, "parked");
    assert_ne!(display[0].block, display[2].block);
}

#[test]
fn message_json_uses_created_time_and_preserves_delivery() {
    let mut entry = log_entry(
        "claude",
        "receiver",
        TranscriptKind::Message,
        Some("@planner"),
        "hello",
    );
    entry.at = ts("2026-06-28T16:45:00Z");
    entry.enqueued_at = Some(ts("2026-06-28T16:41:00Z"));
    let json =
        serde_json::to_value(chat_entry_for_log_entry(&entry, &HashMap::new(), false)).unwrap();
    assert_eq!(json["at"], "2026-06-28T16:41:00Z");
    assert_eq!(json["delivered_at"], "2026-06-28T16:45:00Z");
    entry.enqueued_at = None;
    let json =
        serde_json::to_value(chat_entry_for_log_entry(&entry, &HashMap::new(), false)).unwrap();
    assert_eq!(json["at"], "2026-06-28T16:45:00Z");
    assert!(json.get("delivered_at").is_none());
    assert!(json.get("enqueued_at").is_none());
}

#[test]
fn scheduled_message_reads_where_it_was_delivered() {
    use TranscriptKind::{Assistant, Message, Prompt};
    let project = tempfile::TempDir::new().expect("project tempdir");
    let (workspace, paths) = temp_workspace(&project);
    let msg = |index: u64| rimz::ids::MessageId::parse(&message_id(index)).expect("message id");
    let push = |kind,
                from: Option<&str>,
                text,
                at: &str,
                enqueued: Option<&str>,
                id: Option<u64>,
                parents: &[u64]| {
        let mut entry = log_entry("claude", "receiver", kind, from, text);
        entry.at = ts(at);
        entry.enqueued_at = enqueued.map(ts);
        entry.message_id = id.map(msg);
        entry.reply_to = parents.iter().copied().map(msg).collect();
        rimz::transcript::append(&paths, &entry).expect("append");
    };
    // Monday's exchange, then a message sent Monday morning with `--schedule 1d`
    // and the turn it opens when it lands on Tuesday.
    push(
        Prompt,
        None,
        "monday prompt",
        "2026-06-01T12:00:00Z",
        None,
        Some(1),
        &[],
    );
    push(
        Assistant,
        None,
        "monday output",
        "2026-06-01T12:01:00Z",
        None,
        None,
        &[1],
    );
    push(
        Message,
        Some("@planner"),
        "scheduled note",
        "2026-06-02T09:00:00Z",
        Some("2026-06-01T09:00:00Z"),
        Some(2),
        &[],
    );
    push(
        Assistant,
        None,
        "tuesday output",
        "2026-06-02T09:05:00Z",
        None,
        None,
        &[2],
    );
    let view = |last| {
        chat_view_with_mode(
            &workspace,
            &paths,
            Some("@all"),
            None,
            last,
            false,
            ViewMode {
                hidden: Hidden::for_json(false),
                flat: false,
                since: ts("2026-05-01T00:00:00Z"),
            },
        )
        .expect("view")
    };
    let texts = |view: &RenderedChat| {
        selected_lines(view)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
    };

    let whole = view(None);
    assert_eq!(
        texts(&whole),
        [
            "monday prompt",
            "monday output",
            "scheduled note",
            "tuesday output"
        ]
    );
    let mut out = anstream::StripStream::new(Vec::new());
    render_lines_to(&mut out, &whole, &TimeZone::UTC, Prose::Raw).expect("render");
    let rendered = String::from_utf8(out.into_inner()).expect("utf8");
    assert!(
        rendered.contains("09:00 · delivered Tue, Jun 2 2026 · 09:00"),
        "{rendered}"
    );
    // The turn the message opened is inside the tail; a created-time order put
    // both a day earlier and cut them from it.
    assert_eq!(texts(&view(Some(2))), ["scheduled note", "tuesday output"]);
}

#[test]
fn a_message_parked_across_a_resume_stays_out_of_the_archive() {
    let mut parked = render_entry(
        TranscriptKind::Message,
        "@reviewer",
        Some("@claude"),
        "2026-06-28T04:00:00Z",
        "parked",
    );
    parked.chat.delivered_at = Some(ts("2026-06-28T04:10:00Z"));
    let entries = vec![
        entry("2026-06-28T03:50:00Z", "earlier session"),
        parked,
        assistant_entry("2026-06-28T04:11:00Z", "reply"),
    ];

    // The live agent registered at 04:05, after the message was created and
    // before it was delivered.
    let boundary = Some(ts("2026-06-28T04:05:00Z"));
    assert_eq!(archive_prefix(&entries, boundary), 1);
    assert_eq!(archive_prefix(&entries, None), entries.len());
}

#[test]
fn delivery_headers_show_waits_and_local_date_changes() {
    for (delivered, expected) in [
        ("2026-06-28T16:45:00Z", "12:41 · delivered 12:45"),
        ("2026-06-28T16:42:00Z", "12:41 · delivered 12:42"),
        ("2026-06-28T16:41:07Z", "12:41"),
        (
            "2026-06-29T04:01:00Z",
            "12:41 · delivered Mon, Jun 29 2026 · 00:01",
        ),
    ] {
        let mut parked = entry("2026-06-28T16:41:00Z", "hello");
        parked.chat.delivered_at = Some(ts(delivered));
        let out = render(&[parked], jiff::civil::date(2026, 6, 28));
        assert_eq!(out, format!(" user  → @claude  {expected}\nhello\n"));
    }
}

#[test]
fn delivery_stamp_breaks_grouping_before_and_after() {
    let mut parked = entry("2026-06-28T16:41:00Z", "parked");
    parked.chat.delivered_at = Some(ts("2026-06-28T16:45:00Z"));
    let out = render(
        &[
            entry("2026-06-28T16:40:00Z", "before"),
            parked,
            entry("2026-06-28T16:42:00Z", "after"),
        ],
        jiff::civil::date(2026, 6, 28),
    );
    assert_eq!(out.matches(" user  → @claude").count(), 3, "{out}");
    assert!(out.contains("12:41 · delivered 12:45\nparked"), "{out}");
}

#[test]
fn chat_groups_same_sender_receiver_inside_window() {
    let out = render(
        &[
            entry("2026-06-28T04:00:00Z", "first"),
            entry("2026-06-28T04:04:59Z", "second"),
            entry("2026-06-28T04:10:01Z", "third"),
        ],
        jiff::civil::date(2026, 6, 28),
    );

    assert_eq!(out.matches(" user  → @claude").count(), 2, "{out}");
    assert!(out.contains("first\nsecond"), "{out}");
}

#[test]
fn ask_continues_same_agent_block_without_a_time_window() {
    let prompt = entry("2026-06-28T03:59:00Z", "Review the rollout.");
    let assistant = assistant_entry("2026-06-28T04:00:00Z", "The safe route is staged.");
    let mut ask = ask_entry("2026-06-28T04:10:01Z", "One choice remains.");
    ask.chat.questions = vec![rimz::transcript::AskQuestion {
        question: "Choose deployment path?".to_owned(),
        options: vec![ask_option("safe"), ask_option("fast")],
        multi_select: false,
        has_option_previews: false,
    }];

    let out = render_threaded(&[prompt, assistant, ask], jiff::civil::date(2026, 6, 28));

    assert_eq!(out.matches("│ @claude  ").count(), 1, "{out}");
    assert!(
        out.contains(
            "│ The safe route is staged.\n│ One choice remains.\n│ │ Choose deployment path?"
        ),
        "{out}"
    );
}

#[test]
fn ask_context_repeated_from_preceding_message_renders_once() {
    let assistant = assistant_entry("2026-06-28T04:00:00Z", "The safe route is staged.");
    let mut ask = ask_entry("2026-06-28T04:10:01Z", "  The safe route is staged.  ");
    ask.chat.questions = vec![rimz::transcript::AskQuestion {
        question: "Choose deployment path?".to_owned(),
        options: vec![ask_option("safe"), ask_option("fast")],
        multi_select: false,
        has_option_previews: false,
    }];

    let out = render(&[assistant, ask], jiff::civil::date(2026, 6, 28));

    assert_eq!(out.matches("The safe route is staged.").count(), 1, "{out}");
    assert!(out.contains("│ Choose deployment path?"), "{out}");
}

#[test]
fn intervening_sender_breaks_ask_continuation() {
    let assistant = assistant_entry("2026-06-28T04:00:00Z", "First brief.");
    let mut other = with_agent(
        assistant_entry("2026-06-28T04:05:00Z", "Other agent."),
        agent_key_for("codex", "sess-2"),
    );
    other.chat.from = "@codex".to_owned();
    let mut ask = ask_entry("2026-06-28T04:06:00Z", "");
    ask.chat.questions = vec![rimz::transcript::AskQuestion {
        question: "Continue?".to_owned(),
        options: vec![ask_option("yes"), ask_option("no")],
        multi_select: false,
        has_option_previews: false,
    }];

    let out = render(&[assistant, other, ask], jiff::civil::date(2026, 6, 28));

    assert_eq!(out.matches("@claude  ").count(), 2, "{out}");
    assert_eq!(out.matches("@codex  ").count(), 1, "{out}");
}

#[test]
fn chat_breaks_group_on_receiver_change_and_ask_cards() {
    let mut routed = entry("2026-06-28T04:02:00Z", "to codex");
    routed.chat.to = Some("@codex".to_owned());
    let out = render(
        &[
            entry("2026-06-28T04:00:00Z", "first"),
            routed,
            ask_entry("2026-06-28T04:03:00Z", "Approve tool?"),
            entry("2026-06-28T04:04:00Z", "after ask"),
        ],
        jiff::civil::date(2026, 6, 28),
    );

    assert_eq!(out.matches(" user  →").count(), 3, "{out}");
    assert!(out.contains("│ Approve tool?\n│ ◌ unanswered"), "{out}");
}

#[test]
fn mention_painting_highlights_agents_and_channels() {
    let raw = paint_mentions_with("ping @codex in (#feat-auth). keep email@host plain", None);

    assert!(raw.contains("\u{1b}["), "{raw:?}");
    assert!(raw.contains("@codex"), "{raw}");
    assert!(raw.contains("#feat-auth"), "{raw}");
    assert!(raw.contains(&render::paint(render::palette::cool().bold(), "#feat-auth")));
    assert!(raw.contains("email@host"), "{raw}");
}

#[test]
fn structured_ask_card_folds_selected_answer_with_note() {
    let mut ask = ask_entry("2026-06-28T18:00:00Z", "I checked both paths.");
    ask.chat.questions = vec![rimz::transcript::AskQuestion {
        question: "Choose deployment path?".to_owned(),
        options: vec![
            described_ask_option("safe", "Use staged rollout with rollback ready."),
            described_ask_option("fast", "Ship immediately and monitor closely."),
        ],
        multi_select: false,
        has_option_previews: false,
    }];
    let mut answer = answer_entry("2026-06-28T18:01:00Z", "safe");
    answer.chat.answers = vec![rimz::transcript::AskAnswer {
        question: Some("Choose deployment path?".to_owned()),
        chosen: vec!["safe".to_owned()],
        note: Some("use prod window".to_owned()),
    }];

    let out = render(&[ask, answer], jiff::civil::date(2026, 6, 28));

    assert!(
        out.contains("@claude  14:00\nI checked both paths."),
        "{out}"
    );
    assert!(out.contains("│ Choose deployment path?"), "{out}");
    assert!(out.contains("│ ● safe — user · “use prod window”"), "{out}");
    assert!(
        out.contains("│     Use staged rollout with rollback ready."),
        "{out}"
    );
    assert!(out.contains("│ ○ fast"), "{out}");
    assert!(
        out.contains("│     Ship immediately and monitor closely."),
        "{out}"
    );
    assert!(!out.contains(" user  → @claude"), "{out}");

    let mut raw_ask = ask_entry("2026-06-28T18:00:00Z", "");
    raw_ask.chat.questions = vec![rimz::transcript::AskQuestion {
        question: "Choose deployment path?".to_owned(),
        options: vec![
            described_ask_option("safe", "Tell @ops before rollout."),
            ask_option("fast"),
        ],
        multi_select: false,
        has_option_previews: false,
    }];
    let mut raw_answer = answer_entry("2026-06-28T18:01:00Z", "safe");
    raw_answer.chat.answers = vec![rimz::transcript::AskAnswer {
        question: Some("Choose deployment path?".to_owned()),
        chosen: vec!["safe".to_owned()],
        note: None,
    }];
    let raw = render_raw(&[raw_ask, raw_answer], jiff::civil::date(2026, 6, 28));
    assert!(raw.contains(&render::paint(render::palette::good().bold(), "safe")));
    assert!(raw.contains(&render::paint(render::palette::faint(), "@ops")));
    assert!(!raw.contains(&render::paint(render::palette::cool().bold(), "@ops")));
}

#[test]
fn structured_ask_card_renders_other_and_multi_question_answers() {
    let mut ask = ask_entry("2026-06-28T18:00:00Z", "");
    ask.chat.questions = vec![
        rimz::transcript::AskQuestion {
            question: "Merge strategy?".to_owned(),
            options: vec![ask_option("squash"), ask_option("rebase")],
            multi_select: false,
            has_option_previews: false,
        },
        rimz::transcript::AskQuestion {
            question: "Notify team?".to_owned(),
            options: vec![ask_option("yes"), ask_option("no")],
            multi_select: false,
            has_option_previews: false,
        },
    ];
    let mut answer = answer_entry("2026-06-28T18:01:00Z", "live repro first\nyes");
    answer.chat.answers = vec![
        rimz::transcript::AskAnswer {
            question: Some("Notify team?".to_owned()),
            chosen: vec!["yes".to_owned()],
            note: None,
        },
        rimz::transcript::AskAnswer {
            question: Some("Merge strategy?".to_owned()),
            chosen: vec!["live repro first".to_owned()],
            note: None,
        },
    ];

    let out = render(&[ask, answer], jiff::civil::date(2026, 6, 28));

    assert!(out.contains("│ ● other: live repro first — user"), "{out}");
    assert!(out.contains("│\n│ Notify team?"), "{out}");
    assert!(out.contains("│ ● yes — user"), "{out}");
}

#[test]
fn text_ask_card_folds_text_answer_or_stays_unanswered() {
    let ask = ask_entry("2026-06-28T18:00:00Z", "Choose path? [safe, fast]");
    let answer = answer_entry("2026-06-28T18:01:00Z", "safe");

    let answered = render(&[ask.clone(), answer], jiff::civil::date(2026, 6, 28));
    let unanswered = render(&[ask], jiff::civil::date(2026, 6, 28));

    assert!(
        answered.contains("│ Choose path? [safe, fast]\n│ ● safe — user"),
        "{answered}"
    );
    assert!(
        unanswered.contains("│ Choose path? [safe, fast]\n│ ◌ unanswered"),
        "{unanswered}"
    );
}

#[test]
fn exit_plan_text_falls_back_to_text_card() {
    let out = render(
        &[ask_entry(
            "2026-06-28T18:00:00Z",
            "Requesting plan approval:\n\n1. Edit parser\n2. Run tests",
        )],
        jiff::civil::date(2026, 6, 28),
    );

    assert!(out.contains("│ Requesting plan approval:"), "{out}");
    assert!(out.contains("│ 1. Edit parser"), "{out}");
    assert!(out.contains("│ ◌ unanswered"), "{out}");
}

#[test]
fn question_lines_paint_mentions() {
    let mut ask = ask_entry("2026-06-28T18:00:00Z", "");
    ask.chat.questions = vec![rimz::transcript::AskQuestion {
        question: "Ask @codex about #cli-docs?".to_owned(),
        options: vec![ask_option("yes"), ask_option("no")],
        multi_select: false,
        has_option_previews: false,
    }];

    let raw = render_raw(&[ask], jiff::civil::date(2026, 6, 28));

    assert!(raw.contains(&render::paint(render::palette::cool().bold(), "@codex")));
    assert!(raw.contains(&render::paint(render::palette::cool().bold(), "#cli-docs")));
}

#[test]
fn card_lines_wrap_with_spine_and_option_hanging_indent() {
    let mut ask = ask_entry("2026-06-28T18:00:00Z", "");
    ask.chat.questions = vec![rimz::transcript::AskQuestion {
            question: "Which deployment plan should the release captain choose when the fallback window is narrow and every reviewer needs one clear sentence of context?".to_owned(),
            options: vec![
                described_ask_option(
                    "safe path with a carefully staged rollout and a rollback checkpoint before traffic moves while the on-call lead watches dashboards and keeps incident notes open",
                    "Choose this path when stakeholders need an especially detailed explanation that keeps wrapping under the option description indentation.",
                ),
                ask_option("fast path"),
            ],
            multi_select: false,
            has_option_previews: false,
        }];

    let out = render(&[ask], jiff::civil::date(2026, 6, 28));

    assert!(
        out.contains("\n│ every reviewer needs one clear sentence"),
        "{out}"
    );
    assert!(
        out.contains("\n│   the on-call lead watches dashboards"),
        "{out}"
    );
    assert!(
        out.contains("\n│     Choose this path when stakeholders need"),
        "{out}"
    );
    assert!(
        out.contains("\n│     under the option description indentation."),
        "{out}"
    );
}

fn identified_ask_entry(kind: TranscriptKind, at: &str, text: &str, id: u64) -> RenderEntry {
    let mut log = TranscriptEntry::new(ts(at), agent_key().0, agent_key().1, kind, text.to_owned());
    log.id = Some(rimz::ids::AskId::parse(&format!("ask_{id:016x}")).unwrap());
    if kind == TranscriptKind::Answer {
        log.from = Some("user".to_owned());
    }
    render_entry_for_log_entry(&log, &HashMap::new(), false)
}

fn recorded_answer_question(mut answer: RenderEntry, question: &str) -> RenderEntry {
    answer.chat.answers = vec![rimz::transcript::AskAnswer {
        question: Some(question.to_owned()),
        chosen: vec![answer.chat.text.clone()],
        note: None,
    }];
    answer
}

fn interleaved_ask_view() -> RenderedChat {
    let mut opener = linked(entry("2026-06-28T04:00:00Z", "open A"), Some(1), &[]);
    opener.chat.to = Some("@claude#alpha".to_owned());
    let mut ask = linked(
        identified_ask_entry(
            TranscriptKind::Ask,
            "2026-06-28T04:01:00Z",
            "A question?",
            1,
        ),
        None,
        &[1],
    );
    ask.chat.from = "@claude#alpha".to_owned();
    let mut other = with_agent(
        linked(entry("2026-06-28T04:02:00Z", "open B"), Some(2), &[]),
        agent_key_for("codex", "sess-2"),
    );
    other.chat.to = Some("@codex#beta".to_owned());
    let mut reply = with_agent(
        linked(
            assistant_entry("2026-06-28T04:03:00Z", "B reply"),
            None,
            &[2],
        ),
        agent_key_for("codex", "sess-2"),
    );
    reply.chat.from = "@codex#beta".to_owned();
    let mut answer = identified_ask_entry(
        TranscriptKind::Answer,
        "2026-06-28T04:04:00Z",
        "safe result",
        1,
    );
    answer.chat.to = Some("@claude#alpha".to_owned());
    follow_view(vec![opener, ask, other, reply, answer])
}

fn rendered_view(view: &RenderedChat) -> String {
    let mut out = anstream::StripStream::new(Vec::new());
    render_lines_to(&mut out, view, &TimeZone::UTC, Prose::Raw).unwrap();
    String::from_utf8(out.into_inner()).unwrap()
}

#[test]
fn multi_lane_answer_stays_inside_its_ask_block() {
    let view = interleaved_ask_view();
    let display = entries_for_view(&view);
    let ask = display
        .iter()
        .find(|entry| entry.source_index == 1)
        .unwrap();
    let answer = display
        .iter()
        .find(|entry| entry.source_index == 4)
        .unwrap();
    assert_eq!(answer.block, ask.block);
    assert_eq!(answer.lane, ask.lane);
    let out = rendered_view(&view);
    assert_eq!(out.matches("safe result").count(), 1, "{out}");
    assert!(out.contains("│ │ ● safe result — user"), "{out}");
    assert!(
        out.find("safe result").unwrap() < out.find("open B").unwrap(),
        "{out}"
    );
}

#[test]
fn tail_cut_keeps_or_drops_the_ask_and_answer_together() {
    let mut view = interleaved_ask_view();
    view.last = Some(2);
    let out = rendered_view(&view);
    assert!(
        !out.contains("A question?") && !out.contains("safe result"),
        "{out}"
    );
    assert_eq!(
        selected_chat_lines(&view)
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["open B", "B reply"]
    );
    view.last = Some(3);
    let out = rendered_view(&view);
    assert!(out.contains("│ │ ● safe result — user"), "{out}");
    assert_eq!(selected_chat_lines(&view).len(), 5);
}

#[test]
fn tail_counts_a_folded_pair_as_one_card() {
    let mut view = follow_view(vec![
        identified_ask_entry(
            TranscriptKind::Ask,
            "2026-06-28T04:00:00Z",
            "Counted question?",
            1,
        ),
        identified_ask_entry(
            TranscriptKind::Answer,
            "2026-06-28T04:01:00Z",
            "counted choice",
            1,
        ),
        entry("2026-06-28T04:02:00Z", "later prompt"),
    ]);
    view.last = Some(2);
    assert!(rendered_view(&view).contains("│ ● counted choice — user"));
    assert_eq!(selected_chat_lines(&view).len(), 3);
}

#[test]
fn default_hint_counts_cards_not_folded_answer_rows() {
    let mut view = interleaved_ask_view();
    view.last = Some(2);
    assert_eq!(
        default_bound_hint(&view, None).as_deref(),
        Some("⋯ last 2 of 4 entries · -n 0 for all")
    );
}

#[test]
fn answer_archive_flag_follows_its_ask() {
    let mut view = interleaved_ask_view();
    view.archive_prefix = 2;
    let entries = entries_for_view(&view);
    assert!(
        entries
            .iter()
            .find(|entry| entry.source_index == 4)
            .unwrap()
            .archived
    );
    let out = rendered_view(&view);
    assert!(
        out.find("safe result").unwrap() < out.find("Live ·").unwrap(),
        "{out}"
    );
}

#[test]
fn follow_answer_reprints_the_answered_ask_card() {
    let view = interleaved_ask_view();
    let mut out = anstream::StripStream::new(Vec::new());
    render_selected_lines_to(&mut out, &view, &[4], &TimeZone::UTC, Prose::Raw).unwrap();
    let out = String::from_utf8(out.into_inner()).unwrap();
    assert!(
        out.contains("A question?") && out.contains("│ │ ● safe result — user"),
        "{out}"
    );
    assert!(!out.contains("open A") && !out.contains("open B"), "{out}");
}

#[test]
fn answer_id_selects_its_ask_instead_of_the_latest_question() {
    let view = follow_view(vec![
        identified_ask_entry(
            TranscriptKind::Ask,
            "2026-06-28T04:00:00Z",
            "First question?",
            1,
        ),
        identified_ask_entry(
            TranscriptKind::Ask,
            "2026-06-28T04:01:00Z",
            "Second question?",
            2,
        ),
        identified_ask_entry(
            TranscriptKind::Answer,
            "2026-06-28T04:02:00Z",
            "first choice",
            1,
        ),
    ]);
    let out = rendered_view(&view);
    assert!(
        out.find("first choice").unwrap() < out.find("Second question?").unwrap(),
        "{out}"
    );
    assert_eq!(out.matches("first choice").count(), 1, "{out}");
}

#[test]
fn idless_answers_choose_the_latest_earlier_unanswered_ask() {
    let view = follow_view(vec![
        ask_entry("2026-06-28T04:00:00Z", "First question?"),
        ask_entry("2026-06-28T04:01:00Z", "Second question?"),
        answer_entry("2026-06-28T04:02:00Z", "second choice"),
        answer_entry("2026-06-28T04:03:00Z", "first choice"),
    ]);
    let out = rendered_view(&view);
    assert!(
        out.find("first choice").unwrap() < out.find("Second question?").unwrap(),
        "{out}"
    );
    assert!(
        out.find("second choice").unwrap() > out.find("Second question?").unwrap(),
        "{out}"
    );
}

#[test]
fn unmatched_answer_id_renders_its_own_recorded_question() {
    let view = follow_view(vec![
        identified_ask_entry(
            TranscriptKind::Ask,
            "2026-06-28T04:00:00Z",
            "Available question?",
            1,
        ),
        recorded_answer_question(
            identified_ask_entry(
                TranscriptKind::Answer,
                "2026-06-28T04:01:00Z",
                "orphan choice",
                99,
            ),
            "Missing question?",
        ),
    ]);
    let out = rendered_view(&view);
    assert!(
        out.contains("│ Available question?\n│ ◌ unanswered"),
        "{out}"
    );
    assert!(
        out.contains(" user  → @claude")
            && out.contains("│ Missing question?\n│ ● orphan choice — user"),
        "{out}"
    );
}

#[test]
fn answer_never_pairs_with_a_future_ask_or_another_id() {
    let view = follow_view(vec![
        identified_ask_entry(
            TranscriptKind::Ask,
            "2026-06-28T04:00:00Z",
            "Available question?",
            1,
        ),
        identified_ask_entry(
            TranscriptKind::Answer,
            "2026-06-28T04:01:00Z",
            "early choice",
            2,
        ),
        identified_ask_entry(
            TranscriptKind::Ask,
            "2026-06-28T04:02:00Z",
            "Future question?",
            2,
        ),
    ]);
    let out = rendered_view(&view);
    assert_eq!(out.matches("◌ unanswered").count(), 2, "{out}");
    assert!(out.contains("\nearly choice"), "{out}");
}

#[test]
fn threading_a_future_ask_earlier_does_not_make_it_an_answer_target() {
    let view = follow_view(vec![
        linked(entry("2026-06-28T04:00:00Z", "open A"), Some(1), &[]),
        with_agent(
            entry("2026-06-28T04:01:00Z", "open B"),
            agent_key_for("codex", "sess-2"),
        ),
        answer_entry("2026-06-28T04:02:00Z", "early choice"),
        linked(
            ask_entry("2026-06-28T04:03:00Z", "Future question?"),
            None,
            &[1],
        ),
    ]);
    let out = rendered_view(&view);
    assert!(
        out.contains("│ │ Future question?\n│ │ ◌ unanswered"),
        "{out}"
    );
    assert!(out.contains("\nearly choice"), "{out}");
}

#[test]
fn flat_tail_renders_the_cut_answers_recorded_question() {
    let mut view = interleaved_ask_view();
    view.entries[4] = recorded_answer_question(view.entries[4].clone(), "A question?");
    view.flat = true;
    view.last = Some(1);
    let out = rendered_view(&view);
    assert!(
        out.contains("│ A question?\n│ ● safe result — user"),
        "{out}"
    );
    assert!(!out.contains("open A") && !out.contains("open B"), "{out}");
}

#[test]
fn user_flip_after_an_answer_stays_with_the_live_conversation() {
    let mut view = interleaved_ask_view();
    view.entries.push(flip_entry(
        "2026-06-28T04:05:00Z",
        "user",
        Some("Plan"),
        "Implement",
        None,
    ));
    let entries = entries_for_view(&view);
    let flip = entries
        .iter()
        .find(|entry| entry.source_index == 5)
        .unwrap();
    let live = entries
        .iter()
        .find(|entry| entry.source_index == 2)
        .unwrap();
    assert_eq!(flip.block, live.block);
    let out = rendered_view(&view);
    assert!(
        out.find("⇢ Plan → Implement").unwrap() > out.find("open B").unwrap(),
        "{out}"
    );
}

#[test]
fn answer_without_matching_agent_ask_renders_a_card() {
    let ask = ask_entry("2026-06-28T18:00:00Z", "Native question?");
    let mut answer = with_agent(
        answer_entry("2026-06-28T18:01:00Z", "allow"),
        agent_key_for("codex", "sess-2"),
    );
    answer.chat.to = Some("@codex".to_owned());
    answer = recorded_answer_question(answer, "Lost question?");

    let out = rendered_view(&follow_view(vec![ask, answer]));

    assert!(out.contains("│ Native question?\n│ ◌ unanswered"), "{out}");
    assert!(out.contains(" user  → @codex"), "{out}");
    assert!(out.contains("│ Lost question?\n│ ● allow — user"), "{out}");
}

#[test]
fn answer_without_recorded_question_stays_plain() {
    let out = rendered_view(&follow_view(vec![answer_entry(
        "2026-06-28T18:01:00Z",
        "allow",
    )]));
    assert!(out.contains(" user  → @claude"), "{out}");
    assert!(out.contains("\nallow"), "{out}");
}

#[test]
fn timestamped_asks_advance_day_delimiter() {
    let out = render(
        &[
            entry("2026-06-27T14:00:00Z", "yesterday"),
            ask_entry("2026-06-28T16:00:00Z", "Approve tool?"),
        ],
        jiff::civil::date(2026, 6, 28),
    );

    let yesterday = out.find("  Sat, Jun 27 2026  ").expect("yesterday");
    let today = out.find("  Today  ").expect("today");
    let ask = out.find("Approve tool?").expect("ask");
    assert!(yesterday < today);
    assert!(today < ask);
}

#[test]
fn archive_prefix_renders_only_the_live_boundary() {
    let out = render_with_archive(
        &[
            entry("2026-06-28T14:00:00Z", "prior life"),
            entry("2026-06-28T15:00:00Z", "current life"),
        ],
        1,
        jiff::civil::date(2026, 6, 28),
    );

    assert!(!out.contains("History archive"), "{out}");
    assert_eq!(
        out.matches("Live · earlier today · 11:00").count(),
        1,
        "{out}"
    );
    assert!(out.contains("prior life"), "{out}");
    assert!(out.contains("current life"), "{out}");

    let all_history = render_with_archive(
        &[entry("2026-06-28T14:00:00Z", "prior life")],
        1,
        jiff::civil::date(2026, 6, 28),
    );
    assert!(!all_history.contains("History archive"), "{all_history}");
    assert!(!all_history.contains("Live ·"), "{all_history}");
}

#[test]
fn archive_prefix_zero_keeps_plain_chat_shape() {
    let out = render_with_archive(
        &[entry("2026-06-28T04:30:00Z", "same day")],
        0,
        jiff::civil::date(2026, 6, 28),
    );

    assert_eq!(out, " user  → @claude  00:30\nsame day\n");
}

#[test]
fn chat_uses_human_chips_and_agent_brand_colors() {
    let raw = render_raw(
        &[entry("2026-06-28T04:30:00Z", "hello")],
        jiff::civil::date(2026, 6, 28),
    );
    assert!(
        raw.contains(&render::paint(render::palette::human_chip(), " user ")),
        "{raw:?}"
    );
    assert!(
        raw.contains(&render::paint(
            render::palette::identity("claude").bold(),
            "@claude"
        )),
        "{raw:?}"
    );
}

#[test]
fn format_marker_when_uses_time_today_and_full_date_otherwise() {
    let tz = TimeZone::get("America/New_York").expect("timezone");
    let today = jiff::civil::date(2026, 6, 28);

    assert_eq!(
        format_marker_when(ts("2026-06-28T14:05:00Z"), &tz, today),
        "earlier today · 10:05"
    );
    assert_eq!(
        format_marker_when(ts("2026-06-27T14:05:00Z"), &tz, today),
        "Sat, Jun 27 2026"
    );
}

#[test]
fn live_boundary_uses_channel_cohort_or_focus_key() {
    let channel_a = agent_key_for("claude", "sess-a");
    let channel_b = agent_key_for("codex", "sess-b");
    let other = agent_key_for("claude", "sess-other");
    let child = agent_key_for("codex", "sess-child");
    let live = vec![
        LiveAgent {
            key: channel_a.clone(),
            channel: Some(rimz::ids::LaneName::dashed("chat")),
            registered_at: Some(ts("2026-06-01T00:03:00Z")),
            root: true,
        },
        LiveAgent {
            key: channel_b,
            channel: Some(rimz::ids::LaneName::dashed("chat")),
            registered_at: Some(ts("2026-06-01T00:02:00Z")),
            root: true,
        },
        LiveAgent {
            key: other.clone(),
            channel: Some(rimz::ids::LaneName::dashed("elsewhere")),
            registered_at: Some(ts("2026-06-01T00:01:00Z")),
            root: true,
        },
        LiveAgent {
            key: child.clone(),
            channel: Some(rimz::ids::LaneName::dashed("chat")),
            registered_at: Some(ts("2026-06-01T00:04:00Z")),
            root: false,
        },
    ];

    assert_eq!(
        live_boundary(&single_channel_scope("chat".to_owned()), &live),
        Some(ts("2026-06-01T00:02:00Z"))
    );
    assert_eq!(
        live_boundary(
            &Scope {
                channel: Some("chat".to_owned()),
                focus: Some("@claude".to_owned()),
                focus_keys: Some(BTreeSet::from([other])),
                live_focus: None,
                include_channel: false,
            },
            &live,
        ),
        Some(ts("2026-06-01T00:01:00Z"))
    );
    assert_eq!(
        live_boundary(&single_channel_scope("missing".to_owned()), &live),
        None
    );
    assert_eq!(
        live_boundary(
            &Scope {
                channel: Some("chat".to_owned()),
                focus: Some("@codex".to_owned()),
                focus_keys: Some(BTreeSet::from([child])),
                live_focus: None,
                include_channel: false,
            },
            &live,
        ),
        Some(ts("2026-06-01T00:04:00Z"))
    );
}

#[test]
fn channel_filter_matches_exact_lanes() {
    let lane = rimz::ids::LaneName::dashed;
    assert!(channel_matches(Some(&lane("root")), Some("root")));
    assert!(channel_matches(Some(&lane("root")), Some("")));
    assert!(!channel_matches(Some(&lane("main")), Some("root")));
    assert!(!channel_matches(Some(&lane("main")), Some("")));
    assert!(channel_matches(Some(&lane("main")), Some("main")));
    assert!(!channel_matches(Some(&lane("project")), Some("root")));
    assert!(!channel_matches(None, Some("root")));
    assert!(!channel_matches(Some(&lane("root")), Some("project")));
    assert!(channel_matches(Some(&lane("project")), Some("project")));
    assert!(channel_matches(
        Some(&rimz::ids::LaneName::dashed("web-token")),
        Some("web-token")
    ));
    assert!(!channel_matches(
        Some(&rimz::ids::LaneName::dashed("web-token/forge")),
        Some("web-token")
    ));
    assert!(!channel_matches(
        Some(&rimz::ids::LaneName::dashed("web-token-other/forge")),
        Some("web-token")
    ));
    assert!(!channel_matches(
        Some(&rimz::ids::LaneName::dashed("web-token/forge")),
        Some("web-token/ops")
    ));
    assert!(channel_matches(
        Some(&rimz::ids::LaneName::dashed("web-token/forge")),
        None
    ));
}

#[test]
fn child_entries_require_child_focus() {
    let parent = log_entry(
        "claude",
        "parent-session",
        TranscriptKind::Prompt,
        None,
        "parent prompt",
    );
    let mut child = log_entry(
        "codex",
        "child-session",
        TranscriptKind::Message,
        Some("@claude"),
        "launch brief",
    );
    child.parent_agent_id = Some(AgentSessionId::from("parent-session"));
    child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    let mut unstamped_child = child.clone();
    unstamped_child.parent_agent_id = None;
    unstamped_child.parent_agent_kind = None;
    unstamped_child.at = ts("2026-06-01T00:00:01Z");
    let identities = build_identities(&[parent.clone(), unstamped_child, child.clone()]);

    assert!(identities[&entry_key(&child)].child);
    assert!(!entry_in_scope(
        &child,
        &single_channel_scope("chat".to_owned()),
        &identities,
    ));
    assert!(!entry_in_scope(
        &child,
        &Scope {
            channel: Some("chat".to_owned()),
            focus: Some("@claude".to_owned()),
            focus_keys: Some(BTreeSet::from([entry_key(&parent)])),
            live_focus: None,
            include_channel: false,
        },
        &identities,
    ));
    assert!(entry_in_scope(
        &child,
        &Scope {
            channel: Some("chat".to_owned()),
            focus: Some("@codex".to_owned()),
            focus_keys: Some(BTreeSet::from([entry_key(&child)])),
            live_focus: None,
            include_channel: false,
        },
        &identities,
    ));
}

#[test]
fn matching_identities_matches_embedded_profile_by_bare_name_and_stored_name() {
    let key = agent_key_for("codex", "sess-embedded");
    let identities = HashMap::from([(
        key.clone(),
        Identity {
            base_handle: "@swift-oak".to_owned(),
            channel: None,
            name: Some("swift-oak".to_owned()),
            profile: Some("land~triager".to_owned()),
            role: None,
            last_at: ts("2026-06-01T00:00:00Z"),
            rich: true,
            child: false,
        },
    )]);
    for selector in ["triager", "@triager", "land~triager"] {
        let matched = matching_identities(selector, None, &identities);
        assert_eq!(matched.len(), 1, "{selector}");
        assert_eq!(matched[0].0, &key, "{selector}");
    }
}

#[test]
fn one_agent_human_view_shows_harness_turns_with_rimz_chip() {
    use TranscriptKind::{Assistant, Error, Message, Prompt, SubagentReport, Wait};
    let project = tempfile::TempDir::new().expect("project tempdir");
    let (workspace, paths) = temp_workspace(&project);
    let msg = |index: u64| rimz::ids::MessageId::parse(&message_id(index)).expect("message id");
    let mut logged = Vec::new();
    let mut push = |kind, from: Option<&str>, text, id: Option<u64>, parents: &[u64]| {
        let mut entry = log_entry("claude", "bold-pillar-sess", kind, from, text);
        entry.name = Some("bold-pillar".to_owned());
        entry.channel = Some(rimz::ids::LaneName::dashed("workflow-agents"));
        entry.at = ts(&format!("2026-06-01T00:00:{:02}Z", logged.len()));
        entry.message_id = id.map(msg);
        entry.reply_to = parents.iter().copied().map(msg).collect();
        logged.push(entry);
    };
    push(Prompt, Some("rimz"), "scheduled kickoff", Some(1), &[]);
    push(Assistant, None, "kickoff reply", None, &[1]);
    push(Prompt, Some("rimz"), "loop launch prompt", None, &[]);
    push(Assistant, None, "loop launch reply", None, &[]);
    push(Wait, Some("@rimz"), "shell finished", Some(2), &[]);
    push(Error, None, "provider error in wait turn", None, &[2]);
    push(SubagentReport, Some("@rimz"), "fleet digest", Some(3), &[]);
    push(Assistant, None, "digest reply", None, &[3]);
    push(
        SubagentReport,
        Some("@child"),
        "legacy child report",
        Some(4),
        &[],
    );
    push(Assistant, None, "legacy report reply", None, &[4]);
    push(
        Message,
        Some("@child"),
        "direct child message",
        Some(5),
        &[],
    );
    push(Assistant, None, "direct child reply", None, &[5]);
    for entry in &logged {
        rimz::transcript::append(&paths, entry).expect("append");
    }
    let run_id = run_record(&paths, Some("bold-pillar-sess"));

    let view = |target: Option<&str>, json: bool, flat: bool| {
        chat_view_with_mode(
            &workspace,
            &paths,
            target,
            None,
            None,
            false,
            ViewMode {
                hidden: Hidden::for_json(json),
                flat,
                since: ts("2026-05-01T00:00:00Z"),
            },
        )
        .expect("view")
    };

    for target in [
        "@bold-pillar#workflow-agents",
        "@bold-pillar-sess",
        run_id.as_str(),
    ] {
        for flat in [false, true] {
            let human = view(Some(target), false, flat);
            let texts: Vec<_> = selected_lines(&human)
                .into_iter()
                .map(|line| line.text)
                .collect();
            assert_eq!(
                texts,
                [
                    "scheduled kickoff",
                    "kickoff reply",
                    "loop launch prompt",
                    "loop launch reply",
                    "shell finished",
                    "provider error in wait turn",
                    "fleet digest",
                    "digest reply",
                    "legacy child report",
                    "legacy report reply",
                    "direct child message",
                    "direct child reply",
                ],
                "target={target} flat={flat}"
            );
            if !flat {
                let display = entries_for_view(&human);
                for (opener_text, reply_text) in [
                    ("scheduled kickoff", "kickoff reply"),
                    ("loop launch prompt", "loop launch reply"),
                    ("shell finished", "provider error in wait turn"),
                    ("fleet digest", "digest reply"),
                    ("legacy child report", "legacy report reply"),
                    ("direct child message", "direct child reply"),
                ] {
                    let opener = display
                        .iter()
                        .find(|item| item.entry.chat.text == opener_text)
                        .expect("opener");
                    let reply = display
                        .iter()
                        .find(|item| item.entry.chat.text == reply_text)
                        .expect("reply");
                    assert_eq!(
                        opener.block, reply.block,
                        "target={target}: {reply_text} should thread under {opener_text}"
                    );
                    assert!(
                        !reply.lane.is_margin(),
                        "target={target}: {reply_text} should sit behind the thread spine"
                    );
                }
            }
            let mut raw = Vec::new();
            render_lines_to(&mut raw, &human, &TimeZone::UTC, Prose::Raw).expect("render raw");
            let raw = String::from_utf8(raw).expect("utf8");
            assert!(
                raw.contains(&render::paint(render::palette::system_chip(), " rimz ")),
                "target={target} flat={flat}: missing rimz system chip:\n{raw:?}"
            );
            let mut stripped = anstream::StripStream::new(Vec::new());
            render_lines_to(&mut stripped, &human, &TimeZone::UTC, Prose::Raw)
                .expect("render stripped");
            let rendered = String::from_utf8(stripped.into_inner()).expect("utf8");
            assert_eq!(
                rendered.matches(" rimz  → @bold-pillar").count(),
                5,
                "target={target} flat={flat}: every RimZ opener should render with the rimz chip:\n{rendered}"
            );
            assert!(
                !rendered.contains(" user "),
                "target={target} flat={flat}: RimZ entry rendered as user:\n{rendered}"
            );
            assert!(
                !rendered.contains("@rimz"),
                "target={target} flat={flat}: RimZ entry rendered as @rimz handle:\n{rendered}"
            );
            assert_eq!(
                rendered.matches("@child → @bold-pillar").count(),
                1,
                "target={target} flat={flat}: only the agent Message should render as @child:\n{rendered}"
            );
        }

        let json_lines = selected_lines(&view(Some(target), true, true));
        assert_eq!(json_lines.len(), logged.len(), "target={target}");
        assert_eq!(json_lines[0].from, "rimz");
        assert_eq!(json_lines[0].origin, EntryOrigin::Harness);
        assert_eq!(json_lines[4].from, "@rimz");
        assert_eq!(json_lines[4].origin, EntryOrigin::Harness);
        assert_eq!(json_lines[6].from, "@rimz");
        assert_eq!(json_lines[6].origin, EntryOrigin::Harness);
        assert_eq!(json_lines[8].from, "@child");
        assert_eq!(json_lines[8].origin, EntryOrigin::Harness);
        assert_eq!(json_lines[10].from, "@child");
        assert_eq!(json_lines[10].origin, EntryOrigin::Agent);
    }

    for scope_target in [
        Some("#workflow-agents"),
        Some("@all"),
        Some("@all#workflow-agents"),
        None,
    ] {
        let channel_view = view(scope_target, false, false);
        let texts: Vec<_> = selected_lines(&channel_view)
            .into_iter()
            .map(|line| line.text)
            .collect();
        assert_eq!(
            texts,
            ["direct child message", "direct child reply"],
            "channel/room target {scope_target:?} must keep hiding harness turns"
        );
    }
}

#[test]
fn rimz_chip_renders_every_harness_origin_and_keeps_grouping_distinct() {
    use TranscriptKind::{Message, Prompt, SubagentReport, Wait};
    let entries = [
        log_entry("claude", "sess-1", Prompt, Some("rimz"), "system prompt"),
        {
            let mut wait = log_entry("claude", "sess-1", Wait, Some("@rimz"), "wait notice");
            wait.at = ts("2026-06-01T00:01:00Z");
            wait
        },
        {
            let mut report = log_entry(
                "claude",
                "sess-1",
                SubagentReport,
                Some("@child"),
                "legacy report",
            );
            report.at = ts("2026-06-01T00:02:00Z");
            report
        },
        {
            let mut message =
                log_entry("claude", "sess-1", Message, Some("@child"), "agent message");
            message.at = ts("2026-06-01T00:03:00Z");
            message
        },
    ];
    let identities = build_identities(&entries);
    let render_entries: Vec<_> = entries
        .iter()
        .map(|entry| render_entry_for_log_entry(entry, &identities, false))
        .collect();
    let mut stripped = anstream::StripStream::new(Vec::new());
    render_chat_to(
        &mut stripped,
        None,
        &render_entries,
        0,
        &TimeZone::UTC,
        jiff::civil::date(2026, 6, 1),
    )
    .expect("render");
    let rendered = String::from_utf8(stripped.into_inner()).expect("utf8");
    assert_eq!(
        rendered,
        " rimz  → @claude  00:00\nsystem prompt\nwait notice\nlegacy report\n\n@child → @claude  00:03\nagent message\n"
    );
}

mod follow;
