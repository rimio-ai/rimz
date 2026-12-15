use serde_json::json;

use rimz::ids::{AgentKind, AgentSessionId};
use rimz::transcript::{TranscriptEntry, TranscriptKind};

use crate::common::Env;
use crate::common::wait::stamped_lane;

#[test]
fn agent_history_folds_keepalives_without_changing_json_turns() {
    let env = Env::new();
    env.record(&env.project_root);
    rimz::agents::pricing::testkit::seed_cache(
        &env.runtime_paths(),
        r#"{"gpt-5-mini":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000005,"cache_read_input_token_cost":0.0,"cache_creation_input_token_cost":0.0}}"#,
    );
    let session = "history-session";
    let session_dir = env.home_root.join(".copilot/session-state").join(session);
    std::fs::create_dir_all(&session_dir).unwrap();
    let transcript = session_dir.join("events.jsonl");
    let keepalive = |age| {
        format!(
            "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\n\
             Cache keepalive, no action needed.\nElapsed age: {age}m"
        )
    };
    let prompts = [
        "implement refresh-token rotation".to_owned(),
        keepalive(5),
        keepalive(10),
        keepalive(15),
        "add coverage for expiry edge cases".to_owned(),
    ];
    let mut events = Vec::new();
    let mut spans = Vec::new();
    for (index, prompt) in prompts.iter().enumerate() {
        let started = jiff::Timestamp::from_second(1_704_110_400 + index as i64 * 300).unwrap();
        let ended = started + jiff::SignedDuration::from_secs(index as i64 + 1);
        events.extend([
            json!({"type":"user.message","timestamp":started.to_string(),
                "data":{"content":prompt}}),
            json!({"type":"assistant.message","timestamp":ended.to_string(),
                "data":{"content":"acknowledged"}}),
            json!({"type":"session.shutdown","id":format!("shutdown-{index}"),
            "timestamp":ended.to_string(),"data":{"modelMetrics":{"gpt-5-mini":{"usage":{
                "inputTokens":125 * (index + 1),"outputTokens":10 * (index + 1),
                "cacheReadTokens":25 * (index + 1)
            }}}}}),
        ]);
        spans.push(
            json!({"type":"span","name":"chat auto","endTime":[ended.as_second(),0],
            "attributes":{"gen_ai.operation.name":"chat","gen_ai.conversation.id":session,
                "gen_ai.response.model":"gpt-5-mini","gen_ai.usage.input_tokens":100,
                "gen_ai.usage.cache_read.input_tokens":25,"gen_ai.usage.output_tokens":10}}),
        );
    }
    for (path, records) in [
        (&transcript, events),
        (&env.home_root.join("copilot-otel.jsonl"), spans),
    ] {
        let mut bytes = Vec::new();
        for record in records {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
        }
        std::fs::write(path, bytes).unwrap();
    }
    for (event, payload) in [
        (
            "userPromptSubmitted",
            json!({"sessionId":session,"prompt":prompts[0]}),
        ),
        (
            "agentStop",
            json!({"sessionId":session,"stopReason":"end_turn","transcriptPath":transcript}),
        ),
    ] {
        let mut command = env.copilot_hook_command(event);
        command.env(
            "COPILOT_OTEL_FILE_EXPORTER_PATH",
            env.home_root.join("copilot-otel.jsonl"),
        );
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        env.drain_hooks();
    }
    let history = |flags: &[&str]| {
        let output = env
            .rimz()
            .args(["agents", "history", session])
            .args(flags)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    let full: serde_json::Value = serde_json::from_slice(&history(&["--json"])).unwrap();
    let records = full.as_array().unwrap();
    assert_eq!(records.len(), 5, "{full}");
    assert_eq!(
        records
            .iter()
            .map(|row| row["prompt"].as_str().unwrap())
            .collect::<Vec<_>>(),
        prompts.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(
        records
            .iter()
            .map(|row| row["fresh_input"].as_u64().unwrap())
            .sum::<u64>(),
        500,
        "{full}"
    );
    let last: serde_json::Value = serde_json::from_slice(&history(&["--json", "-n", "1"])).unwrap();
    assert_eq!(last, json!([records[4]]));
    let human = String::from_utf8(history(&[])).unwrap();
    let tail = String::from_utf8(history(&["-n", "1"])).unwrap();
    assert_eq!(
        (human.lines().count() - 2, human.contains("keepalive ×3")),
        (3, true),
        "{human}"
    );
    assert!(
        human.contains("5 turns · 550 fresh + 125 cached tokens"),
        "{human}"
    );
    assert_eq!(tail.lines().count() - 2, 1, "{tail}");
    assert!(
        tail.contains(&prompts[4]) && !tail.contains("keepalive"),
        "{tail}"
    );
    assert!(
        tail.contains("1 turn · 110 fresh + 25 cached tokens"),
        "{tail}"
    );
}

#[test]
fn agent_history_takes_a_headerless_turns_sender_from_the_rimz_transcript() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = "history-origin";
    let session_dir = env.home_root.join(".copilot/session-state").join(session);
    std::fs::create_dir_all(&session_dir).unwrap();
    let transcript = session_dir.join("events.jsonl");
    let prompts = [
        "continue",
        "continue",
        "plan the rollout",
        "the compaction reminder",
        "first ask\n\ncontinue",
        "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nread the plan",
        "read the plan",
    ];
    let start = |index: usize| {
        let offset = [0, 300, 600, 900, 1200, 1500, 1510][index];
        jiff::Timestamp::from_second(1_704_110_400 + offset).unwrap()
    };
    let mut bytes = Vec::new();
    for (index, prompt) in prompts.iter().enumerate() {
        for record in [
            json!({"type":"user.message","timestamp":start(index).to_string(),
                "data":{"content":prompt}}),
            json!({"type":"assistant.message",
                "timestamp":(start(index) + jiff::SignedDuration::from_secs(5)).to_string(),
                "data":{"content":"acknowledged"}}),
        ] {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
        }
    }
    std::fs::write(&transcript, bytes).unwrap();
    for (event, payload) in [
        (
            "userPromptSubmitted",
            json!({"sessionId":session,"prompt":"register the session"}),
        ),
        (
            "agentStop",
            json!({"sessionId":session,"stopReason":"end_turn","transcriptPath":transcript}),
        ),
    ] {
        let output = env.run_copilot_hook(event, &payload.to_string());
        assert!(output.status.success(), "{output:?}");
    }
    let opener = |index: usize, text: &str, from: Option<&str>, session: &str| {
        let mut entry = agent_entry(
            "copilot",
            session,
            "root",
            TranscriptKind::Prompt,
            text,
            &(start(index) + jiff::SignedDuration::from_millis(200)).to_string(),
        );
        entry.from = from.map(str::to_owned);
        entry
    };
    let submission = rimz::ids::EventId::new();
    let mut lagged = opener(3, "the compaction reminder", Some("rimz"), session);
    lagged.at += jiff::SignedDuration::from_secs(140);
    let mut header = opener(5, "read the plan", Some("@planner"), session);
    header.entry = TranscriptKind::Message;
    for mut entry in [
        opener(0, "continue", Some("rimz"), session),
        opener(1, "continue", None, session),
        opener(2, "plan the rollout", None, "another-session"),
        lagged,
        opener(4, "first ask", None, session),
        opener(4, "continue", Some("rimz"), session),
        header,
    ] {
        if entry.at > start(4) && entry.at < start(5) {
            entry.ingress = Some(submission.clone());
        }
        append_transcript(&env, entry);
    }

    let history = |flags: &[&str]| {
        let output = env
            .rimz()
            .args(["agents", "history", session])
            .args(flags)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let json: serde_json::Value = serde_json::from_str(&history(&["--json"])).unwrap();
    assert_eq!(
        json.as_array()
            .unwrap()
            .iter()
            .map(|turn| turn.get("from").cloned())
            .collect::<Vec<_>>(),
        [
            json!("rimz"),
            json!("user"),
            json!(null),
            json!("rimz"),
            json!("user"),
            json!("@planner"),
            json!(null),
        ]
        .map(Some),
        "{json}"
    );
    assert_eq!(json[4]["prompt"], prompts[4], "{json}");
    let human = history(&[]);
    assert_eq!(
        human
            .lines()
            .skip(1)
            .take(prompts.len())
            .map(|row| row.split_whitespace().nth(7).unwrap())
            .collect::<Vec<_>>(),
        ["rimz", "user", "-", "rimz", "user", "@planner", "-"],
        "{human}"
    );
}

#[test]
fn transcript_and_agent_logs_window_old_history_with_an_all_hint() {
    let env = Env::new();
    let now = jiff::Timestamp::now();
    for (text, at) in [
        (
            "old-history",
            now - jiff::SignedDuration::from_hours(60 * 24),
        ),
        ("recent-history", now),
    ] {
        let mut line = entry(
            "session-history",
            "history",
            TranscriptKind::Prompt,
            text,
            "2026-06-01T00:00:00Z",
        );
        line.at = at;
        append_transcript(&env, line);
    }
    for args in [
        vec!["transcript", "#history"],
        vec!["agents", "logs", "session-history"],
    ] {
        let output = env.rimz().args(&args).arg("--json").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["older_omitted"], true);
        assert_eq!(json["entries"].as_array().unwrap().len(), 1);
        assert_eq!(json["entries"][0]["text"], "recent-history");
        assert!(output.stderr.is_empty());

        let output = env.rimz().args(&args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let hint = String::from_utf8(output.stderr).unwrap();
        assert!(hint.contains("older history"), "{hint}");
        assert!(hint.contains("--all"), "{hint}");
        assert!(hint.contains(args[0]), "{hint}");

        let output = env
            .rimz()
            .args(&args)
            .args(["--all", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(json.get("older_omitted").is_none());
        assert_eq!(json["entries"].as_array().unwrap().len(), 2);
        assert_eq!(json["entries"][0]["text"], "old-history");
    }
}

#[test]
fn empty_window_reports_omitted_history() {
    let env = Env::new();
    let mut old = entry(
        "old-session",
        "old-only",
        TranscriptKind::Prompt,
        "old-history",
        "2026-06-01T00:00:00Z",
    );
    old.at = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(60 * 24);
    append_transcript(&env, old);
    let output = env
        .rimz()
        .args(["transcript", "#old-only", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["entries"], json!([]));
    assert_eq!(json["older_omitted"], true);
    let output = env
        .rimz()
        .args(["transcript", "#old-only"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let hint = String::from_utf8(output.stderr).unwrap();
    assert!(hint.contains("No conversation recorded yet."), "{hint}");
    assert!(
        hint.contains("older history") && hint.contains("--all"),
        "{hint}"
    );
}

#[test]
fn transcript_cli_bounds_human_stdout_but_not_json_or_zero() {
    let env = Env::new();
    for n in 0..25 {
        append_transcript(
            &env,
            entry(
                "bounded",
                "bounded",
                TranscriptKind::Prompt,
                &format!("entry-{n:03}"),
                &recent_time(0).to_string(),
            ),
        );
    }
    for flags in [vec![], vec!["--all"], vec!["--flat"]] {
        let output = env
            .rimz()
            .args(["transcript", "#bounded"])
            .args(flags)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("entry-"))
                .count(),
            20,
            "{text}"
        );
        assert!(!text.contains("entry-000"), "{text}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap().trim(),
            "⋯ last 20 of 25 entries · -n 0 for all"
        );
    }
    let output = env
        .rimz()
        .args(["transcript", "#bounded", "-n", "0"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("entry-"))
            .count(),
        25
    );
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    let output = env
        .rimz()
        .args(["transcript", "#bounded", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["entries"].as_array().unwrap().len(), 25);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[test]
fn root_transcript_filter_stays_in_current_workspace_and_holds_trunks_records_alone() {
    let env = Env::new();
    env.record(&env.project_root);
    let paths = env.store().paths().clone();
    for (id, channel, text) in [
        ("old", Some("project"), "old spelling record"),
        ("legacy", None, "legacy record"),
        ("named-root", Some("root"), "named root record"),
        ("named-main", Some("main"), "named main record"),
        ("other", Some("feature"), "other record"),
    ] {
        let mut entry = TranscriptEntry::new(
            jiff::Timestamp::now(),
            AgentKind::new_unchecked("claude"),
            id.into(),
            TranscriptKind::Prompt,
            text.into(),
        );
        entry.channel = channel.map(rimz::ids::LaneName::dashed);
        entry.from = Some("@sender#project".to_owned());
        rimz::transcript::append(&paths, &entry).unwrap();
    }
    let filtered = |channel: &str| {
        let output = env
            .rimz()
            .args(["transcript", &format!("#{channel}"), "--all"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    // An entry with no lane, with `main`, or with trunk's old spelling, is not trunk's.
    let text = filtered("root");
    assert!(text.contains("named root record"), "{text}");
    for absent in [
        "old spelling record",
        "legacy record",
        "named main record",
        "other record",
    ] {
        assert!(!text.contains(absent), "{absent}: {text}");
    }
    assert!(text.contains("#root"), "{text}");
    // `#main` reads only records on the ordinary lane `main`.
    let main_text = filtered("main");
    assert!(main_text.contains("named main record"), "{main_text}");
    for absent in [
        "old spelling record",
        "legacy record",
        "named root record",
        "other record",
    ] {
        assert!(!main_text.contains(absent), "{absent}: {main_text}");
    }
    // Neither trunk's old spelling nor its path names trunk.
    for channel in ["project", env.project_root.to_str().unwrap()] {
        let text = filtered(channel);
        for absent in ["named root record", "legacy record"] {
            assert!(!text.contains(absent), "{channel}: {absent}: {text}");
        }
    }
    let text = env.rimz().args(["transcript", "--all"]).output().unwrap();
    assert!(text.status.success());
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("@sender#project"), "{text}");
}

#[test]
fn agents_show_ambiguity_excludes_ended_matches() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    for n in 0..12 {
        let mut observation = rimz::agents::AgentLifecycleObservation::new(
            Some(format!("peer-{n}").into()),
            rimz::agents::LifecycleSignal::Registered,
        );
        observation.launch.role = Some("peer".to_owned());
        observation.launch.lane = Some(stamped_lane(&env, &env.project_root, &format!("lane-{n}")));
        observation.agent_pid = Some(env.agent_owner_pid());
        observation.pane_id = Some(rimz::ids::PaneId::from_parts(
            rimz::ids::MuxName::Zellij,
            format!("terminal_{n}"),
        ));
        store
            .append_event(&rimz::EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "session",
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();
        if n < 2 {
            observation.signal = if n == 0 {
                rimz::agents::LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind: rimz::agents::AskKind::Question,
                    ask_id: None,
                    detail: Some("Which strategy?".into()),
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                }
            } else {
                rimz::agents::LifecycleSignal::TurnStarted { turn_id: None }
            };
            store
                .append_event(&rimz::EventEnvelope::agent_lifecycle(
                    env.workspace_id.clone(),
                    "session",
                    "claude",
                    "activity",
                    &observation,
                ))
                .unwrap();
        }
        if n >= 10 {
            observation.signal = rimz::agents::LifecycleSignal::Ended;
            store
                .append_event(&rimz::EventEnvelope::agent_lifecycle(
                    env.workspace_id.clone(),
                    "session",
                    "claude",
                    "SessionEnd",
                    &observation,
                ))
                .unwrap();
        }
    }
    let live = store.snapshot_cached().unwrap();
    assert_eq!(live.agents.len(), 10, "live fixture: {:#?}", live.agents);
    for json in [false, true] {
        let mut command = env.rimz();
        command.args(["agents", "show", "@peer"]);
        if json {
            command.arg("--json");
        }
        let result = command.output().unwrap();
        assert!(
            !result.status.success(),
            "json={json}: stdout={} stderr={}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains("matches 10 live agents; pick one:"),
            "{stderr}"
        );
        assert!(!stderr.contains("lane-10"), "{stderr}");
        assert!(
            stderr.contains("… and 2 more (rimz agents list --all)"),
            "{stderr}"
        );
        let rows: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains(" agents show "))
            .collect();
        assert_eq!(rows.len(), 8, "{stderr}");
        assert!(
            rows[0].contains("'@peer#lane-0'") && rows[0].contains("waiting"),
            "{stderr}"
        );
        assert!(
            rows[1].contains("'@peer#lane-1'") && rows[1].contains("running"),
            "{stderr}"
        );
        for row in rows {
            let args = shlex::split(row.trim()).unwrap();
            assert_eq!(&args[1..3], &["agents", "show"]);
            assert!(args[3].starts_with("@peer#lane-"), "{row}");
            let resolved = env
                .rimz()
                .args(["agents", "show", &args[3], "--json"])
                .output()
                .unwrap();
            assert!(resolved.status.success(), "{resolved:?}");
        }
    }
}

#[test]
fn agents_show_json_miss_exits_non_zero() {
    let env = Env::new();
    env.record(&env.project_root);
    let result = env
        .rimz()
        .args(["agents", "show", "@nobody", "--json"])
        .output()
        .unwrap();
    assert!(!result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
}

#[test]
fn agents_show_from_main_checkout_uses_callers_channel() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    for (n, role, channel) in [(0, "caller", "a"), (1, "peer", "a"), (2, "peer", "b")] {
        let mut observation = rimz::agents::AgentLifecycleObservation::new(
            Some(format!("session-{n}").into()),
            rimz::agents::LifecycleSignal::Registered,
        );
        observation.launch.role = Some(role.to_owned());
        observation.launch.lane = Some(stamped_lane(&env, &env.project_root, channel));
        observation.agent_pid = Some(env.agent_owner_pid());
        observation.pane_id = Some(rimz::ids::PaneId::from_parts(
            rimz::ids::MuxName::Zellij,
            format!("terminal_{n}"),
        ));
        store
            .append_event(&rimz::EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "session",
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();
    }
    assert_eq!(store.snapshot_cached().unwrap().agents.len(), 3);
    let result = env
        .rimz()
        .args(["agents", "show", "@peer", "--json"])
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "session-0")
        .env_remove("RIMZ_CHANNEL")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["agent"]["id"], "session-1");
}

#[test]
fn transcript_live_ambiguity_matches_agents_show() {
    let env = Env::new();
    env.record(&env.project_root);
    register_address_peer(&env, "claude", "live-a", "peer", "a", 1);
    register_address_peer(&env, "claude", "live-b", "peer", "b", 2);
    let show = env
        .rimz()
        .args(["agents", "show", "@peer"])
        .output()
        .unwrap();
    assert!(!show.status.success());
    let transcript = env.rimz().args(["transcript", "@peer"]).output().unwrap();
    assert!(
        !transcript.status.success(),
        "an empty log must not hide live ambiguity"
    );
    for output in [&show, &transcript] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("matches 2 live agents; pick one:"),
            "{stderr}"
        );
        assert!(
            stderr.contains("'@peer#a'") && stderr.contains("'@peer#b'"),
            "{stderr}"
        );
    }
}

#[test]
fn agents_show_cross_lane_miss_keeps_live_correction() {
    let env = Env::new();
    env.record(&env.project_root);
    register_address_peer(&env, "claude", "live-b", "peer", "b", 1);
    for n in 0..10 {
        let id = format!("ended-{n}");
        register_address_peer(&env, "claude", &id, "peer", "archive", n + 2);
        let observation = rimz::agents::AgentLifecycleObservation::new(
            Some(id.into()),
            rimz::agents::LifecycleSignal::Ended,
        );
        env.store()
            .append_event(&rimz::EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "session",
                "claude",
                "SessionEnd",
                &observation,
            ))
            .unwrap();
    }
    let output = env
        .rimz()
        .args(["agents", "show", "@peer"])
        .env("RIMZ_CHANNEL", "a")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("try:") && stderr.contains("'@peer#b'"),
        "{stderr}"
    );
    assert!(!stderr.contains("matches 11"), "{stderr}");
    let output = env
        .rimz()
        .args(["agents", "show", "@peer"])
        .env("RIMZ_CHANNEL", "archive")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("matches 10 recorded agents; pick one:"),
        "{stderr}"
    );
}

#[test]
fn agents_show_stopped_petname_from_another_lane() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some("stopped-session".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    observation.agent_name = Some("calm-otter".into());
    observation.launch.lane = Some(stamped_lane(&env, &env.project_root, "b"));
    observation.agent_pid = Some(env.agent_owner_pid());
    observation.pane_id = Some(rimz::ids::PaneId::from_parts(
        rimz::ids::MuxName::Zellij,
        "terminal_1",
    ));
    for (signal, hook) in [
        (rimz::agents::LifecycleSignal::Registered, "SessionStart"),
        (rimz::agents::LifecycleSignal::Ended, "SessionEnd"),
    ] {
        observation.signal = signal;
        env.store()
            .append_event(&rimz::EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "session",
                "claude",
                hook,
                &observation,
            ))
            .unwrap();
    }
    let output = env
        .rimz()
        .args(["agents", "show", "@calm-otter", "--json"])
        .env("RIMZ_CHANNEL", "a")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["agent"]["id"], "stopped-session");
}

#[test]
fn transcript_from_main_checkout_resolves_peer_and_me() {
    let env = Env::new();
    env.record(&env.project_root);
    for (n, role, channel) in [(0, "caller", "a"), (1, "peer", "a"), (2, "peer", "b")] {
        let id = format!("session-{n}");
        register_address_peer(&env, "claude", &id, role, channel, n);
        let mut line = entry(
            &id,
            channel,
            TranscriptKind::Prompt,
            &id,
            &recent_time(0).to_string(),
        );
        line.role = Some(role.to_owned());
        append_transcript(&env, line);
    }
    for (command, target, wanted) in [
        (vec!["transcript"], "@peer", "session-1"),
        (vec!["transcript"], "@me", "session-0"),
        (vec!["agents", "logs"], "@me", "session-0"),
        (vec!["transcript"], "session-2", "session-2"),
        (vec!["transcript"], "zellij:terminal_1", "session-1"),
    ] {
        let result = env
            .rimz()
            .args(command)
            .args([target, "--json"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "session-0")
            .env_remove("RIMZ_CHANNEL")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "target={target}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let lines = json["entries"].as_array().unwrap();
        assert_eq!(lines.len(), 1, "{json}");
        assert_eq!(lines[0]["text"], wanted);
    }
}

#[test]
fn transcript_live_empty_focus_does_not_use_other_channel_lines() {
    let env = Env::new();
    env.record(&env.project_root);
    register_address_peer(&env, "claude", "live-a", "peer", "a", 1);
    let mut other = entry(
        "old-b",
        "b",
        TranscriptKind::Prompt,
        "other lane",
        &recent_time(0).to_string(),
    );
    other.role = Some("peer".to_owned());
    append_transcript(&env, other);
    for command in [vec!["transcript"], vec!["agents", "logs"]] {
        let result = env.rimz().args(command).arg("@peer#a").output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.starts_with("@peer#a has no messages yet (launched "),
            "{stderr}"
        );
        assert!(stderr.trim().ends_with(" ago, no turn opened)"), "{stderr}");
        assert!(result.stdout.is_empty());
    }
    let result = env
        .rimz()
        .args(["transcript", "@peer#a", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["entries"], json!([]));
}

#[test]
fn transcript_unknown_target_with_empty_log_fails() {
    assert_unknown_transcript_target(false);
}

#[test]
fn transcript_unknown_target_with_populated_log_uses_resolver_error() {
    assert_unknown_transcript_target(true);
}

fn assert_unknown_transcript_target(populated: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    if populated {
        append_transcript(
            &env,
            entry(
                "old-a",
                "a",
                TranscriptKind::Prompt,
                "hello",
                &recent_time(0).to_string(),
            ),
        );
    }
    let result = env.rimz().args(["transcript", "@ghost"]).output().unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("no agent matches target `@ghost`"),
        "{stderr}"
    );
    assert!(stderr.contains("rimz agents list"), "{stderr}");
}

#[test]
fn transcript_historical_ambiguity_round_trips() {
    assert_historical_ambiguity_round_trips(false);
}

#[test]
fn transcript_shadowed_historical_candidates_round_trip() {
    assert_historical_ambiguity_round_trips(true);
}

fn assert_historical_ambiguity_round_trips(shadowed: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    for channel in ["a", "b"] {
        let mut line = entry(
            &format!("old-{channel}"),
            channel,
            TranscriptKind::Prompt,
            channel,
            &recent_time(0).to_string(),
        );
        line.role = Some("coder".to_owned());
        append_transcript(&env, line);
    }
    if shadowed {
        register_address_peer(&env, "codex", "live-a", "coder", "a", 1);
    }
    let result = env.rimz().args(["transcript", "@claude"]).output().unwrap();
    assert!(
        !result.status.success(),
        "historical channels must not silently pick one"
    );
    let first = if shadowed { "old-a" } else { "@coder#a" };
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains(&format!("matches 2 agents: {first}, @coder#b")),
        "{stderr}"
    );
    for (address, wanted) in [(first, "a"), ("@coder#b", "b")] {
        let result = env
            .rimz()
            .args(["transcript", address, "--json"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(json["entries"][0]["text"], wanted, "{json}");
    }
}

fn register_address_peer(env: &Env, kind: &str, id: &str, role: &str, channel: &str, pane: u32) {
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some(id.into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    observation.launch.role = Some(role.to_owned());
    observation.launch.lane = Some(stamped_lane(env, &env.project_root, channel));
    observation.agent_pid = Some(env.agent_owner_pid());
    observation.pane_id = Some(rimz::ids::PaneId::from_parts(
        rimz::ids::MuxName::Zellij,
        format!("terminal_{pane}"),
    ));
    env.store()
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "session",
            kind,
            "SessionStart",
            &observation,
        ))
        .unwrap();
}

#[test]
fn transcript_renders_durable_turns_asks_answers_and_channels() {
    let env = Env::new();
    env.record(&env.project_root);
    if env.skip_if_sandboxed() {
        return;
    }
    let branch = "feature-transcript";
    let other = "other-transcript";
    let claude_path = env.home_root.join("first-chat.jsonl");
    write_claude_transcript(&claude_path, "draft answer", "final answer");

    register_claude_turn(
        &env,
        "sess-transcript-a",
        branch,
        &claude_path,
        "first prompt",
    );
    register_codex_turn(
        &env,
        "sess-transcript-b",
        branch,
        "second prompt",
        "second answer",
    );
    register_codex_turn(
        &env,
        "sess-transcript-c",
        other,
        "other prompt",
        "other answer",
    );
    let single = run_ok(
        env.rimz()
            .args(["transcript", "sess-transcript-a", "--worktree", branch]),
    );
    assert!(single.contains("#feature-transcript"), "{single}");
    assert!(single.contains(" user  → @claude"), "{single}");
    assert!(single.contains("\nfirst prompt"), "{single}");
    assert!(single.contains("@claude"), "{single}");
    assert!(single.contains("│ final answer"), "{single}");
    assert!(!single.contains("needs attention"), "{single}");
    assert!(
        !single.contains("draft answer"),
        "durable log stores the turn-final assistant message only:\n{single}"
    );

    let channel = run_ok(env.rimz().args(["transcript", "#feature-transcript"]));
    assert!(channel.contains("#feature-transcript"), "{channel}");
    assert!(channel.contains(" user  → @claude"), "{channel}");
    assert!(channel.contains("\nfirst prompt"), "{channel}");
    assert!(channel.contains("@claude"), "{channel}");
    assert!(channel.contains("│ final answer"), "{channel}");
    assert!(channel.contains(" user  → @codex"), "{channel}");
    assert!(channel.contains("\nsecond prompt"), "{channel}");
    assert!(channel.contains("@codex"), "{channel}");
    assert!(channel.contains("│ second answer"), "{channel}");
    assert!(!channel.contains("other prompt"), "{channel}");

    let all = run_ok(env.rimz().args(["transcript", "@all", "--all"]));
    assert!(all.contains("@claude#feature-transcript"), "{all}");
    assert!(all.contains("@codex#feature-transcript"), "{all}");
    assert!(all.contains("@codex#other-transcript"), "{all}");

    let json = run_ok(env.rimz().args([
        "transcript",
        "sess-transcript-a",
        "--worktree",
        branch,
        "--json",
    ]));
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("transcript json");
    assert!(parsed.get("asks").is_none(), "{parsed}");
    let entries = parsed["entries"].as_array().expect("entries");
    assert!(entries.iter().any(|entry| {
        entry["from"] == "user" && entry["to"] == "@claude" && entry["text"] == "first prompt"
    }));
    assert!(
        entries
            .iter()
            .any(|entry| { entry["from"] == "@claude" && entry["text"] == "final answer" })
    );
    assert!(entries.iter().all(|entry| {
        !entry["text"]
            .as_str()
            .is_some_and(|text| text.contains("needs attention"))
    }));
    push_pending_agent_ask(&env, "sess-transcript-a");
    let show = run_ok(env.rimz().args(["agents", "show", "sess-transcript-a"]));
    assert!(show.contains("waiting:"), "{show}");
    assert!(show.contains("approve patch [allow, deny]"), "{show}");
    let transcript_after_pending =
        run_ok(
            env.rimz()
                .args(["transcript", "sess-transcript-a", "--worktree", branch]),
        );
    assert!(
        transcript_after_pending.contains("approve patch"),
        "{transcript_after_pending}"
    );
    assert!(
        transcript_after_pending.contains("◌ unanswered"),
        "{transcript_after_pending}"
    );
    assert!(
        !transcript_after_pending.contains("needs attention"),
        "{transcript_after_pending}"
    );
}

#[test]
fn transcript_records_native_ask_question_context_and_answer() {
    let env = Env::new();
    env.record(&env.project_root);
    let branch = "native-ask-transcript";
    let session_id = "sess-native-ask";
    let claude_path = env.home_root.join("native-ask-chat.jsonl");
    write_claude_ask_transcript(&claude_path, "here is my read");
    let transcript = claude_path.to_string_lossy().into_owned();

    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );
    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": "review deployment options",
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );
    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": session_id,
            "tool_name": "AskUserQuestion",
            "tool_input": {
                "questions": [{
                    "question": "Choose deployment path?",
                    "options": [
                        {
                            "label": "safe",
                            "description": "Use staged rollout with rollback ready."
                        },
                        { "label": "fast" }
                    ]
                }]
            },
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );
    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": session_id,
            "tool_name": "AskUserQuestion",
            "tool_response": {
                "annotations": {},
                "answers": { "Choose deployment path?": "safe" },
                "questions": [{
                    "question": "Choose deployment path?",
                    "header": "Path",
                    "options": [
                        {
                            "label": "safe",
                            "description": "Use staged rollout with rollback ready."
                        },
                        { "label": "fast" }
                    ]
                }]
            },
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );

    let output = run_ok(env.rimz().args(["transcript", &format!("#{branch}")]));
    assert!(output.contains("here is my read"), "{output}");
    assert!(output.contains("│ │ Choose deployment path?"), "{output}");
    assert!(output.contains("│ │ ● safe — user"), "{output}");
    assert!(
        output.contains("│ │     Use staged rollout with rollback ready."),
        "{output}"
    );
    assert!(output.contains("│ │ ○ fast"), "{output}");
    assert_eq!(output.matches(" user  → @claude").count(), 1, "{output}");
    assert!(!output.contains("\"answers\""), "{output}");
    assert!(!output.contains("claude needs attention"), "{output}");

    let json = run_ok(
        env.rimz()
            .args(["transcript", &format!("#{branch}"), "--json"]),
    );
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("transcript json");
    let entries = parsed["entries"].as_array().expect("entries");
    assert!(entries.iter().any(|entry| {
        entry["questions"].as_array().is_some_and(|questions| {
            questions.first().is_some_and(|question| {
                question["question"] == "Choose deployment path?"
                    && question["options"].as_array().is_some_and(|options| {
                        options.len() == 2
                            && options[0]
                                == json!({
                                    "label": "safe",
                                    "description": "Use staged rollout with rollback ready."
                                })
                            && options[1] == json!("fast")
                    })
            })
        })
    }));
    assert!(entries.iter().any(|entry| {
        entry["answers"].as_array().is_some_and(|answers| {
            answers.first().is_some_and(|answer| {
                answer["question"] == "Choose deployment path?"
                    && answer["chosen"]
                        .as_array()
                        .is_some_and(|chosen| chosen.first() == Some(&json!("safe")))
            })
        })
    }));
}

#[test]
fn transcript_records_pane_typed_prompt_as_open_ask_answer() {
    let env = Env::new();
    env.record(&env.project_root);
    let branch = "pane-answer-transcript";
    let session_id = "sess-pane-answer";
    let claude_path = env.home_root.join("pane-answer-chat.jsonl");
    write_claude_ask_transcript(&claude_path, "here is my read");
    let transcript = claude_path.to_string_lossy().into_owned();

    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );
    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": "review deployment options",
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );
    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": session_id,
            "tool_name": "AskUserQuestion",
            "tool_input": {
                "questions": [{
                    "question": "Choose deployment path?",
                    "options": [
                        { "label": "safe" },
                        { "label": "fast" }
                    ]
                }]
            },
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );
    run_hook(
        &env,
        "claude",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": "Ship after staging finishes.",
            "worktree_branch": branch,
            "transcript_path": transcript.as_str(),
        }),
    );

    let output = run_ok(env.rimz().args(["transcript", &format!("#{branch}")]));
    assert!(output.contains("│ │ Choose deployment path?"), "{output}");
    assert!(
        output.contains("│ │ ● other: Ship after staging finishes. — user"),
        "{output}"
    );
    assert!(!output.contains("◌ unanswered"), "{output}");
    assert_eq!(output.matches(" user  → @claude").count(), 1, "{output}");

    let entries = rimz::transcript::read_all(env.store().paths()).expect("read transcript");
    let ask = entries
        .iter()
        .find(|entry| entry.entry == TranscriptKind::Ask)
        .expect("ask entry");
    let answer = entries
        .iter()
        .find(|entry| entry.entry == TranscriptKind::Answer)
        .expect("answer entry");
    assert_eq!(answer.id, ask.id);
    assert_eq!(answer.from.as_deref(), Some("user"));
    assert_eq!(answer.answers[0].chosen, ["Ship after staging finishes."]);
    assert!(
        !entries.iter().any(|entry| {
            entry.entry == TranscriptKind::Prompt && entry.text == "Ship after staging finishes."
        }),
        "{entries:#?}"
    );
}

#[test]
fn transcript_groups_chronological_entries_across_append_order() {
    let env = Env::new();
    let branch = "chronological-transcript";
    append_transcript(
        &env,
        entry(
            "sess-order",
            branch,
            TranscriptKind::Prompt,
            "first prompt",
            &recent_time(0).to_string(),
        ),
    );
    append_transcript(
        &env,
        entry(
            "sess-order",
            branch,
            TranscriptKind::Prompt,
            "second prompt",
            &recent_time(3).to_string(),
        ),
    );
    append_transcript(
        &env,
        entry(
            "sess-order",
            branch,
            TranscriptKind::Assistant,
            "first answer",
            &recent_time(2).to_string(),
        ),
    );
    append_transcript(
        &env,
        entry(
            "sess-order",
            branch,
            TranscriptKind::Assistant,
            "second answer",
            &recent_time(4).to_string(),
        ),
    );

    let output = run_ok(
        env.rimz()
            .args(["transcript", "sess-order", "--worktree", branch]),
    );

    assert!(output.contains(" user  → @claude"), "{output}");
    assert!(output.contains("\nfirst prompt"), "{output}");
    assert!(output.contains("@claude"), "{output}");
    assert!(output.contains("│ first answer"), "{output}");
    assert!(output.contains("\nsecond prompt"), "{output}");
    assert!(output.contains("│ second answer"), "{output}");
    assert!(
        output.find("first answer").unwrap() < output.find("second prompt").unwrap(),
        "{output}"
    );
}

#[test]
fn transcript_exact_session_target_filters_same_handle_peers() {
    let env = Env::new();
    let branch = "same-handle-transcript";
    append_transcript(
        &env,
        entry(
            "sess-same-a",
            branch,
            TranscriptKind::Prompt,
            "prompt from a",
            &recent_time(0).to_string(),
        ),
    );
    append_transcript(
        &env,
        entry(
            "sess-same-a",
            branch,
            TranscriptKind::Assistant,
            "answer from a",
            &recent_time(1).to_string(),
        ),
    );
    append_transcript(
        &env,
        entry(
            "sess-same-b",
            branch,
            TranscriptKind::Prompt,
            "prompt from b",
            &recent_time(2).to_string(),
        ),
    );
    append_transcript(
        &env,
        entry(
            "sess-same-b",
            branch,
            TranscriptKind::Assistant,
            "answer from b",
            &recent_time(3).to_string(),
        ),
    );

    let one = run_ok(
        env.rimz()
            .args(["transcript", "sess-same-a", "--worktree", branch]),
    );
    assert!(one.contains("prompt from a"), "{one}");
    assert!(one.contains("answer from a"), "{one}");
    assert!(!one.contains("prompt from b"), "{one}");
    assert!(!one.contains("answer from b"), "{one}");

    let latest = run_ok(
        env.rimz()
            .args(["transcript", &format!("@claude#{branch}")]),
    );
    assert!(!latest.contains("prompt from a"), "{latest}");
    assert!(!latest.contains("answer from a"), "{latest}");
    assert!(latest.contains("prompt from b"), "{latest}");
    assert!(latest.contains("answer from b"), "{latest}");
}

#[test]
fn transcript_attributes_agent_messages_and_filters_agent_view() {
    let env = Env::new();
    let branch = "attribution-transcript";
    append_transcript(
        &env,
        message_entry(
            "claude",
            "sess-attribution-claude",
            branch,
            "@codex",
            "ack",
            &recent_time(0).to_string(),
        ),
    );
    append_transcript(
        &env,
        agent_entry(
            "claude",
            "sess-attribution-claude",
            branch,
            TranscriptKind::Assistant,
            "visible claude reply",
            &recent_time(1).to_string(),
        ),
    );
    append_transcript(
        &env,
        message_entry(
            "codex",
            "sess-attribution-codex",
            branch,
            "@claude",
            "do the thing",
            &recent_time(2).to_string(),
        ),
    );
    append_transcript(
        &env,
        agent_entry(
            "codex",
            "sess-attribution-codex",
            branch,
            TranscriptKind::Assistant,
            "visible codex reply",
            &recent_time(3).to_string(),
        ),
    );

    let channel = run_ok(env.rimz().args(["transcript", "#attribution-transcript"]));
    assert!(channel.contains("@claude → @codex"), "{channel}");
    assert!(channel.contains("\ndo the thing"), "{channel}");
    assert!(channel.contains("@codex → @claude"), "{channel}");
    assert!(channel.contains("\nack"), "{channel}");
    assert!(channel.contains("@claude"), "{channel}");
    assert!(channel.contains("│ visible claude reply"), "{channel}");
    assert!(channel.contains("@codex"), "{channel}");
    assert!(channel.contains("│ visible codex reply"), "{channel}");

    let codex = run_ok(
        env.rimz()
            .args(["transcript", "@codex#attribution-transcript"]),
    );
    assert!(codex.contains("@claude → @codex"), "{codex}");
    assert!(codex.contains("\ndo the thing"), "{codex}");
    assert!(codex.contains("@codex → @claude"), "{codex}");
    assert!(codex.contains("\nack"), "{codex}");
    assert!(codex.contains("│ visible codex reply"), "{codex}");
    assert!(!codex.contains("visible claude reply"), "{codex}");
}

#[test]
fn transcript_hook_records_routed_prompt_as_message_entry() {
    let env = Env::new();
    env.record(&env.project_root);
    let branch = "hook-routed-transcript";
    register_codex_turn(
        &env,
        "sess-hook-routed",
        branch,
        "Type: AGENT_MESSAGE\nFrom: @claude\nContent:\nship it",
        "codex reply",
    );

    let entries = rimz::transcript::read_all(env.store().paths()).expect("read log");
    let message = entries
        .iter()
        .find(|entry| {
            entry.agent_id.as_str() == "sess-hook-routed" && entry.entry == TranscriptKind::Message
        })
        .expect("message entry");
    assert_eq!(message.from.as_deref(), Some("@claude"));
    assert_eq!(message.text, "ship it");
    assert!(entries.iter().all(|entry| {
        entry.entry != TranscriptKind::Prompt || !entry.text.starts_with("Type: AGENT_MESSAGE")
    }));

    let output = run_ok(env.rimz().args(["transcript", "#hook-routed-transcript"]));
    assert!(output.contains("@claude → @codex"), "{output}");
    assert!(output.contains("\nship it"), "{output}");
    assert!(output.contains("@codex"), "{output}");
    assert!(output.contains("│ codex reply"), "{output}");
}

#[test]
fn signal_delivery_is_acknowledged_and_hidden_from_rendered_transcript() {
    use rimz::store::message::{
        DeliveryGate, HarnessNotice, MessageRecord, MessageSender, MessageStatus,
    };

    let env = Env::new();
    env.record(&env.project_root);
    let session_id = "sess-signal-transcript";
    let branch = "signal-transcript";
    register_codex_turn(&env, session_id, branch, "visible request", "initial reply");
    let store = env.store();
    let snapshot = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("snapshot");
    let recipient = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == session_id)
        .expect("registered recipient");
    let mut record = MessageRecord::new(
        env.workspace_id.clone(),
        recipient,
        "CI failed; inspect the build log.".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Signal,
    });
    record.status = MessageStatus::Sent;
    record.last_sent_at = Some(jiff::Timestamp::from_second(1_000).expect("fixed timestamp"));
    store
        .queue_message(&record, "rimz-test")
        .expect("seed sent signal");
    let prompt = "Type: SIGNAL\nFrom: @rimz\nContent:\n".to_owned() + &record.text;
    assert!(prompt.starts_with("Type: SIGNAL\n"));
    run_hook(
        &env,
        "codex",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": prompt,
            "worktree_branch": branch,
            "worktree_path": env.home_root.join(branch).display().to_string(),
        }),
    );

    assert!(store.list_messages().expect("live queue").is_empty());
    let history = store.list_message_history().expect("history");
    let delivered = history
        .iter()
        .find(|row| row.message_id == record.message_id)
        .expect("acknowledged signal");
    assert_eq!(delivered.status, MessageStatus::Delivered);
    let entries = rimz::transcript::read_all(store.paths()).expect("transcript");
    let signal = entries
        .iter()
        .find(|entry| entry.message_id.as_ref() == Some(&record.message_id))
        .expect("signal transcript entry");
    assert_eq!(signal.entry, TranscriptKind::Wait);
    assert_eq!(signal.from.as_deref(), Some("@rimz"));
    assert_eq!(signal.text, record.text);
    let output = run_ok(env.rimz().args(["transcript", "#signal-transcript"]));
    assert!(output.contains("visible request"), "{output}");
    assert!(!output.contains(&record.text), "{output}");
    assert!(!output.contains("Type: SIGNAL"), "{output}");
    let output = run_ok(
        env.rimz()
            .args(["transcript", "#signal-transcript", "--json", "--flat"]),
    );
    let json: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert!(
        json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["text"] == record.text),
        "{output}"
    );
}

#[test]
fn transcript_hook_records_a_bare_user_prompt_as_the_users() {
    let env = Env::new();
    env.record(&env.project_root);
    register_codex_turn(
        &env,
        "sess-hook-user",
        "hook-user-transcript",
        "check this",
        "checked",
    );

    let entries = rimz::transcript::read_all(env.store().paths()).expect("read log");
    let prompt = entries
        .iter()
        .find(|entry| {
            entry.agent_id.as_str() == "sess-hook-user" && entry.entry == TranscriptKind::Prompt
        })
        .expect("prompt entry");
    assert_eq!(prompt.from, None);
    assert_eq!(prompt.text, "check this");
}

#[test]
fn transcript_scopes_launched_child_and_attributes_brief() {
    let env = Env::new();
    env.record(&env.project_root);
    let branch = "launched-child-transcript";
    let store = env.store();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("parent-transcript-session");
    store
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            "rimz-test",
            &parent_kind,
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: parent_id.clone(),
                launch_id: None,
                agent_name: "steady-parent".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    role: Some("planner".to_owned()),
                    lane: Some(stamped_lane(&env, &env.home_root.join(branch), branch)),
                    ..Default::default()
                },
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.home_root.join(branch).display().to_string()),
                worktree_branch: Some(branch.to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .expect("seed parent");
    let mut parent_entry = agent_entry(
        "claude",
        parent_id.as_str(),
        branch,
        TranscriptKind::Prompt,
        "root conversation",
        &recent_time(0).to_string(),
    );
    parent_entry.role = Some("planner".to_owned());
    append_transcript(&env, parent_entry);

    let child_kind = AgentKind::new_unchecked("codex");
    let child_id = AgentSessionId::from("child-transcript-session");
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        child_kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "inspect the launch path".to_owned(),
        env.home_root.join(branch),
    );
    run.agent_id = Some(child_id.clone());
    run.agent_name = Some("swift-child".to_owned());
    run.subagent = true;
    rimz::harness::run::create(store.paths(), &run).expect("create child run");
    store
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            "rimz-test",
            &child_kind,
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: child_id.clone(),
                launch_id: None,
                agent_name: "swift-child".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    parent_agent_id: Some(parent_id.clone()),
                    parent_agent_kind: Some(parent_kind),
                    launch_depth: Some(1),
                    lane: Some(stamped_lane(&env, &env.home_root.join(branch), branch)),
                    ..Default::default()
                },
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: Some(run.run_id.clone()),
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.home_root.join(branch).display().to_string()),
                worktree_branch: Some(branch.to_owned()),
                prompt: Some(run.prompt.clone()),
                description: None,
            },
        ))
        .expect("seed child");

    run_hook_for_run(
        &env,
        "codex",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": child_id.as_str(),
            "prompt": run.prompt,
            "worktree_branch": branch,
            "worktree_path": env.home_root.join(branch),
        }),
        &run.run_id,
        "swift-child",
    );
    run_hook_for_run(
        &env,
        "codex",
        json!({
            "hook_event_name": "Stop",
            "session_id": child_id.as_str(),
            "last_assistant_message": "child answer",
            "worktree_branch": branch,
            "worktree_path": env.home_root.join(branch),
        }),
        &run.run_id,
        "swift-child",
    );

    let channel = run_ok(env.rimz().args(["transcript", &format!("#{branch}")]));
    assert!(channel.contains("root conversation"), "{channel}");
    assert!(!channel.contains("inspect the launch path"), "{channel}");
    assert!(!channel.contains("child answer"), "{channel}");
    let channel_json = run_ok(
        env.rimz()
            .args(["transcript", &format!("#{branch}"), "--json"]),
    );
    assert!(
        !channel_json.contains("inspect the launch path"),
        "{channel_json}"
    );
    assert!(!channel_json.contains("child answer"), "{channel_json}");

    let child = run_ok(env.rimz().args(["transcript", "@swift-child", "--all"]));
    assert!(child.contains("@planner → @codex"), "{child}");
    assert!(child.contains("inspect the launch path"), "{child}");
    assert!(child.contains("child answer"), "{child}");

    let parent = run_ok(env.rimz().args(["transcript", parent_id.as_str(), "--all"]));
    assert!(parent.contains("root conversation"), "{parent}");
    assert!(!parent.contains("inspect the launch path"), "{parent}");
    assert!(!parent.contains("child answer"), "{parent}");
}

#[test]
fn transcript_defaults_to_live_session_and_archives_prior_life() {
    let env = Env::new();
    env.record(&env.project_root);
    let branch = "living-transcript";
    let ask_id = rimz::ids::AskId::parse("ask_0000000000000001").unwrap();
    let mut prior_ask = entry(
        "sess-prior-life",
        branch,
        TranscriptKind::Ask,
        "Prior question?",
        &recent_time(60).to_string(),
    );
    prior_ask.id = Some(ask_id.clone());
    append_transcript(&env, prior_ask);
    append_transcript(
        &env,
        entry(
            "sess-prior-life",
            branch,
            TranscriptKind::Prompt,
            "prior prompt",
            &recent_time(0).to_string(),
        ),
    );
    register_live_codex_turn(
        &env,
        "sess-current-life",
        branch,
        "current prompt",
        "current answer",
    );
    let mut late_answer = entry(
        "sess-prior-life",
        branch,
        TranscriptKind::Answer,
        "late choice",
        "2098-01-01T00:00:00Z",
    );
    late_answer.id = Some(ask_id);
    late_answer.from = Some("user".to_owned());
    append_transcript(&env, late_answer);
    append_transcript(
        &env,
        entry(
            "sess-prior-life",
            branch,
            TranscriptKind::Prompt,
            "outside the window",
            &(recent_time(0) - jiff::SignedDuration::from_hours(60 * 24)).to_string(),
        ),
    );

    let output = env
        .rimz()
        .args(["transcript", &format!("#{branch}")])
        .output()
        .expect("spawn transcript");
    assert!(
        output.status.success(),
        "command failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("current prompt"), "{stdout}");
    assert!(stdout.contains("current answer"), "{stdout}");
    assert!(!stdout.contains("prior prompt"), "{stdout}");
    assert!(
        !stdout.contains("Prior question?") && !stdout.contains("late choice"),
        "{stdout}"
    );
    assert!(
        stderr.contains("3 earlier entries from a prior session"),
        "{stderr}"
    );
    let prior_date = recent_time(60)
        .to_zoned_datetime(rimz::config::MachineConfig::default().time_zone())
        .strftime("%a, %b %-d %Y")
        .to_string();
    assert!(
        stderr.contains(&format!("({prior_date})")) && !stderr.contains(" 209"),
        "the stamp uses the prior session's last arrival, not its carried answer: {stderr}"
    );
    assert!(
        stderr.contains("rimz transcript '#living-transcript' --all"),
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("--all").count(),
        1,
        "one hint names the --all command when older files were skipped too: {stderr}"
    );

    append_transcript(
        &env,
        entry(
            "sess-current-life",
            branch,
            TranscriptKind::Prompt,
            "third live entry",
            "2099-01-01T00:00:00Z",
        ),
    );
    for (last, has_note) in [("1", false), ("3", true)] {
        let output = env
            .rimz()
            .args(["transcript", &format!("#{branch}"), "-n", last])
            .output()
            .unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains("earlier entr"), has_note, "{stderr}");
    }

    let all = run_ok(
        env.rimz()
            .args(["transcript", &format!("#{branch}"), "--all"]),
    );
    assert!(!all.contains("History archive"), "{all}");
    assert_eq!(all.matches("Live ·").count(), 1, "{all}");
    assert!(all.contains("prior prompt"), "{all}");
    assert!(all.contains("current prompt"), "{all}");
    assert!(all.contains("│ ● late choice — user"), "{all}");
    assert!(
        all.find("late choice").unwrap() < all.find("Live ·").unwrap(),
        "{all}"
    );

    let json = run_ok(
        env.rimz()
            .args(["transcript", &format!("#{branch}"), "--json"]),
    );
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("transcript json");
    assert_eq!(parsed["archived_count"], json!(3));
    let entries = parsed["entries"].as_array().expect("entries");
    assert!(
        entries
            .iter()
            .any(|entry| entry["text"] == "current prompt")
    );
    assert!(entries.iter().all(|entry| entry["text"] != "prior prompt"));
    assert!(
        entries
            .iter()
            .all(|entry| entry["text"] != "Prior question?" && entry["text"] != "late choice")
    );
}

#[test]
fn transcript_archive_hint_echoes_worktree_root_and_plural_entries() {
    let env = Env::new();
    env.record(&env.project_root);
    for text in ["old one", "old two"] {
        append_transcript(
            &env,
            entry(
                "old",
                "archive",
                TranscriptKind::Prompt,
                text,
                &recent_time(0).to_string(),
            ),
        );
    }
    register_live_codex_turn(
        &env,
        "current",
        "archive",
        "current prompt",
        "current answer",
    );
    let output = env
        .rimz()
        .args(["transcript", "-w", "archive", "--root"])
        .arg(&env.project_root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("2 earlier entries"), "{stderr}");
    assert!(
        stderr.contains("rimz transcript -w archive --root"),
        "{stderr}"
    );
    let output = env.rimz().args(["transcript"]).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("rimz transcript --all"));
}

#[test]
fn transcript_follow_prints_appended_channel_entries_once() {
    follow_prints_appended_entries(&["transcript", "#following", "--flat"]);
}

#[test]
fn agents_logs_follow_prints_appended_channel_entries_once() {
    follow_prints_appended_entries(&["agents", "logs", "#following"]);
}

fn follow_prints_appended_entries(command: &[&str]) {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::Duration;

    let env = Env::new();
    append_transcript(
        &env,
        entry(
            "follow-session",
            "following",
            TranscriptKind::Prompt,
            "excluded by tail",
            &recent_time(0).to_string(),
        ),
    );
    append_transcript(
        &env,
        entry(
            "follow-session",
            "following",
            TranscriptKind::Prompt,
            "initial entry",
            &recent_time(60).to_string(),
        ),
    );
    let mut child = env
        .rimz()
        .args(command)
        .args(["-f", "--json", "-n", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let initial = receive.recv_timeout(Duration::from_secs(10));
    if initial.is_ok() {
        append_transcript(
            &env,
            entry(
                "follow-session",
                "following",
                TranscriptKind::Prompt,
                "appended entry",
                &recent_time(120).to_string(),
            ),
        );
    }
    let appended = receive.recv_timeout(Duration::from_secs(10));
    let duplicate = receive.recv_timeout(Duration::from_millis(1500));
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    reader.join().unwrap();
    let initial = initial.expect("follow prints its first view");
    let appended = appended.expect("follow observes an entry appended after its first view");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&initial).unwrap()["text"],
        "initial entry"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&appended).unwrap()["text"],
        "appended entry"
    );
    assert!(duplicate.is_err(), "entry printed more than once");
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn transcript_empty_scope_exits_zero_with_note_or_empty_json() {
    let env = Env::new();
    append_transcript(
        &env,
        entry(
            "sess-other-scope",
            "other-scope",
            TranscriptKind::Prompt,
            "other prompt",
            &recent_time(0).to_string(),
        ),
    );

    let output = env
        .rimz()
        .args(["transcript", "#missing-scope"])
        .output()
        .expect("spawn transcript");
    assert!(
        output.status.success(),
        "command failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("No conversation for #missing-scope yet."),
        "{stderr}"
    );

    let json = run_ok(env.rimz().args(["transcript", "#missing-scope", "--json"]));
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("empty transcript json");
    assert_eq!(parsed, json!({ "entries": [] }));
}

#[test]
fn transcript_details_flag_is_gone() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["transcript", "--details"])
        .output()
        .expect("spawn transcript");

    assert!(!output.status.success(), "--details should be rejected");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--details"), "{stderr}");
}

#[test]
fn transcript_and_logs_show_one_agent_harness_conversation_and_follow() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::Duration;

    let env = Env::new();
    env.record(&env.project_root);
    let session_id = "bold-pillar-session";
    let branch = "workflow-agents";
    let msg1 = rimz::ids::MessageId::parse("msg_0000000000000001").unwrap();
    let msg2 = rimz::ids::MessageId::parse("msg_0000000000000002").unwrap();
    let make = |offset: i64,
                kind: TranscriptKind,
                from: Option<&str>,
                text: &str,
                id: Option<rimz::ids::MessageId>,
                reply_to: Vec<rimz::ids::MessageId>| {
        let mut line = entry(
            session_id,
            branch,
            kind,
            text,
            &recent_time(offset).to_string(),
        );
        line.name = Some("bold-pillar".to_owned());
        line.from = from.map(ToOwned::to_owned);
        line.message_id = id;
        line.reply_to = reply_to;
        line
    };
    for line in [
        make(
            0,
            TranscriptKind::Prompt,
            Some("rimz"),
            "workflow step prompt",
            Some(msg1.clone()),
            vec![],
        ),
        make(
            10,
            TranscriptKind::Assistant,
            None,
            "workflow step answer",
            None,
            vec![msg1],
        ),
        make(
            20,
            TranscriptKind::Wait,
            Some("@rimz"),
            "shell finished cleanly",
            Some(msg2.clone()),
            vec![],
        ),
        make(
            30,
            TranscriptKind::Assistant,
            None,
            "checked the shell output",
            None,
            vec![msg2],
        ),
    ] {
        append_transcript(&env, line);
    }

    let output = env
        .rimz()
        .args(["agents", "logs", "@bold-pillar"])
        .env("RIMZ_CHANNEL", "root")
        .output()
        .expect("run agents logs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("#workflow-agents"), "{stdout}");
    assert!(stdout.contains(" rimz  → @bold-pillar"), "{stdout}");
    for expected in [
        "workflow step prompt",
        "│ workflow step answer",
        "shell finished cleanly",
        "│ checked the shell output",
    ] {
        assert!(stdout.contains(expected), "{stdout}");
    }
    assert!(!stdout.contains("@rimz"), "{stdout}");
    assert!(!stdout.contains(" user "), "{stdout}");
    assert!(!stderr.contains("shows only RimZ traffic"), "{stderr}");

    let mut child = env
        .rimz()
        .args(["transcript", "@bold-pillar", "-f"])
        .env("RIMZ_CHANNEL", "root")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn follow");
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut seen = String::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !seen.contains("checked the shell output") && std::time::Instant::now() < deadline {
        if let Ok(line) = receive.recv_timeout(Duration::from_millis(200)) {
            seen.push_str(&line);
            seen.push('\n');
        }
    }
    let mut appended = String::new();
    if seen.contains("checked the shell output") {
        let msg3 = rimz::ids::MessageId::parse("msg_0000000000000003").unwrap();
        append_transcript(
            &env,
            make(
                400,
                TranscriptKind::SubagentReport,
                Some("@rimz"),
                "late follow report",
                Some(msg3.clone()),
                vec![],
            ),
        );
        append_transcript(
            &env,
            make(
                410,
                TranscriptKind::Assistant,
                None,
                "late follow answer",
                None,
                vec![msg3],
            ),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !appended.contains("late follow answer") && std::time::Instant::now() < deadline {
            if let Ok(line) = receive.recv_timeout(Duration::from_millis(200)) {
                appended.push_str(&line);
                appended.push('\n');
            }
        }
    }
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    reader.join().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        seen.contains("checked the shell output"),
        "follow did not print initial harness entries:\n{seen}\nstderr={stderr}"
    );
    assert!(
        appended.contains(" rimz  → @bold-pillar")
            && appended.contains("late follow report")
            && appended.contains("late follow answer"),
        "follow did not print appended harness turn:\n{appended}\nstderr={stderr}"
    );
    assert!(!appended.contains("@rimz"), "{appended}");
    assert!(stderr.is_empty(), "{stderr}");
}

#[test]
fn follow_keeps_resolved_agent_when_closed_agent_resumes_and_ignores_namesake() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    for command in [
        &["transcript", "@coder"][..],
        &["agents", "logs", "@coder"][..],
    ] {
        let env = Env::new();
        env.record(&env.project_root);

        let seed_session = |session_id: &str,
                            launch_id: Option<&str>,
                            channel: &str,
                            pane: u32,
                            signal: rimz::agents::LifecycleSignal| {
            let mut observation =
                rimz::agents::AgentLifecycleObservation::new(Some(session_id.into()), signal);
            observation.launch.role = Some("coder".to_owned());
            observation.launch.lane = Some(stamped_lane(&env, &env.project_root, channel));
            observation.agent_pid = Some(env.agent_owner_pid());
            observation.pane_id = Some(rimz::ids::PaneId::from_parts(
                rimz::ids::MuxName::Zellij,
                format!("terminal_{pane}"),
            ));
            let hook = match observation.signal {
                rimz::agents::LifecycleSignal::Ended => "SessionEnd",
                _ => "SessionStart",
            };
            if let Some(launch_id) = launch_id {
                let payload = rimz::store::event::AgentLaunchPayload {
                    agent_id: session_id.into(),
                    launch_id: Some(launch_id.into()),
                    system_prompt_digest: None,
                    agent_name: format!("coder-{session_id}"),
                    agent_name_explicit: false,
                    launch: observation.launch.clone(),
                    state: rimz::store::event::AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: observation.pane_id.clone(),
                    runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                        rimz::pane::RuntimeOwnerKind::Agent,
                        session_id,
                        env.agent_owner_pid(),
                        None,
                    )),
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                };
                env.store()
                    .append_event(&rimz::EventEnvelope::agent_launched(
                        env.workspace_id.clone(),
                        "session",
                        &AgentKind::new_unchecked("claude"),
                        payload,
                    ))
                    .unwrap();
            }
            env.store()
                .append_event(&rimz::EventEnvelope::agent_lifecycle(
                    env.workspace_id.clone(),
                    "session",
                    "claude",
                    hook,
                    &observation,
                ))
                .unwrap();
        };

        let now = jiff::Timestamp::now();
        let append_coder_line = |session_id: &str, channel: &str, text: &str, offset_secs: i64| {
            let mut line = entry(
                session_id,
                channel,
                TranscriptKind::Prompt,
                text,
                &(now + jiff::SignedDuration::from_secs(offset_secs)).to_string(),
            );
            line.role = Some("coder".to_owned());
            append_transcript(&env, line);
        };

        seed_session(
            "coder-probe-sess",
            Some("launch-coder-probe"),
            "probe",
            1,
            rimz::agents::LifecycleSignal::Registered,
        );
        seed_session(
            "coder-probe-sess",
            None,
            "probe",
            1,
            rimz::agents::LifecycleSignal::Ended,
        );
        assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
        append_coder_line("coder-probe-sess", "probe", "before resume", -60);

        let mut child = env
            .rimz()
            .args(command)
            .args(["-f", "--json"])
            .env("RIMZ_CHANNEL", "root")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn follow");
        let stdout = child.stdout.take().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });

        let first = receive.recv_timeout(Duration::from_secs(10));
        let mut received = Vec::new();
        if let Ok(line) = &first {
            received.push(line.clone());
            // Case 1: the closed @coder#probe resumes live in #probe while the
            // caller's channel is #root.
            seed_session(
                "coder-probe-sess",
                Some("launch-coder-probe"),
                "probe",
                1,
                rimz::agents::LifecycleSignal::Registered,
            );
            assert_eq!(env.store().snapshot_cached().unwrap().agents.len(), 1);
            append_coder_line("coder-probe-sess", "probe", "after resume", 60);

            // Case 2: a namesake @coder starts under a different launch id.
            seed_session(
                "rival-coder-sess",
                Some("launch-rival-coder"),
                "probe",
                2,
                rimz::agents::LifecycleSignal::Registered,
            );
            let snapshot = env.store().snapshot_cached().unwrap();
            assert!(
                rimz::address::addressable_agents(&snapshot)
                    .iter()
                    .any(|agent| agent.agent_id.as_str() == "rival-coder-sess"),
                "rival must be addressable beside the resumed agent: {:?}",
                snapshot.agents
            );
            append_coder_line("rival-coder-sess", "probe", "skip-rival-turn", 90);
            append_coder_line("coder-probe-sess", "probe", "still pinned", 120);

            let deadline = Instant::now() + Duration::from_secs(10);
            while !received.iter().any(|line| line.contains("still pinned"))
                && Instant::now() < deadline
            {
                match receive.recv_timeout(Duration::from_millis(200)) {
                    Ok(line) => received.push(line),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        }

        let _ = child.kill();
        let output = child.wait_with_output().unwrap();
        reader.join().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let texts: Vec<String> = received
            .iter()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .unwrap_or_else(|err| panic!("invalid json line {line:?}: {err}"))["text"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert!(
            first.is_ok(),
            "command={command:?}: follow never printed initial line; stderr={stderr}"
        );
        assert_eq!(
            texts,
            vec!["before resume", "after resume", "still pinned"],
            "command={command:?}: unexpected follow stream; stderr={stderr}"
        );
        assert!(stderr.is_empty(), "command={command:?}: stderr={stderr}");
    }
}

#[test]
fn transcript_and_logs_cross_channel_closed_lookup_and_guards() {
    let env = Env::new();
    env.record(&env.project_root);

    let mut unique = entry(
        "closed-fox-b",
        "b",
        TranscriptKind::Prompt,
        "closed fox conversation",
        &recent_time(0).to_string(),
    );
    unique.name = Some("calm-fox".to_owned());
    append_transcript(&env, unique);

    for channel in ["b", "c"] {
        let mut twin = entry(
            &format!("closed-twin-{channel}"),
            channel,
            TranscriptKind::Prompt,
            &format!("twin in {channel}"),
            &recent_time(10).to_string(),
        );
        twin.name = Some("twin".to_owned());
        append_transcript(&env, twin);
    }

    register_address_peer(&env, "claude", "live-peer-b", "peer", "b", 1);
    let mut live_peer_line = entry(
        "live-peer-b",
        "b",
        TranscriptKind::Prompt,
        "live peer message",
        &recent_time(20).to_string(),
    );
    live_peer_line.role = Some("peer".to_owned());
    append_transcript(&env, live_peer_line);
    let mut closed_peer_line = entry(
        "closed-peer-c",
        "c",
        TranscriptKind::Prompt,
        "closed peer message",
        &recent_time(30).to_string(),
    );
    closed_peer_line.role = Some("peer".to_owned());
    append_transcript(&env, closed_peer_line);

    let child_kind = AgentKind::new_unchecked("claude");
    let child_id = AgentSessionId::from("ended-child-b");
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            "rimz-test",
            &child_kind,
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: child_id.clone(),
                launch_id: None,
                agent_name: "quiet-owl".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    parent_agent_id: Some(AgentSessionId::from("live-peer-b")),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    lane: Some(stamped_lane(&env, &env.project_root, "b")),
                    ..Default::default()
                },
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("b".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .expect("seed launched child");
    let child_end = rimz::agents::AgentLifecycleObservation::new(
        Some(child_id.clone()),
        rimz::agents::LifecycleSignal::Ended,
    );
    env.store()
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "session",
            "claude",
            "SessionEnd",
            &child_end,
        ))
        .expect("end launched child");
    let snapshot = env.store().snapshot().expect("snapshot");
    let retained_child = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == child_id)
        .expect("ended child should remain in runtime snapshot while its parent is live");
    assert!(retained_child.is_launched_child() && retained_child.ended_at.is_some());
    let mut ended_child_line = entry(
        child_id.as_str(),
        "b",
        TranscriptKind::Prompt,
        "ended child conversation",
        &(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(1)).to_string(),
    );
    ended_child_line.name = Some("quiet-owl".to_owned());
    ended_child_line.parent_agent_id = Some(AgentSessionId::from("live-peer-b"));
    ended_child_line.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    append_transcript(&env, ended_child_line);

    for args in [
        vec!["transcript", "@calm-fox"],
        vec!["agents", "logs", "@calm-fox"],
    ] {
        let stdout = run_ok(env.rimz().args(&args).env("RIMZ_CHANNEL", "a"));
        assert!(stdout.contains("#b"), "args={args:?}\n{stdout}");
        assert!(
            stdout.contains("closed fox conversation"),
            "args={args:?}\n{stdout}"
        );
    }

    for args in [
        vec!["transcript", "@quiet-owl"],
        vec!["agents", "logs", "@quiet-owl"],
    ] {
        let stdout = run_ok(env.rimz().args(&args).env("RIMZ_CHANNEL", "a"));
        assert!(stdout.contains("#b"), "args={args:?}\n{stdout}");
        assert!(
            stdout.contains("ended child conversation"),
            "args={args:?}\n{stdout}"
        );
    }

    for args in [vec!["transcript", "@twin"], vec!["agents", "logs", "@twin"]] {
        let output = env
            .rimz()
            .args(&args)
            .env("RIMZ_CHANNEL", "a")
            .output()
            .expect("ambiguous closed lookup");
        assert!(!output.status.success(), "args={args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("matches 2 agents: @twin#b, @twin#c"),
            "args={args:?}\n{stderr}"
        );
    }

    for args in [
        vec!["transcript", "@calm-fox#a"],
        vec!["transcript", "@calm-fox", "-w", "a"],
        vec!["agents", "logs", "@calm-fox#a"],
    ] {
        let output = env
            .rimz()
            .args(&args)
            .env("RIMZ_CHANNEL", "a")
            .output()
            .expect("explicit channel miss");
        assert!(!output.status.success(), "args={args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("no agent matches target") && stderr.contains("rimz agents list"),
            "args={args:?}\n{stderr}"
        );
    }

    for args in [vec!["transcript", "@peer"], vec!["agents", "logs", "@peer"]] {
        let output = env
            .rimz()
            .args(&args)
            .env("RIMZ_CHANNEL", "a")
            .output()
            .expect("live cross-lane miss");
        assert!(!output.status.success(), "args={args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("try:") && stderr.contains("'@peer#b'"),
            "args={args:?}\n{stderr}"
        );
    }
}

fn recent_time(seconds: i64) -> jiff::Timestamp {
    let yesterday = jiff::Timestamp::now().as_second().div_euclid(86_400) * 86_400 - 86_400;
    jiff::Timestamp::from_second(yesterday + seconds).unwrap()
}

fn entry(
    session_id: &str,
    branch: &str,
    kind: TranscriptKind,
    text: &str,
    at: &str,
) -> TranscriptEntry {
    agent_entry("claude", session_id, branch, kind, text, at)
}

fn agent_entry(
    kind: &str,
    session_id: &str,
    branch: &str,
    entry: TranscriptKind,
    text: &str,
    at: &str,
) -> TranscriptEntry {
    let mut entry = TranscriptEntry::new(
        at.parse().expect("timestamp"),
        AgentKind::new_unchecked(kind),
        AgentSessionId::from(session_id),
        entry,
        text.to_owned(),
    );
    entry.channel = Some(rimz::ids::LaneName::dashed(branch));
    entry
}

fn message_entry(
    kind: &str,
    session_id: &str,
    branch: &str,
    from: &str,
    text: &str,
    at: &str,
) -> TranscriptEntry {
    let mut entry = agent_entry(kind, session_id, branch, TranscriptKind::Message, text, at);
    entry.from = Some(from.to_owned());
    entry
}

fn append_transcript(env: &Env, entry: TranscriptEntry) {
    env.record(&env.project_root);
    rimz::transcript::append(env.store().paths(), &entry).expect("append transcript");
}

fn write_claude_transcript(path: &std::path::Path, draft: &str, final_message: &str) {
    std::fs::write(
        path,
        format!(
            r#"{{"type":"assistant","timestamp":"2026-06-01T00:00:01Z","message":{{"content":[{{"type":"text","text":"{draft}"}}]}}}}"#
        ) + "\n"
            + &format!(
                r#"{{"type":"assistant","timestamp":"2026-06-01T00:00:02Z","message":{{"content":[{{"type":"text","text":"{final_message}"}}]}}}}"#
            )
            + "\n",
    )
    .expect("write claude transcript");
}

fn write_claude_ask_transcript(path: &std::path::Path, message: &str) {
    std::fs::write(
        path,
        format!(
            r#"{{"type":"assistant","timestamp":"2026-06-01T00:00:01Z","message":{{"content":[{{"type":"text","text":"{message}"}}]}}}}"#
        ) + "\n"
            + r#"{"type":"assistant","timestamp":"2026-06-01T00:00:02Z","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"pwd"}}]}}"#
            + "\n"
            + r#"{"type":"user","timestamp":"2026-06-01T00:00:03Z","message":{"content":[{"type":"tool_result","content":"/tmp/project"}]}}"#
            + "\n"
            + r#"{"type":"assistant","timestamp":"2026-06-01T00:00:04Z","message":{"content":[{"type":"tool_use","name":"AskUserQuestion","input":{"questions":[]}}]}}"#
            + "\n",
    )
    .expect("write claude ask transcript");
}

fn register_claude_turn(
    env: &Env,
    session_id: &str,
    branch: &str,
    transcript: &std::path::Path,
    prompt: &str,
) {
    let transcript = transcript.to_string_lossy().into_owned();
    let worktree_path = env.home_root.join(branch).display().to_string();
    run_hook(
        env,
        "claude",
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
            "transcript_path": transcript,
        }),
    );
    run_hook(
        env,
        "claude",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": prompt,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
            "transcript_path": transcript,
        }),
    );
    run_hook(
        env,
        "claude",
        json!({
            "hook_event_name": "Stop",
            "session_id": session_id,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
            "transcript_path": transcript,
        }),
    );
}

fn register_codex_turn(env: &Env, session_id: &str, branch: &str, prompt: &str, answer: &str) {
    let worktree_path = env.home_root.join(branch).display().to_string();
    run_hook(
        env,
        "codex",
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
    );
    run_hook(
        env,
        "codex",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": prompt,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
    );
    run_hook(
        env,
        "codex",
        json!({
            "hook_event_name": "Stop",
            "session_id": session_id,
            "last_assistant_message": answer,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
    );
}

fn register_live_codex_turn(env: &Env, session_id: &str, branch: &str, prompt: &str, answer: &str) {
    let worktree_path = env.home_root.join(branch).display().to_string();
    let owner_pid = env.agent_owner_pid();
    run_hook_for_owner(
        env,
        "codex",
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
        owner_pid,
    );
    run_hook_for_owner(
        env,
        "codex",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": prompt,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
        owner_pid,
    );
    run_hook_for_owner(
        env,
        "codex",
        json!({
            "hook_event_name": "Stop",
            "session_id": session_id,
            "last_assistant_message": answer,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
        owner_pid,
    );
}

#[test]
fn codex_blocking_answer_reaches_the_transcript() {
    let env = Env::new();
    env.record(&env.project_root);
    let branch = "codex-blocking-answer";
    let questions = json!({"questions": [
        {"id": "path", "header": "Migration", "question": "Pick a path?", "options": [
            {"label": "Blue", "description": "Safer rollout"},
            {"label": "Green", "description": "Faster rollout"}
        ]},
        {"id": "notify", "header": "Notify", "question": "Notify users?", "options": [
            {"label": "Email", "description": "Send email"},
            {"label": "Slack", "description": "Post to Slack"}
        ]}
    ]});
    for payload in [
        json!({"hook_event_name": "SessionStart", "session_id": "sess-codex-answer",
            "worktree_branch": branch}),
        json!({"hook_event_name": "PreToolUse", "session_id": "sess-codex-answer",
            "worktree_branch": branch, "tool_name": "request_user_input",
            "tool_input": questions, "tool_use_id": "call_probe1"}),
        // The response as a live Codex 0.171.0 sends it: a string holding JSON.
        json!({"hook_event_name": "PostToolUse", "session_id": "sess-codex-answer",
            "worktree_branch": branch, "tool_name": "request_user_input",
            "tool_input": questions, "tool_use_id": "call_probe1",
            "tool_response":
                "{\"answers\":{\"notify\":{\"answers\":[\"Slack\",\"user_note: page on-call\"]},\"path\":{\"answers\":[\"Blue\"]}}}"}),
    ] {
        run_hook(&env, "codex", payload);
    }

    let output = run_ok(env.rimz().args(["transcript", &format!("#{branch}")]));
    assert!(output.contains("● Blue — user"), "{output}");
    assert!(output.contains("● Slack — user"), "{output}");
    assert!(output.contains("page on-call"), "{output}");
    assert!(!output.contains("user_note"), "{output}");
    assert!(!output.contains("\"answers\""), "{output}");
}

fn run_hook(env: &Env, source: &str, payload: serde_json::Value) {
    let mut owner = dummy_agent_process(env);
    run_hook_for_owner(env, source, payload, owner.id());
    let _ = owner.kill();
    let _ = owner.wait();
}

fn run_hook_for_owner(env: &Env, source: &str, payload: serde_json::Value, owner_pid: u32) {
    run_hook_for_owner_and_run(env, source, payload, owner_pid, None, None);
}

fn run_hook_for_run(
    env: &Env,
    source: &str,
    payload: serde_json::Value,
    run_id: &rimz::RunId,
    agent_name: &str,
) {
    let mut owner = dummy_agent_process(env);
    run_hook_for_owner_and_run(
        env,
        source,
        payload,
        owner.id(),
        Some(run_id),
        Some(agent_name),
    );
    let _ = owner.kill();
    let _ = owner.wait();
}

fn run_hook_for_owner_and_run(
    env: &Env,
    source: &str,
    payload: serde_json::Value,
    owner_pid: u32,
    run_id: Option<&rimz::RunId>,
    agent_name: Option<&str>,
) {
    let mut payload = payload;
    stamp_worktree_path(env, &mut payload);
    let payload = serde_json::to_string(&payload).expect("payload");
    let mut cmd = env.hook_command(source);
    scrub_launch_identity(&mut cmd);
    cmd.env("RIMZ_AGENT_PID", owner_pid.to_string());
    cmd.env(rimz::harness::launch::ENV_AGENT_ROLE, source);
    if let Some(run_id) = run_id {
        cmd.env(rimz::harness::launch::ENV_RUN_ID, run_id.as_str());
    }
    if let Some(agent_name) = agent_name {
        cmd.env(rimz::harness::launch::ENV_AGENT_NAME, agent_name);
    }
    let output = env
        .spawn_payload(cmd, &payload)
        .wait_with_output()
        .expect("wait hook");
    env.drain_hooks();
    assert!(
        output.status.success(),
        "hook failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn dummy_agent_process(env: &Env) -> std::process::Child {
    let mut cmd = std::process::Command::new("sleep");
    scrub_launch_identity(&mut cmd);
    cmd.env("HOME", &env.home_root)
        .env("XDG_RUNTIME_DIR", &env.runtime_root)
        .arg("600")
        .spawn()
        .expect("spawn dummy agent process")
}

fn scrub_launch_identity(cmd: &mut std::process::Command) {
    for key in [
        rimz::harness::launch::ENV_AGENT_NAME,
        rimz::harness::launch::ENV_AGENT_PROFILE,
        rimz::harness::launch::ENV_AGENT_ROLE,
        rimz::harness::launch::ENV_TEAM,
        rimz::harness::launch::ENV_LAUNCH_GROUP,
        rimz::harness::launch::ENV_LAUNCH_ORDINAL,
        rimz::workspace::ENV_CHANNEL,
        rimz::harness::launch::ENV_AGENT_MODEL,
        rimz::harness::launch::ENV_AGENT_EFFORT,
    ] {
        cmd.env(key, "");
    }
}

fn stamp_worktree_path(env: &Env, payload: &mut serde_json::Value) {
    if payload.get("worktree_path").is_some() {
        return;
    }
    let Some(branch) = payload
        .get("worktree_branch")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
    else {
        return;
    };
    let Some(object) = payload.as_object_mut() else {
        return;
    };
    object.insert(
        "worktree_path".to_owned(),
        json!(env.home_root.join(branch).display().to_string()),
    );
}

fn push_pending_agent_ask(env: &Env, session_id: &str) {
    run_hook(
        env,
        "claude",
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": session_id,
            "tool_name": "AskUserQuestion",
            "tool_input": {
                "questions": [{
                    "question": "approve patch",
                    "options": [
                        { "label": "allow" },
                        { "label": "deny" }
                    ]
                }]
            },
        }),
    );
}

fn run_ok(cmd: &mut std::process::Command) -> String {
    let out = cmd.output().expect("spawn rimz");
    assert!(
        out.status.success(),
        "command failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}
