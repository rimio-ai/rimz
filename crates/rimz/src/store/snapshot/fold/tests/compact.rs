use super::*;

#[test]
fn soft_compact_events_hydrate_and_update_carried_receivers() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    let receiver = agent("claude", "receiver", AgentStatus::Running, 0);
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![receiver.clone()],
            ..EventCarryover::default()
        },
    )
    .unwrap();
    let mut record = MessageRecord::new(
        workspace,
        &receiver,
        "wrap up".to_owned(),
        DeliveryGate::Any,
    );
    let mut outcomes = Vec::new();
    for (step, status, method) in [
        ("wrap_up", MessageStatus::Sent, MessageEventMethod::Sent),
        (
            "continue",
            MessageStatus::Queued,
            MessageEventMethod::Queued,
        ),
        (
            "continue",
            MessageStatus::Delivered,
            MessageEventMethod::Delivered,
        ),
    ] {
        record.status = status;
        let mut event = EventEnvelope::message_event(&record, "session", method, None);
        event.timestamp = epoch();
        let mut params = event.params_value();
        params["soft_compact"] = serde_json::json!(step);
        event.params = serde_json::value::to_raw_value(&params).unwrap();
        event_log::append(&paths.events_log, &event).unwrap();
        let (cache, agents, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        outcomes.push(serde_json::to_value(&agents[0]).unwrap()["soft_compact_mark"].clone());
    }
    assert_eq!(
        outcomes,
        vec![
            serde_json::json!({"compactions": 0}),
            serde_json::json!({"compactions": 0, "continue_owed": {
                "message_id": record.message_id.as_str(),
                "queued_at": epoch(),
            }}),
            serde_json::json!({"compactions": 0}),
        ]
    );
}

fn compact_event(
    workspace: &WorkspaceId,
    id: u64,
    agent_id: &str,
    agent_name: Option<&str>,
    status: MessageStatus,
    tokens: Option<u64>,
) -> EventEnvelope {
    let mut message = MessageRecord::new(
        workspace.clone(),
        &agent("claude", agent_id, AgentStatus::Idle, 0),
        "/compact".to_owned(),
        DeliveryGate::Any,
    );
    message.message_id = message_id(id);
    message.body = MessageBody::Command;
    message.status = status;
    message.agent_name = agent_name.map(ToOwned::to_owned);
    message.compacted_context_tokens = tokens;
    let method = if status == MessageStatus::Delivered {
        MessageEventMethod::Delivered
    } else {
        MessageEventMethod::Sent
    };
    EventEnvelope::message_event(&message, "session", method, None)
}

#[test]
fn compact_command_events_stamp_the_agent_rollup() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            "sess-a",
            lifecycle::LifecycleSignal::Registered,
        ),
    )
    .unwrap();
    event_log::append(
        &paths.events_log,
        &compact_event(
            &workspace,
            1,
            "sess-a",
            None,
            MessageStatus::Sent,
            Some(150_000),
        ),
    )
    .unwrap();

    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    let agent = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-a")
        .expect("agent");
    assert_eq!(agent.last_compact_command_tokens, Some(150_000));
    assert!(agent.compacted_awaiting_prompt.is_some());
}

#[test]
fn compact_command_stamp_can_match_by_agent_name_after_session_adoption() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut lifecycle = lifecycle_at(
        &workspace,
        "claude",
        "SessionStart",
        "sess-a",
        lifecycle::LifecycleSignal::Registered,
    );
    lifecycle.params = serde_json::value::to_raw_value(&serde_json::json!({
        "event_name": "SessionStart",
        "agent_id": "sess-a",
        "agent_name": "lucid-atlas",
        "signal": { "signal": "registered" },
    }))
    .unwrap();
    event_log::append(&paths.events_log, &lifecycle).unwrap();
    event_log::append(
        &paths.events_log,
        &compact_event(
            &workspace,
            1,
            "provisional",
            Some("lucid-atlas"),
            MessageStatus::Sent,
            Some(175_000),
        ),
    )
    .unwrap();

    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    let agent = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-a")
        .expect("agent");
    assert_eq!(agent.last_compact_command_tokens, Some(175_000));
    assert!(agent.compacted_awaiting_prompt.is_some());
}

#[test]
fn compact_command_events_stamp_carryover_agents_after_rotation() {
    for target_id in ["sess-a", "provisional"] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let mut carried = agent("claude", "sess-a", AgentStatus::Idle, 0);
        carried.name = Some("lucid-atlas".to_owned());
        write_carryover(
            &paths.agents_carryover,
            &EventCarryover {
                agents: vec![carried, agent("claude", "untouched", AgentStatus::Idle, 0)],
                agent_identity: Default::default(),
                resume_outcomes: Vec::new(),
            },
        )
        .unwrap();
        event_log::append(
            &paths.events_log,
            &compact_event(
                &workspace,
                1,
                target_id,
                Some("lucid-atlas"),
                MessageStatus::Sent,
                Some(210_000),
            ),
        )
        .unwrap();

        let (cache, agents, _) = catch_up_rollup(&paths).unwrap();
        let agent = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-a")
            .expect("agent");
        assert_eq!(agent.last_compact_command_tokens, Some(210_000));
        assert!(agent.compacted_awaiting_prompt.is_some());
        let marker = agent.compacted_awaiting_prompt;
        write_rollup_cache(&paths, &cache).unwrap();
        let (advanced, agents, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(advanced.extent, cache.extent);
        let agent = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-a")
            .expect("carried agent after cache advancement");
        assert_eq!(agent.compacted_awaiting_prompt, marker);
        assert_eq!(agent.last_compact_command_tokens, Some(210_000));
        assert_eq!(advanced.raw_agents.len(), 1);
        assert_eq!(advanced.raw_agents[0].agent_id.as_str(), "sess-a");
    }
}

#[test]
fn carryover_compact_stamp_does_not_precede_earlier_lifecycle_events() {
    use lifecycle::LifecycleSignal;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![agent("claude", "predecessor", AgentStatus::Idle, 0)],
            ..EventCarryover::default()
        },
    )
    .unwrap();
    let mut observation = crate::agents::AgentLifecycleObservation::new(
        Some("successor".into()),
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: true,
        },
    );
    observation.compacted_from = Some("predecessor".into());
    event_log::append(
        &paths.events_log,
        &EventEnvelope::agent_lifecycle(
            workspace.clone(),
            "session",
            "claude",
            "SessionStart",
            &observation,
        ),
    )
    .unwrap();
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "claude",
            "UserPromptSubmit",
            "predecessor",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    )
    .unwrap();
    let sent = compact_event(
        &workspace,
        1,
        "predecessor",
        None,
        MessageStatus::Sent,
        Some(210_000),
    );
    event_log::append(&paths.events_log, &sent).unwrap();

    let (cache, agents, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    let (_, advanced, _) = catch_up_rollup(&paths).unwrap();
    for agents in [agents, advanced] {
        let predecessor = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "predecessor")
            .unwrap();
        assert_eq!(predecessor.compacted_awaiting_prompt, Some(sent.timestamp));
        assert_eq!(predecessor.last_compact_command_tokens, Some(210_000));
        let successor = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "successor")
            .unwrap();
        assert_eq!(successor.compacted_awaiting_prompt, None);
        assert_eq!(successor.last_compact_command_tokens, None);
    }
}

#[test]
fn compact_marker_without_native_turn_starts_persists_but_does_not_latch() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let unhooked = agent("unregistered", "sess-unhooked", AgentStatus::Idle, 0);
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![unhooked.clone()],
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();
    let mut command = MessageRecord::new(
        workspace,
        &unhooked,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command);
    for (status, method) in [
        (MessageStatus::Sent, MessageEventMethod::Sent),
        (MessageStatus::TimedOut, MessageEventMethod::TimedOut),
    ] {
        command.status = status;
        event_log::append(
            &paths.events_log,
            &EventEnvelope::message_event(&command, "session", method, None),
        )
        .unwrap();
        let (cache, agents, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(agents[0].compacted_awaiting_prompt.is_some());
        assert!(!agents[0].compaction_unprompted(Timestamp::now()));
    }
}

#[test]
fn compact_marker_needs_no_tokens_and_delayed_delivery_cannot_rearm_it() {
    use lifecycle::LifecycleSignal;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let registered = lifecycle_at(
        &workspace,
        "claude",
        "SessionStart",
        "sess-a",
        LifecycleSignal::Registered,
    );
    event_log::append(&paths.events_log, &registered).unwrap();
    let sent = compact_event(&workspace, 1, "sess-a", None, MessageStatus::Sent, None);
    event_log::append(&paths.events_log, &sent).unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(agents[0].compacted_awaiting_prompt, Some(sent.timestamp));
    assert_eq!(agents[0].last_compact_command_tokens, None);

    for (signal, expected) in [
        (LifecycleSignal::TurnStarted { turn_id: None }, None),
        (LifecycleSignal::Registered, Some(sent.timestamp)),
    ] {
        event_log::append(&paths.events_log, &sent).unwrap();
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        event_log::append(
            &paths.events_log,
            &lifecycle_at(&workspace, "claude", "boundary", "sess-a", signal),
        )
        .unwrap();
        event_log::append(
            &paths.events_log,
            &compact_event(
                &workspace,
                1,
                "sess-a",
                None,
                MessageStatus::Delivered,
                Some(80_000),
            ),
        )
        .unwrap();
        let (_, agents, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(agents[0].compacted_awaiting_prompt, expected);
        assert_eq!(agents[0].last_compact_command_tokens, Some(80_000));
        std::fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
        let (_, rebuilt, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(rebuilt[0].compacted_awaiting_prompt, expected);
    }
}

#[test]
fn successful_compaction_at_rest_sets_the_prompt_marker() {
    use lifecycle::LifecycleSignal;

    for auto in [Some(false), Some(true), None] {
        for failed in [false, true] {
            for marked in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let workspace = WorkspaceId::from_project_root(dir.path());
                let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
                paths.ensure_dirs().unwrap();
                event_log::append(
                    &paths.events_log,
                    &lifecycle_at(
                        &workspace,
                        "claude",
                        "SessionStart",
                        "sess-a",
                        LifecycleSignal::Registered,
                    ),
                )
                .unwrap();
                let sent = compact_event(&workspace, 1, "sess-a", None, MessageStatus::Sent, None);
                if marked {
                    event_log::append(&paths.events_log, &sent).unwrap();
                }
                event_log::append(
                    &paths.events_log,
                    &lifecycle_at(
                        &workspace,
                        "claude",
                        "PreCompact",
                        "sess-a",
                        LifecycleSignal::Compacting,
                    ),
                )
                .unwrap();
                let completed = lifecycle_at(
                    &workspace,
                    "claude",
                    "SessionStart",
                    "sess-a",
                    LifecycleSignal::CompactionEnded {
                        auto,
                        failed,
                        echo: false,
                    },
                );
                event_log::append(&paths.events_log, &completed).unwrap();
                let (_, agents, _) = catch_up_rollup(&paths).unwrap();
                let expected = if !failed {
                    Some(completed.timestamp)
                } else {
                    marked.then_some(sent.timestamp)
                };
                assert_eq!(
                    agents[0].compacted_awaiting_prompt, expected,
                    "auto={auto:?}, failed={failed}, marked={marked}"
                );
            }
        }
    }
}

fn fold_signals(
    signals: &[lifecycle::LifecycleSignal],
    cached_status: Option<AgentStatus>,
) -> AgentState {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    for signal in signals {
        let event = lifecycle_at(
            &workspace,
            "claude",
            "PostCompact",
            "sess-a",
            signal.clone(),
        );
        event_log::append(&paths.events_log, &event).unwrap();
    }
    if let Some(status) = cached_status {
        write_rollup_cache(
            &paths,
            &RollupCache {
                version: 34,
                file_id: None,
                extent: event_log::LogExtent {
                    generation: 0,
                    offset: std::fs::metadata(&paths.events_log).unwrap().len(),
                },
                raw_agents: vec![agent("claude", "sess-a", status, 0).into()],
                resume_outcomes: Vec::new(),
                agent_identity: AgentIdentityState::default(),
                saw_session_rebirth: false,
            },
        )
        .unwrap();
    }
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    agents
        .into_iter()
        .find(|agent| agent.agent_id == "sess-a")
        .unwrap()
}

#[test]
fn automatic_close_rests_at_rest_and_resumes_only_an_open_turn() {
    use lifecycle::LifecycleSignal::*;
    let ended = TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    };
    let close = CompactionEnded {
        auto: Some(true),
        failed: false,
        echo: false,
    };
    let resting = [
        Registered,
        TurnStarted { turn_id: None },
        ended,
        Compacting,
        close.clone(),
    ];
    // A v34 cache folded the resting close as a phantom running turn; v35 refolds it.
    for cached in [None, Some(AgentStatus::Running)] {
        let row = fold_signals(&resting, cached);
        assert_eq!(row.status, AgentStatus::Success, "cached={cached:?}");
        assert!(row.compacted_awaiting_prompt.is_some(), "cached={cached:?}");
        // The close is a request: it restarts the cache clock keep-warm reads.
        assert_eq!(row.last_request_at(), row.compacted_awaiting_prompt);
    }
    let row = fold_signals(
        &[Registered, TurnStarted { turn_id: None }, Compacting, close],
        None,
    );
    assert_eq!(row.status, AgentStatus::Running);
    assert_eq!(row.compacted_awaiting_prompt, None);
}

#[test]
fn deferred_triggerless_close_after_a_mid_turn_compaction_sets_no_marker() {
    use lifecycle::LifecycleSignal::*;
    // Codex queues `SessionStart(compact)` to the next turn, so it lands at
    // rest after the turn that auto-compacted has already ended.
    let row = fold_signals(
        &[
            Registered,
            TurnStarted { turn_id: None },
            Compacting,
            CompactionEnded {
                auto: Some(true),
                failed: false,
                echo: false,
            },
            TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            CompactionEnded {
                auto: None,
                failed: false,
                echo: true,
            },
        ],
        None,
    );
    assert_eq!(row.status, AgentStatus::Success);
    assert_eq!(row.compacted_awaiting_prompt, None);
}

#[test]
fn unbracketed_triggerless_close_leaves_marker_and_turn_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut prior = agent("claude", "sess-a", AgentStatus::Success, 0);
    prior.turn_started_at = Some(epoch());
    prior.user_turn_started_at = Some(epoch());
    prior.turn_ended_at = Some(epoch());
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![prior.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    let completed = lifecycle_at(
        &workspace,
        "claude",
        "SessionStart",
        "sess-a",
        lifecycle::LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: true,
        },
    );
    event_log::append(&paths.events_log, &completed).unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(agents[0].compacted_awaiting_prompt, None);
    assert_eq!(agents[0].status, AgentStatus::Success);
    assert_eq!(agents[0].turn_ended_at, prior.turn_ended_at);
    assert_eq!(agents[0].last_request_at(), prior.last_request_at());
}

#[test]
fn manual_compaction_successor_marker_survives_rotation_until_a_prompt() {
    use lifecycle::LifecycleSignal;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut observation = crate::agents::AgentLifecycleObservation::new(
        Some("successor".into()),
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
    );
    observation.compacted_from = Some("predecessor".into());
    let completed = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "codex",
        "SessionStart",
        &observation,
    );
    event_log::append(&paths.events_log, &completed).unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(
        agents[0].compacted_awaiting_prompt,
        Some(completed.timestamp)
    );
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents,
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();
    std::fs::remove_file(&paths.events_log).unwrap();
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "codex",
            "PreCompact",
            "successor",
            LifecycleSignal::Compacting,
        ),
    )
    .unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(
        agents[0].compacted_awaiting_prompt,
        Some(completed.timestamp)
    );
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "codex",
            "UserPromptSubmit",
            "successor",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    )
    .unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(agents[0].compacted_awaiting_prompt, None);
}

#[test]
fn linked_successor_carries_the_compact_marker_without_a_trigger_bit() {
    use lifecycle::LifecycleSignal;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut predecessor = agent("codex", "predecessor", AgentStatus::Idle, 0);
    predecessor.compacted_awaiting_prompt = Some(epoch());
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![predecessor],
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();
    let mut observation = crate::agents::AgentLifecycleObservation::new(
        Some("successor".into()),
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: true,
        },
    );
    observation.compacted_from = Some("predecessor".into());
    let completed = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "codex",
        "SessionStart",
        &observation,
    );
    event_log::append(&paths.events_log, &completed).unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    let successor = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "successor")
        .unwrap();
    assert_eq!(successor.compacted_awaiting_prompt, Some(epoch()));
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "codex",
            "UserPromptSubmit",
            "successor",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    )
    .unwrap();
    event_log::append(&paths.events_log, &completed).unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    let successor = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "successor")
        .unwrap();
    assert_eq!(successor.compacted_awaiting_prompt, None);
}

#[test]
fn unflagged_linked_successor_inherits_predecessor_marker_without_counting() {
    use lifecycle::LifecycleSignal;

    for (label, predecessor_marker) in [
        ("manual predecessor carries marker", Some(epoch())),
        ("auto mid-turn predecessor has no marker", None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let mut predecessor = agent("codex", "predecessor", AgentStatus::Idle, 0);
        predecessor.compacted_awaiting_prompt = predecessor_marker;
        write_carryover(
            &paths.agents_carryover,
            &EventCarryover {
                agents: vec![predecessor],
                agent_identity: Default::default(),
                resume_outcomes: Vec::new(),
            },
        )
        .unwrap();
        let mut observation = crate::agents::AgentLifecycleObservation::new(
            Some("successor".into()),
            LifecycleSignal::CompactionEnded {
                auto: None,
                failed: false,
                echo: false,
            },
        );
        observation.compacted_from = Some("predecessor".into());
        let completed = EventEnvelope::agent_lifecycle(
            workspace.clone(),
            "session",
            "codex",
            "SessionStart",
            &observation,
        );
        event_log::append(&paths.events_log, &completed).unwrap();
        let (_, agents, _) = catch_up_rollup(&paths).unwrap();
        let successor = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "successor")
            .unwrap();
        assert_eq!(successor.compaction_count, 0, "{label}");
        assert_eq!(successor.compacted_at, Some(completed.timestamp), "{label}");
        assert!(successor.compacted_unmeasured, "{label}");
        assert_eq!(
            successor.compacted_awaiting_prompt, predecessor_marker,
            "{label}"
        );
    }
}

#[test]
fn echo_closing_an_open_bracket_at_rest_sets_prompt_marker_without_counting_or_retiring() {
    use lifecycle::LifecycleSignal;

    for (label, at_rest) in [("at rest", true), ("mid-turn", false)] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        event_log::append(
            &paths.events_log,
            &lifecycle_at(
                &workspace,
                "claude",
                "SessionStart",
                "sess-a",
                LifecycleSignal::Registered,
            ),
        )
        .unwrap();
        let mut turn_start = crate::agents::AgentLifecycleObservation::new(
            Some("sess-a".into()),
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        turn_start
            .usage
            .set_call_split(Some(5_000), None, Some(80_000), None);
        turn_start.usage.context_window = Some(200_000);
        event_log::append(
            &paths.events_log,
            &EventEnvelope::agent_lifecycle(
                workspace.clone(),
                "session",
                "claude",
                "UserPromptSubmit",
                &turn_start,
            ),
        )
        .unwrap();
        if at_rest {
            event_log::append(
                &paths.events_log,
                &lifecycle_at(
                    &workspace,
                    "claude",
                    "Stop",
                    "sess-a",
                    LifecycleSignal::TurnEnded {
                        errored: false,
                        parked_on_background: false,
                        turn_id: None,
                    },
                ),
            )
            .unwrap();
        }
        event_log::append(
            &paths.events_log,
            &lifecycle_at(
                &workspace,
                "claude",
                "PreCompact",
                "sess-a",
                LifecycleSignal::Compacting,
            ),
        )
        .unwrap();
        let echo = lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            "sess-a",
            LifecycleSignal::CompactionEnded {
                auto: None,
                failed: false,
                echo: true,
            },
        );
        event_log::append(&paths.events_log, &echo).unwrap();
        let (_, agents, _) = catch_up_rollup(&paths).unwrap();
        let row = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-a")
            .unwrap();
        assert!(row.compacting_since.is_none(), "{label}");
        assert_eq!(row.compaction_count, 0, "{label}");
        assert_eq!(row.compacted_at, None, "{label}");
        assert_eq!(row.retired_context_tokens, None, "{label}");
        assert!(!row.compacted_unmeasured, "{label}");
        assert_eq!(
            row.compacted_awaiting_prompt,
            at_rest.then_some(echo.timestamp),
            "{label}"
        );
    }
}

#[test]
fn stall_interrupt_mark_survives_carryover_and_older_struct_decode() {
    use crate::agents::state::StallInterruptMark;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mark = StallInterruptMark {
        message_id: MessageId::new(),
        queued_at: Timestamp::from_second(100).unwrap(),
        typed_at: Some(Timestamp::from_second(105).unwrap()),
        settled_at: Some(Timestamp::from_second(120).unwrap()),
    };
    let mut row = agent("codex", "sess-carried", AgentStatus::Running, 100);
    row.stall_interrupt = Some(mark.clone());

    let encoded = serde_json::to_value(&row).unwrap();
    assert_eq!(
        encoded["stall_interrupt"]["message_id"],
        serde_json::json!(mark.message_id)
    );
    #[derive(serde::Deserialize)]
    struct OldAgentState {
        agent_id: crate::ids::AgentSessionId,
        status: AgentStatus,
    }
    let decoded_old: OldAgentState = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded_old.agent_id, row.agent_id);
    assert_eq!(decoded_old.status, AgentStatus::Running);

    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![row],
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();
    // Follow with a turn end after rotation: the mark must survive carryover and the lifecycle
    // fold.
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "codex",
            "Stop",
            "sess-carried",
            lifecycle::LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    )
    .unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    let carried = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-carried")
        .unwrap();
    assert_eq!(carried.stall_interrupt, Some(mark));
}

#[test]
fn reading_order_and_compaction_evidence_keys_cross_rotation_and_decode_both_directions() {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy, RetiredReading};

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let call = CallSplit::new(Some(2_052), Some(0), Some(8_075), Some(14)).unwrap();
    let reading_at = Timestamp::from_second(150).unwrap();
    let pending = RetiredReading::from_reading(ContextReading::provider_and_call(
        Occupancy::tokens(14_383),
        call,
        reading_at,
    ))
    .unwrap();
    let retired = RetiredReading::from_occupancy_tokens(26_700).unwrap();

    let mut row = agent("antigravity", "sess-carried", AgentStatus::Running, 150);
    row.usage_reading_at = Some(reading_at);
    row.pending_compaction_evidence = Some(pending);
    row.retired_reading =
        crate::agents::context::reading::RetiredReadings::from_pair(Some(retired), Some(pending));
    row.retired_context_tokens = Some(26_700);
    row.compacting_since = Some(reading_at);

    let encoded = serde_json::to_value(&row).unwrap();
    assert_eq!(encoded["usage_reading_at"], serde_json::json!(reading_at));
    assert_eq!(
        encoded["pending_compaction_evidence"]["occupancy_tokens"],
        serde_json::json!(14_383)
    );
    assert_eq!(
        encoded["retired_reading"][0]["occupancy_tokens"],
        serde_json::json!(26_700)
    );
    assert_eq!(
        encoded["retired_reading"][1]["occupancy_tokens"],
        serde_json::json!(14_383)
    );

    #[derive(serde::Deserialize)]
    struct OldAgentState {
        agent_id: crate::ids::AgentSessionId,
        status: AgentStatus,
        retired_context_tokens: Option<u64>,
    }
    let decoded_old: OldAgentState = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(decoded_old.agent_id, row.agent_id);
    assert_eq!(decoded_old.status, row.status);
    assert_eq!(decoded_old.retired_context_tokens, Some(26_700));

    let mut stripped = encoded;
    let obj = stripped.as_object_mut().unwrap();
    obj.remove("usage_reading_at");
    obj.remove("pending_compaction_evidence");
    obj.remove("retired_reading");
    let decoded_from_old: AgentState = serde_json::from_value(stripped).unwrap();
    assert_eq!(decoded_from_old.usage_reading_at, None);
    assert_eq!(decoded_from_old.pending_compaction_evidence, None);
    assert_eq!(
        decoded_from_old.retired_reading,
        crate::agents::context::reading::RetiredReadings::default()
    );
    assert_eq!(decoded_from_old.retired_context_tokens, Some(26_700));

    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![row],
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();

    let close = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "antigravity",
        "Stop",
        &crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-carried")),
            lifecycle::LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            },
        ),
    );
    event_log::append(&paths.events_log, &close).unwrap();
    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    let carried = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-carried")
        .unwrap();
    assert_eq!(carried.pending_compaction_evidence, None);
    assert_eq!(
        carried.retired_reading,
        crate::agents::context::reading::RetiredReadings::from_pair(Some(pending), None)
    );
    assert_eq!(carried.retired_context_tokens, Some(14_383));
}

#[test]
fn subagent_outcome_survives_carryover_and_older_struct_decode() {
    use crate::agents::SubagentOutcome;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let mut row = agent("deepseek", "child-carried", AgentStatus::Success, 150);
    row.parent_agent_id = Some(AgentSessionId::from("root"));
    row.subagent_outcome = Some(SubagentOutcome::Cancelled);

    let encoded = serde_json::to_value(&row).unwrap();
    assert_eq!(encoded["subagent_outcome"], serde_json::json!("cancelled"));

    #[derive(serde::Deserialize)]
    struct OldAgentState {
        agent_id: crate::ids::AgentSessionId,
        status: AgentStatus,
    }
    let decoded_old: OldAgentState = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(decoded_old.agent_id, row.agent_id);
    assert_eq!(decoded_old.status, row.status);

    let mut stripped = encoded;
    stripped.as_object_mut().unwrap().remove("subagent_outcome");
    let decoded_from_old: AgentState = serde_json::from_value(stripped).unwrap();
    assert_eq!(decoded_from_old.subagent_outcome, None);

    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![row],
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();

    let mut follow_up = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-carried")),
        lifecycle::LifecycleSignal::SubagentStopped { errored: false },
    );
    follow_up.parent_agent_id = Some(AgentSessionId::from("root"));
    follow_up.usage.run_total_tokens = Some(123);
    let event = EventEnvelope::agent_lifecycle(
        workspace,
        "session",
        "deepseek",
        "SubagentReconciled",
        &follow_up,
    );
    event_log::append(&paths.events_log, &event).unwrap();

    let (cache, agents, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    let (_, warm_agents, _) = catch_up_rollup(&paths).unwrap();
    for agents in [agents, warm_agents] {
        let carried = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "child-carried")
            .unwrap();
        assert_eq!(carried.subagent_outcome, Some(SubagentOutcome::Cancelled));
    }
}

#[test]
fn session_end_reason_and_predecessor_reason_survive_carryover_and_older_struct_decode() {
    use crate::agents::{AgentLifecycleObservation, SessionEndReason, SessionOrigin};

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let mut legacy_event_json = serde_json::to_value(AgentLifecycleObservation::new(
        Some(AgentSessionId::from("legacy-ended")),
        lifecycle::LifecycleSignal::Ended,
    ))
    .unwrap();
    legacy_event_json
        .as_object_mut()
        .unwrap()
        .remove("end_reason");
    let legacy_event: AgentLifecycleObservation =
        serde_json::from_value(legacy_event_json).unwrap();
    assert_eq!(legacy_event.end_reason, None);

    let mut ended = agent("claude", "sess-cleared", AgentStatus::Idle, 100);
    ended.ended_at = Some(ended.last_activity);
    ended.end_reason = Some(SessionEndReason::Cleared);
    ended.origin = Some(SessionOrigin::Fresh);
    ended.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
    ));

    let mut successor = agent("claude", "sess-next", AgentStatus::Idle, 110);
    successor.predecessor_end_reason = Some(SessionEndReason::Cleared);

    let mut legacy_row_json = serde_json::to_value(&ended).unwrap();
    legacy_row_json
        .as_object_mut()
        .unwrap()
        .remove("end_reason");
    legacy_row_json
        .as_object_mut()
        .unwrap()
        .remove("predecessor_end_reason");
    let decoded_legacy_row: AgentState = serde_json::from_value(legacy_row_json).unwrap();
    assert_eq!(decoded_legacy_row.end_reason, None);
    assert_eq!(decoded_legacy_row.predecessor_end_reason, None);

    #[derive(serde::Deserialize)]
    struct OlderAgentState {
        agent_id: AgentSessionId,
        status: AgentStatus,
    }
    let decoded_old: OlderAgentState =
        serde_json::from_slice(&serde_json::to_vec(&ended).unwrap()).unwrap();
    assert_eq!(decoded_old.agent_id, ended.agent_id);
    assert_eq!(decoded_old.status, AgentStatus::Idle);

    let mut ended_after_clear = agent("claude", "sess-exited", AgentStatus::Idle, 105);
    ended_after_clear.ended_at = Some(ended_after_clear.last_activity);
    ended_after_clear.end_reason = Some(SessionEndReason::UserExit);
    ended_after_clear.origin = Some(SessionOrigin::Fresh);
    ended_after_clear.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%2"),
    ));

    let mut earlier_cleared = agent("claude", "sess-cleared-p2", AgentStatus::Idle, 95);
    earlier_cleared.ended_at = Some(earlier_cleared.last_activity);
    earlier_cleared.end_reason = Some(SessionEndReason::Cleared);
    earlier_cleared.origin = Some(SessionOrigin::Fresh);
    earlier_cleared.pane = ended_after_clear.pane.clone();

    let mut resumed_cleared = agent("claude", "sess-resumed-cleared", AgentStatus::Idle, 100);
    resumed_cleared.ended_at = Some(resumed_cleared.last_activity);
    resumed_cleared.end_reason = Some(SessionEndReason::Cleared);
    resumed_cleared.origin = None;
    resumed_cleared.pane = Some(crate::pane::PaneRef::from_id(
        crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%3"),
    ));
    let owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, "claude", 77, None);
    resumed_cleared.runtime_owner = Some(owner.clone());

    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![
                ended,
                successor,
                earlier_cleared,
                ended_after_clear,
                resumed_cleared,
            ],
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();

    let mut post_rotation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-after-rotation")),
        lifecycle::LifecycleSignal::Registered,
    );
    post_rotation.origin = Some(SessionOrigin::Fresh);
    post_rotation.pane_id = Some(crate::ids::PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        "%1",
    ));
    let mut envelope = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "SessionStart",
        &post_rotation,
    );
    envelope.timestamp = epoch() + std::time::Duration::from_secs(20);
    event_log::append(&paths.events_log, &envelope).unwrap();

    let mut relaunch_after_exit = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-relaunch-p2")),
        lifecycle::LifecycleSignal::Registered,
    );
    relaunch_after_exit.origin = Some(SessionOrigin::Fresh);
    relaunch_after_exit.pane_id = Some(crate::ids::PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        "%2",
    ));
    let mut relaunch_env = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "SessionStart",
        &relaunch_after_exit,
    );
    relaunch_env.timestamp = epoch() + std::time::Duration::from_secs(25);
    event_log::append(&paths.events_log, &relaunch_env).unwrap();

    let mut after_resume_clear = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-after-resume-clear")),
        lifecycle::LifecycleSignal::Registered,
    );
    after_resume_clear.origin = Some(SessionOrigin::Fresh);
    after_resume_clear.pane_id = Some(crate::ids::PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        "%3",
    ));
    after_resume_clear.runtime_owner = Some(owner);
    let mut resume_clear_env = EventEnvelope::agent_lifecycle(
        workspace,
        "session",
        "claude",
        "SessionStart",
        &after_resume_clear,
    );
    resume_clear_env.timestamp = epoch() + std::time::Duration::from_secs(30);
    event_log::append(&paths.events_log, &resume_clear_env).unwrap();

    let (cache, agents, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    let (_, warm_agents, _) = catch_up_rollup(&paths).unwrap();
    for agents in [agents, warm_agents] {
        let pred = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-cleared")
            .unwrap();
        assert_eq!(pred.end_reason, Some(SessionEndReason::Cleared));
        let carried_next = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-next")
            .unwrap();
        assert_eq!(
            carried_next.predecessor_end_reason,
            Some(SessionEndReason::Cleared)
        );
        let after_rot = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-after-rotation")
            .unwrap();
        assert_eq!(
            after_rot.predecessor_end_reason,
            Some(SessionEndReason::Cleared)
        );
        let relaunch = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-relaunch-p2")
            .unwrap();
        assert_eq!(relaunch.predecessor_end_reason, None);
        let resume_clear = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-after-resume-clear")
            .unwrap();
        assert_eq!(
            resume_clear.predecessor_end_reason,
            Some(SessionEndReason::Cleared)
        );
    }
}
