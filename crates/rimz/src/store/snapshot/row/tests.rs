use super::*;
use crate::agents::{AgentCost, AgentState, AgentTokenUsage, single_line_description};

fn row_time() -> Timestamp {
    Timestamp::from_second(1_700_000_000).unwrap()
}

fn meter_row() -> SidebarRow {
    SidebarRow {
        id: "agent:meter".into(),
        name: "claude".into(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: row_time(),
        card: RowCard::Agent(Arc::new(AgentCard {
            auto_compact: Some(200_000),
            usage: AgentUsageSummary::from_percent(16).with_context_window(Some(1_000_000)),
            context: Some(context_with_tokens(
                AgentTokenUsage::from_reading(
                    crate::agents::context::reading::ContextReading::occupancy_only(
                        crate::agents::context::reading::Occupancy::tokens(160_000),
                        crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                        row_time(),
                    )
                    .with_companion_percent(16.0),
                )
                .with_context_window(Some(1_000_000)),
            )),
            ..Default::default()
        })),
    }
}

#[test]
fn context_meter_scales_tokens_rebased_percentages_and_compaction_estimates() {
    let measured = meter_row();
    let mut scalar = measured.clone();
    scalar.as_agent_mut().unwrap().context = None;
    let mut differently_paired = measured.clone();
    let card = differently_paired.as_agent_mut().unwrap();
    card.usage.context_window = Some(500_000);
    card.context = Some(context_with_tokens(
        AgentTokenUsage::default().with_context_window(Some(1_000_000)),
    ));
    let mut estimated = scalar.clone();
    let card = estimated.as_agent_mut().unwrap();
    card.compacted_unmeasured = true;
    card.usage.set_tokens(51_000);
    let mut empty = estimated.clone();
    empty.as_agent_mut().unwrap().usage.clear_reading();
    let mut over = measured.clone();
    over.as_agent_mut().unwrap().auto_compact = Some(100_000);
    let mut token_precedence = measured.clone();
    let token_precedence_tokens = token_precedence
        .as_agent_mut()
        .unwrap()
        .context
        .as_mut()
        .unwrap()
        .tokens
        .as_mut()
        .unwrap();
    *token_precedence_tokens = crate::agents::AgentTokenUsage::from_reading(
        crate::agents::context::reading::ContextReading::occupancy_only(
            crate::agents::context::reading::Occupancy::tokens(160_000),
            crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
            row_time(),
        )
        .with_companion_percent(10.0),
    )
    .with_context_window(token_precedence_tokens.context_window_size)
    .with_session_usage(token_precedence_tokens.session_usage.clone());
    let actual: Vec<_> = [
        measured,
        scalar,
        differently_paired,
        estimated,
        empty,
        over,
        token_precedence,
    ]
    .iter()
    .map(|row| row.context_meter(ContextMeterScale::Compaction))
    .collect();
    let reading = |percent, precise_percent, estimated_percent| ContextMeterReading {
        window: Some(1_000_000),
        capacity: Some(1_000_000),
        compact_at: Some(200_000),
        percent,
        precise_percent,
        estimated_percent,
    };
    assert_eq!(
        actual,
        [
            reading(Some(80), Some(80.0), None),
            reading(Some(80), None, None),
            reading(Some(40), None, None),
            reading(Some(25), None, Some(25.5)),
            reading(None, None, None),
            ContextMeterReading {
                compact_at: Some(100_000),
                ..reading(Some(100), Some(100.0), None)
            },
            reading(Some(80), Some(80.0), None),
        ]
    );
}

#[test]
fn context_meter_fallbacks_preserve_window_readings_and_window_priority() {
    let base = meter_row();
    let window_reading = ContextMeterReading {
        window: Some(1_000_000),
        capacity: Some(1_000_000),
        compact_at: None,
        percent: Some(16),
        precise_percent: Some(16.0),
        estimated_percent: None,
    };
    let mut cases = vec![base.context_meter(ContextMeterScale::Window)];
    for (kind, count) in [
        ("claude", None),
        ("claude", Some(1_000_000)),
        ("claude", Some(2_000_000)),
        ("amp", Some(200_000)),
        ("process-plugin", Some(200_000)),
    ] {
        let mut row = base.clone();
        row.name = kind.into();
        row.as_agent_mut().unwrap().auto_compact = count;
        cases.push(row.context_meter(ContextMeterScale::Compaction));
    }
    assert_eq!(
        cases,
        (0..6)
            .map(|_| ContextMeterReading { ..window_reading })
            .collect::<Vec<_>>()
    );

    let mut unresolved = base.clone();
    unresolved.name = "process-plugin".into();
    unresolved.as_agent_mut().unwrap().context = None;
    unresolved.as_agent_mut().unwrap().usage.context_window = None;
    let mut default_window = unresolved.clone();
    default_window.name = "claude".into();
    let mut carried_window = default_window.clone();
    carried_window.as_agent_mut().unwrap().usage.context_window = Some(500_000);
    let mut process = unresolved.clone();
    process.card = RowCard::Process(ProcessCard::default());
    let actual = [
        &base,
        &carried_window,
        &default_window,
        &unresolved,
        &process,
    ]
    .map(|row| row.context_meter(ContextMeterScale::Compaction).window);
    assert_eq!(
        actual,
        [Some(1_000_000), Some(500_000), Some(200_000), None, None]
    );
    assert_eq!(
        unresolved
            .context_meter(ContextMeterScale::Compaction)
            .compact_at,
        None
    );
    assert_eq!(
        process.context_meter(ContextMeterScale::Compaction).percent,
        None
    );
}

#[test]
fn codex_meter_matches_limits_to_the_live_model_and_keeps_the_usable_window() {
    let mut row = meter_row();
    row.name = "codex".into();
    let card = row.as_agent_mut().unwrap();
    card.auto_compact = Some(372_000);
    card.usage.context_window = Some(258_400);
    let context = card.context.as_mut().unwrap();
    context.model_id = Some("gpt-6-sol".into());
    context.model_context_limits = Some(crate::agents::context::ModelContextLimits {
        model: "gpt-6-sol".into(),
        max_window: Some(872_000),
        usable_percent: Some(80),
        own_compact_limit: None,
    });
    context.tokens = Some(AgentTokenUsage::from_tokens(108_800).with_context_window(Some(217_600)));
    let matched = row.context_meter(ContextMeterScale::Compaction);
    assert_eq!(
        (
            matched.window,
            matched.capacity,
            matched.compact_at,
            matched.percent
        ),
        (Some(217_600), Some(872_000), Some(217_600), Some(50))
    );
    let window = row.context_meter(ContextMeterScale::Window);
    assert_eq!(
        (
            window.window,
            window.capacity,
            window.compact_at,
            window.percent
        ),
        (Some(217_600), Some(872_000), None, Some(50))
    );
    row.as_agent_mut()
        .unwrap()
        .context
        .as_mut()
        .unwrap()
        .model_id = Some("another-model".into());
    let mismatched = row.context_meter(ContextMeterScale::Compaction);
    assert_eq!(
        (
            mismatched.window,
            mismatched.capacity,
            mismatched.compact_at
        ),
        (Some(217_600), Some(229_052), Some(206_146))
    );
}

#[test]
fn opencode_meter_separates_the_published_size_from_both_scales() {
    let mut row = meter_row();
    row.name = "opencode".into();
    let card = row.as_agent_mut().unwrap();
    card.auto_compact = None;
    card.context = None;
    card.usage = AgentUsageSummary::from_call_split(Some(491_505), None, None, None)
        .with_context_window(Some(983_010));
    card.usage.context_capacity = Some(1_048_576);
    let compaction = row.context_meter(ContextMeterScale::Compaction);
    assert_eq!(
        (
            compaction.window,
            compaction.capacity,
            compaction.compact_at,
            compaction.percent
        ),
        (Some(983_010), Some(1_048_576), Some(835_559), Some(58))
    );
    assert!((compaction.precise_percent.unwrap() - 58.823494).abs() < 0.000001);
    let window = row.context_meter(ContextMeterScale::Window);
    assert_eq!(
        (
            window.window,
            window.capacity,
            window.compact_at,
            window.percent
        ),
        (Some(983_010), Some(1_048_576), None, Some(50))
    );
    row.as_agent_mut().unwrap().usage.context_capacity = None;
    let legacy = row.context_meter(ContextMeterScale::Compaction);
    assert_eq!(legacy.capacity, Some(983_010));
    assert_eq!(legacy.compact_at, Some(835_559));
}

#[test]
fn card_handle_shows_an_embedded_profile_by_its_bare_name() {
    let mut agent = AgentState::stub("claude", "session", AgentStatus::Idle);
    agent.profile = Some("land~triager".to_owned());
    let card = AgentCard::from_agent(&agent, row_time());
    assert_eq!(card.handle.as_deref(), Some("triager"));
}

#[test]
fn card_hibernating_projects_only_hibernating_entries_and_round_trips() {
    let mut awake = AgentState::stub("codex", "awake", AgentStatus::Idle);
    let mut stopping = AgentState::stub("codex", "stopping", AgentStatus::Idle);
    stopping.hibernation_transition = true;
    stopping.hibernation = Some(crate::agents::state::Hibernation {
        since: row_time(),
        reclaimed_bytes: 0,
        wake_error: None,
        next_wake_at: None,
    });
    let mut waking = AgentState::stub("codex", "waking", AgentStatus::Idle);
    waking.hibernation_transition = true;
    let mut hibernating = AgentState::stub("codex", "hibernating", AgentStatus::Idle);
    hibernating.hibernation = Some(crate::agents::state::Hibernation {
        since: row_time(),
        reclaimed_bytes: 18 * 1024 * 1024,
        wake_error: None,
        next_wake_at: None,
    });
    assert!(stopping.is_hibernating());
    assert!(waking.is_hibernating());
    assert!(hibernating.is_hibernating());
    assert!(!awake.is_hibernating());
    awake.hibernation = None;

    let actual = [&awake, &stopping, &waking, &hibernating]
        .map(|state| AgentCard::from_agent(state, row_time()).hibernating);
    assert_eq!(actual, [false, false, false, true]);

    let awake_json = serde_json::to_value(AgentCard::from_agent(&awake, row_time())).unwrap();
    assert!(awake_json.get("hibernating").is_none());
    let hibernating_card = AgentCard::from_agent(&hibernating, row_time());
    let hibernating_json = serde_json::to_value(&hibernating_card).unwrap();
    assert_eq!(hibernating_json["hibernating"], true);
    assert_eq!(
        serde_json::from_value::<AgentCard>(hibernating_json).unwrap(),
        hibernating_card
    );
}

#[test]
fn card_wake_error_projects_only_while_the_refused_agent_rests() {
    let mut refused = AgentState::stub("codex", "refused", AgentStatus::Idle);
    refused.hibernation = Some(crate::agents::state::Hibernation {
        since: row_time(),
        reclaimed_bytes: 0,
        wake_error: Some("login expired\nrun codex login".to_owned()),
        next_wake_at: Some(row_time()),
    });
    let card = AgentCard::from_agent(&refused, row_time());
    assert_eq!(
        card.wake_error.as_deref(),
        Some("login expired run codex login")
    );
    assert_eq!(card.status, AgentStatus::Idle);
    let json = serde_json::to_value(&card).unwrap();
    assert_eq!(serde_json::from_value::<AgentCard>(json).unwrap(), card);

    refused.hibernation_transition = true;
    let waking = AgentCard::from_agent(&refused, row_time());
    assert_eq!(waking.wake_error, None);
    assert!(
        serde_json::to_value(waking)
            .unwrap()
            .get("wake_error")
            .is_none()
    );
}

#[test]
fn card_fast_projects_live_precedence_and_omits_standard() {
    let mut agent = AgentState::stub("codex", "session", AgentStatus::Idle);
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        fast: Some(true),
        ..Default::default()
    }));
    let card = AgentCard::from_agent(&agent, row_time());
    assert_eq!(serde_json::to_value(card).unwrap()["fast"], true);
    agent.context = Some(crate::agents::AgentContext {
        fast: Some(false),
        ..Default::default()
    });
    let card = AgentCard::from_agent(&agent, row_time());
    assert!(serde_json::to_value(card).unwrap().get("fast").is_none());
}

#[test]
fn card_auto_compact_projects_the_record_and_accepts_legacy_json() {
    let legacy = serde_json::json!({"model": null, "effort": null, "agent": null});
    let expected = serde_json::json!({"model": null, "effort": null});
    let record: crate::agents::LaunchRecord = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(serde_json::to_value(record).unwrap(), expected);
    let card: AgentCard =
        serde_json::from_value(serde_json::to_value(AgentCard::default()).unwrap()).unwrap();
    assert!(
        serde_json::to_value(card)
            .unwrap()
            .get("auto_compact")
            .is_none()
    );

    let mut configured = legacy;
    configured["auto_compact"] = serde_json::json!(372_000);
    let mut expected_configured = expected;
    expected_configured["auto_compact"] = serde_json::json!(372_000);
    let mut agent = AgentState::stub("claude", "session", AgentStatus::Idle);
    agent.record = Some(Box::new(serde_json::from_value(configured).unwrap()));
    let card = AgentCard::from_agent(&agent, row_time());
    assert_eq!(
        serde_json::to_value(&agent.record).unwrap(),
        expected_configured
    );
    let encoded = serde_json::to_value(&card).unwrap();
    assert_eq!(encoded["auto_compact"], 372_000);
    assert_eq!(serde_json::from_value::<AgentCard>(encoded).unwrap(), card);
}

#[test]
fn card_open_ask_round_trips_and_follows_display_status() {
    let mut value = serde_json::to_value(AgentCard::default()).unwrap();
    assert!(value.get("ask_detail").is_none());
    assert!(value.get("extra_questions").is_none());
    value["ask_detail"] = serde_json::json!("Allow this write?");
    value["status"] = serde_json::json!("waiting");
    value["extra_questions"] = serde_json::json!(2);
    let mut card: AgentCard = serde_json::from_value(value).unwrap();
    assert_eq!(card.open_ask(), Some("Allow this write?"));
    assert_eq!(card.extra_questions, 2);
    assert_eq!(serde_json::to_value(&card).unwrap()["extra_questions"], 2);
    assert_eq!(
        serde_json::to_value(&card).unwrap()["ask_detail"],
        "Allow this write?"
    );
    for status in [AgentStatus::Running, AgentStatus::Idle, AgentStatus::Failed] {
        card.status = status;
        assert_eq!(card.open_ask(), None);
    }
    card.status = AgentStatus::Waiting;
    assert_eq!(card.open_ask(), Some("Allow this write?"));

    let now = row_time();
    let mut agent = AgentState::stub("codex", "asker", AgentStatus::Waiting);
    agent.last_activity = now;
    agent.waiting_since = Some(now);
    agent.open_ask = Some(crate::agents::OpenAsk {
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: Some("Which route?".to_owned()),
        extra_questions: 2,
        native_key: None,
        since: now,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let card = AgentCard::from_agent(&agent, now);
    assert_eq!(
        (card.open_ask(), card.extra_questions),
        (Some("Which route?"), 2)
    );
    for status in [AgentStatus::Running, AgentStatus::Idle, AgentStatus::Failed] {
        agent.status = status;
        let card = AgentCard::from_agent(&agent, now);
        assert_eq!((card.open_ask(), card.extra_questions), (None, 0));
    }
    agent.status = AgentStatus::Waiting;
    agent.mode = Some(crate::agents::PermissionMode::Auto);
    agent.open_ask.as_mut().unwrap().kind = crate::agents::AskKind::Permission;
    let card = AgentCard::from_agent(&agent, now);
    assert_eq!((card.open_ask(), card.extra_questions), (None, 0));
    agent.open_ask = None;
    let card = AgentCard::from_agent(&agent, now);
    assert_eq!((card.open_ask(), card.extra_questions), (None, 0));
}

#[test]
fn subagent_context_window_round_trips_and_accepts_legacy_json() {
    let mut value = serde_json::json!({
        "id": "child", "name": "Explore", "kind": "claude", "status": "running",
        "last_activity": row_time(), "tokens": {"window": 190_000}
    });
    let legacy: SidebarSubAgent = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(legacy.turn_error_label, None);
    assert!(
        serde_json::to_value(&legacy)
            .unwrap()
            .get("turn_error_label")
            .is_none()
    );
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("context_window")
            .is_none()
    );
    value["context_window"] = serde_json::json!(200_000);
    value["turn_error_label"] = serde_json::json!("rate limit");
    let child: SidebarSubAgent = serde_json::from_value(value).unwrap();
    let encoded = serde_json::to_value(&child).unwrap();
    assert_eq!(encoded["context_window"], 200_000);
    assert_eq!(encoded["turn_error_label"], "rate limit");
    assert_eq!(encoded["tokens"], serde_json::json!({"window": 190_000}));
    assert_eq!(
        serde_json::from_value::<SidebarSubAgent>(encoded).unwrap(),
        child
    );
}

#[test]
fn subagent_compaction_count_defaults_to_zero_and_round_trips_when_positive() {
    let mut value = serde_json::json!({
        "id": "child", "name": "Explore", "kind": "claude", "status": "running",
        "last_activity": row_time()
    });
    let child: SidebarSubAgent = serde_json::from_value(value.clone()).unwrap();
    assert!(
        serde_json::to_value(child)
            .unwrap()
            .get("compaction_count")
            .is_none()
    );
    value["compaction_count"] = serde_json::json!(2);
    let child: SidebarSubAgent = serde_json::from_value(value).unwrap();
    assert_eq!(serde_json::to_value(child).unwrap()["compaction_count"], 2);
}

#[test]
fn attention_stamp_round_trips_on_agent_and_process_rows() {
    for card in [
        RowCard::Agent(Arc::new(AgentCard::default())),
        RowCard::Process(ProcessCard::default()),
    ] {
        let mut row = meter_row();
        row.card = card;
        let mut value = serde_json::to_value(&row).unwrap();
        value["attention_at_ms"] = serde_json::json!(42);
        let decoded: SidebarRow = serde_json::from_value(value).unwrap();
        assert_eq!(
            serde_json::to_value(decoded).unwrap()["attention_at_ms"],
            42
        );
    }
}

#[test]
fn serde_keeps_cards_flat_with_row_kind_key() {
    let agent = SidebarRow {
        checkout: None,
        id: "agent:s1".to_owned(),
        name: "claude".to_owned(),
        pane: None,
        worktree_path: Some("/repo/main".to_owned()),
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: row_time(),
        card: RowCard::Agent(std::sync::Arc::new(AgentCard {
            status: AgentStatus::Running,
            prompt: Some("fix auth flow".to_owned()),
            user_turn_started_at: Some(row_time()),
            sub_agents: vec![
                serde_json::from_value(serde_json::json!({
                    "id": "prior-child",
                    "kind": "claude",
                    "name": "Explore",
                    "status": "success",
                    "prior_turn": true,
                    "last_activity": row_time(),
                }))
                .unwrap(),
            ],
            tool_calls: BTreeMap::from([("Read".to_owned(), 4)]),
            usage: AgentUsageSummary::from_reading(
                crate::agents::context::reading::ContextReading::from_call(
                    crate::agents::context::reading::CallSplit::new(
                        Some(20_000),
                        Some(4_000),
                        Some(60_000),
                        Some(1_000),
                    )
                    .unwrap(),
                    row_time(),
                )
                .with_companion_percent(42.0),
            )
            .with_context_window(Some(200_000)),
            ..AgentCard::default()
        })),
    };

    let value = serde_json::to_value(&agent).unwrap();

    assert_eq!(value["row_kind"], "agent");
    assert!(value.get("card").is_none());
    assert!(value.get("unread").is_none());
    assert!(value.get("usage").is_none());
    for key in [
        "context_pct",
        "context_window",
        "total_tokens",
        "cache_read_input_tokens",
        "cache_write_input_tokens",
        "fresh_input_tokens",
        "output_tokens",
    ] {
        assert!(value.get(key).is_some(), "missing flat key {key}");
    }
    assert_eq!(value["prompt"], "fix auth flow");
    assert_eq!(value["tool_calls"]["Read"], 4);
    assert_eq!(value["user_turn_started_at"], serde_json::json!(row_time()));
    assert_eq!(value["sub_agents"][0]["prior_turn"], true);
    assert_eq!(
        serde_json::from_value::<SidebarRow>(value.clone()).unwrap(),
        agent
    );
    let mut legacy = value;
    legacy
        .as_object_mut()
        .unwrap()
        .remove("user_turn_started_at");
    legacy["sub_agents"][0]
        .as_object_mut()
        .unwrap()
        .remove("prior_turn");
    let legacy: SidebarRow = serde_json::from_value(legacy).unwrap();
    let card = legacy.as_agent().unwrap();
    assert_eq!(card.user_turn_started_at, None);
    assert!(!card.sub_agents[0].prior_turn);
    assert_eq!(card.current_sub_agents().count(), 1);
    assert!(
        serde_json::to_value(card)
            .unwrap()
            .get("user_turn_started_at")
            .is_none()
    );

    let process = SidebarRow {
        checkout: None,
        id: "process:%1".to_owned(),
        name: "cargo".to_owned(),
        pane: None,
        worktree_path: Some("/repo/main".to_owned()),
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: row_time(),
        card: RowCard::Process(ProcessCard {
            not_tracked: None,
            state: ProcessState::Stuck,
            command_detail: Some("cargo build --release".to_owned()),
            foreign_user: None,
            rss_kb: Some(512 * 1_024),
            cpu_pct: Some(42),
            io_bps: Some(1_024),
        }),
    };

    let value = serde_json::to_value(&process).unwrap();

    assert_eq!(value["row_kind"], "process");
    assert!(value.get("not_tracked").is_none());
    assert!(value.get("card").is_none());
    assert!(value.get("status").is_none());
    assert_eq!(value["state"], "stuck");
    assert_eq!(value["command_detail"], "cargo build --release");
    assert_eq!(
        serde_json::from_value::<SidebarRow>(value.clone()).unwrap(),
        process
    );
    let mut noted = value;
    noted["not_tracked"] = serde_json::json!({
        "reason": "hooks_missing", "fix": "rimz hooks install unregistered, then restart"
    });
    let round_trip: SidebarRow = serde_json::from_value(noted.clone()).unwrap();
    assert_eq!(serde_json::to_value(&round_trip).unwrap(), noted);
    assert!(round_trip.is_process());

    let unread = SidebarRow {
        checkout: None,
        id: "agent:s1".to_owned(),
        name: "claude".to_owned(),
        pane: None,
        worktree_path: Some("/repo/main".to_owned()),
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: true,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: row_time(),
        card: RowCard::Agent(std::sync::Arc::new(AgentCard {
            status: AgentStatus::Success,
            ..AgentCard::default()
        })),
    };

    let value = serde_json::to_value(&unread).unwrap();

    assert_eq!(value["unread"], true);
    assert_eq!(serde_json::from_value::<SidebarRow>(value).unwrap(), unread);
}

#[test]
fn own_last_activity_falls_back_to_the_row_clock_and_stays_off_an_untouched_card() {
    let mut row = SidebarRow {
        checkout: None,
        id: "agent:s1".to_owned(),
        name: "claude".to_owned(),
        pane: None,
        worktree_path: Some("/repo/main".to_owned()),
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: row_time(),
        card: RowCard::Agent(std::sync::Arc::default()),
    };

    let value = serde_json::to_value(&row).unwrap();
    assert!(value.get("own_last_activity").is_none());
    assert_eq!(serde_json::from_value::<SidebarRow>(value).unwrap(), row);
    assert_eq!(row.own_last_activity(), row_time());

    let own = row_time() - std::time::Duration::from_secs(720);
    row.as_agent_mut().unwrap().own_last_activity = Some(own);
    let value = serde_json::to_value(&row).unwrap();
    assert_eq!(value["own_last_activity"], serde_json::json!(own));
    let decoded: SidebarRow = serde_json::from_value(value).unwrap();
    assert_eq!(decoded.own_last_activity(), own);
    assert_eq!(decoded, row);
}

#[test]
fn display_name_prefers_agent_handle_and_falls_back_to_row_name() {
    let mut agent = SidebarRow {
        checkout: None,
        id: "agent:s1".to_owned(),
        name: "claude".to_owned(),
        pane: None,
        worktree_path: Some("/repo/main".to_owned()),
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: row_time(),
        card: RowCard::Agent(std::sync::Arc::new(AgentCard {
            handle: Some("planner".to_owned()),
            team: None,
            launch_group: None,
            launch_ordinal: None,

            ..AgentCard::default()
        })),
    };
    assert_eq!(agent.display_name(), "planner");

    agent.as_agent_mut().unwrap().handle = None;
    assert_eq!(agent.display_name(), "claude");

    let process = SidebarRow {
        checkout: None,
        id: "process:%1".to_owned(),
        name: "cargo".to_owned(),
        pane: None,
        worktree_path: Some("/repo/main".to_owned()),
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: row_time(),
        card: RowCard::Process(ProcessCard::default()),
    };
    assert_eq!(process.display_name(), "cargo");
}

#[test]
fn agent_card_activity_description_matches_agent_state_precedence() {
    let context = AgentContext {
        session_preview: Some(" \n\t".to_owned()),
        session_name: Some("<task-notification>control</task-notification>".to_owned()),
        ..AgentContext::new("codex", row_time())
    };
    let mut card = AgentCard {
        context: Some(context.clone()),
        description: Some("\u{0007}".to_owned()),
        task: Some(" ship\nwide ".to_owned()),
        first_prompt: Some("first prompt".to_owned()),
        prompt: Some("latest prompt".to_owned()),
        ..AgentCard::default()
    };
    let mut state = AgentState::stub("codex", "sess", AgentStatus::Running);
    state.context = Some(context);
    state.description = card.description.clone();
    state.task = card.task.clone();
    state.first_prompt = card.first_prompt.clone();
    state.prompt = card.prompt.clone();

    assert_eq!(
        card.activity_description()
            .and_then(single_line_description),
        state.activity_line()
    );
    assert_eq!(
        card.activity_description()
            .and_then(single_line_description)
            .as_deref(),
        Some("ship wide")
    );

    card.task = Some("<system-reminder>control</system-reminder>".to_owned());
    state.task = card.task.clone();
    assert_eq!(card.activity_description(), Some("first prompt"));
    assert_eq!(
        card.activity_description()
            .and_then(single_line_description),
        state.activity_line()
    );
    card.first_prompt = Some("<task-notification>control</task-notification>".to_owned());
    state.first_prompt = card.first_prompt.clone();
    assert_eq!(card.activity_description(), Some("latest prompt"));
    assert_eq!(
        card.activity_description()
            .and_then(single_line_description),
        state.activity_line()
    );
}

#[test]
fn card_description_error_wins_over_sleeping_wait() {
    let card = AgentCard {
        status: AgentStatus::Sleeping,
        turn_error_label: Some(" API Error:\nOverloaded ".to_owned()),
        pending_waits: vec![crate::agents::PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "wait-test".to_owned(),
            trigger: crate::agents::PendingWaitTrigger::Signal {
                selector: "pr.merged".to_owned(),
            },
            armed_at: Some(row_time()),
        }],
        ..AgentCard::default()
    };
    assert_eq!(
        card.description(row_time()),
        CardDescription::Error("API Error: Overloaded".to_owned())
    );
}

#[test]
fn card_description_sleeping_uses_first_sleeping_wait_and_view_clock() {
    let card = AgentCard {
        status: AgentStatus::Sleeping,
        turn_error_label: Some(" \n\t".to_owned()),
        task: Some("finished work".to_owned()),
        pending_waits: vec![
            crate::agents::PendingWait {
                class: crate::agents::PendingWaitClass::Inert,
                name: "@child".into(),
                trigger: crate::agents::PendingWaitTrigger::Subagent {
                    active_at: row_time(),
                    target: None,
                    deadline_at: None,
                    settled: Some("completed".into()),
                },
                armed_at: Some(row_time()),
            },
            crate::agents::PendingWait {
                class: crate::agents::PendingWaitClass::Sleeping,
                name: "timer".to_owned(),
                trigger: crate::agents::PendingWaitTrigger::Timer {
                    due: row_time() + jiff::SignedDuration::from_mins(12),
                    delay: None,
                },
                armed_at: Some(row_time()),
            },
            crate::agents::PendingWait {
                class: crate::agents::PendingWaitClass::Sleeping,
                name: "signal".to_owned(),
                trigger: crate::agents::PendingWaitTrigger::Signal {
                    selector: "pr.merged".to_owned(),
                },
                armed_at: Some(row_time()),
            },
        ],
        ..AgentCard::default()
    };
    assert_eq!(
        card.description(row_time()),
        CardDescription::Wait("wakes in 12m".to_owned())
    );
    assert_eq!(
        card.description(row_time() + jiff::SignedDuration::from_mins(12)),
        CardDescription::Wait("wakes now".to_owned())
    );
}

#[test]
fn card_description_running_uses_working_wait_ahead_of_timer() {
    let mut card = AgentCard {
        status: AgentStatus::Running,
        task: Some("old activity".into()),
        pending_waits: vec![
            crate::agents::PendingWait {
                name: "timer".into(),
                trigger: crate::agents::PendingWaitTrigger::Timer {
                    due: row_time(),
                    delay: None,
                },
                armed_at: Some(row_time()),
                class: crate::agents::PendingWaitClass::Sleeping,
            },
            crate::agents::PendingWait {
                name: "gate".into(),
                trigger: crate::agents::PendingWaitTrigger::Command {
                    command: "cargo xtask gate".into(),
                    label: None,
                },
                armed_at: Some(row_time()),
                class: crate::agents::PendingWaitClass::Working,
            },
        ],
        ..AgentCard::default()
    };
    assert_eq!(
        card.description(row_time()),
        CardDescription::Wait("wakes after cargo xtask gate".into())
    );
    for phase in [TurnPhase::Reasoning, TurnPhase::Acting] {
        card.phase = phase;
        assert_eq!(
            card.description(row_time()),
            CardDescription::Activity("old activity".into()),
            "{phase:?}"
        );
    }
    card.phase = TurnPhase::Parked;
    assert_eq!(
        card.description(row_time()),
        CardDescription::Wait("wakes after cargo xtask gate".into())
    );
    card.pending_waits.pop();
    assert_eq!(
        card.description(row_time()),
        CardDescription::Activity("old activity".into())
    );
}

#[test]
fn card_description_running_names_the_oldest_shown_script() {
    let script = |id: &str, description: Option<&str>, age: i64| crate::agents::BackgroundScript {
        id: id.to_owned(),
        description: description.map(ToOwned::to_owned),
        started_at: row_time() - jiff::SignedDuration::from_secs(age),
        held_by: None,
    };
    let mut agent = AgentState::stub("claude", "session", AgentStatus::Idle);
    agent.background_scripts = vec![
        script("a", Some("long sleep"), 90),
        script("b", None, 40),
        script("c", Some("  "), 10),
    ];
    let mut card = AgentCard::from_agent(&agent, row_time());
    assert_eq!(
        card.background_scripts
            .iter()
            .map(|script| script.label.as_str())
            .collect::<Vec<_>>(),
        ["long sleep", "script", "script"]
    );
    card.status = AgentStatus::Running;
    card.phase = TurnPhase::Idle;
    card.task = None;
    assert_eq!(
        card.description(row_time()),
        CardDescription::Wait("wakes after long sleep".into())
    );
    assert_eq!(
        card.description(row_time() - jiff::SignedDuration::from_secs(61)),
        CardDescription::None,
        "a script under the threshold gives no sentence"
    );
    card.background_scripts.remove(0);
    assert_eq!(
        card.description(row_time()),
        CardDescription::Wait("wakes after script".into())
    );
    card.phase = TurnPhase::Acting;
    assert_eq!(card.description(row_time()), CardDescription::None);
    card.phase = TurnPhase::Parked;
    card.pending_waits.push(crate::agents::PendingWait {
        name: "gate".into(),
        trigger: crate::agents::PendingWaitTrigger::Command {
            command: "cargo xtask gate".into(),
            label: None,
        },
        armed_at: Some(row_time()),
        class: crate::agents::PendingWaitClass::Working,
    });
    assert_eq!(
        card.description(row_time()),
        CardDescription::Wait("wakes after cargo xtask gate".into())
    );
}

#[test]
fn card_description_activity_ignores_wait_unless_sleeping_and_falls_to_none() {
    let mut card = AgentCard {
        task: Some(" ship\nwide ".to_owned()),
        pending_waits: vec![crate::agents::PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "wait-test".to_owned(),
            trigger: crate::agents::PendingWaitTrigger::Signal {
                selector: "pr.merged".to_owned(),
            },
            armed_at: Some(row_time()),
        }],
        ..AgentCard::default()
    };
    for status in [
        AgentStatus::Idle,
        AgentStatus::Running,
        AgentStatus::Waiting,
        AgentStatus::Paused,
        AgentStatus::Failed,
    ] {
        card.status = status;
        assert_eq!(
            card.description(row_time()),
            CardDescription::Activity("ship wide".to_owned()),
            "{status:?}"
        );
    }
    card.task = None;
    assert_eq!(card.description(row_time()), CardDescription::None);
    card.status = AgentStatus::Sleeping;
    card.pending_waits.clear();
    assert_eq!(card.description(row_time()), CardDescription::None);
}

#[test]
fn agent_card_session_history_requires_positive_evidence() {
    assert!(!AgentCard::default().has_session_history());
    assert!(
        !AgentCard {
            usage: AgentUsageSummary::from_tokens(0),
            ..AgentCard::default()
        }
        .has_session_history()
    );
    assert!(
        AgentCard {
            context: Some(context_with_tokens(AgentTokenUsage::from_call_split(
                Some(1),
                None,
                None,
                None,
            ))),
            ..AgentCard::default()
        }
        .has_session_history()
    );
    assert!(
        !AgentCard {
            context: Some(context_with_tokens(
                serde_json::from_value(serde_json::json!({ "current_usage": {} })).unwrap()
            )),
            ..AgentCard::default()
        }
        .has_session_history()
    );
    assert!(
        AgentCard {
            usage: AgentUsageSummary::from_tokens(1),
            ..AgentCard::default()
        }
        .has_session_history()
    );
    assert!(
        AgentCard {
            compaction_count: 1,
            ..AgentCard::default()
        }
        .has_session_history()
    );
    assert!(
        AgentCard {
            tool_calls: BTreeMap::from([("Read".to_owned(), 1)]),
            ..AgentCard::default()
        }
        .has_session_history()
    );
    assert!(
        AgentCard {
            context: Some(context_with_cost(0.01)),
            ..AgentCard::default()
        }
        .has_session_history()
    );
    assert!(
        !AgentCard {
            context: Some(context_with_cost(0.0)),
            ..AgentCard::default()
        }
        .has_session_history()
    );
}

fn context_with_cost(total_cost_usd: f64) -> AgentContext {
    AgentContext {
        model_context_limits: None,
        last_cache_write: None,
        recorded_request_at: None,
        unstopped_rest_at: None,
        post_compaction_estimate: None,
        source: "claude".to_owned(),
        session_name: None,
        session_preview: None,
        model_id: None,
        model_display_name: None,
        model_provider: None,
        sub_provider: None,
        effort: None,
        fast: None,
        permission_mode: None,
        request_retry: None,
        thinking_enabled: None,
        output_style: None,
        vim_mode: None,
        agent_version: None,
        exceeds_200k_tokens: None,
        cost: Some(AgentCost {
            total_cost_usd: Some(total_cost_usd),
            ..AgentCost::default()
        }),
        tokens: None,
        rate_limits: None,
        pr: None,
        account: None,
        turn_opened_by: Vec::new(),
        turn_error: None,
        settle: None,
        permission_settle: None,
        wait_observed_at: None,
        wait_released_at: None,
        observed_at: row_time(),
    }
}

fn context_with_tokens(tokens: AgentTokenUsage) -> AgentContext {
    AgentContext {
        tokens: Some(tokens),
        ..context_with_cost(0.0)
    }
}

#[test]
fn uncounted_compaction_is_session_history() {
    let card = AgentCard {
        compacted_unmeasured: true,
        ..Default::default()
    };
    assert!(
        card.has_session_history(),
        "a retired window is not a fresh launch"
    );
}

#[test]
fn post_compaction_sidecar_estimate_projects_only_into_an_unmeasured_card_without_a_fold_total() {
    let mut agent = AgentState::stub("claude", "s1", AgentStatus::Idle);
    let mut context =
        context_with_tokens(AgentTokenUsage::default().with_context_window(Some(1_000_000)));
    context.post_compaction_estimate = Some(AgentTokenUsage::from_reading(
        crate::agents::context::reading::ContextReading::post_compaction_estimate(
            crate::agents::context::reading::Occupancy::tokens(14_786),
            row_time(),
        ),
    ));
    agent.compacted_unmeasured = true;
    agent.usage.run_total_tokens = Some(900_000);
    agent.attach_context(Some(context));
    for (unmeasured, fold_total, fold_pct, expected_total, expected_pct) in [
        (true, None, None, Some(14_786), Some(1)),
        (true, Some(25_000), Some(2), Some(25_000), Some(2)),
        (false, None, None, None, None),
    ] {
        agent.compacted_unmeasured = unmeasured;
        if let (Some(tokens), Some(pct)) = (fold_total, fold_pct) {
            agent.usage.write_reading(
                crate::agents::context::reading::ContextReading::occupancy_only(
                    crate::agents::context::reading::Occupancy::tokens(tokens),
                    crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                    row_time(),
                )
                .with_companion_percent(f64::from(pct)),
            );
        } else {
            agent.usage.clear_reading();
        }
        let card = AgentCard::from_agent(&agent, row_time());
        assert_eq!(card.usage.reading_tokens(), fold_total);
        assert_eq!(card.usage.reading_percent(), fold_pct);
        assert_eq!(
            card.context_fill().and_then(ContextFill::tokens),
            expected_total
        );
        assert_eq!(
            card.context_fill().and_then(ContextFill::display_percent),
            expected_pct
        );
        assert_eq!(
            card.context_fill().is_some_and(ContextFill::is_estimate),
            expected_total.is_some()
        );
        assert_eq!(card.compacted_unmeasured, unmeasured);
        assert_eq!(card.usage.run_total_tokens, Some(900_000));
        assert_eq!(
            card.context
                .as_ref()
                .unwrap()
                .tokens
                .as_ref()
                .unwrap()
                .reading(),
            None
        );
        assert_eq!(agent.usage.reading_tokens(), fold_total);
    }
}

#[test]
fn compacted_unmeasured_resolves_the_fold_flag_against_sidecar_tokens() {
    let mut agent = AgentState::stub("claude", "s1", AgentStatus::Idle);
    agent.compaction_count = 1;
    for percent in [0, 3] {
        agent.usage = serde_json::from_value(serde_json::json!({
            "context_pct": percent,
            "fresh_input_tokens": 0
        }))
        .unwrap();
        agent.attach_context(Some(context_with_tokens(
            AgentTokenUsage::from_percent(percent).with_context_window(Some(200_000)),
        )));
        let card = AgentCard::from_agent(&agent, row_time());
        assert!(!card.compacted_unmeasured, "numbers do not select the gap");
        assert_eq!(
            card.context_fill().and_then(ContextFill::display_percent),
            Some(percent)
        );
        assert_eq!(card.call_split(), None);
    }
    agent.usage = AgentUsageSummary::default();
    agent.compacted_unmeasured = true;
    agent.compaction_count = 0;
    agent.attach_context(None);
    let card = AgentCard::from_agent(&agent, row_time());
    assert!(
        card.compacted_unmeasured,
        "a lost-open close needs no count or sidecar"
    );
    assert_eq!(
        serde_json::to_value(&card).unwrap()["compacted_unmeasured"],
        true
    );

    for used in [None, Some(0), Some(6_000)] {
        let sidecar: AgentTokenUsage = match used {
            Some(input) => serde_json::from_value(serde_json::json!({
                "context_window_size": 200_000,
                "used_percentage": 3,
                "current_usage": { "input_tokens": input }
            }))
            .unwrap(),
            None => AgentTokenUsage::from_percent(3).with_context_window(Some(200_000)),
        };
        agent.attach_context(Some(context_with_tokens(sidecar)));
        let card = AgentCard::from_agent(&agent, row_time());
        assert_eq!(card.compacted_unmeasured, used != Some(6_000));
        assert_eq!(
            card.context_fill().and_then(ContextFill::display_percent),
            used.filter(|used| *used > 0).map(|_| 3)
        );
        assert!(
            agent.compacted_unmeasured,
            "sidecar resolution is display-only"
        );
    }

    let wire = serde_json::to_value(AgentCard::default()).unwrap();
    assert!(wire.get("compacted_unmeasured").is_none());
    assert!(
        !serde_json::from_value::<AgentCard>(wire)
            .unwrap()
            .compacted_unmeasured
    );
}

#[test]
fn compacted_since_prompt_uses_the_native_marker_not_the_unmeasured_gap() {
    let mut agent = AgentState::stub("claude", "s1", AgentStatus::Idle);
    agent.compacted_unmeasured = true;
    for marker in [Some(row_time()), None] {
        agent.compacted_awaiting_prompt = marker;
        for used in [None, Some(0), Some(6_000)] {
            agent.context = used.map(|input| {
                context_with_tokens(if input == 0 {
                    AgentTokenUsage::from_tokens(0)
                } else {
                    AgentTokenUsage::from_call_split(Some(input), None, None, None)
                })
            });
            let card = AgentCard::from_agent(&agent, row_time());
            assert_eq!(card.compacted_unmeasured, used != Some(6_000));
            assert_eq!(card.compacted_since_prompt, marker.is_some(), "{used:?}");
        }
    }
}

#[test]
fn compacted_since_prompt_falls_back_to_the_resolved_unmeasured_gap() {
    assert!(crate::agents::spec_by_kind("unregistered").is_none());
    let mut agent = AgentState::stub("unregistered", "s1", AgentStatus::Idle);
    for marker in [None, Some(row_time())] {
        agent.compacted_awaiting_prompt = marker;
        for unmeasured in [true, false] {
            agent.compacted_unmeasured = unmeasured;
            for used in [None, Some(0), Some(6_000)] {
                agent.context = used.map(|input| {
                    context_with_tokens(if input == 0 {
                        AgentTokenUsage::from_tokens(0)
                    } else {
                        AgentTokenUsage::from_call_split(Some(input), None, None, None)
                    })
                });
                let card = AgentCard::from_agent(&agent, row_time());
                let gap = unmeasured && used != Some(6_000);
                assert_eq!(card.compacted_unmeasured, gap);
                assert_eq!(card.compacted_since_prompt, gap, "{marker:?}, {used:?}");
            }
        }
    }
}

#[test]
fn compacted_since_prompt_round_trips_and_defaults_false_on_older_cards() {
    let mut agent = AgentState::stub("claude", "s1", AgentStatus::Idle);
    agent.compacted_awaiting_prompt = Some(row_time());
    let card = AgentCard::from_agent(&agent, row_time());
    let wire = serde_json::to_value(&card).unwrap();
    assert_eq!(wire["compacted_since_prompt"], true);
    assert_eq!(serde_json::from_value::<AgentCard>(wire).unwrap(), card);

    let wire = serde_json::to_value(AgentCard::default()).unwrap();
    assert!(wire.get("compacted_since_prompt").is_none());
    assert!(
        !serde_json::from_value::<AgentCard>(wire)
            .unwrap()
            .compacted_since_prompt
    );
}

#[test]
fn context_fill_keeps_windowless_sidecar_percentage_and_scopes_windows() {
    let untethered = AgentCard {
        usage: AgentUsageSummary::from_percent(16).with_context_window(Some(1_000_000)),
        context: Some(context_with_tokens(AgentTokenUsage::from_percent(82))),
        ..AgentCard::default()
    };
    let fill = untethered.context_fill().expect("windowless sidecar pct");
    assert_eq!(fill.display_percent(), Some(82));
    assert_eq!(fill.window(), None);
    assert_eq!(fill.tokens(), None);

    let tethered = AgentCard {
        usage: AgentUsageSummary::from_percent(16),
        context: Some(context_with_tokens(
            AgentTokenUsage::from_percent(40).with_context_window(Some(1_000_000)),
        )),
        ..AgentCard::default()
    };
    let fill = tethered.context_fill().expect("tethered sidecar pct");
    assert_eq!(fill.display_percent(), Some(40));
    assert_eq!(fill.window(), Some(1_000_000));

    let token_only = AgentCard {
        usage: AgentUsageSummary::from_percent(0),
        context: Some(context_with_tokens(AgentTokenUsage::from_call_split(
            Some(20),
            None,
            Some(80),
            Some(2),
        ))),
        ..AgentCard::default()
    };
    let fill = token_only.context_fill().expect("token-only fill");
    assert_eq!(fill.tokens(), Some(100));
    assert_eq!(fill.window(), None);
    assert_eq!(fill.display_percent(), None);
}

#[test]
fn context_fill_derives_from_sidecar_usage_when_percentage_is_absent() {
    let derived = AgentCard {
        usage: AgentUsageSummary::from_percent(0),
        context: Some(context_with_tokens(
            AgentTokenUsage::from_call_split(Some(6_700), None, Some(56_900), Some(825))
                .with_context_window(Some(258_400)),
        )),
        ..AgentCard::default()
    };

    assert_eq!(
        derived
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(24),
        "rich Codex context derives the filled bar from current usage over its own window"
    );
}

#[test]
fn zero_split_with_a_nonzero_total_has_no_call_composition() {
    let mut card = AgentCard {
        usage: serde_json::from_value(serde_json::json!({
            "fresh_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "cache_write_input_tokens": 0,
            "total_tokens": 19_359,
        }))
        .unwrap(),
        ..Default::default()
    };
    assert_eq!(card.call_split(), None);
    let fill = card.context_fill().expect("r8 occupancy-only reading");
    assert!(fill.is_measured());
    assert!(!fill.is_estimate());
    assert_eq!(fill.tokens(), Some(19_359));
    card.compacted_unmeasured = true;
    let gap_fill = card.context_fill().expect("r8 estimate in compaction gap");
    assert!(gap_fill.is_estimate());
    assert_eq!(gap_fill.tokens(), Some(19_359));
    card.compacted_unmeasured = false;
    for total in [Some(0u64), None] {
        card.usage = serde_json::from_value(serde_json::json!({
            "fresh_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "cache_write_input_tokens": 0,
            "total_tokens": total,
        }))
        .unwrap();
        assert_eq!(card.call_split(), None);
        assert_eq!(card.context_fill().and_then(ContextFill::tokens), total);
    }
    for (fresh, read, write) in [(1u64, 0u64, 0u64), (0, 1, 0), (0, 0, 1)] {
        card.usage = serde_json::from_value(serde_json::json!({
            "fresh_input_tokens": fresh,
            "cache_read_input_tokens": read,
            "cache_write_input_tokens": write,
            "total_tokens": 19_359,
        }))
        .unwrap();
        assert_eq!(card.call_split().map(|split| split.input_tokens()), Some(1));
    }
}

#[test]
fn current_context_scalar_controls_total_and_lifecycle_split_correlation() {
    let mut card = AgentCard {
        usage: AgentUsageSummary::from_call_split(Some(15), Some(5), Some(80), Some(9)),
        context: Some(context_with_tokens(
            AgentTokenUsage::from_tokens(100).with_context_window(Some(1_000)),
        )),
        ..AgentCard::default()
    };

    assert_eq!(card.context_fill().and_then(ContextFill::tokens), Some(100));
    assert_eq!(
        card.context_fill().and_then(ContextFill::display_percent),
        Some(10)
    );
    assert_eq!(
        card.call_split().map(|split| split.input_tokens()),
        Some(100)
    );

    card.context
        .as_mut()
        .and_then(|context| context.tokens.as_mut())
        .unwrap()
        .set_tokens(101);
    assert_eq!(card.context_fill().and_then(ContextFill::tokens), Some(101));
    assert_eq!(card.call_split(), None);
}

#[test]
fn call_split_prefers_the_correlated_rich_call_over_the_lifecycle_split() {
    let lifecycle = CallSplit::new(Some(15), Some(5), Some(80), Some(9)).unwrap();
    let mut card = AgentCard {
        usage: AgentUsageSummary::from_call_split(
            Some(lifecycle.fresh_input()),
            Some(lifecycle.cache_write()),
            Some(lifecycle.cache_read()),
            Some(lifecycle.output()),
        ),
        context: Some(context_with_tokens(AgentTokenUsage::from_call_split(
            Some(3),
            Some(2),
            Some(40),
            Some(7),
        ))),
        ..AgentCard::default()
    };
    fn tokens(card: &mut AgentCard) -> &mut AgentTokenUsage {
        card.context
            .as_mut()
            .and_then(|context| context.tokens.as_mut())
            .unwrap()
    }
    let rich_split = CallSplit::new(Some(3), Some(2), Some(40), Some(7)).unwrap();
    assert_eq!(card.call_split(), Some(rich_split), "maps every field");
    *tokens(&mut card) = serde_json::from_value(serde_json::json!({
        "current_context_tokens": 45,
        "current_usage": {
            "input_tokens": 3,
            "cache_creation_input_tokens": 2,
            "cache_read_input_tokens": 40,
            "output_tokens": 7
        }
    }))
    .unwrap();
    assert_eq!(card.call_split(), Some(rich_split), "the scalar agrees");

    *tokens(&mut card) = serde_json::from_value(serde_json::json!({
        "current_context_tokens": 100,
        "current_usage": {
            "input_tokens": 3,
            "cache_creation_input_tokens": 2,
            "cache_read_input_tokens": 40,
            "output_tokens": 7
        }
    }))
    .unwrap();
    assert_eq!(
        card.call_split(),
        Some(lifecycle),
        "an uncorrelated rich call falls to the lifecycle split"
    );
    *tokens(&mut card) = serde_json::from_value(serde_json::json!({
        "current_context_tokens": 101,
        "current_usage": {
            "input_tokens": 3,
            "cache_creation_input_tokens": 2,
            "cache_read_input_tokens": 40,
            "output_tokens": 7
        }
    }))
    .unwrap();
    assert_eq!(card.call_split(), None, "neither source matches the scalar");

    tokens(&mut card).set_tokens(0);
    assert_eq!(card.call_split(), None);
    assert_eq!(card.context_fill().and_then(ContextFill::tokens), Some(0));
}

#[test]
fn agent_card_compacted_since_prompt_pins_every_builtin_and_unknown_kind() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let now = row_time();
    let mut divergent = Vec::new();
    for definition in builtins {
        let kind = definition.spec().kind;
        let mut latched = AgentState::stub(kind, "sess-card", AgentStatus::Idle);
        latched.compacted_awaiting_prompt = Some(now);
        latched.compacted_unmeasured = false;
        let mut unmeasured = AgentState::stub(kind, "sess-card-u", AgentStatus::Idle);
        unmeasured.compacted_awaiting_prompt = None;
        unmeasured.compacted_unmeasured = true;

        let pair = (
            AgentCard::from_agent(&latched, now).compacted_since_prompt,
            AgentCard::from_agent(&unmeasured, now).compacted_since_prompt,
        );
        if pair != (true, false) {
            divergent.push((kind, pair));
        }
    }
    divergent.sort_unstable();
    assert_eq!(divergent, []);

    let mut unknown_latched =
        AgentState::stub("unregistered-plugin", "sess-card", AgentStatus::Idle);
    unknown_latched.compacted_awaiting_prompt = Some(now);
    unknown_latched.compacted_unmeasured = false;
    let mut unknown_unmeasured =
        AgentState::stub("unregistered-plugin", "sess-card-u", AgentStatus::Idle);
    unknown_unmeasured.compacted_awaiting_prompt = None;
    unknown_unmeasured.compacted_unmeasured = true;
    assert_eq!(
        (
            AgentCard::from_agent(&unknown_latched, now).compacted_since_prompt,
            AgentCard::from_agent(&unknown_unmeasured, now).compacted_since_prompt,
        ),
        (false, true)
    );

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    for (kind, expected) in [("testbot", (true, false)), ("minimalbot", (false, true))] {
        let mut latched = AgentState::stub(kind, "sess-card", AgentStatus::Idle);
        latched.compacted_awaiting_prompt = Some(now);
        latched.compacted_unmeasured = false;
        let mut unmeasured = AgentState::stub(kind, "sess-card-u", AgentStatus::Idle);
        unmeasured.compacted_awaiting_prompt = None;
        unmeasured.compacted_unmeasured = true;
        assert_eq!(
            (
                AgentCard::from_agent(&latched, now).compacted_since_prompt,
                AgentCard::from_agent(&unmeasured, now).compacted_since_prompt,
            ),
            expected,
            "plugin {kind}"
        );
    }
}

#[test]
fn row_status_head_applies_agent_and_process_precedence() {
    use crate::config::AnimationRole;

    let agent_row = |status, phase, compacting, child_status: Option<AgentStatus>| {
        let mut row = meter_row();
        let card = row.as_agent_mut().unwrap();
        card.status = status;
        card.phase = phase;
        card.compacting = compacting;
        card.sub_agents = child_status
            .map(|status| {
                let mut child: SidebarSubAgent = serde_json::from_value(serde_json::json!({
                    "id": "child",
                    "name": "Explore",
                    "kind": "claude",
                    "status": "idle",
                    "last_activity": row_time(),
                }))
                .unwrap();
                child.status = status;
                child
            })
            .into_iter()
            .collect();
        row
    };
    let process_row = |state, foreign_user: Option<&str>| {
        let mut row = meter_row();
        row.card = RowCard::Process(ProcessCard {
            state,
            foreign_user: foreign_user.map(str::to_owned),
            ..ProcessCard::default()
        });
        row
    };

    for status in [
        AgentStatus::Running,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Paused,
        AgentStatus::Sleeping,
    ] {
        assert_eq!(
            agent_row(status, TurnPhase::Acting, true, None).status_head(),
            AnimationRole::Compacting,
            "compacting over {status:?}"
        );
    }
    assert_eq!(
        agent_row(AgentStatus::Waiting, TurnPhase::Idle, true, None).status_head(),
        AnimationRole::Waiting
    );
    assert_eq!(
        agent_row(AgentStatus::Failed, TurnPhase::Idle, true, None).status_head(),
        AnimationRole::Failed
    );

    assert_eq!(
        agent_row(AgentStatus::Running, TurnPhase::Idle, false, None).status_head(),
        AnimationRole::Delegating
    );
    assert_eq!(
        agent_row(AgentStatus::Running, TurnPhase::Parked, false, None).status_head(),
        AnimationRole::Delegating
    );
    assert_eq!(
        agent_row(
            AgentStatus::Running,
            TurnPhase::Acting,
            false,
            Some(AgentStatus::Running)
        )
        .status_head(),
        AnimationRole::Delegating
    );
    assert_eq!(
        agent_row(
            AgentStatus::Running,
            TurnPhase::Reasoning,
            false,
            Some(AgentStatus::Running)
        )
        .status_head(),
        AnimationRole::Delegating
    );
    assert_eq!(
        agent_row(
            AgentStatus::Running,
            TurnPhase::Acting,
            false,
            Some(AgentStatus::Success)
        )
        .status_head(),
        AnimationRole::Working
    );

    assert_eq!(
        agent_row(AgentStatus::Running, TurnPhase::Reasoning, false, None).status_head(),
        AnimationRole::Thinking
    );

    for (status, phase, expected) in [
        (
            AgentStatus::Waiting,
            TurnPhase::Idle,
            AnimationRole::Waiting,
        ),
        (AgentStatus::Failed, TurnPhase::Idle, AnimationRole::Failed),
        (
            AgentStatus::Running,
            TurnPhase::Acting,
            AnimationRole::Working,
        ),
        (AgentStatus::Idle, TurnPhase::Idle, AnimationRole::Idle),
        (
            AgentStatus::Success,
            TurnPhase::Idle,
            AnimationRole::Success,
        ),
        (AgentStatus::Paused, TurnPhase::Idle, AnimationRole::Paused),
        (
            AgentStatus::Sleeping,
            TurnPhase::Idle,
            AnimationRole::Sleeping,
        ),
    ] {
        assert_eq!(
            agent_row(status, phase, false, None).status_head(),
            expected,
            "{status:?} {phase:?}"
        );
    }

    assert_eq!(
        process_row(ProcessState::Idle, Some("other")).status_head(),
        AnimationRole::Working
    );
    assert_eq!(
        process_row(ProcessState::Busy, None).status_head(),
        AnimationRole::Working
    );
    assert_eq!(
        process_row(ProcessState::Busy, Some("other")).status_head(),
        AnimationRole::Working
    );
    assert_eq!(
        process_row(ProcessState::Stuck, None).status_head(),
        AnimationRole::Failed
    );
    assert_eq!(
        process_row(ProcessState::Stuck, Some("other")).status_head(),
        AnimationRole::Failed
    );
    assert_eq!(
        process_row(ProcessState::Idle, None).status_head(),
        AnimationRole::Idle
    );
}

#[test]
fn agent_card_context_reading_decodes_both_directions() {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy};

    #[derive(serde::Deserialize)]
    struct PreContextReadingCard {
        status: AgentStatus,
        #[serde(default, flatten)]
        usage: AgentUsageSummary,
        #[serde(default)]
        context: Option<AgentContext>,
    }

    let t = row_time();
    let call = CallSplit::new(Some(2_052), Some(0), Some(8_075), Some(14)).unwrap();
    let mut agent = AgentState::stub("antigravity", "s-card", AgentStatus::Success);
    agent.attach_context(Some(context_with_tokens(
        crate::agents::AgentTokenUsage::from_reading(ContextReading::provider_and_call(
            Occupancy::tokens(14_383),
            call,
            t,
        )),
    )));
    let card = AgentCard::from_agent(&agent, t);
    let reading = card
        .context_reading()
        .expect("card carries joined context_reading");
    assert_eq!(reading.occupancy_tokens(), Some(14_383));
    assert_eq!(reading.call(), Some(call));

    let wire = serde_json::to_value(&card).unwrap();
    assert!(wire.get("context_reading").is_none());
    let round_tripped: AgentCard = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(round_tripped, card);
    assert_eq!(round_tripped.context_reading(), Some(reading));

    let older: PreContextReadingCard = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(older.status, AgentStatus::Success);
    assert!(older.context.is_some());
    assert_eq!(older.usage, card.usage);

    let mut with_legacy_field = wire;
    with_legacy_field.as_object_mut().unwrap().insert(
        "context_reading".to_owned(),
        serde_json::json!({"occupancy_tokens": 99_999}),
    );
    let decoded_with_extra: AgentCard = serde_json::from_value(with_legacy_field).unwrap();
    assert_eq!(decoded_with_extra.context_reading(), Some(reading));
}

#[test]
fn agent_card_single_source_reading_tracks_mutations_and_filters_retired() {
    use crate::agents::context::reading::{
        ContextReading, JoinedContextReading, Occupancy, OccupancyMeasure, RetiredReading,
    };

    let t = row_time();
    let mut card = AgentCard::default();
    assert_eq!(card.context_reading(), None);
    card.context = Some(context_with_tokens(AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::tokens(24_000),
            OccupancyMeasure::ProviderFigure,
            t,
        ),
    )));
    assert_eq!(
        card.context_reading()
            .and_then(JoinedContextReading::occupancy_tokens),
        Some(24_000)
    );

    let mut agent = AgentState::stub("codex", "s-retired", AgentStatus::Idle);
    agent.usage.write_reading(ContextReading::occupancy_only(
        Occupancy::tokens(20_000),
        OccupancyMeasure::CallInput,
        t,
    ));
    agent.usage.context_window = Some(200_000);
    agent.retired_reading = crate::agents::context::reading::RetiredReadings::from_pair(
        RetiredReading::from_occupancy_tokens(20_000),
        None,
    );
    let projected = AgentCard::from_agent(&agent, t);
    assert_eq!(projected.context_reading(), None);
    assert_eq!(projected.usage.reading(), None);
    assert_eq!(projected.usage.context_window, Some(200_000));
}

#[test]
fn windowless_sidecar_percentage_keeps_gauge_without_rebasing_or_fabricating_tokens() {
    use crate::agents::context::reading::{ContextReading, Occupancy, OccupancyMeasure};
    use crate::config::ContextMeterScale;

    let t = row_time();
    let mut agent = AgentState::stub("claude", "s-r9", AgentStatus::Running);
    agent.usage.set_percent(16);
    agent.usage.context_window = Some(1_000_000);
    agent.attach_context(Some(context_with_tokens(AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent(82.4).unwrap(),
            OccupancyMeasure::ProviderFigure,
            t,
        ),
    ))));
    let mut row = meter_row();
    row.card = RowCard::Agent(Arc::new(AgentCard::from_agent(&agent, t)));
    row.as_agent_mut().unwrap().auto_compact = Some(200_000);

    let window_meter = row.context_meter(ContextMeterScale::Window);
    assert_eq!(window_meter.percent, Some(82));
    assert_eq!(window_meter.precise_percent, Some(82.4));

    let compaction_meter = row.context_meter(ContextMeterScale::Compaction);
    assert_eq!(compaction_meter.compact_at, None);
    assert_eq!(compaction_meter.percent, Some(82));
    assert_eq!(compaction_meter.precise_percent, Some(82.4));
}

#[test]
fn windowless_durable_percentage_is_never_rebased_and_is_withheld_in_compaction_gap() {
    use crate::config::ContextMeterScale;
    use crate::store::message::AutoCompact;

    let t = row_time();
    let mut agent = AgentState::stub("claude", "s-b5", AgentStatus::Running);
    agent.usage.set_percent(50);

    let cli_fill = agent.context_fill().expect("CLI durable percentage fill");
    assert_eq!(cli_fill.display_percent(), Some(50));
    assert_eq!(cli_fill.window(), None);

    let card = AgentCard::from_agent(&agent, t);
    assert_eq!(card.usage.context_window, None);

    let mut row = meter_row();
    row.name = "claude".to_owned();
    row.card = RowCard::Agent(Arc::new(card));
    let card_fill = row.context_fill().expect("card durable percentage fill");
    assert_eq!(card_fill.display_percent(), Some(50));
    assert_eq!(card_fill.window(), None);

    let compaction_meter = row.context_meter(ContextMeterScale::Compaction);
    assert_eq!(compaction_meter.compact_at, None);
    assert_eq!(compaction_meter.percent, Some(50));

    agent.compacted_unmeasured = true;
    assert_eq!(agent.context_fill(), None);
    assert!(!AutoCompact::Percent(40).triggered(&agent));
    row.card = RowCard::Agent(Arc::new(AgentCard::from_agent(&agent, t)));
    assert_eq!(row.context_fill(), None);

    agent.usage.context_window = Some(200_000);
    let windowed_gap = agent
        .context_fill()
        .expect("windowed durable percentage becomes estimate in gap");
    assert!(windowed_gap.is_estimate());
    assert_eq!(windowed_gap.display_percent(), Some(50));
}

#[test]
fn has_session_history_counts_run_total_without_legacy_total_tokens() {
    let mut card = AgentCard::default();
    card.usage.run_total_tokens = Some(1_200);
    assert!(card.has_session_history());

    let marked_call = AgentCard {
        usage: serde_json::from_value(serde_json::json!({
            "reading_shape": "call",
            "fresh_input_tokens": 400,
            "output_tokens": 20,
        }))
        .unwrap(),
        ..AgentCard::default()
    };
    assert!(marked_call.has_session_history());
}

#[test]
fn context_meter_and_window_pin_every_adapter() {
    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    let kinds: Vec<&'static str> = crate::agents::all_definitions()
        .map(|definition| definition.spec().kind)
        .collect();
    assert!(kinds.contains(&"testbot"));

    for kind in kinds {
        let expected_default = match kind {
            "claude" => Some(200_000),
            "kimi" => Some(262_144),
            _ => None,
        };
        let mut default_row = meter_row();
        default_row.name = kind.to_owned();
        let default_card = default_row.as_agent_mut().unwrap();
        default_card.context = None;
        default_card.usage = AgentUsageSummary::from_tokens(100_000);
        assert_eq!(
            default_row.context_window(),
            expected_default,
            "{kind} default window"
        );
        assert_eq!(
            default_row.context_fill().and_then(ContextFill::window),
            expected_default,
            "{kind} default fill window"
        );
        assert_eq!(
            default_row.context_meter(ContextMeterScale::Window).window,
            expected_default,
            "{kind} default meter window"
        );

        let mut row = meter_row();
        row.name = kind.to_owned();
        let card = row.as_agent_mut().unwrap();
        card.auto_compact = Some(200_000);
        card.usage.context_capacity = Some(1_048_576);
        let context = card.context.as_mut().unwrap();
        context.model_id = Some("m1".into());
        context.model_context_limits = Some(crate::agents::context::ModelContextLimits {
            model: "m1".into(),
            max_window: Some(1_200_000),
            usable_percent: Some(80),
            own_compact_limit: None,
        });

        let (expected_capacity, expected_compact_at, expected_compaction_pct) = match kind {
            "claude" | "antigravity" | "grok" | "pi" => (Some(1_000_000), Some(200_000), Some(80)),
            "codex" => (Some(1_200_000), Some(200_000), Some(80)),
            "opencode" => (Some(1_048_576), Some(850_000), Some(18)),
            _ => (Some(1_000_000), None, Some(16)),
        };

        let compaction = row.context_meter(ContextMeterScale::Compaction);
        assert_eq!(
            (
                compaction.window,
                compaction.capacity,
                compaction.compact_at,
                compaction.percent
            ),
            (
                Some(1_000_000),
                expected_capacity,
                expected_compact_at,
                expected_compaction_pct
            ),
            "{kind} compaction scale"
        );

        let window = row.context_meter(ContextMeterScale::Window);
        assert_eq!(
            (
                window.window,
                window.capacity,
                window.compact_at,
                window.percent
            ),
            (Some(1_000_000), expected_capacity, None, Some(16)),
            "{kind} window scale"
        );
    }
}

#[test]
fn card_value_states_cover_every_class_constructor_and_version_rule() {
    use crate::agents::{
        AgentSessionUsage, CardValue, LivePermissionMode, SessionEndReason, ValueState,
    };

    let now = row_time();
    let all_classes = [
        CardValue::ContextGauge,
        CardValue::ContextTokens,
        CardValue::Model,
        CardValue::Effort,
        CardValue::ContextWindow,
        CardValue::Cost,
        CardValue::Description,
        CardValue::CacheGuidance,
        CardValue::QueuedQuestion,
        CardValue::CurrentTool,
        CardValue::PermissionTool,
        CardValue::PlanBody,
        CardValue::LivePermissionMode,
        CardValue::SessionEndReason,
        CardValue::RequestRetry,
    ];
    let bare_row = |kind: &str| SidebarRow {
        id: format!("agent:{kind}"),
        name: kind.to_owned(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(Arc::new(AgentCard::default())),
    };

    assert_eq!(
        all_classes.map(|class| bare_row("amp").value_state(class, now)),
        [
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Unsupported,
        ],
        "absent amp"
    );

    assert_eq!(
        all_classes.map(|class| bare_row("qoder").value_state(class, now)),
        [
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Pending,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Unsupported,
        ],
        "absent qoder"
    );

    for kind in ["minimax", "muse"] {
        let row = bare_row(kind);
        let actual = all_classes.map(|class| row.value_state(class, now));
        assert_eq!(
            actual,
            [
                ValueState::Unsupported,
                ValueState::Unsupported,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Unsupported,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Unsupported,
                ValueState::Unsupported,
                ValueState::Unsupported,
                ValueState::Unsupported,
            ],
            "absent {kind}"
        );
    }

    assert_eq!(
        all_classes.map(|class| bare_row("claude").value_state(class, now)),
        [
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Unsupported,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Pending,
            ValueState::Unsupported,
        ],
        "absent claude"
    );

    for kind in ["grok", "antigravity"] {
        assert_eq!(
            bare_row(kind).value_state(CardValue::LivePermissionMode, now),
            ValueState::Pending,
            "absent {kind}"
        );
    }

    for (kind, expected) in [
        ("grok", ValueState::Pending),
        ("antigravity", ValueState::Unsupported),
        ("pi", ValueState::Pending),
        ("opencode", ValueState::Pending),
    ] {
        assert_eq!(
            bare_row(kind).value_state(CardValue::SessionEndReason, now),
            expected,
            "absent {kind}"
        );
    }

    for (kind, expected) in [
        ("pi", ValueState::Unsupported),
        ("opencode", ValueState::Pending),
    ] {
        assert_eq!(
            bare_row(kind).value_state(CardValue::RequestRetry, now),
            expected,
            "absent {kind}"
        );
    }

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    for kind in ["codex", "minimalbot"] {
        let row = bare_row(kind);
        assert_eq!(
            all_classes.map(|class| row.value_state(class, now)),
            std::array::from_fn(|idx| {
                if matches!(
                    all_classes[idx],
                    CardValue::LivePermissionMode
                        | CardValue::SessionEndReason
                        | CardValue::RequestRetry
                ) {
                    ValueState::Unsupported
                } else {
                    ValueState::Pending
                }
            }),
            "absent {kind}"
        );
    }
    assert_eq!(
        all_classes.map(|class| bare_row("unknown-agent").value_state(class, now)),
        [ValueState::Pending; 15],
        "absent unknown-agent"
    );

    let mut reported_amp = bare_row("amp");
    {
        let card = reported_amp.as_agent_mut().unwrap();
        card.status = AgentStatus::Running;
        card.model = Some("opus".to_owned());
        card.effort = Some("high".to_owned());
        card.task = Some("ship fix".to_owned());
        card.delegated_cost_usd = Some(0.25);
        card.cache = Some(CacheClock {
            ceiling_secs: 3_600,
            last_request_at: Some(now),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: true,
            assumed: false,
        });
        card.usage = AgentUsageSummary::from_tokens(40_000).with_context_window(Some(200_000));
        card.queued_asks.push(crate::agents::QueuedAsk {
            id: crate::ids::AskId::new(),
            detail: "Follow up?".to_owned(),
            native_key: "q1".to_owned(),
            since: now,
        });
        let mut mode_ctx = AgentContext::new("amp", now);
        mode_ctx.permission_mode = Some(LivePermissionMode::Plan);
        mode_ctx.request_retry = Some(crate::agents::RequestRetry {
            attempt: Some(2),
            wait_ms: Some(1_500),
        });
        card.context = Some(mode_ctx);
        card.predecessor_end_reason = Some(SessionEndReason::Cleared);
        card.current_tool = Some(crate::agent_activity::ToolUse {
            name: "Bash".to_owned(),
            target: Some("cargo test".to_owned()),
        });
    }
    assert_eq!(
        all_classes.map(|class| reported_amp.value_state(class, now)),
        [
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Unsupported,
            ValueState::Unsupported,
            ValueState::Reported,
            ValueState::Reported,
            ValueState::Reported,
        ],
        "stored running values override unsupported"
    );

    let mut waiting_amp = bare_row("amp");
    {
        let card = waiting_amp.as_agent_mut().unwrap();
        card.status = AgentStatus::Waiting;
        card.permission_tool = Some(crate::agent_activity::ToolUse {
            name: "Bash".to_owned(),
            target: Some("ls".to_owned()),
        });
    }
    assert_eq!(
        waiting_amp.value_state(CardValue::PermissionTool, now),
        ValueState::Reported,
        "stored waiting permission tool overrides unsupported"
    );

    let mut model_only = bare_row("claude");
    model_only.as_agent_mut().unwrap().model = Some("opus".to_owned());
    assert_eq!(
        (
            model_only.value_state(CardValue::Model, now),
            model_only.value_state(CardValue::Effort, now),
            model_only.value_state(CardValue::ContextWindow, now),
        ),
        (
            ValueState::Reported,
            ValueState::Pending,
            ValueState::Pending
        )
    );

    let mut empty_effort = bare_row("claude");
    empty_effort.as_agent_mut().unwrap().effort = Some(String::new());
    assert_eq!(
        empty_effort.value_state(CardValue::Effort, now),
        ValueState::Pending
    );

    let mut thinking_only = bare_row("claude");
    let mut thinking_ctx = AgentContext::new("claude", now);
    thinking_ctx.thinking_enabled = Some(true);
    thinking_only.as_agent_mut().unwrap().context = Some(thinking_ctx);
    assert_eq!(
        thinking_only.value_state(CardValue::Effort, now),
        ValueState::Reported
    );

    let mut context_effort = bare_row("codex");
    let mut effort_ctx = AgentContext::new("codex", now);
    effort_ctx.effort = Some("xhigh".to_owned());
    context_effort.as_agent_mut().unwrap().context = Some(effort_ctx);
    assert_eq!(
        context_effort.value_state(CardValue::Effort, now),
        ValueState::Reported
    );

    let mut sidecar_window = bare_row("codex");
    let mut window_ctx = AgentContext::new("codex", now);
    window_ctx.tokens = Some(AgentTokenUsage::default().with_context_window(Some(272_000)));
    sidecar_window.as_agent_mut().unwrap().context = Some(window_ctx);
    assert_eq!(
        sidecar_window.value_state(CardValue::ContextWindow, now),
        ValueState::Reported
    );

    let mut tokens_only_with_auto_compact = bare_row("amp");
    {
        let card = tokens_only_with_auto_compact.as_agent_mut().unwrap();
        card.usage = AgentUsageSummary::from_tokens(40_000);
        card.auto_compact = Some(100_000);
    }
    assert!(
        !tokens_only_with_auto_compact
            .context_meter(ContextMeterScale::Compaction)
            .has_percent()
    );
    assert!(
        !tokens_only_with_auto_compact
            .context_meter(ContextMeterScale::Window)
            .has_percent()
    );
    assert_eq!(
        tokens_only_with_auto_compact.value_state(CardValue::ContextGauge, now),
        ValueState::Unsupported
    );

    let mut compaction_with_window = bare_row("amp");
    {
        let card = compaction_with_window.as_agent_mut().unwrap();
        card.usage = AgentUsageSummary::from_tokens(50_000).with_context_window(Some(200_000));
        card.auto_compact = Some(100_000);
    }
    let compaction_meter = compaction_with_window.context_meter(ContextMeterScale::Compaction);
    assert!(compaction_meter.has_percent());
    assert_eq!(
        compaction_with_window
            .card_value_state(CardValue::ContextGauge, compaction_meter.has_percent()),
        ValueState::Reported
    );
    assert_eq!(
        compaction_with_window.value_state(CardValue::ContextGauge, now),
        ValueState::Reported
    );

    let mut measured_zero = bare_row("amp");
    measured_zero.as_agent_mut().unwrap().usage =
        AgentUsageSummary::from_tokens(0).with_context_window(Some(200_000));
    assert_eq!(
        (
            measured_zero.value_state(CardValue::ContextGauge, now),
            measured_zero.value_state(CardValue::ContextTokens, now),
        ),
        (ValueState::Reported, ValueState::Reported)
    );

    let mut pct_only = bare_row("amp");
    pct_only.as_agent_mut().unwrap().usage = AgentUsageSummary::from_percent(42);
    assert_eq!(
        (
            pct_only.value_state(CardValue::ContextGauge, now),
            pct_only.value_state(CardValue::ContextTokens, now),
        ),
        (ValueState::Reported, ValueState::Unsupported)
    );

    let mut session_only = bare_row("amp");
    let mut ctx = AgentContext::new("amp", now);
    ctx.tokens = Some(
        AgentTokenUsage::default().with_session_usage(Some(AgentSessionUsage {
            input_tokens: Some(1_200),
            output_tokens: Some(300),
            ..Default::default()
        })),
    );
    session_only.as_agent_mut().unwrap().context = Some(ctx);
    assert_eq!(
        (
            session_only.value_state(CardValue::ContextGauge, now),
            session_only.value_state(CardValue::ContextTokens, now),
        ),
        (ValueState::Unsupported, ValueState::Reported)
    );

    let mut assumed_cache = bare_row("claude");
    {
        let card = assumed_cache.as_agent_mut().unwrap();
        card.usage = AgentUsageSummary::from_tokens(40_000).with_context_window(Some(200_000));
        card.cache = Some(CacheClock {
            ceiling_secs: 3_600,
            last_request_at: Some(now),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: true,
        });
    }
    assert_eq!(
        assumed_cache.value_state(CardValue::CacheGuidance, now),
        ValueState::Pending
    );

    let mut unrequested_empty_cache = bare_row("claude");
    unrequested_empty_cache.as_agent_mut().unwrap().cache = Some(CacheClock {
        ceiling_secs: 300,
        last_request_at: None,
        warm_until: None,
        rewarm_cost_usd: None,
        recorded: false,
        assumed: false,
    });
    assert_eq!(
        unrequested_empty_cache.value_state(CardValue::CacheGuidance, now),
        ValueState::Pending
    );

    let mut compacted_cache = bare_row("claude");
    {
        let card = compacted_cache.as_agent_mut().unwrap();
        card.usage = AgentUsageSummary::from_tokens(40_000).with_context_window(Some(200_000));
        card.compacted_since_prompt = true;
        card.cache = Some(CacheClock {
            ceiling_secs: 300,
            last_request_at: Some(now),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: true,
            assumed: false,
        });
    }
    assert_eq!(
        compacted_cache.value_state(CardValue::CacheGuidance, now),
        ValueState::Pending
    );

    let mut empty_meter_cache = bare_row("claude");
    empty_meter_cache.as_agent_mut().unwrap().cache = Some(CacheClock {
        ceiling_secs: 300,
        last_request_at: Some(now),
        warm_until: None,
        rewarm_cost_usd: None,
        recorded: true,
        assumed: false,
    });
    assert_eq!(
        empty_meter_cache.value_state(CardValue::CacheGuidance, now),
        ValueState::Pending
    );

    let mut ask_only = bare_row("claude");
    {
        let card = ask_only.as_agent_mut().unwrap();
        card.status = AgentStatus::Waiting;
        card.ask_detail = Some("Approve edit?".to_owned());
    }
    assert_eq!(
        ask_only.value_state(CardValue::Description, now),
        ValueState::Reported
    );

    let queued_ask = || crate::agents::QueuedAsk {
        id: crate::ids::AskId::new(),
        detail: "Ship this next?".to_owned(),
        native_key: "q-next".to_owned(),
        since: now,
    };
    for (kind, status, expected) in [
        ("codex", AgentStatus::Idle, ValueState::Pending),
        ("codex", AgentStatus::Running, ValueState::Reported),
        ("codex", AgentStatus::Waiting, ValueState::Reported),
        ("claude", AgentStatus::Idle, ValueState::Unsupported),
        ("claude", AgentStatus::Running, ValueState::Reported),
        ("claude", AgentStatus::Waiting, ValueState::Reported),
    ] {
        let mut queued = bare_row(kind);
        let card = queued.as_agent_mut().unwrap();
        card.status = status;
        card.queued_asks.push(queued_ask());
        assert_eq!(
            queued.value_state(CardValue::QueuedQuestion, now),
            expected,
            "queued question {kind} {status:?}"
        );
    }

    for kind in ["amp", "claude"] {
        let baseline = bare_row(kind);
        let expected = all_classes.map(|class| baseline.value_state(class, now));
        for version in [None, Some("0.0.1"), Some("99.99.99"), Some("unparseable")] {
            let mut row = bare_row(kind);
            let mut ctx = AgentContext::new(kind, now);
            ctx.agent_version = version.map(str::to_owned);
            row.as_agent_mut().unwrap().context = Some(ctx);
            assert_eq!(
                all_classes.map(|class| row.value_state(class, now)),
                expected,
                "{kind} version={version:?}"
            );
        }
    }

    let workspace = crate::WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let pane = |raw: &str, kind: &str| PaneRef {
        pane_id: PaneId::from_parts(crate::ids::MuxName::Tmux, raw),
        session_name: "rimz-test".to_owned(),
        view_id: Some("@0".to_owned()),
        view_kind: Some(crate::ids::ViewKind::Window),
        view_name: None,
        title: None,
        is_floating: false,
        command: Some(kind.to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some("/repo/main".to_owned()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: Some(crate::ids::AgentKind::new_unchecked(kind)),
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    };
    let mut bound_amp = AgentState::stub("amp", "amp-1", AgentStatus::Running);
    bound_amp.pane = Some(pane("%1", "amp"));
    bound_amp.worktree_path = Some("/repo/main".to_owned());
    let mut snap = crate::store::snapshot::SidebarSnapshot::build_with_carryover(
        workspace,
        Vec::new(),
        vec![bound_amp],
        now,
    );
    snap.wired_kinds = vec!["amp".to_owned(), "claude".to_owned()];
    let snap = snap.with_live_panes(vec![
        pane("%1", "amp"),
        pane("%2", "amp"),
        pane("%3", "claude"),
    ]);
    let rows: Vec<&SidebarRow> = snap.rows().filter(|row| row.is_agent()).collect();
    assert_eq!(rows.len(), 3);
    for row in rows {
        let expected_ctx = if row.name == "amp" {
            ValueState::Unsupported
        } else {
            ValueState::Pending
        };
        assert_eq!(
            (
                row.value_state(CardValue::ContextGauge, now),
                row.value_state(CardValue::ContextTokens, now),
            ),
            (expected_ctx, expected_ctx),
            "projected row {}",
            row.id
        );
    }

    let mut process = bare_row("cargo");
    process.card = RowCard::Process(ProcessCard::default());
    assert_eq!(
        all_classes.map(|class| process.value_state(class, now)),
        [ValueState::Unsupported; 15]
    );
}

#[test]
fn card_current_tool_reports_only_while_running_own_turn_and_round_trips() {
    use crate::agent_activity::ToolUse;
    use crate::agents::{CardValue, ValueState};

    let now = row_time();
    let sample_tool = || ToolUse {
        name: "Read".to_owned(),
        target: Some("src/main.rs".to_owned()),
    };
    let make_row = |kind: &str, status: AgentStatus, tool: Option<ToolUse>| SidebarRow {
        id: format!("agent:{kind}"),
        name: kind.to_owned(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(Arc::new(AgentCard {
            status,
            current_tool: tool,
            ..AgentCard::default()
        })),
    };

    for kind in [
        "amp",
        "copilot",
        "opencode",
        "antigravity",
        "droid",
        "kiro",
        "qwen",
        "grok",
        "hermes",
        "qoder",
        "omp",
    ] {
        let row = make_row(kind, AgentStatus::Running, None);
        assert_eq!(
            row.value_state(CardValue::CurrentTool, now),
            ValueState::Unsupported,
            "{kind} absent current_tool"
        );
    }
    for kind in [
        "claude", "codex", "kimi", "pi", "muse", "minimax", "deepseek",
    ] {
        let absent = make_row(kind, AgentStatus::Running, None);
        assert_eq!(
            absent.value_state(CardValue::CurrentTool, now),
            ValueState::Pending,
            "{kind} absent current_tool"
        );
        let running = make_row(kind, AgentStatus::Running, Some(sample_tool()));
        assert_eq!(
            running.value_state(CardValue::CurrentTool, now),
            ValueState::Reported,
            "{kind} running current_tool"
        );
        assert_eq!(
            running.as_agent().unwrap().current_tool(),
            Some(&sample_tool())
        );
    }

    for status in [
        AgentStatus::Waiting,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let row = make_row("claude", status, Some(sample_tool()));
        assert_eq!(row.as_agent().unwrap().current_tool(), None, "{status:?}");
        assert_eq!(
            row.value_state(CardValue::CurrentTool, now),
            ValueState::Pending,
            "{status:?}"
        );
    }

    let mut stalled = make_row("claude", AgentStatus::Running, Some(sample_tool()));
    stalled.as_agent_mut().unwrap().stalled = true;
    assert_eq!(stalled.as_agent().unwrap().current_tool(), None);

    let mut compacting = make_row("claude", AgentStatus::Running, Some(sample_tool()));
    compacting.as_agent_mut().unwrap().compacting = true;
    assert_eq!(compacting.as_agent().unwrap().current_tool(), None);

    let mut parked = make_row("claude", AgentStatus::Running, Some(sample_tool()));
    parked.as_agent_mut().unwrap().phase = TurnPhase::Parked;
    assert_eq!(parked.as_agent().unwrap().current_tool(), None);

    let mut delegated = make_row("claude", AgentStatus::Running, Some(sample_tool()));
    delegated.as_agent_mut().unwrap().delegated_wait = Some(crate::agents::DelegatedWait {
        child_id: "child-1".to_owned(),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        handle: "@worker".to_owned(),
        pane: None,
        start: crate::agents::DelegatedWaitStart::default(),
        detail: None,
        own_turn_running: true,
    });
    assert_eq!(delegated.as_agent().unwrap().current_tool(), None);

    let name_only = make_row(
        "claude",
        AgentStatus::Running,
        Some(ToolUse {
            name: "Bash".to_owned(),
            target: None,
        }),
    );
    assert_eq!(
        name_only.value_state(CardValue::CurrentTool, now),
        ValueState::Reported
    );

    let bare_json = serde_json::to_value(AgentCard::default()).unwrap();
    assert!(bare_json.get("current_tool").is_none());
    let mut running_agent = AgentState::stub("claude", "sess-tool", AgentStatus::Running);
    running_agent.current_tool = Some(sample_tool());
    let card = AgentCard::from_agent(&running_agent, now);
    let encoded = serde_json::to_value(&card).unwrap();
    assert_eq!(
        encoded["current_tool"],
        serde_json::json!({ "name": "Read", "target": "src/main.rs" })
    );
    assert_eq!(serde_json::from_value::<AgentCard>(encoded).unwrap(), card);
}

#[test]
fn card_permission_tool_gates_auto_review_and_round_trips() {
    use crate::agent_activity::ToolUse;
    use crate::agents::{AskKind, CardValue, OpenAsk, PermissionMode, ValueState};

    let now = row_time();
    let sample_tool = || ToolUse {
        name: "Bash".to_owned(),
        target: Some("cargo test".to_owned()),
    };
    let make_row = |kind: &str, status: AgentStatus, tool: Option<ToolUse>| SidebarRow {
        id: format!("agent:{kind}"),
        name: kind.to_owned(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(Arc::new(AgentCard {
            status,
            permission_tool: tool,
            ..AgentCard::default()
        })),
    };

    for kind in [
        "amp",
        "antigravity",
        "droid",
        "grok",
        "hermes",
        "kiro",
        "pi",
    ] {
        let row = make_row(kind, AgentStatus::Waiting, None);
        assert_eq!(
            row.value_state(CardValue::PermissionTool, now),
            ValueState::Unsupported,
            "{kind} absent permission_tool"
        );
    }
    for kind in [
        "claude", "codex", "copilot", "deepseek", "kimi", "minimax", "muse", "omp", "opencode",
        "qoder", "qwen",
    ] {
        let absent = make_row(kind, AgentStatus::Waiting, None);
        assert_eq!(
            absent.value_state(CardValue::PermissionTool, now),
            ValueState::Pending,
            "{kind} absent permission_tool"
        );
        let waiting = make_row(kind, AgentStatus::Waiting, Some(sample_tool()));
        assert_eq!(
            waiting.value_state(CardValue::PermissionTool, now),
            ValueState::Reported,
            "{kind} waiting permission_tool"
        );
        assert_eq!(
            waiting.value_state(CardValue::Description, now),
            ValueState::Reported,
            "{kind} permission_tool satisfies Description even without ask_detail"
        );
        assert_eq!(
            waiting.as_agent().unwrap().permission_tool(),
            Some(&sample_tool())
        );
    }

    for status in [
        AgentStatus::Running,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let row = make_row("claude", status, Some(sample_tool()));
        assert_eq!(
            row.as_agent().unwrap().permission_tool(),
            None,
            "{status:?}"
        );
        assert_eq!(
            row.value_state(CardValue::PermissionTool, now),
            ValueState::Pending,
            "{status:?}"
        );
    }

    let mut delegated = make_row("claude", AgentStatus::Waiting, Some(sample_tool()));
    delegated.as_agent_mut().unwrap().delegated_wait = Some(crate::agents::DelegatedWait {
        child_id: "child-1".to_owned(),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        handle: "@worker".to_owned(),
        pane: None,
        start: crate::agents::DelegatedWaitStart::default(),
        detail: None,
        own_turn_running: false,
    });
    assert_eq!(delegated.as_agent().unwrap().permission_tool(), None);

    let bare_json = serde_json::to_value(AgentCard::default()).unwrap();
    assert!(bare_json.get("permission_tool").is_none());

    let mut waiting_agent = AgentState::stub("claude", "sess-perm", AgentStatus::Waiting);
    waiting_agent.waiting_since = Some(now);
    waiting_agent.open_ask = Some(OpenAsk {
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: AskKind::Permission,
        detail: Some("Bash: cargo test".to_owned()),
        extra_questions: 0,
        native_key: Some("toolu_1".to_owned()),
        since: now,
        granted_mode: None,
        permission_tool: Some(sample_tool()),
        plan_excerpt: None,
    });
    let card = AgentCard::from_agent(&waiting_agent, now);
    assert_eq!(card.permission_tool(), Some(&sample_tool()));
    let encoded = serde_json::to_value(&card).unwrap();
    assert_eq!(
        encoded["permission_tool"],
        serde_json::json!({ "name": "Bash", "target": "cargo test" })
    );
    assert_eq!(serde_json::from_value::<AgentCard>(encoded).unwrap(), card);

    let mut reviewed = waiting_agent.clone();
    reviewed.kind = AgentKind::new_unchecked("codex");
    reviewed.mode = Some(PermissionMode::Auto);
    assert_eq!(
        AgentCard::from_agent(&reviewed, now).permission_tool,
        None,
        "auto-reviewed permission ask must hide permission_tool during review window"
    );
    assert_eq!(
        AgentCard::from_agent(
            &reviewed,
            now.checked_add(std::time::Duration::from_secs(61)).unwrap()
        )
        .permission_tool(),
        Some(&sample_tool()),
        "auto-reviewed permission ask must surface permission_tool once review window elapses"
    );

    let mut question = waiting_agent;
    question.open_ask.as_mut().unwrap().kind = AskKind::Question;
    assert_eq!(
        AgentCard::from_agent(&question, now).permission_tool,
        None,
        "non-permission ask must not surface permission_tool"
    );
}

#[test]
fn card_plan_excerpt_projects_three_states_and_round_trips() {
    use crate::agents::{AskKind, CardValue, OpenAsk, ValueState};

    let now = row_time();
    let make_row = |kind: &str, status: AgentStatus, plan: Option<&str>| SidebarRow {
        id: format!("agent:{kind}"),
        name: kind.to_owned(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(Arc::new(AgentCard {
            status,
            plan_excerpt: plan.map(str::to_owned),
            ..AgentCard::default()
        })),
    };

    for kind in [
        "amp",
        "antigravity",
        "copilot",
        "deepseek",
        "droid",
        "grok",
        "hermes",
        "kimi",
        "kiro",
        "minimax",
        "muse",
        "omp",
        "opencode",
        "pi",
        "qoder",
    ] {
        let row = make_row(kind, AgentStatus::Waiting, None);
        assert_eq!(
            row.value_state(CardValue::PlanBody, now),
            ValueState::Unsupported,
            "{kind} absent plan_excerpt"
        );
    }

    for kind in ["claude", "codex", "qwen"] {
        let absent = make_row(kind, AgentStatus::Waiting, None);
        assert_eq!(
            absent.value_state(CardValue::PlanBody, now),
            ValueState::Pending,
            "{kind} absent plan_excerpt"
        );
        let waiting = make_row(kind, AgentStatus::Waiting, Some("# Plan Step 1"));
        assert_eq!(
            waiting.value_state(CardValue::PlanBody, now),
            ValueState::Reported,
            "{kind} waiting plan_excerpt"
        );
        assert_eq!(
            waiting.value_state(CardValue::Description, now),
            ValueState::Reported,
            "{kind} plan_excerpt satisfies Description even without ask_detail"
        );
        assert_eq!(
            waiting.as_agent().unwrap().plan_excerpt(),
            Some("# Plan Step 1")
        );
    }

    for status in [
        AgentStatus::Running,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let row = make_row("claude", status, Some("# Plan Step 1"));
        assert_eq!(row.as_agent().unwrap().plan_excerpt(), None, "{status:?}");
        assert_eq!(
            row.value_state(CardValue::PlanBody, now),
            ValueState::Pending,
            "{status:?}"
        );
    }

    let mut delegated = make_row("claude", AgentStatus::Waiting, Some("# Plan Step 1"));
    delegated.as_agent_mut().unwrap().delegated_wait = Some(crate::agents::DelegatedWait {
        child_id: "child-1".to_owned(),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        handle: "@worker".to_owned(),
        pane: None,
        start: crate::agents::DelegatedWaitStart::default(),
        detail: None,
        own_turn_running: false,
    });
    assert_eq!(delegated.as_agent().unwrap().plan_excerpt(), None);

    let bare_json = serde_json::to_value(AgentCard::default()).unwrap();
    assert!(bare_json.get("plan_excerpt").is_none());

    let bounded_excerpt = "# Plan detailed step 1".to_owned();
    let mut waiting_agent = AgentState::stub("claude", "sess-plan", AgentStatus::Waiting);
    waiting_agent.waiting_since = Some(now);
    waiting_agent.open_ask = Some(OpenAsk {
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: AskKind::PlanApproval,
        detail: Some("Requesting plan approval:".to_owned()),
        extra_questions: 0,
        native_key: Some("toolu_plan".to_owned()),
        since: now,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: Some(bounded_excerpt.clone()),
    });
    let card = AgentCard::from_agent(&waiting_agent, now);
    let excerpt = card.plan_excerpt().expect("projected plan excerpt");
    assert_eq!(excerpt, bounded_excerpt);
    let encoded = serde_json::to_value(&card).unwrap();
    assert_eq!(encoded["plan_excerpt"], serde_json::json!(excerpt));
    assert_eq!(serde_json::from_value::<AgentCard>(encoded).unwrap(), card);

    let mut question = waiting_agent;
    question.open_ask.as_mut().unwrap().kind = AskKind::Question;
    assert_eq!(
        AgentCard::from_agent(&question, now).plan_excerpt,
        None,
        "non-plan ask must not surface plan_excerpt"
    );
}

#[test]
fn request_retry_projects_non_error_description_only_while_running_without_error() {
    use crate::agents::RequestRetry;

    let now = row_time();
    let mut ctx = AgentContext::new("opencode", now);
    ctx.request_retry = Some(RequestRetry {
        attempt: Some(2),
        wait_ms: Some(1_691),
    });

    let mut card = AgentCard {
        status: AgentStatus::Running,
        prompt: Some("Reply with OK.".to_owned()),
        context: Some(ctx.clone()),
        ..AgentCard::default()
    };
    assert_eq!(
        card.description(now),
        CardDescription::Retrying("retrying #2 in 2s".to_owned())
    );
    assert_eq!(
        card.request_retry(),
        Some(RequestRetry {
            attempt: Some(2),
            wait_ms: Some(1_691),
        })
    );

    card.turn_error_label = Some("API Error: Overloaded".to_owned());
    assert_eq!(
        card.description(now),
        CardDescription::Error("API Error: Overloaded".to_owned())
    );
    assert_eq!(card.request_retry(), None);

    card.turn_error_label = None;
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
        AgentStatus::Waiting,
    ] {
        card.status = status;
        assert_eq!(card.request_retry(), None, "{status:?}");
        assert_eq!(
            card.description(now),
            CardDescription::Activity("Reply with OK.".to_owned()),
            "{status:?}"
        );
    }
}

#[test]
fn subagent_value_states_cover_every_class_and_kind() {
    use crate::agents::{SubAgentValue, SubagentOutcome, ValueState};

    let now = row_time();
    let all_classes = [
        SubAgentValue::Model,
        SubAgentValue::Effort,
        SubAgentValue::Tokens,
        SubAgentValue::Cost,
    ];
    let bare = |kind: &str| SidebarSubAgent {
        id: "child".to_owned(),
        kind: AgentKind::new_unchecked(kind),
        pane: None,
        prior_turn: false,
        reopenable: false,
        name: "Explore".to_owned(),
        petname: None,
        provider_native: true,
        status: AgentStatus::Running,
        outcome: None,
        stalled: false,
        compacting: false,
        phase: TurnPhase::Acting,
        turn_error_label: None,
        task: None,
        first_prompt: None,
        profile: None,
        lane: None,
        model: None,
        fast: false,
        effort: None,
        description: None,
        tokens: None,
        context_window: None,
        compaction_count: 0,
        cost_usd: None,
        elapsed_secs: None,
        started_at: None,
        finished_at: None,
        rested_at: None,
        last_activity: now,
        quiet_since: None,
        registered_at: None,
    };

    for kind in ["claude", "amp", "deepseek", "unknown-agent"] {
        let mut child = bare(kind);
        assert_eq!(
            all_classes.map(|class| child.value_state(class)),
            [ValueState::Pending; 4],
            "absent child {kind}"
        );
        let expected_absent_outcome = match kind {
            "claude" | "amp" => ValueState::Unsupported,
            _ => ValueState::Pending,
        };
        assert_eq!(
            child.value_state(SubAgentValue::Outcome),
            expected_absent_outcome,
            "absent outcome child {kind}"
        );
        child.effort = Some(String::new());
        assert_eq!(
            child.value_state(SubAgentValue::Effort),
            ValueState::Pending,
            "empty effort child {kind}"
        );
        child.model = Some("claude-opus-4-8".to_owned());
        child.effort = Some("high".to_owned());
        child.tokens = Some(SubAgentTokens::Window(12_000));
        child.cost_usd = Some(0.12);
        child.outcome = Some(SubagentOutcome::Cancelled);
        assert_eq!(
            all_classes.map(|class| child.value_state(class)),
            [ValueState::Reported; 4],
            "reported window child {kind}"
        );
        assert_eq!(
            child.value_state(SubAgentValue::Outcome),
            ValueState::Reported,
            "reported outcome child {kind}"
        );
        child.tokens = Some(SubAgentTokens::Total(24_000));
        assert_eq!(
            child.value_state(SubAgentValue::Tokens),
            ValueState::Reported,
            "reported total child {kind}"
        );
    }
}

#[test]
fn agent_card_projects_yolo_from_launch_mode_and_transport_mode() {
    use crate::agents::{LivePermissionMode, PermissionMode};

    let now = row_time();
    let default_json = serde_json::to_value(AgentCard::default()).unwrap();
    assert!(default_json.get("yolo").is_none());

    let project = |kind: &str, mode: Option<PermissionMode>, live: Option<LivePermissionMode>| {
        let mut agent = AgentState::stub(kind, "sess-yolo", AgentStatus::Running);
        agent.mode = mode;
        if let Some(live_mode) = live {
            let mut ctx = AgentContext::new(kind, now);
            ctx.permission_mode = Some(live_mode);
            agent.context = Some(ctx);
        }
        AgentCard::from_agent(&agent, now)
    };

    for (kind, mode, live, expected) in [
        ("claude", Some(PermissionMode::Yolo), None, true),
        (
            "claude",
            Some(PermissionMode::Yolo),
            Some(LivePermissionMode::Plan),
            true,
        ),
        (
            "claude",
            Some(PermissionMode::Auto),
            Some(LivePermissionMode::Yolo),
            false,
        ),
        ("claude", Some(PermissionMode::AutoApprove), None, false),
        ("claude", Some(PermissionMode::Ask), None, false),
        ("claude", Some(PermissionMode::Plan), None, false),
        ("claude", None, Some(LivePermissionMode::Yolo), false),
        ("grok", Some(PermissionMode::AutoApprove), None, false),
        (
            "antigravity",
            Some(PermissionMode::AutoApprove),
            None,
            false,
        ),
        ("codex", Some(PermissionMode::AutoApprove), None, false),
        ("codex", Some(PermissionMode::Yolo), None, true),
        ("codex", Some(PermissionMode::Auto), None, false),
        ("opencode", Some(PermissionMode::AutoApprove), None, true),
        ("opencode", Some(PermissionMode::Yolo), None, true),
        ("opencode", Some(PermissionMode::Auto), None, false),
        ("pi", Some(PermissionMode::AutoApprove), None, true),
        ("pi", Some(PermissionMode::Yolo), None, true),
    ] {
        let card = project(kind, mode, live);
        assert_eq!(
            card.yolo, expected,
            "kind={kind}, mode={mode:?}, live={live:?}"
        );
    }

    let yolo_card = project("opencode", Some(PermissionMode::AutoApprove), None);
    let encoded = serde_json::to_value(&yolo_card).unwrap();
    assert_eq!(encoded["yolo"], serde_json::json!(true));
    assert_eq!(
        serde_json::from_value::<AgentCard>(encoded).unwrap(),
        yolo_card
    );

    let yolo_plugin = r#"protocol = 1
kind = "yolobot"
display-name = "Yolobot"
process-names = ["yolobot"]
emits = ["session_start"]
setup-doc = "README.md"
[launch]
bin = "yolobot"
[launch.permission-args]
yolo = ["--yolo"]
"#;
    let plain_plugin = r#"protocol = 1
kind = "plainbot"
display-name = "Plainbot"
process-names = ["plainbot"]
emits = ["session_start"]
setup-doc = "README.md"
[launch]
bin = "plainbot"
"#;
    let _plugins = crate::agents::registry::overlay_test_plugins(&[
        ("yolobot", yolo_plugin),
        ("plainbot", plain_plugin),
    ]);
    assert!(project("yolobot", Some(PermissionMode::Yolo), None).yolo);
    assert!(project("yolobot", Some(PermissionMode::AutoApprove), None).yolo);
    assert!(!project("yolobot", Some(PermissionMode::Auto), None).yolo);
    assert!(!project("yolobot", None, None).yolo);
    assert!(project("plainbot", Some(PermissionMode::Yolo), None).yolo);
    assert!(!project("plainbot", Some(PermissionMode::AutoApprove), None).yolo);
}
