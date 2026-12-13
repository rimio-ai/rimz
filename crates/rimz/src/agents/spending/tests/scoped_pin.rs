use super::*;

fn bit_exact(scoped: &ScopedSpending) -> String {
    let ScopedSpending {
        tally,
        headline_cutoff_secs,
        live_baselines,
        headline_live_baselines,
        day,
        day_cutoff_secs,
    } = scoped;
    let mut lines = vec![format!("cutoffs: {headline_cutoff_secs} {day_cutoff_secs}")];
    for (name, window) in [
        ("headline", &tally.headline),
        ("day", &tally.day),
        ("week", &tally.week),
        ("month", &tally.month),
        ("year", &tally.year),
        ("local day", day),
    ] {
        let SpendWindow {
            usd,
            tokens,
            input,
            output,
            timed_ms,
            timed_output,
            cache_write,
            cache_read,
            tool_calls,
            tools,
            sessions,
        } = window;
        lines.push(format!(
            "{name}: {:016x} {tokens} {input} {output} {timed_ms} {timed_output} \
             {cache_write} {cache_read} {tool_calls} {tools:?} {sessions}",
            usd.to_bits(),
        ));
    }
    for (session, usd) in live_baselines {
        lines.push(format!("{session}: {:016x}", usd.to_bits()));
    }
    for (session, usd) in headline_live_baselines {
        lines.push(format!("headline {session}: {:016x}", usd.to_bits()));
    }
    lines.join("\n")
}

#[test]
fn room_spend_slice_matches_trunk_bit_for_bit() {
    const DAY: u64 = 86_400;
    const HOUR: u64 = 3_600;
    let project = Path::new("/repo/project");
    let worktree = Path::new("/elsewhere/worktree");
    let home = Path::new("/repo/project-worktrees");
    let scope = SpendScope::for_workspace(Some(project), &[worktree.into()], Some(home));
    let row = |age, cost, session: &str| cached_entry(NOW_SECS - age, cost, session);
    let keyed = |id: &str, cost, sidechain| CachedEntry {
        message_id: Some(id.into()),
        request_id: Some(if sidechain { "replay" } else { "request" }.into()),
        is_sidechain: sidechain,
        ..row(
            60,
            cost,
            match id {
                "a" | "b" | "c" => "rounding",
                _ => id,
            },
        )
    };
    let grouped = |age, cost| CachedEntry {
        thread_id: None,
        ..row(age, cost, "")
    };
    let mut cache = SpendingDiskCache {
        version: SPENDING_CACHE_VERSION,
        ..Default::default()
    };
    let mut files = Vec::new();
    for (path, origin, entries) in [
        (
            "/history/main.jsonl",
            Some(project),
            vec![
                keyed("a", 0.1, false),
                keyed("b", 0.2, false),
                keyed("c", 0.3, false),
                keyed("outside-wins", 90.0, false),
                keyed("inside-wins", 0.4, false),
                keyed("sidechain", 0.5, false),
                row(2 * HOUR, 0.6, "burst"),
                row(4 * HOUR, 0.7, "burst"),
                row(6 * HOUR, 0.8, "burst"),
                row(20 * HOUR, 0.9, "yesterday"),
                row(3 * DAY, 1.1, "week"),
                row(15 * DAY, 1.2, "month"),
                row(100 * DAY, 1.3, "burst"),
                row(RAW_RETAIN_SECS, 1.4, "expired"),
                row(WIDEST_SPEND_WINDOW_SECS + DAY, 80.0, "burst"),
                CachedEntry {
                    rolled: true,
                    ..row(40 * DAY, 1.5, "rolled")
                },
            ],
        ),
        (
            "/history/projects/project/11111111-1111-4111-8111-111111111111.jsonl",
            Some(worktree),
            vec![grouped(30, 1.6)],
        ),
        (
            "/history/projects/project/11111111-1111-4111-8111-111111111111/subagents/agent-child.jsonl",
            Some(Path::new("/repo/project-worktrees/deleted")),
            vec![grouped(20, 1.7), keyed("sidechain", 70.0, true)],
        ),
        (
            "/history/normalized.jsonl",
            Some(Path::new("/repo/project/child/../src")),
            vec![row(10, 1.8, "normalized")],
        ),
        (
            "/history/outside.jsonl",
            Some(Path::new("/other")),
            vec![
                keyed("outside-wins", 60.0, false),
                keyed("inside-wins", 50.0, false),
                row(1, 40.0, "outside"),
            ],
        ),
        (
            "/history/unknown.jsonl",
            None,
            vec![row(1, 30.0, "unknown")],
        ),
    ] {
        let path = PathBuf::from(path);
        let (key, mut file) = cached_file(&path, entries);
        file.origin_path = origin.map(Path::to_path_buf);
        if path == Path::new("/history/outside.jsonl") {
            file.entries[0].input += 1;
            file.entries[1].input -= 1;
        }
        cache.files.insert(key, file);
        files.push(spending_file(claude_adapter(), path));
    }
    let inputs = [
        (NOW_SECS - 7 * HOUR, Some(project)),
        (NOW_SECS - 2 * DAY, Some(worktree)),
        (NOW_SECS - 1, Some(Path::new("/other"))),
        (NOW_SECS, None),
    ]
    .map(|(at, origin)| user_input::UserInputRecord {
        at: jiff::Timestamp::from_second(at as i64).unwrap(),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        origin: origin.map(Path::to_path_buf),
    });
    let counted = dedup_cached_entries(&files, &cache).into_counted();
    let dir = TempDir::new().unwrap();
    let cache_path = dir.path().join("spending.json");
    write_spending_cache(&cache_path, &cache);
    let mut walker = SpendingWalker::new();
    let mut pins = Vec::new();
    for mode in [
        SpendWindowMode::Session,
        SpendWindowMode::Trailing24h,
        SpendWindowMode::Today,
    ] {
        let spec = HeadlineSpec {
            mode,
            timezone: Some("America/New_York".into()),
        };
        let walk = aggregate_counted_rollups(
            &files,
            &cache,
            &counted,
            &contested_session_locations(&files, &cache),
            Some(&scope),
            HeadlineContext {
                user_inputs: &inputs,
                now_secs: NOW_SECS,
                spec: &spec,
            },
            Default::default(),
        )
        .workspace;
        let slice = compute_scoped_spending(&files, &cache, &inputs, &scope, NOW_SECS, &spec);
        let _ = walker.scoped_from_cache(&cache_path, &files, &inputs, &scope, NOW_SECS, &spec);
        let warm = walker.scoped_from_cache(&cache_path, &files, &inputs, &scope, NOW_SECS, &spec);
        assert!(warm.has_discovered_file);
        assert_eq!(bit_exact(&walk), bit_exact(&slice));
        assert_eq!(bit_exact(&walk), bit_exact(&warm.scoped));
        pins.push(format!("{mode:?}\n{}", bit_exact(&walk)));
    }
    insta::assert_snapshot!(pins.join("\n\n"), @"
    Session
    cutoffs: 1749974800 1749960000
    headline: 4021666666666666 165 110 55 0 0 0 0 0 {} 7
    day: 4021666666666666 165 110 55 0 0 0 0 0 {} 7
    week: 4025666666666666 195 130 65 0 0 0 0 0 {} 9
    month: 402a999999999999 225 150 75 0 0 0 0 0 {} 11
    year: 4030199999999999 255 170 85 0 0 0 0 0 {} 12
    local day: 4021666666666666 165 110 55 0 0 0 0 0 {} 6
    claude:11111111-1111-4111-8111-111111111111: 400a666666666666
    claude:burst: 400b333333333332
    claude:inside-wins: 3fd999999999999a
    claude:normalized: 3ffccccccccccccd
    claude:outside-wins: 4056800000000000
    claude:rounding: 3fe3333333333334
    claude:sidechain: 3fe0000000000000
    claude:week: 3ff199999999999a
    claude:yesterday: 3feccccccccccccd

    Trailing24h
    cutoffs: 1749913601 1749960000
    headline: 4023333333333333 180 120 60 0 0 0 0 0 {} 8
    day: 4021666666666666 165 110 55 0 0 0 0 0 {} 7
    week: 4025666666666666 195 130 65 0 0 0 0 0 {} 9
    month: 402a999999999999 225 150 75 0 0 0 0 0 {} 11
    year: 4030199999999999 255 170 85 0 0 0 0 0 {} 12
    local day: 4021666666666666 165 110 55 0 0 0 0 0 {} 6
    claude:11111111-1111-4111-8111-111111111111: 400a666666666666
    claude:burst: 400b333333333332
    claude:inside-wins: 3fd999999999999a
    claude:normalized: 3ffccccccccccccd
    claude:outside-wins: 4056800000000000
    claude:rounding: 3fe3333333333334
    claude:sidechain: 3fe0000000000000
    claude:week: 3ff199999999999a
    claude:yesterday: 3feccccccccccccd

    Today
    cutoffs: 1749960000 1749960000
    headline: 4021666666666666 165 110 55 0 0 0 0 0 {} 7
    day: 4021666666666666 165 110 55 0 0 0 0 0 {} 7
    week: 4025666666666666 195 130 65 0 0 0 0 0 {} 9
    month: 402a999999999999 225 150 75 0 0 0 0 0 {} 11
    year: 4030199999999999 255 170 85 0 0 0 0 0 {} 12
    local day: 4021666666666666 165 110 55 0 0 0 0 0 {} 6
    claude:11111111-1111-4111-8111-111111111111: 400a666666666666
    claude:burst: 400b333333333332
    claude:inside-wins: 3fd999999999999a
    claude:normalized: 3ffccccccccccccd
    claude:outside-wins: 4056800000000000
    claude:rounding: 3fe3333333333334
    claude:sidechain: 3fe0000000000000
    claude:week: 3ff199999999999a
    claude:yesterday: 3feccccccccccccd
    ");
}

fn format_window(name: &str, window: &SpendWindow) -> String {
    let SpendWindow {
        usd,
        tokens,
        input,
        output,
        timed_ms,
        timed_output,
        cache_write,
        cache_read,
        tool_calls,
        tools,
        sessions,
    } = window;
    format!(
        "{name}: {:016x} {tokens} {input} {output} {timed_ms} {timed_output} \
         {cache_write} {cache_read} {tool_calls} {tools:?} {sessions}",
        usd.to_bits(),
    )
}

fn format_tally(prefix: &str, tally: &SpendTally, lines: &mut Vec<String>) {
    let SpendTally {
        headline,
        day,
        week,
        month,
        year,
    } = tally;
    for (name, window) in [
        ("headline", headline),
        ("day", day),
        ("week", week),
        ("month", month),
        ("year", year),
    ] {
        lines.push(format_window(&format!("{prefix}.{name}"), window));
    }
}

fn format_role_tally(prefix: &str, role: &RoleTally, lines: &mut Vec<String>) {
    let RoleTally { tally, effort } = role;
    format_tally(prefix, tally, lines);
    let EffortTally {
        day,
        week,
        month,
        year,
    } = effort;
    for (name, window) in [
        ("day", day),
        ("week", week),
        ("month", month),
        ("year", year),
    ] {
        let EffortWindow {
            active_ms,
            from_user,
            from_teammates,
            to_teammates,
        } = window;
        lines.push(format!(
            "{prefix}.effort.{name}: {active_ms} {from_user} {from_teammates} {to_teammates}",
        ));
    }
}

fn bit_exact_walk(result: &SpendingWalkResult) -> String {
    let SpendingWalkResult {
        spending:
            Spending {
                total,
                by_login,
                by_provider,
            },
        session_start_secs,
        workspace,
        provider_day,
        login_day,
        day_cutoff_secs,
        login_month,
        month_cutoff_secs,
        days,
        chart:
            ChartSpend {
                today,
                hour,
                days: chart_days,
                weeks: chart_weeks,
                hours: chart_hours,
            },
        timezone,
        models,
        roles:
            RoleTallies {
                agents,
                teams,
                subagents,
                ownerless_subagents,
                recorded_since_secs,
                effort_since_secs,
            },
        stats: _,
    } = result;
    let mut lines = vec![format!(
        "meta: {session_start_secs:?} {day_cutoff_secs} {month_cutoff_secs} {today} {hour} {timezone}",
    )];
    format_tally("total", total, &mut lines);
    for (login, tally) in by_login {
        format_tally(&format!("by_login.{login}"), tally, &mut lines);
    }
    for (provider, tally) in by_provider {
        format_tally(&format!("by_provider.{provider}"), tally, &mut lines);
    }
    for (provider, window) in provider_day {
        lines.push(format_window(&format!("provider_day.{provider}"), window));
    }
    for (login, window) in login_day {
        lines.push(format_window(&format!("login_day.{login}"), window));
    }
    for (login, window) in login_month {
        lines.push(format_window(&format!("login_month.{login}"), window));
    }
    for (day, DaySpend { usd, tokens }) in days {
        lines.push(format!("days.{day}: {:016x} {tokens}", usd.to_bits()));
    }
    for (label, buckets) in [
        ("chart.hours", chart_hours),
        ("chart.days", chart_days),
        ("chart.weeks", chart_weeks),
    ] {
        for (bucket, models) in buckets {
            for (model, usd) in models {
                lines.push(format!("{label}.{bucket}.{model}: {:016x}", usd.to_bits()));
            }
        }
    }
    for (model, ModelTally { tally, kind }) in models {
        lines.push(format!("models.{model}.kind: {kind}"));
        format_tally(&format!("models.{model}"), tally, &mut lines);
    }
    lines.push(format!(
        "roles.since: {recorded_since_secs:?} {effort_since_secs:?}",
    ));
    for (agent, role) in agents {
        format_role_tally(&format!("roles.agents.{agent}"), role, &mut lines);
    }
    for (team, members) in teams {
        for (member, role) in members {
            format_role_tally(&format!("roles.teams.{team}.{member}"), role, &mut lines);
        }
    }
    for (subagent, role) in subagents {
        format_role_tally(&format!("roles.subagents.{subagent}"), role, &mut lines);
    }
    format_tally("roles.ownerless_subagents", ownerless_subagents, &mut lines);
    lines.push(format!("workspace:\n{}", bit_exact(workspace)));
    lines.join("\n")
}

#[test]
fn fleet_and_scoped_rollups_match_bit_for_bit() {
    use crate::disk::paths::SpendingHistoryPaths;
    use crate::ids::{AgentKind, AgentSessionId};
    use jiff::Timestamp;
    use std::sync::Arc;

    const DAY: u64 = 86_400;
    const HOUR: u64 = 3_600;

    let project = Path::new("/repo/project");
    let scope = SpendScope::for_workspace(Some(project), &[], None);
    let claude_default = LoginKey::default_for(AgentKind::new_unchecked("claude"));
    let claude_work: LoginKey = "claude@work".parse().unwrap();
    let codex_default = LoginKey::default_for(AgentKind::new_unchecked("codex"));

    let row = |age, cost, session: &str, model: Option<&str>, tools: &[(&str, u32)]| CachedEntry {
        model: model.map(Into::into),
        tool_calls: tools.iter().copied().collect(),
        ..cached_entry(NOW_SECS - age, cost, session)
    };
    let keyed = |id: &str, age, cost, session: &str, model: Option<&str>, tools: &[(&str, u32)]| {
        CachedEntry {
            message_id: Some(id.into()),
            request_id: Some("req".into()),
            ..row(age, cost, session, model, tools)
        }
    };

    let mut cache = SpendingDiskCache {
        version: SPENDING_CACHE_VERSION,
        ..Default::default()
    };
    let mut files = Vec::new();
    let specs = [
        (
            claude_adapter(),
            claude_default.clone(),
            "/history/claude/outside.jsonl",
            Some(Path::new("/other")),
            vec![
                keyed(
                    "shared-outside-first",
                    120,
                    9.0,
                    "contested-sess",
                    Some("claude-opus-4-8"),
                    &[("Bash", 1)],
                ),
                row(
                    2 * HOUR,
                    0.1,
                    "solo-sess",
                    Some("claude-opus-4-8"),
                    &[("Read", 2), ("Bash", 1)],
                ),
                row(
                    2 * HOUR - 30,
                    0.2,
                    "solo-sess",
                    Some("claude-opus-4-8"),
                    &[("Read", 3), ("Edit", 1)],
                ),
                row(
                    20 * DAY,
                    99.0,
                    "replaced-day",
                    Some("claude-opus-4-8"),
                    &[("Read", 9)],
                ),
            ],
        ),
        (
            claude_adapter(),
            claude_default.clone(),
            "/history/claude/main.jsonl",
            Some(project),
            vec![
                keyed(
                    "shared-outside-first",
                    120,
                    0.3,
                    "contested-sess",
                    Some("claude-opus-4-8"),
                    &[("Read", 1), ("Bash", 2)],
                ),
                row(
                    60,
                    0.1,
                    "team-sess",
                    Some("claude-opus-4-8"),
                    &[("Read", 1), ("Bash", 2)],
                ),
                row(
                    30,
                    0.2,
                    "team-sess",
                    Some("claude-opus-4-8"),
                    &[("Read", 4), ("Edit", 2)],
                ),
                row(
                    3 * HOUR,
                    0.0,
                    "zero-cost",
                    Some("claude-opus-4-8"),
                    &[("Read", 1)],
                ),
                CachedEntry {
                    rolled: true,
                    ..row(
                        2 * DAY,
                        0.7,
                        "team-sess",
                        Some("claude-opus-4-8"),
                        &[("Bash", 3)],
                    )
                },
                row(
                    45 * DAY,
                    1.3,
                    "sub-team",
                    Some("shared-model"),
                    &[("Read", 2)],
                ),
            ],
        ),
        (
            claude_adapter(),
            claude_work.clone(),
            "/history/claude-work/main.jsonl",
            Some(project),
            vec![
                row(
                    90,
                    0.14,
                    "sub-team",
                    Some("claude-opus-4-8"),
                    &[("Read", 2), ("Bash", 1)],
                ),
                row(
                    45,
                    0.21,
                    "sub-solo",
                    Some("claude-opus-4-8"),
                    &[("Edit", 1)],
                ),
                row(5 * DAY, 0.35, "sub-ownerless", None, &[("Read", 1)]),
            ],
        ),
        (
            codex_adapter(),
            codex_default.clone(),
            "/history/codex/main.jsonl",
            Some(project),
            vec![
                row(
                    100,
                    0.07,
                    "codex-sess",
                    Some("gpt-5.4"),
                    &[("Bash", 2), ("Edit", 1)],
                ),
                row(50, 0.14, "codex-sess", Some("shared-model"), &[("Bash", 1)]),
            ],
        ),
        (
            claude_adapter(),
            claude_default.clone(),
            "/history/claude/originless.jsonl",
            None,
            vec![
                row(
                    26 * HOUR,
                    0.4,
                    "originless-sess",
                    Some("claude-opus-4-8"),
                    &[("Read", 1)],
                ),
                row(
                    4 * HOUR,
                    0.25,
                    "originless-sess",
                    Some("claude-opus-4-8"),
                    &[("Read", 1)],
                ),
            ],
        ),
    ];
    for (adapter, login, path, origin, entries) in specs {
        let path = PathBuf::from(path);
        let (key, mut file) = cached_file(&path, entries);
        file.origin_path = origin.map(Path::to_path_buf);
        if path == Path::new("/history/claude/outside.jsonl") {
            file.entries[0].input += 5;
        }
        cache.files.insert(key, file);
        files.push(SpendingFile {
            adapter,
            login,
            path,
        });
    }

    let dir = TempDir::new().unwrap();
    let history = SpendingHistoryPaths::under(dir.path());
    std::fs::create_dir_all(history.spend_dir()).unwrap();
    let claude_home = dir.path().join("claude/default");
    std::fs::create_dir_all(&claude_home).unwrap();
    let recorded_ts = (NOW_SECS / DAY - 20) * DAY + 43_200;
    let recorded_date = Timestamp::from_second(recorded_ts as i64)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date();
    let spend_line = serde_json::json!({
        "kind": "claude",
        "account": "claude/default",
        "day": recorded_date,
        "rows": [
            {
                "session": {"native": "rec-sess"},
                "model": "claude-opus-4-8",
                "ts": recorded_ts,
                "usd": 0.07,
                "input": 100,
                "output": 20,
                "tools": {"Read": 2}
            },
            {
                "session": {"native": "rec-sess"},
                "model": "claude-opus-4-8",
                "ts": recorded_ts + 60,
                "usd": 0.14,
                "input": 50,
                "output": 10,
                "tools": {"Read": 1, "Bash": 1}
            },
            {
                "session": {"native": "rec-only"},
                "ts": recorded_ts + 120
            }
        ]
    });
    std::fs::write(
        history.spend(recorded_date.year()),
        format!("{spend_line}\n"),
    )
    .unwrap();
    let accounts = vec![super::super::discovery::HistoryAccount {
        login: claude_default.clone(),
        adapter: claude_adapter(),
        home: claude_home.clone(),
        canonical_home: std::fs::canonicalize(&claude_home).unwrap(),
        sources: Vec::new(),
    }];
    let mut closed = super::super::closed_days::ClosedDays::default();
    let recorded = closed.load(&history, &accounts).unwrap();

    let mut roles_map = session_roles::RoleMap::new();
    let claude_kind = AgentKind::new_unchecked("claude");
    let claude_roles = roles_map.entry(claude_kind.clone()).or_default();
    claude_roles.insert(
        AgentSessionId::from("solo-sess"),
        session_roles::SessionRole::Agent {
            profile: Some("solo-dev".into()),
            seat: Some(session_roles::AgentSeat::Solo),
        },
    );
    claude_roles.insert(
        AgentSessionId::from("team-sess"),
        session_roles::SessionRole::Agent {
            profile: Some("alpha.builder".into()),
            seat: Some(session_roles::AgentSeat::Team {
                team: "alpha".into(),
                role: "builder".into(),
            }),
        },
    );
    claude_roles.insert(
        AgentSessionId::from("sub-team"),
        session_roles::SessionRole::Subagent {
            profile: "scout".into(),
            owner: Some(session_roles::SubagentOwner::Team {
                team: "alpha".into(),
                role: "builder".into(),
            }),
        },
    );
    claude_roles.insert(
        AgentSessionId::from("sub-solo"),
        session_roles::SessionRole::Subagent {
            profile: "scout".into(),
            owner: Some(session_roles::SubagentOwner::Solo {
                profile: "solo-dev".into(),
            }),
        },
    );
    claude_roles.insert(
        AgentSessionId::from("sub-ownerless"),
        session_roles::SessionRole::Subagent {
            profile: "orphan".into(),
            owner: None,
        },
    );
    let effort_records = vec![
        session_effort::SessionEffortRecord {
            kind: claude_kind.clone(),
            session: AgentSessionId::from("solo-sess"),
            at: Timestamp::from_second((NOW_SECS - HOUR) as i64).unwrap(),
            event: session_effort::SessionEffortEvent::Active { active_ms: 1_500 },
        },
        session_effort::SessionEffortRecord {
            kind: claude_kind.clone(),
            session: AgentSessionId::from("solo-sess"),
            at: Timestamp::from_second((NOW_SECS - 30 * 60) as i64).unwrap(),
            event: session_effort::SessionEffortEvent::FromUser,
        },
        session_effort::SessionEffortRecord {
            kind: claude_kind.clone(),
            session: AgentSessionId::from("team-sess"),
            at: Timestamp::from_second((NOW_SECS - 10 * 60) as i64).unwrap(),
            event: session_effort::SessionEffortEvent::FromAgent {
                sender_kind: Some(claude_kind.clone()),
                sender_session: Some(AgentSessionId::from("solo-sess")),
            },
        },
        session_effort::SessionEffortRecord {
            kind: claude_kind,
            session: AgentSessionId::from("sub-team"),
            at: Timestamp::from_second((NOW_SECS - 5 * 60) as i64).unwrap(),
            event: session_effort::SessionEffortEvent::Active { active_ms: 700 },
        },
    ];
    let role_index = session_roles::RoleIndex {
        roles: roles_map,
        recorded_since_secs: Some(NOW_SECS - 60 * DAY),
        effort: vec![Arc::new(effort_records)],
    };

    let inputs = [
        (NOW_SECS - 3 * HOUR, Some(project)),
        (NOW_SECS - HOUR, Some(Path::new("/other"))),
    ]
    .map(|(at, origin)| user_input::UserInputRecord {
        at: Timestamp::from_second(at as i64).unwrap(),
        kind: AgentKind::new_unchecked("claude"),
        origin: origin.map(Path::to_path_buf),
    });
    let counted = dedup_cached_entries(&files, &cache).into_counted();
    let contested = contested_session_locations(&files, &cache);
    let cache_path = dir.path().join("spending.json");
    write_spending_cache(&cache_path, &cache);
    let mut walker = SpendingWalker::new();
    let mut pins = Vec::new();
    for (label, mode, active_inputs) in [
        ("Session", SpendWindowMode::Session, inputs.as_slice()),
        ("SessionNoInputs", SpendWindowMode::Session, &[][..]),
        ("Today", SpendWindowMode::Today, inputs.as_slice()),
    ] {
        let spec = HeadlineSpec {
            mode,
            timezone: Some("America/New_York".into()),
        };
        let walk = aggregate_counted_rollups(
            &files,
            &cache,
            &counted,
            &contested,
            Some(&scope),
            HeadlineContext {
                user_inputs: active_inputs,
                now_secs: NOW_SECS,
                spec: &spec,
            },
            HistoryContext {
                roles: Some(&role_index),
                spend: Some(recorded),
            },
        );
        let slice = compute_scoped_spending(&files, &cache, active_inputs, &scope, NOW_SECS, &spec);
        let _ =
            walker.scoped_from_cache(&cache_path, &files, active_inputs, &scope, NOW_SECS, &spec);
        let warm =
            walker.scoped_from_cache(&cache_path, &files, active_inputs, &scope, NOW_SECS, &spec);
        assert!(warm.has_discovered_file);
        assert_eq!(bit_exact(&walk.workspace), bit_exact(&slice));
        assert_eq!(bit_exact(&walk.workspace), bit_exact(&warm.scoped));
        if label == "Session" {
            pins.push(format!("{label}\n{}", bit_exact_walk(&walk)));
        } else {
            pins.push(format!(
                "{label}\nsession_start: {:?}\n{}\nworkspace:\n{}",
                walk.session_start_secs,
                format_window("total.headline", &walk.spending.total.headline),
                bit_exact(&walk.workspace),
            ));
        }
    }
    insta::assert_snapshot!(pins.join("\n\n"), @r#"
    Session
    meta: Some(1749989200) 1749960000 1748736000 20254 11 America/New_York
    total.headline: 402451eb851eb852 155 105 50 0 0 0 0 26 {"Bash": 8, "Edit": 5, "Read": 13} 7
    total.day: 4024d1eb851eb852 170 115 55 0 0 0 0 27 {"Bash": 8, "Edit": 5, "Read": 14} 8
    total.week: 4027b851eb851eb8 215 145 70 0 0 0 0 32 {"Bash": 11, "Edit": 5, "Read": 16} 9
    total.month: 402823d70a3d70a4 395 295 100 0 0 0 0 36 {"Bash": 12, "Edit": 5, "Read": 19} 11
    total.year: 402abd70a3d70a3e 410 305 105 0 0 0 0 38 {"Bash": 12, "Edit": 5, "Read": 21} 11
    by_login.claude@default.headline: 4023333333333332 95 65 30 0 0 0 0 18 {"Bash": 4, "Edit": 3, "Read": 11} 4
    by_login.claude@default.day: 4023b33333333332 110 75 35 0 0 0 0 19 {"Bash": 4, "Edit": 3, "Read": 12} 5
    by_login.claude@default.week: 4025e66666666665 140 95 45 0 0 0 0 23 {"Bash": 7, "Edit": 3, "Read": 13} 5
    by_login.claude@default.month: 402651eb851eb851 320 245 75 0 0 0 0 27 {"Bash": 8, "Edit": 3, "Read": 16} 7
    by_login.claude@default.year: 4028eb851eb851eb 335 255 80 0 0 0 0 29 {"Bash": 8, "Edit": 3, "Read": 18} 8
    by_login.claude@work.headline: 3fd6666666666666 30 20 10 0 0 0 0 4 {"Bash": 1, "Edit": 1, "Read": 2} 2
    by_login.claude@work.day: 3fd6666666666666 30 20 10 0 0 0 0 4 {"Bash": 1, "Edit": 1, "Read": 2} 2
    by_login.claude@work.week: 3fe6666666666666 45 30 15 0 0 0 0 5 {"Bash": 1, "Edit": 1, "Read": 3} 3
    by_login.claude@work.month: 3fe6666666666666 45 30 15 0 0 0 0 5 {"Bash": 1, "Edit": 1, "Read": 3} 3
    by_login.claude@work.year: 3fe6666666666666 45 30 15 0 0 0 0 5 {"Bash": 1, "Edit": 1, "Read": 3} 3
    by_login.codex@default.headline: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_login.codex@default.day: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_login.codex@default.week: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_login.codex@default.month: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_login.codex@default.year: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_provider.claude.headline: 4023e66666666666 125 85 40 0 0 0 0 22 {"Bash": 5, "Edit": 4, "Read": 13} 6
    by_provider.claude.day: 4024666666666666 140 95 45 0 0 0 0 23 {"Bash": 5, "Edit": 4, "Read": 14} 7
    by_provider.claude.week: 40274ccccccccccc 185 125 60 0 0 0 0 28 {"Bash": 8, "Edit": 4, "Read": 16} 8
    by_provider.claude.month: 4027b851eb851eb8 365 275 90 0 0 0 0 32 {"Bash": 9, "Edit": 4, "Read": 19} 10
    by_provider.claude.year: 402a51eb851eb852 380 285 95 0 0 0 0 34 {"Bash": 9, "Edit": 4, "Read": 21} 10
    by_provider.codex.headline: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_provider.codex.day: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_provider.codex.week: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_provider.codex.month: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    by_provider.codex.year: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    provider_day.claude: 4024666666666666 140 95 45 0 0 0 0 23 {"Bash": 5, "Edit": 4, "Read": 14} 7
    provider_day.codex: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    login_day.claude@default: 4023b33333333332 110 75 35 0 0 0 0 19 {"Bash": 4, "Edit": 3, "Read": 12} 5
    login_day.claude@work: 3fd6666666666666 30 20 10 0 0 0 0 4 {"Bash": 1, "Edit": 1, "Read": 2} 2
    login_day.codex@default: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    login_month.claude@default: 4025e66666666665 140 95 45 0 0 0 0 23 {"Bash": 7, "Edit": 3, "Read": 13} 5
    login_month.claude@work: 3fe6666666666666 45 30 15 0 0 0 0 5 {"Bash": 1, "Edit": 1, "Read": 3} 3
    login_month.codex@default: 3fcae147ae147ae2 30 20 10 0 0 0 0 4 {"Bash": 3, "Edit": 1} 1
    days.20209: 3ff4cccccccccccd 15
    days.20234: 3fcae147ae147ae2 180
    days.20249: 3fd6666666666666 15
    days.20252: 3fe6666666666666 15
    days.20253: 3fd999999999999a 15
    days.20254: 4024d1eb851eb852 170
    chart.hours.485987.: 3fd6666666666666
    chart.hours.486081.claude-opus-4-8: 3fd999999999999a
    chart.hours.486103.claude-opus-4-8: 3fd0000000000000
    chart.hours.486105.claude-opus-4-8: 3fd3333333333334
    chart.hours.486107.claude-opus-4-8: 40234ccccccccccd
    chart.hours.486107.gpt-5.4: 3fb1eb851eb851ec
    chart.hours.486107.shared-model: 3fc1eb851eb851ec
    chart.days.20234.claude-opus-4-8: 3fcae147ae147ae2
    chart.days.20249.: 3fd6666666666666
    chart.days.20252.claude-opus-4-8: 3fe6666666666666
    chart.days.20253.claude-opus-4-8: 3fd999999999999a
    chart.days.20254.claude-opus-4-8: 4024666666666666
    chart.days.20254.gpt-5.4: 3fb1eb851eb851ec
    chart.days.20254.shared-model: 3fc1eb851eb851ec
    chart.weeks.20212.shared-model: 3ff4cccccccccccd
    chart.weeks.20240.claude-opus-4-8: 3fcae147ae147ae2
    chart.weeks.20254.: 3fd6666666666666
    chart.weeks.20254.claude-opus-4-8: 4026999999999999
    chart.weeks.20254.gpt-5.4: 3fb1eb851eb851ec
    chart.weeks.20254.shared-model: 3fc1eb851eb851ec
    models..kind: claude
    models..headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    models..day: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    models..week: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 0
    models..month: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 0
    models..year: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 0
    models.claude-opus-4-8.kind: claude
    models.claude-opus-4-8.headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    models.claude-opus-4-8.day: 4024666666666666 140 95 45 0 0 0 0 23 {"Bash": 5, "Edit": 4, "Read": 14} 0
    models.claude-opus-4-8.week: 4026999999999999 170 115 55 0 0 0 0 27 {"Bash": 8, "Edit": 4, "Read": 15} 0
    models.claude-opus-4-8.month: 4027051eb851eb85 350 265 85 0 0 0 0 31 {"Bash": 9, "Edit": 4, "Read": 18} 0
    models.claude-opus-4-8.year: 4027051eb851eb85 350 265 85 0 0 0 0 31 {"Bash": 9, "Edit": 4, "Read": 18} 0
    models.gpt-5.4.kind: codex
    models.gpt-5.4.headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    models.gpt-5.4.day: 3fb1eb851eb851ec 15 10 5 0 0 0 0 3 {"Bash": 2, "Edit": 1} 0
    models.gpt-5.4.week: 3fb1eb851eb851ec 15 10 5 0 0 0 0 3 {"Bash": 2, "Edit": 1} 0
    models.gpt-5.4.month: 3fb1eb851eb851ec 15 10 5 0 0 0 0 3 {"Bash": 2, "Edit": 1} 0
    models.gpt-5.4.year: 3fb1eb851eb851ec 15 10 5 0 0 0 0 3 {"Bash": 2, "Edit": 1} 0
    models.shared-model.kind: claude
    models.shared-model.headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    models.shared-model.day: 3fc1eb851eb851ec 15 10 5 0 0 0 0 1 {"Bash": 1} 0
    models.shared-model.week: 3fc1eb851eb851ec 15 10 5 0 0 0 0 1 {"Bash": 1} 0
    models.shared-model.month: 3fc1eb851eb851ec 15 10 5 0 0 0 0 1 {"Bash": 1} 0
    models.shared-model.year: 3ff70a3d70a3d70a 30 20 10 0 0 0 0 3 {"Bash": 1, "Read": 2} 0
    roles.since: Some(1744816000) Some(1749996400)
    roles.agents.solo-dev.headline: 3fe051eb851eb852 45 30 15 0 0 0 0 8 {"Bash": 1, "Edit": 2, "Read": 5} 1
    roles.agents.solo-dev.day: 3fe051eb851eb852 45 30 15 0 0 0 0 8 {"Bash": 1, "Edit": 2, "Read": 5} 1
    roles.agents.solo-dev.week: 3fe051eb851eb852 45 30 15 0 0 0 0 8 {"Bash": 1, "Edit": 2, "Read": 5} 1
    roles.agents.solo-dev.month: 3fe051eb851eb852 45 30 15 0 0 0 0 8 {"Bash": 1, "Edit": 2, "Read": 5} 1
    roles.agents.solo-dev.year: 3fe051eb851eb852 45 30 15 0 0 0 0 8 {"Bash": 1, "Edit": 2, "Read": 5} 1
    roles.agents.solo-dev.effort.day: 1500 1 0 1
    roles.agents.solo-dev.effort.week: 1500 1 0 1
    roles.agents.solo-dev.effort.month: 1500 1 0 1
    roles.agents.solo-dev.effort.year: 1500 1 0 1
    roles.teams.alpha.builder.headline: 3fdc28f5c28f5c2a 45 30 15 0 0 0 0 12 {"Bash": 3, "Edit": 2, "Read": 7} 1
    roles.teams.alpha.builder.day: 3fdc28f5c28f5c2a 45 30 15 0 0 0 0 12 {"Bash": 3, "Edit": 2, "Read": 7} 1
    roles.teams.alpha.builder.week: 3ff23d70a3d70a3e 60 40 20 0 0 0 0 15 {"Bash": 6, "Edit": 2, "Read": 7} 1
    roles.teams.alpha.builder.month: 3ff23d70a3d70a3e 60 40 20 0 0 0 0 15 {"Bash": 6, "Edit": 2, "Read": 7} 1
    roles.teams.alpha.builder.year: 4003851eb851eb85 75 50 25 0 0 0 0 17 {"Bash": 6, "Edit": 2, "Read": 9} 1
    roles.teams.alpha.builder.effort.day: 700 0 1 0
    roles.teams.alpha.builder.effort.week: 700 0 1 0
    roles.teams.alpha.builder.effort.month: 700 0 1 0
    roles.teams.alpha.builder.effort.year: 700 0 1 0
    roles.subagents.orphan.headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    roles.subagents.orphan.day: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    roles.subagents.orphan.week: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 1
    roles.subagents.orphan.month: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 1
    roles.subagents.orphan.year: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 1
    roles.subagents.orphan.effort.day: 0 0 0 0
    roles.subagents.orphan.effort.week: 0 0 0 0
    roles.subagents.orphan.effort.month: 0 0 0 0
    roles.subagents.orphan.effort.year: 0 0 0 0
    roles.subagents.scout.headline: 3fd6666666666666 30 20 10 0 0 0 0 4 {"Bash": 1, "Edit": 1, "Read": 2} 2
    roles.subagents.scout.day: 3fd6666666666666 30 20 10 0 0 0 0 4 {"Bash": 1, "Edit": 1, "Read": 2} 2
    roles.subagents.scout.week: 3fd6666666666666 30 20 10 0 0 0 0 4 {"Bash": 1, "Edit": 1, "Read": 2} 2
    roles.subagents.scout.month: 3fd6666666666666 30 20 10 0 0 0 0 4 {"Bash": 1, "Edit": 1, "Read": 2} 2
    roles.subagents.scout.year: 3ffa666666666666 45 30 15 0 0 0 0 6 {"Bash": 1, "Edit": 1, "Read": 4} 2
    roles.subagents.scout.effort.day: 700 0 0 0
    roles.subagents.scout.effort.week: 700 0 0 0
    roles.subagents.scout.effort.month: 700 0 0 0
    roles.subagents.scout.effort.year: 700 0 0 0
    roles.ownerless_subagents.headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    roles.ownerless_subagents.day: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    roles.ownerless_subagents.week: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 0
    roles.ownerless_subagents.month: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 0
    roles.ownerless_subagents.year: 3fd6666666666666 15 10 5 0 0 0 0 1 {"Read": 1} 0
    workspace:
    cutoffs: 1749989200 1749960000
    headline: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 6
    day: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 6
    week: 3ffe8f5c28f5c290 135 90 45 0 0 0 0 22 {"Bash": 9, "Edit": 4, "Read": 9} 7
    month: 3ffe8f5c28f5c290 135 90 45 0 0 0 0 22 {"Bash": 9, "Edit": 4, "Read": 9} 7
    year: 4009ae147ae147ae 150 100 50 0 0 0 0 24 {"Bash": 9, "Edit": 4, "Read": 11} 7
    local day: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 5
    claude:contested-sess: 3fd3333333333333
    claude:originless-sess: 3fd999999999999a
    claude:sub-ownerless: 3fd6666666666666
    claude:sub-solo: 3fcae147ae147ae1
    claude:sub-team: 3ff70a3d70a3d70a
    claude:team-sess: 3ff0000000000000
    claude:zero-cost: 0000000000000000
    codex:codex-sess: 3fcae147ae147ae2
    headline claude:originless-sess: 3fe4cccccccccccd

    SessionNoInputs
    session_start: None
    total.headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    workspace:
    cutoffs: 18446744073709551615 1749960000
    headline: 0000000000000000 0 0 0 0 0 0 0 0 {} 0
    day: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 6
    week: 3ffe8f5c28f5c290 135 90 45 0 0 0 0 22 {"Bash": 9, "Edit": 4, "Read": 9} 7
    month: 3ffe8f5c28f5c290 135 90 45 0 0 0 0 22 {"Bash": 9, "Edit": 4, "Read": 9} 7
    year: 4009ae147ae147ae 150 100 50 0 0 0 0 24 {"Bash": 9, "Edit": 4, "Read": 11} 7
    local day: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 5
    claude:contested-sess: 3fd3333333333333
    claude:originless-sess: 3fd999999999999a
    claude:sub-ownerless: 3fd6666666666666
    claude:sub-solo: 3fcae147ae147ae1
    claude:sub-team: 3ff70a3d70a3d70a
    claude:team-sess: 3ff0000000000000
    claude:zero-cost: 0000000000000000
    codex:codex-sess: 3fcae147ae147ae2
    headline claude:originless-sess: 3fe4cccccccccccd

    Today
    session_start: Some(1749989200)
    total.headline: 4024d1eb851eb852 170 115 55 0 0 0 0 27 {"Bash": 8, "Edit": 5, "Read": 14} 8
    workspace:
    cutoffs: 1749960000 1749960000
    headline: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 6
    day: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 6
    week: 3ffe8f5c28f5c290 135 90 45 0 0 0 0 22 {"Bash": 9, "Edit": 4, "Read": 9} 7
    month: 3ffe8f5c28f5c290 135 90 45 0 0 0 0 22 {"Bash": 9, "Edit": 4, "Read": 9} 7
    year: 4009ae147ae147ae 150 100 50 0 0 0 0 24 {"Bash": 9, "Edit": 4, "Read": 11} 7
    local day: 3feb851eb851eb85 105 70 35 0 0 0 0 18 {"Bash": 6, "Edit": 4, "Read": 8} 5
    claude:contested-sess: 3fd3333333333333
    claude:originless-sess: 3fd999999999999a
    claude:sub-ownerless: 3fd6666666666666
    claude:sub-solo: 3fcae147ae147ae1
    claude:sub-team: 3ff70a3d70a3d70a
    claude:team-sess: 3ff0000000000000
    claude:zero-cost: 0000000000000000
    codex:codex-sess: 3fcae147ae147ae2
    "#);
}
