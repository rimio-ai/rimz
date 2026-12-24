use super::*;

#[test]
fn rotation_commits_reborn_ordinals_before_the_next_registration() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut continuing = agent("claude", "continuing", AgentStatus::Idle, 1_000);
    continuing.last_seen = recent(1);
    continuing.name = Some("continuing-one".to_owned());
    continuing.kind_ordinal = Some(10);
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![continuing],
            ..EventCarryover::default()
        },
    )
    .unwrap();
    event_log::append(
        &paths.events_log,
        &EventEnvelope::session_rebirth(workspace.clone(), "session"),
    )
    .unwrap();
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            "live-session",
            lifecycle::LifecycleSignal::Registered,
        ),
    )
    .unwrap();
    let (cache, _, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    stage_carryover_for_rotation(&paths, 1).unwrap();
    rotate(&paths);
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            "later-session",
            lifecycle::LifecycleSignal::Registered,
        ),
    )
    .unwrap();
    let agents = RollupCursor::new().fold(&paths).unwrap().agents;
    let ordinal = |id: &str| {
        agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == id)
            .unwrap()
            .kind_ordinal
    };
    assert_eq!(ordinal("continuing"), Some(2));
    assert_eq!(ordinal("live-session"), Some(1));
    assert_eq!(
        ordinal("later-session"),
        Some(3),
        "the next generation must not reuse a committed continuing ordinal"
    );
}

#[test]
fn a_kept_verdict_crosses_rotation_and_reads_through_a_row_without_it() {
    use crate::agents::KeptVerdict;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let append = |event_name: &str, signal| {
        let event = lifecycle_at(&workspace, "claude", event_name, "child", signal);
        event_log::append(&paths.events_log, &event).unwrap();
        event.timestamp
    };
    append("SessionStart", lifecycle::LifecycleSignal::Registered);
    append(
        "UserPromptSubmit",
        lifecycle::LifecycleSignal::TurnStarted { turn_id: None },
    );
    let finished_at = append(
        "Stop",
        lifecycle::LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    append("rimz.agent-ended", lifecycle::LifecycleSignal::Ended);
    append("rimz.agent-resumed", lifecycle::LifecycleSignal::Registered);
    let kept = Some(KeptVerdict {
        status: AgentStatus::Success,
        finished_at: Some(finished_at),
    });
    let folded = || {
        let (_, agents, _) = catch_up_rollup(&paths).unwrap();
        (agents[0].status, agents[0].kept_verdict)
    };
    assert_eq!(folded(), (AgentStatus::Idle, kept));

    rotate(&paths);
    let carried = read_carryover(&paths.agents_carryover).unwrap();
    assert_eq!(carried.agents[0].kept_verdict, kept);
    assert_eq!(folded(), (AgentStatus::Idle, kept));
    append("rimz.agent-ended", lifecycle::LifecycleSignal::Ended);
    assert_eq!(folded(), (AgentStatus::Idle, kept));

    #[derive(serde::Deserialize)]
    struct OldRow {
        agent_id: AgentSessionId,
        status: AgentStatus,
        #[serde(default)]
        finished_at: Option<Timestamp>,
    }
    let mut wire = serde_json::to_value(&carried.agents[0]).unwrap();
    let old: OldRow = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(
        (old.agent_id.as_str(), old.status, old.finished_at),
        ("child", AgentStatus::Idle, None)
    );
    assert!(
        wire.as_object_mut()
            .unwrap()
            .remove("kept_verdict")
            .is_some()
    );
    let mut without = carried.agents[0].clone();
    without.kept_verdict = None;
    assert_eq!(serde_json::to_value(&without).unwrap(), wire);
    assert_eq!(serde_json::from_value::<AgentState>(wire).unwrap(), without);
}

#[test]
fn legacy_ended_carryover_folds_and_stages_only_labels() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut carried = agent("claude", "ended", AgentStatus::Success, 1_000);
    carried.last_seen = recent(1);
    carried.ended_at = Some(carried.last_seen);
    carried.name = Some("lucid-atlas".to_owned());
    carried.kind_ordinal = Some(1);
    carried.first_prompt = Some(format!("first\n {}", "x".repeat(300)));
    carried.prompt = Some("latest\n prompt".to_owned());
    let mut stamp = pane("%7", "claude", "/repo");
    stamp.foreground_cmdline = Some("foreground prompt".to_owned());
    stamp.spawn_command = Some("birth prompt".to_owned());
    carried.pane = Some(stamp);
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![carried],
            ..EventCarryover::default()
        },
    )
    .unwrap();
    let before = read_carryover(&paths.agents_carryover).unwrap();
    let mut expected = before.agents[0].clone();
    expected.first_prompt = Some(format!("first {}", "x".repeat(154)));
    expected.prompt = Some("latest prompt".to_owned());
    let stamp = expected.pane.as_mut().unwrap();
    stamp.foreground_cmdline = None;
    stamp.spawn_command = None;
    let mut cursor = RollupCursor::new();
    let folded = cursor.fold(&paths).unwrap().agents;
    assert_eq!(folded.to_vec(), vec![expected.clone()]);
    assert_eq!(catch_up_rollup(&paths).unwrap().1, vec![expected.clone()]);
    assert_eq!(
        thread_catch_up(&paths).unwrap().agents.to_vec(),
        vec![expected.clone()]
    );
    assert_eq!(
        read_carryover(&paths.agents_carryover).unwrap().agents,
        before.agents
    );
    event_log::append(
        &paths.events_log,
        &EventEnvelope::new(
            workspace.clone(),
            "session",
            "rimz",
            "cli",
            "test.noop",
            serde_json::json!({}),
        ),
    )
    .unwrap();
    cursor.fold(&paths).unwrap();
    stage_carryover_for_rotation(&paths, 1).unwrap();
    assert_eq!(
        read_carryover(&paths.agents_carryover).unwrap().agents,
        vec![expected.clone()]
    );
    rotate(&paths);
    event_log::append(
        &paths.events_log,
        &EventEnvelope::new(
            workspace,
            "session",
            "claude",
            "agent",
            "agent.launch_warnings",
            serde_json::json!({"agent_id": "ended", "warnings": ["new warning"]}),
        ),
    )
    .unwrap();
    cursor.fold(&paths).unwrap();
    stage_carryover_for_rotation(&paths, 1).unwrap();
    let after = read_carryover(&paths.agents_carryover).unwrap();
    expected.launch_warnings = vec!["new warning".to_owned()];
    assert_eq!(after.agents, vec![expected]);
}

#[test]
fn cursor_reloads_across_a_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let lifecycle = |kind: &str, id: &str| {
        lifecycle_at(
            &workspace,
            kind,
            "SessionStart",
            id,
            lifecycle::LifecycleSignal::Registered,
        )
    };
    event_log::append(&paths.events_log, &lifecycle("claude", "a")).unwrap();

    let mut cursor = RollupCursor::new();
    let warm_extent = cursor.fold(&paths).unwrap().extent();
    assert_eq!(warm_extent.generation, 0);

    let (cache, _, _) = catch_up_rollup(&paths).unwrap();
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: cache
                .raw_agents
                .iter()
                .map(|row| row.as_ref().clone())
                .collect(),
            agent_identity: cache.agent_identity.clone(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();
    let rotation = rotate(&paths).rotation;
    assert!(
        rotation.is_rotated(),
        "the test must exercise the production rename-and-recreate rotation"
    );
    event_log::append(&paths.events_log, &lifecycle("codex", "b")).unwrap();
    event_log::append(&paths.events_log, &lifecycle("codex", "c")).unwrap();
    assert!(
        std::fs::metadata(&paths.events_log).unwrap().len() > warm_extent.offset,
        "the regrown log must outgrow the held offset for this test to bite"
    );

    let rollup = cursor.fold(&paths).unwrap();
    let (extent, merged) = (rollup.extent(), rollup.agents);
    std::fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
    let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(extent.generation, 1, "the reloaded base carries the bump");
    assert_eq!(extent.offset, cold_cache.extent.offset);
    assert_eq!(
        sorted_value(merged.to_vec()),
        sorted_value(cold),
        "the post-rotation cursor fold equals the cold fold"
    );
}

#[test]
fn cursor_reloads_on_an_offset_regression() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut frame_ends = Vec::new();
    for id in ["a", "b"] {
        event_log::append(
            &paths.events_log,
            &lifecycle_at(
                &workspace,
                "claude",
                "SessionStart",
                id,
                lifecycle::LifecycleSignal::Registered,
            ),
        )
        .unwrap();
        frame_ends.push(std::fs::metadata(&paths.events_log).unwrap().len());
    }

    let mut cursor = RollupCursor::new();
    let warm_extent = cursor.fold(&paths).unwrap().extent();
    assert_eq!(warm_extent.offset, frame_ends[1]);

    std::fs::OpenOptions::new()
        .write(true)
        .open(&paths.events_log)
        .unwrap()
        .set_len(frame_ends[0])
        .unwrap();

    let rollup = cursor.fold(&paths).unwrap();
    let (extent, merged) = (rollup.extent(), rollup.agents);
    assert_eq!(extent.offset, frame_ends[0]);
    let ids: Vec<&str> = merged.iter().map(|a| a.agent_id.as_str()).collect();
    assert_eq!(
        ids,
        ["a"],
        "the regressed fold reflects only the surviving frames"
    );
}

#[test]
fn cursor_retries_cold_after_warm_fold_error_and_propagates_real_corruption() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let register = |id: &str| {
        lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            id,
            lifecycle::LifecycleSignal::Registered,
        )
    };
    let mut frame_ends = Vec::new();
    for id in ["a", "b"] {
        event_log::append(&paths.events_log, &register(id)).unwrap();
        frame_ends.push(std::fs::metadata(&paths.events_log).unwrap().len());
    }

    let mut cursor = RollupCursor::new();
    let held_offset = cursor.fold(&paths).unwrap().extent().offset;
    assert_eq!(held_offset, frame_ends[1]);

    std::fs::OpenOptions::new()
        .write(true)
        .open(&paths.events_log)
        .unwrap()
        .set_len(frame_ends[0])
        .unwrap();
    event_log::append(&paths.events_log, &register("x-longer-agent-id")).unwrap();
    event_log::append(&paths.events_log, &register("y-longer-agent-id")).unwrap();
    let regrown_len = std::fs::metadata(&paths.events_log).unwrap().len();
    assert!(
        regrown_len > held_offset,
        "regrown log must exceed held offset so the cursor enters the warm fold path"
    );
    assert!(
        event_log::read_from_offset(&paths.events_log, held_offset).is_err(),
        "held offset must land mid-frame so the warm fold fails before the cold retry"
    );

    let healed = cursor
        .fold(&paths)
        .expect("a stale mid-frame warm fold error must heal via cold retry");
    assert_eq!(healed.extent().offset, regrown_len);
    let ids: Vec<&str> = healed.agents.iter().map(|a| a.agent_id.as_str()).collect();
    assert_eq!(ids, ["a", "x-longer-agent-id", "y-longer-agent-id"]);

    event_log::append(&paths.events_log, &register("z1")).unwrap();
    let after_z1 = std::fs::metadata(&paths.events_log).unwrap().len();
    event_log::append(&paths.events_log, &register("z2")).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(&paths.events_log)
        .unwrap();
    file.seek(SeekFrom::Start(regrown_len)).unwrap();
    let hole = usize::try_from(after_z1 - regrown_len - 1).unwrap();
    file.write_all(&vec![0u8; hole]).unwrap();
    drop(file);

    let err = cursor
        .fold(&paths)
        .expect_err("genuine log corruption must still fail after cold retry");
    assert!(
        matches!(err, SnapshotErr::EventLog(_)),
        "expected hard event-log error from cold retry, got {err:?}"
    );
}

#[test]
fn cursor_drops_rows_pruned_from_the_carryover_on_an_unchanged_log() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut carried = agent("claude", "carried", AgentStatus::Idle, 1_000);
    carried.last_seen = recent(1);
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: vec![carried],
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();
    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "codex",
            "SessionStart",
            "live",
            lifecycle::LifecycleSignal::Registered,
        ),
    )
    .unwrap();

    let mut cursor = RollupCursor::new();
    let ids = |rollup: &AgentRollup| {
        let mut ids: Vec<String> = rollup
            .iter()
            .map(|a| a.agent_id.as_str().to_owned())
            .collect();
        ids.sort_unstable();
        ids
    };
    let before = cursor.fold(&paths).unwrap().agents;
    assert_eq!(ids(&before), ["carried", "live"]);

    let log_len = std::fs::metadata(&paths.events_log).unwrap().len();
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents: Vec::new(),
            agent_identity: Default::default(),
            resume_outcomes: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::metadata(&paths.events_log).unwrap().len(),
        log_len,
        "the log must stand still for this test to bite"
    );

    let after = cursor.fold(&paths).unwrap().agents;
    assert_eq!(ids(&after), ["live"], "the pruned carryover row is gone");
}

#[test]
fn post_rotation_rebuild_equals_a_cold_fold_at_the_durable_generation() {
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
            "a",
            lifecycle::LifecycleSignal::Registered,
        ),
    )
    .unwrap();
    let (cache, _, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    assert_eq!(cache.extent.generation, 0);
    assert!(cache.extent.offset > 0);

    rotate(&paths);

    let (fresh, agents, _) = catch_up_rollup(&paths).unwrap();
    std::fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
    let (cold, cold_agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(
        serde_json::to_value(&fresh).unwrap(),
        serde_json::to_value(cold).unwrap()
    );
    assert_eq!(sorted_value(agents.clone()), sorted_value(cold_agents));
    assert_eq!(
        fresh.extent,
        event_log::LogExtent {
            generation: 1,
            offset: 0,
        },
        "the new generation starts with an empty fold at offset zero"
    );
    assert!(fresh.raw_agents.is_empty());
    assert!(
        agents.iter().any(|a| a.agent_id == "a"),
        "the pre-rotation agent survives via the carryover merge"
    );

    event_log::append(
        &paths.events_log,
        &lifecycle_at(
            &workspace,
            "codex",
            "SessionStart",
            "b",
            lifecycle::LifecycleSignal::Registered,
        ),
    )
    .unwrap();
    let (next, agents, _) = catch_up_rollup(&paths).unwrap();
    assert_eq!(next.extent.generation, 1);
    assert!(next.extent.offset > 0);
    let ids: Vec<&str> = {
        let mut ids: Vec<&str> = agents.iter().map(|a| a.agent_id.as_str()).collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(ids, ["a", "b"], "carryover and fresh-log agents merge");
}

#[test]
fn thread_fold_serves_across_a_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let registered = |agent_id: &str| {
        lifecycle_at(
            &workspace,
            "claude",
            "SessionStart",
            agent_id,
            lifecycle::LifecycleSignal::Registered,
        )
    };
    event_log::append(&paths.events_log, &registered("before")).unwrap();
    let held = thread_catch_up(&paths).unwrap();
    super::super::write_rollup_cache(&paths, &held).unwrap();
    drop(held);

    stage_carryover_for_rotation(&paths, 1).unwrap();
    rotate(&paths);
    event_log::append(&paths.events_log, &registered("after")).unwrap();

    let served_rollup = thread_catch_up(&paths).unwrap();
    let cold_rollup = RollupCursor::new().fold(&paths).unwrap();
    assert_eq!(served_rollup.extent(), cold_rollup.extent());
    assert_eq!(
        served_rollup.extent().generation,
        1,
        "the durable generation is read"
    );
    assert_eq!(
        sorted_value(served_rollup.agents.to_vec()),
        sorted_value(cold_rollup.agents.to_vec())
    );
    let ids = served_rollup
        .agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["after", "before"]);
}

fn open_test_store(paths: &StatePaths) -> crate::store::Store {
    let runtime = crate::disk::paths::RuntimePaths::for_state_under(paths, paths.home());
    crate::store::Store::open(paths.clone(), runtime).expect("open store")
}

struct PlacedLifecycle<'a> {
    workspace: &'a WorkspaceId,
    kind: &'a str,
    event_name: &'a str,
    id: &'a str,
    signal: serde_json::Value,
    pane: Option<&'a str>,
    pid: Option<u32>,
    launch: Option<&'a str>,
    agent_name: Option<&'a str>,
    origin: Option<&'a str>,
    secs_ago: u64,
}

impl<'a> PlacedLifecycle<'a> {
    fn new(
        workspace: &'a WorkspaceId,
        kind: &'a str,
        event_name: &'a str,
        id: &'a str,
        signal: serde_json::Value,
        secs_ago: u64,
    ) -> Self {
        Self {
            workspace,
            kind,
            event_name,
            id,
            signal,
            pane: None,
            pid: None,
            launch: None,
            agent_name: None,
            origin: None,
            secs_ago,
        }
    }

    fn pane(mut self, pane: &'a str) -> Self {
        self.pane = Some(pane);
        self
    }

    fn pid(mut self, pid: u32) -> Self {
        self.pid = Some(pid);
        self
    }

    fn placed(mut self, pane: &'a str, pid: u32) -> Self {
        self.pane = Some(pane);
        self.pid = Some(pid);
        self
    }

    fn launch(mut self, launch: Option<&'a str>) -> Self {
        self.launch = launch;
        self
    }

    fn agent_name(mut self, agent_name: Option<&'a str>) -> Self {
        self.agent_name = agent_name;
        self
    }

    fn origin(mut self, origin: &'a str) -> Self {
        self.origin = Some(origin);
        self
    }

    fn build(self) -> EventEnvelope {
        let mut params = serde_json::json!({
            "agent_id": self.id,
            "event_name": self.event_name,
            "signal": self.signal,
        });
        if let Some(pane) = self.pane {
            params["pane_id"] = serde_json::json!(pane);
        }
        if let Some(pid) = self.pid {
            params["runtime_owner"] = serde_json::json!({
                "kind": "agent",
                "subject_id": self.id,
                "pid": pid,
                "process_start": "proc-start",
            });
        }
        if let Some(launch) = self.launch {
            params["launch_id"] = serde_json::json!(launch);
        }
        if let Some(agent_name) = self.agent_name {
            params["agent_name"] = serde_json::json!(agent_name);
        }
        if let Some(origin) = self.origin {
            params["origin"] = serde_json::json!(origin);
        }
        let mut event = EventEnvelope::new(
            self.workspace.clone(),
            "session",
            self.kind,
            "agent-hook",
            "agent.lifecycle",
            params,
        );
        event.timestamp = recent(self.secs_ago);
        event
    }
}

fn placed_launch(
    workspace: &WorkspaceId,
    kind: &str,
    agent_id: &str,
    launch_id: &str,
    agent_name: &str,
    placement: (&str, u32),
    secs_ago: u64,
) -> EventEnvelope {
    let (pane, pid) = placement;
    let lane = crate::ids::Lane::own(crate::ids::LaneHome::Worktree, "/repo/wt-clear")
        .adopt(Some("clear-chan"));
    let mut event = EventEnvelope::agent_launched(
        workspace.clone(),
        "session",
        &AgentKind::new_unchecked(kind),
        AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: agent_id.into(),
            launch_id: Some(launch_id.into()),
            agent_name: agent_name.to_owned(),
            agent_name_explicit: false,
            launch: LaunchParams {
                role: Some("coder".to_owned()),
                team: Some("forge".to_owned()),
                profile: Some("claude-coder".to_owned()),
                lane: Some(lane),
                ..LaunchParams::default()
            },
            state: AgentLaunchState::Bound,
            run_id: None,
            pane_id: Some(PaneId::parse(pane).unwrap()),
            runtime_owner: Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                agent_id,
                pid,
                Some("proc-start".to_owned()),
            )),
            worktree_path: Some("/repo/wt-clear".to_owned()),
            worktree_branch: Some("feat/clear".to_owned()),
            prompt: None,
            description: None,
        },
    );
    event.timestamp = recent(secs_ago);
    event
}

fn tune_smart_compact(
    workspace: &WorkspaceId,
    kind: &str,
    id: &str,
    value: &str,
    secs_ago: u64,
) -> EventEnvelope {
    let mut event = EventEnvelope::new(
        workspace.clone(),
        "session",
        kind,
        "agent",
        "agent.tune",
        serde_json::to_value(crate::store::event::AgentTunePayload {
            agent_id: AgentSessionId::from(id),
            setting: crate::agents::state::TuneSetting::SmartCompact,
            value: Some(value.to_owned()),
            by: None,
        })
        .unwrap(),
    );
    event.timestamp = recent(secs_ago);
    event
}

#[test]
fn hand_started_clear_successor_links_across_rotation_orders_and_reap() {
    let pid = std::process::id();
    let mut results = Vec::new();

    {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        for event in [
            PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                60,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build(),
            PlacedLifecycle::new(
                &workspace,
                "codex",
                "UserPromptSubmit",
                "sess-a",
                serde_json::json!({"signal": "turn_started"}),
                55,
            )
            .placed("tmux:%1", pid)
            .build(),
            PlacedLifecycle::new(
                &workspace,
                "codex",
                "Stop",
                "sess-a",
                serde_json::json!({"signal": "turn_ended", "errored": false, "parked_on_background": false}),
                50,
            )
            .placed("tmux:%1", pid)
            .build(),
        ] {
            event_log::append(&paths.events_log, &event).unwrap();
        }
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let b_start = PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "sess-b",
            serde_json::json!({"signal": "registered"}),
            40,
        )
        .placed("tmux:%1", pid)
        .origin("fresh")
        .build();
        event_log::append(&paths.events_log, &b_start).unwrap();
        let (warm_cache, after_start, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &warm_cache).unwrap();
        let start_b_launch = after_start
            .iter()
            .find(|a| a.agent_id == "sess-b")
            .and_then(|a| a.launch_id.as_ref().map(|id| id.as_str().to_owned()));
        let start_a_launch = after_start
            .iter()
            .find(|a| a.agent_id == "sess-a")
            .and_then(|a| a.launch_id.as_ref().map(|id| id.as_str().to_owned()));
        results.push(("codex_after_start", start_a_launch, start_b_launch));

        let _ = fs::remove_file(paths.cache_dir.join("dead-reap.stamp"));
        let b_turn = PlacedLifecycle::new(
            &workspace,
            "codex",
            "UserPromptSubmit",
            "sess-b",
            serde_json::json!({"signal": "turn_started"}),
            35,
        )
        .placed("tmux:%1", pid)
        .build();
        store.append_event(&b_turn).unwrap();
        let active_events = event_log::read_all(&paths.events_log).unwrap();
        assert!(
            active_events.iter().any(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLifecycle(payload)
                        if payload.observation.agent_id.as_deref() == Some("sess-a")
                            && payload.event_name.as_deref() == Some("ReapedSuperseded")
                )
            }),
            "durable reaper must append ReapedSuperseded for carried sess-a: {active_events:#?}"
        );
        let (_, after_reap, _) = catch_up_rollup(&paths).unwrap();
        let row_a = after_reap.iter().find(|a| a.agent_id == "sess-a").unwrap();
        let row_b = after_reap.iter().find(|a| a.agent_id == "sess-b").unwrap();
        assert!(
            row_a.ended_at.is_some(),
            "durable reaper must supersede carried sess-a: {after_reap:#?}"
        );
        results.push((
            "codex_after_reap",
            row_a.launch_id.as_ref().map(|id| id.as_str().to_owned()),
            row_b.launch_id.as_ref().map(|id| id.as_str().to_owned()),
        ));
    }

    for order in ["end_first", "start_split", "same_delta"] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        for event in [
            PlacedLifecycle::new(
                &workspace,
                "claude",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                60,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build(),
            PlacedLifecycle::new(
                &workspace,
                "claude",
                "UserPromptSubmit",
                "sess-a",
                serde_json::json!({"signal": "turn_started"}),
                55,
            )
            .placed("tmux:%1", pid)
            .build(),
            PlacedLifecycle::new(
                &workspace,
                "claude",
                "Stop",
                "sess-a",
                serde_json::json!({"signal": "turn_ended", "errored": false, "parked_on_background": false}),
                50,
            )
            .placed("tmux:%1", pid)
            .build(),
        ] {
            event_log::append(&paths.events_log, &event).unwrap();
        }
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let end_a = PlacedLifecycle::new(
            &workspace,
            "claude",
            "SessionEnd",
            "sess-a",
            serde_json::json!({"signal": "ended"}),
            40,
        )
        .placed("tmux:%1", pid)
        .build();
        let start_b = PlacedLifecycle::new(
            &workspace,
            "claude",
            "SessionStart",
            "sess-b",
            serde_json::json!({"signal": "registered"}),
            39,
        )
        .placed("tmux:%1", pid)
        .origin("fresh")
        .build();
        match order {
            "end_first" => {
                event_log::append(&paths.events_log, &end_a).unwrap();
                let (cache, _, _) = catch_up_rollup(&paths).unwrap();
                write_rollup_cache(&paths, &cache).unwrap();
                event_log::append(&paths.events_log, &start_b).unwrap();
            }
            "start_split" => {
                event_log::append(&paths.events_log, &start_b).unwrap();
                let (cache, _, _) = catch_up_rollup(&paths).unwrap();
                write_rollup_cache(&paths, &cache).unwrap();
                event_log::append(&paths.events_log, &end_a).unwrap();
            }
            _ => {
                event_log::append(&paths.events_log, &start_b).unwrap();
                event_log::append(&paths.events_log, &end_a).unwrap();
            }
        }
        let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
        if let Some(rollup) = paths.rollup_cache()
            && rollup.exists()
        {
            fs::remove_file(rollup).unwrap();
        }
        let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();
        let warm_a = warm.iter().find(|a| a.agent_id == "sess-a").unwrap();
        let warm_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
        assert!(warm_a.ended_at.is_some(), "{order}: sess-a must be ended");
        assert_eq!(
            sorted_value(warm.clone()),
            sorted_value(cold),
            "{order}: warm and cold rows must agree"
        );
        assert_eq!(
            warm_cache.agent_identity, cold_cache.agent_identity,
            "{order}: warm and cold agent_identity must agree"
        );
        results.push((
            order,
            warm_a.launch_id.as_ref().map(|id| id.as_str().to_owned()),
            warm_b.launch_id.as_ref().map(|id| id.as_str().to_owned()),
        ));
    }

    assert_eq!(
        results,
        vec![
            ("codex_after_start", None, Some("sess-a".to_owned())),
            ("codex_after_reap", None, Some("sess-a".to_owned())),
            ("end_first", None, Some("sess-a".to_owned())),
            ("start_split", None, Some("sess-a".to_owned())),
            ("same_delta", None, Some("sess-a".to_owned())),
        ]
    );
}

#[test]
fn launched_clear_successor_links_across_rotation_and_keeps_identity_and_name() {
    let pid = std::process::id();
    let mut summary = Vec::new();

    for (label, kind, stamped, send_end_split) in [
        ("codex_stamped", "codex", true, false),
        ("codex_unstamped", "codex", false, false),
        ("claude_stamped_split_end", "claude", true, true),
        ("claude_unstamped_split_end", "claude", false, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        for event in [
            placed_launch(
                &workspace,
                kind,
                "launch_c",
                "launch_c",
                "coder",
                ("tmux:%1", pid),
                70,
            ),
            PlacedLifecycle::new(
                &workspace,
                kind,
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                65,
            )
            .placed("tmux:%1", pid)
            .launch(Some("launch_c"))
            .agent_name(Some("coder"))
            .origin("fresh")
            .build(),
            tune_smart_compact(&workspace, kind, "sess-a", "180k", 60),
            PlacedLifecycle::new(
                &workspace,
                kind,
                "UserPromptSubmit",
                "sess-a",
                serde_json::json!({"signal": "turn_started"}),
                55,
            )
            .placed("tmux:%1", pid)
            .launch(Some("launch_c"))
            .build(),
            PlacedLifecycle::new(
                &workspace,
                kind,
                "Stop",
                "sess-a",
                serde_json::json!({"signal": "turn_ended", "errored": false, "parked_on_background": false}),
                50,
            )
            .placed("tmux:%1", pid)
            .launch(Some("launch_c"))
            .build(),
        ] {
            event_log::append(&paths.events_log, &event).unwrap();
        }
        let (cache, before, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        let before_a = before
            .iter()
            .find(|a| a.agent_id == "sess-a")
            .unwrap()
            .clone();
        assert_eq!(before_a.name.as_deref(), Some("coder"), "{label}");
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let start_b = PlacedLifecycle::new(
            &workspace,
            kind,
            "SessionStart",
            "sess-b",
            serde_json::json!({"signal": "registered"}),
            40,
        )
        .placed("tmux:%1", pid)
        .launch(stamped.then_some("launch_c"))
        .agent_name(stamped.then_some("coder"))
        .origin("fresh")
        .build();
        event_log::append(&paths.events_log, &start_b).unwrap();
        let (warm_cache, after_start, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &warm_cache).unwrap();
        if send_end_split {
            let end_a = PlacedLifecycle::new(
                &workspace,
                kind,
                "SessionEnd",
                "sess-a",
                serde_json::json!({"signal": "ended"}),
                35,
            )
            .placed("tmux:%1", pid)
            .launch(Some("launch_c"))
            .build();
            event_log::append(&paths.events_log, &end_a).unwrap();
        }
        let (final_warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
        if let Some(rollup) = paths.rollup_cache()
            && rollup.exists()
        {
            fs::remove_file(rollup).unwrap();
        }
        let (final_cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(
            sorted_value(warm.clone()),
            sorted_value(cold),
            "{label}: warm and cold rows must agree"
        );
        assert_eq!(
            final_warm_cache.agent_identity, final_cold_cache.agent_identity,
            "{label}: warm and cold agent_identity must agree"
        );

        let row_a = warm.iter().find(|a| a.agent_id == "sess-a").unwrap();
        let row_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
        let start_b_row = after_start.iter().find(|a| a.agent_id == "sess-b").unwrap();
        summary.push((
            label,
            row_b.launch_id.as_ref().map(|id| id.as_str().to_owned()),
            row_b.role.clone(),
            row_b.team.clone(),
            row_b.profile.clone(),
            row_b.lane == before_a.lane,
            row_b.channel == before_a.channel,
            row_b.tune.smart_compact.as_ref().map(|entry| entry.value)
                == before_a
                    .tune
                    .smart_compact
                    .as_ref()
                    .map(|entry| entry.value),
            row_a.name.clone(),
            start_b_row.name.as_deref() != Some("coder"),
        ));
    }

    let expected_row = |label| {
        (
            label,
            Some("launch_c".to_owned()),
            Some("coder".to_owned()),
            Some("forge".to_owned()),
            Some("claude-coder".to_owned()),
            true,
            true,
            true,
            Some("coder".to_owned()),
            true,
        )
    };
    assert_eq!(
        summary,
        vec![
            expected_row("codex_stamped"),
            expected_row("codex_unstamped"),
            expected_row("claude_stamped_split_end"),
            expected_row("claude_unstamped_split_end"),
        ]
    );
}

#[test]
fn rotated_same_instance_hydration_guards_pid_rebirth_subagent_side_and_consumed() {
    let pid = std::process::id();
    let other_pid = pid.wrapping_add(10_000);

    {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                60,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let other_proc = PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "other-proc",
            serde_json::json!({"signal": "registered"}),
            40,
        )
        .placed("tmux:%1", other_pid)
        .origin("fresh")
        .build();
        let mut subagent = PlacedLifecycle::new(
            &workspace,
            "codex",
            "SubagentStart",
            "sub-1",
            serde_json::json!({"signal": "registered"}),
            39,
        )
        .placed("tmux:%1", pid)
        .build();
        let mut sub_params = subagent.params_value();
        sub_params["parent_agent_id"] = serde_json::json!("sess-a");
        subagent.params = serde_json::value::to_raw_value(&sub_params).unwrap();
        let side = PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "side-1",
            serde_json::json!({"signal": "registered"}),
            38,
        )
        .placed("tmux:%1", pid)
        .origin("side_conversation")
        .build();

        for event in [other_proc, subagent, side] {
            event_log::append(&paths.events_log, &event).unwrap();
        }
        let (cache, rows, _) = catch_up_rollup(&paths).unwrap();
        let row_other = rows.iter().find(|a| a.agent_id == "other-proc").unwrap();
        let row_sub = rows.iter().find(|a| a.agent_id == "sub-1").unwrap();
        assert_eq!(row_other.launch_id, None, "different pid must not link");
        assert_eq!(row_sub.launch_id, None, "provider subagent must not link");
        assert!(
            rows.iter().all(|a| a.agent_id != "side-1"),
            "side conversation must stay quarantined"
        );
        assert!(
            cache.raw_agents.iter().all(|a| a.agent_id != "sess-a"),
            "different pid, subagent, and side conversation must not hydrate carried sess-a"
        );
    }

    for split_after_rebirth in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                60,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let mut rebirth = EventEnvelope::session_rebirth(workspace.clone(), "session");
        rebirth.timestamp = recent(45);
        event_log::append(&paths.events_log, &rebirth).unwrap();
        if split_after_rebirth {
            let (cache, _, _) = catch_up_rollup(&paths).unwrap();
            write_rollup_cache(&paths, &cache).unwrap();
        }
        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "post-rebirth",
                serde_json::json!({"signal": "registered"}),
                40,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (_, warm, _) = catch_up_rollup(&paths).unwrap();
        if let Some(rollup) = paths.rollup_cache()
            && rollup.exists()
        {
            fs::remove_file(rollup).unwrap();
        }
        let (_, cold, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(sorted_value(warm.clone()), sorted_value(cold));
        let post = warm.iter().find(|a| a.agent_id == "post-rebirth").unwrap();
        assert_eq!(
            post.launch_id, None,
            "split={split_after_rebirth}: post-rebirth session must not link to carried pre-rebirth row"
        );
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        event_log::append(
            &paths.events_log,
            &placed_launch(
                &workspace,
                "codex",
                "launch_reserved",
                "launch_reserved",
                "coder",
                ("tmux:%1", pid),
                60,
            ),
        )
        .unwrap();
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                45,
            )
            .placed("tmux:%1", pid)
            .launch(Some("launch_reserved"))
            .agent_name(Some("coder"))
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (cache, after_adopt, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            after_adopt.iter().all(|a| a.agent_id != "launch_reserved"),
            "adopted reservation must be retired: {after_adopt:#?}"
        );

        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-b",
                serde_json::json!({"signal": "registered"}),
                40,
            )
            .placed("tmux:%1", pid)
            .launch(Some("launch_reserved"))
            .agent_name(Some("coder"))
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
        if let Some(rollup) = paths.rollup_cache()
            && rollup.exists()
        {
            fs::remove_file(rollup).unwrap();
        }
        let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(sorted_value(warm.clone()), sorted_value(cold));
        assert_eq!(warm_cache.agent_identity, cold_cache.agent_identity);
        assert!(
            warm.iter().all(|a| a.agent_id != "launch_reserved"),
            "consumed carried reservation must never return via same-instance lookup: {warm:#?}"
        );
        let row_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
        assert_eq!(row_b.launch_id.as_deref(), Some("launch_reserved"));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                60,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let split_events = [
            PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-b",
                serde_json::json!({"signal": "registered"}),
                45,
            )
            .pane("tmux:%1")
            .origin("fresh")
            .build(),
            PlacedLifecycle::new(
                &workspace,
                "codex",
                "UserPromptSubmit",
                "sess-b",
                serde_json::json!({"signal": "turn_started"}),
                40,
            )
            .pid(pid)
            .build(),
        ];
        for event in &split_events {
            event_log::append(&paths.events_log, event).unwrap();
            let (warm_cache, _, _) = catch_up_rollup(&paths).unwrap();
            write_rollup_cache(&paths, &warm_cache).unwrap();
        }
        let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
        fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
        let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(sorted_value(warm.clone()), sorted_value(cold));
        assert_eq!(warm_cache.agent_identity, cold_cache.agent_identity);
        let row_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
        assert_eq!(
            row_b.launch_id.as_deref(),
            Some("sess-a"),
            "split pane-then-pid placement must link across rotation"
        );
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                60,
            )
            .placed("tmux:%2", pid)
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let first = PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "sess-b",
            serde_json::json!({"signal": "registered"}),
            45,
        )
        .placed("tmux:%1", pid)
        .origin("fresh")
        .build();
        let mut daemon_move = EventEnvelope::new(
            workspace.clone(),
            "session",
            "codex",
            "agent-hook",
            "agent.lifecycle",
            serde_json::json!({
                "agent_id": "sess-b",
                "event_name": "UserPromptSubmit",
                "signal": {"signal": "turn_started"},
                "pane_id": "tmux:%2",
                "runtime_owner": {
                    "kind": "daemon",
                    "subject_id": "codex-daemon",
                    "pid": other_pid,
                },
            }),
        );
        daemon_move.timestamp = recent(40);
        for event in [&first, &daemon_move] {
            event_log::append(&paths.events_log, event).unwrap();
            let (warm_cache, _, _) = catch_up_rollup(&paths).unwrap();
            write_rollup_cache(&paths, &warm_cache).unwrap();
        }
        let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
        fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
        let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();
        assert_eq!(sorted_value(warm.clone()), sorted_value(cold));
        assert_eq!(warm_cache.agent_identity, cold_cache.agent_identity);
        let row_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
        assert_eq!(
            row_b.launch_id.as_deref(),
            Some("sess-a"),
            "daemon owner must preserve own Agent owner and hydrate carried sess-a on tmux:%2"
        );
    }
}

#[test]
fn split_placement_with_contested_handle_matches_warm_and_cold_across_rotation() {
    let pid = std::process::id();
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let store = open_test_store(&paths);

    for event in [
        placed_launch(
            &workspace,
            "codex",
            "launch_c",
            "launch_c",
            "coder",
            ("tmux:%1", pid),
            70,
        ),
        PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "sess-a",
            serde_json::json!({"signal": "registered"}),
            65,
        )
        .placed("tmux:%1", pid)
        .launch(Some("launch_c"))
        .agent_name(Some("coder"))
        .origin("fresh")
        .build(),
    ] {
        event_log::append(&paths.events_log, &event).unwrap();
    }
    let (cache, _, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    assert!(
        store
            .rotate_event_log(1, None)
            .unwrap()
            .rotation
            .is_rotated()
    );

    let events = [
        PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "sess-b",
            serde_json::json!({"signal": "registered"}),
            45,
        )
        .pane("tmux:%1")
        .launch(Some("launch_c"))
        .agent_name(Some("coder"))
        .origin("fresh")
        .build(),
        PlacedLifecycle::new(
            &workspace,
            "codex",
            "UserPromptSubmit",
            "sess-b",
            serde_json::json!({"signal": "turn_started"}),
            40,
        )
        .placed("tmux:%1", pid)
        .launch(Some("launch_c"))
        .build(),
    ];
    for event in &events {
        event_log::append(&paths.events_log, event).unwrap();
        let (warm_cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &warm_cache).unwrap();
    }
    let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
    fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
    let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();

    assert_eq!(
        sorted_value(warm.clone()),
        sorted_value(cold),
        "split placement with contested handle must match warm and cold rows"
    );
    assert_eq!(
        warm_cache.agent_identity, cold_cache.agent_identity,
        "split placement with contested handle must match warm and cold agent_identity"
    );
    let row_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
    assert_eq!(row_b.launch_id.as_deref(), Some("launch_c"));
    assert_eq!(row_b.role.as_deref(), Some("coder"));
}

#[test]
fn quarantined_parented_event_before_root_registration_links_warm_and_cold() {
    let pid = std::process::id();
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let store = open_test_store(&paths);

    event_log::append(
        &paths.events_log,
        &PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "sess-a",
            serde_json::json!({"signal": "registered"}),
            60,
        )
        .placed("tmux:%1", pid)
        .origin("fresh")
        .build(),
    )
    .unwrap();
    let (cache, _, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    assert!(
        store
            .rotate_event_log(1, None)
            .unwrap()
            .rotation
            .is_rotated()
    );

    let mut quarantined_stop = PlacedLifecycle::new(
        &workspace,
        "codex",
        "SubagentStop",
        "sess-b",
        serde_json::json!({"signal": "subagent_stopped", "errored": false}),
        45,
    )
    .placed("tmux:%1", pid)
    .build();
    let mut params = quarantined_stop.params_value();
    params["parent_agent_id"] = serde_json::json!("sess-a");
    quarantined_stop.params = serde_json::value::to_raw_value(&params).unwrap();

    let root_start = PlacedLifecycle::new(
        &workspace,
        "codex",
        "SessionStart",
        "sess-b",
        serde_json::json!({"signal": "registered"}),
        40,
    )
    .placed("tmux:%1", pid)
    .origin("fresh")
    .build();

    for event in [&quarantined_stop, &root_start] {
        event_log::append(&paths.events_log, event).unwrap();
        let (warm_cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &warm_cache).unwrap();
    }
    let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
    fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
    let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();

    assert_eq!(
        sorted_value(warm.clone()),
        sorted_value(cold.clone()),
        "quarantined parented event before root registration must match warm and cold"
    );
    assert_eq!(warm_cache.agent_identity, cold_cache.agent_identity);
    let warm_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
    let cold_b = cold.iter().find(|a| a.agent_id == "sess-b").unwrap();
    assert_eq!(warm_b.launch_id.as_deref(), Some("sess-a"));
    assert_eq!(cold_b.launch_id.as_deref(), Some("sess-a"));
}

#[test]
fn unconsumed_carried_epoch0_reservation_not_adopted_by_other_pid_in_cold_delta() {
    let pid = std::process::id();
    let other_pid = pid.wrapping_add(10_000);
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let store = open_test_store(&paths);

    event_log::append(
        &paths.events_log,
        &placed_launch(
            &workspace,
            "codex",
            "launch_reserved",
            "launch_reserved",
            "coder",
            ("tmux:%1", pid),
            60,
        ),
    )
    .unwrap();
    let (cache, _, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    assert!(
        store
            .rotate_event_log(1, None)
            .unwrap()
            .rotation
            .is_rotated()
    );

    let u1 = PlacedLifecycle::new(
        &workspace,
        "codex",
        "SessionStart",
        "u1",
        serde_json::json!({"signal": "registered"}),
        45,
    )
    .placed("tmux:%1", other_pid)
    .origin("fresh")
    .build();
    let s2 = PlacedLifecycle::new(
        &workspace,
        "codex",
        "SessionStart",
        "s2",
        serde_json::json!({"signal": "registered"}),
        40,
    )
    .placed("tmux:%1", pid)
    .origin("fresh")
    .build();

    for event in [&u1, &s2] {
        event_log::append(&paths.events_log, event).unwrap();
        let (warm_cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &warm_cache).unwrap();
    }
    let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
    fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
    let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();

    assert_eq!(
        sorted_value(warm.clone()),
        sorted_value(cold.clone()),
        "unconsumed carried epoch-0 reservation must not cause warm/cold divergence"
    );
    assert_eq!(warm_cache.agent_identity, cold_cache.agent_identity);
    let warm_u1 = warm.iter().find(|a| a.agent_id == "u1").unwrap();
    let cold_u1 = cold.iter().find(|a| a.agent_id == "u1").unwrap();
    assert_eq!(
        warm_u1.launch_id, None,
        "other-pid registration must not adopt unconsumed carried reservation"
    );
    assert_eq!(
        cold_u1.launch_id, None,
        "cold delta must not pre-hydrate carried reservation for other-pid adoption"
    );
}

#[test]
fn mid_delta_session_rebirth_blocks_post_rebirth_same_instance_hydration() {
    let pid = std::process::id();

    for with_pre_rebirth_clear in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        let store = open_test_store(&paths);

        event_log::append(
            &paths.events_log,
            &PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "sess-a",
                serde_json::json!({"signal": "registered"}),
                60,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build(),
        )
        .unwrap();
        let (cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &cache).unwrap();
        assert!(
            store
                .rotate_event_log(1, None)
                .unwrap()
                .rotation
                .is_rotated()
        );

        let pre_event = if with_pre_rebirth_clear {
            PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "pre-rebirth",
                serde_json::json!({"signal": "registered"}),
                48,
            )
            .placed("tmux:%1", pid)
            .origin("fresh")
            .build()
        } else {
            PlacedLifecycle::new(
                &workspace,
                "codex",
                "SessionStart",
                "other-pane",
                serde_json::json!({"signal": "registered"}),
                48,
            )
            .placed("tmux:%9", pid.wrapping_add(1))
            .origin("fresh")
            .build()
        };
        let mut rebirth = EventEnvelope::session_rebirth(workspace.clone(), "session");
        rebirth.timestamp = recent(45);
        let post_event = PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "post-rebirth",
            serde_json::json!({"signal": "registered"}),
            40,
        )
        .placed("tmux:%1", pid)
        .origin("fresh")
        .build();

        for event in [&pre_event, &rebirth, &post_event] {
            event_log::append(&paths.events_log, event).unwrap();
            let (warm_cache, _, _) = catch_up_rollup(&paths).unwrap();
            write_rollup_cache(&paths, &warm_cache).unwrap();
        }
        let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
        fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
        let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();

        assert_eq!(
            sorted_value(warm.clone()),
            sorted_value(cold),
            "with_pre_rebirth_clear={with_pre_rebirth_clear}: warm and cold rows must agree"
        );
        assert_eq!(
            warm_cache.agent_identity, cold_cache.agent_identity,
            "with_pre_rebirth_clear={with_pre_rebirth_clear}: warm and cold identity must agree"
        );
        if with_pre_rebirth_clear {
            let pre = warm.iter().find(|a| a.agent_id == "pre-rebirth").unwrap();
            assert_eq!(pre.launch_id.as_deref(), Some("sess-a"));
        }
        let post = warm.iter().find(|a| a.agent_id == "post-rebirth").unwrap();
        assert_eq!(
            post.launch_id, None,
            "with_pre_rebirth_clear={with_pre_rebirth_clear}: post-rebirth session must not link to pre-rebirth row"
        );
    }
}

#[test]
fn carried_root_classified_side_conversation_is_not_revived_in_later_delta() {
    let pid = std::process::id();
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let store = open_test_store(&paths);

    event_log::append(
        &paths.events_log,
        &PlacedLifecycle::new(
            &workspace,
            "codex",
            "SessionStart",
            "sess-a",
            serde_json::json!({"signal": "registered"}),
            60,
        )
        .placed("tmux:%1", pid)
        .origin("fresh")
        .build(),
    )
    .unwrap();
    let (cache, _, _) = catch_up_rollup(&paths).unwrap();
    write_rollup_cache(&paths, &cache).unwrap();
    assert!(
        store
            .rotate_event_log(1, None)
            .unwrap()
            .rotation
            .is_rotated()
    );

    let classify_side = PlacedLifecycle::new(
        &workspace,
        "codex",
        "SessionStart",
        "sess-a",
        serde_json::json!({"signal": "registered"}),
        45,
    )
    .placed("tmux:%1", pid)
    .origin("side_conversation")
    .build();
    let start_b = PlacedLifecycle::new(
        &workspace,
        "codex",
        "SessionStart",
        "sess-b",
        serde_json::json!({"signal": "registered"}),
        40,
    )
    .placed("tmux:%1", pid)
    .origin("fresh")
    .build();

    for event in [&classify_side, &start_b] {
        event_log::append(&paths.events_log, event).unwrap();
        let (warm_cache, _, _) = catch_up_rollup(&paths).unwrap();
        write_rollup_cache(&paths, &warm_cache).unwrap();
    }
    let (warm_cache, warm, _) = catch_up_rollup(&paths).unwrap();
    fs::remove_file(paths.rollup_cache().unwrap()).unwrap();
    let (cold_cache, cold, _) = catch_up_rollup(&paths).unwrap();

    assert!(
        warm_cache.raw_agents.iter().all(|a| a.agent_id != "sess-a"),
        "warm fold must not revive carried root classified as side conversation: {:#?}",
        warm_cache.raw_agents
    );
    assert!(
        cold_cache.raw_agents.iter().all(|a| a.agent_id != "sess-a"),
        "cold fold must not revive carried root classified as side conversation: {:#?}",
        cold_cache.raw_agents
    );
    let row_b = warm.iter().find(|a| a.agent_id == "sess-b").unwrap();
    assert_eq!(
        row_b.launch_id, None,
        "successor must not link to carried root classified as side conversation"
    );
    assert_eq!(sorted_value(warm), sorted_value(cold));
    assert_eq!(warm_cache.agent_identity, cold_cache.agent_identity);
}
