use super::*;
use rimz::agents::attribution::{MessageCounts, Presence, SubagentStat, TeamRef};
use rimz::ids::AgentKind;

fn member(handle: &str, role: Option<&str>, provider: &str, model: &str) -> AttributionMember {
    AttributionMember {
        handle: handle.to_owned(),
        role: role.map(ToOwned::to_owned),
        profile: None,
        name: None,
        kind: AgentKind::new_unchecked(provider.to_ascii_lowercase()),
        provider: provider.to_owned(),
        model: Some(model.to_owned()),
        effort: Some("high".to_owned()),
        fast: false,
        presence: Presence::Exited,
        me: false,
        launch_ordinal: Some(0),
        sessions: 2,
        registered_at: Some(jiff::Timestamp::UNIX_EPOCH),
        last_activity: jiff::Timestamp::UNIX_EPOCH,
        active_secs: Some(3_900),
        asks: 2,
        asks_answered: 1,
        tool_calls: 7,
        compactions: 1,
        messages: MessageCounts {
            from_user: 2,
            from_teammates: 5,
            to_teammates: 4,
        },
        tokens: EffortTokens {
            input: 1_200,
            output: 800,
            cache_write: 2_000,
            cache_read: 3_000,
        },
        cost_usd: Some(1.60),
        subagents: vec![
            SubagentStat {
                active_secs: Some(1_500),
                task: Some("explorer".to_owned()),
                count: 4,
                fast: false,
                cost_usd: Some(0.90),
            },
            SubagentStat {
                active_secs: None,
                task: None,
                count: 1,
                fast: false,
                cost_usd: None,
            },
        ],
        models: vec![ModelStat {
            tokens_per_sec: Some(67),
            model: Some("claude-opus-4-8".to_owned()),
            tokens: EffortTokens {
                input: 1_200,
                output: 800,
                cache_write: 2_000,
                cache_read: 3_000,
            },
            cost_usd: Some(1.60),
        }],
    }
}

fn report() -> Attribution {
    let team_member = member("@planner", Some("plan|ner"), "Claude", "fable`2");
    let mut stray = member("@codex", None, "Codex", "gpt-5.5");
    stray.tokens = EffortTokens {
        input: 300,
        output: 100,
        ..EffortTokens::default()
    };
    stray.models = vec![ModelStat {
        tokens_per_sec: None,
        model: Some("gpt-5.5".to_owned()),
        tokens: stray.tokens,
        cost_usd: stray.cost_usd,
    }];
    let group_totals = |members: &[AttributionMember]| EffortTotals {
        agents: u32::try_from(members.len()).expect("small fixture"),
        active_secs: Some(3_900 * members.len() as u64),
        wall_clock_secs: 4_000,
        cost_usd: Some(1.60 * members.len() as f64),
        asks: 2 * members.len() as u64,
        asks_answered: members.len() as u64,
        tool_calls: 7 * members.len() as u64,
        compactions: members.len() as u32,
        messages: MessageCounts {
            from_user: 2 * members.len() as u64,
            from_teammates: 5 * members.len() as u64,
            to_teammates: 4 * members.len() as u64,
        },
        tokens: members
            .iter()
            .fold(EffortTokens::default(), |mut tokens, member| {
                tokens.add_assign(member.tokens);
                tokens
            }),
    };
    let team_members = vec![team_member];
    let other_members = vec![stray];
    Attribution {
        schema: 10,
        generated_at: jiff::Timestamp::UNIX_EPOCH,
        rimz_version: "test".to_owned(),
        scope: AttributionScope::default(),
        totals: group_totals(&[team_members[0].clone(), other_members[0].clone()]),
        models: team_members[0]
            .models
            .iter()
            .chain(&other_members[0].models)
            .cloned()
            .collect(),
        groups: vec![
            AttributionGroup {
                team: Some(TeamRef {
                    name: "forge".to_owned(),
                    roles: vec!["planner".to_owned()],
                }),
                totals: group_totals(&team_members),
                members: team_members,
            },
            AttributionGroup {
                team: None,
                totals: group_totals(&other_members),
                members: other_members,
            },
        ],
    }
}

#[test]
fn subagent_block_handles_one_unpriced_run_and_a_priced_share_without_member_cost() {
    let mut report = report();
    report.groups.truncate(1);
    let member = &mut report.groups[0].members[0];
    member.subagents.remove(0);
    member.cost_usd = None;
    let mut panel = anstream::StripStream::new(Vec::new());
    render_panel(&mut panel, &report).unwrap();
    let panel = String::from_utf8(panel.into_inner()).unwrap();
    assert!(panel.contains("subagents: 1 run\n                 other  1 ×\n"));
    assert!(!panel.contains("$0.00"));
    let mut markdown = Vec::new();
    render_markdown(&mut markdown, &report).unwrap();
    let markdown = String::from_utf8(markdown).unwrap();
    assert!(markdown.contains("  - subagents: 1 run\n    - other: 1 ×\n"));
    assert!(!markdown.contains(" of "));

    report.groups[0].members[0].subagents[0].cost_usd = Some(0.50);
    let mut markdown = Vec::new();
    render_markdown(&mut markdown, &report).unwrap();
    let markdown = String::from_utf8(markdown).unwrap();
    assert!(markdown.contains("  - subagents: 1 run · $0.50\n    - other: 1 × · $0.50\n"));
}

#[test]
fn panel_groups_team_and_stray_members() {
    let mut report = report();
    report.groups[0].members[0].subagents[0].fast = true;
    report.groups[1].members[0].fast = true;
    let mut output = anstream::StripStream::new(Vec::new());
    render_panel(&mut output, &report).expect("render panel");
    insta::assert_snapshot!(String::from_utf8(output.into_inner()).expect("utf8"), @"
    forge team · 1 agent · 1h05m active · $1.60 · 7 messages (2 from you)

      @planner (plan|ner) · Claude · fable`2@high
          effort:    1h05m active · $1.60
          subagents: 5 runs · $0.90
                     explorer  4 × · 25m active · $0.90 ϟ fast
                     other     1 ×
          activity:  2 asks · 7 tool calls · 1 compaction
          messages:  2 from you · 5 from teammates · 4 to teammates
          tokens:    1.2k input, 800 output, 2k cache write, 3k cache read

    Other agents · 1 agent · 1h05m active · $1.60 · 7 messages (2 from you)

      @codex · Codex · gpt-5.5@high ϟ fast
          effort:    1h05m active · $1.60
          subagents: 5 runs · $0.90
                     explorer  4 × · 25m active · $0.90
                     other     1 ×
          activity:  2 asks · 7 tool calls · 1 compaction
          messages:  2 from you · 5 from teammates · 4 to teammates
          tokens:    300 input, 100 output

    Models
      claude-opus-4-8: $1.60 · 1.2k input, 800 output, 2k cache write, 3k cache read · 67 tok/s
      gpt-5.5:         $1.60 · 300 input, 100 output

    Total · 2 agents · 2h10m active · $3.20 · 14 messages (4 from you)
    ");
}

#[test]
fn report_scope_reports_the_applied_branch() {
    let mut record: AgentState = serde_json::from_value(serde_json::json!({
        "agent_id": "session",
        "kind": "codex",
        "status": "idle",
        "phase": "idle",
        "last_seen": jiff::Timestamp::UNIX_EPOCH,
        "last_activity": jiff::Timestamp::UNIX_EPOCH,
        "worktree_path": "/repo/lane",
        "worktree_branch": "old",
    }))
    .expect("agent fixture");
    rimz::testkit::set_lane(&mut record, "lane");
    let since = jiff::Timestamp::UNIX_EPOCH;
    let lifetimes = LaneLifetimes::new(std::collections::HashMap::from([(
        std::path::PathBuf::from("/repo/lane"),
        rimz::agents::attribution::LaneLifetime::Since(since),
    )]));
    for branch in [None, Some("current".to_owned())] {
        let scope = report_scope(
            Some("#lane".to_owned()),
            None,
            branch.clone(),
            None,
            &[&record],
            &lifetimes,
        );
        assert_eq!(scope.branch, branch);
        assert_eq!(scope.channel.as_deref(), Some("lane"));
        assert_eq!(scope.worktree.as_deref(), Some("/repo/lane"));
        assert_eq!(scope.since, Some(since));
    }
}

#[test]
fn panel_omits_redundant_caption_for_single_teamless_group() {
    let mut report = report();
    let teamless = report.groups.pop().expect("teamless fixture group");
    report.totals = teamless.totals.clone();
    report.models = teamless.members[0].models.clone();
    report.groups = vec![teamless];

    let mut output = anstream::StripStream::new(Vec::new());
    render_panel(&mut output, &report).expect("render panel");
    insta::assert_snapshot!(String::from_utf8(output.into_inner()).expect("utf8"), @"
      @codex · Codex · gpt-5.5@high
          effort:    1h05m active · $1.60
          subagents: 5 runs · $0.90
                     explorer  4 × · 25m active · $0.90
                     other     1 ×
          activity:  2 asks · 7 tool calls · 1 compaction
          messages:  2 from you · 5 from teammates · 4 to teammates
          tokens:    300 input, 100 output

    Models
      gpt-5.5: $1.60 · 300 input, 100 output

    Total · 1 agent · 1h05m active · $1.60 · 7 messages (2 from you)
    ");
}

#[test]
fn panel_omits_total_that_repeats_the_only_caption() {
    let mut report = report();
    report.groups.truncate(1);
    report.totals = report.groups[0].totals.clone();
    report.models = report.groups[0].members[0].models.clone();

    let mut output = anstream::StripStream::new(Vec::new());
    render_panel(&mut output, &report).expect("render panel");
    let output = String::from_utf8(output.into_inner()).expect("utf8");

    assert!(output.starts_with("forge team ·"));
    assert!(output.contains("\nModels\n  claude-opus-4-8:"));
    assert!(!output.contains("Total ·"));
}

#[test]
fn markdown_escapes_values_and_renders_grouped_bullets() {
    let mut report = report();
    report.groups[0].members[0].subagents[0].fast = true;
    report.groups[1].members[0].fast = true;
    let mut output = Vec::new();
    render_markdown(&mut output, &report).expect("render markdown");
    insta::assert_snapshot!(String::from_utf8(output).expect("utf8"), @r#"
    <details>
    <summary>Implemented by <a href="https://github.com/rimio-ai/rimz">RimZ</a> agents · 2 agents · 2h10m active · $3.20 · 14 messages (4 from you)</summary>

    <br/>

    **Agents**

    **`forge` team**

    - **`plan|ner`** — ``fable`2@high``
      - effort: 1h05m active · $1.60
      - subagents: 5 runs · $0.90
        - explorer: 4 × · 25m active · $0.90 ⚡ fast
        - other: 1 ×
      - activity: 2 asks · 7 tool calls · 1 compaction
      - messages: 2 from you · 5 from teammates · 4 to teammates
      - tokens: 1.2k input, 800 output, 2k cache write, 3k cache read

    **Other agents**

    - **`Codex`** — `gpt-5.5@high` ⚡ fast
      - effort: 1h05m active · $1.60
      - subagents: 5 runs · $0.90
        - explorer: 4 × · 25m active · $0.90
        - other: 1 ×
      - activity: 2 asks · 7 tool calls · 1 compaction
      - messages: 2 from you · 5 from teammates · 4 to teammates
      - tokens: 300 input, 100 output

    **Models**

    - `claude-opus-4-8` — $1.60 · 1.2k input, 800 output, 2k cache write, 3k cache read · 67 tok/s
    - `gpt-5.5` — $1.60 · 300 input, 100 output

    </details>
    "#);
}

#[test]
fn markdown_single_team_keeps_the_group_name_in_the_summary_only() {
    let mut report = report();
    report.groups.pop();
    report.totals = report.groups[0].totals.clone();
    report.models = report.groups[0].members[0].models.clone();
    let mut output = Vec::new();

    render_markdown(&mut output, &report).expect("render markdown");
    let output = String::from_utf8(output).expect("utf8");

    assert!(output.contains("<code>forge</code> team"));
    assert!(!output.contains("**`forge` team**"));
}

#[test]
fn totals_label_singularizes_one_message() {
    let mut single_teammate = report();
    single_teammate.totals.messages = MessageCounts {
        from_user: 0,
        from_teammates: 1,
        to_teammates: 0,
    };
    let mut output = Vec::new();
    render_markdown(&mut output, &single_teammate).expect("render markdown");
    let markdown = String::from_utf8(output).expect("utf8");
    assert!(
        markdown.contains(" · 1 message</summary>"),
        "expected singular message count in summary, got:\n{markdown}"
    );

    let mut single_user = report();
    single_user.totals.messages = MessageCounts {
        from_user: 1,
        from_teammates: 0,
        to_teammates: 0,
    };
    assert_eq!(
        totals_label(&single_user.totals),
        "2 agents · 2h10m active · $3.20 · 1 message (1 from you)"
    );
}

#[test]
fn markdown_preserves_identity_punctuation_and_escapes_plain_labels() {
    let mut report = report();
    report.groups[0].members[0].role = Some(r"plan*ner_[x]\tail".to_owned());
    report.groups[0].members[0].subagents[0].task = Some(r"plan*ner_[x]\tail".to_owned());
    let mut output = Vec::new();

    render_markdown(&mut output, &report).expect("render markdown");
    let output = String::from_utf8(output).expect("utf8");

    assert!(output.contains(r"- **`plan*ner_[x]\tail`**"));
    assert!(output.contains(r"    - plan\*ner\_\[x\]\\tail: 4 × · 25m active · $0.90"));
}

#[test]
fn markdown_names_never_render_as_mentionable_text() {
    let mut report = report();
    report.groups[0].team.as_mut().expect("team fixture").name = "@ops".to_owned();
    report.groups[0].members[0].role = Some("@lead".to_owned());
    report.groups[1].members[0].profile = Some("@dev".to_owned());
    report.models[0].model = Some("fable`2@high".to_owned());
    report.groups[0].members[0].model = Some("Orchestrator (Neon)".to_owned());
    report.groups[1].members[0].model = None;
    for model in [Some("@octocat"), Some("Orchestrator (@octocat)"), None] {
        let mut stat = report.models[0].clone();
        stat.model = model.map(str::to_owned);
        report.models.push(stat);
    }
    let mut output = Vec::new();
    render_markdown(&mut output, &report).expect("render markdown");
    let output = String::from_utf8(output).expect("utf8");
    assert!(output.contains("\n- `unknown` — "), "{output}");

    // Model labels and names sit in code spans, so no `@` in them reads as a mention.
    let mut text = String::new();
    for event in pulldown_cmark::Parser::new(&output) {
        match event {
            pulldown_cmark::Event::Text(run) => text.push_str(&run),
            _ => text.push('\n'),
        }
    }
    for (at, _) in text.match_indices('@') {
        assert!(
            text[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric),
            "mentionable text: {text}"
        );
    }
}

#[test]
fn markdown_code_span_keeps_punctuation_verbatim() {
    for (label, expected) in [
        ("qwen2_5-coder@high", "`qwen2_5-coder@high`"),
        ("llama3*8b@high", "`llama3*8b@high`"),
        ("a[1]@high", "`a[1]@high`"),
        ("fable`2@high", "``fable`2@high``"),
        ("`x`", "`` `x` ``"),
        ("`x", "`` `x ``"),
        ("x`", "`` x` ``"),
        ("fable``2@high", "```fable``2@high```"),
        ("a\nb\rc", "`a b c`"),
        (" x ", "`  x  `"),
        ("  ", "`  `"),
    ] {
        let rendered = markdown_code(label);
        assert_eq!(rendered, expected);
        let events = pulldown_cmark::Parser::new(&rendered).collect::<Vec<_>>();
        assert!(events.contains(&pulldown_cmark::Event::Code(
            label.replace(['\r', '\n'], " ").into()
        )));
    }
}

#[test]
fn identity_omits_a_role_already_carried_by_the_handle() {
    let matching = member("@planner#auth", Some("planner"), "Claude", "fable-2");
    let displaced = member("@quiet-fox", Some("planner"), "Claude", "fable-2");

    assert_eq!(identity_label(&matching), "@planner#auth");
    assert_eq!(identity_label(&displaced), "@quiet-fox (planner)");
}

#[test]
fn activity_labels_name_only_recorded_components() {
    let mut sample = member("@coder", Some("coder"), "Codex", "gpt-5.5");
    sample.asks = 0;
    sample.tool_calls = 0;
    sample.compactions = 0;
    assert_eq!(activity_label(&sample), None);

    sample.asks = 1;
    assert_eq!(activity_label(&sample).as_deref(), Some("1 ask"));

    sample.asks = 0;
    sample.tool_calls = 1;
    assert_eq!(activity_label(&sample).as_deref(), Some("1 tool call"));

    sample.tool_calls = 0;
    sample.compactions = 1;
    assert_eq!(activity_label(&sample).as_deref(), Some("1 compaction"));

    sample.tool_calls = 2;
    sample.compactions = 3;
    sample.asks = 4;
    assert_eq!(
        activity_label(&sample).as_deref(),
        Some("4 asks · 2 tool calls · 3 compactions")
    );
}

#[test]
fn renderers_omit_activity_when_none_is_recorded() {
    let mut report = report();
    for group in &mut report.groups {
        for member in &mut group.members {
            member.asks = 0;
            member.tool_calls = 0;
            member.compactions = 0;
        }
    }

    let mut panel = anstream::StripStream::new(Vec::new());
    render_panel(&mut panel, &report).expect("render panel");
    assert!(
        !String::from_utf8(panel.into_inner())
            .expect("utf8")
            .contains("activity:")
    );

    let mut markdown = Vec::new();
    render_markdown(&mut markdown, &report).expect("render markdown");
    assert!(
        !String::from_utf8(markdown)
            .expect("utf8")
            .contains("  - activity:")
    );
}

#[test]
fn token_labels_name_only_recorded_components() {
    let mut sample = member("@coder", Some("coder"), "Codex", "gpt-5.5");
    sample.tokens.cache_write = 0;
    assert_eq!(
        token_split_label(&sample.tokens).as_deref(),
        Some("1.2k input, 800 output, 3k cache read")
    );

    sample.tokens = EffortTokens::default();
    assert_eq!(token_split_label(&sample.tokens), None);
}

#[test]
fn renderers_show_unpriced_unknown_model_tokens() {
    let mut report = report();
    report.groups.truncate(1);
    let member = &mut report.groups[0].members[0];
    member.tokens = EffortTokens {
        input: 200,
        ..EffortTokens::default()
    };
    member.cost_usd = None;
    member.subagents.clear();
    member.models = vec![ModelStat {
        tokens_per_sec: None,
        model: None,
        tokens: member.tokens,
        cost_usd: None,
    }];
    report.models = member.models.clone();
    report.groups[0].totals.tokens = report.models[0].tokens;
    report.groups[0].totals.cost_usd = None;
    report.totals = report.groups[0].totals.clone();

    let mut panel = anstream::StripStream::new(Vec::new());
    render_panel(&mut panel, &report).expect("render panel");
    let panel = String::from_utf8(panel.into_inner()).expect("utf8");
    assert!(panel.ends_with("\nModels\n  unknown: 200 input\n"));

    let mut markdown = Vec::new();
    render_markdown(&mut markdown, &report).expect("render markdown");
    let markdown = String::from_utf8(markdown).expect("utf8");
    assert!(markdown.ends_with("\n**Models**\n\n- `unknown` — 200 input\n\n</details>\n"));
}

#[test]
fn absent_details_are_omitted_without_placeholders() {
    let mut report = report();
    report.groups.truncate(1);
    report.groups[0].members[0].active_secs = None;
    report.groups[0].members[0].cost_usd = None;
    report.groups[0].members[0].asks = 0;
    report.groups[0].members[0].tool_calls = 0;
    report.groups[0].members[0].compactions = 0;
    report.groups[0].members[0].messages = MessageCounts::default();
    report.groups[0].members[0].tokens = EffortTokens::default();
    report.groups[0].members[0].subagents.clear();
    report.groups[0].members[0].models.clear();
    report.models.clear();
    report.groups[0].totals.active_secs = None;
    report.groups[0].totals.cost_usd = None;
    report.groups[0].totals.messages = MessageCounts::default();
    report.groups[0].totals.tokens = EffortTokens::default();
    report.totals = report.groups[0].totals.clone();

    let mut panel = anstream::StripStream::new(Vec::new());
    render_panel(&mut panel, &report).expect("render panel");
    let panel = String::from_utf8(panel.into_inner()).expect("utf8");
    assert!(!panel.contains("unknown"));
    assert!(!panel.contains("none recorded"));
    assert!(!panel.contains("effort:"));
    assert!(!panel.contains("activity:"));
    assert!(!panel.contains("messages:"));
    assert!(!panel.contains("tokens:"));
    assert!(!panel.contains("subagents:"));
    assert!(!panel.contains("Models"));

    let mut markdown = Vec::new();
    render_markdown(&mut markdown, &report).expect("render markdown");
    let markdown = String::from_utf8(markdown).expect("utf8");
    assert!(!markdown.contains("unknown"));
    assert!(!markdown.contains("none recorded"));
    assert!(!markdown.contains("**Models**"));
}

#[test]
fn token_counts_change_units_at_decimal_boundaries() {
    assert_eq!(token_count(999), "999");
    assert_eq!(token_count(1_000), "1k");
    assert_eq!(token_count(1_100), "1.1k");
    assert_eq!(token_count(999_949), "999.9k");
    assert_eq!(token_count(999_950), "1m");
    assert_eq!(token_count(1_000_000), "1m");
    assert_eq!(token_count(999_949_999), "999.9m");
    assert_eq!(token_count(999_950_000), "1b");
}

#[test]
fn attribution_only_panel_shows_the_lane_boundary() {
    let timestamp = "2026-09-06T13:26:00.155953104Z"
        .parse::<jiff::Timestamp>()
        .unwrap();
    let local = timestamp.to_zoned_datetime(crate::cli::machine_config().time_zone());
    let boundary = format!(
        "since {} {:02}:{:02}",
        local.date(),
        local.hour(),
        local.minute()
    );
    for empty in [false, true] {
        let mut report = report();
        if empty {
            report.groups.clear();
        }
        let mut panel = anstream::StripStream::new(Vec::new());
        render_panel(&mut panel, &report).expect("render panel");
        let unscoped_panel = String::from_utf8(panel.into_inner()).expect("utf8");
        let mut unscoped_markdown = Vec::new();
        render_markdown(&mut unscoped_markdown, &report).expect("render markdown");
        if empty {
            assert_eq!(
                unscoped_panel,
                "No agent attribution records in this scope.\n"
            );
            assert!(unscoped_markdown.is_empty());
        }
        for (branch, since, header) in [
            (None, None, String::new()),
            (None, Some(timestamp), format!("{boundary}\n")),
            (Some("feat/credit"), None, "branch feat/credit\n".to_owned()),
            (
                Some("feat/credit"),
                Some(timestamp),
                format!("branch feat/credit · {boundary}\n"),
            ),
        ] {
            report.scope.branch = branch.map(str::to_owned);
            report.scope.since = since;
            let mut panel = anstream::StripStream::new(Vec::new());
            render_panel(&mut panel, &report).expect("render panel");
            assert_eq!(
                String::from_utf8(panel.into_inner()).expect("utf8"),
                format!("{header}{unscoped_panel}")
            );
            let mut markdown = Vec::new();
            render_markdown(&mut markdown, &report).expect("render markdown");
            assert_eq!(markdown, unscoped_markdown);
        }
    }
}

#[test]
fn empty_scope_is_muted_for_people_and_silent_for_markdown() {
    let mut report = report();
    report.groups.clear();
    report.models.clear();
    report.totals = EffortTotals::default();
    let mut panel = anstream::StripStream::new(Vec::new());
    render_panel(&mut panel, &report).expect("render panel");
    assert_eq!(
        String::from_utf8(panel.into_inner()).expect("utf8"),
        "No agent attribution records in this scope.\n"
    );
    let mut markdown = Vec::new();
    render_markdown(&mut markdown, &report).expect("render markdown");
    assert!(markdown.is_empty());
}

fn kind_member(
    handle: &str,
    role: Option<&str>,
    profile: Option<&str>,
    provider: &str,
    model: Option<&str>,
    effort: Option<&str>,
    cost_usd: Option<f64>,
) -> AttributionMember {
    let mut entry = member(handle, role, provider, model.unwrap_or("unused"));
    entry.profile = profile.map(ToOwned::to_owned);
    entry.model = model.map(ToOwned::to_owned);
    entry.effort = effort.map(ToOwned::to_owned);
    entry.cost_usd = cost_usd;
    entry.active_secs = None;
    entry.asks = 0;
    entry.asks_answered = 0;
    entry.tool_calls = 0;
    entry.compactions = 0;
    entry.messages = MessageCounts::default();
    entry.tokens = EffortTokens::default();
    entry.subagents.clear();
    entry.models.clear();
    entry
}

fn totals_for(members: &[AttributionMember]) -> EffortTotals {
    let mut totals = EffortTotals {
        agents: u32::try_from(members.len()).expect("small fixture"),
        ..EffortTotals::default()
    };
    for member in members {
        totals.active_secs = match (totals.active_secs, member.active_secs) {
            (Some(sum), Some(value)) => Some(sum.saturating_add(value)),
            (Some(sum), None) => Some(sum),
            (None, value) => value,
        };
        totals.cost_usd =
            rimz::agents::spending::sum_optional_cost(totals.cost_usd, member.cost_usd);
        totals.asks = totals.asks.saturating_add(member.asks);
        totals.asks_answered = totals.asks_answered.saturating_add(member.asks_answered);
        totals.tool_calls = totals.tool_calls.saturating_add(member.tool_calls);
        totals.compactions = totals.compactions.saturating_add(member.compactions);
        totals.messages.from_user = totals
            .messages
            .from_user
            .saturating_add(member.messages.from_user);
        totals.messages.from_teammates = totals
            .messages
            .from_teammates
            .saturating_add(member.messages.from_teammates);
        totals.messages.to_teammates = totals
            .messages
            .to_teammates
            .saturating_add(member.messages.to_teammates);
        totals.tokens.add_assign(member.tokens);
    }
    totals
}

fn report_from_groups(groups: Vec<(Option<&str>, Vec<AttributionMember>)>) -> Attribution {
    let all_members = groups
        .iter()
        .flat_map(|(_, members)| members.iter().cloned())
        .collect::<Vec<_>>();
    let groups = groups
        .into_iter()
        .map(|(team, members)| AttributionGroup {
            team: team.map(|name| TeamRef {
                name: name.to_owned(),
                roles: members
                    .iter()
                    .filter_map(|member| member.role.clone())
                    .collect(),
            }),
            totals: totals_for(&members),
            members,
        })
        .collect();
    Attribution {
        schema: 10,
        generated_at: jiff::Timestamp::UNIX_EPOCH,
        rimz_version: "test".to_owned(),
        scope: AttributionScope::default(),
        groups,
        models: Vec::new(),
        totals: totals_for(&all_members),
    }
}

fn rendered_markdown(report: &Attribution) -> String {
    let mut output = Vec::new();
    render_markdown(&mut output, report).expect("render markdown");
    String::from_utf8(output).expect("utf8")
}

#[test]
fn markdown_folds_members_by_kind_and_merges_fields() {
    let mut first_debugger = kind_member(
        "@quiet-fox",
        None,
        Some("~debugger"),
        "Claude",
        Some("claude-opus-4-6"),
        Some("high"),
        Some(2.00),
    );
    first_debugger.active_secs = Some(1_200);
    first_debugger.asks = 1;
    first_debugger.tool_calls = 4;
    first_debugger.compactions = 1;
    first_debugger.messages = MessageCounts {
        from_user: 1,
        from_teammates: 2,
        to_teammates: 1,
    };
    first_debugger.tokens = EffortTokens {
        input: 1_000,
        output: 500,
        ..EffortTokens::default()
    };
    first_debugger.subagents = vec![
        SubagentStat {
            task: Some("explorer".to_owned()),
            count: 2,
            fast: false,
            cost_usd: Some(0.50),
            active_secs: Some(300),
        },
        SubagentStat {
            task: None,
            count: 1,
            fast: false,
            cost_usd: None,
            active_secs: None,
        },
    ];

    let mut second_debugger = kind_member(
        "@calm-owl",
        None,
        Some("ship~debugger"),
        "Codex",
        Some("gpt-5.4"),
        Some("xhigh"),
        Some(3.00),
    );
    second_debugger.fast = true;
    second_debugger.active_secs = Some(600);
    second_debugger.asks = 2;
    second_debugger.tool_calls = 3;
    second_debugger.messages = MessageCounts {
        from_user: 0,
        from_teammates: 1,
        to_teammates: 2,
    };
    second_debugger.tokens = EffortTokens {
        input: 500,
        output: 200,
        cache_write: 1_000,
        cache_read: 0,
    };
    second_debugger.subagents = vec![
        SubagentStat {
            task: Some("explorer".to_owned()),
            count: 1,
            fast: true,
            cost_usd: Some(0.40),
            active_secs: Some(120),
        },
        SubagentStat {
            task: Some("reviewer".to_owned()),
            count: 1,
            fast: false,
            cost_usd: Some(1.10),
            active_secs: Some(60),
        },
    ];

    let mut third_debugger = kind_member(
        "@brisk-elk",
        None,
        Some("debugger"),
        "Claude",
        None,
        None,
        Some(0.50),
    );
    third_debugger.tool_calls = 1;
    third_debugger.subagents = vec![SubagentStat {
        task: None,
        count: 2,
        fast: false,
        cost_usd: None,
        active_secs: None,
    }];

    let auditor = kind_member(
        "@sharp-jay",
        None,
        Some("SecurityAuditor"),
        "Claude",
        Some("claude-sonnet-4-6"),
        None,
        Some(2.00),
    );

    let blank_profile = kind_member(
        "@codex-1",
        None,
        Some("   "),
        "Codex",
        None,
        None,
        Some(1.00),
    );
    let control_role = kind_member("@codex-2", Some("\t\x00"), None, "Codex", None, None, None);

    let report = report_from_groups(vec![(
        None,
        vec![
            first_debugger,
            second_debugger,
            third_debugger,
            auditor,
            blank_profile,
            control_role,
        ],
    )]);
    let output = rendered_markdown(&report);

    insta::assert_snapshot!(output, @r#"
    <details>
    <summary>Implemented by <a href="https://github.com/rimio-ai/rimz">RimZ</a> agents · 6 agents · 30m active · $8.50 · 4 messages (1 from you)</summary>

    <br/>

    **Agents**

    - **`debugger`** × 3 — `gpt-5.4@xhigh`, `claude-opus-4-6@high` ⚡ fast
      - effort: 30m active · $5.50
      - subagents: 7 runs · $2.00
        - reviewer: 1 × · 1m active · $1.10
        - explorer: 3 × · 7m active · $0.90 ⚡ fast
        - other: 3 ×
      - activity: 3 asks · 8 tool calls · 1 compaction
      - messages: 1 from you · 3 from teammates · 3 to teammates
      - tokens: 1.5k input, 700 output, 1k cache write
    - **`SecurityAuditor`** — `claude-sonnet-4-6`
      - effort: $2.00
    - **`Codex`** × 2 — `-`
      - effort: $1.00

    </details>
    "#);
}

#[test]
fn markdown_caps_single_group_to_top_five_kinds_and_summarizes_remainder() {
    let seven = report_from_groups(vec![(
        None,
        vec![
            kind_member(
                "@a",
                None,
                Some("alpha"),
                "Claude",
                Some("m"),
                None,
                Some(1.00),
            ),
            kind_member(
                "@b",
                None,
                Some("bravo"),
                "Claude",
                Some("m"),
                None,
                Some(6.00),
            ),
            kind_member(
                "@c",
                None,
                Some("charlie"),
                "Claude",
                Some("m"),
                None,
                Some(5.00),
            ),
            kind_member(
                "@d",
                None,
                Some("delta"),
                "Claude",
                Some("m"),
                None,
                Some(4.00),
            ),
            kind_member(
                "@e",
                None,
                Some("echo"),
                "Claude",
                Some("m"),
                None,
                Some(3.00),
            ),
            kind_member(
                "@f",
                None,
                Some("foxtrot"),
                "Claude",
                Some("m"),
                None,
                Some(2.00),
            ),
            kind_member(
                "@g",
                None,
                Some("golf"),
                "Claude",
                Some("m"),
                None,
                Some(0.50),
            ),
        ],
    )]);
    let output = rendered_markdown(&seven);
    assert!(output.contains("· 7 agents · $21.50</summary>"), "{output}");
    let kept = ["bravo", "charlie", "delta", "echo", "foxtrot"];
    let positions = kept
        .iter()
        .map(|name| {
            output
                .find(&format!("- **`{name}`**"))
                .unwrap_or_else(|| panic!("missing kind {name} in:\n{output}"))
        })
        .collect::<Vec<_>>();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{output}"
    );
    assert!(!output.contains("**`alpha`**"), "{output}");
    assert!(!output.contains("**`golf`**"), "{output}");
    assert!(
        output.contains("\n- and 2 more kinds — $1.50\n"),
        "{output}"
    );

    let six = report_from_groups(vec![(
        None,
        vec![
            kind_member(
                "@a",
                None,
                Some("alpha"),
                "Claude",
                Some("m"),
                None,
                Some(5.00),
            ),
            kind_member(
                "@b",
                None,
                Some("bravo"),
                "Claude",
                Some("m"),
                None,
                Some(4.00),
            ),
            kind_member(
                "@c",
                None,
                Some("charlie"),
                "Claude",
                Some("m"),
                None,
                Some(3.00),
            ),
            kind_member(
                "@d",
                None,
                Some("delta"),
                "Claude",
                Some("m"),
                None,
                Some(2.00),
            ),
            kind_member(
                "@e",
                None,
                Some("echo"),
                "Claude",
                Some("m"),
                None,
                Some(1.00),
            ),
            kind_member(
                "@f",
                None,
                Some("foxtrot"),
                "Claude",
                Some("m"),
                None,
                Some(0.25),
            ),
        ],
    )]);
    let six_output = rendered_markdown(&six);
    assert!(
        six_output.contains("\n- and 1 more kind — $0.25\n"),
        "{six_output}"
    );

    let five = report_from_groups(vec![(
        None,
        vec![
            kind_member(
                "@a",
                None,
                Some("alpha"),
                "Claude",
                Some("m"),
                None,
                Some(5.00),
            ),
            kind_member(
                "@b",
                None,
                Some("bravo"),
                "Claude",
                Some("m"),
                None,
                Some(4.00),
            ),
            kind_member(
                "@c",
                None,
                Some("charlie"),
                "Claude",
                Some("m"),
                None,
                Some(3.00),
            ),
            kind_member(
                "@d",
                None,
                Some("delta"),
                "Claude",
                Some("m"),
                None,
                Some(2.00),
            ),
            kind_member(
                "@e",
                None,
                Some("echo"),
                "Claude",
                Some("m"),
                None,
                Some(1.00),
            ),
        ],
    )]);
    let five_output = rendered_markdown(&five);
    assert!(!five_output.contains("more kind"), "{five_output}");

    let unpriced = report_from_groups(vec![(
        None,
        vec![
            kind_member(
                "@p1",
                None,
                Some("priced-a"),
                "Claude",
                Some("m"),
                None,
                Some(3.00),
            ),
            kind_member(
                "@p2",
                None,
                Some("priced-b"),
                "Claude",
                Some("m"),
                None,
                Some(2.00),
            ),
            kind_member(
                "@p3",
                None,
                Some("priced-c"),
                "Claude",
                Some("m"),
                None,
                Some(1.00),
            ),
            kind_member("@u1", None, Some("zebra"), "Claude", Some("m"), None, None),
            kind_member("@u2", None, Some("zebra"), "Claude", Some("m"), None, None),
            kind_member("@u3", None, Some("alpha"), "Claude", Some("m"), None, None),
            kind_member("@u4", None, Some("middle"), "Claude", Some("m"), None, None),
            kind_member("@u5", None, Some("omega"), "Claude", Some("m"), None, None),
        ],
    )]);
    let unpriced_output = rendered_markdown(&unpriced);
    assert!(
        unpriced_output.contains("- **`zebra`** × 2"),
        "{unpriced_output}"
    );
    assert!(
        unpriced_output.contains("- **`alpha`**"),
        "{unpriced_output}"
    );
    assert!(
        !unpriced_output.contains("**`middle`**"),
        "{unpriced_output}"
    );
    assert!(
        !unpriced_output.contains("**`omega`**"),
        "{unpriced_output}"
    );
    assert!(
        unpriced_output.contains("\n- and 2 more kinds\n"),
        "{unpriced_output}"
    );
    assert!(
        !unpriced_output.contains("and 2 more kinds —"),
        "{unpriced_output}"
    );
}

#[test]
fn markdown_keeps_team_captions_ranks_top_five_globally_and_drops_empty_captions() {
    let mixed = report_from_groups(vec![
        (
            Some("forge"),
            vec![
                kind_member(
                    "@c1",
                    Some("coder"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(2.50),
                ),
                kind_member(
                    "@c2",
                    Some("coder"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(1.50),
                ),
                kind_member(
                    "@b1",
                    Some("builder"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(2.50),
                ),
                kind_member(
                    "@s1",
                    Some("scribe"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(0.20),
                ),
            ],
        ),
        (
            Some("ops"),
            vec![kind_member(
                "@w1",
                Some("watcher"),
                None,
                "Codex",
                Some("m"),
                None,
                Some(0.10),
            )],
        ),
        (
            None,
            vec![
                kind_member(
                    "@sb",
                    None,
                    Some("builder"),
                    "Codex",
                    Some("m"),
                    None,
                    Some(3.50),
                ),
                kind_member(
                    "@d1",
                    None,
                    Some("~debugger"),
                    "Claude",
                    Some("m"),
                    None,
                    Some(2.00),
                ),
                kind_member(
                    "@d2",
                    None,
                    Some("debugger"),
                    "Claude",
                    Some("m"),
                    None,
                    Some(1.00),
                ),
                kind_member(
                    "@t1",
                    None,
                    Some("triager"),
                    "Claude",
                    Some("m"),
                    None,
                    Some(1.50),
                ),
                kind_member(
                    "@do",
                    None,
                    Some("documenter"),
                    "Claude",
                    Some("m"),
                    None,
                    Some(0.30),
                ),
            ],
        ),
    ]);

    let output = rendered_markdown(&mixed);
    insta::assert_snapshot!(output, @r#"
    <details>
    <summary>Implemented by <a href="https://github.com/rimio-ai/rimz">RimZ</a> agents · 10 agents · $15.10</summary>

    <br/>

    **Agents**

    **`forge` team**

    - **`coder`** × 2 — `m`
      - effort: $4.00
    - **`builder`** — `m`
      - effort: $2.50

    **Other agents**

    - **`builder`** — `m`
      - effort: $3.50
    - **`debugger`** × 2 — `m`
      - effort: $3.00
    - **`triager`** — `m`
      - effort: $1.50

    and 3 more kinds — $0.60

    </details>
    "#);

    let one_surviving = report_from_groups(vec![
        (
            Some("forge"),
            vec![
                kind_member(
                    "@r1",
                    Some("r1"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(5.00),
                ),
                kind_member(
                    "@r2",
                    Some("r2"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(4.00),
                ),
                kind_member(
                    "@r3",
                    Some("r3"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(3.00),
                ),
                kind_member(
                    "@r4",
                    Some("r4"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(2.00),
                ),
                kind_member(
                    "@r5",
                    Some("r5"),
                    None,
                    "Claude",
                    Some("m"),
                    None,
                    Some(1.00),
                ),
            ],
        ),
        (
            None,
            vec![kind_member(
                "@stray",
                None,
                Some("helper"),
                "Codex",
                Some("m"),
                None,
                Some(0.25),
            )],
        ),
    ]);
    let surviving_output = rendered_markdown(&one_surviving);
    assert!(
        surviving_output.contains("**`forge` team**"),
        "{surviving_output}"
    );
    assert!(
        !surviving_output.contains("**Other agents**"),
        "{surviving_output}"
    );
    assert!(
        surviving_output.contains("\n\nand 1 more kind — $0.25\n"),
        "{surviving_output}"
    );
    assert!(
        !surviving_output.contains("\n- and 1 more kind"),
        "{surviving_output}"
    );
}

#[test]
fn markdown_single_folded_kind_with_multiple_agents_uses_plural_summary() {
    let single = report_from_groups(vec![(
        None,
        vec![kind_member(
            "@claude-1",
            None,
            None,
            "Claude",
            Some("claude-opus-4-6"),
            None,
            Some(1.00),
        )],
    )]);
    assert!(
        rendered_markdown(&single).contains(
            r#"<summary>Implemented with <a href="https://github.com/rimio-ai/rimz">RimZ</a> by Claude · 1 agent · $1.00</summary>"#
        )
    );

    let folded = report_from_groups(vec![(
        None,
        vec![
            kind_member(
                "@claude-1",
                None,
                None,
                "Claude",
                Some("claude-opus-4-6"),
                None,
                Some(1.00),
            ),
            kind_member(
                "@claude-2",
                None,
                None,
                "Claude",
                Some("claude-opus-4-6"),
                None,
                Some(2.00),
            ),
        ],
    )]);
    let output = rendered_markdown(&folded);
    assert!(
        output.contains(
            r#"<summary>Implemented by <a href="https://github.com/rimio-ai/rimz">RimZ</a> agents · 2 agents · $3.00</summary>"#
        ),
        "{output}"
    );
    assert!(
        output.contains("- **`Claude`** × 2 — `claude-opus-4-6`"),
        "{output}"
    );
}
