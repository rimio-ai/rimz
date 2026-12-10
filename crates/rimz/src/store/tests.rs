use super::*;
use crate::agents::lifecycle::LifecycleSignal;
use crate::agents::{
    AgentContext, AgentLifecycleObservation, AgentStatus, AgentTurnError, TurnErrorClass,
};
use crate::ids::{AgentSessionId, WorkspaceId};
use jiff::Timestamp;

#[test]
fn open_existing_missing_root_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let state_root = dir.path().join("absent-state");
    let runtime_root = dir.path().join("absent-runtime");
    let paths = StatePaths::under(workspace_id.clone(), &state_root).unwrap();
    let runtime = RuntimePaths::under(workspace_id, &runtime_root).unwrap();

    assert!(Store::open_existing(paths.clone(), runtime.clone()).is_none());
    assert!(!paths.root.exists());
    assert!(!runtime.root.exists());
    assert!(!runtime.shared_root.exists());
}

#[test]
fn open_creates_state_and_runtime_tree() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime = RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap();

    let store = Store::open(paths.clone(), runtime.clone()).unwrap();

    assert_eq!(
        store.paths().snapshots_dir(),
        Some(crate::disk::paths::Class::Snapshots.path_under(&runtime.root))
    );

    for path in [&paths.runs_dir, &paths.cache_dir] {
        assert!(path.is_dir(), "{} was not created", path.display());
    }
    for path in [
        &runtime.root,
        &runtime.shared_root,
        &runtime.sock_dir,
        &runtime.heartbeat_dir,
        &runtime.read_marks_dir,
        &runtime.agent_context_dir,
        &runtime.subagent_context_dir,
        &runtime.mod_checkin_dir,
        &runtime.agent_telemetry_dir,
        &runtime.agent_activity_dir,
        &runtime.active_time_dir,
    ] {
        assert!(path.is_dir(), "{} was not created", path.display());
    }
}

#[test]
fn pending_recovery_membership_reads_the_parked_record() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime = RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let parked = AgentSessionId::from("parked");

    pending_recovery::park(&paths, &[(kind.clone(), parked.clone())].into()).unwrap();

    assert!(store.is_pending_recovery(&kind, &parked));
    assert!(!store.is_pending_recovery(&kind, &AgentSessionId::from("other")));
}

#[test]
fn cached_snapshot_attaches_rest_certificates_for_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime = RuntimePaths::under(workspace_id.clone(), &dir.path().join("runtime")).unwrap();
    let store = Store::open(paths.clone(), runtime.clone()).unwrap();
    let error_at = Timestamp::now();
    let started_at = error_at - std::time::Duration::from_secs(1);
    let registered_at = error_at - std::time::Duration::from_secs(2);
    let mut registered = lifecycle(&workspace_id, 0);
    registered.timestamp = registered_at;
    let started = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("agent-0")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    let mut started = EventEnvelope::agent_lifecycle(
        workspace_id,
        "session",
        "claude",
        "UserPromptSubmit",
        &started,
    );
    started.timestamp = started_at;
    event_log::append(&paths.events_log, &registered).unwrap();
    event_log::append(&paths.events_log, &started).unwrap();
    let context = AgentContext {
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::PausedOverloaded,
            at: error_at,
            label: Some("server_overloaded".to_owned()),
            refill_at: None,
        }),
        ..AgentContext::new("claude", error_at)
    };
    agent_context::write(&runtime, "claude", "agent-0", &context, None, false).unwrap();
    agent_context::write(
        &runtime,
        "claude",
        "unrelated-agent",
        &AgentContext::new("claude", error_at),
        None,
        false,
    )
    .unwrap();

    sidecar::testkit::reset_parse_reads();
    let snapshot = store.snapshot_cached().unwrap();
    let agent = &snapshot.agents[0];

    assert_eq!(agent.status, AgentStatus::Running);
    assert!(!agent.holds_open_turn());
    assert_eq!(
        sidecar::testkit::parse_reads(),
        1,
        "cached snapshots read context only for projected agent keys"
    );
}

#[test]
fn selected_context_preserves_membership_masking_and_cache_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime.clone()).unwrap();
    let paths = store.paths().clone();
    let at = Timestamp::now();
    for index in 0..2 {
        let context = AgentContext {
            tokens: Some(crate::agents::AgentTokenUsage {
                context_window_size: Some(200_000),
                current_context_tokens: Some(42),
                used_percentage: Some(1),
                ..Default::default()
            }),
            ..AgentContext::new("claude", at)
        };
        agent_context::write(
            &runtime,
            "claude",
            &format!("agent-{index}"),
            &context,
            None,
            false,
        )
        .unwrap();
    }
    let mut raw = store.snapshot().unwrap();
    raw.agents = (0..2)
        .map(|index| {
            crate::agents::AgentState::stub("claude", &format!("agent-{index}"), AgentStatus::Idle)
        })
        .collect::<Vec<_>>()
        .into();
    Arc::make_mut(&mut raw.agents)[0].retired_context_tokens = Some(42);
    crate::disk::atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &raw)
        .unwrap();
    let full = store.snapshot_cached().unwrap();
    let own = |kind: &AgentKind, id: &AgentSessionId| kind == "claude" && id == "agent-0";
    let selected = store.snapshot_with_context(own).unwrap();
    assert_eq!(selected.agents.len(), full.agents.len());
    assert_eq!(selected.agents[0], full.agents[0]);
    assert_eq!(selected.agents[1].agent_id, full.agents[1].agent_id);
    assert!(
        selected.agents[1].context.is_none(),
        "unselected row stays raw"
    );
    let tokens = selected.agents[0]
        .context
        .as_ref()
        .unwrap()
        .tokens
        .as_ref()
        .unwrap();
    assert_eq!(tokens.current_context_tokens, None);
    assert_eq!(tokens.used_percentage, None);
    assert_eq!(tokens.context_window_size, Some(200_000));

    let before = sidecar::testkit::read_counts();
    let empty = store.snapshot_with_context(|_, _| false).unwrap();
    assert!(empty.agents.iter().all(|agent| agent.context.is_none()));
    store.snapshot_with_context(own).unwrap();
    let after = sidecar::testkit::read_counts();
    assert_eq!(
        (after.0 - before.0, after.1 - before.1, after.2 - before.2),
        (1, 0, 0)
    );

    let replacement = AgentContext {
        tokens: Some(crate::agents::AgentTokenUsage {
            current_context_tokens: Some(9_999),
            ..Default::default()
        }),
        ..AgentContext::new("claude", at + std::time::Duration::from_secs(1))
    };
    agent_context::write(&runtime, "claude", "agent-0", &replacement, None, false).unwrap();
    let selected = store.snapshot_with_context(own).unwrap();
    assert_eq!(
        selected.agents[0]
            .context
            .as_ref()
            .unwrap()
            .tokens
            .as_ref()
            .unwrap()
            .current_context_tokens,
        Some(9_999)
    );
    agent_context::remove(&runtime, "claude", "agent-0").unwrap();
    assert!(
        store.snapshot_with_context(own).unwrap().agents[0]
            .context
            .is_none()
    );
}

#[test]
fn borrowed_audit_rows_retain_history_without_materializing() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    for index in 0..2 {
        event_log::append(&store.paths().events_log, &lifecycle(&id, index)).unwrap();
    }
    event_log::append(
        &store.paths().events_log,
        &EventEnvelope::agent_lifecycle(
            id,
            "session",
            "claude",
            "SessionEnd",
            &AgentLifecycleObservation::new(Some("agent-1".into()), LifecycleSignal::Ended),
        ),
    )
    .unwrap();
    assert_eq!(store.snapshot_cached().unwrap().agents.len(), 1);
    let before = snapshot::fold_testkit::rollup_rows_materialized();
    let rows = store.audit_rows().unwrap();
    assert_eq!(rows.iter().count(), 2, "borrowed audit retains ended rows");
    assert!(
        rows.find("claude", &"agent-1".into())
            .unwrap()
            .ended_at
            .is_some()
    );
    let read_only = runtime::audit_rows(store.paths()).unwrap();
    assert_eq!(
        read_only.iter().collect::<Vec<_>>(),
        rows.iter().collect::<Vec<_>>()
    );
    assert_eq!(
        snapshot::fold_testkit::rollup_rows_materialized() - before,
        0
    );
}

#[test]
fn hook_frame_reuses_reads_without_sharing_with_other_handles() {
    use std::sync::atomic::Ordering::Relaxed;

    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    event_log::append(&store.paths().events_log, &lifecycle(&id, 0)).unwrap();
    let frame = store.for_hook_ingress(crate::ids::EventId::new(), Timestamp::now());
    let assemblies = &crate::testkit::WORK_COUNTERS.snapshot_assemblies;
    let before = assemblies.load(Relaxed);
    let first = frame.snapshot_with_context(|_, _| false).unwrap();
    let second = frame.snapshot_with_context(|_, _| false).unwrap();
    assert_eq!(second.agents, first.agents);
    assert!(second.now >= first.now);
    assert_eq!(
        assemblies.load(Relaxed) - before,
        1,
        "one assembly per frame key"
    );
    store.snapshot_with_context(|_, _| false).unwrap();
    store.snapshot_with_context(|_, _| false).unwrap();
    assert_eq!(
        assemblies.load(Relaxed) - before,
        3,
        "ordinary handles do not memoize"
    );
    let next_frame = store.for_hook_ingress(crate::ids::EventId::new(), Timestamp::now());
    next_frame.snapshot_with_context(|_, _| false).unwrap();
    assert_eq!(
        assemblies.load(Relaxed) - before,
        4,
        "each frame owns its memo"
    );

    frame
        .with_hook_transaction::<_, StoreErr>(|staged| {
            assert_eq!(staged.snapshot_cached()?.agents.len(), 1);
            let mut observation =
                AgentLifecycleObservation::new(Some("agent-1".into()), LifecycleSignal::Registered);
            observation.pane_id = Some(crate::ids::PaneId::parse("tmux:%1").unwrap());
            staged.append_agent_lifecycle(writer::AgentLifecycleIntent {
                session_name: "session",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "SessionStart",
                observation: &observation,
                spawned_subagents: &[],
            })?;
            assert_eq!(
                staged.snapshot_cached()?.agents.len(),
                2,
                "staged length invalidates"
            );
            let after_stage = assemblies.load(Relaxed);
            staged.snapshot_cached()?;
            assert_eq!(
                assemblies.load(Relaxed),
                after_stage,
                "staged reads reuse assembly"
            );
            assert_eq!(
                store.snapshot_cached()?.agents.len(),
                1,
                "staging stays private"
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(
        frame.snapshot_cached().unwrap().agents.len(),
        2,
        "committed offset invalidates"
    );
}

#[test]
fn own_row_context_copies_one_row_and_reads_current_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id.clone(), dir.path()).unwrap(),
    )
    .unwrap()
    .for_hook_ingress(crate::ids::EventId::new(), Timestamp::now());
    for index in 0..3 {
        event_log::append(&store.paths().events_log, &lifecycle(&id, index)).unwrap();
    }
    let raw = store.snapshot_with_context(|_, _| false).unwrap();
    assert_eq!(raw.agents.len(), 3, "fixture rows: {:?}", raw.agents);
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("agent-0");
    for label in ["first", "replacement"] {
        let mut context = AgentContext::new("claude", Timestamp::now());
        context.session_name = Some(label.to_owned());
        agent_context::write(
            store.runtime_paths(),
            "claude",
            "agent-0",
            &context,
            None,
            false,
        )
        .unwrap();
        let before = snapshot::fold_testkit::rollup_rows_materialized();
        let row = store
            .agent_with_context(&kind, &agent_id, RuntimeScope::Runtime)
            .unwrap()
            .unwrap();
        assert_eq!(row.context.unwrap().session_name.as_deref(), Some(label));
        assert_eq!(
            snapshot::fold_testkit::rollup_rows_materialized() - before,
            1,
            "only the selected row is copied"
        );
    }
    assert!(raw.agents.iter().all(|row| row.context.is_none()));
    agent_context::remove(store.runtime_paths(), "claude", "agent-0").unwrap();
    assert!(
        store
            .agent_with_context(&kind, &agent_id, RuntimeScope::Runtime)
            .unwrap()
            .unwrap()
            .context
            .is_none()
    );
    assert!(
        store
            .agent_with_context(&kind, &"missing".into(), RuntimeScope::Runtime)
            .unwrap()
            .is_none()
    );
}

fn lifecycle(workspace_id: &WorkspaceId, index: usize) -> EventEnvelope {
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(format!("agent-{index}"))),
        LifecycleSignal::Registered,
    );
    observation.agent_name = Some(format!("agent-{index}"));
    observation.pane_id = Some(crate::ids::PaneId::parse(&format!("tmux:%{index}")).unwrap());
    EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        "session",
        "claude",
        "SessionStart",
        &observation,
    )
}

#[test]
fn runtime_projection_uses_the_rollup_cache_not_the_full_log() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let paths = store.paths();
    for index in 0..16 {
        event_log::append(&paths.events_log, &lifecycle(&workspace_id, index)).unwrap();
    }
    let log_len = std::fs::metadata(&paths.events_log).unwrap().len();
    snapshot::rebuild(paths).unwrap();

    let warm_before = event_log::testkit::bytes_read();
    let projection = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("projection");
    let warm_bytes = event_log::testkit::bytes_read() - warm_before;
    assert_eq!(projection.agents.len(), 16);
    assert_eq!(
        warm_bytes, 0,
        "fresh rollup cache avoids rereading the {log_len}-byte history"
    );

    event_log::append(&paths.events_log, &lifecycle(&workspace_id, 16)).unwrap();
    let appended = std::fs::metadata(&paths.events_log).unwrap().len() - log_len;
    let delta_before = event_log::testkit::bytes_read();
    let projection = store
        .runtime_projection(RuntimeScope::Audit)
        .expect("projection after append");
    let delta_bytes = event_log::testkit::bytes_read() - delta_before;
    assert_eq!(projection.agents.len(), 17);
    assert_eq!(
        delta_bytes, appended,
        "runtime projection folds only the appended frame"
    );
}

#[test]
fn runtime_agent_with_context_matches_full_projection_across_visibility_rules() {
    use crate::agents::state::{CardAlert, RaisedAsk, RaisedAskState};
    use crate::agents::{LaunchParams, SessionOrigin};
    use crate::ids::PaneId;
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use std::sync::atomic::Ordering::Relaxed;

    #[derive(Clone, Copy)]
    enum Case {
        Visible,
        HiddenBySibling,
        ChildKeptByLiveParent,
        ChildHiddenByEndedParent,
        GrandchildHidden,
        SupersededByVisiblePeer,
        NotSupersededByHiddenPeer,
        GhostInsideTtl,
        GhostPastTtl,
        SupersededByGhostPeer,
        RaisedAttached,
    }

    let cases = [
        ("visible", Case::Visible, true),
        ("hidden_by_sibling", Case::HiddenBySibling, false),
        (
            "child_kept_by_live_parent",
            Case::ChildKeptByLiveParent,
            true,
        ),
        (
            "child_hidden_by_ended_parent",
            Case::ChildHiddenByEndedParent,
            false,
        ),
        ("grandchild_hidden", Case::GrandchildHidden, false),
        (
            "superseded_by_visible_peer",
            Case::SupersededByVisiblePeer,
            false,
        ),
        (
            "not_superseded_by_hidden_peer",
            Case::NotSupersededByHiddenPeer,
            true,
        ),
        ("ghost_inside_ttl", Case::GhostInsideTtl, true),
        ("ghost_past_ttl", Case::GhostPastTtl, false),
        (
            "superseded_by_ghost_peer",
            Case::SupersededByGhostPeer,
            false,
        ),
        ("raised_attached", Case::RaisedAttached, true),
    ];

    let kind = AgentKind::new_unchecked("claude");
    let now = Timestamp::now();
    let live_owner = || {
        let mut owner = runtime::current_process_owner(RuntimeOwnerKind::Agent, "live");
        if owner.ancestors.is_empty() {
            owner.ancestors.push(1);
        }
        owner
    };
    let append_obs = |store: &Store,
                      workspace_id: &WorkspaceId,
                      at: Timestamp,
                      event_name: &str,
                      obs: &AgentLifecycleObservation| {
        let mut env = EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "session",
            "claude",
            event_name,
            obs,
        );
        env.timestamp = at;
        event_log::append(&store.paths().events_log, &env).unwrap();
    };

    for (label, case, expect_present) in cases {
        let dir = tempfile::tempdir().unwrap();
        let id = WorkspaceId::from_project_root(dir.path());
        let store = Store::open(
            StatePaths::under(id.clone(), &dir.path().join("state")).unwrap(),
            RuntimePaths::under(id.clone(), &dir.path().join("runtime")).unwrap(),
        )
        .unwrap();
        let target = AgentSessionId::from("target");
        let pane_1 = PaneId::parse("tmux:%1").unwrap();
        let pane_2 = PaneId::parse("tmux:%2").unwrap();

        for distractor in 0..2 {
            let mut obs = AgentLifecycleObservation::new(
                Some(AgentSessionId::from(format!("distractor-{distractor}"))),
                LifecycleSignal::Registered,
            );
            obs.pane_id = Some(PaneId::parse(&format!("tmux:%{}", 20 + distractor)).unwrap());
            append_obs(&store, &id, now, "SessionStart", &obs);
        }

        match case {
            Case::Visible => {
                let mut obs = AgentLifecycleObservation::new(
                    Some(target.clone()),
                    LifecycleSignal::Registered,
                );
                obs.pane_id = Some(pane_1);
                obs.runtime_owner = Some(live_owner());
                append_obs(&store, &id, now, "SessionStart", &obs);
            }
            Case::HiddenBySibling => {
                let launch_id = AgentSessionId::from("launch-shared");
                let mut prior = event::AgentLaunchPayload {
                    agent_id: target.clone(),
                    launch_id: Some(launch_id.clone()),
                    system_prompt_digest: None,
                    agent_name: "target".to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams {
                        epoch: Some(0),
                        ..Default::default()
                    },
                    state: event::AgentLaunchState::Starting,
                    run_id: None,
                    pane_id: Some(pane_1.clone()),
                    runtime_owner: Some(live_owner()),
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                };
                let mut env =
                    EventEnvelope::agent_launched(id.clone(), "session", &kind, prior.clone());
                env.timestamp = now;
                event_log::append(&store.paths().events_log, &env).unwrap();

                prior.agent_id = AgentSessionId::from("replacement");
                prior.launch.epoch = Some(1);
                prior.pane_id = Some(pane_2);
                let mut env = EventEnvelope::agent_launched(id.clone(), "session", &kind, prior);
                env.timestamp = now + std::time::Duration::from_secs(1);
                event_log::append(&store.paths().events_log, &env).unwrap();

                let mut bound = AgentLifecycleObservation::new(
                    Some(AgentSessionId::from("replacement")),
                    LifecycleSignal::Registered,
                );
                bound.launch_id = Some(launch_id);
                bound.launch.epoch = Some(1);
                bound.runtime_owner = Some(live_owner());
                append_obs(
                    &store,
                    &id,
                    now + std::time::Duration::from_secs(2),
                    "SessionStart",
                    &bound,
                );
            }
            Case::ChildKeptByLiveParent | Case::ChildHiddenByEndedParent => {
                let parent_launch = AgentSessionId::from("launch-parent");
                let parent = event::AgentLaunchPayload {
                    agent_id: AgentSessionId::from("parent"),
                    launch_id: Some(parent_launch.clone()),
                    system_prompt_digest: None,
                    agent_name: "parent".to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams::default(),
                    state: event::AgentLaunchState::Starting,
                    run_id: None,
                    pane_id: Some(pane_1.clone()),
                    runtime_owner: Some(live_owner()),
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                };
                let mut env = EventEnvelope::agent_launched(id.clone(), "session", &kind, parent);
                env.timestamp = now;
                event_log::append(&store.paths().events_log, &env).unwrap();

                if matches!(case, Case::ChildHiddenByEndedParent) {
                    let ended_parent = AgentLifecycleObservation::new(
                        Some(AgentSessionId::from("parent")),
                        LifecycleSignal::Ended,
                    );
                    append_obs(
                        &store,
                        &id,
                        now + std::time::Duration::from_secs(1),
                        "SessionEnd",
                        &ended_parent,
                    );
                }

                let child = event::AgentLaunchPayload {
                    agent_id: target.clone(),
                    launch_id: Some(AgentSessionId::from("launch-child")),
                    system_prompt_digest: None,
                    agent_name: "child".to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams {
                        parent_agent_id: Some(parent_launch),
                        parent_agent_kind: Some(kind.clone()),
                        launch_depth: Some(1),
                        ..Default::default()
                    },
                    state: event::AgentLaunchState::Starting,
                    run_id: None,
                    pane_id: Some(pane_2),
                    runtime_owner: Some(live_owner()),
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                };
                let mut env = EventEnvelope::agent_launched(id.clone(), "session", &kind, child);
                env.timestamp = now + std::time::Duration::from_secs(2);
                event_log::append(&store.paths().events_log, &env).unwrap();

                let ended_child =
                    AgentLifecycleObservation::new(Some(target.clone()), LifecycleSignal::Ended);
                append_obs(
                    &store,
                    &id,
                    now + std::time::Duration::from_secs(3),
                    "SessionEnd",
                    &ended_child,
                );
            }
            Case::GrandchildHidden => {
                let root = event::AgentLaunchPayload {
                    agent_id: AgentSessionId::from("root"),
                    launch_id: Some(AgentSessionId::from("launch-root")),
                    system_prompt_digest: None,
                    agent_name: "root".to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams::default(),
                    state: event::AgentLaunchState::Starting,
                    run_id: None,
                    pane_id: Some(pane_1.clone()),
                    runtime_owner: Some(live_owner()),
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                };
                let mut env = EventEnvelope::agent_launched(id.clone(), "session", &kind, root);
                env.timestamp = now;
                event_log::append(&store.paths().events_log, &env).unwrap();

                let mid = event::AgentLaunchPayload {
                    agent_id: AgentSessionId::from("mid"),
                    launch_id: Some(AgentSessionId::from("launch-mid")),
                    system_prompt_digest: None,
                    agent_name: "mid".to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams {
                        parent_agent_id: Some(AgentSessionId::from("launch-root")),
                        parent_agent_kind: Some(kind.clone()),
                        launch_depth: Some(1),
                        ..Default::default()
                    },
                    state: event::AgentLaunchState::Starting,
                    run_id: None,
                    pane_id: Some(pane_2.clone()),
                    runtime_owner: Some(live_owner()),
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                };
                let mut env = EventEnvelope::agent_launched(id.clone(), "session", &kind, mid);
                env.timestamp = now + std::time::Duration::from_secs(1);
                event_log::append(&store.paths().events_log, &env).unwrap();

                let grandchild = event::AgentLaunchPayload {
                    agent_id: target.clone(),
                    launch_id: Some(AgentSessionId::from("launch-grandchild")),
                    system_prompt_digest: None,
                    agent_name: "grandchild".to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams {
                        parent_agent_id: Some(AgentSessionId::from("launch-mid")),
                        parent_agent_kind: Some(kind.clone()),
                        launch_depth: Some(2),
                        ..Default::default()
                    },
                    state: event::AgentLaunchState::Starting,
                    run_id: None,
                    pane_id: Some(PaneId::parse("tmux:%3").unwrap()),
                    runtime_owner: Some(live_owner()),
                    worktree_path: None,
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                };
                let mut env =
                    EventEnvelope::agent_launched(id.clone(), "session", &kind, grandchild);
                env.timestamp = now + std::time::Duration::from_secs(2);
                event_log::append(&store.paths().events_log, &env).unwrap();

                let ended_gc =
                    AgentLifecycleObservation::new(Some(target.clone()), LifecycleSignal::Ended);
                append_obs(
                    &store,
                    &id,
                    now + std::time::Duration::from_secs(3),
                    "SessionEnd",
                    &ended_gc,
                );
            }
            Case::SupersededByVisiblePeer | Case::NotSupersededByHiddenPeer => {
                let mut older = AgentLifecycleObservation::new(
                    Some(target.clone()),
                    LifecycleSignal::Registered,
                );
                older.pane_id = Some(pane_1.clone());
                older.origin = Some(SessionOrigin::Fresh);
                older.runtime_owner = Some(live_owner());
                append_obs(&store, &id, now, "SessionStart", &older);

                let mut newer = AgentLifecycleObservation::new(
                    Some(AgentSessionId::from("newer")),
                    LifecycleSignal::Registered,
                );
                newer.pane_id = Some(pane_1);
                newer.origin = Some(SessionOrigin::Fresh);
                newer.runtime_owner = Some(if matches!(case, Case::SupersededByVisiblePeer) {
                    live_owner()
                } else {
                    RuntimeOwner::new(RuntimeOwnerKind::Agent, "dead", u32::MAX, None)
                });
                append_obs(
                    &store,
                    &id,
                    now + std::time::Duration::from_secs(1),
                    "SessionStart",
                    &newer,
                );
            }
            Case::GhostInsideTtl => {
                let at = now
                    - std::time::Duration::from_secs(
                        (session_death::GHOST_SESSION_TTL_SECS - 60) as u64,
                    );
                let mut obs = AgentLifecycleObservation::new(
                    Some(target.clone()),
                    LifecycleSignal::Registered,
                );
                obs.pane_id = Some(pane_1);
                append_obs(&store, &id, at, "SessionStart", &obs);
            }
            Case::GhostPastTtl => {
                let at = now
                    - std::time::Duration::from_secs(
                        (session_death::GHOST_SESSION_TTL_SECS + 60) as u64,
                    );
                let mut obs = AgentLifecycleObservation::new(
                    Some(target.clone()),
                    LifecycleSignal::Registered,
                );
                obs.pane_id = Some(pane_1);
                append_obs(&store, &id, at, "SessionStart", &obs);
            }
            Case::SupersededByGhostPeer => {
                let older_at = now
                    - std::time::Duration::from_secs(
                        (session_death::GHOST_SESSION_TTL_SECS + 120) as u64,
                    );
                let newer_at = now
                    - std::time::Duration::from_secs(
                        (session_death::GHOST_SESSION_TTL_SECS + 60) as u64,
                    );
                let mut older = AgentLifecycleObservation::new(
                    Some(target.clone()),
                    LifecycleSignal::Registered,
                );
                older.pane_id = Some(pane_1.clone());
                older.origin = Some(SessionOrigin::Fresh);
                older.runtime_owner = Some(live_owner());
                append_obs(&store, &id, older_at, "SessionStart", &older);

                let mut newer = AgentLifecycleObservation::new(
                    Some(AgentSessionId::from("ghost-newer")),
                    LifecycleSignal::Registered,
                );
                newer.pane_id = Some(pane_1);
                newer.origin = Some(SessionOrigin::Fresh);
                append_obs(&store, &id, newer_at, "SessionStart", &newer);
            }
            Case::RaisedAttached => {
                let mut obs = AgentLifecycleObservation::new(
                    Some(target.clone()),
                    LifecycleSignal::Registered,
                );
                obs.pane_id = Some(pane_1);
                obs.runtime_owner = Some(live_owner());
                append_obs(&store, &id, now, "SessionStart", &obs);

                raised::raise(
                    store.paths(),
                    raised::Entry {
                        kind: kind.clone(),
                        agent_id: target.clone(),
                        value: RaisedAsk {
                            ask_id: crate::ids::AskId::new(),
                            state: RaisedAskState::Open,
                            raised_at: now,
                            basis_at: now,
                            opened_at: Some(now),
                            raised_by: Some("tester".to_owned()),
                            text: Some("question".to_owned()),
                            brief: Some("brief".to_owned()),
                        },
                    },
                )
                .unwrap();
                raised::set_alert(
                    store.paths(),
                    raised::Entry {
                        kind: kind.clone(),
                        agent_id: target.clone(),
                        value: CardAlert {
                            text: "stalled".to_owned(),
                            raised_at: now,
                            raised_by: Some("tester".to_owned()),
                        },
                    },
                )
                .unwrap();
            }
        }

        let mut context = AgentContext::new("claude", now);
        context.session_name = Some(label.to_owned());
        agent_context::write(
            store.runtime_paths(),
            "claude",
            target.as_str(),
            &context,
            None,
            false,
        )
        .unwrap();

        let assemblies_before = crate::testkit::WORK_COUNTERS
            .snapshot_assemblies
            .load(Relaxed);
        let rows_before = snapshot::fold_testkit::rollup_rows_materialized();
        let single = store
            .agent_with_context(&kind, &target, RuntimeScope::Runtime)
            .unwrap();
        let assemblies_delta = crate::testkit::WORK_COUNTERS
            .snapshot_assemblies
            .load(Relaxed)
            - assemblies_before;
        let rows_delta = snapshot::fold_testkit::rollup_rows_materialized() - rows_before;

        let full = store.snapshot_cached().unwrap();
        let expected = snapshot::find_agent(&full.agents, &kind, &target).cloned();

        assert_eq!(single.is_some(), expect_present, "{label}");
        assert_eq!(
            single, expected,
            "{label}: single-row read must equal full projection"
        );
        assert_eq!(
            assemblies_delta, 0,
            "{label}: single-row read must not assemble a full snapshot"
        );
        assert_eq!(
            rows_delta,
            u64::from(expect_present),
            "{label}: single-row read must materialize only the returned row"
        );
        if matches!(case, Case::RaisedAttached) {
            let row = single.as_ref().unwrap();
            assert!(row.raised_ask.is_some(), "{label}: raised ask missing");
            assert!(row.alert.is_some(), "{label}: alert missing");
        }
        if matches!(case, Case::ChildKeptByLiveParent) {
            let row = single.as_ref().unwrap();
            assert!(
                row.runtime_owner.as_ref().unwrap().ancestors.is_empty(),
                "{label}: kept ended child must drop owner ancestry"
            );
        }
    }
}
