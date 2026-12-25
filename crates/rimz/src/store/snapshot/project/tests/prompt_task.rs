use super::*;

#[test]
fn prompt_wake_only_classifies_full_batches_before_labelling() {
    let wait = format!("Type: WAIT\nFrom: @rimz\nContent:\n{}", "wake ".repeat(60));
    let peer = "Type: AGENT_MESSAGE\nFrom: @coder\nContent:\nNext task.";
    let signal = "Type: SIGNAL\nFrom: @rimz\nContent:\nCI finished.";
    let prefix = wait.chars().take(160).collect::<String>();
    assert!(crate::store::message::prompt_is_wake_only(&prefix));
    for (prompt, expected) in [
        (format!("{wait}\n\n{peer}"), false),
        (format!("{wait}\n\n{signal}"), true),
    ] {
        let started = raw_lifecycle(
            "claude",
            serde_json::json!({
                "agent_id": "s1",
                "signal": { "signal": "turn_started" },
                "prompt": prompt,
            }),
        );
        let stop = raw_lifecycle(
            "claude",
            serde_json::json!({
                "agent_id": "s1",
                "signal": {
                    "signal": "turn_ended",
                    "errored": false,
                    "parked_on_background": false,
                },
            }),
        );
        let agents = reduce_agent_states(&[started, stop]);
        assert_eq!(agents[0].prompt_wake_only, expected);
        let label = agents[0].prompt.as_deref().unwrap();
        assert!(label.chars().count() <= 160);
        assert!(!crate::store::message::prompt_is_wake_only(label));
    }
}

#[test]
fn prompt_persists_past_stop_while_task_clears() {
    let prompt = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "UserPromptSubmit",
            "agent_id": "s1",
            "signal": { "signal": "turn_started" },
            "task": "fix auth flow",
            "prompt": "fix auth flow",
        }),
    );
    let prompt_ts = prompt.timestamp;
    let stop = raw_lifecycle(
        "claude",
        serde_json::json!({ "event_name": "Stop", "agent_id": "s1", "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false } }),
    );
    let agents = reduce_agent_states(&[prompt, stop]);
    let agent = agents.iter().find(|a| a.agent_id == "s1").expect("agent");
    assert_eq!(
        agent.turn_started_at,
        Some(prompt_ts),
        "the later Stop must not advance the turn boundary"
    );
    assert_eq!(agent.task, None, "the task clears on idle");
    assert_eq!(
        agent.prompt.as_deref(),
        Some("fix auth flow"),
        "the latest prompt persists past the Stop"
    );
    assert_eq!(agent.first_prompt.as_deref(), Some("fix auth flow"));
}

#[test]
fn first_prompt_sets_once_and_skips_control_turns() {
    let prompt = |value: &str| {
        raw_lifecycle(
            "claude",
            serde_json::json!({
                "event_name": "UserPromptSubmit",
                "agent_id": "s1",
                "signal": { "signal": "turn_started" },
                "prompt": value,
            }),
        )
    };
    let agents = reduce_agent_states(&[
        prompt("<task-notification>synthetic</task-notification>"),
        prompt("stable first prompt"),
        prompt("latest prompt"),
    ]);

    assert_eq!(
        agents[0].first_prompt.as_deref(),
        Some("stable first prompt")
    );
    assert_eq!(agents[0].prompt.as_deref(), Some("latest prompt"));
}

#[test]
fn adapter_description_replaces_launch_label_and_carries_forward() {
    let launch = raw_launch_with_description(
        AgentLaunchState::Bound,
        "s1",
        "lucid-atlas",
        None,
        Some("launch label"),
    );
    let titled = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "Stop",
            "agent_id": "s1",
            "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false },
            "description": "native title",
        }),
    );
    let later = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "UserPromptSubmit",
            "agent_id": "s1",
            "signal": { "signal": "turn_started" },
        }),
    );

    let agents = reduce_agent_states(&[launch, titled, later]);
    assert_eq!(agents[0].description.as_deref(), Some("native title"));
}

#[test]
fn lifecycle_carries_transcript_path_and_prompt_labels() {
    let start = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "s1",
            "signal": { "signal": "registered" },
            "transcript_path": "/tmp/s1.jsonl",
        }),
    );
    let mut events = vec![start];
    for index in 0..18 {
        events.push(raw_lifecycle(
            "claude",
            serde_json::json!({
                "event_name": "UserPromptSubmit",
                "agent_id": "s1",
                "signal": { "signal": "turn_started" },
                "prompt": format!("prompt {index}"),
            }),
        ));
    }

    let agents = reduce_agent_states(&events);
    let agent = agents.iter().find(|a| a.agent_id == "s1").expect("agent");

    assert_eq!(agent.transcript_path.as_deref(), Some("/tmp/s1.jsonl"));
    assert_eq!(agent.prompt.as_deref(), Some("prompt 17"));
    assert_eq!(agent.first_prompt.as_deref(), Some("prompt 0"));
}

#[test]
fn launch_prompts_keep_first_and_latest_labels() {
    let launch_with_prompt = |prompt: &str, offset: i64| {
        let mut event = launch_event(
            "codex",
            AgentLaunchPayload {
                prompt: Some(prompt.to_owned()),
                ..launch_payload("launch_a", "lucid-atlas")
            },
        );
        event.timestamp = Timestamp::from_second(epoch().as_second() + offset).unwrap();
        event
    };

    let agents = reduce_agent_states(&[
        launch_with_prompt("plan", 1),
        launch_with_prompt("build", 2),
        launch_with_prompt("verify", 3),
    ]);

    assert_eq!(agents[0].prompt.as_deref(), Some("verify"));
    assert_eq!(agents[0].first_prompt.as_deref(), Some("plan"));
}

#[test]
fn keepalive_ping_preserves_task_and_card_description() {
    let ping = "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    let decode_event = |kind: &str, secs: i64, event_name: &str, payload: serde_json::Value| {
        let output = crate::agents::registry::definition_by_kind(kind)
            .unwrap()
            .decode_hook(event_name, &payload, &BTreeMap::new())
            .unwrap();
        let observation = output.lifecycle().cloned().expect("lifecycle observation");
        let mut event =
            EventEnvelope::agent_lifecycle(workspace(), "session", kind, event_name, &observation);
        event.timestamp = Timestamp::from_second(epoch().as_second() + secs).unwrap();
        (event, observation)
    };

    for kind in ["claude", "codex"] {
        let (real_start, _) = decode_event(
            kind,
            1,
            "UserPromptSubmit",
            json!({ "session_id": "s1", "prompt": "fix auth flow" }),
        );
        let (real_stop, _) = decode_event(kind, 2, "Stop", json!({ "session_id": "s1" }));
        let (ping_start, ping_obs) = decode_event(
            kind,
            3,
            "UserPromptSubmit",
            json!({ "session_id": "s1", "prompt": ping }),
        );
        assert!(
            ping_obs
                .task
                .as_deref()
                .is_some_and(|task| task.contains("CACHE_KEEPALIVE")),
            "{kind} UserPromptSubmit decode must exercise observation.task"
        );
        let (ping_stop, _) = decode_event(kind, 4, "Stop", json!({ "session_id": "s1" }));

        let open =
            reduce_agent_states(&[real_start.clone(), real_stop.clone(), ping_start.clone()])
                .remove(0);
        assert!(open.ping_turn, "{kind} ping should be open");
        assert_eq!(
            open.task, None,
            "{kind} open ping must not store ping text in task"
        );
        assert_eq!(open.prompt.as_deref(), Some("fix auth flow"), "{kind}");
        let open_row = row_from_agent(&open, open.last_activity);
        assert_eq!(
            open_row
                .as_agent()
                .and_then(|card| card.activity_description()),
            Some("fix auth flow"),
            "{kind} card must not display CACHE_KEEPALIVE while ping is open"
        );

        let closed = reduce_agent_states(&[real_start, real_stop, ping_start, ping_stop]).remove(0);
        assert!(!closed.ping_turn, "{kind}");
        assert_eq!(closed.task, None, "{kind}");
        let closed_row = row_from_agent(&closed, closed.last_activity);
        assert_eq!(
            closed_row
                .as_agent()
                .and_then(|card| card.activity_description()),
            Some("fix auth flow"),
            "{kind}"
        );
    }

    let lifecycle = |secs: i64, params: serde_json::Value| raw_lifecycle_at("claude", secs, params);
    let parked_with_task = vec![
        lifecycle(
            1,
            json!({
                "agent_id": "s2",
                "signal": { "signal": "turn_started", "turn_id": "r1" },
                "prompt": "monitor build",
                "task": "monitor build",
            }),
        ),
        lifecycle(
            2,
            json!({
                "agent_id": "s2",
                "signal": {
                    "signal": "turn_ended",
                    "errored": false,
                    "parked_on_background": true,
                    "turn_id": "r1",
                },
                "task": "monitor build",
            }),
        ),
        lifecycle(
            3,
            json!({
                "agent_id": "s2",
                "signal": { "signal": "turn_started", "turn_id": "p1" },
                "prompt": ping,
                "task": ping,
            }),
        ),
        lifecycle(
            4,
            json!({
                "agent_id": "s2",
                "signal": {
                    "signal": "turn_ended",
                    "errored": false,
                    "parked_on_background": false,
                    "turn_id": "r1",
                },
            }),
        ),
        lifecycle(
            5,
            json!({
                "agent_id": "s2",
                "signal": { "signal": "registered" },
                "state_snapshot": true,
                "task": "snapshot noise",
            }),
        ),
    ];
    let during_ping = reduce_agent_states(&parked_with_task).remove(0);
    assert!(during_ping.ping_turn);
    assert_eq!(
        during_ping.task.as_deref(),
        Some("monitor build"),
        "ping open, stale report, and snapshot while open must keep prior task"
    );

    let mut with_close = parked_with_task.clone();
    with_close.push(lifecycle(
        6,
        json!({
            "agent_id": "s2",
            "signal": {
                "signal": "turn_ended",
                "errored": false,
                "parked_on_background": true,
                "turn_id": "p1",
            },
        }),
    ));
    let after_close = reduce_agent_states(&with_close).remove(0);
    assert!(!after_close.ping_turn);
    assert_eq!(
        after_close.task.as_deref(),
        Some("monitor build"),
        "ping close must preserve prior task"
    );

    let mut next_turn = with_close;
    next_turn.push(lifecycle(
        7,
        json!({
            "agent_id": "s2",
            "signal": { "signal": "turn_started", "turn_id": "r2" },
            "prompt": "ship fix",
            "task": "ship fix",
        }),
    ));
    let after_real_turn = reduce_agent_states(&next_turn).remove(0);
    assert_eq!(after_real_turn.task.as_deref(), Some("ship fix"));

    let active_keepalive = reduce_agent_states(&[
        lifecycle(
            1,
            json!({
                "agent_id": "s3",
                "signal": { "signal": "turn_started", "turn_id": "r1" },
                "prompt": "build it",
                "task": "build it",
            }),
        ),
        lifecycle(
            2,
            json!({
                "agent_id": "s3",
                "signal": { "signal": "turn_started", "turn_id": "r2" },
                "prompt": ping,
                "task": ping,
            }),
        ),
    ])
    .remove(0);
    assert!(!active_keepalive.ping_turn);
}
