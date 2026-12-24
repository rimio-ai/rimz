use super::*;
use std::borrow::Borrow;

#[test]
fn carryover_trunk_lane_is_stamped_as_root_lane_on_empty_log() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut row = agent("claude", "carried", AgentStatus::Idle, 1_000);
    row.lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Trunk,
        dir.path().display().to_string(),
    ));
    row.root_lane = false;
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![row],
            ..EventCarryover::default()
        },
    )
    .unwrap();

    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(agents.len(), 1);
    assert!(agents[0].root_lane);
}

#[test]
fn rebirth_map_pass_shares_already_unstamped_rows() {
    let original = rebirth_rows();
    let mut unstamped = original.clone();
    let before = testkit::fold_row_copies();
    unstamp_for_rebirth(&mut unstamped.agents);
    assert_rebirth_sharing(&original, &unstamped);
    assert_eq!(testkit::fold_row_copies() - before, 1);
}

#[test]
fn rebirth_carryover_shares_already_unstamped_rows() {
    let original = rebirth_rows();
    let before = testkit::fold_row_copies();
    let unstamped = original.unstamped_for_rebirth();
    assert_rebirth_sharing(&original, &unstamped);
    assert_eq!(testkit::fold_row_copies() - before, 1);
    assert!(Arc::ptr_eq(&unstamped, &original.unstamped_for_rebirth()));
    assert_eq!(testkit::fold_row_copies() - before, 1);
}

fn rebirth_rows() -> FoldCarryover {
    let mut stable = agent("claude", "stable", AgentStatus::Idle, 1_000);
    stable.kind_ordinal = None;
    stable.pane = None;
    stable.on_screen_at = None;
    let mut stamped = stable.clone();
    stamped.agent_id = "stamped".into();
    stamped.kind_ordinal = Some(1);
    stamped.on_screen_at = Some(epoch());
    FoldCarryover {
        agents: vec![stable.into(), stamped.into()],
        ..Default::default()
    }
}

fn assert_rebirth_sharing(original: &FoldCarryover, unstamped: &FoldCarryover) {
    let original_stable: &AgentState = original.agents[0].borrow();
    let unstamped_stable: &AgentState = unstamped.agents[0].borrow();
    assert!(
        std::ptr::eq(original_stable, unstamped_stable),
        "unchanged row must stay shared"
    );
    assert!(unstamped.agents[1].kind_ordinal.is_none());
    assert!(unstamped.agents[1].on_screen_at.is_none());
    assert_eq!(original.agents[1].kind_ordinal, Some(1));
}

#[test]
fn launch_warnings_hydrate_a_rotated_row() {
    let carried = agent("codex", "agent-1", AgentStatus::Idle, 1_000);
    let warning = EventEnvelope::new(
        WorkspaceId::from_project_root(Path::new("/tmp/x")),
        "session",
        "codex",
        "agent",
        "agent.launch_warnings",
        serde_json::json!({"agent_id": "agent-1", "warnings": ["degraded launch"]}),
    );
    let merged = agent_rollup_with_carryover(&[warning], vec![carried]);
    assert_eq!(merged.len(), 1);
    assert_eq!(
        serde_json::to_value(&merged[0]).unwrap()["launch_warnings"],
        serde_json::json!(["degraded launch"])
    );
}

#[test]
fn tune_and_reminder_claims_hydrate_a_rotated_row() {
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/x"));
    let kind = AgentKind::new_unchecked("codex");
    let tune = EventEnvelope::agent_tune(
        workspace.clone(),
        "session",
        &kind,
        &crate::store::event::AgentTunePayload {
            agent_id: "agent-1".into(),
            setting: crate::agents::state::TuneSetting::SmartCompact,
            value: Some("70%".to_owned()),
            by: None,
        },
    );
    let claim = EventEnvelope::agent_soft_compact_claimed(
        workspace,
        "session",
        &kind,
        &crate::store::event::SoftCompactClaim {
            agent_id: "agent-1".into(),
            compactions: 0,
            rung: 1,
            threshold: crate::store::message::AutoCompact::Tokens(100_000),
            label: None,
            occupied_tokens: None,
        },
    );
    for (event, stored, expected) in [
        (tune, "/tune/smart_compact/value", serde_json::json!("70%")),
        (claim, "/soft_compact_mark/rung", serde_json::json!(1)),
    ] {
        let carried = agent("codex", "agent-1", AgentStatus::Idle, 1_000);
        let merged = agent_rollup_with_carryover(&[event], vec![carried]);
        assert_eq!(
            serde_json::to_value(&merged[0]).unwrap().pointer(stored),
            Some(&expected)
        );
    }
}

#[test]
fn a_cold_fold_numbers_a_new_session_from_the_stored_identity_not_the_backfill() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut pruned = agent("claude", "pruned", AgentStatus::Idle, 1_000);
    pruned.kind_ordinal = Some(2);
    let mut unnumbered = agent("claude", "unnumbered", AgentStatus::Idle, 1_000);
    unnumbered.kind_ordinal = None;
    unnumbered.ended_at = Some(recent(60));
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![unnumbered],
            agent_identity: AgentIdentityState::default().with_agent_ordinals(&[pruned]),
            ..EventCarryover::default()
        },
    )
    .unwrap();
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            "new",
            lifecycle::LifecycleSignal::Registered,
        ),
    )
    .unwrap();

    let (_, agents, _) = catch_up_rollup(&paths).unwrap();
    let new = agents.iter().find(|agent| agent.agent_id == "new").unwrap();
    assert_eq!(new.kind_ordinal, Some(3));
}

#[test]
fn merge_carryover_prefers_newer_observation_and_preserves_orphans() {
    for (label, carried_seen, live_seen) in [
        ("strictly newer live observation wins", 1_000, 2_000),
        ("live wins an equal last_seen tie", 2_000, 2_000),
    ] {
        let mut carried = agent("claude", "agent-1", AgentStatus::Idle, carried_seen);
        carried.worktree_branch = Some("main".into());
        let mut live = agent("claude", "agent-1", AgentStatus::Running, live_seen);
        live.worktree_branch = Some("feature".into());
        let live = Arc::new(live);

        let merged = AgentRollup::layered(
            fold_ready(vec![carried]),
            std::slice::from_ref(&live),
            &AgentIdentityState::default(),
        )
        .to_vec();
        assert_eq!(merged.len(), 1, "{label}");
        assert_eq!(merged[0].status, AgentStatus::Running, "{label}");
        assert_eq!(
            merged[0].worktree_branch.as_deref(),
            Some("feature"),
            "{label}"
        );
    }

    let only_in_carryover = agent("claude", "agent-1", AgentStatus::Idle, 1_000);
    let only_live = Arc::new(agent("codex", "agent-2", AgentStatus::Running, 2_000));
    let merged = AgentRollup::layered(
        fold_ready(vec![only_in_carryover]),
        std::slice::from_ref(&only_live),
        &AgentIdentityState::default(),
    );
    assert_eq!(merged.len(), 2);

    let mut newer_carried = agent("claude", "agent-1", AgentStatus::Idle, 2_000);
    newer_carried.worktree_branch = Some("main".into());
    let older_live = Arc::new(agent("claude", "agent-1", AgentStatus::Running, 1_000));
    let merged = AgentRollup::layered(
        fold_ready(vec![newer_carried]),
        std::slice::from_ref(&older_live),
        &AgentIdentityState::default(),
    )
    .to_vec();
    assert_eq!(merged.len(), 1, "a newer carried observation keeps its row");
    assert_eq!(merged[0].status, AgentStatus::Idle);
}

#[test]
fn find_answers_each_key_as_the_merged_iteration_does() {
    let launch: AgentSessionId = "launch_retired".into();
    let mut newer_base = agent("claude", "c-base-newer", AgentStatus::Idle, 3_000);
    newer_base.worktree_branch = Some("carried".into());
    let carryover = fold_ready(vec![
        agent("claude", "a-base-only", AgentStatus::Idle, 1_000),
        agent("claude", "b-both", AgentStatus::Idle, 1_000),
        newer_base,
        agent("claude", launch.as_str(), AgentStatus::Idle, 1_000),
        agent("codex", "b-both", AgentStatus::Idle, 1_000),
    ]);
    let live: Vec<_> = [
        agent("claude", "b-both", AgentStatus::Running, 2_000),
        agent("claude", "c-base-newer", AgentStatus::Running, 2_000),
        agent("claude", "d-live-only", AgentStatus::Running, 2_000),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();
    let identity: AgentIdentityState =
        serde_json::from_value(serde_json::json!({ "consumed_launches": [launch.as_str()] }))
            .unwrap();
    let layered = AgentRollup::layered(carryover, &live, &identity);
    let unsorted = AgentRollup::from(vec![
        agent("claude", "d-live-only", AgentStatus::Running, 2_000),
        agent("claude", "a-dup", AgentStatus::Running, 2_000),
        agent("claude", "a-dup", AgentStatus::Idle, 1_000),
    ]);
    for rollup in [&layered, &unsorted] {
        for (kind, id) in [
            ("claude", "a-base-only"),
            ("claude", "b-both"),
            ("codex", "b-both"),
            ("claude", "c-base-newer"),
            ("claude", "d-live-only"),
            ("claude", "a-dup"),
            ("claude", launch.as_str()),
            ("claude", "absent"),
            ("pi", "b-both"),
        ] {
            let id = AgentSessionId::from(id);
            let walked = rollup
                .iter()
                .find(|agent| agent.kind == kind && agent.agent_id == id);
            assert_eq!(
                rollup.find(kind, &id).map(std::ptr::from_ref),
                walked.map(std::ptr::from_ref),
                "{kind}/{id:?}"
            );
        }
    }
    assert!(
        layered.find("claude", &launch).is_none(),
        "a retired row stays hidden"
    );
}

fn fold_ready(agents: Vec<AgentState>) -> Arc<FoldCarryover> {
    Arc::new(FoldCarryover::from_raw(EventCarryover {
        agents,
        ..EventCarryover::default()
    }))
}

#[test]
fn live_legacy_carryover_prompts_are_normalized() {
    let mut live = agent("claude", "live", AgentStatus::Running, 1_000);
    live.first_prompt = Some(format!("first\n {}", "雪".repeat(300)));
    live.prompt = Some("latest\u{0007}\t request".to_owned());
    let carried = FoldCarryover::from_raw(EventCarryover {
        agents: vec![live.clone()],
        ..EventCarryover::default()
    });
    let row = carried.get(&live.kind, &live.agent_id).unwrap();
    assert_eq!(
        row.first_prompt,
        Some(format!("first {}", "雪".repeat(154)))
    );
    assert_eq!(row.prompt.as_deref(), Some("latest request"));
    assert!(!row.prompt_wake_only);
}

#[test]
fn legacy_carryover_classifies_wakes_before_labeling() {
    let wake = format!(
        "Type: WAIT\nFrom: @rimz\nContent:\n{}",
        "check back ".repeat(40)
    );
    let mixed = format!("{wake}\n\nType: AGENT_MESSAGE\nFrom: @otter\nContent:\nanswer me");
    for (prompt, stamped, expected) in [
        (wake.clone(), false, true),
        ("a user request ".repeat(40), false, false),
        (mixed, false, false),
        (
            "Type: WAIT From: @rimz Content: check back".to_owned(),
            false,
            false,
        ),
        ("a normalized wake label".to_owned(), true, true),
    ] {
        let mut live = agent("claude", "live", AgentStatus::Running, 1_000);
        live.prompt = Some(prompt.clone());
        live.prompt_wake_only = stamped;
        let carried = FoldCarryover::from_raw(EventCarryover {
            agents: vec![live.clone()],
            ..EventCarryover::default()
        });
        let row = carried.get(&live.kind, &live.agent_id).unwrap();
        assert_eq!(row.prompt_wake_only, expected, "{prompt}");
        assert!(row.prompt.as_ref().unwrap().chars().count() <= 160);
    }
}

#[test]
fn ended_carryover_keeps_bounded_labels_without_splitting_characters() {
    for (prompt, expected) in [
        ("é🦊".repeat(200), "é🦊".repeat(80)),
        (format!("{}\nsecond line", "x".repeat(300)), "x".repeat(160)),
        ("short prompt".to_owned(), "short prompt".to_owned()),
        (
            "first line\r\nsecond line".to_owned(),
            "first line second line".to_owned(),
        ),
        (
            "\n  \nfix the auth flow\nthen ship".to_owned(),
            "fix the auth flow then ship".to_owned(),
        ),
    ] {
        let mut ended = agent("claude", "ended", AgentStatus::Success, 1_000);
        ended.ended_at = Some(ended.last_seen);
        ended.first_prompt = Some(prompt);
        ended.prompt = Some("latest prompt".to_owned());
        let mut stamp = pane("%7", "claude", "/repo");
        stamp.foreground_cmdline = Some("foreground prompt".to_owned());
        stamp.spawn_command = Some("birth prompt".to_owned());
        ended.pane = Some(stamp);
        let mut continuing = ended.clone();
        continuing.agent_id = "continuing".into();
        continuing.ended_at = None;
        let trimmed = FoldCarryover::from_raw(EventCarryover {
            agents: vec![ended, continuing.clone()],
            ..EventCarryover::default()
        });
        let ended = trimmed.get(&continuing.kind, &"ended".into()).unwrap();
        assert_eq!(ended.first_prompt.as_deref(), Some(expected.as_str()));
        assert_eq!(ended.prompt.as_deref(), Some("latest prompt"));
        let stamp = ended.pane.as_ref().unwrap();
        assert!(stamp.foreground_cmdline.is_none());
        assert!(stamp.spawn_command.is_none());
        let live = trimmed.get(&continuing.kind, &continuing.agent_id).unwrap();
        assert_eq!(live.first_prompt.as_deref(), Some(expected.as_str()));
        assert_eq!(live.prompt, continuing.prompt);
        assert_eq!(live.pane, continuing.pane);
    }
}

#[test]
fn ended_carried_child_keeps_its_activity_label_and_truncated_prefix_filter() {
    let mut child = agent("claude", "child", AgentStatus::Success, 1_000);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    child.ended_at = Some(child.last_seen);
    child.first_prompt = Some(format!("{}\nsecond line", "x".repeat(240)));
    assert!(child.description.is_none());
    assert!(child.task.is_none());
    let trimmed = FoldCarryover::from_raw(EventCarryover {
        agents: vec![child],
        ..EventCarryover::default()
    });
    let mut child = trimmed.agents[0].as_ref().clone();
    assert_eq!(child.activity_line(), Some("x".repeat(160)));
    child.context = Some(crate::agents::AgentContext {
        session_name: Some("x".repeat(120)),
        ..Default::default()
    });
    assert_eq!(child.activity_line(), Some("x".repeat(160)));
    child.context.as_mut().unwrap().session_name = Some("x".repeat(200));
    assert_eq!(
        child.activity_line(),
        Some("x".repeat(200)),
        "a session name longer than the retained prompt is no longer its prefix"
    );
}

#[test]
fn rebirth_keeps_live_ordinals_ahead_of_continuing_carryover_in_warm_and_cold_folds() {
    let workspace = workspace();
    let mut ended = agent("claude", "ended", AgentStatus::Success, 1_000);
    ended.ended_at = Some(ended.last_seen);
    ended.name = Some("ended-one".to_owned());
    ended.kind_ordinal = Some(10);
    let mut continuing = agent("claude", "continuing", AgentStatus::Idle, 1_000);
    continuing.name = Some("continuing-one".to_owned());
    continuing.kind_ordinal = Some(20);
    let carryover = fold_ready(vec![ended, continuing]);
    let rebirth = EventEnvelope::session_rebirth(workspace.clone(), "session");
    let registered = lifecycle_at(
        &workspace,
        "claude",
        "SessionStart",
        "new-session",
        lifecycle::LifecycleSignal::Registered,
    );
    let warning = EventEnvelope::new(
        workspace,
        "session",
        "claude",
        "agent",
        "agent.launch_warnings",
        serde_json::json!({"agent_id": "continuing", "warnings": ["resume warning"]}),
    );
    for prefix_events in [vec![rebirth.clone()], vec![rebirth.clone(), warning]] {
        let prefix = fold_delta(
            FoldDeltaSeed::default(),
            carryover.clone(),
            &decode_events(&prefix_events),
            epoch(),
        );
        let warm = fold_delta(
            FoldDeltaSeed {
                agents: prefix
                    .raw_agents
                    .into_iter()
                    .map(|a| (row_key(&a), a))
                    .collect(),
                identity: prefix.agent_identity,
                saw_session_rebirth: prefix.saw_session_rebirth,
                ..FoldDeltaSeed::default()
            },
            carryover.clone(),
            &decode_events(std::slice::from_ref(&registered)),
            epoch(),
        );
        let mut cold_events = prefix_events;
        cold_events.push(registered.clone());
        let cold = fold_delta(
            FoldDeltaSeed::default(),
            carryover.clone(),
            &decode_events(&cold_events),
            epoch(),
        );
        let row = |id: &str| {
            cold.merged
                .iter()
                .find(|a| a.agent_id.as_str() == id)
                .unwrap()
        };
        assert_eq!(row("new-session").kind_ordinal, Some(1));
        assert_eq!(row("continuing").kind_ordinal, Some(2));
        assert_eq!(
            row("ended").kind_ordinal,
            None,
            "ended carryover has no reborn ordinal"
        );
        assert_eq!(row("ended").name.as_deref(), Some("ended-one"));
        assert_eq!(
            warm.merged
                .iter()
                .find(|a| a.agent_id.as_str() == "new-session")
                .unwrap()
                .kind_ordinal,
            row("new-session").kind_ordinal,
            "fold boundaries must not move the live ordinal"
        );
        assert_eq!(
            sorted_value(warm.merged.to_vec()),
            sorted_value(cold.merged.to_vec()),
            "the time of a reader's fold must not change reborn handles"
        );
    }
}

#[test]
fn sticky_rebirth_delta_folds_share_the_reborn_base() {
    let workspace = workspace();
    let mut ended = agent("claude", "ended", AgentStatus::Success, 1_000);
    ended.ended_at = Some(ended.last_seen);
    let carryover = fold_ready(vec![ended]);
    let rebirth = EventEnvelope::session_rebirth(workspace.clone(), "session");
    let mut folded = fold_delta(
        FoldDeltaSeed::default(),
        carryover.clone(),
        &decode_events(&[rebirth]),
        epoch(),
    );
    for id in ["live-one", "live-two"] {
        let event = lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            id,
            lifecycle::LifecycleSignal::Registered,
        );
        let next = fold_delta(
            FoldDeltaSeed {
                agents: folded
                    .raw_agents
                    .into_iter()
                    .map(|a| (row_key(&a), a))
                    .collect(),
                identity: folded.agent_identity,
                saw_session_rebirth: folded.saw_session_rebirth,
                ..FoldDeltaSeed::default()
            },
            carryover.clone(),
            &decode_events(&[event]),
            epoch(),
        );
        assert!(
            Arc::ptr_eq(&folded.merged.base, &next.merged.base),
            "a sticky rebirth must borrow its once-per-parse base"
        );
        folded = next;
    }
}

#[test]
fn first_post_rotation_event_reduces_against_the_carried_agent() {
    let mut carried = agent("claude", "agent-1", AgentStatus::Idle, 1_000);
    carried.launch_id = Some(AgentSessionId::from("launch-1"));
    carried.parent_agent_id = Some(AgentSessionId::from("parent-1"));
    carried.parent_agent_kind = Some(AgentKind::new_unchecked("codex"));
    carried.launch_depth = Some(1);
    carried.name = Some("lucid-atlas".into());
    carried.name_explicit = true;
    carried.pane = Some(pane("%7", "claude", "/repo"));
    carried.transcript_path = Some("/tmp/transcript.jsonl".into());
    carried.worktree_path = Some("/repo".into());
    carried.worktree_branch = Some("main".into());
    carried.role = Some("coder".into());
    carried.team = Some("forge".into());
    carried.channel = Some("event-log".into());
    carried.profile = Some("claude-coder".into());
    carried.model = Some("opus".into());
    carried.effort = Some("high".into());
    carried.record = Some(Box::new(
        serde_json::from_value(serde_json::json!({
            "model": "opus", "effort": "high", "agent": null, "auto_compact": 372_000
        }))
        .unwrap(),
    ));
    carried.usage.context_window = Some(200_000);
    carried.last_compact_command_tokens = Some(180_000);
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/x"));
    let turn_started = lifecycle_at(
        &workspace,
        "claude",
        "UserPromptSubmit",
        "agent-1",
        lifecycle::LifecycleSignal::TurnStarted { turn_id: None },
    );

    let merged = agent_rollup_with_carryover(&[turn_started], vec![carried.clone()]);

    assert_eq!(merged.len(), 1);
    let agent = &merged[0];
    assert_eq!(agent.status, AgentStatus::Running);
    assert_eq!(agent.launch_id, carried.launch_id);
    assert_eq!(agent.parent_agent_id, carried.parent_agent_id);
    assert_eq!(agent.parent_agent_kind, carried.parent_agent_kind);
    assert_eq!(agent.launch_depth, carried.launch_depth);
    assert_eq!(agent.name, carried.name);
    assert_eq!(agent.name_explicit, carried.name_explicit);
    assert_eq!(agent.pane, carried.pane);
    assert_eq!(agent.transcript_path, carried.transcript_path);
    assert_eq!(agent.worktree_path, carried.worktree_path);
    assert_eq!(agent.worktree_branch, carried.worktree_branch);
    assert_eq!(agent.role, carried.role);
    assert_eq!(agent.team, carried.team);
    assert_eq!(agent.channel, carried.channel);
    assert_eq!(agent.profile, carried.profile);
    assert_eq!(agent.model, carried.model);
    assert_eq!(agent.effort, carried.effort);
    assert_eq!(agent.record, carried.record);
    assert_eq!(
        serde_json::to_value(crate::store::snapshot::AgentCard::from_agent(
            agent,
            epoch()
        ))
        .unwrap()["auto_compact"],
        372_000
    );
    assert_eq!(agent.usage.context_window, carried.usage.context_window);
    assert_eq!(
        agent.last_compact_command_tokens,
        carried.last_compact_command_tokens
    );
}

#[test]
fn launch_and_attach_first_events_reduce_against_the_carried_agent() {
    let carried = {
        let mut agent = agent("claude", "agent-1", AgentStatus::Idle, 1_000);
        agent.launch_id = Some(AgentSessionId::from("launch-1"));
        agent.parent_agent_id = Some(AgentSessionId::from("parent-1"));
        agent.parent_agent_kind = Some(AgentKind::new_unchecked("codex"));
        agent.launch_depth = Some(1);
        agent
    };
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/x"));
    let kind = AgentKind::new_unchecked("claude");
    let launch = EventEnvelope::agent_launched(
        workspace.clone(),
        "session",
        &kind,
        AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: carried.agent_id.clone(),
            launch_id: None,
            agent_name: "lucid-atlas".to_owned(),
            agent_name_explicit: false,
            launch: LaunchParams {
                record: Some(Box::new(
                    serde_json::from_value(serde_json::json!({
                        "model": null, "effort": null, "agent": null, "auto_compact": 200_000
                    }))
                    .unwrap(),
                )),
                ..Default::default()
            },
            state: AgentLaunchState::Bound,
            run_id: None,
            pane_id: None,
            runtime_owner: None,
            worktree_path: None,
            worktree_branch: None,
            prompt: None,
            description: None,
        },
    );
    let launched =
        agent_rollup_with_carryover(std::slice::from_ref(&launch), vec![carried.clone()]);
    assert_eq!(launched[0].launch_id, carried.launch_id);
    assert_eq!(launched[0].parent_agent_id, carried.parent_agent_id);
    assert_eq!(launched[0].parent_agent_kind, carried.parent_agent_kind);
    assert_eq!(launched[0].launch_depth, carried.launch_depth);

    let pane_id = PaneId::parse("tmux:%9").expect("pane id");
    let owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, "agent-1", 42, None);
    let attach = EventEnvelope::agent_attached(
        workspace,
        "session",
        &kind,
        AgentAttachPayload {
            epoch: None,
            login: None,
            record: Some(
                serde_json::from_value(serde_json::json!({
                    "model": null, "effort": null, "agent": null, "auto_compact": 372_000
                }))
                .unwrap(),
            ),
            tier: None,
            middleware: None,
            labels: Default::default(),
            mode: None,
            effective_isolation: None,
            agent_id: carried.agent_id.clone(),
            isolation: None,
            launch_id: None,
            pane_id: pane_id.clone(),
            pane_pid: Some(42),
            runtime_owner: owner.clone(),
        },
    );
    let attached = agent_rollup_with_carryover(&[attach], launched.clone());
    assert_eq!(attached[0].launch_id, carried.launch_id);
    assert_eq!(attached[0].parent_agent_id, carried.parent_agent_id);
    assert_eq!(attached[0].parent_agent_kind, carried.parent_agent_kind);
    assert_eq!(attached[0].launch_depth, carried.launch_depth);
    assert_eq!(
        attached[0].pane.as_ref().map(|pane| &pane.pane_id),
        Some(&pane_id)
    );
    assert_eq!(attached[0].runtime_owner.as_ref(), Some(&owner));

    let mut relaunch = launch;
    relaunch.timestamp = attached[0].last_seen + std::time::Duration::from_secs(1);
    let mut payload: AgentLaunchPayload = serde_json::from_str(relaunch.params.get()).unwrap();
    payload.launch.record = Some(Box::default());
    relaunch.params = serde_json::value::to_raw_value(&payload).unwrap();
    let cleared = agent_rollup_with_carryover(std::slice::from_ref(&relaunch), attached.clone());
    let actual = [&launched, &attached, &cleared].map(|agents| {
        serde_json::to_value(crate::store::snapshot::AgentCard::from_agent(
            &agents[0],
            epoch(),
        ))
        .unwrap()["auto_compact"]
            .as_u64()
    });
    assert_eq!(actual, [Some(200_000), Some(372_000), None]);

    let mut carried_session = carried;
    carried_session.launch_bound = true;
    carried_session.epoch = 1;
    let mut session_launch = relaunch;
    let mut session_payload: AgentLaunchPayload =
        serde_json::from_str(session_launch.params.get()).unwrap();
    session_payload.agent_id = carried_session.agent_id.clone();
    session_payload.launch_id = carried_session.launch_id.clone();
    session_payload.launch.epoch = Some(1);
    session_payload.launch.record = Some(Box::new(
        serde_json::from_value(serde_json::json!({
            "model": null, "effort": null, "agent": null, "auto_compact": 200_000
        }))
        .unwrap(),
    ));
    session_launch.params = serde_json::value::to_raw_value(&session_payload).unwrap();
    let ignored =
        agent_rollup_with_carryover(&[session_launch.clone()], vec![carried_session.clone()]);
    assert_eq!(ignored[0].record, carried_session.record);

    session_payload.launch.epoch = Some(2);
    session_launch.params = serde_json::value::to_raw_value(&session_payload).unwrap();
    let raised = agent_rollup_with_carryover(&[session_launch], vec![carried_session]);
    assert_eq!(raised[0].epoch, 2);
    assert_eq!(raised[0].record, session_payload.launch.record);
}

#[test]
fn sticky_rebirth_unstamps_carryover_before_a_later_delta_hydrates_it() {
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/x"));
    let mut carried = agent("claude", "agent-1", AgentStatus::Idle, 1_000);
    carried.pane = Some(pane("%7", "claude", "/repo"));
    carried.kind_ordinal = Some(7);
    let carryover = fold_ready(vec![carried]);

    let rebirth_events = vec![EventEnvelope::session_rebirth(workspace.clone(), "session")];
    let rebirth_events = decode_events(&rebirth_events);
    let prefix = fold_delta(
        FoldDeltaSeed::default(),
        carryover.clone(),
        &rebirth_events,
        epoch(),
    );
    assert!(prefix.saw_session_rebirth);

    let turn_started = lifecycle_at(
        &workspace,
        "claude",
        "UserPromptSubmit",
        "agent-1",
        lifecycle::LifecycleSignal::TurnStarted { turn_id: None },
    );
    let delta_events = decode_events(std::slice::from_ref(&turn_started));
    let warm = fold_delta(
        FoldDeltaSeed {
            agents: prefix
                .raw_agents
                .into_iter()
                .map(|agent| (row_key(&agent), agent))
                .collect(),
            identity: prefix.agent_identity,
            saw_session_rebirth: prefix.saw_session_rebirth,
            ..FoldDeltaSeed::default()
        },
        carryover.clone(),
        &delta_events,
        epoch(),
    );

    let cold_events = vec![
        EventEnvelope::session_rebirth(workspace, "session"),
        turn_started,
    ];
    let cold_events = decode_events(&cold_events);
    let cold = fold_delta(FoldDeltaSeed::default(), carryover, &cold_events, epoch());
    assert_eq!(
        sorted_value(warm.merged.to_vec()),
        sorted_value(cold.merged.to_vec())
    );
    assert!(
        warm.merged.to_vec()[0].pane.is_none(),
        "an earlier rebirth must retire the carried pane before hydration"
    );
}

#[test]
fn carryover_session_end_stamps_and_preserves_resumable_identity() {
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/x"));
    let mut carried = agent("claude", "agent-1", AgentStatus::Idle, 1_000);
    carried.name = Some("lucid-atlas".to_owned());
    carried.name_explicit = true;
    carried.kind_ordinal = Some(7);
    carried.worktree_path = Some("/repo/forge".to_owned());
    carried.worktree_branch = Some("feature/forge".to_owned());
    carried.role = Some("planner".to_owned());
    carried.team = Some("forge".to_owned());
    carried.launch_group = Some("launch_forge".to_owned());
    carried.launch_ordinal = Some(0);
    carried.channel = Some("forge".to_owned());
    carried.profile = Some("claude-planner".to_owned());
    carried.transcript_path = Some("/provider/agent-1.jsonl".to_owned());
    let ended = lifecycle_at(
        &workspace,
        "claude",
        "SessionEnd",
        "agent-1",
        lifecycle::LifecycleSignal::Ended,
    );

    let ended_at = ended.timestamp;
    let merged = agent_rollup_with_carryover(&[ended], vec![carried.clone()]);

    assert_eq!(merged.len(), 1);
    let retained = &merged[0];
    assert_eq!(retained.ended_at, Some(ended_at));
    assert_eq!(retained.last_seen, ended_at);
    assert_eq!(retained.name, carried.name);
    assert_eq!(retained.name_explicit, carried.name_explicit);
    assert_eq!(retained.kind_ordinal, carried.kind_ordinal);
    assert_eq!(retained.worktree_path, carried.worktree_path);
    assert_eq!(retained.worktree_branch, carried.worktree_branch);
    assert_eq!(retained.role, carried.role);
    assert_eq!(retained.team, carried.team);
    assert_eq!(retained.launch_group, carried.launch_group);
    assert_eq!(retained.launch_ordinal, carried.launch_ordinal);
    assert_eq!(retained.channel, carried.channel);
    assert_eq!(retained.profile, carried.profile);
    assert_eq!(retained.transcript_path, carried.transcript_path);
}

#[test]
fn legacy_lost_markers_replay_as_state_noops() {
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/x"));
    let registered = lifecycle_at(
        &workspace,
        "claude",
        "SessionStart",
        "agent-1",
        lifecycle::LifecycleSignal::Registered,
    );
    let lost = lifecycle_at(
        &workspace,
        "claude",
        "rimz.agent-lost",
        "agent-1",
        lifecycle::LifecycleSignal::Lost,
    );

    let merged = agent_rollup_with_carryover(&[registered, lost], Vec::new());

    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].agent_id.as_str(), "agent-1");
    assert!(
        agent_rollup_with_carryover(
            &[lifecycle_at(
                &workspace,
                "claude",
                "rimz.agent-lost",
                "unknown",
                lifecycle::LifecycleSignal::Lost,
            )],
            Vec::new(),
        )
        .is_empty(),
        "lost-only legacy markers stay parseable without creating agent rows"
    );
}

#[test]
fn legacy_carryover_agents_get_card_identity() {
    let mut carried = agent("claude", "agent-1", AgentStatus::Idle, 1_000);
    carried.name = None;
    carried.kind_ordinal = None;

    let merged = agent_rollup_with_carryover(&[], vec![carried]);

    assert_eq!(merged.len(), 1);
    assert!(merged[0].name.is_some());
    assert_eq!(merged[0].kind_ordinal, Some(1));
}

#[test]
fn rebirth_after_rotation_reassigns_carryover_ordinals_without_colliding_with_live_agents() {
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/x"));
    let mut carried = agent("claude", "old-session", AgentStatus::Idle, 1_000);
    carried.name = Some("lucid-atlas".to_owned());
    carried.kind_ordinal = Some(1);
    let events = vec![
        EventEnvelope::session_rebirth(workspace.clone(), "session"),
        lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            "new-session",
            lifecycle::LifecycleSignal::Registered,
        ),
    ];

    let merged = agent_rollup_with_carryover(&events, vec![carried]);
    let old = merged
        .iter()
        .find(|agent| agent.agent_id.as_str() == "old-session")
        .expect("carryover agent survives audit rollup");
    let new = merged
        .iter()
        .find(|agent| agent.agent_id.as_str() == "new-session")
        .expect("new live agent");

    assert_eq!(new.kind_ordinal, Some(1));
    assert_eq!(old.kind_ordinal, Some(2));
}

#[test]
fn carryover_round_trips_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agents.carryover.json");
    assert_eq!(
        read_carryover(&path).unwrap(),
        EventCarryover::default(),
        "missing file yields empty carryover"
    );

    let carryover = EventCarryover {
        agents: vec![{
            let mut agent = agent("claude", "agent-1", AgentStatus::Success, 3_000);
            agent.worktree_branch = Some("main".into());
            agent
        }],
        agent_identity: AgentIdentityState::default(),
        resume_outcomes: Vec::new(),
    };
    write_carryover(&path, &carryover).unwrap();
    let loaded = read_carryover(&path).unwrap();
    assert_eq!(loaded, carryover);
}

#[test]
fn an_event_owner_replaces_the_prior_owners_chain_whole() {
    use crate::agents::AgentLifecycleObservation;

    let workspace = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let event = |owner: Option<RuntimeOwner>, agent_pid: Option<u32>| {
        let mut observation = AgentLifecycleObservation::new(
            Some("agent-1".into()),
            lifecycle::LifecycleSignal::TurnStarted { turn_id: None },
        );
        observation.runtime_owner = owner;
        observation.agent_pid = agent_pid;
        EventEnvelope::agent_lifecycle(
            workspace.clone(),
            "session",
            "claude",
            "UserPromptSubmit",
            &observation,
        )
    };
    let chained = |pid, ancestors| RuntimeOwner {
        ancestors,
        ..RuntimeOwner::new(RuntimeOwnerKind::Agent, "agent-1", pid, None)
    };
    let first =
        agent_rollup_with_carryover(&[event(Some(chained(42, vec![41, 40])), None)], vec![]);
    assert_eq!(first[0].runtime_owner, Some(chained(42, vec![41, 40])));

    let moved =
        agent_rollup_with_carryover(&[event(Some(chained(43, vec![39])), None)], first.clone());
    assert_eq!(moved[0].runtime_owner, Some(chained(43, vec![39])));

    let unknown =
        agent_rollup_with_carryover(&[event(Some(chained(42, vec![])), None)], first.clone());
    assert_eq!(
        unknown[0].runtime_owner,
        Some(chained(42, vec![])),
        "an owner with no chain carries none from the prior owner"
    );

    let legacy = agent_rollup_with_carryover(&[event(None, Some(44))], first);
    assert_eq!(
        legacy[0].runtime_owner,
        Some(chained(44, vec![])),
        "a legacy pid synthesizes an owner with no chain"
    );
}
