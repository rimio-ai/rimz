use super::*;
use crate::agents::{AgentLifecycleObservation, LifecycleSignal};
use crate::pane::{RuntimeOwner, RuntimeOwnerKind};

#[test]
fn lifecycle_keeps_prior_tokens_when_transcript_tail_outruns_usage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let usage = json!({
        "type": "assistant",
        "message": { "usage": { "input_tokens": 100_000, "output_tokens": 500 } },
    });
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    let payload = json!({ "session_id": "sess-1", "transcript_path": path });
    std::fs::write(&path, format!("{usage}\n")).unwrap();
    let first = adapter
        .decode_hook("Stop", &payload, &std::collections::BTreeMap::new())
        .unwrap();
    let first = EventEnvelope::agent_lifecycle(
        workspace(),
        "session",
        "claude",
        "Stop",
        first.lifecycle().unwrap(),
    );
    let prior = reduce_agent_states(std::slice::from_ref(&first));
    let prior_fill = prior[0].context_fill().unwrap();
    assert_eq!(prior_fill.tokens(), Some(100_000));
    assert_eq!(prior_fill.display_percent(), Some(50));

    let tool = json!({ "type": "user", "message": { "content": "x".repeat(1024) } });
    std::fs::write(
        &path,
        format!("{usage}\n{}", format!("{tool}\n").repeat(70)),
    )
    .unwrap();
    let next = adapter
        .decode_hook("Stop", &payload, &std::collections::BTreeMap::new())
        .unwrap();
    let next = EventEnvelope::agent_lifecycle(
        workspace(),
        "session",
        "claude",
        "Stop",
        next.lifecycle().unwrap(),
    );
    let agents = reduce_agent_states(&[first, next]);
    let next_fill = agents[0].context_fill().unwrap();
    assert_eq!(next_fill.tokens(), Some(100_000));
    assert_eq!(next_fill.display_percent(), prior_fill.display_percent());
}

#[test]
fn worktree_branches_accumulate_and_scalar_follows_latest() {
    let mut launch = launch_event("codex", launch_payload("sess-1", "lucid-atlas"));
    launch.timestamp = epoch();
    let mut events = vec![launch];
    for (offset, branch) in [(1, Some("feat/x")), (2, Some("main")), (3, None)] {
        events.push(raw_lifecycle_at(
            "codex",
            offset,
            json!({
                "agent_id": "sess-1",
                "event_name": "UserPromptSubmit",
                "signal": {"signal": "turn_started"},
                "worktree_path": "/tmp/x",
                "worktree_branch": branch,
            }),
        ));
        let agents = reduce_agent_states(&events);
        assert_eq!(
            agents[0].worktree_branches,
            BTreeSet::from(["main".to_owned(), "feat/x".to_owned()])
        );
        assert_eq!(
            agents[0].worktree_branch.as_deref(),
            Some(if offset == 1 { "feat/x" } else { "main" })
        );
        assert_eq!(agents[0].worktree_path.as_deref(), Some("/tmp/x"));
    }
    events.push(raw_lifecycle_at(
        "codex",
        4,
        json!({
            "agent_id": "sess-1",
            "event_name": "UserPromptSubmit",
            "signal": {"signal": "turn_started"},
            "worktree_branch": "legacy",
        }),
    ));
    let agents = reduce_agent_states(&events);
    assert_eq!(agents[0].worktree_branch.as_deref(), Some("legacy"));
    assert!(agents[0].worktree_branches.contains("legacy"));
}

#[test]
fn projected_lifecycle_events_preserve_schema_owned_lifetime_fields() {
    let mut identity = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::Registered,
    );
    identity.transcript_path = Some("/tmp/transcript.jsonl".to_owned());
    identity.worktree_path = Some("/repo/main".to_owned());
    identity.worktree_branch = Some("main".to_owned());
    identity.launch = LaunchParams {
        role: Some("coder".to_owned()),
        team: Some("forge".to_owned()),
        lane: Some(
            crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
                .named("store".parse().unwrap()),
        ),
        profile: Some("codex-coder".to_owned()),
        labels: ["heavy", "acct:work"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ..LaunchParams::default()
    };
    let start =
        EventEnvelope::agent_lifecycle(workspace(), "session", "codex", "SessionStart", &identity);

    let mut progress = identity;
    progress.signal = LifecycleSignal::TurnStarted { turn_id: None };
    let progress = crate::store::event::observation_for_event(&progress);
    let progress = EventEnvelope::agent_lifecycle(
        workspace(),
        "session",
        "codex",
        "UserPromptSubmit",
        &progress,
    );

    let agents = reduce_agent_states(&[start, progress]);
    let agent = agents.first().expect("lifecycle events produce agent");
    assert_eq!(
        agent.transcript_path.as_deref(),
        Some("/tmp/transcript.jsonl")
    );
    assert_eq!(agent.worktree_path.as_deref(), Some("/repo/main"));
    assert_eq!(agent.worktree_branch.as_deref(), Some("main"));
    assert_eq!(agent.role.as_deref(), Some("coder"));
    assert_eq!(agent.team.as_deref(), Some("forge"));
    assert_eq!(agent.channel.as_deref(), Some("store"));
    assert_eq!(agent.profile.as_deref(), Some("codex-coder"));
    assert_eq!(
        agent.labels,
        ["acct:work", "heavy"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
}

#[test]
fn lifecycle_carries_stable_fields_forward_when_event_omits_them() {
    let launch = EventEnvelope::agent_launched(
        workspace(),
        "session",
        &AgentKind::new_unchecked("codex"),
        AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: "sess-1".into(),
            launch_id: None,
            agent_name: "lucid-atlas".to_owned(),
            agent_name_explicit: false,
            launch: LaunchParams {
                profile: Some("codex-coder".to_owned()),
                mode: Some(crate::agents::PermissionMode::Yolo),
                isolation: Some(crate::config::Isolation::Scoped),

                role: Some("coder".to_owned()),

                model: None,

                effort: None,

                budget: None,

                team: Some("forge".to_owned()),

                launch_group: None,

                launch_ordinal: None,

                channel: None,

                lane: Some(crate::ids::Lane::own(
                    crate::ids::LaneHome::Worktree,
                    "/tmp/x",
                )),

                kind_ordinal: None,
                ..LaunchParams::default()
            },
            state: AgentLaunchState::Starting,
            run_id: None,
            pane_id: None,
            runtime_owner: None,
            worktree_path: Some("/tmp/x".to_owned()),
            worktree_branch: Some("main".to_owned()),
            prompt: None,
            description: None,
        },
    );
    // SessionStart establishes the capability and progress lines.
    let start = raw_lifecycle(
        "codex",
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "sess-1",
            "signal": { "signal": "registered" },
            "model": "GPT-5.5",
            "effort": "high",
            "context_window": 258_400,
            "total_tokens": 12_400,
            "cache_read_input_tokens": 9_000,
            "fresh_input_tokens": 1_200,
            "output_tokens": 800,
            "worktree_branch": "main",
        }),
    );
    // A prompt-submit moves the agent to running but reports no model.
    let prompt = raw_lifecycle(
        "codex",
        serde_json::json!({
            "event_name": "UserPromptSubmit",
            "agent_id": "sess-1",
            "signal": { "signal": "turn_started" },
            "task": "fix auth flow",
            "worktree_path": "/tmp/hook-subprocess-cwd",
            "worktree_branch": "wrong-branch",
        }),
    );

    let agents = reduce_agent_states(&[launch, start, prompt]);
    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert_eq!(agent.status, AgentStatus::Running);
    assert_eq!(agent.task.as_deref(), Some("fix auth flow"));
    // Capability survives the prompt.
    assert_eq!(agent.model.as_deref(), Some("GPT-5.5"));
    assert_eq!(agent.effort.as_deref(), Some("high"));
    assert_eq!(agent.usage.context_window, Some(258_400));
    // The gauge percentage is derived from the carried window and used split
    // (cache_read + fresh_input = 10_200 of 258_400 ≈ 3%), so it stays
    // consistent with the window label across an event that omits it.
    assert_eq!(
        agent.context_fill().and_then(|fill| fill.display_percent()),
        Some(3)
    );
    let call = agent.usage.reading_call().unwrap();
    assert_eq!(call.raw_cache_read(), Some(9_000));
    assert_eq!(call.raw_fresh_input(), Some(1_200));
    assert_eq!(call.raw_output(), Some(800));
    assert_eq!(agent.profile.as_deref(), Some("codex-coder"));
    assert_eq!(agent.mode, Some(crate::agents::PermissionMode::Yolo));
    assert_eq!(agent.isolation, Some(crate::config::Isolation::Scoped));
    assert_eq!(agent.role.as_deref(), Some("coder"));
    assert_eq!(agent.team.as_deref(), Some("forge"));
    assert_eq!(agent.worktree_path.as_deref(), Some("/tmp/x"));
    assert_eq!(agent.worktree_branch.as_deref(), Some("main"));
    assert_eq!(agent.worktree_branches, BTreeSet::from(["main".to_owned()]));
    assert_eq!(
        agent.lane,
        Some(crate::ids::Lane::own(
            crate::ids::LaneHome::Worktree,
            "/tmp/x"
        ))
    );
}

#[test]
fn lifecycle_progress_event_may_omit_carry_forward_constants() {
    let start = raw_lifecycle_at(
        "claude",
        1,
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
            "transcript_path": "/tmp/transcript.jsonl",
            "worktree_path": "/repo/main",
            "worktree_branch": "main",
            "pane_id": "tmux:%7",
        }),
    );
    let full_progress = raw_lifecycle_at(
        "claude",
        2,
        serde_json::json!({
            "event_name": "PostToolUse",
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "tool_used", "mutates": true, "edits": false },
            "transcript_path": "/tmp/transcript.jsonl",
            "worktree_path": "/repo/main",
            "worktree_branch": "main",
            "pane_id": "tmux:%7",
        }),
    );
    let trimmed_progress = raw_lifecycle_at(
        "claude",
        2,
        serde_json::json!({
            "event_name": "PostToolUse",
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "tool_used", "mutates": true, "edits": false },
        }),
    );

    assert_eq!(
        reduce_agent_states(&[start.clone(), full_progress]),
        reduce_agent_states(&[start, trimmed_progress])
    );
}

#[test]
fn lifecycle_without_runtime_owner_reconstructs_it_from_agent_process_identity() {
    let event = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
            "agent_pid": 4242,
            "agent_process_start": "12345",
        }),
    );

    let agents = reduce_agent_states(&[event]);
    assert_eq!(agents.len(), 1);
    assert_eq!(
        agents[0].runtime_owner,
        Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "sess-1",
            4242,
            Some("12345".to_owned()),
        ))
    );
}

#[test]
fn old_shape_lifecycle_with_nulls_and_runtime_owner_still_folds() {
    let old_shape = raw_lifecycle_at(
        "claude",
        1,
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "role": null,
            "team": null,
            "profile": null,
            "kind_ordinal": null,
            "signal": { "signal": "registered" },
            "agent_pid": 4242,
            "agent_process_start": "12345",
            "runtime_owner": {
                "kind": "agent",
                "subject_id": "sess-1",
                "pid": 4242,
                "process_start": "12345",
            },
            "worktree_path": null,
            "worktree_branch": null,
            "task": null,
            "prompt": null,
            "transcript_path": null,
            "model": null,
            "effort": null,
            "context_pct": null,
            "context_window": null,
            "total_tokens": null,
            "cache_read_input_tokens": null,
            "cache_write_input_tokens": null,
            "fresh_input_tokens": null,
            "output_tokens": null,
            "pane_id": null,
            "parent_agent_id": null,
        }),
    );
    let compact_shape = raw_lifecycle_at(
        "claude",
        1,
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "sess-1",
            "agent_name": "lucid-atlas",
            "signal": { "signal": "registered" },
            "agent_pid": 4242,
            "agent_process_start": "12345",
        }),
    );

    assert_eq!(
        reduce_agent_states(&[old_shape]),
        reduce_agent_states(&[compact_shape])
    );
}

#[test]
fn context_gauge_tracks_the_carried_window_across_a_marker_drop() {
    // The exact drift bug: an early hook detects the 1M window from the `[1m]`
    // marker, a later hook drops the marker and carries only token totals. The
    // percentage must track the carried 1M window (164k of 1M ≈ 16%), never
    // recompute against a 200k default and read 82%.
    let start = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "sess-1",
            "signal": { "signal": "registered" },
            "model": "claude-opus-4-8[1m]",
            "context_window": 1_000_000,
            "total_tokens": 5_000,
        }),
    );
    let stop = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "Stop",
            "agent_id": "sess-1",
            "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false },
            "model": "claude-opus-4-8",
            "total_tokens": 164_270,
        }),
    );

    let agents = reduce_agent_states(&[start, stop]);
    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert_eq!(agent.usage.context_window, Some(1_000_000));
    assert_eq!(
        agent.context_fill().and_then(|fill| fill.display_percent()),
        Some(16)
    );
    assert_eq!(agent.usage.reading_tokens(), Some(164_270));
}

#[test]
fn context_gauge_derives_from_the_descriptor_default_when_no_window_reported() {
    // A bare-model Claude session that never sees the `[1m]` marker reports no
    // window; the gauge derives against the 200k definition default (100k of
    // 200k = 50%) so the bar still reads a percentage.
    let stop = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "Stop",
            "agent_id": "sess-1",
            "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false },
            "model": "claude-opus-4-8",
            "total_tokens": 100_000,
        }),
    );

    let agents = reduce_agent_states(&[stop]);
    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert_eq!(agent.usage.context_window, None);
    assert_eq!(
        agent.context_fill().and_then(|fill| fill.display_percent()),
        Some(50)
    );
}

#[test]
fn model_label_holds_canonical_across_suffix_drop() {
    // The live flip: SessionStart reports the suffixed id, the prompt omits
    // model entirely, and the first Stop falls back to the transcript's
    // bare id. Canonicalizing at reduce time keeps the label stable so the
    // `[1m]` tag never appears and then vanishes.
    let start = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "SessionStart",
            "agent_id": "sess-1",
            "signal": { "signal": "registered" },
            "model": "claude-opus-4-8[1m]",
        }),
    );
    let prompt = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "UserPromptSubmit",
            "agent_id": "sess-1",
            "signal": { "signal": "turn_started" },
        }),
    );
    let stop = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "Stop",
            "agent_id": "sess-1",
            "signal": { "signal": "turn_ended", "errored": false, "parked_on_background": false },
            "model": "claude-opus-4-8",
        }),
    );

    let agents = reduce_agent_states(&[start, prompt, stop]);
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].model.as_deref(), Some("claude-opus-4-8"));
}

#[test]
fn session_less_lifecycle_events_are_quarantined_not_merged() {
    // Identity is required: an event without an agent_id folds to nothing
    // rather than collapsing distinct session-less instances into one row.
    let event = raw_lifecycle(
        "claude",
        serde_json::json!({
            "event_name": "SessionStart",
            "signal": { "signal": "registered" },
        }),
    );
    assert!(
        reduce_agent_states(&[event]).is_empty(),
        "a session-less event produces no rollup entry"
    );
}

#[test]
fn report_to_survives_lifecycle_events_and_compaction_successor() {
    use crate::agents::{LaunchedBy, ReportTo};
    use crate::ids::MuxName;
    use crate::pane::RuntimeOwnerKind;

    let pane = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let owner = crate::store::runtime::process_owner(RuntimeOwnerKind::Agent, "sess-1", 4242);
    let mut launch = EventEnvelope::agent_launched(
        workspace(),
        "session",
        &AgentKind::new_unchecked("claude"),
        AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: "launch_1".into(),
            launch_id: Some("launch_1".into()),
            agent_name: "peer".to_owned(),
            agent_name_explicit: true,
            launch: LaunchParams {
                launched_by: Some(Box::new(LaunchedBy {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: "boss".into(),
                })),
                report_to: ReportTo::Nobody,
                ..LaunchParams::default()
            },
            state: AgentLaunchState::Bound,
            run_id: None,
            pane_id: Some(pane.clone()),
            runtime_owner: Some(owner.clone()),
            worktree_path: Some("/repo".to_owned()),
            worktree_branch: None,
            prompt: Some("go".to_owned()),
            description: None,
        },
    );
    launch.timestamp = Timestamp::from_second(100).unwrap();

    let mut reg = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::Registered,
    );
    reg.launch_id = Some(AgentSessionId::from("launch_1"));
    reg.pane_id = Some(pane.clone());
    reg.runtime_owner = Some(owner.clone());
    let mut reg_ev =
        EventEnvelope::agent_lifecycle(workspace(), "session", "claude", "SessionStart", &reg);
    reg_ev.timestamp = Timestamp::from_second(101).unwrap();

    // Hot lifecycle turn event strips lifetime fields (including `report_to`) and must keep
    // `Nobody`.
    let mut turn = reg.clone();
    turn.signal = LifecycleSignal::TurnStarted { turn_id: None };
    turn.launch.report_to = ReportTo::Nobody;
    let projected = crate::store::event::observation_for_event(&turn);
    assert_eq!(projected.launch.report_to, ReportTo::Launcher);
    let mut turn_ev = EventEnvelope::agent_lifecycle(
        workspace(),
        "session",
        "claude",
        "UserPromptSubmit",
        &projected,
    );
    turn_ev.timestamp = Timestamp::from_second(102).unwrap();

    // Compaction successor in the same pane under the same runtime owner inherits `report_to`.
    let mut successor = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-2")),
        LifecycleSignal::Registered,
    );
    successor.pane_id = Some(pane);
    successor.runtime_owner = Some(owner);
    let mut succ_ev = EventEnvelope::agent_lifecycle(
        workspace(),
        "session",
        "claude",
        "SessionStart",
        &successor,
    );
    succ_ev.timestamp = Timestamp::from_second(103).unwrap();

    let agents = reduce_agent_states(&[launch, reg_ev, turn_ev, succ_ev]);
    let s1 = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-1")
        .expect("initial session");
    let s2 = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-2")
        .expect("compaction successor");
    assert_eq!(s1.launch_id.as_deref(), Some("launch_1"));
    assert_eq!(s2.launch_id.as_deref(), Some("launch_1"));
    assert_eq!(s1.report_to, ReportTo::Nobody);
    assert_eq!(s2.report_to, ReportTo::Nobody);
}
