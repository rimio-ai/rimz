use super::*;
use crate::agents::context::reading::{ContextFill, RetiredReading};
use crate::agents::{ParkDemotion, TurnSettle};

#[test]
fn profile_scope_wire_is_optional_and_preserves_the_launch_doorway() {
    let launch = crate::agents::LaunchParams::default();
    let row = crate::testkit::agent_state("codex", "fork", Timestamp::UNIX_EPOCH);
    let mut values = [
        serde_json::to_value(launch).unwrap(),
        serde_json::to_value(row).unwrap(),
    ];
    assert!(
        values
            .iter()
            .all(|value| value.get("profile_scope").is_none())
    );
    for value in &mut values {
        value["profile_scope"] = serde_json::json!("subagents");
    }
    let launch: crate::agents::LaunchParams = serde_json::from_value(values[0].clone()).unwrap();
    let row: AgentState = serde_json::from_value(values[1].clone()).unwrap();
    assert_eq!(
        [
            serde_json::to_value(launch).unwrap()["profile_scope"].clone(),
            serde_json::to_value(row).unwrap()["profile_scope"].clone(),
        ],
        [
            serde_json::json!("subagents"),
            serde_json::json!("subagents")
        ]
    );
}

#[test]
fn fast_mode_prefers_live_reading_then_launch_then_standard() {
    for (live, launch, expected) in [
        (Some(true), Some(false), true),
        (Some(false), Some(true), false),
        (None, Some(true), true),
        (None, None, false),
    ] {
        let mut agent = test_agent(AgentStatus::Idle, 1_000);
        agent.context = Some(AgentContext {
            fast: live,
            ..Default::default()
        });
        agent.record = launch.map(|fast| {
            Box::new(crate::agents::LaunchRecord {
                fast: Some(fast),
                ..Default::default()
            })
        });
        assert_eq!(
            agent.fast_mode(),
            expected,
            "live={live:?}, launch={launch:?}"
        );
    }
}

#[test]
fn silent_child_includes_a_prompted_launch_that_never_started() {
    let mut child = test_agent(AgentStatus::Idle, 1_000);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    child.prompt = Some("gate the release".to_owned());
    child.turn_started_at = Some(child.last_activity);
    let now = Timestamp::from_second(2_800).unwrap();
    let demotion = ParkDemotion::default();
    assert_eq!(child.silent_child_for(&[], &demotion, now, 1_801, 60), None);
    assert_eq!(
        child.silent_child_for(&[], &demotion, now, 1_800, 60),
        Some(ChildSilence::Stalled(1_800, ChildStall::NeverStarted))
    );
}

#[test]
fn silent_child_excludes_rested_unprompted_and_nonworking_children() {
    let mut child = test_agent(AgentStatus::Idle, 1_000);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    child.prompt = Some("gate the release".to_owned());
    let now = Timestamp::from_second(2_800).unwrap();
    let demotion = ParkDemotion::default();
    for change in 0..10 {
        let mut child = child.clone();
        match change {
            0 => child.turn_ended_at = Some(child.last_activity),
            1 => child.launch_depth = None,
            2 => child.prompt = None,
            3 => child.parent_agent_id = None,
            4 => child.ended_at = Some(child.last_activity),
            5 => child.status = AgentStatus::Waiting,
            6 => child.status = AgentStatus::Paused,
            7 => child.pending_waits.push(PendingWait {
                class: crate::agents::PendingWaitClass::Working,
                name: "wait-command".to_owned(),
                trigger: PendingWaitTrigger::Command {
                    command: "cargo test".to_owned(),
                    label: None,
                },
                armed_at: Some(child.last_activity),
            }),
            8 => {
                child.budget_park = Some(BudgetPark {
                    cap_usd: 1.0,
                    spend_usd: 1.0,
                    window: BudgetWindow::Day,
                    at: child.last_activity,
                    scope: BudgetScope::Agent,
                    account_kind: None,
                    resets_at: None,
                    reset_window: None,
                })
            }
            _ => {
                child.status = AgentStatus::Running;
                child.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));
                assert_eq!(child.effective_status(now), AgentStatus::Idle);
            }
        }
        assert_eq!(
            child.silent_child_for(&[], &demotion, now, 1_800, 60),
            None,
            "condition {change}"
        );
    }
    child.status = AgentStatus::Running;
    assert_eq!(
        child.silent_child_for(&[], &demotion, now, 1_800, 60),
        Some(ChildSilence::Stalled(1_800, ChildStall::MidTurn))
    );
    child.context = Some(context_error(TurnErrorClass::Failed, 1_010));
    assert_eq!(child.silent_child_for(&[], &demotion, now, 1_800, 60), None);
}

#[test]
fn answers_to_session_current_and_prior_launch_ids() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    agent.launch_id = Some("current".into());
    agent.prior_launch_ids = vec!["oldest".into(), "previous".into()];
    let ids = [
        &agent.agent_id,
        &"current".into(),
        &"oldest".into(),
        &"previous".into(),
    ];
    assert_eq!(agent.identity_ids().collect::<Vec<_>>(), ids);
    for id in ids {
        assert!(agent.answers_to(id), "{id}");
    }
    assert!(!agent.answers_to(&"unrelated".into()));
}

#[test]
fn launch_rebinding_keeps_order_without_duplicates_or_the_current_id() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    for id in ["oldest", "previous", "current", "current", "oldest"] {
        agent.set_launch_id(id.into());
    }
    assert_eq!(agent.launch_id.as_deref(), Some("oldest"));
    assert_eq!(
        agent.prior_launch_ids,
        vec![AgentSessionId::from("previous"), "current".into()]
    );
}

#[test]
fn prior_launch_ids_decode_legacy_rows_and_skip_empty_lists() {
    let agent = test_agent(AgentStatus::Idle, 1_000);
    let wire = serde_json::to_value(&agent).unwrap();
    assert!(wire.get("prior_launch_ids").is_none());
    let mut decoded: AgentState = serde_json::from_value(wire).unwrap();
    assert!(decoded.prior_launch_ids.is_empty());
    decoded.set_launch_id("old".into());
    decoded.set_launch_id("new".into());
    let wire = serde_json::to_value(&decoded).unwrap();
    assert_eq!(wire["prior_launch_ids"], serde_json::json!(["old"]));
    assert_eq!(serde_json::from_value::<AgentState>(wire).unwrap(), decoded);
}

#[test]
fn live_prompt_observations_store_bounded_labels() {
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    let prompt = format!("  ship\u{0007}\n\t{}", "🦀".repeat(3_000));
    let expected = format!("ship {}", "🦀".repeat(155));
    agent.observe_prompt(&prompt, false);
    assert_eq!(agent.prompt.as_deref(), Some(expected.as_str()));
    assert_eq!(agent.first_prompt.as_deref(), Some(expected.as_str()));
    agent.observe_prompt(" \r\n\t\u{0007}", false);
    assert!(agent.prompt.is_none());
    assert_eq!(agent.first_prompt.as_deref(), Some(expected.as_str()));
}

#[test]
fn row_text_keeps_bounded_labels_and_only_live_pane_argv() {
    for (text, expected) in [
        (
            "first\n  second\tline".to_owned(),
            Some("first second line".to_owned()),
        ),
        ("é🦊".repeat(200), Some("é🦊".repeat(80))),
        (format!("{} b", "a".repeat(159)), Some("a".repeat(159))),
        (" \n\t\u{0007}".to_owned(), None),
        ("ship\u{0007}\n now".to_owned(), Some("ship now".to_owned())),
        (
            "<system-reminder>\ncontrol</system-reminder>".to_owned(),
            Some("<system-reminder> control</system-reminder>".to_owned()),
        ),
    ] {
        let mut agent = test_agent(AgentStatus::Idle, 1_000);
        agent.first_prompt = Some(text.clone());
        agent.prompt = Some(text);
        agent.task = Some("task stays".to_owned());
        let mut pane = crate::pane::PaneRef::from_id("tmux:%7".parse().unwrap());
        pane.spawn_command = Some("spawn argv".to_owned());
        pane.foreground_cmdline = Some("foreground argv".to_owned());
        agent.pane = Some(pane);
        let live = agent.clone();
        agent.normalize_prompt_labels();
        agent.trim_ended_text();
        assert_eq!(agent.first_prompt, expected);
        assert_eq!(agent.prompt, expected);
        assert_eq!(agent.pane, live.pane);

        agent.ended_at = Some(agent.last_seen);
        agent.normalize_prompt_labels();
        agent.trim_ended_text();
        assert_eq!(agent.first_prompt, expected);
        assert_eq!(agent.prompt, expected);
        let mut expected_pane = live.pane.unwrap();
        expected_pane.spawn_command = None;
        expected_pane.foreground_cmdline = None;
        assert_eq!(agent.pane, Some(expected_pane));
        assert_eq!(agent.task.as_deref(), Some("task stays"));
        let once = agent.clone();
        agent.normalize_prompt_labels();
        agent.trim_ended_text();
        assert_eq!(agent, once, "ended labels are idempotent");
    }
}

#[test]
fn ended_labels_preserve_short_session_name_prefix_decisions() {
    for text in ["short\n prompt", "ship\u{0007}\t now", "é🦊", " \n\t"] {
        let mut agent = test_agent(AgentStatus::Idle, 1_000);
        agent.first_prompt = Some(text.to_owned());
        agent.ended_at = Some(agent.last_seen);
        agent.normalize_prompt_labels();
        agent.trim_ended_text();
        assert_eq!(agent.first_prompt, single_line_description(text));
        for name in ["short", "short prompt", "ship now", "é", "different", ""] {
            assert_eq!(
                session_name_is_prompt_prefix(name, Some(text)),
                session_name_is_prompt_prefix(name, agent.first_prompt.as_deref()),
                "name={name:?}, prompt={text:?}"
            );
        }
    }
}

#[test]
fn hibernation_preserves_real_status_and_armed_waits() {
    let now = Timestamp::from_second(2_000).unwrap();
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Running,
    ] {
        let mut agent = test_agent(status, 1_000);
        agent.hibernation = Some(Hibernation {
            since: Timestamp::from_second(1_200).unwrap(),
            reclaimed_bytes: 200,
            wake_error: None,
            next_wake_at: None,
        });
        assert_eq!(agent.effective_status(now), status);
        agent.pending_waits.push(PendingWait {
            class: crate::agents::PendingWaitClass::Working,
            name: "watch".into(),
            trigger: PendingWaitTrigger::Command {
                command: "true".into(),
                label: None,
            },
            armed_at: None,
        });
        let mut wire = serde_json::to_value(&agent).unwrap();
        wire["hibernation"] = serde_json::json!({
            "since": "1970-01-01T00:20:00Z", "reclaimed_bytes": 200
        });
        let projected: AgentState = serde_json::from_value(wire).unwrap();
        let expected = if status == AgentStatus::Running {
            "running"
        } else {
            "sleeping"
        };
        assert_eq!(projected.effective_status(now).as_str(), expected);
        assert!(!projected.effective_status(now).is_attention());
    }
}

#[test]
fn hibernation_is_not_a_wire_status() {
    let decoded = serde_json::from_str::<AgentStatus>("\"hibernating\"");
    assert!(
        decoded.is_err(),
        "hibernation is metadata, not a wire state"
    );
}

#[test]
fn observe_prompt_sets_first_label_once_and_skips_control_text() {
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    let initial = agent.clone();
    for prompt in [
        "",
        "<system-reminder>control</system-reminder>",
        "<task-notification>control</task-notification>",
    ] {
        agent.observe_prompt(prompt, false);
        assert_eq!(
            agent.prompt.as_deref(),
            (!prompt.is_empty()).then_some(prompt)
        );
        assert_eq!(agent.first_prompt, None);
    }
    agent.observe_prompt("first usable prompt", false);
    agent.observe_prompt("", false);
    assert!(agent.prompt.is_none());
    assert_eq!(agent.first_prompt.as_deref(), Some("first usable prompt"));
    for n in 0..20 {
        agent.observe_prompt(&format!("prompt {n}"), false);
    }
    assert_eq!(agent.prompt.as_deref(), Some("prompt 19"));
    assert_eq!(agent.first_prompt.as_deref(), Some("first usable prompt"));
    agent.prompt = initial.prompt.clone();
    agent.first_prompt = initial.first_prompt.clone();
    assert_eq!(agent, initial);
}

#[test]
fn actionable_asks_put_the_blocking_prompt_before_queued_questions() {
    let mut agent = test_agent(AgentStatus::Waiting, 1_000);
    agent.waiting_since = Some(agent.last_activity);
    let first = AskId::new();
    let blocking = AskId::new();
    agent.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: blocking.clone(),
        kind: AskKind::Permission,
        detail: None,
        native_key: None,
        since: agent.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    agent.queued_asks.push(QueuedAsk {
        id: first.clone(),
        detail: "Question?".to_owned(),
        native_key: "question".to_owned(),
        since: agent.last_activity,
    });
    let asks = agent.actionable_asks().collect::<Vec<_>>();
    assert_eq!(
        asks.iter().map(|(ask, _)| &ask.id).collect::<Vec<_>>(),
        vec![&blocking, &first]
    );
    assert_eq!(asks[0].1, AskDelivery::Blocking);
    assert_eq!(asks[1].1, AskDelivery::Async);
    agent.status = AgentStatus::Running;
    assert_eq!(agent.actionable_asks().count(), 1);
    assert!(!agent.is_awaiting_input());
}

#[test]
fn last_request_anchor_uses_tools_and_clamps_context_resets() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    let ts = |seconds| Timestamp::from_second(seconds).unwrap();
    for (start, tool, end, expected) in [
        (Some(100), Some(200), Some(300), Some(200)),
        (Some(100), None, Some(300), Some(100)),
        (Some(100), Some(50), Some(300), Some(100)),
        (Some(400), Some(200), Some(300), Some(300)),
        (Some(400), Some(200), Some(400), Some(400)),
        (None, Some(200), Some(300), Some(200)),
        (None, None, Some(300), None),
        (Some(100), Some(200), None, None),
    ] {
        agent.turn_started_at = start.map(ts);
        agent.last_tool_at = tool.map(ts);
        agent.turn_ended_at = end.map(ts);
        assert_eq!(
            agent.last_request_at(),
            expected.map(ts),
            "{start:?}/{tool:?}/{end:?}"
        );
        assert_eq!(agent.request_key(), expected.map(ts));
    }
    (
        agent.turn_started_at,
        agent.last_tool_at,
        agent.turn_ended_at,
    ) = (Some(ts(100)), Some(ts(200)), Some(ts(300)));
    for (record, ping_open, ping_close, expected, recorded, key) in [
        (None, None, None, 200, false, 200),
        (Some(210), None, None, 210, true, 200),
        (Some(200), None, None, 200, true, 200),
        (Some(150), None, None, 200, false, 200),
        (Some(3_610), Some(3_600), Some(3_640), 3_610, true, 3_640),
        (Some(210), Some(3_600), Some(3_640), 3_600, false, 3_640),
        (None, Some(3_600), Some(3_640), 3_600, false, 3_640),
        (None, Some(3_700), Some(3_640), 3_640, false, 3_640),
        (None, None, Some(3_640), 3_640, false, 3_640),
        (None, Some(150), Some(160), 200, false, 200),
    ] {
        agent.context = Some(crate::agents::AgentContext {
            recorded_request_at: record.map(ts),
            ..Default::default()
        });
        agent.ping_opened_at = ping_open.map(ts);
        agent.pinged_at = ping_close.map(ts);
        assert_eq!(
            (
                agent.last_request_at(),
                agent.last_request_recorded(),
                agent.request_key()
            ),
            (Some(ts(expected)), recorded, Some(ts(key))),
            "{record:?}/{ping_open:?}/{ping_close:?}"
        );
    }
}

#[test]
fn prior_turn_round_trips_and_a_legacy_row_has_none() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    let legacy = serde_json::to_value(&agent).unwrap();
    assert!(legacy.get("prior_turn").is_none());
    let decoded: AgentState = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.prior_turn, None);

    let started_at = Some(Timestamp::from_second(100).unwrap());
    agent.prior_turn = Some(PriorTurn {
        started_at,
        ended_at: None,
    });
    let wire = serde_json::to_value(&agent).unwrap();
    assert_eq!(
        wire["prior_turn"],
        serde_json::json!({ "started_at": started_at })
    );
    let decoded: AgentState = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.prior_turn, agent.prior_turn);
}

#[test]
fn legacy_state_defaults_to_no_observed_branches() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    agent.worktree_branch = Some("main".to_owned());
    let legacy = serde_json::to_value(&agent).unwrap();
    assert!(legacy.get("worktree_branches").is_none());
    let decoded: AgentState = serde_json::from_value(legacy).unwrap();
    assert!(decoded.worktree_branches.is_empty());

    agent.worktree_branches = BTreeSet::from(["main".to_owned(), "feat/x".to_owned()]);
    let decoded: AgentState =
        serde_json::from_value(serde_json::to_value(&agent).unwrap()).unwrap();
    assert_eq!(decoded.worktree_branches, agent.worktree_branches);
}

#[test]
fn compact_seat_follows_the_launch_stamped_team() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    assert_eq!(agent.compact_seat(), crate::config::CompactSeat::Solo);
    agent.parent_agent_id = Some(AgentSessionId::from("parent"));
    assert_eq!(agent.compact_seat(), crate::config::CompactSeat::Solo);
    agent.team = Some("forge".to_owned());
    assert_eq!(agent.compact_seat(), crate::config::CompactSeat::Team);
}

#[test]
fn seed_sets_status_phase_clocks_and_empty_enrichment() {
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let running = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("sess-running"),
        AgentStatus::Running,
        at,
    );

    assert_eq!(running.status, AgentStatus::Running);
    assert_eq!(running.phase, TurnPhase::Reasoning);
    assert_eq!(running.last_seen, at);
    assert_eq!(running.last_activity, at);
    assert_eq!(running.registered_at, Some(at));
    assert!(running.name.is_none());
    assert!(running.pane.is_none());
    assert!(running.runtime_owner.is_none());
    assert!(!running.prompt_wake_only);
    assert!(running.usage.reading().is_none());
    assert!(running.usage.context_window.is_none());
    assert!(running.context.is_none());
    assert!(running.budget_park.is_none());
    assert!(running.pending_waits.is_empty());
    assert!(running.subagent_description.is_none());
    assert!(running.open_ask.is_none());
    assert_eq!(running.compaction_count, 0);
    assert!(running.tool_calls.is_empty());
    assert!(running.tool_repeat.is_none());

    let waiting = AgentState::seed(
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("sess-waiting"),
        AgentStatus::Waiting,
        at,
    );
    assert_eq!(waiting.phase, TurnPhase::Idle);
}

#[test]
fn tool_looping_requires_running_status_and_threshold() {
    let repeat = ToolRepeat {
        digest: "digest".to_owned(),
        tool: "Bash".to_owned(),
        count: 20,
        since: Timestamp::from_second(1_700_000_000).unwrap(),
    };

    assert!(!is_tool_looping(AgentStatus::Running, None, 20));
    assert!(!is_tool_looping(
        AgentStatus::Running,
        Some(&ToolRepeat {
            count: 19,
            ..repeat.clone()
        }),
        20
    ));
    assert!(is_tool_looping(AgentStatus::Running, Some(&repeat), 20));
    assert!(!is_tool_looping(AgentStatus::Idle, Some(&repeat), 20));
    assert!(!is_tool_looping(AgentStatus::Failed, Some(&repeat), 20));
}

#[test]
fn agent_status_labels_are_stable() {
    assert_eq!(AgentStatus::Running.as_str(), "running");
    assert_eq!(AgentStatus::Waiting.as_str(), "waiting");
    assert_eq!(AgentStatus::Idle.as_str(), "idle");
    assert_eq!(AgentStatus::Success.as_str(), "success");
    assert_eq!(AgentStatus::Failed.as_str(), "failed");
    assert_eq!(AgentStatus::Paused.as_str(), "paused");
    assert_eq!(AgentStatus::Sleeping.as_str(), "sleeping");
}

#[test]
fn effective_status_projects_pending_wait_to_sleeping() {
    let now = Timestamp::from_second(2_000).unwrap();
    let wait = PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "watch".into(),
        trigger: PendingWaitTrigger::Command {
            command: "cargo test".into(),
            label: None,
        },
        armed_at: None,
    };
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Running,
        AgentStatus::Waiting,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let mut agent = test_agent(status, 1_000);
        agent.pending_waits.push(wait.clone());
        let expected = if matches!(status, AgentStatus::Idle | AgentStatus::Success) {
            AgentStatus::Sleeping
        } else {
            status
        };
        assert_eq!(agent.effective_status(now), expected, "{status:?}");
        agent.pending_waits.clear();
        assert_eq!(agent.effective_status(now), status);
    }
    let mut parked = test_agent(AgentStatus::Running, 1_000);
    parked.phase = TurnPhase::Parked;
    parked.pending_waits.push(wait);
    assert_eq!(parked.effective_status(now), AgentStatus::Sleeping);
    assert!(!parked.holds_open_turn());
    assert!(!AgentStatus::Sleeping.is_attention());
    assert!(!AgentStatus::Sleeping.is_actionable());
    assert!(!AgentStatus::Sleeping.needs_a_look());
}

#[test]
fn turn_completion_requires_a_rested_turn_without_armed_waits() {
    let now = Timestamp::from_second(2_000).unwrap();
    let started = Some(Timestamp::from_second(1_000).unwrap());
    for (status, stamp, expected) in [
        (AgentStatus::Failed, None, TurnCompletion::Failed),
        (AgentStatus::Idle, started, TurnCompletion::Completed),
        (AgentStatus::Success, started, TurnCompletion::Completed),
        (AgentStatus::Idle, None, TurnCompletion::Open),
        (AgentStatus::Success, None, TurnCompletion::Open),
        (AgentStatus::Sleeping, started, TurnCompletion::Open),
        (AgentStatus::Running, started, TurnCompletion::Open),
        (AgentStatus::Waiting, started, TurnCompletion::Open),
        (AgentStatus::Paused, started, TurnCompletion::Open),
    ] {
        assert_eq!(TurnCompletion::of(status, stamp), expected, "{status:?}");
    }

    let mut registered = test_agent(AgentStatus::Idle, 1_000);
    registered.turn_started_at = None;
    assert_eq!(
        TurnCompletion::of(registered.effective_status(now), registered.turn_started_at),
        TurnCompletion::Open
    );

    let mut sleeping = test_agent(AgentStatus::Success, 1_000);
    sleeping.turn_started_at = started;
    assert_eq!(
        TurnCompletion::of(sleeping.effective_status(now), sleeping.turn_started_at),
        TurnCompletion::Completed
    );
    sleeping.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "timer".into(),
        trigger: PendingWaitTrigger::Command {
            command: "sleep 60".into(),
            label: None,
        },
        armed_at: None,
    });
    assert_eq!(
        TurnCompletion::of(sleeping.effective_status(now), sleeping.turn_started_at),
        TurnCompletion::Open
    );
}

#[test]
fn team_wait_wire_sleeps_until_the_named_instance_reaches_done() {
    let now = Timestamp::from_second(1_000).unwrap();
    for (stage, headline) in [(Some("Review"), "stage Review"), (None, "stage unknown")] {
        let trigger: PendingWaitTrigger = serde_json::from_value(serde_json::json!({
            "kind": "team", "stage": stage,
        }))
        .expect("team wait is part of the agent wire");
        assert_eq!(trigger.kind_word(), "team");
        assert_eq!(trigger.headline(now), headline);
        assert_eq!(trigger.detail(), None);
        let wait = PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "forge#feat-x".into(),
            trigger,
            armed_at: Some(now),
        };
        assert_eq!(wait.label(now), "wakes when forge#feat-x reaches Done");
        let mut agent = test_agent(AgentStatus::Success, 1_000);
        agent.pending_waits.push(wait.clone());
        let decoded: AgentState =
            serde_json::from_value(serde_json::to_value(agent).unwrap()).unwrap();
        assert_eq!(decoded.pending_waits, vec![wait]);
        assert_eq!(decoded.effective_status(now), AgentStatus::Sleeping);
    }
}

#[test]
fn pending_wait_labels_and_wire_preserve_trigger_details() {
    let now = Timestamp::from_second(1_000).unwrap();
    let due = Timestamp::from_second(1_720).unwrap();
    for (trigger, kind, headline, detail, label) in [
        (
            serde_json::from_value(serde_json::json!({
                "kind": "subagent", "active_at": now,
            }))
            .expect("subagent wait is part of the agent wire"),
            "subagent",
            "active 0s ago",
            None,
            "wakes when calm-fox reports",
        ),
        (
            serde_json::from_value(serde_json::json!({
                "kind": "subagent", "active_at": now, "settled": "completed",
            }))
            .expect("settled subagent wait is part of the agent wire"),
            "subagent",
            "completed, report pending",
            None,
            "wakes when calm-fox reports",
        ),
        (
            PendingWaitTrigger::Timer { due, delay: None },
            "timer",
            "in 12m",
            None,
            "wakes in 12m",
        ),
        (
            PendingWaitTrigger::Timer {
                due,
                delay: Some("30m".into()),
            },
            "timer",
            "in 12m",
            None,
            "wakes in 12m",
        ),
        (
            PendingWaitTrigger::Timer {
                due: now,
                delay: Some("30m".into()),
            },
            "timer",
            "due",
            None,
            "wakes now",
        ),
        (
            PendingWaitTrigger::Command {
                command: "/usr/bin/cargo test".into(),
                label: None,
            },
            "shell",
            "cargo",
            Some("cargo test"),
            "wakes after cargo test",
        ),
        (
            PendingWaitTrigger::Command {
                command: "/usr/bin/cargo test \\\n  --workspace".into(),
                label: None,
            },
            "shell",
            "cargo",
            Some("cargo test \\ --workspace"),
            "wakes after cargo test \\ --workspace",
        ),
        (
            PendingWaitTrigger::Command {
                command: "/usr/bin/cargo test".into(),
                label: Some("run the suite".into()),
            },
            "shell",
            "run the suite",
            Some("cargo test"),
            "wakes after cargo test",
        ),
        (
            PendingWaitTrigger::Command {
                command: String::new(),
                label: None,
            },
            "shell",
            "",
            None,
            "wakes after ",
        ),
        (
            PendingWaitTrigger::Signal {
                selector: "pr.merged".into(),
            },
            "signal",
            "pr.merged",
            None,
            "wakes on pr.merged",
        ),
    ] {
        assert_eq!(trigger.kind_word(), kind);
        assert_eq!(trigger.headline(now), headline);
        assert_eq!(trigger.detail().as_deref(), detail);
        let wait = PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "calm-fox".into(),
            trigger,
            armed_at: Some(now),
        };
        assert_eq!(wait.label(now), label);
        let mut agent = test_agent(AgentStatus::Success, 1_000);
        agent.pending_waits.push(wait.clone());
        let value = serde_json::to_value(&agent).unwrap();
        let decoded: AgentState = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.pending_waits, vec![wait]);
        assert_eq!(decoded.effective_status(now), AgentStatus::Sleeping);
    }
    assert_eq!(
        serde_json::from_value::<PendingWaitTrigger>(serde_json::json!({
            "kind": "timer",
            "due": due,
        }))
        .unwrap(),
        PendingWaitTrigger::Timer { due, delay: None }
    );
    assert_eq!(
        serde_json::to_string(&AgentStatus::Sleeping).unwrap(),
        "\"sleeping\""
    );
    assert_eq!(
        serde_json::from_str::<AgentStatus>("\"sleeping\"").unwrap(),
        AgentStatus::Sleeping
    );
    let mut parked = test_agent(AgentStatus::Success, 1_000);
    parked
        .background_shells
        .push(crate::agents::BackgroundShell {
            id: "b1".into(),
            command: Some("cargo test".into()),
            description: None,
            started_at: now,
        });
    let decoded: AgentState =
        serde_json::from_value(serde_json::to_value(&parked).unwrap()).unwrap();
    assert_eq!(decoded.background_shells, parked.background_shells);
    assert_eq!(decoded.effective_status(now), AgentStatus::Success);
    let empty = serde_json::to_value(test_agent(AgentStatus::Success, 1_000)).unwrap();
    assert!(empty.get("pending_waits").is_none());
    assert!(empty.get("background_shells").is_none());
    assert!(
        serde_json::from_value::<AgentState>(empty)
            .unwrap()
            .pending_waits
            .is_empty()
    );
}

#[test]
fn logical_card_matches_exact_sessions_or_shared_stable_names() {
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let launch = AgentSessionId::from("launch_pending");
    let session = AgentSessionId::from("session-live");
    let other = AgentSessionId::from("session-other");

    let provisional = AgentCardRef::new(&claude, &launch, Some("coder"));
    assert!(provisional.matches(AgentCardRef::new(&claude, &session, Some("coder"))));
    assert!(provisional.matches(AgentCardRef::new(&claude, &launch, None)));
    assert!(!provisional.matches(AgentCardRef::new(&claude, &other, Some("reviewer"))));
    assert!(!provisional.matches(AgentCardRef::new(&codex, &session, Some("coder"))));
}

#[test]
fn launch_aware_card_follows_its_agent_across_kinds_and_refuses_a_reused_handle() {
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let agent = AgentSessionId::from("launch_agent");
    let unrelated = AgentSessionId::from("launch_unrelated");
    let old = AgentSessionId::from("session-old");
    let new = AgentSessionId::from("session-new");

    let record = AgentCardRef::new(&claude, &old, Some("coder")).with_launch(Some(&agent));
    let molted = AgentCardRef::new(&codex, &new, Some("coder")).with_launch(Some(&agent));
    let reused = AgentCardRef::new(&claude, &new, Some("coder")).with_launch(Some(&unrelated));
    assert!(record.matches(molted));
    assert!(molted.matches(record));
    assert!(!record.matches(reused));

    let legacy = AgentCardRef::new(&claude, &old, Some("coder"));
    let swapped = AgentCardRef::new(&claude, &new, Some("coder")).with_launch(Some(&agent));
    assert!(
        legacy.matches(swapped),
        "a pre-change record follows a same-kind swap"
    );
    assert!(!legacy.matches(molted), "and not a cross-kind molt");
}

#[test]
fn agent_card_ref_matches_rebound_launches_sharing_session_id() {
    let claude = AgentKind::new_unchecked("claude");
    let session = AgentSessionId::from("session-shared");
    let other_session = AgentSessionId::from("session-other");
    let launch_a = AgentSessionId::from("launch_a");
    let launch_b = AgentSessionId::from("launch_b");

    let first = AgentCardRef::new(&claude, &session, Some("coder")).with_launch(Some(&launch_a));
    let rebound = AgentCardRef::new(&claude, &session, Some("coder")).with_launch(Some(&launch_b));
    let distinct =
        AgentCardRef::new(&claude, &other_session, Some("coder")).with_launch(Some(&launch_b));

    assert!(first.matches(rebound));
    assert!(rebound.matches(first));
    assert!(!first.matches(distinct));
    assert!(!distinct.matches(first));
}

#[test]
fn compacting_marker_expires_after_delivery_window() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut agent = AgentState::stub("claude", "sess-compact", AgentStatus::Idle);
    agent.compacting_since =
        Some(now - jiff::SignedDuration::from_secs(COMPACTING_WINDOW_SECS - 1));
    assert!(agent.is_compacting(now));

    agent.compacting_since = Some(now - jiff::SignedDuration::from_secs(COMPACTING_WINDOW_SECS));
    assert!(!agent.is_compacting(now));
}

#[test]
fn compaction_marker_requires_durable_turn_starts_and_never_expires() {
    let now = Timestamp::from_second(1_000_000).unwrap();
    for (kind, guarded) in [("claude", true), ("unregistered", false)] {
        let mut agent = AgentState::stub(kind, "sess-compact", AgentStatus::Idle);
        assert!(!agent.compaction_unprompted(now));
        agent.compacted_awaiting_prompt = Some(Timestamp::from_second(1).unwrap());
        assert_eq!(agent.compaction_unprompted(now), guarded);
        agent.compacting_since = Some(now);
        assert!(agent.compaction_unprompted(now));
        agent.compacting_since = None;
        agent.compacted_awaiting_prompt = None;
        assert!(!agent.compaction_unprompted(now));
    }
}

#[test]
fn usage_summary_stays_flat_in_persisted_state_wire() {
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("sess-usage"),
        AgentStatus::Running,
        Timestamp::from_second(1_700_000_000).unwrap(),
    );
    agent.usage = AgentUsageSummary::from_reading(
        crate::agents::context::reading::ContextReading::from_call(
            crate::agents::context::reading::CallSplit::new(
                Some(20_000),
                Some(4_000),
                Some(60_000),
                Some(1_000),
            )
            .unwrap(),
            Timestamp::UNIX_EPOCH,
        )
        .with_companion_percent(42.0),
    );
    agent.usage.context_window = Some(200_000);

    let encoded = serde_json::to_value(&agent).expect("encode state");
    assert!(encoded.get("usage").is_none());
    for key in [
        "context_pct",
        "context_window",
        "total_tokens",
        "cache_read_input_tokens",
        "cache_write_input_tokens",
        "fresh_input_tokens",
        "output_tokens",
    ] {
        assert!(encoded.get(key).is_some(), "missing flat key {key}");
    }
    let decoded: AgentState = serde_json::from_value(encoded).expect("decode persisted state");
    assert_eq!(decoded.usage, agent.usage);
}

#[test]
fn tool_calls_round_trip_and_default_for_legacy_state() {
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("sess-tools"),
        AgentStatus::Running,
        Timestamp::from_second(1_700_000_000).unwrap(),
    );
    agent.tool_calls = BTreeMap::from([("Bash".to_owned(), 2), ("Read".to_owned(), 3)]);

    let encoded = serde_json::to_value(&agent).expect("encode state");
    assert_eq!(encoded["tool_calls"]["Read"], 3);
    let decoded: AgentState = serde_json::from_value(encoded).expect("decode state");
    assert_eq!(decoded.tool_calls, agent.tool_calls);

    let legacy: AgentState = serde_json::from_value(serde_json::json!({
        "agent_id": "sess-legacy",
        "kind": "claude",
        "status": "idle",
        "last_seen": "2026-07-01T00:00:00Z",
        "last_activity": "2026-07-01T00:00:00Z"
    }))
    .expect("legacy state");
    assert!(legacy.tool_calls.is_empty());
}

#[test]
fn statusline_context_window_outranks_the_lifecycle_window() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    agent.usage.context_window = Some(200_000);
    agent.context = Some(AgentContext {
        tokens: Some(
            crate::agents::AgentTokenUsage::default().with_context_window(Some(1_000_000)),
        ),
        ..AgentContext::new("claude", Timestamp::from_second(1_000).unwrap())
    });
    assert_eq!(agent.context_window(), Some(1_000_000));
}

#[test]
fn post_compaction_sidecar_estimate_feeds_thresholds_only_during_the_fold_gap() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    agent.usage.context_window = Some(200_000);
    let mut context = AgentContext::new("claude", Timestamp::UNIX_EPOCH);
    context.post_compaction_estimate = Some(crate::agents::AgentTokenUsage::from_reading(
        crate::agents::context::reading::ContextReading::post_compaction_estimate(
            crate::agents::context::reading::Occupancy::tokens(14_786),
            Timestamp::UNIX_EPOCH,
        ),
    ));
    context.tokens =
        Some(crate::agents::AgentTokenUsage::default().with_context_window(Some(1_000_000)));
    agent.compacted_unmeasured = true;
    agent.attach_context(Some(context));
    for (unmeasured, fold_total, expected_tokens, expected_pct) in [
        (true, None, Some(14_786), Some(1)),
        (true, Some(25_000), Some(25_000), Some(2)),
        (false, None, None, None),
    ] {
        agent.compacted_unmeasured = unmeasured;
        match fold_total {
            Some(tokens) => agent.usage.set_tokens(tokens),
            None => agent.usage.clear_reading(),
        }
        let fill = agent.context_fill();
        assert_eq!(fill.and_then(ContextFill::tokens), expected_tokens);
        assert_eq!(fill.and_then(ContextFill::display_percent), expected_pct);
        assert_eq!(fill.filter(|fill| fill.is_measured()), None);
        assert_eq!(
            agent.usage.reading_tokens(),
            fold_total,
            "projection never rewrites the fold"
        );
    }
}

#[test]
fn context_join_withholds_placeholder_percents_until_a_sidecar_token_reading() {
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    agent.compacted_unmeasured = true;
    for percent in [0, 3] {
        let mut context = AgentContext::new("claude", Timestamp::from_second(1_000).unwrap());
        for used in [None, Some(0)] {
            context.tokens = Some(match used {
                None => crate::agents::AgentTokenUsage::from_percent(percent)
                    .with_context_window(Some(200_000)),
                Some(tokens) => crate::agents::AgentTokenUsage::from_tokens(tokens)
                    .with_context_window(Some(200_000)),
            });
            agent.attach_context(Some(context.clone()));
            let tokens = agent.context.as_ref().unwrap().tokens.as_ref().unwrap();
            assert_eq!(tokens.reading(), None);
            assert_eq!(agent.context_fill(), None);
            assert!(
                agent.compacted_unmeasured,
                "the join never changes fold-owned state"
            );
        }
        context.tokens = Some(
            crate::agents::AgentTokenUsage::from_call_split(Some(6_000), None, None, None)
                .with_context_window(Some(200_000)),
        );
        agent.attach_context(Some(context.clone()));
        assert_eq!(agent.context, Some(context.clone()));
        assert_eq!(
            agent.context_fill().and_then(ContextFill::exact_percent),
            Some(3.0)
        );
        assert!(agent.compacted_unmeasured);

        agent.compacted_unmeasured = false;
        context.tokens = Some(
            crate::agents::AgentTokenUsage::from_percent(percent)
                .with_context_window(Some(200_000)),
        );
        agent.attach_context(Some(context.clone()));
        assert_eq!(agent.context, Some(context));
        assert_eq!(
            agent.context_fill().and_then(ContextFill::exact_percent),
            Some(f64::from(percent))
        );
        agent.compacted_unmeasured = true;
    }
}

#[test]
fn context_join_withholds_the_window_a_compaction_retired() {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy};

    let t = Timestamp::from_second(1_000).unwrap();
    let sidecar = |fresh_input| {
        let call = CallSplit::new(Some(fresh_input), None, Some(80_000), Some(900)).unwrap();
        AgentContext {
            tokens: Some(
                crate::agents::AgentTokenUsage::from_reading(ContextReading::from_call(call, t))
                    .with_context_window(Some(258_400))
                    .with_session_usage(Some(crate::agents::AgentSessionUsage {
                        input_tokens: Some(410_000),
                        ..Default::default()
                    })),
            ),
            ..AgentContext::new("codex", t)
        }
    };
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    agent.retired_context_tokens = Some(85_000);

    agent.attach_context(Some(sidecar(5_000)));
    let stale = sidecar(5_000).tokens.unwrap();
    assert_eq!(
        agent.context.as_ref().and_then(|c| c.tokens.clone()),
        Some(
            crate::agents::AgentTokenUsage::default()
                .with_context_window(stale.context_window_size)
                .with_session_usage(stale.session_usage)
        )
    );
    assert_eq!(agent.context_fill().and_then(ContextFill::tokens), None);

    agent.attach_context(Some(sidecar(6_000)));
    assert_eq!(agent.context, Some(sidecar(6_000)));
    agent.attach_context(None);
    assert_eq!(agent.context, None);

    let split_with_fresh_scalar = |kind: &str| {
        let mut ctx = sidecar(5_000);
        ctx.source = kind.to_owned();
        let call = CallSplit::new(Some(5_000), None, Some(80_000), Some(900)).unwrap();
        ctx.tokens
            .as_mut()
            .unwrap()
            .write_reading(ContextReading::provider_and_call(
                Occupancy::tokens(18_000),
                call,
                t,
            ));
        ctx
    };
    for kind in ["claude", "omp", "antigravity", "uninstalled-plugin"] {
        let mut row = test_agent(AgentStatus::Idle, 1_000);
        row.kind = AgentKind::new_unchecked(kind);
        row.retired_context_tokens = Some(85_000);
        let fresh = split_with_fresh_scalar(kind);
        row.attach_context(Some(fresh.clone()));
        assert_eq!(row.context, Some(fresh), "{kind}");
        let fill = row.context_fill().expect("measured fill");
        assert!(fill.is_measured(), "{kind}");
        assert_eq!(fill.tokens(), Some(18_000), "{kind}");
    }
    let mut two_fact = test_agent(AgentStatus::Idle, 1_000);
    two_fact.kind = AgentKind::new_unchecked("antigravity");
    two_fact.retired_reading = RetiredReadings::from_one(RetiredReading {
        occupancy_tokens: Some(85_000),
        occupancy_pct: None,
        call: Some(crate::agents::AgentCurrentUsage {
            input_tokens: Some(5_000),
            output_tokens: Some(900),
            cache_read_input_tokens: Some(80_000),
            ..Default::default()
        }),
    });
    two_fact.attach_context(Some(split_with_fresh_scalar("antigravity")));
    assert_eq!(
        two_fact
            .context_fill()
            .filter(|fill| fill.is_measured())
            .and_then(ContextFill::tokens),
        Some(18_000)
    );
    assert_eq!(
        two_fact
            .context
            .as_ref()
            .and_then(|c| c.tokens.as_ref())
            .and_then(|t| t.reading_call()),
        None
    );
    assert_eq!(two_fact.context_window(), Some(258_400));
}

#[test]
fn context_join_split_sum_saturates_past_u64_max() {
    let reading = AgentContext {
        tokens: Some(
            serde_json::from_value(serde_json::json!({
                "current_context_tokens": 1,
                "current_usage": {
                    "input_tokens": u64::MAX,
                    "cache_read_input_tokens": 1,
                }
            }))
            .unwrap(),
        ),
        ..AgentContext::new("claude", Timestamp::from_second(1_000).unwrap())
    };
    let mut agent = test_agent(AgentStatus::Idle, 1_000);
    agent.kind = AgentKind::new_unchecked("claude");
    agent.retired_context_tokens = Some(5);
    agent.attach_context(Some(reading.clone()));
    assert_eq!(agent.context, Some(reading));
    assert_eq!(
        agent
            .context_fill()
            .filter(|fill| fill.is_measured())
            .and_then(ContextFill::tokens),
        Some(1)
    );
}

#[test]
fn claude_count_only_mod_report_joins_d_call_only_on_equal_input_sum() {
    use crate::agents::context::reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, ReadingBasis,
    };
    use crate::agents::context::record::AgentContextRecord;
    use crate::store::snapshot::AgentCard;

    let t0 = Timestamp::from_second(1_000).unwrap();
    let t1 = Timestamp::from_second(1_010).unwrap();
    let t2 = Timestamp::from_second(1_020).unwrap();
    let prior_split = CallSplit::new(Some(1_000), Some(500), Some(6_500), Some(200)).unwrap();
    let split = CallSplit::new(Some(1_500), Some(500), Some(8_000), Some(400)).unwrap();

    let mut sidecar = AgentContextRecord::new("claude", "s-mod", AgentContext::new("claude", t0));
    let mut push = AgentContext::new("claude", t0);
    push.tokens = Some(
        crate::agents::AgentTokenUsage::from_reading(ContextReading::from_call(prior_split, t0))
            .with_context_window(Some(200_000)),
    );
    assert!(sidecar.apply_context_refresh("claude", "s-mod", push, None, false));

    let mut agent = AgentState::stub("claude", "s-mod", AgentStatus::Idle);
    agent
        .usage
        .write_reading(ContextReading::from_call(split, t0));
    agent.attach_context(Some(sidecar.context.clone()));
    let initial = agent
        .joined_context_reading()
        .expect("initial split-carrying reading joins");
    assert_eq!(initial.occupancy_tokens(), Some(8_000));
    assert_eq!(initial.call(), Some(prior_split));
    assert_eq!(initial.basis(), ReadingBasis::Measured);

    let mut mod_same = AgentContext::new("claude", t1);
    mod_same.tokens = Some(
        crate::agents::AgentTokenUsage::from_reading(ContextReading::occupancy_only(
            Occupancy::tokens(10_000),
            OccupancyMeasure::CallInput,
            t1,
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(sidecar.merge_mod_reading("claude", mod_same, None));
    assert_eq!(
        sidecar
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading_call()),
        None
    );

    agent.attach_context(Some(sidecar.context.clone()));
    let same_sum = agent
        .joined_context_reading()
        .expect("count-only mod report with equal sum joins D call");
    assert_eq!(same_sum.occupancy_tokens(), Some(10_000));
    assert_eq!(same_sum.call(), Some(split));
    let same_card = AgentCard::from_agent(&agent, t1);
    assert_eq!(same_card.context_reading(), Some(same_sum));
    assert_eq!(
        same_card.call_split().map(|s| s.input_tokens()),
        Some(10_000)
    );

    let mut mod_diff = AgentContext::new("claude", t2);
    mod_diff.tokens = Some(
        crate::agents::AgentTokenUsage::from_reading(ContextReading::occupancy_only(
            Occupancy::tokens(12_500),
            OccupancyMeasure::CallInput,
            t2,
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(sidecar.merge_mod_reading("claude", mod_diff, None));
    agent.attach_context(Some(sidecar.context.clone()));
    let diff_sum = agent
        .joined_context_reading()
        .expect("count-only mod report with different sum stays occupancy-only");
    assert_eq!(diff_sum.occupancy_tokens(), Some(12_500));
    assert_eq!(diff_sum.call(), None);
    let diff_card = AgentCard::from_agent(&agent, t2);
    assert_eq!(diff_card.context_reading(), Some(diff_sum));
    assert_eq!(diff_card.call_split(), None);
}

#[test]
fn claude_joined_mod_reading_keeps_card_split_and_retires_on_compaction() {
    use crate::agents::context::reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, RetiredReading, RetiredReadings,
    };
    use crate::agents::context::record::AgentContextRecord;
    use crate::store::snapshot::AgentCard;

    let t0 = Timestamp::from_second(1_000).unwrap();
    let t1 = Timestamp::from_second(1_010).unwrap();
    let split = CallSplit::new(Some(1_500), Some(500), Some(8_000), Some(400)).unwrap();

    let mut sidecar = AgentContextRecord::new("claude", "s-join", AgentContext::new("claude", t0));
    let mut step = AgentContext::new("claude", t0);
    step.tokens = Some(
        crate::agents::AgentTokenUsage::from_reading(ContextReading::provider_and_call(
            Occupancy::tokens(10_000),
            split,
            t0,
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(sidecar.merge_mod_reading("claude", step, None));

    let mut complete = AgentContext::new("claude", t1);
    complete.tokens = Some(
        crate::agents::AgentTokenUsage::from_reading(ContextReading::occupancy_only(
            Occupancy::tokens(10_000),
            OccupancyMeasure::CallInput,
            t1,
        ))
        .with_context_window(Some(200_000)),
    );
    assert!(sidecar.merge_mod_reading("claude", complete, None));

    let stored_reading = sidecar
        .context
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.reading())
        .unwrap();
    assert_eq!(stored_reading.call(), Some(split));

    let mut agent = AgentState::stub("claude", "s-join", AgentStatus::Idle);
    agent.attach_context(Some(sidecar.context.clone()));
    let card = AgentCard::from_agent(&agent, t1);
    assert_eq!(card.call_split().map(|s| s.input_tokens()), Some(10_000));
    assert_eq!(
        card.context_reading().and_then(|reading| reading.call()),
        Some(split)
    );

    agent.retired_reading =
        RetiredReadings::from_one(RetiredReading::from_reading(stored_reading).unwrap());
    let retired_card = AgentCard::from_agent(&agent, t1);
    assert_eq!(retired_card.context_reading(), None);
    assert_eq!(retired_card.call_split(), None);
}

#[test]
fn windowless_percent_only_sidecar_keeps_percentage_and_withholds_in_gap_or_retirement() {
    use crate::agents::context::reading::{
        ContextReading, Occupancy, OccupancyMeasure, ReadingBasis, RetiredReading,
    };
    use crate::agents::context::record::AgentContextRecord;
    use crate::store::snapshot::AgentCard;

    let t0 = Timestamp::from_second(1_000).unwrap();
    let t1 = Timestamp::from_second(1_010).unwrap();

    let mut sidecar = AgentContextRecord::new("grok", "s-grok", AgentContext::new("grok", t0));
    let mut push = AgentContext::new("grok", t0);
    push.tokens = Some(crate::agents::AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent_u8(42),
            OccupancyMeasure::ProviderFigure,
            t0,
        ),
    ));
    assert!(sidecar.apply_context_refresh("grok", "s-grok", push, None, false));

    let mut agent = AgentState::stub("grok", "s-grok", AgentStatus::Idle);
    agent.attach_context(Some(sidecar.context.clone()));
    let joined = agent
        .joined_context_reading()
        .expect("windowless percent-only sidecar keeps its percentage");
    assert_eq!(joined.occupancy_percent(), Some(42.0));
    assert_eq!(joined.occupancy_tokens(), None);
    assert_eq!(joined.call(), None);
    assert_eq!(joined.basis(), ReadingBasis::Measured);
    assert_eq!(
        AgentCard::from_agent(&agent, t0).context_reading(),
        Some(joined)
    );

    let mut gap_agent = AgentState::stub("grok", "s-grok-gap", AgentStatus::Idle);
    gap_agent.compacted_unmeasured = true;
    gap_agent.context = Some(sidecar.context.clone());
    assert_eq!(gap_agent.joined_context_reading(), None);
    gap_agent.attach_context(Some(sidecar.context.clone()));
    assert_eq!(gap_agent.joined_context_reading(), None);
    assert_eq!(
        AgentCard::from_agent(&gap_agent, t0).context_reading(),
        None
    );

    let mut retired_agent = AgentState::stub("grok", "s-grok-retired", AgentStatus::Idle);
    retired_agent.retired_reading = RetiredReadings::from_one(
        RetiredReading::from_reading(ContextReading::occupancy_only(
            Occupancy::percent_u8(42),
            OccupancyMeasure::ProviderFigure,
            t0,
        ))
        .unwrap(),
    );
    retired_agent.context = Some(sidecar.context.clone());
    assert_eq!(retired_agent.joined_context_reading(), None);
    retired_agent.attach_context(Some(sidecar.context.clone()));
    assert_eq!(retired_agent.joined_context_reading(), None);
    assert_eq!(
        AgentCard::from_agent(&retired_agent, t0).context_reading(),
        None
    );

    let mut next_push = AgentContext::new("grok", t1);
    next_push.tokens = Some(crate::agents::AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::percent_u8(43),
            OccupancyMeasure::ProviderFigure,
            t1,
        ),
    ));
    assert!(sidecar.apply_context_refresh("grok", "s-grok", next_push, None, false));
    retired_agent.attach_context(Some(sidecar.context.clone()));
    let refreshed = retired_agent
        .joined_context_reading()
        .expect("a changed windowless percentage passes retirement");
    assert_eq!(refreshed.occupancy_percent(), Some(43.0));
    assert_eq!(refreshed.occupancy_tokens(), None);
    assert_eq!(refreshed.call(), None);

    let mut unmarked = AgentState::stub("grok", "s-grok-legacy", AgentStatus::Idle);
    let mut legacy = AgentContext::new("grok", t0);
    legacy.tokens = Some(
        serde_json::from_value(serde_json::json!({
            "used_percentage": 14,
        }))
        .unwrap(),
    );
    unmarked.attach_context(Some(legacy));
    let legacy_joined = unmarked
        .joined_context_reading()
        .expect("unmarked windowless percent-only sidecar keeps its percentage");
    assert_eq!(legacy_joined.occupancy_percent(), Some(14.0));
    assert_eq!(legacy_joined.occupancy_tokens(), None);
    assert_eq!(legacy_joined.call(), None);
}

#[test]
fn join_keeps_paired_antigravity_call_rejects_provider_figure_and_withholds_retired_calls() {
    use crate::agents::context::reading::{
        CallSplit, ContextReading, Occupancy, OccupancyMeasure, RetiredReading,
    };
    use crate::agents::context::record::AgentContextRecord;
    use crate::store::snapshot::AgentCard;

    let t = Timestamp::from_second(2_000).unwrap();
    let sample = crate::agents::samples::load_sample(
        &crate::agents::samples::corpus_dir().join("antigravity/1.5.25/context_fill.json"),
    )
    .expect("agy 1.5.25 sample loads");
    let payload = sample.statusline_at(4334).expect("statusline at 4334");
    let definition = crate::agents::definition_by_kind("antigravity").expect("antigravity");
    let mut observed = definition
        .observe_context("antigravity", payload)
        .expect("antigravity statusline projects context");
    observed.context.observed_at = t;

    let mut sidecar =
        AgentContextRecord::new("antigravity", "agy-1", AgentContext::new("antigravity", t));
    assert!(sidecar.apply_context_refresh("antigravity", "agy-1", observed.context, None, false));
    let mut agy = AgentState::stub("antigravity", "agy-1", AgentStatus::Success);
    agy.attach_context(Some(sidecar.context));
    let joined = agy
        .joined_context_reading()
        .expect("paired agy reading joins");
    assert_eq!(joined.occupancy_tokens(), Some(14_383));
    assert_eq!(
        joined.call().map(CallSplit::normalized_parts),
        Some((2_052, 0, 8_075, 14))
    );
    let agy_card = AgentCard::from_agent(&agy, t);
    assert_eq!(
        agy_card.call_split().map(|s| (
            s.fresh_input(),
            s.cache_write(),
            s.cache_read(),
            s.output()
        )),
        Some((2_052, 0, 8_075, 14))
    );

    let d_split = CallSplit::new(Some(2_000), Some(0), Some(8_000), Some(50)).unwrap();
    let mut provider_only = AgentState::stub("grok", "g-1", AgentStatus::Idle);
    provider_only
        .usage
        .write_reading(ContextReading::from_call(d_split, t));
    let mut provider_ctx = AgentContext::new("grok", t);
    provider_ctx.tokens = Some(crate::agents::AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(
            Occupancy::tokens(10_000),
            OccupancyMeasure::ProviderFigure,
            t,
        ),
    ));
    provider_only.attach_context(Some(provider_ctx));
    let joined_provider = provider_only
        .joined_context_reading()
        .expect("provider figure reading joins");
    assert_eq!(joined_provider.occupancy_tokens(), Some(10_000));
    assert_eq!(joined_provider.call(), None);

    let mut retired_agent = AgentState::stub("claude", "c-ret", AgentStatus::Idle);
    retired_agent
        .usage
        .write_reading(ContextReading::from_call(d_split, t));
    retired_agent.retired_reading = RetiredReadings::from_one(RetiredReading {
        occupancy_tokens: Some(99_000),
        occupancy_pct: None,
        call: Some(d_split.to_current_usage()),
    });
    let mut call_input_ctx = AgentContext::new("claude", t);
    call_input_ctx.tokens = Some(crate::agents::AgentTokenUsage::from_reading(
        ContextReading::occupancy_only(Occupancy::tokens(10_000), OccupancyMeasure::CallInput, t),
    ));
    retired_agent.attach_context(Some(call_input_ctx));
    let joined_retired = retired_agent
        .joined_context_reading()
        .expect("occupancy stays while retired D call is withheld");
    assert_eq!(joined_retired.occupancy_tokens(), Some(10_000));
    assert_eq!(joined_retired.call(), None);

    let mut unmarked = AgentState::stub("claude", "c-r2", AgentStatus::Idle);
    let mut unmarked_ctx = AgentContext::new("claude", t);
    unmarked_ctx.tokens = Some(
        serde_json::from_value(serde_json::json!({
            "current_context_tokens": 10_000,
            "current_usage": d_split.to_current_usage(),
        }))
        .unwrap(),
    );
    unmarked.attach_context(Some(unmarked_ctx));
    assert_eq!(
        unmarked.joined_context_reading().and_then(|r| r.call()),
        Some(d_split)
    );
    unmarked.context.as_mut().unwrap().tokens = Some(
        serde_json::from_value(serde_json::json!({
            "current_context_tokens": 14_000,
            "current_usage": d_split.to_current_usage(),
        }))
        .unwrap(),
    );
    assert_eq!(
        unmarked.joined_context_reading().and_then(|r| r.call()),
        None
    );
}

#[test]
fn attach_context_retires_unpaired_sidecar_call_while_keeping_its_scalar_reading() {
    use crate::agents::context::reading::{CallSplit, RetiredReading};

    let t = Timestamp::from_second(2_000).unwrap();
    let retired_call = CallSplit::new(Some(2_000), Some(0), Some(8_000), Some(50)).unwrap();
    let mut sidecar = AgentContext::new("claude", t);
    sidecar.tokens = Some(
        serde_json::from_value(serde_json::json!({
            "current_context_tokens": 10_000,
            "current_usage": retired_call.to_current_usage(),
        }))
        .unwrap(),
    );

    let mut agent = AgentState::stub("claude", "c-unpaired-ret", AgentStatus::Idle);
    agent.retired_reading = RetiredReadings::from_one(RetiredReading {
        occupancy_tokens: Some(99_000),
        occupancy_pct: None,
        call: Some(retired_call.to_current_usage()),
    });
    agent.context = Some(sidecar.clone());
    let (projected_ctx, _) = agent.projected_context_and_usage();
    let projected_wire = serde_json::to_value(
        projected_ctx
            .as_ref()
            .and_then(|ctx| ctx.tokens.as_ref())
            .expect("projected sidecar tokens"),
    )
    .unwrap();
    assert_eq!(projected_wire["current_context_tokens"], 10_000);
    assert_eq!(projected_wire.get("current_usage"), None);

    agent.attach_context(Some(sidecar));
    let stored = agent
        .context
        .as_ref()
        .and_then(|ctx| ctx.tokens.as_ref())
        .expect("attached sidecar tokens");
    assert_eq!(stored.reading_tokens(), Some(10_000));
    let stored_wire = serde_json::to_value(stored).unwrap();
    assert_eq!(stored_wire["current_context_tokens"], 10_000);
    assert_eq!(stored_wire.get("current_usage"), None);
}

#[test]
fn activity_description_prefers_rich_context_then_fallbacks() {
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    agent.prompt = Some("latest prompt".to_owned());
    agent.first_prompt = Some("first prompt with detail".to_owned());
    agent.task = Some("live task".to_owned());
    agent.description = Some("launch label".to_owned());
    agent.context = Some(AgentContext {
        session_name: Some("thread name".to_owned()),
        session_preview: Some("thread preview".to_owned()),
        ..AgentContext::new("codex", Timestamp::from_second(1_000).unwrap())
    });

    assert_eq!(agent.activity_description(), Some("thread name"));
    agent.context.as_mut().unwrap().session_name = Some("first\n  prompt".to_owned());
    assert_eq!(agent.activity_description(), Some("thread preview"));
    agent.context.as_mut().unwrap().session_name = Some("First prompt".to_owned());
    assert_eq!(agent.activity_description(), Some("First prompt"));
    agent.context.as_mut().unwrap().session_name = None;
    assert_eq!(agent.activity_description(), Some("thread preview"));
    agent.context = None;
    assert_eq!(agent.activity_description(), Some("launch label"));
    agent.description = None;
    assert_eq!(agent.activity_description(), Some("live task"));
    agent.task = None;
    assert_eq!(
        agent.activity_description(),
        Some("first prompt with detail")
    );
    agent.first_prompt = None;
    assert_eq!(agent.activity_description(), Some("latest prompt"));
}

#[test]
fn activity_description_checks_latest_prompt_when_first_prompt_is_absent() {
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    agent.prompt = Some("latest prompt with detail".to_owned());
    agent.context = Some(AgentContext {
        session_name: Some("latest\tprompt".to_owned()),
        session_preview: Some("thread preview".to_owned()),
        ..AgentContext::new("codex", Timestamp::from_second(1_000).unwrap())
    });

    assert_eq!(agent.activity_description(), Some("thread preview"));
}

#[test]
fn activity_description_rejects_blank_and_control_text() {
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    agent.task = Some(" \n\t".to_owned());
    agent.first_prompt = Some("<system-reminder>synthetic</system-reminder>".to_owned());
    agent.prompt = Some("<task-notification>synthetic</task-notification> real prompt".to_owned());

    assert_eq!(agent.activity_description(), None);
    assert_eq!(
        single_line_description("ship\nwide\tlabel\rnow\u{0007}").as_deref(),
        Some("ship wide label now")
    );
}

#[test]
fn activity_line_collapses_description_whitespace() {
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    agent.description = Some("ship\nwide\tlabel\rnow".to_owned());

    assert_eq!(
        agent.activity_line().as_deref(),
        Some("ship wide label now")
    );
}

#[test]
fn context_severity_takes_the_worse_of_percent_and_tokens() {
    let bands = crate::config::ContextMeterConfig::default();
    let tier = |percent, tokens| ContextSeverity::classify(percent, tokens, &bands);
    assert_eq!(tier(20, Some(50_000)), ContextSeverity::Calm);
    assert_eq!(tier(49, Some(127_999)), ContextSeverity::Calm);
    assert_eq!(tier(50, Some(10_000)), ContextSeverity::Yellow);
    assert_eq!(tier(10, Some(128_000)), ContextSeverity::Yellow);
    assert_eq!(tier(80, Some(10_000)), ContextSeverity::Amber);
    assert_eq!(tier(90, Some(10_000)), ContextSeverity::Red);
    assert_eq!(tier(20, Some(256_000)), ContextSeverity::Amber);
    assert_eq!(tier(20, Some(384_000)), ContextSeverity::Red);
    assert_eq!(tier(89, Some(383_999)), ContextSeverity::Amber);
    assert_eq!(tier(80, None), ContextSeverity::Amber);
    assert_eq!(tier(10, None), ContextSeverity::Calm);
    assert_eq!(tier(200, None), ContextSeverity::Red);
    assert!(ContextSeverity::Amber > ContextSeverity::Yellow);
}

#[test]
fn a_failed_marker_displays_failed_whatever_its_label_says() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut actual = Vec::new();
    for label in [
        "You've hit your monthly spend limit.",
        "You've hit your session limit · resets 10:50am (UTC)",
        "quota project not configured",
        "API Error: Overloaded",
        concat!(
            "API Error: 400 You have reached your specified API usage limits.",
            " You will regain access on 2026-11-01 at 00:00 UTC."
        ),
    ] {
        let error = AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::Failed,
            at: Timestamp::from_second(1_010).unwrap(),
            label: crate::agents::context::cap_turn_error_label(label),
            refill_at: None,
        };
        for status in [AgentStatus::Running, AgentStatus::Failed] {
            let mut agent = test_agent(status, 1_000);
            agent.turn_started_at = Some(Timestamp::from_second(990).unwrap());
            agent.context = Some(AgentContext {
                turn_error: Some(error.clone()),
                ..AgentContext::new("claude", error.at)
            });
            actual.push((
                label,
                agent.displayed_turn_error(now).map(|(class, _)| class),
            ));
        }
    }
    assert!(
        actual
            .iter()
            .all(|(_, class)| *class == Some(TurnErrorClass::Failed)),
        "{actual:?}"
    );
}

fn test_agent(status: AgentStatus, activity: i64) -> AgentState {
    let at = Timestamp::from_second(activity).unwrap();
    AgentState {
        status,
        ..crate::testkit::agent_state("claude", "sess", at)
    }
}

fn context_error(class: TurnErrorClass, at: i64) -> AgentContext {
    AgentContext {
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class,
            at: Timestamp::from_second(at).unwrap(),
            label: Some("provider parked".to_owned()),
            refill_at: None,
        }),
        ..AgentContext::new("claude", Timestamp::from_second(at).unwrap())
    }
}

fn context_settle(at: Option<i64>, outcome: TurnSettleOutcome) -> AgentContext {
    AgentContext {
        settle: at.map(|at| TurnSettle::new(Timestamp::from_second(at).unwrap(), outcome)),
        ..AgentContext::new("codex", Timestamp::from_second(1_000).unwrap())
    }
}

#[test]
fn effective_status_projects_active_provider_parks_to_paused() {
    let now = Timestamp::from_second(2_000).unwrap();
    for class in [
        TurnErrorClass::PausedSpendLimit,
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedOverloaded,
    ] {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.context = Some(context_error(class, 1_010));
        assert_eq!(
            agent.effective_status(now),
            AgentStatus::Paused,
            "{class:?}"
        );
    }
}

#[test]
fn effective_status_projects_terminal_provider_parks_to_paused() {
    let now = Timestamp::from_second(2_000).unwrap();
    for class in [
        TurnErrorClass::PausedSpendLimit,
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedOverloaded,
    ] {
        let mut failed = test_agent(AgentStatus::Failed, 1_100);
        failed.turn_started_at = Some(Timestamp::from_second(1_000).unwrap());
        failed.context = Some(context_error(class, 1_000));
        assert_eq!(
            failed.effective_status(now),
            AgentStatus::Paused,
            "{class:?}"
        );
        assert_eq!(
            failed.rowless_status(&crate::agents::ParkDemotion::default(), now),
            (AgentStatus::Paused, TurnPhase::Idle)
        );
    }
}

#[test]
fn effective_status_keeps_raw_status_without_active_park() {
    let now = Timestamp::from_second(2_000).unwrap();
    for class in [
        TurnErrorClass::PausedSpendLimit,
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedOverloaded,
        TurnErrorClass::Failed,
        TurnErrorClass::Unknown,
    ] {
        let mut failed = test_agent(AgentStatus::Failed, 1_100);
        failed.context = Some(context_error(class, 1_000));
        assert_eq!(
            failed.effective_status(now),
            AgentStatus::Failed,
            "unstamped {class:?}"
        );
        failed.turn_started_at = Some(Timestamp::from_second(1_001).unwrap());
        assert_eq!(
            failed.effective_status(now),
            AgentStatus::Failed,
            "stale {class:?}"
        );
        if !class.pauses_turn() {
            failed.turn_started_at = Some(Timestamp::from_second(1_000).unwrap());
            assert_eq!(
                failed.effective_status(now),
                AgentStatus::Failed,
                "fatal {class:?}"
            );
        }
    }
}

#[test]
fn effective_status_fails_non_pausing_errors_until_new_activity() {
    let now = Timestamp::from_second(2_000).unwrap();
    for class in [
        TurnErrorClass::Failed,
        TurnErrorClass::Unknown,
        TurnErrorClass::NotEntitled,
    ] {
        for status in [AgentStatus::Running, AgentStatus::Waiting] {
            let mut agent = test_agent(status, 1_000);
            agent.turn_started_at = Some(agent.last_activity);
            agent.waiting_since = (status == AgentStatus::Waiting).then_some(agent.last_activity);
            let mut context = context_error(class, 1_010);
            context.turn_error.as_mut().unwrap().ended_turn = status == AgentStatus::Waiting;
            agent.context = Some(context);
            assert_eq!(
                agent.effective_status(now),
                AgentStatus::Failed,
                "{status:?} {class:?}"
            );
            assert_eq!(
                TurnCompletion::of(agent.effective_status(now), agent.turn_started_at),
                TurnCompletion::Failed
            );
            assert_eq!(
                agent.rowless_status(&ParkDemotion::default(), now),
                (AgentStatus::Failed, TurnPhase::Idle)
            );
            for activity in [1_010, 1_011] {
                agent.last_activity = Timestamp::from_second(activity).unwrap();
                assert_eq!(
                    agent.effective_status(now),
                    AgentStatus::Running,
                    "{status:?} {class:?}"
                );
                assert_eq!(
                    TurnCompletion::of(agent.effective_status(now), agent.turn_started_at),
                    TurnCompletion::Open
                );
            }
        }
    }
}

#[test]
fn rowless_status_keeps_non_pausing_errors_above_operational_parks() {
    let now = Timestamp::from_second(2_000).unwrap();
    for class in [
        TurnErrorClass::Failed,
        TurnErrorClass::Unknown,
        TurnErrorClass::NotEntitled,
    ] {
        for outcome in [
            TurnSettleOutcome::NativeWait,
            TurnSettleOutcome::PlanProposed,
        ] {
            let mut agent = test_agent(AgentStatus::Running, 1_000);
            let mut context = context_error(class, 1_010);
            context.settle = Some(TurnSettle::new(
                Timestamp::from_second(1_010).unwrap(),
                outcome,
            ));
            agent.context = Some(context);
            assert_eq!(agent.effective_status(now), AgentStatus::Waiting);
            assert_eq!(
                agent.rowless_status(&ParkDemotion::default(), now),
                (AgentStatus::Failed, TurnPhase::Idle)
            );
        }
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.context = Some(context_error(class, 1_010));
        agent.budget_park = Some(BudgetPark {
            cap_usd: 5.0,
            spend_usd: 6.0,
            window: BudgetWindow::Day,
            at: agent.last_activity,
            scope: BudgetScope::Fleet,
            account_kind: None,
            resets_at: None,
            reset_window: None,
        });
        assert_eq!(agent.effective_status(now), AgentStatus::Paused);
        assert_eq!(
            agent.rowless_status(&ParkDemotion::default(), now),
            (AgentStatus::Failed, TurnPhase::Idle)
        );
    }
}

#[test]
fn rowless_card_keeps_parked_phase_beside_success_sleeping_and_running() {
    let now = Timestamp::from_second(2_000).unwrap();
    let parked_child = || {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.phase = TurnPhase::Parked;
        agent
    };

    let bare = parked_child();

    let mut sleeping = parked_child();
    sleeping.pending_waits.push(PendingWait {
        class: PendingWaitClass::Sleeping,
        name: "timer".to_owned(),
        trigger: PendingWaitTrigger::Timer {
            due: Timestamp::from_second(2_600).unwrap(),
            delay: None,
        },
        armed_at: Some(Timestamp::from_second(1_010).unwrap()),
    });

    let mut working = parked_child();
    working.pending_waits.push(PendingWait {
        class: PendingWaitClass::Working,
        name: "build".to_owned(),
        trigger: PendingWaitTrigger::Command {
            command: "cargo test".to_owned(),
            label: None,
        },
        armed_at: Some(Timestamp::from_second(1_010).unwrap()),
    });

    let demotion = ParkDemotion::default();
    let actual: Vec<_> = [("bare", bare), ("sleeping", sleeping), ("working", working)]
        .into_iter()
        .map(|(case, agent)| {
            let (status, phase, label) = agent.rowless_card(&demotion, now);
            (case, status, phase, label)
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("bare", AgentStatus::Success, TurnPhase::Parked, None),
            ("sleeping", AgentStatus::Sleeping, TurnPhase::Parked, None),
            ("working", AgentStatus::Running, TurnPhase::Parked, None),
        ]
    );
}

#[test]
fn rowless_card_drops_parked_phase_on_errors_refusals_left_model_and_interrupts() {
    use crate::agents::ProviderCapacity;
    let now = Timestamp::from_second(2_000).unwrap();
    let parked_child = || {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.phase = TurnPhase::Parked;
        agent
    };

    let mut fatal = parked_child();
    fatal.context = Some(context_error(TurnErrorClass::Failed, 1_010));

    let mut paused = parked_child();
    paused.context = Some(context_error(TurnErrorClass::PausedRateLimit, 1_010));

    let spent_demotion = ParkDemotion::new(
        &BTreeMap::new(),
        BTreeSet::from([(paused.kind.clone(), paused.agent_id.clone())]),
        now,
    );

    let mut budget = parked_child();
    budget.budget_park = Some(BudgetPark {
        cap_usd: 5.0,
        spend_usd: 6.0,
        window: BudgetWindow::Day,
        at: budget.last_activity,
        scope: BudgetScope::Fleet,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });

    let mut left_model = parked_child();
    left_model.model = Some("claude-sonnet-4-6".to_owned());
    let mut left_context = context_error(TurnErrorClass::PausedRateLimit, 1_010);
    left_context.turn_error.as_mut().unwrap().model = Some("claude-opus-4-6".to_owned());
    left_model.context = Some(left_context);
    let left_capacity = ProviderCapacity::default().with_refusal(
        "claude-opus-4-6",
        Timestamp::from_second(1_020).unwrap(),
        "opus limit",
    );
    let left_demotion = ParkDemotion::new(
        &BTreeMap::from([(left_model.login_key(), left_capacity)]),
        BTreeSet::new(),
        now,
    );

    let mut refused = parked_child();
    refused.model = Some("claude-opus-4-6".to_owned());
    let refused_capacity = ProviderCapacity::default().with_refusal(
        "claude-opus-4-6",
        Timestamp::from_second(1_020).unwrap(),
        "model refused",
    );
    let refused_demotion = ParkDemotion::new(
        &BTreeMap::from([(refused.login_key(), refused_capacity)]),
        BTreeSet::new(),
        now,
    );

    let mut interrupted = parked_child();
    interrupted.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));

    let mut native_wait = parked_child();
    native_wait.context = Some(context_settle(Some(1_010), TurnSettleOutcome::NativeWait));

    let mut budget_over_limit = budget.clone();
    budget_over_limit.context = paused.context.clone();

    let mut native_wait_over_limit = paused.clone();
    native_wait_over_limit.context.as_mut().unwrap().settle = Some(TurnSettle::new(
        Timestamp::from_second(1_010).unwrap(),
        TurnSettleOutcome::NativeWait,
    ));

    let mut left_model_waiting = left_model.clone();
    left_model_waiting.status = AgentStatus::Waiting;
    left_model_waiting.phase = TurnPhase::Idle;
    let ended = left_model_waiting.context.as_mut().unwrap();
    ended.turn_error.as_mut().unwrap().ended_turn = true;

    let mut left_model_asleep = left_model.clone();
    left_model_asleep.phase = TurnPhase::Reasoning;
    left_model_asleep.pending_waits.push(PendingWait {
        class: PendingWaitClass::Sleeping,
        name: "timer".to_owned(),
        trigger: PendingWaitTrigger::Timer {
            due: Timestamp::from_second(2_600).unwrap(),
            delay: None,
        },
        armed_at: Some(Timestamp::from_second(1_010).unwrap()),
    });

    let default = ParkDemotion::default();
    let cases = [
        ("fatal", &fatal, &default),
        ("paused", &paused, &default),
        ("spent_paused", &paused, &spent_demotion),
        ("budget", &budget, &default),
        ("left_model", &left_model, &left_demotion),
        ("refused", &refused, &refused_demotion),
        ("interrupted", &interrupted, &default),
        ("native_wait", &native_wait, &default),
        ("budget_over_limit", &budget_over_limit, &default),
        ("native_wait_over_limit", &native_wait_over_limit, &default),
        ("left_model_waiting", &left_model_waiting, &left_demotion),
        ("left_model_asleep", &left_model_asleep, &left_demotion),
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(name, agent, demotion)| {
            let (status, phase, label) = agent.rowless_card(demotion, now);
            (name, status, phase, label)
        })
        .collect();
    let error = Some("provider parked".to_owned());
    let park = budget.budget_park.as_ref().map(BudgetPark::label);
    assert_eq!(
        actual,
        vec![
            ("fatal", AgentStatus::Failed, TurnPhase::Idle, error.clone()),
            (
                "paused",
                AgentStatus::Paused,
                TurnPhase::Idle,
                error.clone()
            ),
            ("spent_paused", AgentStatus::Failed, TurnPhase::Idle, error),
            ("budget", AgentStatus::Paused, TurnPhase::Idle, park.clone()),
            ("left_model", AgentStatus::Idle, TurnPhase::Idle, None),
            (
                "refused",
                AgentStatus::Failed,
                TurnPhase::Idle,
                Some("model refused".to_owned())
            ),
            ("interrupted", AgentStatus::Idle, TurnPhase::Idle, None),
            ("native_wait", AgentStatus::Waiting, TurnPhase::Idle, None),
            (
                "budget_over_limit",
                AgentStatus::Paused,
                TurnPhase::Idle,
                park
            ),
            (
                "native_wait_over_limit",
                AgentStatus::Waiting,
                TurnPhase::Idle,
                None
            ),
            (
                "left_model_waiting",
                AgentStatus::Idle,
                TurnPhase::Idle,
                None
            ),
            (
                "left_model_asleep",
                AgentStatus::Sleeping,
                TurnPhase::Idle,
                None
            ),
        ]
    );
}

#[test]
fn a_limit_marker_fails_the_resting_card_only_on_a_read_that_confirms_a_refusal() {
    use crate::agents::{ProviderCapacity, RateLimitWindow};
    let at = |secs: i64| Timestamp::from_second(secs).unwrap();
    let now = at(1_100);
    let five_hours = 5 * 3_600;
    let window = |used, reset: Option<i64>| RateLimitWindow {
        duration_mins: Some(300),
        used_percentage: Some(used),
        resets_at: reset.map(at),
        observed_at: Some(at(1_050)),
        ..Default::default()
    };
    let cases = [
        (
            "a stop naming its refill",
            Some(at(4_600)),
            window(99, None),
        ),
        (
            "a window begun after the stop",
            None,
            window(10, Some(1_030 + five_hours)),
        ),
        (
            "a window begun before the stop",
            None,
            window(40, Some(950 + five_hours)),
        ),
        (
            "a window not started",
            None,
            window(0, Some(1_050 + five_hours)),
        ),
        ("an undated window", None, window(99, None)),
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(case, refill_at, window)| {
            let mut agent = test_agent(AgentStatus::Success, 1_000);
            agent.model = Some("claude-opus-4-6".to_owned());
            agent.ping_opened_at = Some(at(1_005));
            let mut context = context_error(TurnErrorClass::PausedRateLimit, 1_010);
            context.turn_error.as_mut().unwrap().refill_at = refill_at;
            agent.context = Some(context);
            let demotion = ParkDemotion::new(
                &BTreeMap::from([(
                    agent.login_key(),
                    ProviderCapacity::from_windows(vec![window]),
                )]),
                BTreeSet::new(),
                now,
            );
            (case, agent.rowless_card(&demotion, now).0)
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("a stop naming its refill", AgentStatus::Success),
            ("a window begun after the stop", AgentStatus::Success),
            ("a window begun before the stop", AgentStatus::Failed),
            ("a window not started", AgentStatus::Failed),
            ("an undated window", AgentStatus::Failed),
        ]
    );
}

#[test]
fn rowless_status_prioritizes_native_input_over_provider_parks() {
    let now = Timestamp::from_second(2_000).unwrap();
    for outcome in [
        TurnSettleOutcome::NativeWait,
        TurnSettleOutcome::PlanProposed,
    ] {
        let mut running = test_agent(AgentStatus::Running, 1_000);
        let mut context = context_error(TurnErrorClass::PausedRateLimit, 1_010);
        context.settle = Some(TurnSettle::new(
            Timestamp::from_second(1_010).unwrap(),
            outcome,
        ));
        running.context = Some(context);
        assert_eq!(
            running.rowless_status(&crate::agents::ParkDemotion::default(), now),
            (AgentStatus::Waiting, TurnPhase::Idle),
            "{outcome:?}"
        );
    }
}

#[test]
fn effective_status_settles_background_park_to_success() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut parked = test_agent(AgentStatus::Running, 1_000);
    parked.phase = TurnPhase::Parked;
    assert_eq!(parked.effective_status(now), AgentStatus::Success);

    parked.phase = TurnPhase::Reasoning;
    assert_eq!(parked.effective_status(now), AgentStatus::Running);
}

#[test]
fn parked_launched_child_with_listed_shell_projects_running_parked_while_operational_stays_success()
{
    let now = Timestamp::from_second(2_800).unwrap();
    let started_at = Timestamp::from_second(1_000).unwrap();
    let mut child = test_agent(AgentStatus::Running, 1_000);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    child.phase = TurnPhase::Parked;
    child
        .background_shells
        .push(crate::agents::BackgroundShell {
            id: "conv/task-2".to_owned(),
            command: Some("sleep 240 && echo AAA".to_owned()),
            description: None,
            started_at,
        });

    assert_eq!(
        child.rowless_status(&ParkDemotion::default(), now),
        (AgentStatus::Running, TurnPhase::Parked)
    );
    assert_eq!(child.background_shells.len(), 1);
    assert_eq!(child.background_shells[0].id, "conv/task-2");

    let mut status = child.status;
    let mut phase = child.phase;
    let mut label = None;
    let mut overlay_raised_at = None;
    let mut ask_detail = None;
    let mut extra_questions = 0;
    let mut permission_tool = None;
    let mut plan_excerpt = None;
    let mut delegated_wait = None;
    let mut stalled = false;
    project_display(
        Some(&child),
        Some(&child),
        &mut status,
        &mut stalled,
        &mut phase,
        &mut label,
        &mut overlay_raised_at,
        &mut ask_detail,
        &mut extra_questions,
        &mut permission_tool,
        &mut plan_excerpt,
        &mut delegated_wait,
        None,
        child.last_activity,
        None,
        false,
        None,
        None,
        &ParkDemotion::default(),
        now,
        1_800,
        60,
        5,
    );
    assert_eq!(
        (status, phase, stalled),
        (AgentStatus::Running, TurnPhase::Parked, false)
    );

    assert_eq!(child.effective_status(now), AgentStatus::Success);
    assert_eq!(
        child.silent_child_for(&[], &ParkDemotion::default(), now, 1_800, 60),
        None
    );
    assert_eq!(
        crate::agents::lifecycle::LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        }
        .terminal_disposition(),
        None
    );
}

#[test]
fn settle_marker_tied_with_last_activity_admits_no_outcome() {
    for outcome in [
        TurnSettleOutcome::Complete,
        TurnSettleOutcome::Interrupted,
        TurnSettleOutcome::PlanProposed,
        TurnSettleOutcome::NativeWait,
    ] {
        let context = context_settle(Some(1_000), outcome);
        let at = Timestamp::from_second(1_000).unwrap();
        let earlier = Timestamp::from_second(999).unwrap();
        assert_eq!(
            settled_outcome(AgentStatus::Running, Some(&context), at),
            None,
            "{outcome:?} at the activity instant"
        );
        assert_eq!(
            settled_outcome(AgentStatus::Running, Some(&context), earlier),
            Some(outcome),
            "{outcome:?} past the activity instant"
        );
    }
}

#[test]
fn budget_park_outranks_completion_and_background_park() {
    let now = Timestamp::from_second(2_000).unwrap();
    let park = BudgetPark {
        cap_usd: 5.0,
        spend_usd: 6.0,
        window: BudgetWindow::Day,
        at: Timestamp::from_second(1_000).unwrap(),
        scope: BudgetScope::Fleet,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    };
    let mut completed = test_agent(AgentStatus::Running, 1_000);
    completed.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Complete));
    assert_eq!(completed.effective_status(now), AgentStatus::Success);
    completed.budget_park = Some(park.clone());
    assert_eq!(completed.effective_status(now), AgentStatus::Paused);

    let mut parked = test_agent(AgentStatus::Running, 1_000);
    parked.phase = TurnPhase::Parked;
    parked.budget_park = Some(park);
    assert_eq!(parked.effective_status(now), AgentStatus::Paused);
}

#[test]
fn budget_park_serializes_verbatim_in_persisted_state() {
    let at = Timestamp::from_second(1_000).unwrap();
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    let mut park = BudgetPark {
        cap_usd: 5.0,
        spend_usd: 1.25,
        window: BudgetWindow::Day,
        at,
        scope: BudgetScope::Account,
        account_kind: Some(AgentKind::new_unchecked("claude")),
        resets_at: Some(at),
        reset_window: None,
    };
    agent.budget_park = Some(park.clone());
    assert_eq!(
        serde_json::to_value(&agent).unwrap()["budget_park"],
        serde_json::json!({
            "cap_usd": 5.0,
            "spend_usd": 1.25,
            "window": "day",
            "at": at,
            "scope": "account",
            "account_kind": "claude",
            "resets_at": at
        })
    );

    park.scope = BudgetScope::Agent;
    park.account_kind = None;
    park.resets_at = None;
    assert_eq!(park.label(), "budget: $1.25 of $5.00/day");
    assert_eq!(park.summary(), "$1.25 of $5.00/day");
    agent.budget_park = Some(park.clone());
    let mut value = serde_json::to_value(&agent).unwrap();
    assert_eq!(
        value["budget_park"],
        serde_json::json!({
            "cap_usd": 5.0,
            "spend_usd": 1.25,
            "window": "day",
            "at": at,
            "scope": "agent"
        })
    );
    value["budget_park"]
        .as_object_mut()
        .unwrap()
        .remove("scope");
    let decoded: AgentState = serde_json::from_value(value).unwrap();
    assert_eq!(decoded.budget_park.unwrap().scope, BudgetScope::Agent);

    park.scope = BudgetScope::Account;
    assert_eq!(park.label(), "provider account budget: $1.25 of $5.00/day");
    assert_eq!(park.summary(), "$1.25 of $5.00/day");
    agent.budget_park = None;
    assert!(
        serde_json::to_value(&agent)
            .unwrap()
            .get("budget_park")
            .is_none()
    );

    for (window, label) in [
        (BudgetWindow::Session, "session"),
        (BudgetWindow::Turn, "turn"),
        (BudgetWindow::Day, "day"),
    ] {
        assert_eq!(
            serde_json::to_value(window).unwrap(),
            serde_json::json!(label)
        );
        assert_eq!(window.label(), label);
    }
    for (scope, label) in [
        (BudgetScope::Agent, "agent"),
        (BudgetScope::Turn, "turn"),
        (BudgetScope::Fleet, "fleet"),
        (BudgetScope::Account, "account"),
    ] {
        assert_eq!(
            serde_json::to_value(scope).unwrap(),
            serde_json::json!(label)
        );
    }
}

#[test]
fn waiting_and_interruption_outrank_a_budget_park() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut waiting = test_agent(AgentStatus::Waiting, 1_000);
    waiting.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.25,
        window: crate::agents::BudgetWindow::Session,
        at: Timestamp::from_second(1_000).unwrap(),
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });
    assert_eq!(waiting.effective_status(now), AgentStatus::Waiting);

    waiting.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));
    assert_eq!(waiting.effective_status(now), AgentStatus::Idle);
}

#[test]
fn effective_status_projects_hookless_turn_settle_markers() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut plan = test_agent(AgentStatus::Running, 1_000);
    let plan_context = context_settle(Some(1_010), TurnSettleOutcome::PlanProposed);
    plan.context = Some(plan_context);
    assert_eq!(plan.effective_status(now), AgentStatus::Waiting);
    assert!(plan.is_awaiting_input());

    let mut native = test_agent(AgentStatus::Running, 1_000);
    let native_context = context_settle(Some(1_010), TurnSettleOutcome::NativeWait);
    native.context = Some(native_context);
    assert_eq!(native.effective_status(now), AgentStatus::Waiting);
    assert!(native.is_awaiting_input());

    let mut stale_native = test_agent(AgentStatus::Running, 1_000);
    let stale_native_context = context_settle(Some(990), TurnSettleOutcome::NativeWait);
    stale_native.context = Some(stale_native_context);
    assert_eq!(stale_native.effective_status(now), AgentStatus::Running);
    assert!(!stale_native.is_awaiting_input());

    let mut stale_plan = test_agent(AgentStatus::Running, 1_000);
    let stale_plan_context = context_settle(Some(990), TurnSettleOutcome::PlanProposed);
    stale_plan.context = Some(stale_plan_context);
    assert_eq!(stale_plan.effective_status(now), AgentStatus::Running);
    assert!(!stale_plan.is_awaiting_input());

    let mut complete = test_agent(AgentStatus::Running, 1_000);
    complete.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Complete));
    assert_eq!(complete.effective_status(now), AgentStatus::Success);

    let mut interrupted = test_agent(AgentStatus::Running, 1_000);
    interrupted.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));
    assert_eq!(interrupted.effective_status(now), AgentStatus::Idle);

    let mut interrupted_waiting = test_agent(AgentStatus::Waiting, 1_000);
    interrupted_waiting.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));
    assert_eq!(interrupted_waiting.effective_status(now), AgentStatus::Idle);

    let mut stale_waiting = test_agent(AgentStatus::Waiting, 1_000);
    stale_waiting.context = Some(context_settle(Some(990), TurnSettleOutcome::Interrupted));
    assert_eq!(stale_waiting.effective_status(now), AgentStatus::Waiting);

    let mut stale = test_agent(AgentStatus::Running, 1_000);
    stale.context = Some(context_settle(Some(990), TurnSettleOutcome::Complete));
    assert_eq!(stale.effective_status(now), AgentStatus::Running);

    let mut non_running = test_agent(AgentStatus::Idle, 1_000);
    non_running.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Complete));
    assert_eq!(non_running.effective_status(now), AgentStatus::Idle);

    let mut parked = test_agent(AgentStatus::Running, 1_000);
    let mut context = context_error(TurnErrorClass::PausedRateLimit, 1_010);
    context.settle = Some(TurnSettle::new(
        Timestamp::from_second(1_010).unwrap(),
        TurnSettleOutcome::Complete,
    ));
    parked.context = Some(context);
    assert_eq!(parked.effective_status(now), AgentStatus::Paused);
}

#[test]
fn open_turn_predicate_follows_lifecycle_and_rest_certificates() {
    for status in [AgentStatus::Running, AgentStatus::Waiting] {
        assert!(test_agent(status, 1_000).holds_open_turn(), "{status:?}");
    }
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        assert!(!test_agent(status, 1_000).holds_open_turn(), "{status:?}");
    }

    for class in [
        TurnErrorClass::PausedSpendLimit,
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedOverloaded,
        TurnErrorClass::Unknown,
        TurnErrorClass::Failed,
    ] {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.context = Some(context_error(class, 1_010));
        assert!(!agent.holds_open_turn(), "{class:?}");

        agent.last_activity = Timestamp::from_second(1_010).unwrap();
        assert!(agent.holds_open_turn(), "stale {class:?}");
    }

    for outcome in [TurnSettleOutcome::Complete, TurnSettleOutcome::Interrupted] {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.context = Some(context_settle(Some(1_010), outcome));
        assert!(!agent.holds_open_turn(), "{outcome:?}");
    }
    for outcome in [
        TurnSettleOutcome::PlanProposed,
        TurnSettleOutcome::NativeWait,
    ] {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.context = Some(context_settle(Some(1_010), outcome));
        assert!(agent.holds_open_turn(), "{outcome:?}");
    }

    let mut waiting = test_agent(AgentStatus::Waiting, 1_000);
    waiting.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));
    assert!(!waiting.holds_open_turn());

    let mut parked = test_agent(AgentStatus::Running, 1_000);
    parked.phase = TurnPhase::Parked;
    assert!(!parked.holds_open_turn());

    let mut budget_parked = test_agent(AgentStatus::Running, 1_000);
    budget_parked.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.25,
        window: crate::agents::BudgetWindow::Session,
        at: Timestamp::from_second(1_000).unwrap(),
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });
    assert!(!budget_parked.holds_open_turn());
}

#[test]
fn open_turn_and_effective_status_are_consistent() {
    let now = Timestamp::from_second(2_000).unwrap();
    fn assert_consistent(agent: &AgentState, resting_running_exception: bool, now: Timestamp) {
        let status_is_open = matches!(
            agent.effective_status(now),
            AgentStatus::Running | AgentStatus::Waiting
        );
        assert!(
            !agent.holds_open_turn() || status_is_open,
            "an open turn must render active: {agent:?}"
        );
        assert!(
            !agent.is_awaiting_input() || agent.holds_open_turn(),
            "a row awaiting input must still hold its turn: {agent:?}"
        );
        if !resting_running_exception {
            assert_eq!(
                agent.holds_open_turn(),
                status_is_open,
                "an active projection must hold its turn: {agent:?}"
            );
        }
    }

    for status in [
        AgentStatus::Running,
        AgentStatus::Waiting,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        assert_consistent(&test_agent(status, 1_000), false, now);
    }
    let reviewing = auto_review_permission();
    for second in [1_059, 1_060] {
        assert_consistent(&reviewing, false, Timestamp::from_second(second).unwrap());
    }
    for class in [
        TurnErrorClass::PausedSpendLimit,
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedOverloaded,
        TurnErrorClass::Unknown,
        TurnErrorClass::Failed,
    ] {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.context = Some(context_error(class, 1_010));
        assert_consistent(
            &agent,
            matches!(class, TurnErrorClass::Unknown | TurnErrorClass::Failed),
            now,
        );
    }
    for outcome in [
        TurnSettleOutcome::PlanProposed,
        TurnSettleOutcome::NativeWait,
        TurnSettleOutcome::Complete,
        TurnSettleOutcome::Interrupted,
    ] {
        let mut agent = test_agent(AgentStatus::Running, 1_000);
        agent.context = Some(context_settle(Some(1_010), outcome));
        assert_consistent(&agent, false, now);
    }

    let budget_park = crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.25,
        window: crate::agents::BudgetWindow::Session,
        at: Timestamp::from_second(1_000).unwrap(),
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    };
    for outcome in [
        TurnSettleOutcome::PlanProposed,
        TurnSettleOutcome::NativeWait,
    ] {
        let mut budget_parked = test_agent(AgentStatus::Running, 1_000);
        budget_parked.budget_park = Some(budget_park.clone());
        budget_parked.context = Some(context_settle(Some(1_010), outcome));
        assert_consistent(&budget_parked, false, now);

        let mut background_parked = budget_parked;
        background_parked.budget_park = None;
        background_parked.phase = TurnPhase::Parked;
        assert_consistent(&background_parked, false, now);
    }
}

#[test]
fn answered_waiting_reads_running_and_reasoning() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut agent = test_agent(AgentStatus::Waiting, 1_010);
    agent.waiting_since = Some(Timestamp::from_second(1_000).unwrap());
    assert_eq!(agent.effective_status(now), AgentStatus::Running);
    assert_eq!(
        agent.rowless_status(&ParkDemotion::default(), now),
        (AgentStatus::Running, TurnPhase::Reasoning)
    );
}

fn auto_review_permission() -> AgentState {
    let mut agent = test_agent(AgentStatus::Waiting, 1_000);
    agent.kind = AgentKind::new_unchecked("codex");
    agent.mode = Some(crate::agents::PermissionMode::Auto);
    agent.waiting_since = Some(agent.last_activity);
    agent.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::new(),
        kind: AskKind::Permission,
        detail: Some("shell: cargo test".to_owned()),
        native_key: None,
        since: agent.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    agent
}

fn ended_permission_turn(class: TurnErrorClass, at: i64) -> AgentState {
    let mut agent = auto_review_permission();
    let mut context = context_error(class, at);
    let error = context.turn_error.as_mut().unwrap();
    error.ended_turn = true;
    error.label = Some("Selected model is at capacity. Please try a different model.".to_owned());
    agent.context = Some(context);
    agent
}

#[test]
fn turn_ending_pause_releases_permission_before_and_after_review() {
    let mut agent = ended_permission_turn(TurnErrorClass::PausedOverloaded, 1_010);
    for second in [1_059, 1_061, 1_090] {
        let now = Timestamp::from_second(second).unwrap();
        assert!(!agent.holds_open_turn(), "at {second}");
        assert!(!agent.is_awaiting_input());
        assert!(!agent.is_asking());
        assert!(agent.attention_ask(now).is_none());
        assert_eq!(agent.permission_review_until(), None);
        assert_eq!(agent.actionable_asks().count(), 0);
        assert_eq!(agent.effective_status(now), AgentStatus::Paused);
        assert_eq!(
            agent.displayed_turn_error(now).unwrap().1.label.as_deref(),
            Some("Selected model is at capacity. Please try a different model.")
        );
        assert_eq!(
            agent.rowless_status(&ParkDemotion::default(), now),
            (AgentStatus::Paused, TurnPhase::Idle)
        );
    }

    agent.status = AgentStatus::Running;
    agent.phase = TurnPhase::Reasoning;
    agent.last_activity = Timestamp::from_second(1_011).unwrap();
    agent.waiting_since = None;
    agent.open_ask = None;
    assert_eq!(
        agent.effective_status(agent.last_activity),
        AgentStatus::Running
    );
    assert!(agent.displayed_turn_error(agent.last_activity).is_none());
    assert!(agent.holds_open_turn());
}

#[test]
fn turn_ended_non_auto_permission_reserves_input_but_not_attention() {
    for mode in [None, Some(crate::agents::PermissionMode::Ask)] {
        let mut agent = ended_permission_turn(TurnErrorClass::PausedOverloaded, 1_010);
        agent.mode = mode;
        for second in [1_059, 1_061] {
            let now = Timestamp::from_second(second).unwrap();
            assert!(agent.is_awaiting_input(), "{mode:?} at {second}");
            assert!(!agent.holds_open_turn());
            assert!(!agent.is_asking());
            assert!(agent.attention_ask(now).is_none());
            assert_eq!(agent.permission_review_until(), None);
            assert_eq!(agent.actionable_asks().count(), 0);
            assert_eq!(agent.effective_status(now), AgentStatus::Paused);
            assert_eq!(
                agent.displayed_turn_error(now).unwrap().1.label.as_deref(),
                Some("Selected model is at capacity. Please try a different model.")
            );
            assert_eq!(
                agent.rowless_status(&ParkDemotion::default(), now),
                (AgentStatus::Paused, TurnPhase::Idle)
            );
        }

        let mut answered = agent.clone();
        answered.last_activity = Timestamp::from_second(1_005).unwrap();
        assert!(
            !answered.is_awaiting_input(),
            "{mode:?} answered before the error"
        );
        assert_eq!(
            answered.effective_status(Timestamp::from_second(1_061).unwrap()),
            AgentStatus::Paused
        );

        agent.last_activity = Timestamp::from_second(1_011).unwrap();
        assert!(!agent.is_awaiting_input());
        assert!(agent.displayed_turn_error(agent.last_activity).is_none());
        assert_eq!(
            agent.effective_status(agent.last_activity),
            AgentStatus::Running
        );
    }
}

#[test]
fn turn_ended_yolo_permission_releases_input() {
    let mut agent = ended_permission_turn(TurnErrorClass::PausedOverloaded, 1_010);
    agent.mode = Some(crate::agents::PermissionMode::Yolo);
    let now = Timestamp::from_second(1_061).unwrap();
    assert!(!agent.is_awaiting_input());
    assert!(!agent.holds_open_turn());
    assert!(agent.attention_ask(now).is_none());
    assert_eq!(agent.effective_status(now), AgentStatus::Paused);

    agent.mode = Some(crate::agents::PermissionMode::AutoApprove);
    assert!(
        !agent.is_awaiting_input(),
        "AutoApprove releases input like Auto"
    );
    assert!(agent.attention_ask(now).is_none());
    assert_eq!(agent.effective_status(now), AgentStatus::Paused);

    agent.mode = Some(crate::agents::PermissionMode::Plan);
    assert!(agent.is_awaiting_input(), "Plan keeps the pane reserved");
}

#[test]
fn agent_state_auto_approve_wire_stays_readable_by_four_mode_binaries() {
    #[derive(serde::Deserialize, Debug, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    enum LegacyPermissionMode {
        Auto,
        Ask,
        Yolo,
        Plan,
    }
    #[derive(serde::Deserialize)]
    struct LegacyAgentState {
        #[serde(default)]
        mode: Option<LegacyPermissionMode>,
    }

    let mut row = crate::testkit::agent_state("claude", "aa-row", Timestamp::UNIX_EPOCH);
    row.mode = Some(crate::agents::PermissionMode::AutoApprove);
    let value = serde_json::to_value(&row).unwrap();
    assert_eq!(value["mode"], serde_json::json!("auto"));
    assert_eq!(value["auto_approve"], serde_json::json!(true));
    let decoded: AgentState = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        decoded.mode,
        Some(crate::agents::PermissionMode::AutoApprove)
    );
    let legacy: LegacyAgentState = serde_json::from_value(value).unwrap();
    assert_eq!(legacy.mode, Some(LegacyPermissionMode::Auto));

    let mut direct = serde_json::to_value(&row).unwrap();
    direct["mode"] = serde_json::json!("auto-approve");
    direct.as_object_mut().unwrap().remove("auto_approve");
    let decoded: AgentState = serde_json::from_value(direct).unwrap();
    assert_eq!(
        decoded.mode,
        Some(crate::agents::PermissionMode::AutoApprove)
    );

    row.mode = Some(crate::agents::PermissionMode::Auto);
    let auto_value = serde_json::to_value(&row).unwrap();
    assert_eq!(auto_value["mode"], serde_json::json!("auto"));
    assert!(auto_value.get("auto_approve").is_none());
}

#[test]
fn agent_state_diff_review_wire_stays_readable_by_three_kind_binaries() {
    #[derive(serde::Deserialize, Debug, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    enum LegacyAskKind {
        Permission,
        PlanApproval,
        Question,
    }
    #[derive(serde::Deserialize)]
    struct LegacyOpenAsk {
        kind: LegacyAskKind,
    }
    #[derive(serde::Deserialize)]
    struct LegacyAgentState {
        #[serde(default)]
        open_ask: Option<LegacyOpenAsk>,
    }

    let since = Timestamp::from_second(1_000).unwrap();
    let mut row = crate::testkit::agent_state("grok", "diff-row", since);
    row.status = AgentStatus::Waiting;
    row.waiting_since = Some(since);
    row.open_ask = Some(OpenAsk {
        id: AskId::new(),
        kind: AskKind::DiffReview,
        detail: Some("Diff review requested".to_owned()),
        extra_questions: 0,
        native_key: Some("prompt-1".to_owned()),
        since,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let value = serde_json::to_value(&row).unwrap();
    assert_eq!(value["open_ask"]["kind"], serde_json::json!("permission"));
    assert_eq!(value["open_ask"]["diff_review"], serde_json::json!(true));
    let decoded: AgentState = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        decoded.open_ask.as_ref().map(|ask| ask.kind),
        Some(AskKind::DiffReview)
    );
    let legacy: LegacyAgentState = serde_json::from_value(value).unwrap();
    assert_eq!(
        legacy.open_ask.map(|ask| ask.kind),
        Some(LegacyAskKind::Permission)
    );

    let mut direct = serde_json::to_value(&row).unwrap();
    direct["open_ask"]["kind"] = serde_json::json!("diff_review");
    direct["open_ask"]
        .as_object_mut()
        .unwrap()
        .remove("diff_review");
    let decoded: AgentState = serde_json::from_value(direct).unwrap();
    assert_eq!(
        decoded.open_ask.as_ref().map(|ask| ask.kind),
        Some(AskKind::DiffReview)
    );

    for (kind, wire) in [
        (AskKind::Permission, "permission"),
        (AskKind::PlanApproval, "plan_approval"),
        (AskKind::Question, "question"),
    ] {
        row.open_ask.as_mut().unwrap().kind = kind;
        let other = serde_json::to_value(&row).unwrap();
        assert_eq!(other["open_ask"]["kind"], serde_json::json!(wire));
        assert!(other["open_ask"].get("diff_review").is_none());
    }
}

#[test]
fn turn_ending_failure_releases_permission_and_displays_failed() {
    let agent = ended_permission_turn(TurnErrorClass::Failed, 1_010);
    let now = Timestamp::from_second(1_061).unwrap();
    assert_eq!(
        agent.rowless_status(&ParkDemotion::default(), now),
        (AgentStatus::Failed, TurnPhase::Idle)
    );
    assert!(!agent.holds_open_turn());
    assert!(!agent.is_awaiting_input());
    assert!(!agent.is_asking());
    assert_eq!(agent.actionable_asks().count(), 0);
    assert!(agent.attention_ask(now).is_none());
}

#[test]
fn stale_tied_and_mid_turn_errors_keep_permission_waiting() {
    let now = Timestamp::from_second(1_061).unwrap();
    for (at, ended_turn) in [(990, true), (1_000, true), (1_010, false)] {
        let mut agent = ended_permission_turn(TurnErrorClass::PausedOverloaded, at);
        agent
            .context
            .as_mut()
            .unwrap()
            .turn_error
            .as_mut()
            .unwrap()
            .ended_turn = ended_turn;
        assert_eq!(
            agent.effective_status(now),
            AgentStatus::Waiting,
            "{at}, {ended_turn}"
        );
        assert_eq!(
            WaitingResolution::resolve(
                agent.status,
                agent.context.as_ref(),
                agent.last_activity,
                Some(&agent),
                now
            ),
            WaitingResolution::Held
        );
        assert!(agent.holds_open_turn());
        assert!(agent.is_awaiting_input());
        assert!(agent.is_asking());
        assert!(agent.displayed_turn_error(now).is_none());
        assert_eq!(agent.actionable_asks().count(), 1);
        assert_eq!(agent.attention_ask(now), agent.open_ask.as_ref());
    }
}

#[test]
fn newer_question_and_plan_asks_keep_pane_input_reserved() {
    let now = Timestamp::from_second(1_061).unwrap();
    for kind in [AskKind::Question, AskKind::PlanApproval] {
        let mut agent = ended_permission_turn(TurnErrorClass::PausedOverloaded, 990);
        let ask = agent.open_ask.as_mut().unwrap();
        ask.kind = kind;
        ask.native_key = Some("native-ask".to_owned());
        assert_eq!(
            agent.effective_status(now),
            AgentStatus::Waiting,
            "{kind:?}"
        );
        assert!(agent.is_awaiting_input());
        assert!(agent.holds_open_turn());
        assert!(agent.is_asking());
        assert_eq!(agent.attention_ask(now), agent.open_ask.as_ref());
        assert_eq!(agent.actionable_asks().count(), 1);
    }
}

#[test]
fn codex_auto_permission_waits_for_review_before_attention() {
    for mode in [
        crate::agents::PermissionMode::Auto,
        crate::agents::PermissionMode::AutoApprove,
    ] {
        let mut agent = auto_review_permission();
        agent.mode = Some(mode);
        let expected_until = Timestamp::from_second(1_060).unwrap();
        assert_eq!(agent.permission_review_until(), Some(expected_until));
        for (second, status, phase) in [
            (1_000, AgentStatus::Running, TurnPhase::Reasoning),
            (1_059, AgentStatus::Running, TurnPhase::Reasoning),
            (1_060, AgentStatus::Waiting, TurnPhase::Idle),
            (1_061, AgentStatus::Waiting, TurnPhase::Idle),
        ] {
            let now = Timestamp::from_second(second).unwrap();
            assert_eq!(
                agent.is_reviewing_permission(now),
                second < 1_060,
                "{mode:?} at {second}"
            );
            assert_eq!(agent.effective_status(now), status, "{mode:?} at {second}");
            assert_eq!(agent.rested_status(now), status, "{mode:?} at {second}");
            assert_eq!(
                agent.rowless_status(&ParkDemotion::default(), now),
                (status, phase)
            );
            assert!(agent.is_awaiting_input());
            assert!(agent.holds_open_turn());
            assert_eq!(agent.actionable_asks().count(), 1);
            assert_eq!(
                agent.attention_ask(now),
                (second >= 1_060).then(|| agent.open_ask.as_ref().unwrap())
            );
        }

        let mut answered = agent.clone();
        answered.last_activity = Timestamp::from_second(1_010).unwrap();
        assert!(!answered.is_awaiting_input());
        assert!(answered.attention_ask(answered.last_activity).is_none());
        assert_eq!(
            answered.effective_status(answered.last_activity),
            AgentStatus::Running
        );
        answered.context = Some(context_settle(Some(1_020), TurnSettleOutcome::Interrupted));
        assert_eq!(
            answered.effective_status(Timestamp::from_second(1_030).unwrap()),
            AgentStatus::Idle
        );
    }

    let agent = auto_review_permission();
    for (kind, mode, ask_kind) in [
        (
            "claude",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::Permission,
        ),
        (
            "claude",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::Permission,
        ),
        ("codex", None, AskKind::Permission),
        (
            "codex",
            Some(crate::agents::PermissionMode::Ask),
            AskKind::Permission,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Yolo),
            AskKind::Permission,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Plan),
            AskKind::Permission,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::Question,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::Question,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::DiffReview,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::DiffReview,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::PlanApproval,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::PlanApproval,
        ),
    ] {
        let mut other = agent.clone();
        other.kind = AgentKind::new_unchecked(kind);
        other.mode = mode;
        other.open_ask.as_mut().unwrap().kind = ask_kind;
        assert_eq!(
            other.effective_status(agent.last_activity),
            AgentStatus::Waiting
        );
        assert_eq!(
            other.attention_ask(agent.last_activity),
            other.open_ask.as_ref()
        );
    }
}

#[test]
fn completed_permission_cell_closes_only_its_keyless_auto_ask() {
    for mode in [
        crate::agents::PermissionMode::Auto,
        crate::agents::PermissionMode::AutoApprove,
    ] {
        let mut agent = auto_review_permission();
        agent.mode = Some(mode);
        let since = agent.open_ask.as_ref().unwrap().since;
        assert_eq!(agent.settleable_permission_since(), Some(since), "{mode:?}");
        agent.context = Some(AgentContext {
            permission_settle: Some(crate::agents::context::PermissionSettle {
                ask_since: since,
                at: Timestamp::from_second(1_010).unwrap(),
            }),
            ..Default::default()
        });
        for second in [1_010, 1_059, 1_060, 1_061, 1_090] {
            let now = Timestamp::from_second(second).unwrap();
            assert!(!agent.is_awaiting_input(), "{mode:?} at {second}");
            assert!(agent.attention_ask(now).is_none());
            assert_eq!(agent.permission_review_until(), None);
            assert_eq!(agent.actionable_asks().count(), 0);
            assert_eq!(agent.effective_status(now), AgentStatus::Running);
            assert_eq!(
                agent.rowless_status(&ParkDemotion::default(), now),
                (AgentStatus::Running, TurnPhase::Reasoning)
            );
            assert!(agent.holds_open_turn());
        }

        let now = Timestamp::from_second(1_061).unwrap();
        for (ask_since, at) in [(999, 1_010), (1_000, 1_000), (1_000, 999)] {
            let mut other = agent.clone();
            other.context.as_mut().unwrap().permission_settle =
                Some(crate::agents::context::PermissionSettle {
                    ask_since: Timestamp::from_second(ask_since).unwrap(),
                    at: Timestamp::from_second(at).unwrap(),
                });
            assert!(other.is_awaiting_input(), "{mode:?}, {ask_since}, {at}");
            assert_eq!(other.effective_status(now), AgentStatus::Waiting);
            assert!(other.attention_ask(now).is_some());
        }

        agent.open_ask.as_mut().unwrap().since = Timestamp::from_second(1_011).unwrap();
        agent.waiting_since = Some(Timestamp::from_second(1_011).unwrap());
        assert!(
            agent.is_awaiting_input(),
            "{mode:?}: a second PermissionRequest restamps the ask"
        );
        assert_eq!(
            agent.effective_status(Timestamp::from_second(1_071).unwrap()),
            AgentStatus::Waiting
        );
    }

    let mut agent = auto_review_permission();
    let since = agent.open_ask.as_ref().unwrap().since;
    agent.context = Some(AgentContext {
        permission_settle: Some(crate::agents::context::PermissionSettle {
            ask_since: since,
            at: Timestamp::from_second(1_010).unwrap(),
        }),
        ..Default::default()
    });
    let now = Timestamp::from_second(1_061).unwrap();
    for (kind, mode, ask_kind, native_key) in [
        (
            "codex",
            Some(crate::agents::PermissionMode::Ask),
            AskKind::Permission,
            None,
        ),
        ("codex", None, AskKind::Permission, None),
        (
            "codex",
            Some(crate::agents::PermissionMode::Yolo),
            AskKind::Permission,
            None,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Plan),
            AskKind::Permission,
            None,
        ),
        (
            "claude",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::Permission,
            None,
        ),
        (
            "claude",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::Permission,
            None,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::Question,
            None,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::Question,
            None,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::PlanApproval,
            None,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::PlanApproval,
            None,
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::Auto),
            AskKind::Permission,
            Some("native"),
        ),
        (
            "codex",
            Some(crate::agents::PermissionMode::AutoApprove),
            AskKind::Permission,
            Some("native"),
        ),
    ] {
        let mut other = agent.clone();
        other.kind = AgentKind::new_unchecked(kind);
        other.mode = mode;
        other.open_ask.as_mut().unwrap().kind = ask_kind;
        other.open_ask.as_mut().unwrap().native_key = native_key.map(str::to_owned);
        assert!(
            other.is_awaiting_input(),
            "{kind}, {mode:?}, {ask_kind:?}, {native_key:?}"
        );
        assert_eq!(other.settleable_permission_since(), None);
        assert_eq!(other.effective_status(now), AgentStatus::Waiting);
        assert!(other.attention_ask(now).is_some());
    }
}

#[test]
fn waiting_without_answer_evidence_stays_waiting() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut agent = test_agent(AgentStatus::Waiting, 1_010);
    for waiting_since in [None, Some(agent.last_activity)] {
        agent.waiting_since = waiting_since;
        assert_eq!(agent.effective_status(now), AgentStatus::Waiting);
        assert_eq!(
            agent.rowless_status(&ParkDemotion::default(), now),
            (AgentStatus::Waiting, TurnPhase::Idle)
        );
    }
    agent.waiting_since = Some(Timestamp::from_second(1_000).unwrap());
    agent.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Question,
        detail: None,
        native_key: Some("ask-call".to_owned()),
        since: agent.waiting_since.unwrap(),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    assert_eq!(agent.effective_status(now), AgentStatus::Waiting);
    assert_eq!(
        agent.rowless_status(&ParkDemotion::default(), now),
        (AgentStatus::Waiting, TurnPhase::Idle)
    );
}

#[test]
fn answered_waiting_admits_running_settle_markers() {
    let now = Timestamp::from_second(2_000).unwrap();
    for (outcome, expected) in [
        (TurnSettleOutcome::Complete, AgentStatus::Success),
        (TurnSettleOutcome::Interrupted, AgentStatus::Idle),
        (TurnSettleOutcome::NativeWait, AgentStatus::Waiting),
        (TurnSettleOutcome::PlanProposed, AgentStatus::Waiting),
    ] {
        let mut agent = test_agent(AgentStatus::Waiting, 1_010);
        agent.waiting_since = Some(Timestamp::from_second(1_000).unwrap());
        agent.context = Some(context_settle(Some(1_020), outcome));
        assert_eq!(agent.effective_status(now), expected, "{outcome:?}");
        assert_eq!(
            agent.rowless_status(&ParkDemotion::default(), now),
            (expected, TurnPhase::Idle),
            "{outcome:?}"
        );
    }
}

#[test]
fn answered_waiting_admits_running_turn_errors() {
    let now = Timestamp::from_second(2_000).unwrap();
    for (class, effective, rowless) in [
        (
            TurnErrorClass::PausedOverloaded,
            AgentStatus::Paused,
            AgentStatus::Paused,
        ),
        (
            TurnErrorClass::Failed,
            AgentStatus::Failed,
            AgentStatus::Failed,
        ),
    ] {
        let mut agent = test_agent(AgentStatus::Waiting, 1_010);
        agent.waiting_since = Some(Timestamp::from_second(1_000).unwrap());
        agent.context = Some(context_error(class, 1_020));
        assert_eq!(agent.effective_status(now), effective, "{class:?}");
        assert_eq!(
            agent.displayed_turn_error(now).map(|(class, _)| class),
            Some(class)
        );
        assert_eq!(
            agent.rowless_status(&ParkDemotion::default(), now),
            (rowless, TurnPhase::Idle),
            "{class:?}"
        );
        if class.pauses_turn() {
            let demotion = ParkDemotion::new(
                &BTreeMap::new(),
                BTreeSet::from([(agent.kind.clone(), agent.agent_id.clone())]),
                agent.last_activity,
            );
            assert_eq!(
                agent.rowless_status(&demotion, now),
                (AgentStatus::Failed, TurnPhase::Idle)
            );
        }
    }
}

#[test]
fn answered_waiting_admits_budget_parks() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut agent = test_agent(AgentStatus::Waiting, 1_010);
    agent.waiting_since = Some(Timestamp::from_second(1_000).unwrap());
    agent.budget_park = Some(BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.25,
        window: BudgetWindow::Session,
        at: agent.last_activity,
        scope: BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });
    assert_eq!(agent.effective_status(now), AgentStatus::Paused);
    assert_eq!(
        agent.rowless_status(&ParkDemotion::default(), now),
        (AgentStatus::Paused, TurnPhase::Idle)
    );
}

#[test]
fn answered_waiting_child_stalls_mid_turn() {
    let mut agent = test_agent(AgentStatus::Waiting, 1_010);
    agent.waiting_since = Some(Timestamp::from_second(1_000).unwrap());
    agent.parent_agent_id = Some("parent".into());
    agent.launch_depth = Some(1);
    assert_eq!(
        agent.silent_child_for(
            &[],
            &ParkDemotion::default(),
            Timestamp::from_second(2_810).unwrap(),
            1_800,
            60,
        ),
        Some(ChildSilence::Stalled(1_800, ChildStall::MidTurn))
    );
}

#[test]
fn keyed_wait_outranks_newer_activity_while_keyless_wait_self_clears() {
    let waiting_since = Timestamp::from_second(1_000).unwrap();
    let mut keyed = test_agent(AgentStatus::Waiting, 1_010);
    keyed.waiting_since = Some(waiting_since);
    keyed.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Question,
        detail: Some("Which route?".to_owned()),
        native_key: Some("ask-call".to_owned()),
        since: waiting_since,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    assert!(keyed.is_awaiting_input());

    keyed.waiting_since = None;
    assert!(keyed.is_awaiting_input());
    keyed.waiting_since = Some(waiting_since);

    let mut keyless = keyed;
    keyless.open_ask.as_mut().unwrap().native_key = None;
    assert!(!keyless.is_awaiting_input());
}

#[test]
fn an_admitted_interruption_marker_releases_a_waiting_ask() {
    let waiting_since = Timestamp::from_second(1_000).unwrap();
    let mut keyed = test_agent(AgentStatus::Waiting, 1_000);
    keyed.waiting_since = Some(waiting_since);
    keyed.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Question,
        detail: Some("Which route?".to_owned()),
        native_key: Some("toolu_ask".to_owned()),
        since: waiting_since,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let mut keyless = keyed.clone();
    keyless.open_ask.as_mut().unwrap().native_key = None;

    for mut agent in [keyed, keyless] {
        let has_key = agent.open_ask.as_ref().unwrap().native_key.is_some();
        assert!(agent.is_awaiting_input(), "keyed: {has_key}");

        agent.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));
        assert!(!agent.is_awaiting_input(), "keyed: {has_key}");

        agent.context = Some(context_settle(Some(990), TurnSettleOutcome::Interrupted));
        assert!(agent.is_awaiting_input(), "keyed: {has_key}");
    }
}

#[test]
fn displayed_turn_error_projects_active_running_marker() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut agent = test_agent(AgentStatus::Running, 1_000);
    agent.context = Some(context_error(TurnErrorClass::PausedOverloaded, 1_010));

    assert_eq!(
        agent.displayed_turn_error(now).map(|(class, error)| (
            class,
            error.label.as_deref(),
            error.at.as_second()
        )),
        Some((
            TurnErrorClass::PausedOverloaded,
            Some("provider parked"),
            1_010
        ))
    );
}

#[test]
fn displayed_turn_error_projects_terminal_marker_in_current_turn() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut agent = test_agent(AgentStatus::Failed, 1_100);
    agent.turn_started_at = Some(Timestamp::from_second(1_000).unwrap());
    agent.context = Some(context_error(TurnErrorClass::Failed, 1_010));

    assert_eq!(
        agent.displayed_turn_error(now).map(|(class, error)| (
            class,
            error.label.as_deref(),
            error.at.as_second()
        )),
        Some((TurnErrorClass::Failed, Some("provider parked"), 1_010))
    );
}

#[test]
fn displayed_turn_error_self_clears_when_marker_is_stale() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut running = test_agent(AgentStatus::Running, 1_100);
    running.context = Some(context_error(TurnErrorClass::PausedOverloaded, 1_000));
    assert_eq!(running.displayed_turn_error(now), None);

    let mut failed = test_agent(AgentStatus::Failed, 1_100);
    failed.turn_started_at = Some(Timestamp::from_second(1_050).unwrap());
    failed.context = Some(context_error(TurnErrorClass::Failed, 1_000));
    assert_eq!(failed.displayed_turn_error(now), None);
}

#[test]
fn context_severity_honours_custom_and_misordered_bands() {
    use crate::config::{ContextBand, ContextMeterConfig};
    let tight = ContextMeterConfig {
        green: ContextBand {
            percent: 10,
            tokens: 1_000,
        },
        yellow: ContextBand {
            percent: 20,
            tokens: 2_000,
        },
        amber: ContextBand {
            percent: 30,
            tokens: 3_000,
        },
        red: ContextBand {
            percent: 40,
            tokens: 4_000,
        },
        ..ContextMeterConfig::default()
    };
    assert_eq!(
        ContextSeverity::classify(5, Some(500), &tight),
        ContextSeverity::Calm
    );
    assert_eq!(
        ContextSeverity::classify(25, Some(0), &tight),
        ContextSeverity::Yellow
    );
    assert_eq!(
        ContextSeverity::classify(35, Some(0), &tight),
        ContextSeverity::Amber
    );
    assert_eq!(
        ContextSeverity::classify(5, Some(4_000), &tight),
        ContextSeverity::Red
    );

    let misordered = ContextMeterConfig {
        green: ContextBand {
            percent: 95,
            tokens: 950_000,
        },
        yellow: ContextBand {
            percent: 90,
            tokens: 900_000,
        },
        amber: ContextBand {
            percent: 80,
            tokens: 800_000,
        },
        red: ContextBand {
            percent: 50,
            tokens: 500_000,
        },
        ..ContextMeterConfig::default()
    };
    assert_eq!(
        ContextSeverity::classify(60, None, &misordered),
        ContextSeverity::Red
    );
}

#[test]
fn attention_predicates_split_actionable_from_parked() {
    for status in [AgentStatus::Waiting, AgentStatus::Failed] {
        assert!(status.is_attention());
        assert!(status.is_actionable());
        assert!(status.needs_a_look());
    }
    assert!(AgentStatus::Paused.is_attention());
    assert!(!AgentStatus::Paused.is_actionable());
    assert!(AgentStatus::Paused.needs_a_look());
    assert!(!AgentStatus::Success.is_attention());
    assert!(!AgentStatus::Success.is_actionable());
    assert!(AgentStatus::Success.needs_a_look());
    for status in [AgentStatus::Running, AgentStatus::Idle] {
        assert!(!status.is_attention());
        assert!(!status.is_actionable());
        assert!(!status.needs_a_look());
    }
}

#[test]
fn agent_status_round_trips_including_paused() {
    for status in [
        AgentStatus::Running,
        AgentStatus::Waiting,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        let wire = serde_json::to_string(&status).unwrap();
        let back: AgentStatus = serde_json::from_str(&wire).unwrap();
        assert_eq!(status, back);
    }
    assert_eq!(
        serde_json::to_string(&AgentStatus::Paused).unwrap(),
        "\"paused\""
    );
}

fn session_row_id(agents: &[AgentState], session: &AgentState) -> Option<String> {
    session_row(agents, session).map(|row| row.agent_id.to_string())
}

#[test]
fn session_row_keeps_a_key_that_still_names_a_row() {
    let mut exact = AgentState::stub("claude", "launch_closed", AgentStatus::Success);
    exact.ended_at = Some(Timestamp::now());
    let mut adopter = AgentState::stub("claude", "adopter", AgentStatus::Idle);
    adopter.launch_id = Some("launch_closed".into());
    assert_eq!(
        session_row_id(&[exact.clone(), adopter], &exact),
        Some("launch_closed".to_owned()),
        "an ended row that still names the key is the row"
    );
}

#[test]
fn session_row_moves_a_provisional_key_only_to_its_one_unended_adopter() {
    let reservation = AgentState::stub("claude", "launch_closed", AgentStatus::Running);
    let mut adopter = AgentState::stub("claude", "adopter", AgentStatus::Idle);
    adopter.launch_id = Some("launch_closed".into());
    assert_eq!(
        session_row_id(std::slice::from_ref(&adopter), &reservation),
        Some("adopter".to_owned())
    );

    let mut peer = adopter.clone();
    peer.agent_id = "peer".into();
    assert_eq!(
        session_row_id(&[adopter.clone(), peer.clone()], &reservation),
        None,
        "two unended adopters are no evidence for either"
    );
    peer.ended_at = Some(Timestamp::now());
    assert_eq!(
        session_row_id(&[adopter.clone(), peer], &reservation),
        Some("adopter".to_owned())
    );

    let mut other_kind = adopter.clone();
    other_kind.kind = AgentKind::new_unchecked("codex");
    assert_eq!(session_row_id(&[other_kind], &reservation), None);

    let mut swap = AgentState::stub("claude", "launch_swap", AgentStatus::Running);
    swap.launch_id = Some("launch_closed".into());
    swap.epoch = 1;
    let mut replaced = adopter.clone();
    replaced.agent_id = "replaced".into();
    let mut registered = adopter.clone();
    registered.agent_id = "registered".into();
    registered.epoch = 1;
    assert_eq!(
        session_row_id(&[replaced, registered], &swap),
        Some("registered".to_owned())
    );

    let real = AgentState::stub("claude", "real-session", AgentStatus::Idle);
    let mut namesake = adopter;
    namesake.launch_id = Some("real-session".into());
    assert_eq!(
        session_row_id(&[namesake], &real),
        None,
        "only a provisional key moves"
    );
}

#[test]
fn a_provider_rest_interrupts_only_a_turn_the_hooks_hold_open() {
    let reported_at = Timestamp::from_second(1_050).unwrap();
    let mut parked = test_agent(AgentStatus::Running, 1_000);
    parked.phase = TurnPhase::Parked;
    let mut settled = test_agent(AgentStatus::Running, 1_000);
    settled.context = Some(context_settle(Some(1_010), TurnSettleOutcome::Interrupted));
    let cases = [
        ("running", test_agent(AgentStatus::Running, 1_000)),
        ("a settled interrupt on a running row", settled),
        ("waiting", test_agent(AgentStatus::Waiting, 1_000)),
        ("parked", parked),
        (
            "activity as new as the rest",
            test_agent(AgentStatus::Running, 1_050),
        ),
        ("idle", test_agent(AgentStatus::Idle, 1_000)),
        ("success", test_agent(AgentStatus::Success, 1_000)),
        ("failed", test_agent(AgentStatus::Failed, 1_000)),
    ];
    let interrupts = cases.map(|(label, row)| (label, row.rest_interrupts_turn(reported_at)));
    assert_eq!(
        interrupts,
        [
            ("running", true),
            ("a settled interrupt on a running row", true),
            ("waiting", true),
            ("parked", false),
            ("activity as new as the rest", false),
            ("idle", false),
            ("success", false),
            ("failed", false),
        ]
    );
}

#[test]
fn a_provider_rest_clears_background_shells_only_when_newer_and_non_empty() {
    let reported_at = Timestamp::from_second(1_050).unwrap();
    let with_shell = |mut row: AgentState| {
        row.background_shells.push(BackgroundShell {
            id: "task-1".into(),
            command: Some("sleep 60".into()),
            description: None,
            started_at: Timestamp::from_second(990).unwrap(),
        });
        row
    };
    let mut parked_with_shell = with_shell(test_agent(AgentStatus::Running, 1_000));
    parked_with_shell.phase = TurnPhase::Parked;
    let mut parked_empty = test_agent(AgentStatus::Running, 1_000);
    parked_empty.phase = TurnPhase::Parked;
    let mut parked_equal = with_shell(test_agent(AgentStatus::Running, 1_050));
    parked_equal.phase = TurnPhase::Parked;
    let mut parked_newer = with_shell(test_agent(AgentStatus::Running, 1_060));
    parked_newer.phase = TurnPhase::Parked;
    let cases = [
        ("parked with shell", parked_with_shell),
        (
            "running with shell",
            with_shell(test_agent(AgentStatus::Running, 1_000)),
        ),
        (
            "waiting with shell",
            with_shell(test_agent(AgentStatus::Waiting, 1_000)),
        ),
        (
            "failed with shell",
            with_shell(test_agent(AgentStatus::Failed, 1_000)),
        ),
        (
            "success with shell",
            with_shell(test_agent(AgentStatus::Success, 1_000)),
        ),
        (
            "idle with shell",
            with_shell(test_agent(AgentStatus::Idle, 1_000)),
        ),
        ("parked without shells", parked_empty),
        ("activity equal to rest", parked_equal),
        ("activity newer than rest", parked_newer),
    ];
    let clears = cases.map(|(label, row)| (label, row.rest_clears_background_shells(reported_at)));
    assert_eq!(
        clears,
        [
            ("parked with shell", true),
            ("running with shell", true),
            ("waiting with shell", true),
            ("failed with shell", true),
            ("success with shell", true),
            ("idle with shell", true),
            ("parked without shells", false),
            ("activity equal to rest", false),
            ("activity newer than rest", false),
        ]
    );
}

#[test]
fn a_provider_rest_ends_only_a_parked_turn_older_than_the_report() {
    let reported_at = Timestamp::from_second(1_050).unwrap();
    let mut parked = test_agent(AgentStatus::Running, 1_000);
    parked.phase = TurnPhase::Parked;
    let mut parked_subsecond = test_agent(AgentStatus::Running, 1_049);
    parked_subsecond.phase = TurnPhase::Parked;
    parked_subsecond.last_activity = Timestamp::from_millisecond(1_049_100).unwrap();
    let mut parked_one_sec = test_agent(AgentStatus::Running, 1_049);
    parked_one_sec.phase = TurnPhase::Parked;
    let mut parked_with_shell = test_agent(AgentStatus::Running, 1_000);
    parked_with_shell.phase = TurnPhase::Parked;
    parked_with_shell.background_shells.push(BackgroundShell {
        id: "task-1".into(),
        command: Some("sleep 60".into()),
        description: None,
        started_at: Timestamp::from_second(990).unwrap(),
    });
    let mut parked_equal = test_agent(AgentStatus::Running, 1_050);
    parked_equal.phase = TurnPhase::Parked;
    let mut parked_newer = test_agent(AgentStatus::Running, 1_060);
    parked_newer.phase = TurnPhase::Parked;
    let cases = [
        ("parked", parked),
        ("parked 0.9 s before rest", parked_subsecond),
        ("parked 1 s before rest", parked_one_sec),
        ("parked with shell", parked_with_shell),
        ("parked equal to rest", parked_equal),
        ("parked newer than rest", parked_newer),
        ("running", test_agent(AgentStatus::Running, 1_000)),
        ("waiting", test_agent(AgentStatus::Waiting, 1_000)),
        ("idle", test_agent(AgentStatus::Idle, 1_000)),
        ("success", test_agent(AgentStatus::Success, 1_000)),
        ("failed", test_agent(AgentStatus::Failed, 1_000)),
    ];
    let ends = cases.map(|(label, row)| (label, row.rest_ends_parked_turn(reported_at)));
    assert_eq!(
        ends,
        [
            ("parked", true),
            ("parked 0.9 s before rest", true),
            ("parked 1 s before rest", true),
            ("parked with shell", true),
            ("parked equal to rest", false),
            ("parked newer than rest", false),
            ("running", false),
            ("waiting", false),
            ("idle", false),
            ("success", false),
            ("failed", false),
        ]
    );
}

#[test]
fn provider_rest_observation_decides_interrupt_parked_end_shell_clear_and_noop() {
    use crate::agents::hook_types::ProviderRest;
    use crate::agents::{AgentHookClass, ClassifiedHook};

    let reported_at = Timestamp::from_second(1_050).unwrap();
    let rest_output = |kind: Option<ProviderRest>| {
        let mut output = HookOutput::new(ClassifiedHook {
            class: AgentHookClass::Unknown,
            ask_kind: None,
            event_name: crate::agents::PROVIDER_REST_EVENT.to_owned(),
        });
        if let Some(rest) = kind {
            output.set_provider_rest(rest);
        }
        output
    };
    let with_paths = |mut row: AgentState| {
        row.transcript_path = Some("/tmp/transcript.jsonl".into());
        row.worktree_path = Some("/workspace/repo".into());
        row
    };
    let with_shell = |mut row: AgentState| {
        row.background_shells.push(BackgroundShell {
            id: "task-1".into(),
            command: Some("sleep 60".into()),
            description: None,
            started_at: Timestamp::from_second(990).unwrap(),
        });
        row
    };

    let complete = rest_output(Some(ProviderRest::Complete));
    let foreground = rest_output(Some(ProviderRest::Foreground));
    let non_rest = rest_output(None);

    assert_eq!(
        with_paths(test_agent(AgentStatus::Running, 1_000))
            .provider_rest_observation(&non_rest, reported_at),
        None
    );

    let interrupted = with_shell(with_paths(test_agent(AgentStatus::Running, 1_000)))
        .provider_rest_observation(&foreground, reported_at)
        .expect("open turn interrupted even on foreground rest");
    assert_eq!(interrupted.agent_id.as_deref(), Some("sess"));
    assert_eq!(
        interrupted.signal,
        LifecycleSignal::TurnInterrupted { turn_id: None }
    );
    assert_eq!(
        interrupted.transcript_path.as_deref(),
        Some("/tmp/transcript.jsonl")
    );
    assert_eq!(
        interrupted.worktree_path.as_deref(),
        Some("/workspace/repo")
    );
    assert_eq!(
        interrupted.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );

    let mut parked_with_shell = with_shell(with_paths(test_agent(AgentStatus::Running, 1_000)));
    parked_with_shell.phase = TurnPhase::Parked;
    let ended = parked_with_shell
        .provider_rest_observation(&complete, reported_at)
        .expect("complete rest finishes parked turn");
    assert_eq!(
        ended.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }
    );
    assert_eq!(
        ended.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );

    let cleared = parked_with_shell
        .provider_rest_observation(&foreground, reported_at)
        .expect("foreground rest clears listed shells without ending parked turn");
    assert_eq!(
        cleared.signal,
        LifecycleSignal::AskResolved { native_key: None }
    );
    assert_eq!(
        cleared.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );

    let mut parked_no_shell = with_paths(test_agent(AgentStatus::Running, 1_000));
    parked_no_shell.phase = TurnPhase::Parked;
    assert_eq!(
        parked_no_shell.provider_rest_observation(&foreground, reported_at),
        None
    );

    assert_eq!(
        with_paths(test_agent(AgentStatus::Success, 1_000))
            .provider_rest_observation(&complete, reported_at),
        None
    );
    assert_eq!(
        with_paths(test_agent(AgentStatus::Running, 1_050))
            .provider_rest_observation(&complete, reported_at),
        None
    );
}

#[test]
fn an_owed_continue_is_withdrawn_only_by_an_interrupt_settled_after_its_queue() {
    let queued_at = Timestamp::from_second(1_000).unwrap();
    let mut row = crate::testkit::agent_state("claude", "sess", queued_at);
    row.status = AgentStatus::Idle;
    for (label, context, owed) in [
        ("no settle", None, true),
        (
            "an interrupt before the queue",
            Some(context_settle(Some(999), TurnSettleOutcome::Interrupted)),
            true,
        ),
        (
            "an interrupt at the queue",
            Some(context_settle(Some(1_000), TurnSettleOutcome::Interrupted)),
            true,
        ),
        (
            "an interrupt after the queue",
            Some(context_settle(Some(1_001), TurnSettleOutcome::Interrupted)),
            false,
        ),
        (
            "another settle after the queue",
            Some(context_settle(Some(1_001), TurnSettleOutcome::NativeWait)),
            true,
        ),
    ] {
        for past_stop in [false, true] {
            row.soft_compact = Some(SoftCompactMark {
                compactions: Some(0),
                continue_owed: Some(OwedContinue {
                    message_id: crate::ids::MessageId::new(),
                    queued_at,
                    past_stop,
                }),
                ..SoftCompactMark::default()
            });
            row.context = context.clone();
            let owed = owed || past_stop;
            assert_eq!(row.soft_compact_in_flight(), owed, "{label} {past_stop}");
            assert_eq!(row.ends_turn_for_rimz(queued_at), past_stop, "{label}");
            let before = queued_at - std::time::Duration::from_secs(1);
            assert!(
                !row.ends_turn_for_rimz(before),
                "{label}: a stop before the request"
            );
            let shown = if owed {
                AgentStatus::Running
            } else {
                AgentStatus::Idle
            };
            assert_eq!(row.display_rest_status(AgentStatus::Idle), shown, "{label}");
            row.ended_at = Some(queued_at);
            assert!(!row.soft_compact_in_flight() && !row.ends_turn_for_rimz(queued_at));
            row.ended_at = None;
        }
    }
    row.last_activity = Timestamp::from_second(1_002).unwrap();
    row.soft_compact = Some(SoftCompactMark {
        compactions: Some(0),
        continue_owed: Some(OwedContinue {
            message_id: crate::ids::MessageId::new(),
            queued_at,
            past_stop: false,
        }),
        ..SoftCompactMark::default()
    });
    row.context = Some(context_settle(Some(1_001), TurnSettleOutcome::Interrupted));
    assert!(
        !row.soft_compact_in_flight(),
        "an interrupt after the queue withdraws the continue even when last_activity is later"
    );
    assert_eq!(
        row.display_rest_status(AgentStatus::Idle),
        AgentStatus::Idle
    );
    row.soft_compact = None;
    assert!(!row.ends_turn_for_rimz(Timestamp::now()), "no mark");
}

#[test]
fn ends_turn_for_rimz_covers_stall_interrupt_from_queue_until_next_turn_starts() {
    let ts = |s| Timestamp::from_second(s).unwrap();
    let mut row = AgentState::stub("codex", "sess", AgentStatus::Running);
    row.turn_started_at = Some(ts(100));
    row.stall_interrupt = Some(StallInterruptMark {
        message_id: crate::ids::MessageId::new(),
        queued_at: ts(1_000),
        typed_at: None,
        settled_at: None,
    });

    assert!(
        !row.ends_turn_for_rimz(ts(999)),
        "a stop before the note was queued is the person's"
    );
    assert!(
        row.ends_turn_for_rimz(ts(1_000)),
        "holds from queuing onward while the stalled turn has not been replaced"
    );
    assert!(row.ends_turn_for_rimz(ts(1_005)));

    row.stall_interrupt.as_mut().unwrap().settled_at = Some(ts(1_020));
    assert!(
        row.ends_turn_for_rimz(ts(1_019)),
        "a late rest report of RimZ's own Escape landing before settlement still counts"
    );
    assert!(
        !row.ends_turn_for_rimz(ts(1_020)),
        "a stop at the note's terminal settlement instant is no longer RimZ's"
    );
    assert!(
        !row.ends_turn_for_rimz(ts(1_025)),
        "a later stop on the same turn after the note settled is the person's"
    );
    row.stall_interrupt.as_mut().unwrap().settled_at = None;

    row.turn_started_at = Some(ts(1_001));
    assert!(
        !row.ends_turn_for_rimz(ts(1_005)),
        "once a new turn starts on the note, a later Escape is the person's again even with the mark kept"
    );

    row.turn_started_at = None;
    assert!(
        row.ends_turn_for_rimz(ts(1_000)),
        "holds when no turn_started_at is stamped yet"
    );

    row.ended_at = Some(ts(1_002));
    assert!(
        !row.ends_turn_for_rimz(ts(1_005)),
        "ended cards never end turns for RimZ"
    );
}

#[test]
fn the_mark_stays_decodable_by_trunk_and_ignores_trunks_mark() {
    #[derive(serde::Deserialize)]
    struct TrunkMark {
        #[expect(dead_code, reason = "decoded only to prove the shape")]
        steered_at: Timestamp,
        #[expect(dead_code, reason = "decoded only to prove the shape")]
        compactions: Option<u32>,
        #[expect(dead_code, reason = "decoded only to prove the shape")]
        progress: String,
    }
    #[derive(serde::Deserialize)]
    struct TrunkRow {
        #[serde(default)]
        soft_compact: Option<TrunkMark>,
    }
    #[derive(serde::Deserialize)]
    struct PreLowWaterMark {
        compactions: Option<u32>,
        continue_owed: Option<OwedContinue>,
    }
    #[derive(serde::Deserialize)]
    struct PreLowWaterRow {
        #[serde(default, rename = "soft_compact_mark")]
        soft_compact: Option<PreLowWaterMark>,
    }
    let at = Timestamp::from_second(1_000).unwrap();
    let mut row = crate::testkit::agent_state("claude", "sess", at);
    row.soft_compact = Some(SoftCompactMark {
        compactions: Some(1),
        rung: None,
        low_water_tokens: Some(18_000),
        low_water_pct: Some(9),
        continue_owed: Some(OwedContinue {
            message_id: crate::ids::MessageId::new(),
            queued_at: at,
            past_stop: false,
        }),
    });
    let written = serde_json::to_value(&row).unwrap();
    let trunk: TrunkRow = serde_json::from_value(written.clone()).unwrap();
    assert!(trunk.soft_compact.is_none(), "{written}");
    let pre_low_water: PreLowWaterRow = serde_json::from_value(written.clone()).unwrap();
    let pre_mark = pre_low_water
        .soft_compact
        .expect("previous binary decodes soft_compact_mark ignoring new low-water fields");
    assert_eq!(pre_mark.compactions, Some(1));
    assert!(pre_mark.continue_owed.is_some());
    let decoded: AgentState = serde_json::from_value(written).unwrap();
    assert_eq!(decoded.soft_compact, row.soft_compact);

    let mut legacy_mark_row =
        serde_json::to_value(crate::testkit::agent_state("claude", "legacy-mark", at)).unwrap();
    legacy_mark_row["soft_compact_mark"] = serde_json::json!({ "compactions": 2 });
    let decoded_legacy: AgentState = serde_json::from_value(legacy_mark_row).unwrap();
    assert_eq!(
        decoded_legacy.soft_compact,
        Some(SoftCompactMark {
            compactions: Some(2),
            ..SoftCompactMark::default()
        })
    );

    let mut trunk_row =
        serde_json::to_value(crate::testkit::agent_state("claude", "old", at)).unwrap();
    trunk_row["soft_compact"] = serde_json::json!({
        "steered_at": at, "compactions": 1, "progress": "wrapping_up"
    });
    let decoded: AgentState = serde_json::from_value(trunk_row).unwrap();
    assert_eq!(
        decoded.soft_compact, None,
        "trunk's mark is not this binary's"
    );
}

#[test]
fn resumable_needs_a_resumable_session_and_a_recorded_worktree() {
    let row = |kind: &str, id: &str, worktree: Option<&str>| AgentState {
        worktree_path: worktree.map(str::to_owned),
        ..crate::testkit::agent_state(kind, id, Timestamp::UNIX_EPOCH)
    };
    let actual = [
        row("claude", "4b0c-session", Some("/repo/wt")),
        row("claude", "launch_4b0c", Some("/repo/wt")),
        row("claude", "4b0c-session", None),
        row("claude", "4b0c-session", Some("")),
        row("no-such-provider", "4b0c-session", Some("/repo/wt")),
    ]
    .map(|agent| agent.resumable());
    assert_eq!(actual, [true, false, false, false, false]);
}

#[test]
fn a_provider_native_subagent_never_takes_the_no_request_alert() {
    let opened = Timestamp::from_second(1_000).unwrap();
    let now = Timestamp::from_second(1_061).unwrap();
    let mut agent = crate::testkit::agent_state("claude", "child", opened);
    agent.status = AgentStatus::Running;
    agent.turn_started_at = Some(opened);
    let mut context = AgentContext::new("claude", opened);
    context.agent_version = Some("2.1.300".to_owned());
    agent.context = Some(context);
    assert_eq!(
        unrequested_turn_alert(&agent, AgentStatus::Running, now, 60),
        Some(Timestamp::from_second(1_060).unwrap()),
        "the root shape alerts"
    );
    agent.parent_agent_id = Some("root".into());
    assert!(agent.is_provider_subagent());
    assert_eq!(
        unrequested_turn_alert(&agent, AgentStatus::Running, now, 60),
        None,
        "a native child's requests are not the main thread's, so it never records one"
    );
}

#[test]
fn permission_proof_restarts_the_child_stall_clock() {
    let ts = |s| Timestamp::from_second(s).unwrap();
    let mut child = auto_review_permission();
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    let ask_at = child.last_activity;
    let window = 1_800;
    let demotion = ParkDemotion::default();

    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(2_900), window, 60),
        None,
        "held permission wait draws no stall"
    );
    child.context = Some(AgentContext {
        permission_settle: Some(crate::agents::context::PermissionSettle {
            ask_since: ask_at,
            at: ts(2_900),
        }),
        ..AgentContext::new("codex", ts(2_900))
    });
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(2_900), window, 60),
        None
    );
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(4_699), window, 60),
        None
    );
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(4_700), window, 60),
        Some(ChildSilence::Stalled(1_800, ChildStall::MidTurn))
    );
}

#[test]
fn wait_released_at_restarts_the_child_stall_clock() {
    let ts = |s| Timestamp::from_second(s).unwrap();
    let mut child = test_agent(AgentStatus::Running, 1_000);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    let window = 1_800;
    let demotion = ParkDemotion::default();

    for outcome in [
        TurnSettleOutcome::NativeWait,
        TurnSettleOutcome::PlanProposed,
    ] {
        child.context = Some(context_settle(Some(1_010), outcome));
        assert_eq!(
            child.silent_child_for(&[], &demotion, ts(2_900), window, 60),
            None,
            "standing {outcome:?} wait draws no stall"
        );
    }

    child.context = Some(AgentContext {
        wait_released_at: Some(ts(2_900)),
        ..AgentContext::new("droid", ts(2_900))
    });
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(2_900), window, 60),
        None
    );
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(4_699), window, 60),
        None
    );
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(4_700), window, 60),
        Some(ChildSilence::Stalled(1_800, ChildStall::MidTurn))
    );
}

#[test]
fn newer_activity_or_open_turn_request_outranks_wait_release_clock() {
    let ts = |s| Timestamp::from_second(s).unwrap();
    let window = 1_800;
    let demotion = ParkDemotion::default();

    let mut child = test_agent(AgentStatus::Running, 3_000);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    child.turn_started_at = Some(ts(1_000));
    child.context = Some(AgentContext {
        agent_version: Some("2.1.300".to_owned()),
        wait_released_at: Some(ts(2_900)),
        ..AgentContext::new("claude", ts(2_900))
    });
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(4_799), window, 60),
        None
    );
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(4_800), window, 60),
        Some(ChildSilence::Stalled(1_800, ChildStall::MidTurn))
    );

    child.last_activity = ts(1_000);
    child.context.as_mut().unwrap().recorded_request_at = Some(ts(3_200));
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(4_999), window, 60),
        None
    );
    assert_eq!(
        child.silent_child_for(&[], &demotion, ts(5_000), window, 60),
        Some(ChildSilence::Stalled(1_800, ChildStall::MidTurn))
    );

    let mut perm_child = auto_review_permission();
    let ask_at = perm_child.last_activity;
    perm_child.parent_agent_id = Some("parent".into());
    perm_child.launch_depth = Some(1);
    perm_child.last_activity = ts(3_000);
    perm_child.context = Some(AgentContext {
        permission_settle: Some(crate::agents::context::PermissionSettle {
            ask_since: ask_at,
            at: ts(2_900),
        }),
        ..AgentContext::new("codex", ts(2_900))
    });
    assert_eq!(
        perm_child.silent_child_for(&[], &demotion, ts(4_799), window, 60),
        None
    );
    assert_eq!(
        perm_child.silent_child_for(&[], &demotion, ts(4_800), window, 60),
        Some(ChildSilence::Stalled(1_800, ChildStall::MidTurn))
    );
}

#[test]
fn permission_in_review_leaves_the_stall_clock_at_the_ask() {
    let ts = |s| Timestamp::from_second(s).unwrap();
    let mut child = auto_review_permission();
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);

    assert_eq!(
        child.silent_child_for(&[], &ParkDemotion::default(), ts(1_030), 20, 60),
        Some(ChildSilence::Stalled(30, ChildStall::MidTurn)),
        "InReview does not move the silence clock off the ask timestamp"
    );
}

#[test]
fn project_display_stall_rung_takes_the_wait_release_clock() {
    let ts = |s| Timestamp::from_second(s).unwrap();
    let window = 1_800;

    let mut perm_root = auto_review_permission();
    let ask_at = perm_root.last_activity;
    perm_root.context = Some(AgentContext {
        permission_settle: Some(crate::agents::context::PermissionSettle {
            ask_since: ask_at,
            at: ts(2_900),
        }),
        ..AgentContext::new("codex", ts(2_900))
    });

    let mut released_root = test_agent(AgentStatus::Running, 1_000);
    released_root.context = Some(AgentContext {
        wait_released_at: Some(ts(2_900)),
        ..AgentContext::new("droid", ts(2_900))
    });

    let project_at = |source: Option<&AgentState>, agent: &AgentState, now: Timestamp| {
        let mut status = agent.status;
        let mut stalled = false;
        let mut phase = agent.phase;
        let (
            mut label,
            mut overlay,
            mut detail,
            mut extra,
            mut permission_tool,
            mut plan_excerpt,
            mut wait,
        ) = (None, None, None, 0, None, None, None);
        project_display(
            source,
            Some(agent),
            &mut status,
            &mut stalled,
            &mut phase,
            &mut label,
            &mut overlay,
            &mut detail,
            &mut extra,
            &mut permission_tool,
            &mut plan_excerpt,
            &mut wait,
            agent.context.as_ref(),
            agent.last_activity,
            None,
            false,
            None,
            None,
            &ParkDemotion::default(),
            now,
            window,
            60,
            20,
        );
        status
    };

    for agent in [&perm_root, &released_root] {
        for source in [Some(agent), None] {
            assert_eq!(project_at(source, agent, ts(2_900)), AgentStatus::Running);
            assert_eq!(project_at(source, agent, ts(4_699)), AgentStatus::Running);
            assert_eq!(project_at(source, agent, ts(4_700)), AgentStatus::Failed);
        }
    }
}

#[test]
fn wait_observed_at_resting_marker_precedence_and_admission() {
    let ts = |s| Timestamp::from_second(s).unwrap();
    let make_ctx =
        |observed: Option<i64>, released: Option<i64>, settle: Option<(i64, TurnSettleOutcome)>| {
            AgentContext {
                wait_observed_at: observed.map(ts),
                wait_released_at: released.map(ts),
                settle: settle.map(|(at, outcome)| TurnSettle::new(ts(at), outcome)),
                ..AgentContext::new("kiro", ts(2_000))
            }
        };

    let alone = make_ctx(Some(1_500), None, None);
    assert_eq!(
        settled_outcome(AgentStatus::Running, Some(&alone), ts(1_000)),
        Some(TurnSettleOutcome::NativeWait)
    );
    let mut running = test_agent(AgentStatus::Running, 1_000);
    running.context = Some(alone.clone());
    assert!(running.is_awaiting_input());
    assert_eq!(running.effective_status(ts(2_000)), AgentStatus::Waiting);

    for released in [1_499, 1_500, 1_501] {
        let ctx = make_ctx(Some(1_500), Some(released), None);
        assert_eq!(
            settled_outcome(AgentStatus::Running, Some(&ctx), ts(1_000)),
            Some(TurnSettleOutcome::NativeWait),
            "release at {released} must not veto wait_observed_at 1500"
        );
        running.context = Some(ctx);
        assert!(running.is_awaiting_input());
        assert_eq!(running.effective_status(ts(2_000)), AgentStatus::Waiting);
    }

    let earlier_settle = make_ctx(
        Some(1_500),
        None,
        Some((1_499, TurnSettleOutcome::Complete)),
    );
    assert_eq!(
        settled_outcome(AgentStatus::Running, Some(&earlier_settle), ts(1_000)),
        Some(TurnSettleOutcome::NativeWait)
    );
    for settle_at in [1_500, 1_501] {
        let ctx = make_ctx(
            Some(1_500),
            None,
            Some((settle_at, TurnSettleOutcome::Complete)),
        );
        assert_eq!(
            settled_outcome(AgentStatus::Running, Some(&ctx), ts(1_000)),
            Some(TurnSettleOutcome::Complete),
            "Complete settle at {settle_at} must outrank wait_observed_at 1500"
        );
        running.context = Some(ctx);
        assert!(!running.is_awaiting_input());
        assert_eq!(running.effective_status(ts(2_000)), AgentStatus::Success);
    }

    for activity in [1_500, 1_501] {
        assert_eq!(
            settled_outcome(AgentStatus::Running, Some(&alone), ts(activity)),
            None,
            "activity at {activity} must clear wait_observed_at 1500"
        );
        let mut active = test_agent(AgentStatus::Running, activity);
        active.context = Some(alone.clone());
        assert!(!active.is_awaiting_input());
    }

    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Waiting,
        AgentStatus::Paused,
        AgentStatus::Sleeping,
    ] {
        assert_eq!(
            settled_outcome(status, Some(&alone), ts(1_000)),
            None,
            "wait_observed_at must not be admitted on raw {status:?}"
        );
        let mut row = test_agent(status, 1_000);
        row.context = Some(alone.clone());
        assert!(
            !row.is_awaiting_input(),
            "non-Running row ({status:?}) with no ask must not await input via wait_observed_at"
        );
    }
}

#[test]
fn launch_members_is_symmetric_for_a_session_id_launch() {
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let root = AgentState::stub("claude", "sess-1", AgentStatus::Idle);
    let mut clear = AgentState::stub("claude", "sess-2", AgentStatus::Idle);
    clear.launch_id = Some("sess-1".into());
    let mut second_clear = AgentState::stub("claude", "sess-3", AgentStatus::Idle);
    second_clear.launch_id = Some("sess-1".into());
    let mut molt = AgentState::stub("codex", "codex-1", AgentStatus::Idle);
    molt.launch_id = Some("sess-1".into());
    let mut rebound = AgentState::stub("claude", "sess-rebound", AgentStatus::Idle);
    rebound.launch_id = Some("launch_new".into());
    rebound.prior_launch_ids = vec!["sess-1".into()];
    let mut subagent = AgentState::stub("claude", "sub-1", AgentStatus::Idle);
    subagent.parent_agent_id = Some("sess-1".into());
    subagent.launch_id = Some("sess-1".into());
    let other_kind_root = AgentState::stub("codex", "sess-1", AgentStatus::Idle);
    let unrelated = AgentState::stub("claude", "other", AgentStatus::Idle);

    let agents = [
        root,
        clear,
        second_clear,
        molt,
        rebound,
        subagent,
        other_kind_root,
        unrelated,
    ];
    let member_keys = |kind: &AgentKind, id: &str| {
        let mut keys: Vec<_> = launch_members(&agents, kind, &id.into())
            .into_iter()
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str()))
            .collect();
        keys.sort_unstable();
        keys
    };

    let launch = vec![
        ("claude", "sess-1"),
        ("claude", "sess-2"),
        ("claude", "sess-3"),
        ("codex", "codex-1"),
    ];
    assert_eq!(member_keys(&claude, "sess-2"), launch);
    assert_eq!(member_keys(&claude, "sess-3"), launch);
    let mut with_prior_holder = launch.clone();
    with_prior_holder.insert(3, ("claude", "sess-rebound"));
    assert_eq!(
        member_keys(&claude, "sess-1"),
        with_prior_holder,
        "a row that held the launch before a revive answers to the launch id alone"
    );
    assert!(
        member_keys(&claude, "sub-1").is_empty(),
        "provider subagents are never members or aliases"
    );
    assert_eq!(
        member_keys(&codex, "sess-1"),
        vec![
            ("claude", "sess-2"),
            ("claude", "sess-3"),
            ("codex", "codex-1"),
            ("codex", "sess-1"),
        ],
        "session ids stay kind-scoped while current launch ids span kinds"
    );

    let mut picked_root = agents[0].clone();
    picked_root.launch_id = Some("launch_picked".into());
    let agents = [picked_root, agents[1].clone()];
    let by_clear: Vec<_> = launch_members(&agents, &claude, &"sess-2".into())
        .into_iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert_eq!(
        by_clear,
        ["sess-2"],
        "a root that took a launch of its own is no member by its successor's session id"
    );
}

#[test]
fn compaction_latch_pins_every_builtin_and_unknown_kind() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut inactive = Vec::new();
    for definition in builtins {
        let kind = definition.spec().kind;
        let mut agent = AgentState::stub(kind, "sess-latch", AgentStatus::Idle);
        agent.compacted_awaiting_prompt = Some(now);
        if !agent.has_native_turn_started() || !agent.compacted_since_prompt() {
            inactive.push(kind);
        }
    }
    inactive.sort_unstable();
    assert_eq!(inactive, Vec::<&str>::new());

    let mut unknown = AgentState::stub("unregistered-plugin", "sess-latch", AgentStatus::Idle);
    unknown.compacted_awaiting_prompt = Some(now);
    assert!(!unknown.has_native_turn_started());
    assert!(!unknown.compacted_since_prompt());

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    for (kind, expected) in [("testbot", true), ("minimalbot", false)] {
        let mut plugin = AgentState::stub(kind, "sess-latch", AgentStatus::Idle);
        plugin.compacted_awaiting_prompt = Some(now);
        assert_eq!(plugin.has_native_turn_started(), expected, "plugin {kind}");
        assert_eq!(plugin.compacted_since_prompt(), expected, "plugin {kind}");
    }
}

#[test]
fn open_ask_permission_tool_serde_and_project_display_clears_on_overlays() {
    use crate::agent_activity::ToolUse;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::agents::{DelegatedWait, DelegatedWaitStart};

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let sample_tool = || ToolUse {
        name: "Bash".to_owned(),
        target: Some("cargo test".to_owned()),
    };

    let legacy: OpenAsk = serde_json::from_value(serde_json::json!({
        "id": "ask_0123456789abcdef",
        "kind": "permission",
        "since": now,
    }))
    .unwrap();
    assert_eq!(legacy.permission_tool, None);
    let legacy_wire = serde_json::to_value(&legacy).unwrap();
    assert!(legacy_wire.get("permission_tool").is_none());

    let mut waiting = AgentState::stub("claude", "sess-perm", AgentStatus::Waiting);
    waiting.waiting_since = Some(now);
    waiting.open_ask = Some(OpenAsk {
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Permission,
        detail: Some("Bash: cargo test".to_owned()),
        extra_questions: 0,
        native_key: Some("toolu_1".to_owned()),
        since: now,
        granted_mode: None,
        permission_tool: Some(sample_tool()),
        plan_excerpt: None,
    });
    let mut status = AgentStatus::Waiting;
    let mut stalled = false;
    let mut phase = TurnPhase::Idle;
    let mut label = None;
    let mut overlay = None;
    let mut ask_detail = Some("Bash: cargo test".to_owned());
    let mut extra = 0;
    let mut permission_tool = Some(sample_tool());
    let mut plan_excerpt = None;
    let mut delegated_slot = None;
    project_display(
        Some(&waiting),
        Some(&waiting),
        &mut status,
        &mut stalled,
        &mut phase,
        &mut label,
        &mut overlay,
        &mut ask_detail,
        &mut extra,
        &mut permission_tool,
        &mut plan_excerpt,
        &mut delegated_slot,
        None,
        now,
        None,
        false,
        None,
        None,
        &ParkDemotion::default(),
        now,
        1_800,
        60,
        20,
    );
    assert_eq!(status, AgentStatus::Waiting);
    assert_eq!(permission_tool, Some(sample_tool()));

    let mut raised = AgentState::stub("claude", "sess-raised", AgentStatus::Idle);
    raised.raised_ask = Some(RaisedAsk {
        ask_id: AskId::parse("ask_0123456789abcdef").unwrap(),
        state: RaisedAskState::Open,
        raised_at: now,
        basis_at: now,
        opened_at: Some(now),
        raised_by: None,
        text: Some("Need a decision".to_owned()),
        brief: None,
    });
    let mut raised_status = AgentStatus::Idle;
    let mut raised_phase = TurnPhase::Idle;
    let mut raised_tool = Some(sample_tool());
    let mut raised_plan = Some("# Plan Step 1".to_owned());
    let mut raised_detail = None;
    let mut raised_extra = 0;
    let mut raised_overlay = None;
    let mut raised_label = None;
    let mut raised_delegated = None;
    project_display(
        Some(&raised),
        Some(&raised),
        &mut raised_status,
        &mut stalled,
        &mut raised_phase,
        &mut raised_label,
        &mut raised_overlay,
        &mut raised_detail,
        &mut raised_extra,
        &mut raised_tool,
        &mut raised_plan,
        &mut raised_delegated,
        None,
        now,
        None,
        false,
        None,
        None,
        &ParkDemotion::default(),
        now,
        1_800,
        60,
        20,
    );
    assert_eq!(raised_status, AgentStatus::Waiting);
    assert_eq!(
        raised_tool, None,
        "raised ask overlay must clear permission_tool"
    );

    let idle = AgentState::stub("claude", "sess-delegated", AgentStatus::Idle);
    let wait = DelegatedWait {
        child_id: "child-1".to_owned(),
        kind: AgentKind::new_unchecked("claude"),
        handle: "@worker".to_owned(),
        pane: None,
        start: DelegatedWaitStart::default(),
        detail: Some("child ask".to_owned()),
        own_turn_running: false,
    };
    let mut del_status = AgentStatus::Idle;
    let mut del_phase = TurnPhase::Idle;
    let mut del_tool = Some(sample_tool());
    let mut del_plan = Some("# Plan Step 1".to_owned());
    let mut del_detail = Some("Bash: cargo test".to_owned());
    let mut del_extra = 1;
    let mut del_overlay = None;
    let mut del_label = None;
    let mut del_slot = None;
    project_display(
        Some(&idle),
        Some(&idle),
        &mut del_status,
        &mut stalled,
        &mut del_phase,
        &mut del_label,
        &mut del_overlay,
        &mut del_detail,
        &mut del_extra,
        &mut del_tool,
        &mut del_plan,
        &mut del_slot,
        None,
        now,
        None,
        false,
        None,
        Some(&wait),
        &ParkDemotion::default(),
        now,
        1_800,
        60,
        20,
    );
    assert_eq!(del_status, AgentStatus::Waiting);
    assert_eq!(
        del_tool, None,
        "delegated wait overlay must clear permission_tool"
    );
}

#[test]
fn open_ask_plan_excerpt_serde_and_project_display_clears_on_overlays() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::agents::{DelegatedWait, DelegatedWaitStart};

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let legacy: OpenAsk = serde_json::from_value(serde_json::json!({
        "id": "ask_0123456789abcdef",
        "kind": "plan_approval",
        "since": now,
    }))
    .unwrap();
    assert_eq!(legacy.plan_excerpt, None);
    let legacy_wire = serde_json::to_value(&legacy).unwrap();
    assert!(legacy_wire.get("plan_excerpt").is_none());

    let mut waiting = AgentState::stub("claude", "sess-plan", AgentStatus::Waiting);
    waiting.waiting_since = Some(now);
    waiting.open_ask = Some(OpenAsk {
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::PlanApproval,
        detail: Some("Requesting plan approval:".to_owned()),
        extra_questions: 0,
        native_key: Some("toolu_plan".to_owned()),
        since: now,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: Some("# Plan Step 1".to_owned()),
    });
    let mut status = AgentStatus::Waiting;
    let mut stalled = false;
    let mut phase = TurnPhase::Idle;
    let mut label = None;
    let mut overlay = None;
    let mut ask_detail = Some("Requesting plan approval:".to_owned());
    let mut extra = 0;
    let mut permission_tool = None;
    let mut plan_excerpt = Some("# Plan Step 1".to_owned());
    let mut delegated_slot = None;
    project_display(
        Some(&waiting),
        Some(&waiting),
        &mut status,
        &mut stalled,
        &mut phase,
        &mut label,
        &mut overlay,
        &mut ask_detail,
        &mut extra,
        &mut permission_tool,
        &mut plan_excerpt,
        &mut delegated_slot,
        None,
        now,
        None,
        false,
        None,
        None,
        &ParkDemotion::default(),
        now,
        1_800,
        60,
        20,
    );
    assert_eq!(status, AgentStatus::Waiting);
    assert_eq!(plan_excerpt.as_deref(), Some("# Plan Step 1"));

    let mut raised = AgentState::stub("claude", "sess-raised", AgentStatus::Idle);
    raised.raised_ask = Some(RaisedAsk {
        ask_id: AskId::parse("ask_0123456789abcdef").unwrap(),
        state: RaisedAskState::Open,
        raised_at: now,
        basis_at: now,
        opened_at: Some(now),
        raised_by: None,
        text: Some("Need a decision".to_owned()),
        brief: None,
    });
    let mut raised_status = AgentStatus::Idle;
    let mut raised_phase = TurnPhase::Idle;
    let mut raised_tool = None;
    let mut raised_plan = Some("# Plan Step 1".to_owned());
    let mut raised_detail = None;
    let mut raised_extra = 0;
    let mut raised_overlay = None;
    let mut raised_label = None;
    let mut raised_delegated = None;
    project_display(
        Some(&raised),
        Some(&raised),
        &mut raised_status,
        &mut stalled,
        &mut raised_phase,
        &mut raised_label,
        &mut raised_overlay,
        &mut raised_detail,
        &mut raised_extra,
        &mut raised_tool,
        &mut raised_plan,
        &mut raised_delegated,
        None,
        now,
        None,
        false,
        None,
        None,
        &ParkDemotion::default(),
        now,
        1_800,
        60,
        20,
    );
    assert_eq!(raised_status, AgentStatus::Waiting);
    assert_eq!(
        raised_plan, None,
        "raised ask overlay must clear plan_excerpt"
    );

    let idle = AgentState::stub("claude", "sess-delegated", AgentStatus::Idle);
    let wait = DelegatedWait {
        child_id: "child-1".to_owned(),
        kind: AgentKind::new_unchecked("claude"),
        handle: "@worker".to_owned(),
        pane: None,
        start: DelegatedWaitStart::default(),
        detail: Some("child ask".to_owned()),
        own_turn_running: false,
    };
    let mut del_status = AgentStatus::Idle;
    let mut del_phase = TurnPhase::Idle;
    let mut del_tool = None;
    let mut del_plan = Some("# Plan Step 1".to_owned());
    let mut del_detail = Some("Requesting plan approval:".to_owned());
    let mut del_extra = 0;
    let mut del_overlay = None;
    let mut del_label = None;
    let mut del_slot = None;
    project_display(
        Some(&idle),
        Some(&idle),
        &mut del_status,
        &mut stalled,
        &mut del_phase,
        &mut del_label,
        &mut del_overlay,
        &mut del_detail,
        &mut del_extra,
        &mut del_tool,
        &mut del_plan,
        &mut del_slot,
        None,
        now,
        None,
        false,
        None,
        Some(&wait),
        &ParkDemotion::default(),
        now,
        1_800,
        60,
        20,
    );
    assert_eq!(del_status, AgentStatus::Waiting);
    assert_eq!(
        del_plan, None,
        "delegated wait overlay must clear plan_excerpt"
    );
}

#[test]
fn resting_row_with_newer_recorded_request_reads_working_with_request_clock() {
    let ts = |secs| Timestamp::from_second(secs).unwrap();
    let now = ts(2_000);
    let request_at = ts(1_500);
    let demotion = ParkDemotion::default();

    let mut parked = test_agent(AgentStatus::Running, 1_000);
    parked.phase = TurnPhase::Parked;

    let mut running_interrupted = test_agent(AgentStatus::Running, 1_000);
    running_interrupted.context = Some(context_settle(Some(1_100), TurnSettleOutcome::Interrupted));

    let mut waiting_interrupted = test_agent(AgentStatus::Waiting, 1_000);
    waiting_interrupted.waiting_since = Some(ts(1_000));
    waiting_interrupted.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: AskKind::Question,
        detail: Some("Pick an option".to_owned()),
        native_key: Some("toolu_ask".to_owned()),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
        since: ts(1_000),
    });
    waiting_interrupted.context = Some(context_settle(Some(1_100), TurnSettleOutcome::Interrupted));

    let mut running_dropped_rest = test_agent(AgentStatus::Running, 1_000);
    running_dropped_rest.phase = TurnPhase::Acting;
    running_dropped_rest.context = Some(AgentContext {
        unstopped_rest_at: Some(ts(1_100)),
        ..Default::default()
    });

    let mut waiting_dropped_rest = waiting_interrupted.clone();
    waiting_dropped_rest.context = Some(AgentContext {
        unstopped_rest_at: Some(ts(1_100)),
        ..Default::default()
    });

    for (label, mut agent, durable_rest) in [
        ("idle", test_agent(AgentStatus::Idle, 1_000), true),
        ("success", test_agent(AgentStatus::Success, 1_000), true),
        ("parked", parked, true),
        ("running-interrupted", running_interrupted, false),
        ("waiting-interrupted", waiting_interrupted.clone(), false),
        ("running-dropped-rest", running_dropped_rest, false),
        ("waiting-dropped-rest", waiting_dropped_rest, false),
    ] {
        agent.turn_started_at = None;
        let mut context = agent.context.take().unwrap_or_default();
        context.recorded_request_at = Some(request_at);
        agent.context = Some(context);

        assert_eq!(agent.rests_in_lifecycle(), durable_rest, "{label}");
        assert_eq!(agent.effective_status(now), AgentStatus::Running, "{label}");
        assert_eq!(
            agent.rowless_status(&demotion, now),
            (AgentStatus::Running, TurnPhase::Reasoning),
            "{label}"
        );
        assert_eq!(
            agent.rowless_card(&demotion, now),
            (AgentStatus::Running, TurnPhase::Reasoning, None),
            "{label}"
        );
        assert!(agent.holds_open_turn(), "{label}");
        assert_eq!(agent.quiet_since(), request_at, "{label}");
        assert!(agent.displayed_turn_error(now).is_none(), "{label}");
        if matches!(label, "waiting-interrupted" | "waiting-dropped-rest") {
            assert!(!agent.is_asking(), "{label}");
            assert!(!agent.is_awaiting_input(), "{label}");
            assert!(agent.actionable_blocking_ask().is_none(), "{label}");
            assert!(agent.attention_ask(now).is_none(), "{label}");
        }
    }

    let mut waiting_standing_error = waiting_interrupted;
    waiting_standing_error.mode = None;
    let mut standing_ctx = context_error(TurnErrorClass::Failed, 1_100);
    standing_ctx.turn_error.as_mut().unwrap().ended_turn = true;
    waiting_standing_error.context = Some(standing_ctx);
    assert!(
        waiting_standing_error.is_awaiting_input(),
        "a turn-ending error alone keeps a non-auto row's input reserved"
    );
    waiting_standing_error
        .context
        .as_mut()
        .unwrap()
        .recorded_request_at = Some(request_at);
    assert_eq!(
        waiting_standing_error.effective_status(now),
        AgentStatus::Running,
        "waiting-standing-error lifted"
    );
    assert!(waiting_standing_error.holds_open_turn());
    assert!(!waiting_standing_error.is_asking());
    assert!(!waiting_standing_error.is_awaiting_input());
    assert!(waiting_standing_error.actionable_blocking_ask().is_none());
    assert!(waiting_standing_error.attention_ask(now).is_none());

    waiting_standing_error.context = Some(AgentContext {
        unstopped_rest_at: Some(ts(1_100)),
        recorded_request_at: Some(request_at),
        ..Default::default()
    });
    assert_eq!(
        waiting_standing_error.effective_status(now),
        AgentStatus::Running,
        "waiting-retired-error lifted"
    );
    assert!(!waiting_standing_error.is_asking());
    assert!(!waiting_standing_error.is_awaiting_input());
    assert!(waiting_standing_error.actionable_blocking_ask().is_none());
    assert!(waiting_standing_error.attention_ask(now).is_none());

    for (label, status, phase, settle_at) in [
        ("idle-old-error", AgentStatus::Idle, TurnPhase::Idle, None),
        (
            "success-old-error",
            AgentStatus::Success,
            TurnPhase::Idle,
            None,
        ),
        (
            "parked-old-error",
            AgentStatus::Running,
            TurnPhase::Parked,
            None,
        ),
        (
            "running-interrupted-old-error",
            AgentStatus::Running,
            TurnPhase::Acting,
            Some(1_200),
        ),
    ] {
        let mut agent = test_agent(status, 1_000);
        agent.phase = phase;
        let mut context = context_error(TurnErrorClass::PausedRateLimit, 1_100);
        context.settle =
            settle_at.map(|at| TurnSettle::new(ts(at), TurnSettleOutcome::Interrupted));
        context.recorded_request_at = Some(request_at);
        agent.context = Some(context);
        assert_eq!(agent.effective_status(now), AgentStatus::Running, "{label}");
        assert!(agent.displayed_turn_error(now).is_none(), "{label}");
        assert_eq!(
            agent.rowless_card(&demotion, now),
            (AgentStatus::Running, TurnPhase::Reasoning, None),
            "{label}"
        );
    }
}

#[test]
fn recorded_request_does_not_lift_bounded_or_ineligible_rows() {
    fn ts(secs: i64) -> Timestamp {
        Timestamp::from_second(secs).unwrap()
    }
    let request_at = ts(1_500);
    let now = ts(1_600);
    let lifted_base = || {
        let mut agent = test_agent(AgentStatus::Success, 1_000);
        agent.context = Some(AgentContext {
            recorded_request_at: Some(request_at),
            ..Default::default()
        });
        agent
    };

    type Case = (&'static str, fn(&mut AgentState), AgentStatus, bool);
    let cases: [Case; 12] = [
        (
            "equal-activity",
            |agent| agent.last_activity = ts(1_500),
            AgentStatus::Success,
            false,
        ),
        (
            "closed-ping",
            |agent| {
                agent.ping_opened_at = Some(ts(1_490));
                agent.pinged_at = Some(ts(1_500));
            },
            AgentStatus::Success,
            false,
        ),
        (
            "open-ping",
            |agent| {
                agent.ping_turn = true;
                agent.ping_opened_at = Some(ts(1_490));
            },
            AgentStatus::Success,
            false,
        ),
        (
            "esc-standing",
            |agent| {
                agent.context.as_mut().unwrap().settle =
                    Some(TurnSettle::new(ts(1_500), TurnSettleOutcome::Interrupted));
            },
            AgentStatus::Success,
            false,
        ),
        (
            "esc-dropped",
            |agent| agent.context.as_mut().unwrap().unstopped_rest_at = Some(ts(1_500)),
            AgentStatus::Success,
            false,
        ),
        (
            "error-at-request",
            |agent| {
                agent.context.as_mut().unwrap().turn_error =
                    context_error(TurnErrorClass::Failed, 1_500).turn_error;
            },
            AgentStatus::Success,
            false,
        ),
        (
            "ended",
            |agent| agent.ended_at = Some(ts(1_200)),
            AgentStatus::Success,
            false,
        ),
        (
            "hibernating",
            |agent| {
                agent.hibernation = Some(Hibernation {
                    since: ts(1_200),
                    reclaimed_bytes: 0,
                    wake_error: None,
                    next_wake_at: None,
                });
            },
            AgentStatus::Success,
            false,
        ),
        (
            "stopping",
            |agent| agent.hibernation_transition = true,
            AgentStatus::Success,
            false,
        ),
        (
            "failed",
            |agent| agent.status = AgentStatus::Failed,
            AgentStatus::Failed,
            false,
        ),
        (
            "open-waiting",
            |agent| {
                agent.status = AgentStatus::Waiting;
                agent.waiting_since = Some(ts(1_000));
            },
            AgentStatus::Waiting,
            true,
        ),
        (
            "budget-parked",
            |agent| {
                agent.budget_park = Some(BudgetPark {
                    cap_usd: 5.0,
                    spend_usd: 5.25,
                    window: BudgetWindow::Session,
                    at: ts(1_000),
                    scope: BudgetScope::Agent,
                    account_kind: None,
                    resets_at: None,
                    reset_window: None,
                });
            },
            AgentStatus::Paused,
            false,
        ),
    ];

    for (label, mutate, expected_status, expected_open) in cases {
        let mut agent = lifted_base();
        mutate(&mut agent);
        assert_eq!(agent.effective_status(now), expected_status, "{label}");
        assert_eq!(agent.holds_open_turn(), expected_open, "{label}");
        if label == "open-waiting" {
            assert!(agent.is_awaiting_input(), "{label}");
        }
        if label == "hibernating" {
            agent.hibernation = None;
            assert_eq!(agent.effective_status(now), AgentStatus::Running, "woken");
            assert!(agent.holds_open_turn(), "woken");
        }
    }
}
