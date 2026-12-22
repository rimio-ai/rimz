use super::*;

#[test]
fn spend_rebuilds_roll_up_and_preserve_the_day_and_dollar_evidence() {
    let wire = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "spend_rebuild",
        "days": ["2026-05-10"], "files": 2,
        "rebuilt": [
            {"login": "claude@default", "day": "2026-05-10", "before_usd": 2.0, "after_usd": 5.0},
            {"login": "codex@default", "day": "2026-05-10", "after_usd": 1.0}
        ],
        "kept": [{"login": "claude@default", "day": "2026-05-09"}]
    });
    let record = serde_json::from_value::<AssistRecord>(wire.clone());
    assert!(record.is_ok(), "spend_rebuild must decode: {record:?}");
    let stats = AssistStats::from_records("all", vec![record.unwrap()]);
    let rollup = serde_json::to_value(&stats.rollup).unwrap();
    assert_eq!(rollup["spend_rebuilds"], 1, "{rollup}");
    assert_eq!(stats.timeline(0, false).0.len(), 1);
    for mode in [CategoryMode::Dashboard, CategoryMode::Timeline] {
        assert!(
            category_entries(&stats.rollup, mode)
                .iter()
                .any(|(label, value)| *label == "Spend rebuild:" && value == "1")
        );
    }
    let zone = jiff::tz::TimeZone::UTC;
    let benefit = benefit_line(&stats.events[0], &zone);
    assert!(benefit.contains("1 UTC day"), "{benefit}");
    assert!(benefit.contains("$2.00 → $6.00"), "{benefit}");
    let forensic = forensic_line(&stats.events[0], &zone);
    assert!(
        forensic.contains("2 files") && forensic.contains("2026-05-09"),
        "{forensic}"
    );
    let event = serde_json::to_value(&stats.events[0]).unwrap();
    assert_eq!(event, wire);
}

#[test]
fn spend_rebuild_without_before_figures_shows_zero_not_negative_zero() {
    let record = serde_json::from_value::<AssistRecord>(serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "spend_rebuild",
        "days": ["2026-05-10"], "files": 1,
        "rebuilt": [{"login": "claude@default", "day": "2026-05-10", "after_usd": 5.0}],
        "kept": []
    }))
    .unwrap();
    let stats = AssistStats::from_records("all", vec![record]);
    let zone = jiff::tz::TimeZone::UTC;
    let benefit = benefit_line(&stats.events[0], &zone);
    assert_eq!(benefit, "12:00 ♻ spend rebuilt — 1 UTC day, $0.00 → $5.00");
    assert!(!forensic_line(&stats.events[0], &zone).contains("$-0.00"));
}

#[test]
fn category_modes_distinguish_requests_from_effects_and_label_parked_time() {
    let rollup = AssistRollup {
        resumes: 16,
        recovered_secs: 18_360,
        hibernations: 3_646,
        hibernate_reclaimed_bytes: 4_096,
        redeems: 1_002,
        resets: 1_001,
        restores: 2,
        restored_sessions: 1_240,
        held: [("compacts", 66), ("keepalives", 7), ("hibernations", 1_234)].into(),
        ..Default::default()
    };
    let dashboard: BTreeMap<_, _> = category_entries(&rollup, CategoryMode::Dashboard)
        .into_iter()
        .collect();
    assert_eq!(
        dashboard["Auto-compact:"], "66",
        "the dashboard counts compact requests"
    );
    assert!(
        !dashboard.contains_key("Keepalive:"),
        "held-only kinds have no dashboard row"
    );
    assert!(dashboard.values().all(|value| !value.contains("held")));
    assert!(dashboard["Hibernate:"].starts_with("3,646 ("));
    assert_eq!(
        anstream::adapter::strip_str(&dashboard["Auto-continue:"]).to_string(),
        "16 (after 5.1h parked)"
    );
    assert_eq!(dashboard["Auto-redeem:"], "1,002 (1,001 resets)");
    assert_eq!(dashboard["Auto-resume:"], "2 (1,240 agents)");

    let timeline: BTreeMap<_, _> = category_entries(&rollup, CategoryMode::Timeline)
        .into_iter()
        .collect();
    assert_eq!(timeline["Auto-compact:"], "0 (66 held)");
    assert_eq!(timeline["Keepalive:"], "0 (7 held)");
    assert!(timeline["Hibernate:"].starts_with("3,646 ("));
    assert!(timeline["Hibernate:"].ends_with(", 1,234 held)"));
    assert_eq!(timeline["Auto-continue:"], "16 (after 5.1h parked)");
    assert_eq!(timeline["Auto-redeem:"], "1,002 (1,001 resets)");
    assert_eq!(timeline["Auto-resume:"], "2 (1,240 agents)");

    let mut lines = Vec::new();
    panel_lines(
        &mut lines,
        &rollup,
        113,
        "Assists",
        render::palette::header(),
    );
    assert!(
        !lines.join("\n").contains("held"),
        "the held panel selects dashboard copy"
    );
}

#[test]
fn tmp_evictions_count_successes_and_render_failures() {
    let workspace = rimz::WorkspaceId::from_project_root(Path::new("/project"));
    let records = [None, Some("permission denied")].map(|error| {
        let parsed = serde_json::from_value::<AssistRecord>(serde_json::json!({
            "at": "2026-01-01T00:00:00Z", "assist": "tmp_evict",
            "workspace_id": workspace, "handle": "fox", "reclaimed_bytes": if error.is_none() { 2048 } else { 0 },
            "free_bytes_after": 4096, "floor_bytes": 8192, "error": error
        }));
        assert!(parsed.is_ok(), "tmp_evict must decode: {parsed:?}");
        parsed.unwrap()
    });
    let stats = AssistStats::from_records("all", records.into());
    assert_eq!(stats.rollup.sweeps, 0, "per-unit evictions are not sweeps");
    let rollup = serde_json::to_value(&stats.rollup).unwrap();
    assert_eq!(rollup["tmp_evictions"], 1);
    assert_eq!(stats.rollup.reclaimed_bytes, 2048);
    assert_eq!(rollup["held"]["tmp_evictions"], 1);
    assert!(rollup["held"].get("sweeps").is_none());
    assert!(
        category_entries(&stats.rollup, CategoryMode::Timeline)
            .iter()
            .any(|(label, value)| { *label == "Temp evictions:" && value == "1 (1 held)" })
    );
    assert_effect_counts(&stats);
    assert_eq!(stats.timeline(0, false).0.len(), 1);
    let lines = stats
        .events
        .iter()
        .map(|event| forensic_line(event, &jiff::tz::TimeZone::UTC))
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "♻",
        "@fox",
        "2 KB",
        "permission denied",
        &workspace.to_string(),
    ] {
        assert!(lines.contains(expected), "{lines}");
    }
}

/// A log written before the script engine holds route and park lines, which no longer decode and
/// so are skipped as any unreadable line is, and end lines, which still count.
#[test]
fn old_workflow_lines_skip_routes_and_parks_and_keep_ends() {
    let run = "wf_0190b8172c0070008000000000000001";
    let at = "2026-01-01T00:00:00Z";
    for old in [
        serde_json::json!({
            "at": at, "assist": "workflow_route", "run": run, "workflow": "review",
            "node": "pr", "outcome": "pending", "to": "@wait", "count": 7
        }),
        serde_json::json!({
            "at": at, "assist": "workflow_park", "run": run, "workflow": "review",
            "node": "pr", "reason": "user", "text": "review this"
        }),
    ] {
        assert!(serde_json::from_value::<AssistRecord>(old).is_err());
    }
    let end: AssistRecord = serde_json::from_value(serde_json::json!({
        "at": at, "assist": "workflow_end", "run": run, "workflow": "review", "state": "done"
    }))
    .unwrap();
    let stats = AssistStats::from_records("all", vec![end]);
    assert_eq!(stats.rollup.workflow_ends, 1);
}

#[test]
fn molts_count_and_render_both_agents_and_the_inherited_generation() {
    let record = AssistRecord {
        at: Timestamp::UNIX_EPOCH,
        assist: Assist::Molt {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "old-session".into(),
            label: "@fox".into(),
            successor_kind: AgentKind::new_unchecked("codex"),
            successor_id: "launch_new".into(),
            successor_label: "@otter".into(),
            generation: Some(3),
        },
    };
    let stats = AssistStats::from_records("all", vec![record]);
    assert_eq!(serde_json::to_value(&stats.rollup).unwrap()["molts"], 1);
    assert_effect_counts(&stats);
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)
            .iter()
            .any(|row| row.contains("Molts:"))
    );
    let line = benefit_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(line.contains("⤳ @fox molted into @otter"), "{line}");
    let line = forensic_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    for text in [
        "claude",
        "old-session",
        "codex",
        "launch_new",
        "generation 3",
    ] {
        assert!(line.contains(text), "{line}");
    }
    let event = serde_json::to_value(&stats.events[0]).unwrap();
    assert_eq!(event["assist"], "molt");
    assert_eq!(event["generation"], 3);
    assert_eq!(event["successor_id"], "launch_new");
}

fn assert_effect_counts(stats: &AssistStats) {
    let rollup = serde_json::to_value(&stats.rollup).unwrap();
    let mut events = BTreeMap::<&str, (usize, usize)>::new();
    for event in &stats.events {
        let (total, legacy) = events.entry(event.count_key()).or_default();
        *total += 1;
        *legacy += usize::from(matches!(
            event,
            AssistEvent::Hibernate {
                hibernated: false,
                legacy_stage: true,
                ..
            } | AssistEvent::Hibernate {
                hibernated: false,
                reclaimed_bytes: Some(_),
                ..
            }
        ));
    }
    for (&key, &(total, legacy)) in &events {
        let mut counted = usize::try_from(rollup[key].as_u64().unwrap()).unwrap();
        if key == "redeems" {
            counted -= stats.rollup.manual_redeems;
        }
        let held = stats.rollup.held.get(key).copied().unwrap_or(0);
        assert_eq!(counted + held + legacy, total, "{key}");
    }
    let held = stats.rollup.held.values().sum::<usize>();
    let legacy = events.values().map(|(_, legacy)| legacy).sum::<usize>();
    assert_eq!(
        stats.timeline(0, false).0.len() + held + legacy,
        stats.events.len()
    );
    assert_eq!(stats.timeline(0, true).0.len(), stats.events.len());
}

#[test]
fn model_alias_moves_fold_and_render() {
    let record: AssistRecord = serde_json::from_value(serde_json::json!({
        "at": "2026-01-01T00:00:00Z", "assist": "model_alias", "kind": "codex",
        "login": "codex@default", "alias": "sol", "from": "gpt-6-sol", "to": "gpt-6.1-sol"
    }))
    .unwrap();
    let stats = AssistStats::from_records("all", vec![record]);
    assert_effect_counts(&stats);
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)
            .iter()
            .any(|row| row.contains("Model aliases:"))
    );
    let line = benefit_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(line.contains("sol now resolves to gpt-6.1-sol (was gpt-6-sol)"));
}

#[test]
fn resident_launch_assists_roll_up_and_render() {
    let record = serde_json::from_value::<AssistRecord>(serde_json::json!({
        "at": "2026-01-01T00:00:00Z", "assist": "resident_launch",
        "task": "fixer", "checkout": "/repo-worktrees/auth", "stopped": ["@coder", "@sweep"],
        "condition": {"when":"ci=passed", "hold":null, "held_ms":0, "readings":{"ci":"passed"}},
        "handles": ["@otter", "@fox"]
    }))
    .expect("resident launch assist wire format");
    let stats = AssistStats::from_records("all", vec![record]);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["resident_launches"], 1);
    assert_eq!(json["events"][0]["condition"]["readings"]["ci"], "passed");
    assert_eq!(
        json["events"][0]["stopped"],
        serde_json::json!(["@coder", "@sweep"])
    );
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)
            .join(" ")
            .contains("Resident launches:")
    );
    let line = forensic_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    for fact in [
        "fixer",
        "@otter",
        "@fox",
        "/repo-worktrees/auth",
        "took over from @coder, @sweep",
        "ci=passed",
    ] {
        assert!(line.contains(fact), "{line}");
    }
}

#[test]
fn check_decline_assists_roll_up_and_render_reason_and_cost() {
    let mut wire = serde_json::json!({
        "at": "2026-01-01T00:00:00Z", "assist": "check_decline", "task": "fixer",
        "checkout": "/repo-worktrees/auth", "profile": "haiku", "kind": "claude",
        "reason": "No actionable work.", "cost_usd": 0.01
    });
    let decoded = serde_json::from_value::<AssistRecord>(wire.clone());
    assert!(
        decoded.is_ok(),
        "decline assist must be readable: {decoded:?}"
    );
    let record = decoded.unwrap();
    wire["assist"] = "judge_decline".into();
    assert_eq!(serde_json::to_value(&record).unwrap(), wire);
    let stats = AssistStats::from_records("all", vec![record]);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["judge_declines"], 1);
    assert_eq!(json["events"][0]["cost_usd"], 0.01);
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)
            .join(" ")
            .contains("Judge declines:")
    );
    let line = forensic_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    for fact in [
        "fixer",
        "haiku",
        "No actionable work.",
        "/repo-worktrees/auth",
        "$0.01",
    ] {
        assert!(line.contains(fact), "{line}");
    }
}

#[test]
fn resident_launch_assist_written_before_takeover_still_loads() {
    let record = serde_json::from_value::<AssistRecord>(serde_json::json!({
        "at": "2026-01-01T00:00:00Z", "assist": "resident_launch",
        "task": "fixer", "checkout": "/repo-worktrees/auth", "stopped_team": "forge",
        "handles": ["@otter"]
    }))
    .expect("resident launch assist written with the old field");
    let stats = AssistStats::from_records("all", vec![record]);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert!(json["events"][0].get("stopped").is_none(), "{json}");
    let line = forensic_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(!line.contains("took over"), "{line}");
}

#[test]
fn wake_recoveries_count_and_name_the_refusals_they_ended() {
    let records = [1, 3]
        .into_iter()
        .map(|refusals| {
            serde_json::from_value::<AssistRecord>(serde_json::json!({
                "at": "2026-01-01T00:00:00Z", "assist": "wake_recovery",
                "kind": "codex", "agent_id": "sess-1", "label": "@otter",
                "refusals": refusals
            }))
            .expect("wake recovery assist wire format")
        })
        .collect();
    let stats = AssistStats::from_records("all", records);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["wake_recoveries"], 2);
    assert_eq!(json["events"][0]["assist"], "wake_recovery");
    let rows = category_rows(&stats.rollup, CategoryMode::Dashboard);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].contains("Wake recovery:"), "{rows:?}");
    let utc = jiff::tz::TimeZone::UTC;
    let lines = stats
        .events
        .iter()
        .map(|event| benefit_line(event, &utc))
        .collect::<Vec<_>>();
    for text in [
        "@otter woke on its own after 1 refused wake",
        "@otter woke on its own after 3 refused wakes",
    ] {
        assert!(lines.iter().any(|line| line.ends_with(text)), "{lines:?}");
    }
    assert!(forensic_line(&stats.events[0], &utc).ends_with("agent sess-1"));
}

#[test]
fn launch_retries_count_relaunches_and_preserve_spawn_failures() {
    let records = [(false, 999), (false, 1000), (true, 17_250)]
        .into_iter()
        .map(|(relaunched, startup_ms)| {
            serde_json::from_value::<AssistRecord>(serde_json::json!({
                "at": "2026-01-01T00:00:00Z", "assist": "launch_retry",
                "kind": "codex", "label": "@otter",
                "run_id": "run_0123456789abcdef0123456789abcdef",
                "exit_code": 1, "startup_ms": startup_ms, "relaunched": relaunched,
                "error": if relaunched { None } else { Some("codex: not found\ncaused by") }
            }))
            .expect("launch retry assist wire format")
        })
        .collect();
    let stats = AssistStats::from_records("all", records);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["launch_retries"], 1);
    assert_eq!(json["events"][0]["assist"], "launch_retry");
    assert_eq!(json["events"][0]["exit_code"], 1);
    assert_eq!(json["events"][0]["startup_ms"], 17_250);
    assert_eq!(
        json["events"][0]["run_id"],
        "run_0123456789abcdef0123456789abcdef"
    );
    assert_eq!(
        category_rows(&stats.rollup, CategoryMode::Timeline).len(),
        1
    );
    assert!(category_rows(&stats.rollup, CategoryMode::Timeline)[0].contains("Launch retry:"));
    let lines = stats
        .events
        .iter()
        .map(|event| benefit_line(event, &jiff::tz::TimeZone::UTC))
        .collect::<Vec<_>>();
    assert!(
        lines.iter().any(|line| line.contains(
            "@otter codex exited with code 1 after 17s before its session opened — relaunched, attempt 1"
        )),
        "{lines:?}"
    );
    assert_eq!(json["events"][2]["startup_ms"], 999);
    for startup in ["<1s", "1s"] {
        let failed = format!(
            "after {startup} before its session opened — relaunch failed, attempt 1 (codex: not found)"
        );
        assert!(lines.iter().any(|line| line.contains(&failed)), "{lines:?}");
    }
    let forensic = forensic_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(
        forensic.contains("run run_0123456789abcdef0123456789abcdef"),
        "{forensic}"
    );

    let rootless = serde_json::from_value::<AssistRecord>(serde_json::json!({
        "at": "2026-01-02T00:00:00Z", "assist": "launch_retry", "kind": "codex",
        "label": "@fox", "attempt": 2, "exit_code": 1, "startup_ms": 400,
        "relaunched": true
    }))
    .expect("a launch retry without a run");
    let stats = AssistStats::from_records("all", vec![rootless]);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["launch_retries"], 1);
    assert_eq!(json["events"][0]["attempt"], 2);
    assert!(json["events"][0].get("run_id").is_none(), "{json}");
    let line = benefit_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(
        line.contains("@fox codex exited with code 1 after <1s before its session opened — relaunched, attempt 2"),
        "{line}"
    );
    let forensic = forensic_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(!forensic.contains("relaunched true"), "{forensic}");
    assert!(!forensic.contains("run "), "{forensic}");

    let failed = serde_json::from_value::<AssistRecord>(serde_json::json!({
        "at": "2026-01-03T00:00:00Z", "assist": "launch_retry", "kind": "codex",
        "label": "@fox", "attempt": 3, "exit_code": 1, "startup_ms": 400,
        "relaunched": false, "error": "codex: not found"
    }))
    .expect("a failed launch retry without a run");
    let stats = AssistStats::from_records("all", vec![failed]);
    assert_effect_counts(&stats);
    let line = benefit_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(
        line.ends_with("— relaunch failed, attempt 3 (codex: not found)"),
        "{line}"
    );
}

#[test]
fn idle_stop_withdrawals_are_recorded_and_name_the_request() {
    let decoded = serde_json::from_value::<AssistRecord>(serde_json::json!({
        "at": "2026-01-01T01:00:00Z", "assist": "idle_stop_withdrawn",
        "kind": "claude", "agent_id": "session-1", "label": "@coder",
        "idle_after_secs": 180, "requested_by": "@lead",
        "requested_at": "2026-01-01T00:00:00Z"
    }));
    assert!(decoded.is_ok(), "withdrawal is an assist: {decoded:?}");
    let stats = AssistStats::from_records("all", vec![decoded.unwrap()]);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["idle_stop_withdrawals"], 1);
    assert!(json["rollup"].get("held").is_none());
    assert_eq!(json["events"][0]["assist"], "idle_stop_withdrawn");
    assert_eq!(json["events"][0]["requested_at"], "2026-01-01T00:00:00Z");
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)[0].contains("Idle stop withdrawn:")
    );
    let line = forensic_line(&stats.events[0], &jiff::tz::TimeZone::UTC);
    assert!(
        line.contains("↶ @coder idle stop withdrawn (threshold 3m) — requested by @lead"),
        "{line}"
    );
}

#[test]
fn idle_stop_stats_count_stops_and_preserve_failures() {
    let records = [true, false]
        .into_iter()
        .map(|stopped| {
            serde_json::from_value::<AssistRecord>(serde_json::json!({
                "at": "2026-01-01T00:00:00Z", "assist": "idle_stop",
                "kind": "claude", "agent_id": "session-1", "label": "@coder",
                "idle_secs": 200, "idle_after_secs": 180, "requested_by": "@lead",
                "stopped": stopped,
                "error": if stopped { None } else { Some("no bound pane") }
            }))
            .expect("idle stop assist wire format")
        })
        .collect();
    let stats = AssistStats::from_records("all", records);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["idle_stops"], 1);
    assert_eq!(json["events"][0]["assist"], "idle_stop");
    assert_eq!(json["events"][0]["requested_by"], "@lead");
    assert_eq!(
        category_rows(&stats.rollup, CategoryMode::Timeline).len(),
        1
    );
    assert!(category_rows(&stats.rollup, CategoryMode::Timeline)[0].contains("Idle stop:"));
    let lines = stats
        .events
        .iter()
        .map(|event| forensic_line(event, &jiff::tz::TimeZone::UTC))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        lines.contains("■ @coder idle stopped after 3m (threshold 3m) — requested by @lead"),
        "{lines}"
    );
    assert!(!lines.contains("stopped true"), "{lines}");
    assert!(
        lines.contains(
            "@coder idle stop failed after 3m (threshold 3m) — requested by @lead (no bound pane)"
        ),
        "{lines}"
    );
}

#[test]
fn hibernation_stats_sum_reclaim_and_keep_the_last_hold_per_agent() {
    let records = [
        (true, None),
        (true, None),
        (false, Some("NoWrapper")),
        (false, Some("Busy")),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (hibernated, hold))| AssistRecord {
        at: Timestamp::from_second(index as i64).unwrap(),
        assist: Assist::Hibernate {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "session".into(),
            label: "@coder".into(),
            idle_secs: 600,
            legacy_stage: false,
            hibernated,
            reclaimed_bytes: hold.is_none().then_some(2048),
            hold: hold.map(str::to_owned),
            error: None,
        },
    })
    .collect();
    let stats = AssistStats::from_records("all", records);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["hibernations"], 2);
    assert_eq!(json["rollup"]["hibernate_reclaimed_bytes"], 4096);
    assert_eq!(json["rollup"]["reclaimed_bytes"], 0);
    assert_eq!(json["rollup"]["hibernate_holds"]["claude/session"], "Busy");
    let lines = stats
        .events
        .iter()
        .map(|event| forensic_line(event, &jiff::tz::TimeZone::UTC))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        lines.contains("@coder hibernated, 2 KB reclaimed"),
        "{lines}"
    );
    assert!(lines.contains("Busy"), "{lines}");
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)
            .iter()
            .any(|row| row.contains("Hibernate:"))
    );
}

#[test]
fn legacy_freeze_and_deepening_records_are_neither_effective_nor_held() {
    let records = [
        (true, false, Some(1024), None),
        (false, false, Some(2048), None),
        (false, true, Some(4096), None),
        (false, false, None, Some("Busy")),
    ]
    .into_iter()
    .enumerate()
    .map(
        |(index, (legacy_stage, hibernated, reclaimed_bytes, hold))| AssistRecord {
            at: Timestamp::from_second(index as i64).unwrap(),
            assist: Assist::Hibernate {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "session".into(),
                label: "@coder".into(),
                idle_secs: 600,
                legacy_stage,
                hibernated,
                reclaimed_bytes,
                hold: hold.map(str::to_owned),
                error: None,
            },
        },
    )
    .collect();
    let stats = AssistStats::from_records("all", records);
    assert_eq!(stats.rollup.hibernations, 1);
    assert_eq!(stats.rollup.hibernate_reclaimed_bytes, 4096);
    assert_eq!(stats.rollup.held["hibernations"], 1);
    let (events, older) = stats.timeline(0, false);
    assert_eq!(
        events.iter().map(|event| event.at()).collect::<Vec<_>>(),
        [Timestamp::from_second(2).unwrap()]
    );
    assert_eq!(older, 0);
    assert_eq!(stats.timeline(0, true).0.len(), 4);
    assert_effect_counts(&stats);
}

#[test]
fn hibernation_stats_count_and_render_automatic_hibernations() {
    let legacy: AssistRecord = serde_json::from_value(serde_json::json!({
        "at": "2026-01-01T00:00:00Z",
        "assist": "hibernate",
        "kind": "claude",
        "agent_id": "legacy",
        "label": "@legacy",
        "idle_secs": 1800,
        "frozen": true,
        "reclaimed_bytes": 1024
    }))
    .expect("legacy hibernate assist without unloaded field must decode");
    assert!(matches!(
        legacy.assist,
        Assist::Hibernate {
            legacy_stage: true,
            hibernated: false,
            ..
        }
    ));

    let records = vec![
        AssistRecord {
            at: Timestamp::from_second(1).unwrap(),
            assist: Assist::Hibernate {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "linux-agent".into(),
                label: "@coder".into(),
                idle_secs: 1_800,
                legacy_stage: true,
                hibernated: false,
                reclaimed_bytes: Some(1_024),
                hold: None,
                error: None,
            },
        },
        AssistRecord {
            at: Timestamp::from_second(2).unwrap(),
            assist: Assist::Hibernate {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "linux-agent".into(),
                label: "@coder".into(),
                idle_secs: 3_600,
                legacy_stage: false,
                hibernated: false,
                reclaimed_bytes: Some(0),
                hold: None,
                error: None,
            },
        },
        AssistRecord {
            at: Timestamp::from_second(3).unwrap(),
            assist: Assist::Hibernate {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "linux-agent".into(),
                label: "@coder".into(),
                idle_secs: 21_600,
                legacy_stage: false,
                hibernated: true,
                reclaimed_bytes: Some(4_096),
                hold: None,
                error: None,
            },
        },
        AssistRecord {
            at: Timestamp::from_second(4).unwrap(),
            assist: Assist::Hibernate {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "mac-agent".into(),
                label: "@mac".into(),
                idle_secs: 21_600,
                legacy_stage: false,
                hibernated: true,
                reclaimed_bytes: Some(0),
                hold: None,
                error: None,
            },
        },
        AssistRecord {
            at: Timestamp::from_second(5).unwrap(),
            assist: Assist::Hibernate {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "manual".into(),
                label: "@manual".into(),
                idle_secs: 21_600,
                legacy_stage: false,
                hibernated: false,
                reclaimed_bytes: None,
                hold: Some("NoWrapper".into()),
                error: None,
            },
        },
    ];
    let stats = AssistStats::from_records("all", records);
    assert_eq!(stats.rollup.hibernations, 2);
    assert_eq!(stats.rollup.hibernate_reclaimed_bytes, 4_096);
    assert_eq!(stats.rollup.held["hibernations"], 1);
    assert_effect_counts(&stats);

    let (lines, older) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
    assert_eq!(older, 0);
    let rendered = lines.join("\n");
    assert!(
        rendered.contains("@coder hibernated, 4 KB reclaimed"),
        "{rendered}"
    );
    assert!(
        rendered.contains("@mac hibernated, 0 B reclaimed"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("@coder legacy hibernation, 1 KB reclaimed"),
        "{rendered}"
    );
}

#[test]
fn keepalive_stats_count_deliveries_and_preserve_failures() {
    let records = [(true, false), (false, false), (true, true)]
        .into_iter()
        .map(|(delivered, capped)| {
            let mut record = serde_json::json!({
                "at": "2026-01-01T00:00:00Z", "assist": "cache_keepalive",
                "kind": "claude", "agent_id": "session-1", "label": "@coder",
                "idle_secs": 3541, "waits": 2, "message_id": "msg_1",
                "delivered": delivered, "error": if delivered { None } else { Some("gate closed") }
            });
            if capped {
                record["capped"] = serde_json::json!(true);
            }
            serde_json::from_value::<AssistRecord>(record).expect("keepalive assist wire format")
        })
        .collect();
    let stats = AssistStats::from_records("all", records);
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(
        json["rollup"]["keepalives"], 2,
        "a capped delivery still counts"
    );
    assert_eq!(json["events"][0]["assist"], "cache_keepalive");
    let capped = json["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["capped"].clone())
        .collect::<Vec<_>>();
    assert_eq!(capped.iter().filter(|value| **value == true).count(), 1);
    assert_eq!(capped.iter().filter(|value| **value == false).count(), 2);
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)
            .join(" ")
            .contains("Keepalive:")
    );
    let lines = stats
        .events
        .iter()
        .map(|event| forensic_line(event, &jiff::tz::TimeZone::UTC))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(lines.contains("@coder cache keepalive after 59m — 2 waits pending"));
    assert!(lines.contains("message msg_1 · delivered true"));
    assert!(lines.contains("gate closed"));
    assert_eq!(lines.matches("2 waits pending, limit reached").count(), 1);
}

#[test]
fn keep_warm_pings_count_as_keepalives_and_name_their_horizon() {
    let record = |horizon: Option<u64>, waits: usize| {
        serde_json::from_value::<AssistRecord>(serde_json::json!({
            "at": "2026-01-01T00:00:00Z", "assist": "cache_keepalive",
            "kind": "codex", "agent_id": "session-1", "label": "@coder",
            "idle_secs": 1740, "waits": waits, "horizon_secs": horizon,
            "message_id": "msg_1", "delivered": true,
        }))
        .expect("keep-warm assist wire format")
    };
    let stats = AssistStats::from_records(
        "all",
        vec![
            record(Some(7200), 0),
            record(Some(5400), 1),
            record(None, 1),
        ],
    );
    assert_effect_counts(&stats);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["rollup"]["keepalives"], 3);
    // Newest first; equal stamps reverse the record order.
    assert_eq!(json["events"][2]["horizon_secs"], 7200);
    assert!(json["events"][0].get("horizon_secs").is_none());
    let lines = stats
        .events
        .iter()
        .map(|event| forensic_line(event, &jiff::tz::TimeZone::UTC))
        .collect::<Vec<_>>();
    assert!(
        lines[2].contains("@coder cache keepalive after 29m, holding warm (2h)")
            && !lines[2].contains("pending"),
        "{}",
        lines[2]
    );
    assert!(
        lines[1].contains("cache keepalive after 29m, holding warm (90m) — 1 wait pending"),
        "{}",
        lines[1]
    );
    assert!(lines[0].contains("cache keepalive after 29m — 1 wait pending"));
}

#[test]
fn flip_compaction_fold_and_render_preserve_skipped_attempts() {
    let records = [true, false]
        .into_iter()
        .map(|delivered| AssistRecord {
            at: Timestamp::from_second(if delivered { 0 } else { 60 }).expect("timestamp"),
            assist: Assist::FlipCompact {
                kind: AgentKind::new_unchecked("codex"),
                agent_id: AgentSessionId::from("session-1"),
                role: "coder".to_owned(),
                threshold: 180_000,
                from: delivered.then(|| "Implement".to_owned()),
                to: "Review".to_owned(),
                occupied_tokens: delivered.then_some(180_000),
                message_id: delivered.then(|| "msg_1".to_owned()),
                delivered,
                error: (!delivered).then(|| "already compacting\nmore detail".to_owned()),
            },
        })
        .collect::<Vec<_>>();
    for record in &records {
        let json = serde_json::to_string(record).expect("serialize");
        let decoded: AssistRecord = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(&decoded, record);
    }

    let stats = AssistStats::from_records("all", records);
    assert_effect_counts(&stats);
    assert_eq!(stats.rollup.compacts, 1);
    assert_eq!(stats.rollup.held.get("compacts"), Some(&1));
    assert_eq!(stats.timeline(0, true).0.len(), 2);
    assert!(
        category_entries(&stats.rollup, CategoryMode::Dashboard)
            .iter()
            .any(|(label, value)| { *label == "Auto-compact:" && value == "2" }),
        "undelivered flip compacts are still requests"
    );
    assert!(
        category_rows(&stats.rollup, CategoryMode::Timeline)
            .join("\n")
            .contains("1 (1 held)")
    );
    assert_eq!(stats.events.len(), 2);
    let json = serde_json::to_value(&stats).expect("stats JSON");
    let skipped = &json["events"][0];
    assert_eq!(skipped["assist"], "flip_compact");
    assert_eq!(skipped["role"], "coder");
    assert_eq!(skipped["threshold"], 180_000);
    assert_eq!(skipped["delivered"], false);
    for field in ["message_id", "from", "occupied_tokens", "label"] {
        assert!(skipped.get(field).is_none(), "omits absent {field}");
    }
    assert_eq!(json["events"][1]["message_id"], "msg_1");

    let lines = stats
        .timeline(0, false)
        .0
        .into_iter()
        .map(|event| forensic_line(event, &jiff::tz::TimeZone::UTC))
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(lines, @"
    1970-01-01 00:00 ⌁ @coder flip compaction — Implement → Review — 180k ctx, threshold 180k · agent session-1 · message msg_1
    ");
}

mod repeats {
    use super::*;

    fn repeat_stats(records: Vec<serde_json::Value>) -> AssistStats {
        let count = records.len();
        AssistStats::from_records(
            "all",
            records
                .into_iter()
                .enumerate()
                .map(|(index, mut record)| {
                    record["at"] = serde_json::json!(
                        Timestamp::from_second(((count - index) * 3600) as i64).unwrap()
                    );
                    serde_json::from_value(record).unwrap()
                })
                .collect(),
        )
    }

    fn keepalive_record(agent: &str, delivered: bool) -> serde_json::Value {
        serde_json::json!({
            "assist": "cache_keepalive", "kind": "claude", "agent_id": agent,
            "label": format!("@{agent}"), "idle_secs": 3600, "waits": 1,
            "message_id": "msg_keepalive", "delivered": delivered, "capped": false
        })
    }

    #[test]
    fn resident_launch_repeats_require_equal_takeover_lists() {
        let cases: [(&[&str], &[&str]); 5] = [
            (&["@coder"], &["@coder"]),
            (&["@coder"], &["@sweep"]),
            (&[], &["@coder"]),
            (&[], &[]),
            (&["@coder", "@sweep"], &["@sweep", "@coder"]),
        ];
        let outputs = cases.map(|(newest, older)| {
            let stats = repeat_stats(
                [newest, older]
                    .map(|stopped| {
                        serde_json::json!({
                            "assist": "resident_launch", "task": "fixer",
                            "checkout": "/repo-worktrees/auth", "stopped": stopped,
                            "handles": ["@otter"]
                        })
                    })
                    .into(),
            );
            timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC).0
        });
        assert_eq!(
            outputs.each_ref().map(|lines| lines.len()),
            [1, 2, 2, 1, 2],
            "{outputs:#?}"
        );
        assert!(outputs[0][0].contains("×2 over 1h"), "{outputs:#?}");
        assert!(
            outputs[1][0].contains("took over from @coder")
                && outputs[1][1].contains("took over from @sweep"),
            "{outputs:#?}"
        );
    }

    #[test]
    fn timeline_trailer_names_hidden_assists_in_singular_and_plural() {
        let outputs = [1, 2].map(|older| {
            let mut records = vec![keepalive_record("shown", true)];
            records.extend((0..older).map(|_| keepalive_record("hidden", true)));
            let stats = repeat_stats(records);
            let mut out = Vec::new();
            write_timeline(&mut out, &stats, 1, false, &jiff::tz::TimeZone::UTC).unwrap();
            let output = String::from_utf8(out).unwrap();
            (output.lines().last().unwrap_or_default().to_owned(), output)
        });
        assert_eq!(
            outputs.each_ref().map(|(trailer, _)| trailer.as_str()),
            [
                "… 1 older assist; rimz stats --assists -n 0 for all",
                "… 2 older assists; rimz stats --assists -n 0 for all",
            ],
            "{outputs:#?}"
        );
    }

    #[test]
    fn timeline_repeats_follow_interleaved_subject_histories() {
        let stats = repeat_stats(vec![
            keepalive_record("a", true),
            keepalive_record("b", true),
            keepalive_record("a", true),
            keepalive_record("b", true),
            keepalive_record("a", true),
        ]);
        let (lines, older) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0]
                .contains("@a cache keepalive after 1h00m — 1 wait pending · ×3 over 4h · agent a"),
            "{lines:?}"
        );
        assert!(
            lines[1]
                .contains("@b cache keepalive after 1h00m — 1 wait pending · ×2 over 2h · agent b"),
            "{lines:?}"
        );
        assert_eq!(older, 0);

        let records = [999, 0].map(|millis| {
            let mut record = keepalive_record("a", true);
            record["at"] = serde_json::json!(Timestamp::from_millisecond(millis).unwrap());
            serde_json::from_value(record).unwrap()
        });
        let stats = AssistStats::from_records("all", records.into());
        let (lines, _) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("@a cache keepalive after 1h00m — 1 wait pending · ×2 · agent a"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_forced_keepalive_says_forced_and_folds_apart_from_polite_ones() {
        let forced = || {
            let mut record = keepalive_record("a", true);
            record["forced"] = serde_json::json!(true);
            record
        };
        let stats = repeat_stats(vec![forced(), forced(), keepalive_record("a", true)]);
        let (lines, _) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains("@a forced cache keepalive after 1h00m — 1 wait pending · ×2"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("@a cache keepalive after 1h00m — 1 wait pending · agent a"),
            "{lines:?}"
        );
    }

    #[test]
    fn timeline_other_kinds_do_not_break_a_subjects_repeats() {
        let stats = repeat_stats(vec![
            keepalive_record("a", true),
            serde_json::json!({
                "assist": "hibernate", "kind": "claude", "agent_id": "a", "label": "@a",
                "idle_secs": 3600, "hibernated": true, "reclaimed_bytes": 1024
            }),
            keepalive_record("a", true),
        ]);
        let (lines, _) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("×2 over 2h"), "{lines:?}");
        assert!(lines[1].contains("hibernated, 1 KB reclaimed"), "{lines:?}");
        assert!(!lines[1].contains("×"), "{lines:?}");
    }

    #[test]
    fn timeline_a_different_key_breaks_repeats_in_the_filtered_stream() {
        let stats = repeat_stats(vec![
            keepalive_record("a", true),
            keepalive_record("a", false),
            keepalive_record("a", true),
        ]);
        let all = timeline_lines(&stats, 0, true, &jiff::tz::TimeZone::UTC).0;
        let effective = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC).0;
        assert_eq!((all.len(), effective.len()), (3, 1));
        assert!(all.iter().all(|line| !line.contains("×")), "{all:?}");
        assert!(effective[0].contains("×2 over 2h"), "{effective:?}");
    }

    fn hibernate_record(reclaimed_bytes: u64) -> serde_json::Value {
        serde_json::json!({
            "assist": "hibernate", "kind": "claude", "agent_id": "a", "label": "@a",
            "idle_secs": 3600, "hibernated": true, "reclaimed_bytes": reclaimed_bytes
        })
    }

    fn legacy_deepening_record(reclaimed_bytes: u64) -> serde_json::Value {
        serde_json::json!({
            "assist": "hibernate", "kind": "claude", "agent_id": "a", "label": "@a",
            "idle_secs": 3600, "frozen": false, "reclaimed_bytes": reclaimed_bytes
        })
    }

    #[test]
    fn timeline_legacy_deepenings_only_appear_with_all() {
        let stats = repeat_stats(vec![
            hibernate_record(1024),
            legacy_deepening_record(0),
            hibernate_record(2048),
        ]);
        let (lines, older) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert!(
            lines.len() == 1 && lines[0].contains("hibernated, 3 KB reclaimed · ×2"),
            "{lines:?}"
        );
        assert_eq!(older, 0);
        let (lines, older) = timeline_lines(&stats, 0, true, &jiff::tz::TimeZone::UTC);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[1].contains("legacy hibernation reclaim, 0 B reclaimed"),
            "{lines:?}"
        );
        assert!(lines.iter().all(|line| !line.contains('×')), "{lines:?}");
        assert_eq!(older, 0);
        assert_effect_counts(&stats);

        let stats = repeat_stats(vec![legacy_deepening_record(0), legacy_deepening_record(0)]);
        let (lines, _) = timeline_lines(&stats, 0, true, &jiff::tz::TimeZone::UTC);
        assert!(
            lines.len() == 1 && lines[0].contains("legacy hibernation reclaim, 0 B reclaimed · ×2"),
            "{lines:?}"
        );
    }

    #[test]
    fn timeline_json_omits_legacy_deepenings_unless_all() {
        let stats = repeat_stats(vec![
            hibernate_record(1024),
            legacy_deepening_record(0),
            hibernate_record(2048),
        ]);
        let as_of = Timestamp::UNIX_EPOCH.to_zoned_datetime(jiff::tz::TimeZone::UTC);
        for all in [false, true] {
            let json = crate::cli::stats::json::assists_value(&stats, 0, all, &as_of);
            let bytes = json["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|event| event["reclaimed_bytes"].as_u64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                bytes,
                if all {
                    vec![1024, 0, 2048]
                } else {
                    vec![1024, 2048]
                }
            );
            assert_eq!(json["older"], 0);
            let page = crate::cli::stats::json::assists_value(&stats, 1, all, &as_of);
            assert_eq!(page["events"].as_array().unwrap().len(), 1);
            assert_eq!(page["older"], if all { 2 } else { 1 });
        }
    }

    #[test]
    fn timeline_limits_count_lines_but_older_and_json_count_records() {
        let stats = repeat_stats(vec![
            keepalive_record("a", true),
            keepalive_record("b", true),
            keepalive_record("a", true),
            keepalive_record("b", false),
            keepalive_record("a", true),
        ]);
        let as_of = Timestamp::UNIX_EPOCH.to_zoned_datetime(jiff::tz::TimeZone::UTC);
        let results = [false, true]
            .into_iter()
            .flat_map(|all| {
                let stats = &stats;
                let as_of = &as_of;
                [0, 1, 2].into_iter().map(move |limit| {
                    let (lines, older) =
                        timeline_lines(stats, limit, all, &jiff::tz::TimeZone::UTC);
                    let shown = lines
                        .iter()
                        .map(|line| {
                            line.split_once(" · ×").map_or(1, |(_, repeat)| {
                                repeat.split_once(' ').unwrap().0.parse::<usize>().unwrap()
                            })
                        })
                        .sum::<usize>();
                    let total = stats.timeline(0, all).0.len();
                    let json = crate::cli::stats::json::assists_value(stats, limit, all, as_of);
                    let expected_lines = if limit == 0 {
                        if all { 3 } else { 2 }
                    } else {
                        limit
                    };
                    (
                        all,
                        limit,
                        lines.len() == expected_lines,
                        shown + older == total,
                        json["events"]
                            == serde_json::to_value(stats.timeline(limit, all).0).unwrap(),
                        json["older"] == total - if limit == 0 { total } else { limit },
                    )
                })
            })
            .collect::<Vec<_>>();
        assert!(
            results
                .iter()
                .all(|(_, _, rows, counted, events, older)| *rows && *counted && *events && *older),
            "{results:?}"
        );
    }

    #[test]
    fn timeline_repeat_quantities_sum_and_keep_the_newest_reason() {
        let hibernate = serde_json::json!({
            "assist": "hibernate", "kind": "claude", "agent_id": "a", "label": "@a",
            "idle_secs": 3600, "hibernated": true, "reclaimed_bytes": 1024
        });
        let judge = serde_json::json!({
            "assist": "judge_decline", "task": "review", "checkout": "/project",
            "profile": "judge", "kind": "claude", "reason": "newest reason", "cost_usd": 0.25
        });
        let mut older_judge = judge.clone();
        older_judge["reason"] = "older reason".into();
        let mut older_keepalive = keepalive_record("a", true);
        older_keepalive["idle_secs"] = 7200.into();
        let resumes = [2, 1].map(|hour| {
            serde_json::json!({
                "assist": "auto_continue", "kind": "claude", "agent_id": "a", "label": "@a",
                "park": "usage", "parked_since": format!("1970-01-01T0{}:00:00Z", hour - 1),
                "delivered": true, "message_id": "msg_resume"
            })
        });
        let cases = [
            (
                vec![hibernate.clone(), hibernate.clone(), hibernate],
                vec!["hibernated, 3 KB reclaimed", "×3 over 2h"],
            ),
            (
                vec![judge, older_judge],
                vec!["newest reason", "$0.50", "×2 over 1h"],
            ),
            (
                vec![keepalive_record("a", true), older_keepalive],
                vec!["after 1h00m–2h00m", "×2 over 1h"],
            ),
            (
                vec![resumes[0].clone(), resumes[1].clone()],
                vec!["2.0h recovered", "×2 over 1h"],
            ),
        ];
        let results = cases
            .into_iter()
            .map(|(records, expected)| {
                let stats = repeat_stats(records);
                let (lines, _) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
                let correct = lines.len() == 1
                    && expected.iter().all(|text| lines[0].contains(text))
                    && !lines[0].contains('→')
                    && !lines[0].contains("older reason");
                (correct, lines)
            })
            .collect::<Vec<_>>();
        assert!(results.iter().all(|(correct, _)| *correct), "{results:?}");
    }

    #[test]
    fn timeline_spend_rebuilds_keep_their_own_rows() {
        let records = ["2026-05-11", "2026-05-10"].map(|day| {
            serde_json::json!({
                "assist": "spend_rebuild", "days": [day], "files": 1,
                "rebuilt": [{"login": "claude@default", "day": day, "after_usd": 5.0}],
                "kept": []
            })
        });
        let stats = repeat_stats(records.into());
        let (lines, older) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains("2026-05-11") && lines[1].contains("2026-05-10"),
            "{lines:?}"
        );
        assert!(
            lines.iter().all(|line| !line.contains(" over ")),
            "{lines:?}"
        );
        assert_eq!(older, 0);
    }

    #[test]
    fn timeline_repeats_range_per_attempt_durations() {
        let fixtures = [
            (
                serde_json::json!({
                    "assist": "idle_compact", "kind": "claude", "agent_id": "a",
                    "idle_secs": 600, "occupied_tokens": 100000, "message_id": "msg_idle",
                    "delivered": true
                }),
                "idle_secs",
                3600,
                "after 10m–1h00m",
            ),
            (
                serde_json::json!({
                    "assist": "idle_compact", "kind": "claude", "agent_id": "a",
                    "idle_secs": 600, "idle_after_secs": 300, "occupied_tokens": 100000,
                    "message_id": "msg_idle", "delivered": true
                }),
                "idle_secs",
                3600,
                "after 10m–1h00m (threshold 5m)",
            ),
            (
                serde_json::json!({
                    "assist": "idle_stop", "kind": "claude", "agent_id": "a", "label": "@a",
                    "idle_secs": 600, "idle_after_secs": 300, "stopped": true
                }),
                "idle_secs",
                3600,
                "after 10m–1h00m (threshold 5m)",
            ),
            (
                serde_json::json!({
                    "assist": "stall_notice", "kind": "claude", "agent_id": "a", "parent": "@lead",
                    "silent_secs": 600, "message_id": "msg_stall", "delivered": true
                }),
                "silent_secs",
                3600,
                "silent 10m–1h00m",
            ),
            (
                serde_json::json!({
                    "assist": "launch_retry", "kind": "claude", "label": "@a",
                    "attempt": 2, "startup_ms": 900, "exit_code": 1, "relaunched": true
                }),
                "startup_ms",
                1200,
                "after <1s–1s before",
            ),
            (
                serde_json::json!({
                    "assist": "cache_keepalive", "kind": "claude", "agent_id": "a",
                    "idle_secs": 3000, "waits": 1, "message_id": "msg_keepalive",
                    "delivered": true
                }),
                "idle_secs",
                4000,
                "after 50m–1h06m —",
            ),
            (
                serde_json::json!({
                    "assist": "cache_keepalive", "kind": "claude", "agent_id": "a",
                    "idle_secs": 3540, "waits": 1, "message_id": "msg_keepalive",
                    "delivered": true
                }),
                "idle_secs",
                3551,
                "after 59m —",
            ),
        ];
        let results = fixtures
            .into_iter()
            .map(|(newest, field, maximum, expected)| {
                let mut older = newest.clone();
                older[field] = maximum.into();
                let stats = repeat_stats(vec![newest, older]);
                let (lines, _) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
                (lines.len() == 1 && lines[0].contains(expected), lines)
            })
            .collect::<Vec<_>>();
        assert!(results.iter().all(|(correct, _)| *correct), "{results:?}");
    }

    #[test]
    fn timeline_repeats_sum_sweep_counts_and_keep_machine_and_room_streams_apart() {
        let workspace = rimz::WorkspaceId::from_project_root(Path::new("/project"));
        let room = serde_json::json!({
            "assist": "auto_gc", "workspace_id": workspace, "scope": "room",
            "older_than_secs": 3600, "reclaimed_bytes": 1024, "worktrees_removed": 1,
            "workspaces_pruned": 2, "files_removed": 3, "messages_archived": 4, "problems": 5
        });
        let mut machine = room.clone();
        machine["scope"] = "machine".into();
        let evict = serde_json::json!({
            "assist": "tmp_evict", "workspace_id": workspace, "handle": "a",
            "reclaimed_bytes": 1024, "free_bytes_after": 4096, "floor_bytes": 8192
        });
        let stats = repeat_stats(vec![room.clone(), machine, room, evict.clone(), evict]);
        let (lines, _) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[0].contains(
                "2 KB reclaimed, 2 worktrees, 4 workspaces, 6 files, 8 messages, 10 problems"
            ),
            "{lines:?}"
        );
        assert!(
            lines[0].contains("×2 over 2h") && lines[1].contains("machine gc swept"),
            "{lines:?}"
        );
        assert!(
            lines[2].contains("temp eviction — 2 KB reclaimed") && lines[2].contains("×2 over 1h"),
            "{lines:?}"
        );
    }

    #[test]
    fn timeline_repeat_keys_preserve_policy_and_hibernation_transitions() {
        let base = keepalive_record("a", true);
        let frozen = serde_json::json!({
            "assist": "hibernate", "kind": "claude", "agent_id": "a", "label": "@a",
            "idle_secs": 3600, "frozen": true, "reclaimed_bytes": 1024
        });
        let idle_compact = serde_json::json!({
            "assist": "idle_compact", "kind": "claude", "agent_id": "a", "idle_secs": 600,
            "idle_after_secs": 300, "occupied_tokens": 100000, "message_id": "msg_idle",
            "delivered": true
        });
        let idle_stop = serde_json::json!({
            "assist": "idle_stop", "kind": "claude", "agent_id": "a", "label": "@a",
            "idle_secs": 600, "idle_after_secs": 300, "requested_by": "@lead", "stopped": true
        });
        let flip = serde_json::json!({
            "assist": "flip_compact", "kind": "claude", "agent_id": "a", "role": "coder",
            "threshold": 100000, "from": "Build", "to": "Review", "delivered": true
        });
        let cases = [
            (idle_compact, "idle_after_secs", serde_json::json!(600), 3),
            (
                idle_stop.clone(),
                "idle_after_secs",
                serde_json::json!(600),
                3,
            ),
            (idle_stop, "requested_by", serde_json::json!("@other"), 3),
            (flip, "threshold", serde_json::json!(150000), 3),
            (base.clone(), "capped", serde_json::json!(true), 3),
            (base.clone(), "agent_id", serde_json::json!("b"), 2),
            (
                base,
                "error",
                serde_json::json!("new reading, same outcome"),
                1,
            ),
            (frozen, "frozen", serde_json::json!(false), 3),
            (
                hibernate_record(1024),
                "hibernated",
                serde_json::json!(false),
                3,
            ),
        ];
        let results = cases
            .into_iter()
            .map(|(base, field, value, expected)| {
                let mut changed = base.clone();
                changed[field] = value;
                let stats = repeat_stats(vec![base.clone(), changed, base]);
                let (lines, _) = timeline_lines(&stats, 0, true, &jiff::tz::TimeZone::UTC);
                (field, lines.len(), expected)
            })
            .collect::<Vec<_>>();
        assert!(
            results
                .iter()
                .all(|(_, actual, expected)| actual == expected),
            "{results:?}"
        );
    }

    #[test]
    fn timeline_legacy_compaction_error_keeps_its_recorded_prose() {
        let error = "already compacted 5m ago and has not taken a turn since; a compaction never follows a compaction";
        let stats = repeat_stats(vec![serde_json::json!({
            "assist": "flip_compact", "kind": "claude", "agent_id": "a", "role": "coder",
            "threshold": 100000, "from": "Build", "to": "Review", "delivered": false,
            "error": error
        })]);
        let (lines, _) = timeline_lines(&stats, 0, true, &jiff::tz::TimeZone::UTC);
        assert!(lines[0].contains(error), "{lines:?}");
    }

    #[test]
    fn ceiling_compaction_folds_under_auto_compact_and_preserves_held_attempts() {
        let records = [true, false]
            .into_iter()
            .map(|delivered| AssistRecord {
                at: Timestamp::from_second(if delivered { 0 } else { 60 }).expect("timestamp"),
                assist: Assist::CeilingCompact {
                    kind: AgentKind::new_unchecked("antigravity"),
                    agent_id: AgentSessionId::from("agy-1"),
                    label: Some("@worker".to_owned()),
                    threshold: AutoCompact::Tokens(372_000),
                    occupied_tokens: Some(380_000),
                    message_id: if delivered { "msg_1" } else { "msg_2" }.to_owned(),
                    delivered,
                    error: (!delivered).then(|| "someone is using the receiver's pane".to_owned()),
                },
            })
            .collect::<Vec<_>>();
        for record in &records {
            let json = serde_json::to_string(record).expect("serialize");
            let decoded: AssistRecord = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(&decoded, record);
        }

        let stats = AssistStats::from_records("all", records);
        assert_effect_counts(&stats);
        assert_eq!(stats.rollup.compacts, 1);
        assert_eq!(stats.rollup.held.get("compacts"), Some(&1));
        assert!(
            category_entries(&stats.rollup, CategoryMode::Dashboard)
                .iter()
                .any(|(label, value)| *label == "Auto-compact:" && value == "2"),
            "dashboard counts both delivered and held ceiling compactions under Auto-compact"
        );
        assert!(
            category_rows(&stats.rollup, CategoryMode::Timeline)
                .join("\n")
                .contains("1 (1 held)")
        );
        let (effective, _) = timeline_lines(&stats, 0, false, &jiff::tz::TimeZone::UTC);
        assert_eq!(effective.len(), 1);
        assert!(
            effective[0].contains("@worker") && effective[0].contains("auto-compact"),
            "{effective:?}"
        );
        let (all, _) = timeline_lines(&stats, 0, true, &jiff::tz::TimeZone::UTC);
        assert_eq!(all.len(), 2);
        assert!(
            all[0].contains("held") && all[0].contains("someone is using the receiver's pane"),
            "{all:?}"
        );
    }

    #[test]
    fn legacy_freeze_and_deepen_lines_parse_without_counting_as_hibernations() {
        let lines = [
            serde_json::json!({
                "at": "2026-01-01T00:00:01Z",
                "assist": "hibernate",
                "kind": "claude",
                "agent_id": "a",
                "label": "@a",
                "idle_secs": 1800,
                "frozen": true,
                "reclaimed_bytes": 4096
            }),
            serde_json::json!({
                "at": "2026-01-01T00:00:02Z",
                "assist": "hibernate",
                "kind": "claude",
                "agent_id": "a",
                "label": "@a",
                "idle_secs": 3600,
                "frozen": false,
                "reclaimed_bytes": 8192
            }),
            serde_json::json!({
                "at": "2026-01-01T00:00:03Z",
                "assist": "hibernate",
                "kind": "claude",
                "agent_id": "b",
                "label": "@b",
                "idle_secs": 21600,
                "frozen": false,
                "unloaded": true,
                "reclaimed_bytes": 16384
            }),
        ];
        let records: Vec<AssistRecord> = lines
            .into_iter()
            .map(|value| serde_json::from_value(value).expect("legacy hibernate line must parse"))
            .collect();
        let stats = AssistStats::from_records("all", records);
        assert_eq!(stats.rollup.hibernations, 1);
        assert_eq!(stats.rollup.hibernate_reclaimed_bytes, 16_384);
        assert!(stats.rollup.held.is_empty());
        assert_eq!(stats.timeline(0, false).0.len(), 1);
        assert_eq!(stats.timeline(0, true).0.len(), 3);
    }
}
