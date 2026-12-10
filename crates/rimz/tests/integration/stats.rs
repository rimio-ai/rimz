//! CLI accounting for daily sweeps and per-unit pressure evictions.

use assert_cmd::assert::OutputAssertExt;
use serde_json::json;

use crate::common::Env;

fn seed_rebuild_history(env: &Env) -> (jiff::civil::Date, jiff::civil::Date) {
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date();
    let day = today.checked_sub(jiff::Span::new().days(20)).unwrap();
    let kept = day.checked_sub(jiff::Span::new().days(1)).unwrap();
    let projects = env.home_root.join(".claude/projects/repo");
    std::fs::create_dir_all(&projects).unwrap();
    let transcript = |day: jiff::civil::Date, usd: f64, id: &str| {
        json!({
            "timestamp": format!("{day}T12:00:00Z"), "costUSD": usd, "requestId": id,
            "message": {"id": id, "usage": {"input_tokens": 10, "output_tokens": 5}}
        })
        .to_string()
    };
    std::fs::write(
        projects.join("12345678-1234-4234-8234-123456789abc.jsonl"),
        transcript(day, 2.0, "original"),
    )
    .unwrap();
    let gone = projects.join("22345678-1234-4234-8234-123456789abc.jsonl");
    std::fs::write(&gone, transcript(kept, 7.0, "gone")).unwrap();
    env.rimz().args(["stats", "--json"]).assert().success();
    std::fs::remove_file(gone).unwrap();
    std::fs::write(
        projects.join("32345678-1234-4234-8234-123456789abc.jsonl"),
        transcript(day, 3.0, "restored"),
    )
    .unwrap();
    (day, kept)
}

#[test]
fn stats_rebuild_reports_changes_kept_days_and_no_manual_assist() {
    let env = Env::new();
    let (_, kept) = seed_rebuild_history(&env);
    let output = env.rimz().args(["stats", "--rebuild"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Rebuilt 1 UTC day"), "{stdout}");
    assert!(
        stdout.contains("$2.00") && stdout.contains("$5.00"),
        "{stdout}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&kept.to_string()), "{stderr}");
    assert!(stderr.contains("claude@default"), "{stderr}");
    assert!(stderr.contains("no transcripts were found"), "{stderr}");
    assert!(stderr.contains("saved figure was kept"), "{stderr}");
    let output = env.rimz().args(["stats", "--rebuild"]).assert().success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(stdout.contains("1 account-day unchanged"), "{stdout}");
    assert_eq!(
        stdout.trim(),
        "No saved day changed; 1 account-day unchanged."
    );
    let output = env
        .rimz()
        .args(["stats", "--assists", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert!(report["events"].as_array().unwrap().is_empty(), "{report}");
}

#[test]
fn stats_rebuild_refuses_incomplete_discovery_without_republishing() {
    let env = Env::new();
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date();
    let projects = env.home_root.join(".claude/projects/repo");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(
        projects.join("42345678-1234-4234-8234-123456789abc.jsonl"),
        json!({
            "timestamp": format!("{today}T00:00:00Z"), "costUSD": 3.0,
            "message": {"id": "live", "usage": {"input_tokens": 10}}
        })
        .to_string(),
    )
    .unwrap();
    seed_rebuild_history(&env);
    let publication = env
        .rimz_home()
        .join("cache/providers/provider-spending.json");
    let before = std::fs::read(&publication).unwrap();
    let root = env.home_root.join(".claude/projects");
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::write(&root, b"not a directory").unwrap();
    let requested = env.rimz().args(["stats", "--rebuild"]).output().unwrap();
    let unattended = env
        .rimz()
        .args(["stats", "--rebuild", "--unattended"])
        .output()
        .unwrap();
    assert_eq!(
        requested.status.code(),
        Some(1),
        "incomplete input cannot report success: {requested:?}"
    );
    let stderr = String::from_utf8_lossy(&requested.stderr);
    assert!(
        stderr.contains("transcript discovery was incomplete"),
        "{stderr}"
    );
    assert!(!stderr.contains("retry"), "{stderr}");
    assert!(requested.stdout.is_empty(), "{requested:?}");
    assert_eq!(unattended.status.code(), Some(1));
    assert!(
        unattended.stdout.is_empty() && unattended.stderr.is_empty(),
        "{unattended:?}"
    );
    assert_eq!(std::fs::read(publication).unwrap(), before);
    let report = env
        .rimz()
        .args(["stats", "--assists", "--json"])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert!(report["events"].as_array().unwrap().is_empty());
}

#[test]
fn stats_rebuild_warns_and_fails_when_an_account_is_deferred() {
    let env = Env::new();
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date();
    let day = today.checked_sub(jiff::Span::new().days(20)).unwrap();
    let kept = day.checked_sub(jiff::Span::new().days(1)).unwrap();
    let chats = env.home_root.join(".qwen/projects/repo/chats");
    std::fs::create_dir_all(&chats).unwrap();
    let transcript = |date: jiff::civil::Date, id: &str| {
        json!({
            "uuid": id,
            "sessionId": id,
            "timestamp": format!("{date}T12:00:00Z"),
            "type": "assistant",
            "model": "qwen3-coder-plus",
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 10}
        })
        .to_string()
    };
    let unreadable = chats.join("s1.jsonl");
    std::fs::write(&unreadable, transcript(day, "original")).unwrap();
    let gone = chats.join("s2.jsonl");
    std::fs::write(&gone, transcript(kept, "gone")).unwrap();
    env.rimz().args(["stats", "--json"]).assert().success();
    std::fs::remove_file(&gone).unwrap();
    // Invalid UTF-8 fails `fs::read_to_string` in `parse_qwen_spend` even as root while
    // discovery still completes because the path stays a regular file.
    std::fs::write(&unreadable, b"\xff").unwrap();

    let output = env.rimz().args(["stats", "--rebuild"]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "deferred input cannot report success: {output:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("No saved day changed"), "{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("could not read qwen@default transcripts"),
        "{stderr}"
    );
    assert!(
        stderr.contains(&day.to_string()) && stderr.contains(&kept.to_string()),
        "{stderr}"
    );
    assert!(stderr.contains("stay pending"), "{stderr}");
    assert!(!stderr.contains("no transcripts were found"), "{stderr}");
    let cursor: serde_json::Value = serde_json::from_slice(
        &std::fs::read(env.rimz_home().join("cache/providers/spending.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        cursor["rebuild_days"],
        json!([kept.to_string(), day.to_string()]),
        "the deferred days must persist as pending"
    );
}

#[test]
fn stats_rebuild_names_unusable_format_marks_without_retry_advice() {
    let env = Env::new();
    seed_rebuild_history(&env);
    let format = env.rimz_home().join("accounts/.history/format");
    for mark in [Some("2\n"), Some("broken\n"), None] {
        std::fs::remove_file(&format).unwrap();
        if let Some(mark) = mark {
            std::fs::write(&format, mark).unwrap();
        } else {
            std::fs::create_dir(&format).unwrap();
        }
        let output = env.rimz().args(["stats", "--rebuild"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("format mark is unusable"), "{stderr}");
        assert!(stderr.contains(format.to_str().unwrap()), "{stderr}");
        assert!(!stderr.contains("retry"), "{stderr}");
        if mark.is_none() {
            std::fs::remove_dir(&format).unwrap();
        }
    }
}

#[test]
fn stats_rebuild_conflicts_with_display_flags_and_reports_empty_history() {
    let env = Env::new();
    let output = env.rimz().args(["stats", "--rebuild"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.to_lowercase().contains("nothing to rebuild"),
        "{stdout}"
    );
    for flags in [
        vec!["--json"],
        vec!["--refresh"],
        vec!["--assists"],
        vec!["--agents"],
        vec!["--teams"],
        vec!["--subagents"],
        vec!["--dollars"],
        vec!["--window", "year"],
        vec!["-n", "1"],
        vec!["--all"],
    ] {
        env.rimz()
            .args(["stats", "--rebuild"])
            .args(flags)
            .assert()
            .code(2);
    }
}

#[test]
fn stats_reads_spend_under_an_unnamed_system_zone() {
    let env = Env::new();
    let session = env.home_root.join(".claude/projects/repo/session.jsonl");
    std::fs::create_dir_all(session.parent().unwrap()).unwrap();
    std::fs::write(
        session,
        serde_json::to_vec(&json!({
            "timestamp": jiff::Timestamp::now(),
            "costUSD": 0.25,
            "requestId": "req-1",
            "message": {
                "id": "msg-1",
                "usage": {"input_tokens": 1200, "output_tokens": 80}
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let output = env
        .rimz()
        .env("TZ", "CST-8")
        .arg("stats")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    let spend = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("dollars "))
        .expect("the report's spending row");
    assert_eq!(spend.split_whitespace().nth(4), Some("<$1"), "{stdout}");
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("no IANA name"), "{stderr}");
}

#[test]
fn stats_unattended_rebuild_is_silent_and_records_only_effective_work() {
    let env = Env::new();
    let (day, _) = seed_rebuild_history(&env);
    let cursor = env.rimz_home().join("cache/providers/spending.json");
    for pending in [true, true, false] {
        if pending {
            let mut cache: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&cursor).unwrap()).unwrap();
            cache["rebuild_days"] = json!([day.to_string()]);
            std::fs::write(&cursor, serde_json::to_vec(&cache).unwrap()).unwrap();
        }
        let output = env
            .rimz()
            .args(["stats", "--rebuild", "--unattended"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
    }
    let output = env
        .rimz()
        .args(["stats", "--assists", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["rollup"]["spend_rebuilds"], 1, "{report}");
    let records = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["assist"] == "spend_rebuild")
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "{report}");
    assert_eq!(records[0]["days"], json!([day.to_string()]));
    assert_eq!(records[0]["files"], 2);
    assert_eq!(records[0]["rebuilt"][0]["before_usd"], 2.0);
    assert_eq!(records[0]["rebuilt"][0]["after_usd"], 5.0);
    assert!(records[0]["kept"].as_array().unwrap().is_empty());
    let cache: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&cursor).unwrap()).unwrap();
    assert!(cache.get("rebuild_days").is_none(), "{cache}");
    std::fs::write(env.rimz_home().join("accounts/.history/format"), "2\n").unwrap();
    let output = env
        .rimz()
        .args(["stats", "--rebuild", "--unattended"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
    env.rimz().args(["stats", "--unattended"]).assert().code(2);
}

fn publish_team_effort(env: &Env) {
    use rimz::agents::spending::{
        EffortTally, EffortWindow, ProviderSpendingCache, RoleTally, SpendTally, SpendWindow,
        write_provider_spending_cache,
    };

    let now = jiff::Timestamp::now().as_second() as u64;
    let mut cache = ProviderSpendingCache {
        timezone: "UTC".into(),
        refreshed_at_ms: now * 1000,
        day_cutoff_secs: now,
        chart: rimz::agents::spending::ChartSpend {
            today: (now / 86_400) as i64,
            ..Default::default()
        },
        ..Default::default()
    };
    let spend = SpendWindow {
        usd: 12.0,
        tokens: 100,
        sessions: 2,
        ..Default::default()
    };
    let tally = SpendTally {
        day: spend.clone(),
        week: spend.clone(),
        month: spend.clone(),
        year: spend,
        ..Default::default()
    };
    let effort = EffortWindow {
        active_ms: 45_000,
        from_user: 1,
        from_teammates: 2,
        to_teammates: 7,
    };
    let entry = RoleTally {
        tally: tally.clone(),
        effort: EffortTally {
            day: effort,
            week: effort,
            month: effort,
            year: effort,
        },
    };
    cache.spending.total = tally;
    cache.roles.teams = (0..5)
        .map(|i| {
            (
                format!("team-{i}"),
                std::collections::BTreeMap::from([("coder".into(), entry.clone())]),
            )
        })
        .collect();
    cache.roles.recorded_since_secs = Some(now);
    cache.roles.effort_since_secs = Some(now);
    assert!(write_provider_spending_cache(
        &env.runtime_paths().shared_provider_spending_path(),
        &cache
    ));
}

#[test]
fn stats_panel_shows_teams_with_effort_and_keeps_roles_in_json_only() {
    let env = Env::new();
    publish_team_effort(&env);
    let output = env.rimz().arg("stats").assert().success();
    let text = String::from_utf8_lossy(&output.get_output().stdout);
    for expected in [
        "Teams (today)",
        "AGENT-TIME",
        "MSGS (YOU)",
        "2 other teams",
        "3 (1)",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(!text.contains("coder"), "{text}");
    let output = env.rimz().args(["stats", "--json"]).assert().success();
    let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["teams"].as_array().unwrap().len(), 5);
    assert_eq!(value["teams"][0]["roles"][0]["role"], "coder");
    assert_eq!(value["agents"], json!([]));
}

#[test]
fn stats_teams_envelope_is_uncapped_and_empty_view_names_the_window() {
    let env = Env::new();
    publish_team_effort(&env);
    let output = env
        .rimz()
        .args(["stats", "--teams", "--json"])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(
        value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["as_of", "effort_since", "roles_since", "teams", "window"]
    );
    assert_eq!(value["teams"].as_array().unwrap().len(), 5);
    assert_eq!(value["teams"][0]["active_secs"], 45);
    assert_eq!(
        value["teams"][0]["messages"],
        json!({"total": 3, "from_user": 1})
    );
    assert_eq!(value["teams"][0]["roles"][0]["to_teammates"], 7);
    let output = env.rimz().args(["stats", "--teams"]).assert().success();
    let text = String::from_utf8_lossy(&output.get_output().stdout);
    for name in [
        "team-0",
        "team-1",
        "team-2",
        "team-3",
        "team-4",
        "INPUT",
        "OUTPUT",
        "CACHED",
        "HIT",
        "SESSIONS",
        "AGENT-TIME",
        "MSGS (YOU)",
    ] {
        assert!(text.contains(name), "missing {name}: {text}");
    }
    assert!(
        !text.contains("other teams") && !text.contains("coder"),
        "{text}"
    );
    let mut cache = rimz::agents::spending::read_provider_spending_cache(
        &env.runtime_paths().shared_provider_spending_path(),
    );
    cache.roles.teams.clear();
    assert!(rimz::agents::spending::write_provider_spending_cache(
        &env.runtime_paths().shared_provider_spending_path(),
        &cache
    ));
    let output = env
        .rimz()
        .args(["stats", "--teams", "--window", "week"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        text.contains("No team spend recorded (last 7 days)."),
        "{text}"
    );
    assert!(
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("earlier spend counts as No owner recorded · agent-time and messages since"),
        "{text}"
    );
}

#[test]
fn stats_counts_tmp_evictions_separately_from_sweeps() {
    let env = Env::new();
    let now = jiff::Timestamp::now();
    let mut records = Vec::new();
    for error in [None, None, Some("removal failed")] {
        records.push(json!({
            "at": now, "assist": "tmp_evict", "workspace_id": env.workspace_id,
            "handle": "fox", "reclaimed_bytes": if error.is_none() { 2048 } else { 0 },
            "free_bytes_after": 4096, "floor_bytes": 8192, "error": error
        }));
    }
    for error in [None, Some("sweep failed")] {
        records.push(json!({
            "at": now, "assist": "auto_gc", "workspace_id": env.workspace_id,
            "scope": "machine", "older_than_secs": 604800,
            "reclaimed_bytes": if error.is_none() { 1024 } else { 0 },
            "worktrees_removed": 0, "workspaces_pruned": 0, "files_removed": 0,
            "worktree_paths": ["/worktrees/removed"],
            "messages_archived": 0, "problems": 0, "error": error
        }));
    }
    let logs = env.rimz_home().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let wire = records
        .iter()
        .map(|record| serde_json::to_string(record).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(logs.join("assists.log.jsonl"), wire).unwrap();

    let output = env
        .rimz()
        .args(["stats", "--assists", "--all", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["rollup"]["sweeps"], 1, "{report}");
    assert_eq!(report["rollup"]["tmp_evictions"], 2, "{report}");
    assert_eq!(report["rollup"]["held"]["sweeps"], 1, "{report}");
    assert_eq!(report["rollup"]["held"]["tmp_evictions"], 1, "{report}");
    assert_eq!(report["rollup"]["reclaimed_bytes"], 5120, "{report}");
    assert_eq!(report["events"].as_array().unwrap().len(), 5, "{report}");
    assert!(
        report["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event.get("worktree_paths").is_none()),
        "{report}"
    );

    let output = env
        .rimz()
        .args(["stats", "--assists", "--all"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(text.contains("Auto-gc: 1 (5 KB, 1 held)"), "{text}");
    assert!(text.contains("Temp evictions: 2 (1 held)"), "{text}");
}

#[test]
fn stats_counts_forward_successes_and_retains_refusals_as_held() {
    let env = Env::new();
    let now = jiff::Timestamp::now();
    let records = [
        json!({"at":now,"assist":"port_forward","host":"dev-box","remote":3000,"local":3001}),
        json!({
            "at":now,"assist":"port_forward","host":"dev-box","remote":9000,
            "error":"forwarding disabled"
        }),
    ];
    let logs = env.rimz_home().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let wire = records
        .iter()
        .map(|record| serde_json::to_string(record).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(logs.join("assists.log.jsonl"), wire).unwrap();

    let output = env
        .rimz()
        .args(["stats", "--assists", "--all", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["rollup"]["port_forwards"], 1, "{report}");
    assert_eq!(report["rollup"]["held"]["port_forwards"], 1, "{report}");
    assert_eq!(report["events"].as_array().unwrap().len(), 2, "{report}");
    let output = env
        .rimz()
        .args(["stats", "--assists", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["events"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["events"][0]["assist"], "port_forward");

    let output = env
        .rimz()
        .args(["stats", "--assists", "--all"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(text.contains("Port forwards: 1 (1 held)"), "{text}");
    assert!(
        text.contains("dev-box:3000 forwarded to localhost:3001"),
        "{text}"
    );
    assert!(
        text.contains("dev-box:9000 forward held: forwarding disabled"),
        "{text}"
    );
}

#[test]
fn stats_refresh_requires_a_terminal() {
    let env = Env::new();
    for args in [
        vec!["stats", "--refresh"],
        vec!["stats", "--refresh", "--hold"],
    ] {
        let output = env.rimz().args(args).output().unwrap();
        assert!(!output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "error: `rimz stats --refresh` needs a terminal; use `rimz stats` for one snapshot"
        );
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn stats_renders_account_amendments_in_text_and_json() {
    let env = Env::new();
    let now = jiff::Timestamp::now();
    let records = [
        json!({
            "at": now, "assist": "account_amendment", "kind": "claude",
            "agent_id": "launch_1", "label": "amber", "profile": "lead",
            "from": "default", "to": "work"
        }),
        json!({
            "at": now, "assist": "account_amendment", "kind": "claude",
            "agent_id": "launch_2", "label": "cobalt", "to": "default"
        }),
    ];
    let logs = env.rimz_home().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let wire = records
        .iter()
        .map(|record| serde_json::to_string(record).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(logs.join("assists.log.jsonl"), wire).unwrap();

    let output = env
        .rimz()
        .args(["stats", "--assists", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["rollup"]["account_amendments"], 2, "{report}");
    let events = report["events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "{report}");
    assert!(
        events
            .iter()
            .all(|event| event["assist"] == "account_amendment"),
        "{report}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["from"] == "default" && event["to"] == "work"),
        "{report}"
    );
    assert!(
        events
            .iter()
            .any(|event| event.get("from").is_none() && event["to"] == "default"),
        "{report}"
    );

    let output = env.rimz().args(["stats", "--assists"]).assert().success();
    let text = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(text.contains("Account amendment: 2"), "{text}");
    assert!(
        text.contains("amber (claude) account default → work"),
        "{text}"
    );
    assert!(
        text.contains("cobalt (claude) account (unresolved) → default"),
        "{text}"
    );
}
